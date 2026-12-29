//! Bounded file transfers on the existing JSON socket and endpoint controls.
//! Only the sender opens the source. The desktop never interprets a remote path.
use serde::{Deserialize, Serialize};

pub(crate) mod browser;
pub(crate) mod receive;

pub(crate) const PART_KIND: &str = "file.part.v1";
pub(crate) const ACK_KIND: &str = "file.ack.v1";
pub(crate) const MAX_BYTES: u64 = 100 * 1024 * 1024;
pub(crate) const CHUNK_BYTES: usize = 192 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct FilePart {
    /// Optional public pane ID on this endpoint. Only used for desktop notification routing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_pane_id: Option<String>,
    /// Unique 32-character lowercase hex identifier for this file.
    pub transfer_id: String,
    /// Zero-based part number, acknowledged before the next part is sent.
    pub index: u32,
    /// A single visible file name without path components.
    pub name: String,
    /// Total length in bytes, at most 100 MiB.
    pub size: u64,
    /// Standard base64 of 192 KiB (or the remaining bytes for the final part).
    pub data: String,
    /// Lowercase hex SHA-256 of the entire file, only on the last part.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct FileAck {
    pub transfer_id: String,
    pub index: u32,
    pub clipboard: bool,
    pub error: Option<String>,
}

fn is_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

pub(crate) fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('.')
        && name.trim() == name
        && !name.chars().any(|c| {
            c.is_control()
                || matches!(c, '/' | '\\' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
        })
}

impl FilePart {
    pub(crate) fn validate(&self) -> Result<(), String> {
        if !is_hex(&self.transfer_id, 32) || !valid_name(&self.name) || self.size > MAX_BYTES {
            return Err("Invalid file name, transfer ID or size".into());
        }
        if self.source_pane_id.as_deref().is_some_and(|id| {
            id.is_empty() || id.len() > 128 || !id.bytes().all(|b| b.is_ascii_graphic())
        }) {
            return Err("Invalid source pane ID".into());
        }
        let offset = u64::from(self.index) * CHUNK_BYTES as u64;
        if offset != 0 && offset >= self.size {
            return Err("File part starts past the end of the file".into());
        }
        let remaining = self.size - offset;
        let count = remaining.min(CHUNK_BYTES as u64) as usize;
        if self.data.len() != count.div_ceil(3) * 4 {
            return Err("Unexpected file part length".into());
        }
        match (&self.sha256, remaining <= CHUNK_BYTES as u64) {
            (None, false) => Ok(()),
            (Some(hash), true) if is_hex(hash, 64) => Ok(()),
            _ => Err("Expected a SHA-256 digest on the final part only".into()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_a_single_visible_name_is_allowed() {
        for name in [
            "",
            ".",
            "..",
            ".env",
            "a/b",
            "a\\b",
            "a\0b",
            "a\n",
            "a\u{202e}pdf",
            " name",
        ] {
            assert!(!valid_name(name));
        }
        assert!(valid_name("dowód nr 2.pdf"));
        assert!(!valid_name(&"a".repeat(256)));
    }

    #[test]
    fn advertised_size_determines_part_boundaries() {
        let mut part = FilePart {
            source_pane_id: None,
            transfer_id: "a".repeat(32),
            index: 0,
            name: "file.md".into(),
            size: 0,
            data: String::new(),
            sha256: Some("0".repeat(64)),
        };
        assert!(part.validate().is_ok());
        part.index = u32::MAX;
        assert!(part.validate().is_err());
        part.index = 0;
        part.size = CHUNK_BYTES as u64 + 1;
        part.data = "a".repeat(CHUNK_BYTES / 3 * 4);
        assert!(part.validate().is_err());
        part.sha256 = None;
        assert!(part.validate().is_ok());
        part.index = 1;
        part.data = "YQ==".into();
        assert!(part.validate().is_err());
        part.sha256 = Some("b".repeat(64));
        assert!(part.validate().is_ok());
        part.size -= 1;
        assert!(part.validate().is_err());
    }
}
