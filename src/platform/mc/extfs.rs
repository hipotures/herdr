//! MC runs each extfs operation in a separate process. Keep file I/O there.
use super::*;
use crate::{
    file_transfer::{
        browser::{Operation, Reply as FileReply, Selection, Service},
        receive::Receiver,
    },
    platform,
};
use std::{
    io::{Read, Write},
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        net::UnixStream,
    },
};

pub(super) fn is_receipt(path: &Path, stamp: &Stamp) -> bool {
    let Some(parent) = path.parent() else {
        return false;
    };
    parent
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix("transfer-"))
        .is_some_and(|s| s.len() == 32 && s.bytes().all(|v| v.is_ascii_hexdigit()))
        && platform::file_receive_root().is_ok_and(|root| parent.parent() == Some(&root))
        && path.is_absolute()
        && !path
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
        && parent.symlink_metadata().is_ok_and(|m| m.is_dir())
        && path
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && Stamp::new(&m) == *stamp)
}

fn call(command: Request) -> io::Result<Reply> {
    let mut socket = UnixStream::connect(
        PathBuf::from(
            std::env::var_os("MC_PROFILE_ROOT")
                .ok_or_else(|| io::Error::other("Missing Herdr MC profile"))?,
        )
        .join("queue.sock"),
    )?;
    socket.set_read_timeout(Some(Duration::from_secs(20)))?;
    socket.write_all(&serde_json::to_vec(&command)?)?;
    socket.shutdown(std::net::Shutdown::Write)?;
    let result: Result<Reply, String> = serde_json::from_reader(socket.take(4 * 1024 * 1024))?;
    result.map_err(io::Error::other)
}

fn export(entry: Entry, dest: &str) -> io::Result<()> {
    let mut src = platform::open_file_for_transfer(&entry.path)?;
    let check = |m: fs::Metadata| {
        if m.is_file() && Stamp::new(&m) == entry.stamp {
            Ok(())
        } else {
            Err(io::Error::other("Clipboard file changed"))
        }
    };
    check(src.metadata()?)?;
    let mut temp = fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dest)?;
    let m = temp.metadata()?;
    if !m.is_file() || m.nlink() != 1 || m.len() != 0 {
        return Err(io::Error::other("Expected an empty MC temporary file"));
    }
    if io::copy(
        &mut Read::by_ref(&mut src).take(entry.stamp.size),
        &mut temp,
    )? != entry.stamp.size
    {
        return Err(io::Error::other("Short clipboard read"));
    }
    check(src.metadata()?)
}

// MC passes a path relative to the extfs root. The queue indexes only
// the displayed basename, including the receipt number for duplicates.
fn clipboard_name(path: &str) -> io::Result<&str> {
    match path.split_once('/') {
        Some((CLIPBOARD_DIR, name)) if crate::file_transfer::valid_name(name) => Ok(name),
        _ => Err(io::Error::other(
            "Choose a visible file in herdr://clipboard",
        )),
    }
}

fn import(name: &str, source: &str) -> io::Result<()> {
    let selection = Selection {
        path: source.to_owned(),
        stamp: Stamp::new(&fs::symlink_metadata(source)?),
    };
    let mut service = Service::default();
    let mut receiver = Receiver::default();
    let id = crate::client::endpoint::ProfileId::generate().to_string();
    for index in 0.. {
        let FileReply::Part(mut part) = service.execute(Operation::Read {
            selection: selection.clone(),
            transfer: id.clone(),
            index,
        })?
        else {
            return Err(io::Error::other("Bad file chunk"));
        };
        part.name = name.to_owned();
        if let Some(path) = receiver.accept(&part).map_err(io::Error::other)? {
            let stamp = Stamp::new(&path.symlink_metadata()?);
            call(Request::Add(name.to_owned(), path, stamp))?;
            return Ok(());
        }
    }
    unreachable!()
}

pub(crate) fn helper(args: &[String]) -> io::Result<()> {
    match args.first().map(String::as_str) {
        Some("list") => {
            if let Reply::List(text) = call(Request::List)? {
                print!("{text}");
            }
        }
        Some("copyout") if args.len() == 4 => {
            let name = clipboard_name(&args[2])?;
            let Reply::File(entry) = call(Request::Get(name.to_owned()))? else {
                return Err(io::Error::other("Missing receipt"));
            };
            export(entry, &args[3])?;
        }
        Some("copyin") if args.len() == 4 => import(clipboard_name(&args[2])?, &args[3])?,
        Some("rm") if args.len() == 3 => {
            call(Request::Forget(clipboard_name(&args[2])?.to_owned()))?;
        }
        _ => return Err(io::Error::other("Unsupported Herdr clipboard operation")),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mc_operations_only_accept_direct_children_of_the_clipboard() {
        for label in ["report.md", "#2 próba 1.pdf", "clipboard"] {
            assert_eq!(
                clipboard_name(&format!("clipboard/{label}")).unwrap(),
                label
            );
        }
        for path in [
            "report.md",
            "clipboard",
            "clipboard/",
            "/clipboard/a",
            "other/a",
            "clipboard/..",
            "clipboard/../a",
            "clipboard/a/b",
            "clipboard/.hidden",
        ] {
            assert!(clipboard_name(path).is_err(), "{path}");
        }
    }
}
