//! Bounded RAM-only episodic screen memory with explicit app-session boundaries,
//! perceptual dHash deduplication, and consent-first privacy auto-pause filtering.
//!
//! Designed specifically to avoid Screenpipe's pitfalls:
//!   - Hard RAM ceiling (default 128 MB), zero disk writes by default
//!   - Explicit AppSession boundaries (never an unstructured flat OCR dump)
//!   - Monotonic KV-cache-friendly `<screen_timeline>` prompt formatting

#![cfg_attr(not(windows), allow(dead_code))]

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_MAX_RAM_BYTES: usize = 128 * 1024 * 1024;
pub const DEFAULT_RETENTION_SECS: u64 = 7200; // 2 hours tiered pyramid (0-5m full, 5-30m thinned, 30-120m 1/app), paused while idle
pub const DHASH_DEDUPE_MAX_DIST: u32 = 4;

pub const DEFAULT_PRIVACY_PATTERNS: &[&str] = &[
    "1password",
    "bitwarden",
    "keepass",
    "lastpass",
    "dashlane",
    "proton pass",
    "inprivate",
    "incognito",
    "private browsing",
    "windows security",
    "credential",
    "sign in to",
    "password",
];

pub fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Computes a 64-bit difference hash (dHash) from a 9x8 grayscale sample grid.
pub fn compute_dhash_9x8(luma_9x8: &[u8; 72]) -> u64 {
    let mut hash = 0u64;
    let mut bit = 0u32;
    for row in 0..8 {
        let base = row * 9;
        for col in 0..8 {
            if luma_9x8[base + col] > luma_9x8[base + col + 1] {
                hash |= 1u64 << bit;
            }
            bit += 1;
        }
    }
    hash
}

/// Hamming distance between two 64-bit dHashes.
pub fn dhash_distance(a: u64, b: u64) -> u32 {
    (a ^ b).count_ones()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SenseMode {
    AlwaysOn,
    OnDemand,
}

impl SenseMode {
    pub fn from_str_lossy(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "always_on" | "alwayson" | "on" => Self::AlwaysOn,
            _ => Self::OnDemand,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityKind {
    Idle,
    TextEdit,
    Scroll,
    TabSwitch,
    VideoPlayback,
    DrmBlackout,
}

impl ActivityKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::TextEdit => "text_edit",
            Self::Scroll => "scroll",
            Self::TabSwitch => "tab_switch",
            Self::VideoPlayback => "video_playback",
            Self::DrmBlackout => "drm_blackout",
        }
    }
}

/// Zero-GPU Tier-0 desktop activity classifier driven strictly by DXGI metadata
/// (`dirty_area_pct`, localized dirty bbox area, cadence, focus switch, and DRM flag).
pub fn classify_tier0_activity(
    focus_changed: bool,
    drm_blackout: bool,
    dirty_area_pct: f32,
    dirty_bbox_area_px: u64,
    repeating_video_ticks: u32,
) -> ActivityKind {
    if drm_blackout {
        return ActivityKind::DrmBlackout;
    }
    if focus_changed {
        return ActivityKind::TabSwitch;
    }
    if repeating_video_ticks >= 4 && dirty_bbox_area_px >= 40_000 {
        return ActivityKind::VideoPlayback;
    }
    if dirty_area_pct >= 18.0 {
        return ActivityKind::Scroll;
    }
    if dirty_area_pct >= 0.45 {
        return ActivityKind::TextEdit;
    }
    ActivityKind::Idle
}

#[derive(Debug, Clone, Serialize)]
pub struct EpisodeHit {
    pub ts_ms: u64,
    pub ago_s: u64,
    pub app_title: String,
    pub kind: String,
    pub summary: String,
    pub frame_id: Option<u64>,
    pub score: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct ScreenDelta {
    pub ts_ms: u64,
    pub kind: String, // "focus" | "visual" | "ocr" | "manual" | "video" | "drm_blackout"
    pub summary: String,
    pub dirty_area_pct: f32,
    pub frame_id: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AppSession {
    pub session_id: u64,
    pub hwnd: i64,
    pub app_title: String,
    pub start_ts_ms: u64,
    pub end_ts_ms: u64,
    pub deltas: Vec<ScreenDelta>,
}

#[derive(Debug, Clone)]
pub struct Keyframe {
    pub frame_id: u64,
    pub ts_ms: u64,
    pub app_title: String,
    pub width: u32,
    pub height: u32,
    pub dhash: u64,
    pub jpeg_bytes: Vec<u8>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SenseMetrics {
    pub mode: SenseMode,
    pub paused: bool,
    pub privacy_blocked: bool,
    pub drm_blackout: bool,
    pub activity: ActivityKind,
    pub active_app: String,
    pub user_idle_ms: u64,
    pub sessions: usize,
    pub keyframes: usize,
    pub ram_bytes: usize,
    pub max_ram_bytes: usize,
    pub dirty_events: u64,
    pub frames_captured: u64,
    pub frames_deduped: u64,
}

pub struct EpisodicMemory {
    pub mode: SenseMode,
    pub paused: bool,
    pub privacy_blocked: bool,
    pub drm_blackout: bool,
    pub activity: ActivityKind,
    pub active_app: String,
    pub active_hwnd: i64,
    pub user_idle_ms: u64,
    pub max_ram_bytes: usize,
    pub retention_ms: u64,
    pub privacy_patterns: Vec<String>,
    pub sessions: VecDeque<AppSession>,
    pub keyframes: VecDeque<Keyframe>,
    pub dirty_events: u64,
    pub frames_captured: u64,
    pub frames_deduped: u64,
    approx_bytes: usize,
    next_session_id: u64,
    next_frame_id: u64,
}

impl EpisodicMemory {
    pub fn new(mode: SenseMode, max_ram_bytes: usize, retention_secs: u64) -> Self {
        Self {
            mode,
            paused: false,
            privacy_blocked: false,
            drm_blackout: false,
            activity: ActivityKind::Idle,
            active_app: String::new(),
            active_hwnd: 0,
            user_idle_ms: 0,
            max_ram_bytes: max_ram_bytes.max(1024 * 1024),
            retention_ms: retention_secs.saturating_mul(1000).max(60_000),
            privacy_patterns: DEFAULT_PRIVACY_PATTERNS.iter().map(|s| (*s).to_string()).collect(),
            sessions: VecDeque::new(),
            keyframes: VecDeque::new(),
            dirty_events: 0,
            frames_captured: 0,
            frames_deduped: 0,
            approx_bytes: 0,
            next_session_id: 1,
            next_frame_id: 1,
        }
    }

    pub fn set_user_exclusions(&mut self, custom: &[String]) {
        let mut pats: Vec<String> = DEFAULT_PRIVACY_PATTERNS
            .iter()
            .map(|s| (*s).to_string())
            .collect();
        for c in custom {
            let clean = c.trim().to_ascii_lowercase();
            if !clean.is_empty() && !pats.iter().any(|p| p == &clean) {
                pats.push(clean);
            }
        }
        self.privacy_patterns = pats;
    }

    pub fn is_title_private(&self, title: &str) -> bool {
        let lower = title.to_ascii_lowercase();
        self.privacy_patterns.iter().any(|p| !p.is_empty() && lower.contains(p.as_str()))
    }

    /// Records a foreground window/focus change, opening a new explicit AppSession boundary
    /// whenever the active window or title changes. Returns `true` if capture is permitted.
    pub fn record_focus(&mut self, hwnd: i64, app_title: &str, ts_ms: u64) -> bool {
        self.active_hwnd = hwnd;
        self.active_app = app_title.to_string();
        self.privacy_blocked = self.is_title_private(app_title);
        if self.paused || self.privacy_blocked || app_title.trim().is_empty() {
            return false;
        }
        let same_as_tail = self
            .sessions
            .back()
            .is_some_and(|s| s.hwnd == hwnd && s.app_title == app_title);
        if same_as_tail {
            if let Some(last) = self.sessions.back_mut() {
                last.end_ts_ms = ts_ms;
            }
        } else {
            let sid = self.next_session_id;
            self.next_session_id += 1;
            let session = AppSession {
                session_id: sid,
                hwnd,
                app_title: app_title.to_string(),
                start_ts_ms: ts_ms,
                end_ts_ms: ts_ms,
                deltas: vec![ScreenDelta {
                    ts_ms,
                    kind: "focus".into(),
                    summary: format!("Switched to {app_title}"),
                    dirty_area_pct: 0.0,
                    frame_id: None,
                }],
            };
            self.approx_bytes += 256 + app_title.len() * 2;
            self.sessions.push_back(session);
        }
        self.evict_if_needed(ts_ms);
        true
    }

    /// Stores a captured keyframe + optional OCR/structural text delta if it passes dHash
    /// deduplication (unless `force` is true, e.g. for an explicit on-demand capture).
    #[allow(clippy::too_many_arguments)]
    pub fn record_frame(
        &mut self,
        hwnd: i64,
        app_title: &str,
        width: u32,
        height: u32,
        dhash: u64,
        jpeg_bytes: Vec<u8>,
        dirty_area_pct: f32,
        ocr_text: Option<String>,
        ts_ms: u64,
        force: bool,
    ) -> Option<u64> {
        // NEVER persist frames/OCR for private titles or paused state into EpisodicMemory (even on force!)
        if self.paused || self.is_title_private(app_title) {
            self.privacy_blocked = self.is_title_private(app_title);
            return None;
        }
        if !force
            && let Some(prev) = self.keyframes.back()
            && prev.app_title == app_title
            && dhash_distance(prev.dhash, dhash) <= DHASH_DEDUPE_MAX_DIST
        {
            self.frames_deduped += 1;
            return None;
        }

        let focus_recorded = self.record_focus(hwnd, app_title, ts_ms);
        if !focus_recorded {
            return None;
        }
        let fid = self.next_frame_id;
        self.next_frame_id += 1;
        let sz = jpeg_bytes.len() + app_title.len() + 64;
        self.keyframes.push_back(Keyframe {
            frame_id: fid,
            ts_ms,
            app_title: app_title.to_string(),
            width,
            height,
            dhash,
            jpeg_bytes,
        });
        self.approx_bytes += sz;
        self.frames_captured += 1;

        let clean_ocr = ocr_text
            .map(|t| compact_whitespace(&t, 900))
            .filter(|t| !t.is_empty());
        let (kind, summary) = match clean_ocr {
            Some(txt) => ("ocr".to_string(), txt),
            None => (
                if force { "manual" } else { "visual" }.to_string(),
                format!("Visual snapshot ({dirty_area_pct:.0}% changed) in {app_title}"),
            ),
        };
        self.approx_bytes += summary.len() + 48;

        if let Some(sess) = self.sessions.back_mut() {
            sess.end_ts_ms = ts_ms;
            if sess.deltas.len() >= 24 {
                let dropped = sess.deltas.remove(1); // keep initial focus entry
                self.approx_bytes = self.approx_bytes.saturating_sub(dropped.summary.len() + 48);
            }
            sess.deltas.push(ScreenDelta {
                ts_ms,
                kind,
                summary,
                dirty_area_pct,
                frame_id: Some(fid),
            });
        }
        self.evict_if_needed(ts_ms);
        Some(fid)
    }

    pub fn evict_if_needed(&mut self, now_ms: u64) {
        // Idle-aware aging: when the user is away (>= 60s idle), pause hard `cutoff` expiry so
        // stepping away for coffee never wipes recent active work out of RAM, while STILL running
        // tiered pyramid thinning on redundant same-app frames AND unconditionally enforcing `max_ram_bytes`.
        let idle_paused = self.user_idle_ms >= 60_000;
        let cutoff = now_ms.saturating_sub(self.retention_ms);
        let tier1_cutoff = now_ms.saturating_sub(5 * 60 * 1000); // 0..5 min: full density
        let tier2_cutoff = now_ms.saturating_sub(30 * 60 * 1000); // 5..30 min: thinned; 30..120m: 1/app/5m

        // Tiered RAM pyramid thinning on older keyframes (keeps distinct apps & major changes!)
        if self.keyframes.len() > 24 {
            let mut kept: VecDeque<Keyframe> = VecDeque::with_capacity(self.keyframes.len());
            let mut last_kept_by_app: std::collections::HashMap<String, (u64, u64)> =
                std::collections::HashMap::new();
            for kf in self.keyframes.drain(..) {
                if !idle_paused && kf.ts_ms < cutoff {
                    continue;
                }
                let keep = if kf.ts_ms >= tier1_cutoff {
                    true
                } else if kf.ts_ms >= tier2_cutoff {
                    // 5..30 min: keep if >= 30s since last kept in same app OR major visual jump (dHash >= 10)
                    match last_kept_by_app.get(&kf.app_title) {
                        Some(&(prev_ts, prev_hash)) => {
                            kf.ts_ms.saturating_sub(prev_ts) >= 30_000
                                || dhash_distance(prev_hash, kf.dhash) >= 10
                        }
                        None => true,
                    }
                } else {
                    // 30..120 min: keep 1 representative keyframe per app per 5-min window
                    match last_kept_by_app.get(&kf.app_title) {
                        Some(&(prev_ts, _)) => kf.ts_ms.saturating_sub(prev_ts) >= 300_000,
                        None => true,
                    }
                };
                if keep {
                    last_kept_by_app.insert(kf.app_title.clone(), (kf.ts_ms, kf.dhash));
                    kept.push_back(kf);
                }
            }
            self.keyframes = kept;
            self.recalc_bytes();
        }

        if !idle_paused {
            while let Some(front) = self.keyframes.front() {
                if front.ts_ms < cutoff {
                    if let Some(k) = self.keyframes.pop_front() {
                        self.approx_bytes = self
                            .approx_bytes
                            .saturating_sub(k.jpeg_bytes.len() + k.app_title.len() + 64);
                    }
                } else {
                    break;
                }
            }
            while let Some(front) = self.sessions.front() {
                if front.end_ts_ms < cutoff {
                    if let Some(s) = self.sessions.pop_front() {
                        let s_bytes: usize = 256
                            + s.app_title.len() * 2
                            + s.deltas.iter().map(|d| d.summary.len() + 48).sum::<usize>();
                        self.approx_bytes = self.approx_bytes.saturating_sub(s_bytes);
                    }
                } else {
                    break;
                }
            }
        }

        // Unconditional hard RAM ceiling enforcement
        while self.approx_bytes > self.max_ram_bytes {
            if let Some(k) = self.keyframes.pop_front() {
                self.approx_bytes = self
                    .approx_bytes
                    .saturating_sub(k.jpeg_bytes.len() + k.app_title.len() + 64);
            } else if self.sessions.len() > 1
                && let Some(s) = self.sessions.pop_front()
            {
                let s_bytes: usize = 256
                    + s.app_title.len() * 2
                    + s.deltas.iter().map(|d| d.summary.len() + 48).sum::<usize>();
                self.approx_bytes = self.approx_bytes.saturating_sub(s_bytes);
            } else {
                break;
            }
        }
    }

    /// Privacy Panic Wipe: removes the last `last_seconds` (or everything if `None`).
    pub fn wipe(&mut self, last_seconds: Option<u64>, now_ms: u64) -> usize {
        match last_seconds {
            None => {
                let n = self.keyframes.len() + self.sessions.len();
                self.keyframes.clear();
                self.sessions.clear();
                self.drm_blackout = false;
                self.activity = ActivityKind::Idle;
                self.approx_bytes = 0;
                n
            }
            Some(secs) => {
                let cutoff = now_ms.saturating_sub(secs.saturating_mul(1000));
                let before = self.keyframes.len() + self.sessions.len();
                self.keyframes.retain(|k| k.ts_ms < cutoff);
                for s in &mut self.sessions {
                    s.deltas.retain(|d| d.ts_ms < cutoff);
                }
                self.sessions.retain(|s| s.start_ts_ms < cutoff && !s.deltas.is_empty());
                self.recalc_bytes();
                before.saturating_sub(self.keyframes.len() + self.sessions.len())
            }
        }
    }

    fn recalc_bytes(&mut self) {
        let kf_b: usize = self
            .keyframes
            .iter()
            .map(|k| k.jpeg_bytes.len() + k.app_title.len() + 64)
            .sum();
        let sess_b: usize = self
            .sessions
            .iter()
            .map(|s| 256 + s.app_title.len() * 2 + s.deltas.iter().map(|d| d.summary.len() + 48).sum::<usize>())
            .sum();
        self.approx_bytes = kf_b + sess_b;
    }

    pub fn latest_frame(&self) -> Option<&Keyframe> {
        self.keyframes.back()
    }

    pub fn keyframe_by_id(&self, frame_id: u64) -> Option<&Keyframe> {
        self.keyframes.iter().find(|k| k.frame_id == frame_id)
    }

    pub fn list_keyframes_json(&self, now_ms: u64, limit: usize) -> serde_json::Value {
        let lim = limit.clamp(1, 120);
        // One-pass frame_id -> OCR summary map (O(D) instead of O(K * D) under mutex)
        let mut ocr_by_frame: std::collections::HashMap<u64, &str> =
            std::collections::HashMap::new();
        for s in &self.sessions {
            for d in &s.deltas {
                if d.kind == "ocr"
                    && let Some(fid) = d.frame_id
                {
                    ocr_by_frame.insert(fid, d.summary.as_str());
                }
            }
        }
        let items: Vec<serde_json::Value> = self
            .keyframes
            .iter()
            .rev()
            .take(lim)
            .map(|kf| {
                let ago_s = now_ms.saturating_sub(kf.ts_ms) / 1000;
                let ocr_snip = ocr_by_frame
                    .get(&kf.frame_id)
                    .map(|s| compact_whitespace(s, 240));
                serde_json::json!({
                    "frame_id": kf.frame_id,
                    "ts_ms": kf.ts_ms,
                    "ago_s": ago_s,
                    "app_title": kf.app_title,
                    "width": kf.width,
                    "height": kf.height,
                    "bytes": kf.jpeg_bytes.len(),
                    "dhash": format!("{:016x}", kf.dhash),
                    "ocr_snippet": ocr_snip,
                })
            })
            .collect();
        serde_json::json!({
            "ok": true,
            "total": self.keyframes.len(),
            "ram_bytes": self.approx_bytes,
            "max_ram_bytes": self.max_ram_bytes,
            "keyframes": items,
        })
    }

    pub fn metrics(&self) -> SenseMetrics {
        SenseMetrics {
            mode: self.mode,
            paused: self.paused,
            privacy_blocked: self.privacy_blocked,
            drm_blackout: self.drm_blackout,
            activity: self.activity,
            active_app: self.active_app.clone(),
            user_idle_ms: self.user_idle_ms,
            sessions: self.sessions.len(),
            keyframes: self.keyframes.len(),
            ram_bytes: self.approx_bytes,
            max_ram_bytes: self.max_ram_bytes,
            dirty_events: self.dirty_events,
            frames_captured: self.frames_captured,
            frames_deduped: self.frames_deduped,
        }
    }

    /// Records a 3-gate DRM/hardware-overlay blackout state without storing bogus black OCR text.
    pub fn record_drm_blackout(&mut self, hwnd: i64, app_title: &str, ts_ms: u64) {
        if self.paused || self.is_title_private(app_title) {
            self.privacy_blocked = self.is_title_private(app_title);
            return;
        }
        self.drm_blackout = true;
        self.activity = ActivityKind::DrmBlackout;
        if !self.record_focus(hwnd, app_title, ts_ms) {
            return;
        }
        if let Some(sess) = self.sessions.back_mut() {
            let already_marked = sess
                .deltas
                .last()
                .is_some_and(|d| d.kind == "drm_blackout" && ts_ms.saturating_sub(d.ts_ms) < 30_000);
            if !already_marked {
                if sess.deltas.len() >= 24 {
                    let dropped = sess.deltas.remove(1);
                    self.approx_bytes = self.approx_bytes.saturating_sub(dropped.summary.len() + 48);
                }
                let summary = format!("DRM-protected playback masked in {app_title}");
                self.approx_bytes += summary.len() + 48;
                sess.deltas.push(ScreenDelta {
                    ts_ms,
                    kind: "drm_blackout".into(),
                    summary,
                    dirty_area_pct: 0.0,
                    frame_id: None,
                });
            }
        }
        self.evict_if_needed(ts_ms);
    }

    /// Pure-Rust RAM-only bilingual (EN + Arabic) BM25 + character-trigram episodic search
    /// (`0` disk writes, `0` VRAM, instant `< 1 ms` over 60 min of sessions).
    pub fn search_episodes(&self, query: &str, now_ms: u64, limit: usize) -> Vec<EpisodeHit> {
        let q_words = bilingual_tokens(query);
        let q_tris = char_trigrams(&q_words);
        if q_words.is_empty() || limit == 0 {
            return Vec::new();
        }
        // Build flat doc list for IDF calculation
        let mut docs: Vec<(&AppSession, &ScreenDelta, Vec<String>, Vec<String>)> = Vec::new();
        for s in &self.sessions {
            for d in &s.deltas {
                if d.kind == "focus" && d.frame_id.is_none() {
                    continue;
                }
                let combined = format!("{} {}", s.app_title, d.summary);
                let words = bilingual_tokens(&combined);
                let tris = char_trigrams(&words);
                docs.push((s, d, words, tris));
            }
        }
        if docs.is_empty() {
            return Vec::new();
        }
        let n_docs = docs.len() as f32;
        let avg_dl = (docs.iter().map(|x| x.2.len()).sum::<usize>() as f32 / n_docs).max(1.0);
        // Precompute document frequencies once per query term: O(Q * N * W) instead of O(N^2 * Q * W)
        let q_dfs: Vec<f32> = q_words
            .iter()
            .map(|qw| {
                docs.iter()
                    .filter(|(_, _, ws, _)| ws.iter().any(|w| w == qw))
                    .count() as f32
            })
            .collect();

        let mut scored: Vec<EpisodeHit> = Vec::new();
        for (sess, delta, d_words, d_tris) in &docs {
            let dl = d_words.len() as f32;
            let mut bm25 = 0.0f32;
            for (qi, qw) in q_words.iter().enumerate() {
                let tf = d_words.iter().filter(|w| *w == qw).count() as f32;
                if tf <= 0.0 {
                    continue;
                }
                let df = q_dfs[qi];
                let idf = ((n_docs - df + 0.5) / (df + 0.5) + 1.0).ln();
                let k1 = 1.2f32;
                let b = 0.75f32;
                bm25 += idf * ((tf * (k1 + 1.0)) / (tf + k1 * (1.0 - b + b * (dl / avg_dl))));
            }
            // Bilingual fuzzy character-trigram overlap (handles Arabic morphology & OCR typos!)
            let tri_hits = q_tris
                .iter()
                .filter(|t| d_tris.iter().any(|dt| dt == *t))
                .count() as f32;
            let tri_score = if q_tris.is_empty() {
                0.0
            } else {
                (tri_hits / q_tris.len() as f32) * 1.4
            };
            let raw_score = bm25 + tri_score;
            if raw_score < 0.35 {
                continue;
            }
            let ago_s = now_ms.saturating_sub(delta.ts_ms) / 1000;
            // Gentle recency boost + strong preference for real OCR content over empty visual stubs
            let recency = 1.0 + 0.25 / (1.0 + (ago_s as f32 / 300.0));
            let kind_boost = if delta.kind == "ocr" { 1.65 } else { 0.85 };
            scored.push(EpisodeHit {
                ts_ms: delta.ts_ms,
                ago_s,
                app_title: sess.app_title.clone(),
                kind: delta.kind.clone(),
                summary: delta.summary.clone(),
                frame_id: delta.frame_id,
                score: raw_score * recency * kind_boost,
            });
        }
        scored.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap_or(std::cmp::Ordering::Equal));
        scored.truncate(limit);
        scored
    }

    /// Selects up to `max_frames` visually distinct historical keyframes (`dhash_distance >= 6`)
    /// matching `query` (preferring distinct apps across the session before repeating the same app),
    /// ordered chronologically oldest -> newest.
    pub fn pick_lookback_keyframes(
        &self,
        query: &str,
        now_ms: u64,
        max_frames: usize,
    ) -> Vec<Keyframe> {
        if self.keyframes.is_empty() || max_frames == 0 {
            return Vec::new();
        }
        let mut chosen: Vec<Keyframe> = Vec::new();
        // 1. Prioritize OCR-backed keyframes matching BM25+trigram hits (1 per distinct app first!)
        for hit in self.search_episodes(query, now_ms, max_frames * 4) {
            if chosen.len() >= max_frames {
                break;
            }
            if let Some(fid) = hit.frame_id
                && let Some(kf) = self.keyframes.iter().find(|k| k.frame_id == fid)
                && chosen.iter().all(|c| {
                    c.frame_id != kf.frame_id
                        && c.app_title != kf.app_title
                        && dhash_distance(c.dhash, kf.dhash) >= 6
                })
            {
                chosen.push(kf.clone());
            }
        }
        // 2. Backfill with the most recent keyframe from each DISTINCT app/window in RAM
        //    (skipping the newest live frame when > 1 frame exists so we don't duplicate live)
        if chosen.len() < max_frames {
            let skip_n = usize::from(self.keyframes.len() > 1);
            for kf in self.keyframes.iter().rev().skip(skip_n) {
                if chosen.len() >= max_frames {
                    break;
                }
                if chosen.iter().all(|c| {
                    c.frame_id != kf.frame_id
                        && c.app_title != kf.app_title
                        && dhash_distance(c.dhash, kf.dhash) >= 6
                }) {
                    chosen.push(kf.clone());
                }
            }
        }
        // 3. Final backfill with visually distinct historical keyframes even from the same app
        if chosen.len() < max_frames {
            let skip_n = usize::from(self.keyframes.len() > 1);
            for kf in self.keyframes.iter().rev().skip(skip_n) {
                if chosen.len() >= max_frames {
                    break;
                }
                if chosen
                    .iter()
                    .all(|c| c.frame_id != kf.frame_id && dhash_distance(c.dhash, kf.dhash) >= 8)
                {
                    chosen.push(kf.clone());
                }
            }
        }
        chosen.sort_by_key(|k| k.ts_ms);
        chosen
    }

    /// Compact chronological catalog of distinct captured RAM keyframes (app title + time ago +
    /// short OCR excerpt) so the LLM knows every screen Sideline actually photographed in RAM!
    pub fn format_keyframe_catalog(&self, now_ms: u64, max_entries: usize) -> String {
        if self.keyframes.is_empty() || max_entries == 0 {
            return String::new();
        }
        // Collect latest keyframe per distinct app_title, preserving chronological order
        let mut by_app: Vec<&Keyframe> = Vec::new();
        for kf in self.keyframes.iter().rev() {
            if by_app.iter().all(|k| k.app_title != kf.app_title) {
                by_app.push(kf);
                if by_app.len() >= max_entries {
                    break;
                }
            }
        }
        by_app.reverse();
        let mut out = format!(
            "<ram_keyframe_catalog total_keyframes=\"{}\" distinct_screens=\"{}\">\n",
            self.keyframes.len(),
            by_app.len()
        );
        for kf in by_app {
            let ago_s = now_ms.saturating_sub(kf.ts_ms) / 1000;
            // Find matching OCR snippet if present
            let ocr_snip = self
                .sessions
                .iter()
                .rev()
                .flat_map(|s| s.deltas.iter().rev())
                .find(|d| d.frame_id == Some(kf.frame_id) && d.kind == "ocr")
                .map(|d| compact_whitespace(&d.summary, 140));
            match ocr_snip {
                Some(snip) => out.push_str(&format!(
                    "- [T-{ago_s}s] {} | OCR: {snip}\n",
                    kf.app_title
                )),
                None => out.push_str(&format!("- [T-{ago_s}s] {}\n", kf.app_title)),
            }
        }
        out.push_str("</ram_keyframe_catalog>");
        out
    }

    /// Formats a compact, KV-cache-friendly monotonic `<screen_timeline>` summarizing
    /// older sessions to 1 line and keeping concise OCR excerpts so one long OCR dump
    /// never crowds out earlier apps in the session!
    pub fn format_timeline_prompt(&self, now_ms: u64, max_chars: usize) -> String {
        if self.sessions.is_empty() {
            return String::new();
        }
        let recent_cutoff = now_ms.saturating_sub(180_000); // last 3 minutes detailed
        let mut lines: Vec<String> = Vec::new();
        for s in &self.sessions {
            let ago_s = now_ms.saturating_sub(s.end_ts_ms) / 1000;
            if s.end_ts_ms < recent_cutoff {
                let dur_s = s.end_ts_ms.saturating_sub(s.start_ts_ms) / 1000;
                lines.push(format!(
                    "- [-{ago_s}s, {dur_s}s] {} ({} events)",
                    s.app_title,
                    s.deltas.len()
                ));
            } else {
                lines.push(format!("- [-{ago_s}s] App: {}", s.app_title));
                if let Some(d) = s.deltas.iter().rev().find(|d| d.kind == "ocr") {
                    lines.push(format!("    * [ocr] {}", compact_whitespace(&d.summary, 140)));
                } else if let Some(d) = s.deltas.iter().rev().find(|d| d.kind != "focus") {
                    lines.push(format!("    * [{}] {}", d.kind, compact_whitespace(&d.summary, 100)));
                }
            }
        }
        let mut out = String::from("<screen_timeline>\n");
        let mut used = out.len() + 20;
        let mut kept = Vec::new();
        for line in lines.into_iter().rev() {
            if used + line.len() + 1 > max_chars {
                break;
            }
            used += line.len() + 1;
            kept.push(line);
        }
        kept.reverse();
        for l in kept {
            out.push_str(&l);
            out.push('\n');
        }
        out.push_str("</screen_timeline>");
        out
    }
}

pub fn compact_whitespace(raw: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut prev_space = true;
    for ch in raw.chars() {
        let is_ws = ch.is_whitespace();
        if is_ws {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
        if out.len() >= max_chars {
            break;
        }
    }
    out.trim().to_string()
}

/// Bilingual EN + Arabic tokenizer (strips Arabic tashkeel/tatweel, normalizes Alef/Teh-Marbuta/Yaa & stop words).
fn bilingual_tokens(text: &str) -> Vec<String> {
    let mut norm = String::with_capacity(text.len());
    for ch in text.chars() {
        // Strip Arabic diacritics (tashkeel) and tatweel without splitting words!
        if matches!(ch, '\u{064B}'..='\u{065F}' | '\u{0670}' | '\u{0640}') {
            continue;
        }
        let mapped = match ch {
            'أ' | 'إ' | 'آ' => 'ا',
            'ة' => 'ه',
            'ى' => 'ي',
            c if c.is_alphanumeric() => c.to_ascii_lowercase(),
            _ => ' ',
        };
        norm.push(mapped);
    }
    norm.split_whitespace()
        .filter(|w| {
            w.chars().count() >= 2
                && !matches!(
                    *w,
                    "the" | "and" | "for" | "that" | "this" | "with" | "was" | "are" | "you" | "what"
                        | "from" | "have" | "been" | "were" | "did" | "does" | "about" | "just"
                        | "في" | "من" | "علي" | "عن" | "هل" | "ما"
                )
        })
        .map(String::from)
        .collect()
}

fn char_trigrams(words: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for w in words {
        let chars: Vec<char> = w.chars().collect();
        if chars.len() < 3 {
            out.push(w.clone());
        } else {
            for win in chars.windows(3) {
                out.push(win.iter().collect());
            }
        }
    }
    out.sort();
    out.dedup();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn privacy_blocklist_blocks_password_managers_and_incognito() {
        let mut mem = EpisodicMemory::new(SenseMode::AlwaysOn, DEFAULT_MAX_RAM_BYTES, 1800);
        assert!(!mem.record_focus(1, "1Password - Vault", 10_000));
        assert!(mem.privacy_blocked);
        assert_eq!(mem.sessions.len(), 0);

        assert!(!mem.record_focus(2, "Google Chrome - Incognito", 11_000));
        assert!(mem.privacy_blocked);
        assert_eq!(mem.sessions.len(), 0);

        assert!(mem.record_focus(3, "Visual Studio Code - main.rs", 12_000));
        assert!(!mem.privacy_blocked);
        assert_eq!(mem.sessions.len(), 1);

        // Even with force=true, a private window must NEVER persist keyframes or pollute prior session OCR!
        assert_eq!(
            mem.record_frame(1, "1Password - Vault", 960, 540, 0xABCD, vec![1u8; 256], 10.0, Some("master password".into()), 13_000, true),
            None
        );
        assert!(mem.keyframes.is_empty());
        assert!(mem.search_episodes("master password", 14_000, 5).is_empty());
    }

    #[test]
    fn dhash_dedupes_identical_frames_and_records_real_changes() {
        let mut mem = EpisodicMemory::new(SenseMode::AlwaysOn, DEFAULT_MAX_RAM_BYTES, 1800);
        let h1 = 0x00FF_00FF_00FF_00FFu64;
        let h1_near = h1 ^ 0x3; // Hamming distance 2 <= 4 -> deduped
        let h2 = 0xF0F0_F0F0_0F0F_0F0Fu64;

        let f1 = mem.record_frame(10, "Terminal", 1280, 720, h1, vec![1u8; 4000], 5.2, Some("cargo test passed".into()), 1000, false);
        assert_eq!(f1, Some(1));
        let f_dup = mem.record_frame(10, "Terminal", 1280, 720, h1_near, vec![1u8; 4000], 0.5, None, 2000, false);
        assert_eq!(f_dup, None);
        assert_eq!(mem.frames_deduped, 1);

        let f2 = mem.record_frame(10, "Terminal", 1280, 720, h2, vec![2u8; 4000], 18.0, Some("error[E0425]: cannot find value".into()), 3000, false);
        assert_eq!(f2, Some(2));
        assert_eq!(mem.frames_captured, 2);
        let prompt = mem.format_timeline_prompt(4000, 2000);
        assert!(prompt.contains("error[E0425]"));
    }

    #[test]
    fn hard_ram_ceiling_evicts_oldest_keyframes_and_panic_wipe_clears() {
        let mut mem = EpisodicMemory::new(SenseMode::AlwaysOn, 1024 * 1024, 1800); // 1 MB cap
        for i in 0..8u64 {
            let big = vec![i as u8; 250_000]; // 250 KB each -> 2 MB total without eviction
            mem.record_frame(
                10,
                "Browser",
                1280,
                720,
                i.wrapping_mul(0x0101_0101_0101_0101),
                big,
                20.0,
                None,
                100_000 + i * 10_000,
                false,
            );
        }
        assert!(mem.metrics().ram_bytes <= 1024 * 1024, "RAM exceeded ceiling: {}", mem.metrics().ram_bytes);
        assert!(mem.keyframes.len() <= 4);

        // Partial panic wipe of last 25 seconds
        let wiped = mem.wipe(Some(25), 175_000);
        assert!(wiped > 0);
        assert!(!mem.keyframes.is_empty());

        // Full panic wipe
        mem.wipe(None, 175_000);
        assert_eq!(mem.keyframes.len(), 0);
        assert_eq!(mem.sessions.len(), 0);
        assert_eq!(mem.metrics().ram_bytes, 0);
    }

    #[test]
    fn dhash_9x8_detects_horizontal_gradient() {
        let mut grad = [0u8; 72];
        for r in 0..8 {
            for c in 0..9 {
                grad[r * 9 + c] = (255 - c * 25) as u8; // strictly decreasing left->right -> all 1s
            }
        }
        assert_eq!(compute_dhash_9x8(&grad), u64::MAX);
    }

    #[test]
    fn tier0_activity_classifier_covers_all_desktop_states() {
        assert_eq!(
            classify_tier0_activity(false, true, 12.0, 200_000, 8),
            ActivityKind::DrmBlackout
        );
        assert_eq!(
            classify_tier0_activity(true, false, 30.0, 400_000, 0),
            ActivityKind::TabSwitch
        );
        assert_eq!(
            classify_tier0_activity(false, false, 14.0, 180_000, 5),
            ActivityKind::VideoPlayback
        );
        assert_eq!(
            classify_tier0_activity(false, false, 24.0, 500_000, 1),
            ActivityKind::Scroll
        );
        assert_eq!(
            classify_tier0_activity(false, false, 1.5, 12_000, 0),
            ActivityKind::TextEdit
        );
        assert_eq!(
            classify_tier0_activity(false, false, 0.1, 200, 0),
            ActivityKind::Idle
        );
    }

    #[test]
    fn bilingual_bm25_trigram_search_and_lookback_keyframe_selection() {
        let mut mem = EpisodicMemory::new(SenseMode::AlwaysOn, DEFAULT_MAX_RAM_BYTES, 1800);
        mem.record_frame(
            1,
            "YouTube - Rust Async Deep Dive",
            960,
            540,
            0x0000_0000_0000_FFFF,
            vec![1u8; 2000],
            12.0,
            Some("Tokio runtime benchmarks and latency p95 chart".into()),
            10_000,
            false,
        );
        mem.record_frame(
            2,
            "Browser - الفواتير",
            960,
            540,
            0xFFFF_0000_0000_0000,
            vec![2u8; 2000],
            15.0,
            Some("فاتورة الكهرباء لشهر ديسمبر بإجمالي 450 جنيه".into()),
            20_000,
            false,
        );
        mem.record_frame(
            3,
            "VS Code - main.rs",
            960,
            540,
            0x0F0F_0F0F_F0F0_F0F0,
            vec![3u8; 2000],
            5.0,
            Some("fn main() println hello world".into()),
            30_000,
            false,
        );

        let en_hits = mem.search_episodes("tokio latency chart", 35_000, 3);
        assert!(!en_hits.is_empty());
        assert!(en_hits[0].app_title.contains("YouTube"));

        // Arabic normalization: 'إجمالي' -> 'اجمالي', 'فاتورة' -> 'فاتوره'
        let ar_hits = mem.search_episodes("فاتوره الكهرباء اجمالي", 35_000, 3);
        assert!(!ar_hits.is_empty());
        assert!(ar_hits[0].summary.contains("450"));

        let kfs = mem.pick_lookback_keyframes("tokio latency chart", 35_000, 2);
        assert_eq!(kfs.len(), 2);
        // Chronological order oldest -> newest
        assert!(kfs[0].ts_ms < kfs[1].ts_ms);
        assert!(kfs.iter().any(|k| k.app_title.contains("YouTube")));

        // DRM blackout marks status without adding fake OCR
        mem.record_drm_blackout(4, "Netflix - Chrome", 40_000);
        assert!(mem.drm_blackout);
        assert_eq!(mem.activity, ActivityKind::DrmBlackout);
    }

    #[test]
    fn idle_aware_retention_preserves_work_and_tiered_pyramid_thins_old_duplicates() {
        let mut mem = EpisodicMemory::new(SenseMode::AlwaysOn, DEFAULT_MAX_RAM_BYTES, DEFAULT_RETENTION_SECS);
        mem.paused = false;
        // Populate 30 frames from 10..20 minutes ago in Chrome (same app, small dHash changes < 10)
        let now = 2_000_000u64;
        for i in 0..30u64 {
            let ts = now - (15 * 60 * 1000) + i * 5_000;
            // dHash differs by 5 bits from previous (> 4 so record_frame stores it, < 10 so tier-2 thins it!)
            let hash = if i % 2 == 0 { 0x0000_0000_0000_0000 } else { 0x0000_0000_0000_001F };
            mem.record_frame(1, "Chrome - Docs", 960, 540, hash, vec![1u8; 512], 5.0, None, ts, false);
        }
        // Plus 1 distinct app frame in the same 5..30 min window
        mem.record_frame(2, "VS Code", 960, 540, 0xFFFF_FFFF_0000_0000, vec![2u8; 512], 5.0, Some("fn test".into()), now - 10 * 60 * 1000, false);

        // 1. While idle >= 60s, hard cutoff expiry is paused even past retention_ms (VS Code + Docs survive!),
        //    while tiered pyramid thinning still prevents passive video bloat!
        mem.user_idle_ms = 120_000;
        let before_idle = mem.keyframes.len();
        mem.evict_if_needed(now + 10_000_000);
        assert!(!mem.keyframes.is_empty(), "idle user must not lose all active RAM keyframes to cutoff");
        assert!(mem.keyframes.iter().any(|k| k.app_title == "VS Code"));
        assert!(mem.keyframes.len() < before_idle, "tiered pyramid still thins redundant frames while idle");

        // 2. When active again at `now`, distinct apps remain intact!
        mem.user_idle_ms = 0;
        mem.evict_if_needed(now);
        assert!(mem.keyframes.iter().any(|k| k.app_title == "VS Code"));

        // 3. Keyframe gallery JSON returns valid metadata + OCR snippet
        let gallery = mem.list_keyframes_json(now, 50);
        assert_eq!(gallery["ok"], true);
        let arr = gallery["keyframes"].as_array().unwrap();
        assert_eq!(arr.len(), mem.keyframes.len());
        assert!(arr.iter().any(|k| k["app_title"] == "VS Code" && k["ocr_snippet"] == "fn test"));
    }
}
