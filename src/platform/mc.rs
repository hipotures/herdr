//! Per-window MC profile. Its extfs helper talks only to this desktop client.
use crate::file_transfer::browser::Stamp;
use serde::{Deserialize, Serialize};
use std::future::Future;
use std::{
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::UnixListener,
};

mod desktop;
mod extfs;
pub(crate) use extfs::helper;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Panel {
    Clipboard,
    Desktop,
    Server,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Entry {
    pub sequence: u64,
    pub path: PathBuf,
    pub stamp: Stamp,
    pub date: String,
}

pub(crate) enum Action {
    List,
    Remove(PathBuf),
    Add(PathBuf, Stamp),
}

#[derive(Serialize, Deserialize)]
enum Request {
    Open,
    Close,
    List,
    Get(String),
    Forget(String),
    Add(String, PathBuf, Stamp),
}

#[derive(Serialize, Deserialize)]
enum Reply {
    Ok,
    File(Entry),
    List(String),
}

struct Root(PathBuf);
impl Drop for Root {
    fn drop(&mut self) {
        // Only this window's temporary profile, never a queue or destination.
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) struct Window {
    root: Root,
    listener: std::os::unix::net::UnixListener,
    terminal: std::process::Child,
}

// Keep the associations last shown by MC. A new receipt with the same
// basename cannot retarget a cached selection, including the rm after F6.
#[derive(Default)]
struct Listing(std::collections::BTreeMap<String, Entry>);

impl Listing {
    fn refresh(&mut self, entries: Vec<Entry>) -> String {
        let mut lines = String::new();
        let mut next = Self::default();
        for entry in entries {
            let Some(name) = entry
                .path
                .file_name()
                .and_then(|v| v.to_str())
                .filter(|n| crate::file_transfer::valid_name(n))
            else {
                continue;
            };
            let mut label = name.to_owned();
            while next.0.contains_key(&label)
                || self
                    .0
                    .get(&label)
                    .is_some_and(|other| other.path != entry.path)
            {
                label = format!("#{} {label}", entry.sequence);
            }
            let date = &entry.date;
            let date = if date.len() == 19 && date.is_ascii() {
                format!(
                    "{}-{}-{} {}",
                    &date[5..7],
                    &date[8..10],
                    &date[..4],
                    &date[11..]
                )
            } else {
                "01-01-1970 00:00:00".into()
            };
            lines.push_str(&format!(
                "-rw------- 1 0 0 {} {date} {label}\n",
                entry.stamp.size
            ));
            next.0.insert(label, entry);
        }
        *self = next;
        lines
    }
}

impl Window {
    pub(crate) async fn serve<F, Fut>(
        self,
        mut send: F,
        closed: impl Future<Output = ()>,
    ) -> io::Result<()>
    where
        F: FnMut(Action) -> Fut,
        Fut: Future<Output = Result<Vec<Entry>, String>>,
    {
        let Self {
            root,
            listener,
            mut terminal,
        } = self;
        let listener = UnixListener::from_std(listener)?;
        // Some emulators exit after handing the window to a running instance.
        crate::thread_spawn::spawn_named("mc-terminal", move || terminal.wait())?;
        let mut listing = Listing::default();
        let mut opened = false;
        let startup = tokio::time::sleep(Duration::from_secs(15));
        tokio::pin!(startup, closed);
        loop {
            let (mut socket, _) = tokio::select! {
                _=&mut closed=>break,
                _=&mut startup, if !opened=>return Err(io::Error::other("Desktop terminal did not start MC")),
                conn=listener.accept()=>conn?,
            };
            let mut data = Vec::new();
            if !matches!(
                tokio::time::timeout(
                    Duration::from_secs(5),
                    (&mut socket).take(16384).read_to_end(&mut data)
                )
                .await,
                Ok(Ok(_))
            ) {
                continue;
            }
            let Ok(command) = serde_json::from_slice::<Request>(&data) else {
                continue;
            };
            let close = matches!(command, Request::Close);
            let result: Result<Reply, String> = match command {
                Request::Open => {
                    opened = true;
                    Ok(Reply::Ok)
                }
                Request::Close => Ok(Reply::Ok),
                Request::List => send(Action::List)
                    .await
                    .map(|items| Reply::List(listing.refresh(items))),
                Request::Get(name) => listing
                    .0
                    .get(&name)
                    .cloned()
                    .map(Reply::File)
                    .ok_or("Refresh the Herdr clipboard".into()),
                Request::Forget(name) => match listing.0.get(&name) {
                    None => Err("Unknown receipt".into()),
                    Some(entry) => send(Action::Remove(entry.path.clone())).await.map(|_| {
                        listing.0.remove(&name);
                        Reply::Ok
                    }),
                },
                Request::Add(name, path, stamp) => {
                    if !extfs::is_receipt(&path, &stamp) || !crate::file_transfer::valid_name(&name)
                    {
                        Err("Invalid clipboard file".into())
                    } else {
                        send(Action::Add(path.clone(), stamp.clone()))
                            .await
                            .map(|_| {
                                listing.0.insert(
                                    name,
                                    Entry {
                                        sequence: 0,
                                        path,
                                        stamp,
                                        date: String::new(),
                                    },
                                );
                                Reply::Ok
                            })
                    }
                }
            };
            let bytes = serde_json::to_vec(&result)?;
            let _ = tokio::time::timeout(Duration::from_secs(5), socket.write_all(&bytes)).await;
            if close {
                break;
            }
        }
        drop(root);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn receipt(number: u64, name: &str) -> Entry {
        Entry {
            sequence: number,
            path: PathBuf::from(format!("/cache/{number}/{name}")),
            stamp: Stamp::new(&fs::metadata(env!("CARGO_MANIFEST_DIR")).unwrap()),
            date: "2026-12-29 17:26:37".into(),
        }
    }

    #[test]
    fn versioned_names_never_retarget_a_cached_movement() {
        let mut listing = Listing::default();
        let first = receipt(1, "a b.pdf");
        let later = receipt(2, "a b.pdf");
        let rows = listing.refresh(vec![first.clone(), later.clone(), receipt(3, "#2 a b.pdf")]);
        assert!(rows.contains("12-29-2026 17:26:37 a b.pdf\n"));
        assert_eq!(listing.0.len(), 3);
        assert_eq!(listing.0["a b.pdf"].path, first.path);
        assert_eq!(listing.0["#2 a b.pdf"].path, later.path);
        listing.refresh(vec![later.clone()]);
        assert!(!listing.0.contains_key("a b.pdf"));
        assert_eq!(listing.0["#2 a b.pdf"].path, later.path);
    }

    #[test]
    fn extfs_listing_rejects_line_breaks_and_hidden_names() {
        let mut listing = Listing::default();
        assert!(listing
            .refresh(vec![receipt(1, "a\nb"), receipt(2, ".hidden")])
            .is_empty());
    }
}
