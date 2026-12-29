//! Single-transfer state owned by the desktop client's file worker.

use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use base64::{engine::general_purpose::STANDARD, Engine as _};
use sha2::{Digest, Sha256};

use super::{browser::Stamp, FilePart, CHUNK_BYTES};

pub(crate) const MAX_FILES: usize = 512;
const MAX_TOTAL: u64 = 1 << 30;
const KEEP_FOR: Duration = Duration::from_secs(24 * 60 * 60);
const PARTIAL: &str = ".receiving";

#[derive(Default)]
pub(crate) struct Receiver {
    current: Option<Incoming>,
}

struct Incoming {
    source_pane_id: Option<String>,
    id: String,
    name: String,
    size: u64,
    next: u32,
    dir: PathBuf,
    file: File,
    digest: Sha256,
    direct: bool,
    replace: Option<Stamp>,
}

impl Drop for Incoming {
    fn drop(&mut self) {
        let _ = fs::remove_file(self.dir.join(PARTIAL));
        // A published file keeps its directory alive. Never recursively remove it.
        let _ = fs::remove_dir(&self.dir);
    }
}

impl Receiver {
    pub(crate) fn accept(&mut self, part: &FilePart) -> Result<Option<PathBuf>, String> {
        self.receive(part, crate::platform::file_receive_root)
    }

    /// Explicit copy into a chosen directory, or private staging for a pane.
    /// Never change the system clipboard or prune the user's directory.
    pub(super) fn stage(
        &mut self,
        part: &FilePart,
        directory: Option<&Path>,
        replace: Option<Stamp>,
    ) -> Result<Option<PathBuf>, String> {
        self.receive_inner(
            part,
            || match directory {
                Some(path) => Ok(path.to_owned()),
                None => crate::platform::file_receive_root(),
            },
            directory,
            replace,
        )
    }

    fn receive(
        &mut self,
        part: &FilePart,
        root: impl FnOnce() -> io::Result<PathBuf>,
    ) -> Result<Option<PathBuf>, String> {
        self.receive_inner(part, root, None, None)
    }

    fn receive_inner(
        &mut self,
        part: &FilePart,
        root: impl FnOnce() -> io::Result<PathBuf>,
        directory: Option<&Path>,
        replace: Option<Stamp>,
    ) -> Result<Option<PathBuf>, String> {
        // Taking ownership first ensures every error discards a partial transfer.
        let current = self.current.take();
        part.validate()?;
        let mut incoming = if part.index == 0 {
            drop(current);
            let root = root().map_err(|err| err.to_string())?;
            if replace.is_some() && directory.is_none() {
                return Err("Cannot overwrite cached files".into());
            }
            Incoming::start(&root, part, directory.is_some(), replace.clone())
                .map_err(|err| err.to_string())?
        } else {
            current.ok_or("file transfer must start at index 0")?
        };
        if incoming.direct != directory.is_some()
            || incoming.replace != replace
            || directory.is_some_and(|path| Some(path) != incoming.dir.parent())
            || part.transfer_id != incoming.id
            || part.source_pane_id != incoming.source_pane_id
            || part.name != incoming.name
            || part.size != incoming.size
            || part.index != incoming.next
        {
            return Err("out-of-order or mismatched file part".into());
        }

        let bytes = STANDARD
            .decode(&part.data)
            .map_err(|_| "invalid file data")?;
        let remaining = part.size - u64::from(part.index) * CHUNK_BYTES as u64;
        if bytes.len() as u64 != remaining.min(CHUNK_BYTES as u64) {
            return Err("incorrect file part length".into());
        }
        incoming
            .file
            .write_all(&bytes)
            .map_err(|err| err.to_string())?;
        incoming.digest.update(&bytes);
        incoming.next += 1;
        let Some(expected) = &part.sha256 else {
            self.current = Some(incoming);
            return Ok(None);
        };
        if remaining != bytes.len() as u64
            || *expected != format!("{:x}", incoming.digest.finalize_reset())
        {
            return Err("incomplete file or SHA-256 mismatch".into());
        }

        let dest = directory.unwrap_or(&incoming.dir).join(&incoming.name);
        let temp = incoming.dir.join(PARTIAL);
        if let Some(approved) = &incoming.replace {
            // Publish a verified sibling by rename. Never truncate the old file
            // or follow a destination link while waiting for the user's answer.
            let info = dest.symlink_metadata().map_err(|err| err.to_string())?;
            if !info.is_file() || &Stamp::new(&info) != approved {
                return Err("Destination changed. Refresh and try again.".into());
            }
            fs::rename(temp, &dest).map_err(|err| err.to_string())?;
        } else {
            fs::hard_link(temp, &dest).map_err(|err| err.to_string())?;
        };
        Ok(Some(dest))
    }
}

impl Incoming {
    fn start(
        root: &Path,
        part: &FilePart,
        direct: bool,
        replace: Option<Stamp>,
    ) -> io::Result<Self> {
        // Serialize quota reservations across local Herdr clients. The sparse
        // file counts its entire advertised size even while data is in flight.
        let _guard = if direct {
            None
        } else {
            let guard = File::open(root)?;
            guard.try_lock()?;
            reserve_space(root, part.size)?;
            Some(guard)
        };
        let prefix = if direct { ".herdr-copy-" } else { "transfer-" };
        let dir = root.join(format!("{prefix}{}", part.transfer_id));
        crate::platform::create_remote_private_dir(&dir)?;
        let file =
            crate::platform::create_private_state_file(&dir.join(PARTIAL)).inspect_err(|_| {
                let _ = fs::remove_dir(&dir);
            })?;
        let incoming = Self {
            direct,
            replace,
            id: part.transfer_id.clone(),
            source_pane_id: part.source_pane_id.clone(),
            name: part.name.clone(),
            size: part.size,
            next: 0,
            dir,
            file,
            digest: Sha256::new(),
        };
        incoming.file.set_len(part.size)?;
        Ok(incoming)
    }
}

fn reserve_space(root: &Path, size: u64) -> io::Result<()> {
    let mut files = 0;
    let mut bytes = size;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        if !name
            .to_str()
            .and_then(|s| s.strip_prefix("transfer-"))
            .is_some_and(|id| super::is_hex(id, 32))
            || !entry.file_type()?.is_dir()
        {
            continue;
        }
        let dir = entry.path();
        let mut children = fs::read_dir(&dir)?.peekable();
        let mut empty = true;
        while let Some(child) = children.next() {
            let child = child?;
            let metadata = match child.metadata() {
                Ok(metadata) if metadata.is_file() => metadata,
                Ok(_) => {
                    empty = false;
                    continue;
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err),
            };
            let age = metadata.modified()?.elapsed().unwrap_or_default();
            // Only expire an isolated regular file. Unexpected contents
            // count toward the budget but must not be deleted.
            if empty
                && children.peek().is_none()
                && age > KEEP_FOR
                && fs::remove_file(child.path()).is_ok()
            {
                continue;
            }
            empty = false;
            files += 1;
            bytes = bytes.saturating_add(metadata.len());
            if files >= MAX_FILES || bytes > MAX_TOTAL {
                return Err(io::Error::other(
                    "Herdr file cache full (512 files or 1 GiB), free space on the desktop",
                ));
            }
        }
        if empty {
            let _ = fs::remove_dir(&dir);
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, MetadataExt};

    struct Cache(PathBuf);

    impl Cache {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(format!("herdr-{label}-{}", std::process::id()));
            crate::platform::create_remote_private_dir(&path).unwrap();
            Self(path)
        }

        fn send(
            &self,
            receiver: &mut Receiver,
            part: &FilePart,
        ) -> Result<Option<PathBuf>, String> {
            receiver.receive(part, || Ok(self.0.clone()))
        }

        fn assert_empty(&self) {
            assert_eq!(fs::read_dir(&self.0).unwrap().count(), 0);
        }
    }

    impl Drop for Cache {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn part(data: &[u8], index: u32) -> FilePart {
        let start = index as usize * CHUNK_BYTES;
        let end = data.len().min(start + CHUNK_BYTES);
        FilePart {
            source_pane_id: None,
            transfer_id: "a".repeat(32),
            index,
            name: "dowód nr 1.pdf".into(),
            size: data.len() as u64,
            data: STANDARD.encode(&data[start..end]),
            sha256: (end == data.len()).then(|| format!("{:x}", Sha256::digest(data))),
        }
    }

    #[test]
    fn private_file_published_only_after_last_valid_chunk() {
        let cache = Cache::new("download");
        let mut receiver = Receiver::default();
        let data = vec![255; CHUNK_BYTES + 32];
        assert_eq!(cache.send(&mut receiver, &part(&data, 0)).unwrap(), None);
        let pending = receiver.current.as_ref().unwrap();
        assert_eq!(fs::metadata(&pending.dir).unwrap().mode() & 0o777, 0o700);
        assert!(!pending.dir.join(&pending.name).exists());
        let path = cache.send(&mut receiver, &part(&data, 1)).unwrap().unwrap();
        assert_eq!(fs::read(&path).unwrap(), data);
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
        assert!(cache.send(&mut receiver, &part(b"other", 0)).is_err());
        assert_eq!(fs::read(&path).unwrap(), data);
        let mut empty = part(&[], 0);
        empty.transfer_id = "b".repeat(32);
        let second = cache.send(&mut receiver, &empty).unwrap().unwrap();
        assert_ne!(path, second);
        assert_eq!(fs::metadata(second).unwrap().len(), 0);
    }

    #[test]
    fn errors_and_disconnect_discard_partials() {
        let cache = Cache::new("download-errors");
        let data = vec![0; CHUNK_BYTES + 2];
        let first = part(&data, 0);
        let mut receiver = Receiver::default();
        assert!(cache.send(&mut receiver, &part(&data, 1)).is_err());
        for case in 0..7 {
            cache.send(&mut receiver, &first).unwrap();
            let mut last = part(&data, 1);
            match case {
                0 => last.name = "different.pdf".into(),
                1 => last.transfer_id = "b".repeat(32),
                2 => last.sha256 = Some("f".repeat(64)),
                3 => last.data = STANDARD.encode([1]),
                4 => last.data = "!@#$".into(),
                5 => last.source_pane_id = Some("w1:p2".into()),
                _ => last.index = 2,
            }
            assert!(cache.send(&mut receiver, &last).is_err());
            cache.assert_empty();
        }
        cache.send(&mut receiver, &first).unwrap();
        drop(receiver);
        cache.assert_empty();
    }

    #[test]
    fn new_transfer_replaces_incomplete_state_without_clobbering_files() {
        let cache = Cache::new("download-replace");
        let mut receiver = Receiver::default();
        let data = vec![1; CHUNK_BYTES + 1];
        cache.send(&mut receiver, &part(&data, 0)).unwrap();
        let mut second = part(&data, 0);
        second.transfer_id = "b".repeat(32);
        cache.send(&mut receiver, &second).unwrap();
        assert_eq!(fs::read_dir(&cache.0).unwrap().count(), 1);
        let pending = receiver.current.as_ref().unwrap();
        let existing = pending.dir.join(&pending.name);
        fs::write(&existing, b"preserve").unwrap();
        let mut last = part(&data, 1);
        last.transfer_id = second.transfer_id;
        assert!(cache.send(&mut receiver, &last).is_err());
        assert_eq!(fs::read(&existing).unwrap(), b"preserve");
    }

    #[test]
    fn cache_limits_and_expiry_do_not_follow_links() {
        let cache = Cache::new("download-expiry");
        let other = Cache::new("download-outside");
        let dir = cache.0.join(format!("transfer-{}", "a".repeat(32)));
        fs::create_dir(&dir).unwrap();
        let file = dir.join("x");
        let handle = File::create(&file).unwrap();
        handle.set_len(MAX_TOTAL).unwrap();
        assert!(reserve_space(&cache.0, 1).is_err());
        let outside = other.0.join("untouched");
        fs::hard_link(&file, &outside).unwrap();
        symlink(
            &other.0,
            cache.0.join(format!("transfer-{}", "b".repeat(32))),
        )
        .unwrap();
        handle.set_modified(std::time::UNIX_EPOCH).unwrap();
        reserve_space(&cache.0, 1).unwrap();
        assert!(!dir.exists());
        assert!(outside.is_file());
    }
}
