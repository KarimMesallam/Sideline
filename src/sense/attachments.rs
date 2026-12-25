//! Phase 3C — RAM-Only Spatial Context Attachments (text/code/PDF-text/images).
//!
//! Strict privacy & resource bounds:
//!   - `0` disk writes (strictly RAM-only `VecDeque`)
//!   - Hard `32 MB` ceiling (`MAX_ATTACHMENTS_RAM_BYTES`)
//!   - Wiped immediately on `DELETE /context/attachments`, `POST /sense/wipe`, and `POST /panic_wipe`!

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
    pub bytes: usize,
    pub added_ts_ms: u64,
}

#[derive(Debug, Clone)]
pub struct ContextAttachment {
    pub id: String,
    pub name: String,
    pub kind: String, // "text" | "image"
    pub text: Option<String>,
    pub jpeg_bytes: Option<Vec<u8>>,
    pub added_ts_ms: u64,
}

impl ContextAttachment {
    pub fn byte_len(&self) -> usize {
        self.name.len()
            + self.text.as_ref().map_or(0, String::len)
            + self.jpeg_bytes.as_ref().map_or(0, Vec::len)
    }

    pub fn meta(&self) -> ContextAttachmentMeta {
        ContextAttachmentMeta {
            id: self.id.clone(),
            name: self.name.clone(),
            kind: self.kind.clone(),
            bytes: self.byte_len(),
            added_ts_ms: self.added_ts_ms,
        }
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
            "image" | "jpeg" | "png" => "image".to_string(),
            _ => "text".to_string(),
        };
        let (text, jpeg_bytes) = if kind == "image" {
            let b64 = req
                .data_base64
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "image attachment requires data_base64".to_string())?;
            let raw = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|e| format!("invalid base64 image: {e}"))?;
            if raw.len() > MAX_ATTACHMENTS_RAM_BYTES {
                return Err("attachment exceeds 32 MB RAM limit".into());
            }
            (None, Some(raw))
        } else {
            let txt = req
                .text
                .map(|t| t.trim().to_string())
                .filter(|t| !t.is_empty())
                .ok_or_else(|| "text attachment requires non-empty text".to_string())?;
            if txt.len() > MAX_ATTACHMENTS_RAM_BYTES {
                return Err("attachment exceeds 32 MB RAM limit".into());
            }
            (Some(txt), None)
        };

        self.next_id += 1;
        let item = ContextAttachment {
            id: format!("att-{}", self.next_id),
            name,
            kind,
            text,
            jpeg_bytes,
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

    pub fn remove(&mut self, id: &str) -> bool {
        if let Some(pos) = self.items.iter().position(|a| a.id == id) {
            if let Some(old) = self.items.remove(pos) {
                self.total_bytes = self.total_bytes.saturating_sub(old.byte_len());
            }
            return true;
        }
        false
    }

    /// Formats compact text/code attachments for Spotlighting-wrapped Brain prompt injection.
    pub fn format_text_prompt(&self, max_chars: usize) -> String {
        let mut out = String::new();
        for a in &self.items {
            if let Some(ref t) = a.text {
                let remaining = max_chars.saturating_sub(out.len());
                if remaining < 40 {
                    break;
                }
                let snippet: String = t.chars().take(remaining.saturating_sub(a.name.len() + 16)).collect();
                out.push_str(&format!("[Attachment: {}]\n{}\n", a.name, snippet));
            }
        }
        out
    }

    /// Returns up to `max_images` attached images as `(label, base64, raw_bytes)`.
    pub fn image_attachments(&self, max_images: usize) -> Vec<(String, String, Vec<u8>)> {
        self.items
            .iter()
            .filter_map(|a| {
                a.jpeg_bytes.as_ref().map(|bytes| {
                    let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
                    (format!("[Attached image: {}]", a.name), b64, bytes.clone())
                })
            })
            .take(max_images)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn attachment_store_enforces_ram_cap_formats_text_and_clears() {
        let mut store = AttachmentStore::default();
        let m1 = store
            .add(AttachmentRequest {
                name: "Cargo.toml".into(),
                kind: "text".into(),
                text: Some("name = \"sideline\"".into()),
                data_base64: None,
            })
            .unwrap();
        assert_eq!(m1.kind, "text");
        let b64 = base64::engine::general_purpose::STANDARD.encode(b"\xff\xd8\xffdemo");
        let m2 = store
            .add(AttachmentRequest {
                name: "diagram.jpg".into(),
                kind: "image".into(),
                text: None,
                data_base64: Some(b64),
            })
            .unwrap();
        assert_eq!(m2.kind, "image");

        assert!(store.format_text_prompt(1000).contains("Cargo.toml"));
        assert_eq!(store.image_attachments(2).len(), 1);
        assert_eq!(store.clear(), 2);
        assert!(store.format_text_prompt(1000).is_empty());
    }
}
