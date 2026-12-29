//! Linux storage and file selection for desktop transfers.

use std::{
    fs, io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
};

use super::{create_remote_private_dir, run_clipboard_command, ClipboardCommand};

fn private_directory(path: &Path, uid: u32) -> bool {
    path.is_absolute()
        && fs::symlink_metadata(path)
            .is_ok_and(|m| m.is_dir() && m.uid() == uid && m.mode() & 0o777 == 0o700)
}

fn ensure_root(path: PathBuf, uid: u32) -> io::Result<PathBuf> {
    match create_remote_private_dir(&path) {
        Err(err) if err.kind() != io::ErrorKind::AlreadyExists => return Err(err),
        _ => {}
    }
    if !private_directory(&path, uid) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unsafe Herdr file transfer directory",
        ));
    }
    Ok(path)
}

pub(crate) fn file_receive_root() -> io::Result<PathBuf> {
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    if let Some(base) = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from) {
        if private_directory(&base, uid) {
            return ensure_root(base.join("herdr-files"), uid);
        }
    }

    // Only fall back to a root-owned, sticky temporary directory. Never
    // adopt a shared or symlinked per-user directory or chmod its target.
    let base = Path::new("/tmp");
    let meta = fs::symlink_metadata(base)?;
    if !meta.is_dir() || meta.uid() != 0 || meta.mode() & 0o1000 == 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "no safe temporary directory for Herdr files",
        ));
    }
    ensure_root(base.join(format!("herdr-files-{uid}")), uid)
}

fn file_uri_list(path: &Path) -> Vec<u8> {
    let mut bytes = b"file://".to_vec();
    const HEX: &[u8] = b"0123456789ABCDEF";
    for &byte in path.as_os_str().as_bytes() {
        if byte.is_ascii_alphanumeric() || b"/-._~".contains(&byte) {
            bytes.push(byte);
        } else {
            bytes.extend_from_slice(&[b'%', HEX[(byte >> 4) as usize], HEX[(byte & 15) as usize]]);
        }
    }
    bytes.extend_from_slice(b"\r\n");
    bytes
}

pub(crate) fn write_clipboard_file(path: &Path) -> bool {
    let payload = file_uri_list(path);
    // One small pipe write even if a clipboard helper stalls at startup.
    if !path.is_absolute() || payload.len() > libc::PIPE_BUF {
        return false;
    }
    [
        (
            "WAYLAND_DISPLAY",
            ClipboardCommand {
                program: "wl-copy",
                args: &["--type", "text/uri-list"],
            },
        ),
        (
            "DISPLAY",
            ClipboardCommand {
                program: "xclip",
                args: &["-selection", "clipboard", "-in", "-target", "text/uri-list"],
            },
        ),
    ]
    .iter()
    .any(|(display, command)| {
        std::env::var_os(display).is_some() && run_clipboard_command(command, &payload)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn file_uri_percent_encodes_reserved_characters_and_non_ascii_bytes() {
        assert_eq!(
            file_uri_list(Path::new("/tmp/ż 100%/#?+~.pdf")),
            b"file:///tmp/%C5%BC%20100%25/%23%3F%2B~.pdf\r\n"
        );
    }

    #[test]
    fn existing_private_directory_is_checked_without_following_symlinks() {
        let path = std::env::temp_dir().join(format!("herdr-file-root-{}", std::process::id()));
        create_remote_private_dir(&path).unwrap();
        let uid = fs::metadata(&path).unwrap().uid();
        let root = path.join("downloads");
        assert_eq!(ensure_root(root.clone(), uid).unwrap(), root);
        let link = path.join("link");
        symlink(&root, &link).unwrap();
        assert!(ensure_root(link.clone(), uid).is_err());
        assert!(ensure_root(root.clone(), uid.wrapping_add(1)).is_err());
        fs::set_permissions(&root, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(ensure_root(root.clone(), uid).is_err());
        fs::remove_file(link).unwrap();
        fs::remove_dir(root).unwrap();
        fs::remove_dir(path).unwrap();
    }
}
