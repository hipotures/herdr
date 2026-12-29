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

    temporary_root("files", uid)
}

pub(super) fn file_zip_root() -> io::Result<PathBuf> {
    // SAFETY: geteuid has no preconditions.
    temporary_root("zips", unsafe { libc::geteuid() })
}

fn temporary_root(kind: &str, uid: u32) -> io::Result<PathBuf> {
    // Only use a root-owned, sticky temporary directory. Never
    // adopt a shared or symlinked per-user directory or chmod its target.
    let base = Path::new("/tmp");
    let meta = fs::symlink_metadata(base)?;
    if !meta.is_dir() || meta.uid() != 0 || meta.mode() & 0o1000 == 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "no safe temporary directory for Herdr files",
        ));
    }
    ensure_root(base.join(format!("herdr-{kind}-{uid}")), uid)
}

pub(crate) fn save_download(source: &Path) -> io::Result<PathBuf> {
    let dir = dirs::download_dir()
        .or_else(|| dirs::home_dir().map(|p| p.join("Downloads")))
        .filter(|dir| dir.is_absolute())
        .ok_or_else(|| io::Error::other("No Downloads directory"))?;
    fs::create_dir_all(&dir)?;
    save_into(source, &dir)
}

// Copy once on the destination filesystem. Publish the completed file without
// replacing a previous download, even if another program creates it mid-copy.
fn save_into(source: &Path, dir: &Path) -> io::Result<PathBuf> {
    use std::io::Read;
    let name = source
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| crate::file_transfer::valid_name(s))
        .ok_or_else(|| io::Error::other("Invalid file name"))?;
    let input = crate::platform::open_file_for_transfer(source)?;
    let meta = input.metadata()?;
    if !meta.is_file() || meta.len() > crate::file_transfer::MAX_BYTES {
        return Err(io::Error::other("Invalid received file"));
    }
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    if io::copy(&mut input.take(meta.len() + 1), &mut tmp)? != meta.len() {
        return Err(io::Error::other("File changed during save"));
    }
    tmp.as_file().sync_all()?;
    for n in 1..=10_000 {
        let path = dir.join(numbered_name(name, n));
        match tmp.persist_noclobber(&path) {
            Ok(_) => return Ok(path),
            Err(err) if err.error.kind() == io::ErrorKind::AlreadyExists => tmp = err.file,
            Err(err) => return Err(err.error),
        }
    }
    Err(io::Error::other("Too many files with the same name"))
}

pub(super) fn numbered_name(name: &str, n: usize) -> String {
    if n == 1 {
        return name.to_owned();
    }
    let (stem, ext) = name
        .rfind('.')
        .filter(|&i| name.len() - i < 240)
        .map_or((name, ""), |i| name.split_at(i));
    let suffix = format!(" ({n}){ext}");
    let stem = &stem[..stem.floor_char_boundary(255 - suffix.len())];
    format!("{stem}{suffix}")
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

fn selection(paths: &[PathBuf]) -> Option<Vec<u8>> {
    if paths.is_empty() || paths.iter().any(|p| !p.is_absolute()) {
        return None;
    }
    Some(paths.iter().flat_map(|p| file_uri_list(p)).collect())
}

// A stalled utility must never leave the worker blocked writing to a pipe.
// For larger selections give it an anonymous file as stdin instead.
fn copy_large(command: &ClipboardCommand, payload: &[u8]) -> io::Result<bool> {
    use std::{
        io::{Seek, Write},
        os::unix::fs::OpenOptionsExt,
        process::{Command, Stdio},
    };
    let mut file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_TMPFILE)
        .mode(0o600)
        .open(file_receive_root()?)?;
    file.write_all(payload)?;
    file.rewind()?;
    let child = Command::new(command.program)
        .args(command.args)
        .stdin(file)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    Ok(super::wait_for_clipboard_startup(child))
}

pub(crate) fn write_clipboard_files(paths: &[PathBuf]) -> bool {
    let Some(payload) = selection(paths) else {
        return false;
    };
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
        std::env::var_os(display).is_some()
            && if payload.len() <= libc::PIPE_BUF {
                run_clipboard_command(command, &payload)
            } else {
                copy_large(command, &payload).unwrap_or(false)
            }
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
    fn save_preserves_existing_files_symlinks_and_the_cached_copy() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path().join("Pobrane");
        fs::create_dir(&dir).unwrap();
        let source = scratch.path().join("żółty raport.md");
        let taken = dir.join("żółty raport.md");
        fs::write(&source, b"received").unwrap();
        fs::write(&taken, b"untouched").unwrap();
        symlink(&taken, dir.join("żółty raport (2).md")).unwrap();
        let saved = save_into(&source, &dir).unwrap();
        assert_eq!(saved, dir.join("żółty raport (3).md"));
        assert_eq!(fs::read(&saved).unwrap(), b"received");
        assert_eq!(fs::read(&source).unwrap(), b"received");
        assert_eq!(fs::read(&taken).unwrap(), b"untouched");
        assert!(save_into(&dir.join("żółty raport (2).md"), &dir).is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
        assert!(numbered_name(&"ż".repeat(127), 63).len() <= 255);
    }

    #[test]
    fn file_selection_is_one_ordered_uri_list_or_nothing() {
        let paths = [PathBuf::from("/a b.md"), PathBuf::from("/#2.pdf")];
        assert_eq!(
            selection(&paths).unwrap(),
            b"file:///a%20b.md\r\nfile:///%232.pdf\r\n"
        );
        assert!(selection(&[]).is_none());
        assert!(selection(&[paths[0].clone(), "relative".into()]).is_none());
        assert!(selection(&vec![paths[0].clone(); 512]).unwrap().len() > libc::PIPE_BUF);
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
