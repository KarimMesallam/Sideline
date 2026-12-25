//! Phase 3 (v0.3) — Non-Roaming DPAPI Encrypted Multi-Step Task Checkpoints.
//!
//! Privacy contract (reconciled with Sideline's RAM-only goal):
//!   - Disabled (`0` disk writes) during read-only Q&A / v0.2 mode.
//!   - Strict metadata-only schema: NEVER stores screenshots, audio, transcripts, OCR, or typed secrets.
//!   - Encrypted with Windows DPAPI (`CryptProtectData`, user-scoped non-roaming) in
//!     `%LOCALAPPDATA%\sideline\runs\<run_id>.dpapi`.
//!   - Hard 15-minute TTL, immediate delete on completion/cancel/Panic Wipe, and automatic
//!     startup crash-sweep (purges expired files; remaining runs require explicit Resume/Discard).

#![allow(dead_code)]

use crate::sense::memory::now_epoch_ms;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub const CHECKPOINT_TTL_MS: u64 = 15 * 60 * 1000; // 15 minutes hard ceiling
const MAX_CHECKPOINTS: usize = 16;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RunCheckpoint {
    pub run_id: String,
    pub goal_label: String,
    pub step_index: usize,
    pub total_steps: usize,
    pub step_kinds: Vec<String>,
    pub created_ts_ms: u64,
    pub expires_ts_ms: u64,
}

impl RunCheckpoint {
    pub fn new(run_id: impl Into<String>, goal_label: impl Into<String>, step_kinds: Vec<String>) -> Self {
        let now = now_epoch_ms();
        let clean_id: String = run_id
            .into()
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
            .take(40)
            .collect();
        let clean_goal: String = goal_label.into().chars().take(120).collect();
        Self {
            run_id: if clean_id.is_empty() { format!("run-{now}") } else { clean_id },
            goal_label: clean_goal,
            step_index: 0,
            total_steps: step_kinds.len(),
            step_kinds,
            created_ts_ms: now,
            expires_ts_ms: now.saturating_add(CHECKPOINT_TTL_MS),
        }
    }

    pub fn is_expired(&self, now_ms: u64) -> bool {
        now_ms >= self.expires_ts_ms
    }
}

pub struct CheckpointStore {
    dir: PathBuf,
}

impl CheckpointStore {
    pub fn new_default() -> Self {
        let dir = if let Ok(local) = std::env::var("LOCALAPPDATA")
            && !local.trim().is_empty()
        {
            PathBuf::from(local).join("sideline").join("runs")
        } else {
            crate::config::VisualConfig::default_path()
                .parent()
                .map(|p| p.join("runs"))
                .unwrap_or_else(|| PathBuf::from("runs"))
        };
        Self { dir }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_dir(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn sanitize_run_id(raw: &str) -> Result<String, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.len() > 40 {
            return Err("invalid run_id: length must be 1..=40".into());
        }
        if !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err("invalid run_id: only ASCII [A-Za-z0-9_-] permitted".into());
        }
        Ok(trimmed.to_string())
    }

    fn path_for(&self, clean_run_id: &str) -> PathBuf {
        self.dir.join(format!("{clean_run_id}.dpapi"))
    }

    pub fn save(&mut self, cp: &RunCheckpoint) -> Result<RunCheckpoint, String> {
        let now = now_epoch_ms();
        let clean_id = Self::sanitize_run_id(&cp.run_id)?;
        if cp.is_expired(now) {
            return Err("refusing to persist already-expired checkpoint".into());
        }
        let _ = self.sweep_expired();
        let existing = self.list_valid();
        let already_exists = existing.iter().any(|c| c.run_id == clean_id);
        if !already_exists && existing.len() >= MAX_CHECKPOINTS {
            return Err(format!("checkpoint limit ({MAX_CHECKPOINTS}) reached; clear old runs first"));
        }
        // Strictly clamp TTL to 15 minutes max & sanitize metadata fields server-side!
        let max_exp = now.saturating_add(CHECKPOINT_TTL_MS);
        let total = cp.total_steps.min(32);
        let sanitized = RunCheckpoint {
            run_id: clean_id.clone(),
            goal_label: cp.goal_label.trim().chars().take(120).collect(),
            step_index: cp.step_index.min(total),
            total_steps: total,
            step_kinds: cp
                .step_kinds
                .iter()
                .take(32)
                .map(|s| s.trim().chars().take(32).collect())
                .collect(),
            created_ts_ms: cp.created_ts_ms.min(now),
            expires_ts_ms: cp.expires_ts_ms.min(max_exp),
        };
        fs::create_dir_all(&self.dir).map_err(|e| format!("create runs dir: {e}"))?;
        let plain = serde_json::to_vec(&sanitized).map_err(|e| format!("serialize checkpoint: {e}"))?;
        let protected = protect_bytes(&plain)?;
        let path = self.path_for(&clean_id);
        write_owner_only(&path, &protected).map_err(|e| format!("write checkpoint: {e}"))?;
        Ok(sanitized)
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn load(&self, run_id: &str) -> Option<RunCheckpoint> {
        let clean_id = Self::sanitize_run_id(run_id).ok()?;
        let path = self.path_for(&clean_id);
        let raw = fs::read(&path).ok()?;
        let plain = unprotect_bytes(&raw).ok()?;
        let cp: RunCheckpoint = serde_json::from_slice(&plain).ok()?;
        if cp.is_expired(now_epoch_ms()) {
            let _ = fs::remove_file(&path);
            return None;
        }
        Some(cp)
    }

    pub fn delete(&self, run_id: &str) -> bool {
        Self::sanitize_run_id(run_id)
            .ok()
            .is_some_and(|clean| fs::remove_file(self.path_for(&clean)).is_ok())
    }

    /// Startup crash-sweep: deletes every expired or corrupt `.dpapi` file and returns count purged.
    pub fn sweep_expired(&mut self) -> usize {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return 0;
        };
        let now = now_epoch_ms();
        let mut purged = 0usize;
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) != Some("dpapi") {
                continue;
            }
            let keep = fs::read(&p)
                .ok()
                .and_then(|raw| unprotect_bytes(&raw).ok())
                .and_then(|plain| serde_json::from_slice::<RunCheckpoint>(&plain).ok())
                .is_some_and(|cp| !cp.is_expired(now));
            if !keep && fs::remove_file(&p).is_ok() {
                purged += 1;
            }
        }
        purged
    }

    pub fn list_valid(&self) -> Vec<RunCheckpoint> {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        let now = now_epoch_ms();
        let mut out = Vec::new();
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) != Some("dpapi") {
                continue;
            }
            if let Ok(raw) = fs::read(&p)
                && let Ok(plain) = unprotect_bytes(&raw)
                && let Ok(cp) = serde_json::from_slice::<RunCheckpoint>(&plain)
                && !cp.is_expired(now)
            {
                out.push(cp);
            }
        }
        out.sort_by_key(|c| c.created_ts_ms);
        out
    }

    /// Immediate Panic Wipe: removes every checkpoint file on disk.
    pub fn wipe_all(&self) -> usize {
        let Ok(entries) = fs::read_dir(&self.dir) else {
            return 0;
        };
        let mut removed = 0usize;
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) == Some("dpapi")
                && fs::remove_file(&p).is_ok()
            {
                removed += 1;
            }
        }
        removed
    }
}

fn write_owner_only(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(path)?;
        f.write_all(bytes)
    }
    #[cfg(not(unix))]
    {
        fs::write(path, bytes)
    }
}

#[cfg(windows)]
fn protect_bytes(plain: &[u8]) -> Result<Vec<u8>, String> {
    use windows::Win32::Foundation::LocalFree;
    use windows::Win32::Security::Cryptography::{
        CryptProtectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: plain.len() as u32,
        pbData: plain.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(
            &in_blob,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
        .map_err(|e| format!("CryptProtectData: {e}"))?;
        let vec = if out_blob.pbData.is_null() || out_blob.cbData == 0 {
            Vec::new()
        } else {
            let slice = std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize);
            let v = slice.to_vec();
            let _ = LocalFree(Some(windows::Win32::Foundation::HLOCAL(out_blob.pbData as _)));
            v
        };
        if vec.is_empty() {
            return Err("DPAPI returned empty buffer".into());
        }
        Ok(vec)
    }
}

#[cfg(windows)]
fn unprotect_bytes(cipher: &[u8]) -> Result<Vec<u8>, String> {
    use windows::Win32::Foundation::LocalFree;
    use windows::Win32::Security::Cryptography::{
        CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN, CRYPT_INTEGER_BLOB,
    };
    let in_blob = CRYPT_INTEGER_BLOB {
        cbData: cipher.len() as u32,
        pbData: cipher.as_ptr() as *mut u8,
    };
    let mut out_blob = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(
            &in_blob,
            None,
            None,
            None,
            None,
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        )
        .map_err(|e| format!("CryptUnprotectData: {e}"))?;
        let vec = if out_blob.pbData.is_null() || out_blob.cbData == 0 {
            Vec::new()
        } else {
            let slice = std::slice::from_raw_parts(out_blob.pbData, out_blob.cbData as usize);
            let v = slice.to_vec();
            let _ = LocalFree(Some(windows::Win32::Foundation::HLOCAL(out_blob.pbData as _)));
            v
        };
        if vec.is_empty() {
            return Err("DPAPI returned empty buffer".into());
        }
        Ok(vec)
    }
}

#[cfg(not(windows))]
fn protect_bytes(plain: &[u8]) -> Result<Vec<u8>, String> {
    // Non-Windows fallback (owner-only 0o600 envelope; production DPAPI runs on Windows).
    let mut out = b"SLCP1".to_vec();
    out.extend(plain.iter().map(|b| b ^ 0x5A));
    Ok(out)
}

#[cfg(not(windows))]
fn unprotect_bytes(cipher: &[u8]) -> Result<Vec<u8>, String> {
    let body = cipher
        .strip_prefix(b"SLCP1")
        .ok_or_else(|| "invalid checkpoint envelope".to_string())?;
    Ok(body.iter().map(|b| b ^ 0x5A).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_checkpoint_roundtrip_expiry_sweep_and_panic_wipe() {
        let dir = std::env::temp_dir().join(format!("so-cp-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let mut store = CheckpointStore::with_dir(dir.clone());

        let cp = RunCheckpoint::new("task-1", "Fill shipping form", vec!["click".into(), "type".into()]);
        store.save(&cp).expect("save checkpoint");
        // Disk file must never contain plaintext goal text!
        let disk = fs::read(dir.join("task-1.dpapi")).unwrap();
        assert!(!String::from_utf8_lossy(&disk).contains("Fill shipping form"));

        let loaded = store.load("task-1").expect("load checkpoint");
        assert_eq!(loaded.goal_label, "Fill shipping form");
        assert_eq!(store.list_valid().len(), 1);

        // Expired checkpoint is purged by startup crash-sweep
        let mut expired = RunCheckpoint::new("task-old", "Old task", vec!["click".into()]);
        expired.expires_ts_ms = 1;
        let raw_exp = protect_bytes(&serde_json::to_vec(&expired).unwrap()).unwrap();
        fs::write(dir.join("task-old.dpapi"), raw_exp).unwrap();
        let purged = store.sweep_expired();
        assert_eq!(purged, 1);
        assert_eq!(store.list_valid().len(), 1);

        // Path-traversal / non-alphanumeric run_id (including "../foo"!) must be strictly rejected!
        let mut bad_id = RunCheckpoint::new("ok", "Goal", vec!["click".into()]);
        bad_id.run_id = "../foo".into();
        assert!(store.save(&bad_id).is_err());
        bad_id.run_id = "../..".into();
        assert!(store.save(&bad_id).is_err());

        let mut long_ttl = RunCheckpoint::new("ttl-check", "Goal", vec!["click".into()]);
        long_ttl.expires_ts_ms = u64::MAX;
        let saved = store.save(&long_ttl).unwrap();
        assert!(saved.expires_ts_ms <= now_epoch_ms() + CHECKPOINT_TTL_MS + 1000);
        let _ = store.delete("ttl-check");

        // Panic wipe removes every remaining checkpoint
        let wiped = store.wipe_all();
        assert_eq!(wiped, 1);
        assert!(store.list_valid().is_empty());
        let _ = fs::remove_dir_all(&dir);
    }
}
