//! Send bytes from this host. Only the basename is visible to the receiving client.
use std::io::{self, Read};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::{engine::general_purpose::STANDARD, Engine};
use sha2::{Digest, Sha256};

use crate::api::client::{parse_response_value, ApiClient};
use crate::api::schema::{Method, Request, ResponseResult};
use crate::file_transfer::{valid_name, FilePart, CHUNK_BYTES, MAX_BYTES};

const REQUEST_ID: &str = "cli:file:send";
const TIMEOUT: Duration = Duration::from_secs(20);
const USAGE: &str = "usage: herdr file send [--from-pane <pane_id>] [--] <path>...";

pub(super) fn run_file_command(args: &[String]) -> io::Result<i32> {
    let Some((verb, paths)) = args.split_first() else {
        eprintln!("{USAGE}");
        return Ok(2);
    };
    if verb == "help" {
        println!("{USAGE}");
        return Ok(0);
    }
    let (explicit, paths) = match paths {
        [flag, id, rest @ ..]
            if flag == "--from-pane" && !id.is_empty() && !id.starts_with('-') =>
        {
            (Some(id.clone()), rest)
        }
        _ => (None, paths),
    };
    let paths = match paths.split_first() {
        Some((separator, tail)) if separator == "--" => tail,
        _ if paths.iter().any(|arg| arg.starts_with('-')) => &[],
        _ => paths,
    };
    if verb != "send" || paths.is_empty() {
        eprintln!("{USAGE}");
        return Ok(2);
    }

    let client = ApiClient::local();
    let status = client
        .status_with_timeout(TIMEOUT)
        .map_err(|err| super::map_server_not_running_or_io(err, REQUEST_ID, &client))?;
    super::check_protocol(status.protocol, REQUEST_ID)?;
    if !status.capabilities.is_some_and(|caps| caps.file_send) {
        eprintln!("This Herdr server does not support file transfers.");
        return Ok(1);
    }

    let pane = explicit
        .or_else(super::target::caller_pane_id)
        .or_else(|| codex_pane(&client));
    for path in paths {
        let (file, name, size) = match open_source(Path::new(path)) {
            Ok(source) => source,
            Err(err) => {
                eprintln!("Cannot send {path:?}. {err}");
                return Ok(1);
            }
        };
        let copied = match stream_file(file, name, size, |mut part| {
            part.source_pane_id.clone_from(&pane);
            send_part(&client, part)
        }) {
            Ok(copied) => copied,
            Err(err) if super::server_not_running_was_reported(&err) => return Err(err),
            Err(err) => {
                eprintln!("Cannot send {name:?}. {err}");
                return Ok(1);
            }
        };
        let outcome = if copied {
            "copied to desktop clipboard"
        } else {
            "saved on desktop, clipboard unchanged"
        };
        println!("Sent {name} ({size} bytes), {outcome}.");
    }
    Ok(0)
}

// Shared agent daemons may not inherit the terminal environment. Use a
// registered session only when it identifies exactly one pane. Do not send
// the thread ID to the desktop or infer a source from focus or a shared cwd.
fn codex_pane(client: &ApiClient) -> Option<String> {
    let thread = std::env::var("CODEX_THREAD_ID")
        .ok()
        .filter(|s| !s.is_empty())?;
    let request = Request {
        id: "cli:file:origin".into(),
        method: Method::AgentList(Default::default()),
    };
    let response = client
        .request_value_with_timeout(&request, Duration::from_secs(2))
        .and_then(parse_response_value)
        .ok()?;
    let ResponseResult::AgentList { agents } = response.result else {
        return None;
    };
    session_pane(&thread, &agents)
}

fn session_pane(thread: &str, agents: &[crate::api::schema::AgentInfo]) -> Option<String> {
    let mut matched = agents.iter().filter(|agent| {
        agent.agent_session.as_ref().is_some_and(|s| {
            s.agent == "codex"
                && s.kind == crate::agent_resume::AgentSessionRefKind::Id
                && s.value == thread
        })
    });
    let first = matched.next()?;
    matched.next().is_none().then(|| first.pane_id.clone())
}

fn open_source(path: &Path) -> io::Result<(std::fs::File, &str, u64)> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| valid_name(name))
        .ok_or_else(|| io::Error::other("Unsupported file name."))?;
    if !path.symlink_metadata()?.is_file() {
        return Err(io::Error::other("Select a regular file."));
    }
    let file = crate::platform::open_file_for_transfer(path)?;
    let info = file.metadata()?;
    if !info.is_file() {
        return Err(io::Error::other("Select a regular file."));
    }
    if info.len() > MAX_BYTES {
        return Err(io::Error::other(format!(
            "Maximum file size is {MAX_BYTES} bytes."
        )));
    }
    Ok((file, name, info.len()))
}

fn stream_file(
    mut source: impl Read,
    name: &str,
    size: u64,
    mut send: impl FnMut(FilePart) -> io::Result<bool>,
) -> io::Result<bool> {
    // Keep distinct IDs even if a coarse system clock returns the same instant.
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let micros = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_micros();
    let transfer_id = format!(
        "{:08x}{micros:016x}{:08x}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let mut buffer = vec![0; CHUNK_BYTES];
    let mut remaining = size;
    let mut hasher = Sha256::new();
    let mut index = 0;
    loop {
        let count = remaining.min(CHUNK_BYTES as u64) as usize;
        source.read_exact(&mut buffer[..count])?;
        remaining -= count as u64;
        hasher.update(&buffer[..count]);
        let mut part = FilePart {
            source_pane_id: None,
            transfer_id: transfer_id.clone(),
            index,
            name: name.into(),
            size,
            data: STANDARD.encode(&buffer[..count]),
            sha256: None,
        };
        if remaining == 0 {
            if source.read(&mut [0])? != 0 {
                return Err(io::Error::other("File grew during transfer."));
            }
            part.sha256 = Some(format!("{:x}", hasher.finalize()));
            return send(part);
        }
        // One in-flight part bounds memory and avoids retrying an ambiguous write.
        send(part)?;
        index += 1;
    }
}

fn send_part(client: &ApiClient, part: FilePart) -> io::Result<bool> {
    let expected_id = part.transfer_id.clone();
    let expected_index = part.index;
    let request = Request {
        id: REQUEST_ID.into(),
        method: Method::FileSend(part),
    };
    let response = client
        .request_value_with_timeout(&request, TIMEOUT)
        .and_then(parse_response_value)
        .map_err(|err| super::map_server_not_running_or_io(err, REQUEST_ID, client))?;
    match response.result {
        ResponseResult::FileSent {
            transfer_id,
            index,
            clipboard,
        } if response.id == REQUEST_ID && transfer_id == expected_id && index == expected_index => {
            Ok(clipboard)
        }
        _ => Err(io::Error::other(
            "Unexpected file transfer acknowledgement.",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_unique_registered_codex_thread_can_supply_the_source_pane() {
        let agent: crate::api::schema::AgentInfo = serde_json::from_value(serde_json::json!({
            "terminal_id": "t1", "pane_id": "w1:p1", "workspace_id":"w1", "tab_id":"w1:t1",
            "agent_status":"working", "focused": false, "revision":1,
            "agent_session":{"source":"herdr:codex", "agent":"codex","kind":"id","value":"thread-A"}
        }))
        .unwrap();
        assert_eq!(
            session_pane("thread-A", std::slice::from_ref(&agent)).as_deref(),
            Some("w1:p1")
        );
        assert!(session_pane("thread-B", std::slice::from_ref(&agent)).is_none());
        let mut other = agent.clone();
        other.pane_id = "w1:p2".into();
        other.focused = true;
        assert!(session_pane("thread-A", &[agent, other]).is_none());
    }

    #[test]
    fn sends_one_digest_on_the_last_part_including_empty_files() {
        for size in [0, 1, CHUNK_BYTES, CHUNK_BYTES + 1, CHUNK_BYTES * 2] {
            let input = vec![0xff; size];
            let mut chunks = Vec::new();
            assert!(stream_file(&input[..], "x.pdf", size as u64, |part| {
                let copied = part.sha256.is_some();
                chunks.push(part);
                Ok(copied)
            })
            .unwrap());
            assert_eq!(chunks.len(), size.div_ceil(CHUNK_BYTES).max(1));
            let mut decoded = Vec::new();
            for (index, part) in chunks.iter().enumerate() {
                part.validate().unwrap();
                assert_eq!(part.name, "x.pdf");
                assert_eq!(part.size, size as u64);
                assert_eq!(part.index, index as u32);
                assert_eq!(part.transfer_id.len(), 32);
                assert_eq!(part.transfer_id, chunks[0].transfer_id);
                assert_eq!(part.sha256.is_some(), index + 1 == chunks.len());
                decoded.extend(STANDARD.decode(&part.data).unwrap());
            }
            assert_eq!(decoded, input);
            assert_eq!(
                chunks.last().unwrap().sha256,
                Some(format!("{:x}", Sha256::digest(input)))
            );
        }
    }

    #[test]
    fn changing_length_never_commits_a_file() {
        for declared in [1, 3] {
            assert!(
                stream_file(&b"ab"[..], "a.md", declared, |_| panic!("unexpected send")).is_err()
            );
        }
    }

    #[test]
    fn failed_ack_stops_the_stream() {
        let input = vec![1; CHUNK_BYTES + 1];
        let mut attempts = 0;
        assert!(stream_file(&input[..], "a.md", input.len() as u64, |_| {
            attempts += 1;
            Err(io::Error::other("disconnected"))
        })
        .is_err());
        assert_eq!(attempts, 1);
    }
}
