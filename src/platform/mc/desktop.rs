use super::*;
use std::{
    env,
    os::unix::fs::{FileTypeExt, PermissionsExt},
    process::{Child, Command, Stdio},
};

fn quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn executable(path: &Path, text: &str) -> io::Result<()> {
    fs::write(path, text)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
}

fn program(name: &str) -> Option<PathBuf> {
    env::split_paths(&env::var_os("PATH")?)
        .filter(|d| d.is_absolute())
        .map(|d| d.join(name))
        .find(|p| {
            p.is_absolute()
                && p.metadata()
                    .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
}

fn terminal(script: &Path) -> io::Result<Child> {
    let custom = env::var("HERDR_MC_TERMINAL")
        .ok()
        .or_else(|| env::var("TERMINAL").ok());
    let (name, path) = custom
        .iter()
        .map(String::as_str)
        .chain([
            "xdg-terminal-exec",
            "x-terminal-emulator",
            "xfce4-terminal",
            "kitty",
            "ghostty",
            "konsole",
            "gnome-terminal",
            "alacritty",
            "foot",
            "wezterm",
            "xterm",
        ])
        .find_map(|name| program(name).map(|p| (name, p)))
        .ok_or_else(|| io::Error::other("Set HERDR_MC_TERMINAL to a terminal executable"))?;
    let mut command = Command::new(path);
    match name.rsplit('/').next().unwrap_or(name) {
        "xfce4-terminal" => command.args(["--disable-server", "--execute"]),
        "gnome-terminal" => command.args(["--wait", "--"]),
        "kitty" | "foot" | "xdg-terminal-exec" => &mut command,
        "wezterm" => command.args(["start", "--"]),
        _ => command.arg("-e"),
    };
    command
        .args(["/bin/sh"])
        .arg(script)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

// Resolve %C using the same alias and configuration as the attached transport.
// -G prints configuration locally and -O check can only talk to a live master.
fn control_socket(target: &str) -> io::Result<PathBuf> {
    let template = crate::platform::shared_ssh_control_path(&crate::config::config_path(), target)?;
    let output = Command::new("ssh")
        .arg("-G")
        .arg("-S")
        .arg(&template)
        .arg("-T")
        .arg("--")
        .arg(target)
        .stdin(Stdio::null())
        .output()?;
    let config = String::from_utf8_lossy(&output.stdout);
    let Some(path) = config
        .lines()
        .find_map(|line| line.strip_prefix("controlpath "))
        .map(PathBuf::from)
    else {
        return Err(io::Error::other("Cannot resolve the Herdr SSH socket"));
    };
    let prefix = template.to_string_lossy();
    let expected = prefix.strip_suffix("%C").unwrap_or_default();
    if !output.status.success()
        || !path
            .to_string_lossy()
            .strip_prefix(expected)
            .is_some_and(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        || !path
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_socket())
        || !Command::new("ssh")
            .args(["-F", "/dev/null", "-S"])
            .arg(&path)
            .args(["-O", "check", "herdr-server"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?
            .success()
    {
        return Err(io::Error::other(
            "No live Herdr SSH master. Reconnect in Herdr first.",
        ));
    }
    Ok(path)
}

fn ssh_wrapper(ssh: &Path, socket: &Path) -> String {
    // Limit this adapter to MC's reserved host. Even if the socket disappears
    // between lookup and use, ProxyCommand=false prevents a direct connection.
    format!(
        r#"#!/bin/sh
for arg in "$@"; do
    case "$arg" in
        herdr-server)
            exec {ssh} -F /dev/null -T -S {socket} -o ControlMaster=no -o BatchMode=yes -o ProxyCommand=false herdr-server 'echo SHELL:; /bin/sh'
            ;;
    esac
done
exec {ssh} "$@"
"#,
        ssh = quoted(&ssh.to_string_lossy()),
        socket = quoted(&socket.to_string_lossy())
    )
}

fn profile(dir: &Path, server: Option<&str>) -> io::Result<()> {
    let config = dir.join(".config/mc");
    fs::create_dir_all(&config)?;
    let data = dir.join(".local/share/mc/extfs.d");
    fs::create_dir_all(&data)?;
    let original = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| env::home_dir().map(|p| p.join(".config")))
        .map(|d| d.join("mc"));
    let ini = original
        .as_ref()
        .and_then(|d| fs::read_to_string(d.join("ini")).ok())
        .unwrap_or_default();
    let mut copy = String::new();
    if !ini.contains("[Midnight-Commander]") {
        copy.push_str("[Midnight-Commander]\ncopymove_persistent_attr=false\n");
    }
    for line in ini.lines() {
        if line.trim_start().starts_with("copymove_persistent_attr=") {
            continue;
        }
        copy.push_str(line);
        copy.push('\n');
        if line.trim() == "[Midnight-Commander]" {
            copy.push_str("copymove_persistent_attr=false\n");
        }
    }
    fs::write(config.join("ini"), copy)?;
    if let Some(original) = original {
        for name in ["mc.keymap", "mc.menu", "mc.ext.ini", "mc.macros"] {
            let from = original.join(name);
            if from.is_file() {
                fs::copy(from, config.join(name))?;
            }
        }
    }
    let mut hotlist =
        String::from("ENTRY \"Herdr clipboard\" URL \"/herdr://\"\nENTRY \"Desktop\" URL \"~\"\n");
    if let Some(path) = server {
        hotlist.push_str(&format!(
            "ENTRY \"Herdr server\" URL \"{}\"\n",
            path.replace('\\', "\\\\").replace('"', "\\\"")
        ));
    }
    fs::write(config.join("hotlist"), hotlist)?;
    let binary = env::current_exe()?;
    executable(
        &data.join("herdr+"),
        &format!(
            "#!/bin/sh\nexec {} --mc-extfs \"$@\"\n",
            quoted(&binary.to_string_lossy())
        ),
    )
}

impl Window {
    pub(crate) fn open(
        panel: Panel,
        cwd: Option<String>,
        target: Option<String>,
    ) -> io::Result<Self> {
        let mc = program("mc")
            .ok_or_else(|| io::Error::other("Install Midnight Commander on the desktop"))?;
        let home = env::home_dir().ok_or_else(|| io::Error::other("No desktop home directory"))?;
        let home = home
            .to_str()
            .ok_or_else(|| io::Error::other("Unsupported home directory"))?;
        let local = target.is_none();
        let server = target.as_deref().map(control_socket).transpose();
        let socket = match server {
            Err(e) if panel == Panel::Server => return Err(e),
            other => other.ok().flatten(),
        };
        let path = Path::new("/tmp").join(format!(
            "herdr-mc-{}",
            crate::client::endpoint::ProfileId::generate()
        ));
        crate::platform::create_remote_private_dir(&path)?;
        let root = Root(path);
        let dir = &root.0;
        let server = if let Some(socket) = socket {
            let ssh = program("ssh").ok_or_else(|| io::Error::other("OpenSSH is unavailable"))?;
            fs::create_dir(dir.join("bin"))?;
            executable(&dir.join("bin/ssh"), &ssh_wrapper(&ssh, &socket))?;
            Some(format!(
                "sh://herdr-server{}",
                cwd.as_deref().unwrap_or("/")
            ))
        } else {
            None
        };
        let left = match panel {
            Panel::Clipboard => "/herdr://",
            Panel::Server => server
                .as_deref()
                .ok_or_else(|| io::Error::other("Select a connected SSH machine"))?,
            Panel::Desktop => {
                if local {
                    cwd.as_deref()
                        .filter(|s| Path::new(s).is_dir())
                        .unwrap_or(home)
                } else {
                    home
                }
            }
        };
        profile(dir, server.as_deref())?;
        let listener = std::os::unix::net::UnixListener::bind(dir.join("queue.sock"))?;
        listener.set_nonblocking(true)?;
        let script = dir.join("start");
        fs::write(
            &script,
            format!(
                r#"unset MC_SID
export MC_PROFILE_ROOT={dir}
export PATH="$MC_PROFILE_ROOT/bin:$PATH"
helper="$MC_PROFILE_ROOT/.local/share/mc/extfs.d/herdr+"
"$helper" open || exit 1
trap '"$helper" close' EXIT
trap 'exit 1' HUP TERM
{mc} {left} {right}
"#,
                dir = quoted(&dir.to_string_lossy()),
                mc = quoted(&mc.to_string_lossy()),
                left = quoted(left),
                right = quoted(home)
            ),
        )?;
        let terminal = terminal(&script)?;
        Ok(Self {
            root,
            listener,
            terminal,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_host_can_only_open_a_mux_channel_even_if_the_socket_vanishes() {
        let body = ssh_wrapper(Path::new("/bin/echo"), Path::new("/tmp/a b'master"));
        let args = Command::new("/bin/sh")
            .args(["-c", &body, "ssh", "-l", "user", "herdr-server", "ignored"])
            .output()
            .unwrap();
        let line = String::from_utf8(args.stdout).unwrap();
        assert!(line.contains(
            "-S /tmp/a b'master -o ControlMaster=no -o BatchMode=yes -o ProxyCommand=false"
        ));
        assert!(line.contains("herdr-server echo SHELL:; /bin/sh"));
        assert!(!line.contains("ignored"));
    }

    #[test]
    fn mc_shell_quoting_preserves_literal_local_paths() {
        let path = "/folder with space/'$PWD/$((10+3))";
        let result = Command::new("/bin/sh")
            .args(["-c", &format!("printf %s {}", quoted(path))])
            .output()
            .unwrap();
        assert_eq!(result.stdout, path.as_bytes());
    }
}
