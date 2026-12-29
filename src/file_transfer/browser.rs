//! Optional file operations on an already authenticated shell connection.
//! The client owns the selection. Only a read request opens the selected file.
use super::{receive::Receiver, valid_name, FilePart, CHUNK_BYTES, MAX_BYTES};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, File, Metadata},
    io::{self, Read},
    path::Path,
    time::SystemTime,
};

pub(crate) const KIND: &str = "files.v1";
pub(crate) const LIMIT: usize = 512 * 1024;
const PAGE: usize = 512;

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Request {
    pub id: u64,
    pub op: Operation,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Operation {
    List {
        path: Option<String>,
        after: Option<EntryKey>,
        hidden: bool,
    },
    Check(Selection),
    Read {
        selection: Selection,
        transfer: String,
        index: u32,
    },
    Stage {
        part: FilePart,
        directory: Option<String>,
        // Missing on older clients, which expect no-clobber and Saved/error only.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conflict: Option<Conflict>,
    },
    Cancel(String),
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Conflict {
    Ask,
    Replace(Stamp),
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Response {
    pub id: u64,
    pub result: Result<Reply, String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) enum Reply {
    Listed(Listing),
    Checked,
    Part(FilePart),
    Saved(Option<String>),
    Exists(Stamp),
    Cancelled,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Stamp {
    pub size: u64,
    pub modified: Option<SystemTime>,
    identity: (u64, u64, i64, i64),
}

impl Stamp {
    pub(crate) fn new(info: &Metadata) -> Self {
        Self {
            size: info.len(),
            modified: info
                .modified()
                .ok()
                .filter(|v| *v >= SystemTime::UNIX_EPOCH),
            identity: crate::platform::transfer_identity(info),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(crate) struct Selection {
    pub path: String,
    pub stamp: Stamp,
}

#[derive(Clone, Debug, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
pub(crate) struct EntryKey {
    pub file: bool,
    pub name: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Entry {
    pub key: EntryKey,
    pub stamp: Option<Stamp>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct Listing {
    pub path: String,
    pub entries: Vec<Entry>,
    pub more: bool,
}

pub(crate) fn printable(text: &str) -> bool {
    !text
        .chars()
        .any(|c| c.is_control() || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
}

pub(crate) fn safe_path(path: &str) -> bool {
    path.starts_with('/')
        && path.len() <= 4096
        && printable(path)
        && !path.split('/').any(|c| matches!(c, "." | ".."))
}

fn absolute(path: &Path) -> io::Result<&str> {
    path.to_str()
        .filter(|s| safe_path(s))
        .ok_or_else(|| io::Error::other("Unsupported path"))
}

fn list(path: Option<String>, after: Option<EntryKey>, hidden: bool) -> io::Result<Listing> {
    let dir = match path {
        None => std::env::home_dir().ok_or_else(|| io::Error::other("No home directory"))?,
        Some(path) if safe_path(&path) => path.into(),
        _ => return Err(io::Error::other("Invalid directory")),
    }
    .canonicalize()?;
    let path = absolute(&dir)?.to_owned();
    // Bound memory and metadata lookups even for very large directories.
    let mut keys = BTreeSet::new();
    let mut more = false;
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if (!hidden && name.starts_with('.')) || !printable(&name) || name.len() > 255 {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_dir() && !kind.is_file() {
            continue;
        }
        let key = EntryKey {
            file: kind.is_file(),
            name,
        };
        if after.as_ref().is_some_and(|last| &key <= last) {
            continue;
        }
        keys.insert(key);
        if keys.len() > PAGE {
            keys.pop_last();
            more = true;
        }
    }
    let entries = keys
        .into_iter()
        .map(|key| {
            let stamp = if key.file && valid_name(&key.name) {
                dir.join(&key.name)
                    .symlink_metadata()
                    .ok()
                    .filter(Metadata::is_file)
                    .map(|info| Stamp::new(&info))
            } else {
                None
            };
            Entry { key, stamp }
        })
        .collect();
    Ok(Listing {
        path,
        entries,
        more,
    })
}

impl Selection {
    pub fn name(&self) -> &str {
        self.path.rsplit('/').next().unwrap_or_default()
    }

    fn verify(&self, info: &Metadata) -> io::Result<()> {
        if !info.is_file() || self.stamp != Stamp::new(info) {
            return Err(io::Error::other(
                "File changed. Refresh and select it again.",
            ));
        }
        Ok(())
    }

    fn check(&self) -> io::Result<()> {
        if !safe_path(&self.path) || !valid_name(self.name()) || self.stamp.size > MAX_BYTES {
            return Err(io::Error::other("Select a regular file of at most 100 MiB"));
        }
        self.verify(&fs::symlink_metadata(&self.path)?)
    }
}

struct Source {
    transfer: String,
    selection: Selection,
    file: File,
    next: u32,
    hash: Sha256,
}

#[derive(Default)]
pub(crate) struct Service {
    source: Option<Source>,
    receiver: Receiver,
    receiving: Option<String>,
}

impl Service {
    fn read(&mut self, selection: Selection, transfer: String, index: u32) -> io::Result<FilePart> {
        let mut source = if index == 0 {
            self.source = None;
            selection.check()?;
            let file = crate::platform::open_file_for_transfer(Path::new(&selection.path))?;
            selection.verify(&file.metadata()?)?;
            Source {
                transfer: transfer.clone(),
                selection: selection.clone(),
                file,
                next: 0,
                hash: Sha256::new(),
            }
        } else {
            self.source
                .take()
                .ok_or_else(|| io::Error::other("Missing file transfer"))?
        };
        if source.next != index || source.selection != selection || source.transfer != transfer {
            return Err(io::Error::other("Mismatched file request"));
        }
        let size = selection.stamp.size;
        let remaining = size - u64::from(index) * CHUNK_BYTES as u64;
        let mut bytes = vec![0; remaining.min(CHUNK_BYTES as u64) as usize];
        source.file.read_exact(&mut bytes)?;
        source.hash.update(&bytes);
        let sha256 = if remaining == bytes.len() as u64 {
            selection.verify(&source.file.metadata()?)?;
            selection.check()?;
            Some(format!("{:x}", source.hash.finalize()))
        } else {
            source.next += 1;
            self.source = Some(source);
            None
        };
        Ok(FilePart {
            source_pane_id: None,
            transfer_id: transfer,
            index,
            name: selection.name().into(),
            size,
            data: STANDARD.encode(bytes),
            sha256,
        })
    }

    pub(crate) fn execute(&mut self, op: Operation) -> io::Result<Reply> {
        match op {
            Operation::List {
                path,
                after,
                hidden,
            } => list(path, after, hidden).map(Reply::Listed),
            Operation::Check(selection) => {
                selection.check()?;
                Ok(Reply::Checked)
            }
            Operation::Read {
                selection,
                transfer,
                index,
            } => self.read(selection, transfer, index).map(Reply::Part),
            Operation::Stage {
                part,
                directory,
                conflict,
            } => {
                if directory.as_ref().is_some_and(|d| !safe_path(d)) {
                    return Err(io::Error::other("Invalid destination"));
                }
                let directory = directory.as_deref().map(Path::new);
                let mut replace = None;
                if let Some(policy) = conflict {
                    let dir = directory.ok_or_else(|| io::Error::other("Missing destination"))?;
                    part.validate().map_err(io::Error::other)?;
                    match policy {
                        Conflict::Ask if part.index == 0 => {
                            // Stop after at most one chunk, before reserving any space.
                            match dir.join(&part.name).symlink_metadata() {
                                Ok(info) if info.is_file() => {
                                    return Ok(Reply::Exists(Stamp::new(&info)))
                                }
                                Ok(_) => {
                                    return Err(io::Error::other("Target is not a regular file"))
                                }
                                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                                Err(e) => return Err(e),
                            }
                        }
                        Conflict::Ask => {}
                        Conflict::Replace(stamp) => replace = Some(stamp),
                    }
                }
                let dest = self
                    .receiver
                    .stage(&part, directory, replace)
                    .map_err(io::Error::other)?;
                self.receiving = dest.is_none().then_some(part.transfer_id);
                Ok(Reply::Saved(
                    dest.as_deref()
                        .map(absolute)
                        .transpose()?
                        .map(str::to_owned),
                ))
            }
            Operation::Cancel(id) => {
                if self.receiving.as_ref() == Some(&id) {
                    self.receiver = Receiver::default();
                    self.receiving = None;
                }
                if self.source.as_ref().is_some_and(|s| s.transfer == id) {
                    self.source = None;
                }
                Ok(Reply::Cancelled)
            }
        }
    }

    pub(crate) fn respond(&mut self, data: &str) -> Option<String> {
        let request: Request = serde_json::from_str(data).ok()?;
        let result = self.execute(request.op).map_err(|e| e.to_string());
        serde_json::to_string(&Response {
            id: request.id,
            result,
        })
        .ok()
    }
}
