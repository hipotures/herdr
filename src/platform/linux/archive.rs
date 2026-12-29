//! Private, short-lived desktop archives. Only the local file worker runs here.
use crate::{
    file_transfer::{receive::MAX_FILES, valid_name, MAX_BYTES},
    platform,
};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{self, BufWriter, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};
use zip::{write::SimpleFileOptions, CompressionMethod, ZipWriter};

const LIMIT: u64 = 1 << 30;
const KEEP: Duration = Duration::from_secs(24 * 60 * 60);

pub(crate) fn copy_file_zip(
    paths: &[PathBuf],
    publish: impl FnOnce(&PathBuf) -> bool,
) -> io::Result<bool> {
    copy_in(&super::files::file_zip_root()?, paths, publish)
}

fn copy_in(
    root: &Path,
    paths: &[PathBuf],
    publish: impl FnOnce(&PathBuf) -> bool,
) -> io::Result<bool> {
    if !(2..=MAX_FILES).contains(&paths.len()) {
        return Err(io::Error::other("invalid archive selection"));
    }
    // Coordinate quota and cleanup across local clients. Never lock the
    // separate incoming transfer directory while compressing files.
    let guard = File::open(root)?;
    guard.try_lock()?;
    let available = prune(root)?;
    let id = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let dest = root.join(format!("herdr-{id:032x}.zip"));
    let file = platform::create_private_state_file(&dest)?;
    let result = write_zip(file, paths, available).map(|()| publish(&dest));
    if !matches!(result, Ok(true)) {
        let _ = fs::remove_file(dest);
    }
    result
}

fn prune(root: &Path) -> io::Result<u64> {
    let mut count = 0;
    let mut total = 0u64;
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name
            .to_str()
            .and_then(|s| s.strip_prefix("herdr-"))
            .and_then(|s| s.strip_suffix(".zip"))
        else {
            continue;
        };
        if id.len() != 32
            || !id.bytes().all(|b| b.is_ascii_hexdigit())
            || !entry.file_type()?.is_file()
        {
            continue;
        }
        let meta = entry.metadata()?;
        if meta.modified()?.elapsed().unwrap_or_default() >= KEEP {
            fs::remove_file(entry.path())?;
        } else {
            total = total.saturating_add(meta.len());
            count += 1;
        }
    }
    if count >= MAX_FILES || total >= LIMIT {
        return Err(io::Error::other("Herdr archive cache full"));
    }
    Ok(LIMIT - total)
}

fn unique_name(path: &Path, used: &mut HashSet<String>) -> io::Result<String> {
    let original = path
        .file_name()
        .and_then(|s| s.to_str())
        .filter(|s| valid_name(s))
        .ok_or_else(|| io::Error::other("unsafe archive entry"))?;
    // Keep entries flat and portable even for a Linux name like C:notes.
    let name = original.replace(':', "_");
    if used.insert(name.to_lowercase()) {
        return Ok(name);
    }
    let (stem, ext) = name
        .rfind('.')
        .filter(|&i| name.len() - i < 240)
        .map_or((name.as_str(), ""), |i| name.split_at(i));
    for n in 2.. {
        let suffix = format!(" ({n}){ext}");
        let stem = &stem[..stem.floor_char_boundary(255 - suffix.len())];
        let candidate = format!("{stem}{suffix}");
        if used.insert(candidate.to_lowercase()) {
            return Ok(candidate);
        }
    }
    unreachable!()
}

fn write_zip(file: File, paths: &[PathBuf], available: u64) -> io::Result<()> {
    let mut writer = ZipWriter::new(BufWriter::new(file));
    let options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .compression_level(Some(1))
        .unix_permissions(0o600);
    let mut used = HashSet::new();
    let mut total = 0;
    for path in paths {
        let name = unique_name(path, &mut used)?;
        let input = platform::open_file_for_transfer(path)?;
        let meta = input.metadata()?;
        if !meta.is_file() || meta.len() > MAX_BYTES || total + meta.len() > LIMIT {
            return Err(io::Error::other("invalid file or archive size"));
        }
        total += meta.len();
        writer.start_file(name, options)?;
        if io::copy(&mut input.take(meta.len() + 1), &mut writer)? != meta.len() {
            return Err(io::Error::other("file changed while creating archive"));
        }
    }
    let mut output = writer.finish()?;
    output.flush()?;
    if output.get_ref().metadata()?.len() > available {
        return Err(io::Error::other("Herdr archive cache full"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    #[test]
    fn archive_selection_is_private_flat_and_transactional() {
        let root = std::env::temp_dir().join(format!("herdr-zip-test-{}", std::process::id()));
        platform::create_remote_private_dir(&root).unwrap();
        let other = root.join("source");
        fs::create_dir(&other).unwrap();
        let paths = [root.join("a.md"), other.join("a.md")];
        fs::write(&paths[0], b"first").unwrap();
        fs::write(&paths[1], b"second").unwrap();
        let mut saved = PathBuf::new();
        assert!(copy_in(&root, &paths, |path| {
            saved = path.clone();
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o600
            );
            let mut bundle = zip::ZipArchive::new(File::open(path).unwrap()).unwrap();
            assert_eq!(bundle.len(), 2);
            for (name, expected) in [("a.md", "first"), ("a (2).md", "second")] {
                let mut data = String::new();
                bundle
                    .by_name(name)
                    .unwrap()
                    .read_to_string(&mut data)
                    .unwrap();
                assert_eq!(data, expected);
            }
            true
        })
        .unwrap());
        assert!(!copy_in(&root, &paths, |_| false).unwrap());
        fs::remove_file(&paths[1]).unwrap();
        symlink(&paths[0], &paths[1]).unwrap();
        assert!(copy_in(&root, &paths, |_| panic!("must not publish")).is_err());
        assert_eq!(fs::read_dir(&root).unwrap().count(), 3);
        let old = SystemTime::now() - KEEP - Duration::from_secs(5);
        let unrelated = root.join("keep.zip");
        File::create(&unrelated).unwrap().set_modified(old).unwrap();
        File::open(&saved).unwrap().set_modified(old).unwrap();
        assert_eq!(prune(&root).unwrap(), LIMIT);
        assert!(unrelated.exists() && !saved.exists() && paths[0].exists());
        fs::remove_dir_all(&root).unwrap();
    }
}
