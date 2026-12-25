//! Phase 3C — RAM-Only Spatial Context Attachments (text/code/PDF-text/images).
//!
//! Strict privacy & resource bounds:
//!   - `0` disk writes (strictly RAM-only `VecDeque`)
//!   - Hard `32 MB` ceiling (`MAX_ATTACHMENTS_RAM_BYTES`)
//!   - Validated image magic bytes (`image/jpeg`, `image/png`, `image/webp`)
//!   - Time-scoped wipe on `POST /sense/wipe` (`last_seconds`) and full clear on `POST /panic_wipe`!

use crate::sense::memory::now_epoch_ms;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::VecDeque;

pub const MAX_ATTACHMENTS_RAM_BYTES: usize = 32 * 1024 * 1024;
const MAX_ATTACHMENTS_COUNT: usize = 16;

#[derive(Debug, Clone, Deserialize)]
pub struct AttachmentRequest {
    pub name: String,
    #[serde(default = "default_kind")]
    pub kind: String, // "text" | "image"
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub data_base64: Option<String>,
}

fn default_kind() -> String {
    "text".into()
}

#[derive(Debug, Clone, Serialize)]
pub struct ContextAttachmentMeta {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub mime: String,
    pub bytes: usize,
    pub added_ts_ms: u64,
}

#[derive(Debug, Clone)]
pub struct ContextAttachment {
    pub id: String,
    pub name: String,
    pub kind: String, // "text" | "image"
    pub mime: String,
    pub text: Option<String>,
    pub image_bytes: Option<Vec<u8>>,
    pub added_ts_ms: u64,
}

impl ContextAttachment {
    pub fn byte_len(&self) -> usize {
        self.name.len()
            + self.text.as_ref().map_or(0, String::len)
            + self.image_bytes.as_ref().map_or(0, Vec::len)
    }

    pub fn meta(&self) -> ContextAttachmentMeta {
        ContextAttachmentMeta {
            id: self.id.clone(),
            name: self.name.clone(),
            kind: self.kind.clone(),
            mime: self.mime.clone(),
            bytes: self.byte_len(),
            added_ts_ms: self.added_ts_ms,
        }
    }
}

fn detect_image_mime(raw: &[u8]) -> Option<&'static str> {
    if raw.len() >= 3 && raw[0] == 0xFF && raw[1] == 0xD8 && raw[2] == 0xFF {
        Some("image/jpeg")
    } else if raw.len() >= 8 && &raw[..8] == b"\x89PNG\r\n\x1a\n" {
        Some("image/png")
    } else if raw.len() >= 12 && &raw[..4] == b"RIFF" && &raw[8..12] == b"WEBP" {
        Some("image/webp")
    } else {
        None
    }
}

#[derive(Default)]
pub struct AttachmentStore {
    next_id: u64,
    items: VecDeque<ContextAttachment>,
    total_bytes: usize,
}

impl AttachmentStore {
    pub fn add(&mut self, req: AttachmentRequest) -> Result<ContextAttachmentMeta, String> {
        let name = req.name.trim().chars().take(120).collect::<String>();
        if name.is_empty() {
            return Err("attachment name cannot be empty".into());
        }
        let kind = match req.kind.trim().to_ascii_lowercase().as_str() {
            "image" | "jpeg" | "jpg" | "png" | "webp" => "image".to_string(),
            _ => "text".to_string(),
        };
        let (mime, text, image_bytes) = if kind == "image" {
            let b64 = req
                .data_base64
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "image attachment requires data_base64".to_string())?;
            let raw = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|e| format!("invalid base64 image: {e}"))?;
            if raw.len().saturating_add(name.len()) > MAX_ATTACHMENTS_RAM_BYTES {
                return Err("attachment exceeds 32 MB RAM limit".into());
            }
            let detected = detect_image_mime(&raw)
                .ok_or_else(|| "unsupported image bytes (expected valid JPEG, PNG, or WebP)".to_string())?;
            (detected.to_string(), None, Some(raw))
        } else {
            let txt = req
                .text
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .ok_or_else(|| "text attachment requires non-empty text".to_string())?;
            if txt.len().saturating_add(name.len()) > MAX_ATTACHMENTS_RAM_BYTES {
                return Err("attachment exceeds 32 MB RAM limit".into());
            }
            ("text/plain".to_string(), Some(txt), None)
        };

        self.next_id += 1;
        let item = ContextAttachment {
            id: format!("att-{}", self.next_id),
            name,
            kind,
            mime,
            text,
            image_bytes,
            added_ts_ms: now_epoch_ms(),
        };
        let item_sz = item.byte_len();
        while (self.total_bytes + item_sz > MAX_ATTACHMENTS_RAM_BYTES || self.items.len() >= MAX_ATTACHMENTS_COUNT)
            && !self.items.is_empty()
        {
            if let Some(old) = self.items.pop_front() {
                self.total_bytes = self.total_bytes.saturating_sub(old.byte_len());
            }
        }
        let meta = item.meta();
        self.total_bytes += item_sz;
        self.items.push_back(item);
        Ok(meta)
    }

    pub fn list_json(&self) -> Value {
        let metas: Vec<ContextAttachmentMeta> = self.items.iter().map(ContextAttachment::meta).collect();
        json!({
            "ok": true,
            "count": metas.len(),
            "ram_bytes": self.total_bytes,
            "max_ram_bytes": MAX_ATTACHMENTS_RAM_BYTES,
            "attachments": metas,
        })
    }

    pub fn clear(&mut self) -> usize {
        let n = self.items.len();
        self.items.clear();
        self.total_bytes = 0;
        n
    }

    /// Time-scoped wipe: removes attachments added in the last `last_seconds` (or all if `None`).
    pub fn wipe(&mut self, last_seconds: Option<u64>, now_ms: u64) -> usize {
        let Some(secs) = last_seconds else {
            return self.clear();
        };
        let cutoff = now_ms.saturating_sub(secs.saturating_mul(1000));
        let before = self.items.len();
        self.items.retain(|a| a.added_ts_ms < cutoff);
        self.total_bytes = self.items.iter().map(ContextAttachment::byte_len).sum();
        before.saturating_sub(self.items.len())
    }

    pub fn remove(&mut self, id: &str) -> bool {
        if let Some(pos) = self.items.iter().position(|a| a.id == id) {
            if let Some(old) = self.items.remove(pos) {
                self.total_bytes = self.total_bytes.saturating_sub(old.byte_len());
            }
            return true;
        }
        false
    }

    /// Formats compact text/code attachments bounded strictly in UTF-8 bytes (`<= max_bytes`).
    pub fn format_text_prompt(&self, max_bytes: usize) -> String {
        let mut out = String::new();
        for a in &self.items {
            if let Some(ref t) = a.text {
                let header_overhead = a.name.len() + 20;
                let remaining = max_bytes.saturating_sub(out.len());
                if remaining <= header_overhead {
                    break;
                }
                let budget = remaining - header_overhead;
                let cut = t
                    .char_indices()
                    .take_while(|&(idx, ch)| idx + ch.len_utf8() <= budget)
                    .last()
                    .map(|(idx, ch)| idx + ch.len_utf8())
                    .unwrap_or(0);
                out.push_str(&format!("[Attachment: {}]\n{}\n", a.name, &t[..cut]));
            }
        }
        out
    }

    /// Returns up to `max_images` NEWEST attached images as `(label, mime, base64, raw_bytes)`.
    pub fn image_attachments(&self, max_images: usize) -> Vec<(String, String, String, Vec<u8>)> {
        let mut out: Vec<_> = self
            .items
            .iter()
            .rev()
            .filter_map(|a| {
                a.image_bytes.as_ref().map(|bytes| {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
                    (
                        format!("[Attached image: {}]", a.name),
                        a.mime.clone(),
                        b64,
                        bytes.clone(),
                    )
                })
            })
            .take(max_images)
            .collect();
        out.reverse();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachment_store_validates_image_mime_respects_time_wipe_and_clears() {
        let mut store = AttachmentStore::default();
        let m1 = store
            .add(AttachmentRequest {
                name: "Cargo.toml".into(),
                kind: "text".into(),
                text: Some("name = \"sideline\"".into()),
                data_base64: None,
            })
            .unwrap();
        assert_eq!(m1.mime, "text/plain");

        // PNG magic bytes detected as image/png (never mislabeled as JPEG!)
        let png_b64 = base64::engine::general_purpose::STANDARD.encode(b"\x89PNG\r\n\x1a\nrest");
        let m2 = store
            .add(AttachmentRequest {
                name: "diagram.png".into(),
                kind: "png".into(),
                text: None,
                data_base64: Some(png_b64),
            })
            .unwrap();
        assert_eq!(m2.mime, "image/png");

        // Non-image garbage rejected
        let bad_b64 = base64::engine::general_purpose::STANDARD.encode(b"not an image");
        assert!(store
            .add(AttachmentRequest {
                name: "fake.png".into(),
                kind: "image".into(),
                text: None,
                data_base64: Some(bad_b64),
            })
            .is_err());

        // Time-scoped wipe preserves older attachments
        store.items[0].added_ts_ms = 1_000;
        store.items[1].added_ts_ms = 95_000;
        assert_eq!(store.wipe(Some(30), 100_000), 1);
        assert_eq!(store.items.len(), 1);
        assert_eq!(store.items[0].name, "Cargo.toml");
        assert_eq!(store.clear(), 1);
    }
}
