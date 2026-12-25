//! Event-driven Always-On screen sensor & bounded RAM episodic memory (`sideline-sense`).
//!
//! Runs zero-copy DXGI Desktop Duplication on a dedicated background thread when
//! `SenseMode::AlwaysOn` is enabled, or sleeps completely when `SenseMode::OnDemand`.

pub mod attachments;
pub mod memory;
#[cfg(windows)]
pub mod dxgi;

use attachments::{AttachmentRequest, AttachmentStore};

#[cfg(windows)]
use crate::platform::Platform;
use base64::Engine as _;
use memory::{now_epoch_ms, EpisodicMemory, SenseMetrics, SenseMode, DEFAULT_MAX_RAM_BYTES, DEFAULT_RETENTION_SECS};
use serde::Deserialize;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
#[cfg(windows)]
use std::time::Instant;

#[derive(Debug, Clone, Deserialize)]
pub struct SenseModeRequest {
    pub mode: Option<String>, // "always_on" | "on_demand"
    pub paused: Option<bool>,
    #[serde(default)]
    pub consent: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SenseWipeRequest {
    pub last_seconds: Option<u64>,
}

pub struct SenseService {
    pub mem: Mutex<EpisodicMemory>,
    pub attachments: Mutex<AttachmentStore>,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub stop: AtomicBool,
    pub capture_now: AtomicBool,
    pub capture_gen: AtomicU64,
}

impl SenseService {
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn new(initial_mode: SenseMode) -> Arc<Self> {
        Self::new_with_paused(initial_mode, false)
    }

    pub fn new_with_paused(initial_mode: SenseMode, initially_paused: bool) -> Arc<Self> {
        let mut mem = EpisodicMemory::new(
            initial_mode,
            DEFAULT_MAX_RAM_BYTES,
            DEFAULT_RETENTION_SECS,
        );
        mem.paused = initially_paused;
        Arc::new(Self {
            mem: Mutex::new(mem),
            attachments: Mutex::new(AttachmentStore::default()),
            stop: AtomicBool::new(false),
            capture_now: AtomicBool::new(false),
            capture_gen: AtomicU64::new(0),
        })
    }

    pub fn set_user_exclusions(&self, custom: &[String]) {
        self.mem
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .set_user_exclusions(custom);
    }

    pub fn status_json(&self) -> Value {
        let m: SenseMetrics = self.mem.lock().unwrap_or_else(|e| e.into_inner()).metrics();
        json!({ "ok": true, "sense": m })
    }

    pub fn recent_context_json(&self, max_chars: usize) -> Value {
        let mem = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        let now = now_epoch_ms();
        let timeline = mem.format_timeline_prompt(now, max_chars);
        let latest_id = mem.latest_frame().map(|k| k.frame_id);
        let recent_sessions: Vec<Value> = mem
            .sessions
            .iter()
            .rev()
            .take(12)
            .rev()
            .map(|s| {
                json!({
                    "session_id": s.session_id,
                    "app_title": s.app_title,
                    "start_ts_ms": s.start_ts_ms,
                    "end_ts_ms": s.end_ts_ms,
                    "delta_count": s.deltas.len(),
                })
            })
            .collect();
        json!({
            "ok": true,
            "mode": mem.mode,
            "paused": mem.paused,
            "privacy_blocked": mem.privacy_blocked,
            "latest_frame_id": latest_id,
            "timeline_text": timeline,
            "sessions": recent_sessions,
        })
    }

    pub fn search_episodes_json(&self, query: &str, limit: usize) -> Value {
        let mem = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        let now = now_epoch_ms();
        let hits = mem.search_episodes(query, now, limit.clamp(1, 24));
        json!({
            "ok": true,
            "query": query,
            "count": hits.len(),
            "activity": mem.activity,
            "drm_blackout": mem.drm_blackout,
            "hits": hits,
        })
    }

    /// Formats top RAM-only bilingual episodic search hits for Brain prompt injection (`< 1 ms` CPU).
    pub fn search_episodes_prompt(&self, query: &str, limit: usize) -> (String, usize) {
        let mem = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        let hits = mem.search_episodes(query, now_epoch_ms(), limit.clamp(1, 12));
        if hits.is_empty() {
            return (String::new(), 0);
        }
        let mut out = String::new();
        for h in &hits {
            out.push_str(&format!(
                "- [T-{}s | {} | {}] {}\n",
                h.ago_s, h.app_title, h.kind, h.summary
            ));
        }
        (out, hits.len())
    }

    /// Returns up to `max_frames` visually distinct historical RAM keyframes (`dHash >= 6`)
    /// with raw JPEG bytes, dimensions, and base64 for both VLM lookback and zero-copy debug inspection.
    pub fn lookback_frames_raw(
        &self,
        query: &str,
        max_frames: usize,
    ) -> Vec<(String, String, Vec<u8>, u32, u32)> {
        let mem = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        let now = now_epoch_ms();
        mem.pick_lookback_keyframes(query, now, max_frames)
            .into_iter()
            .map(|kf| {
                let ago_s = now.saturating_sub(kf.ts_ms) / 1000;
                let lbl = format!("[Historical frame T-{ago_s}s | {}]", kf.app_title);
                let b64 = base64::engine::general_purpose::STANDARD.encode(&kf.jpeg_bytes);
                (lbl, b64, kf.jpeg_bytes, kf.width, kf.height)
            })
            .collect()
    }

    pub fn latest_frame_jpeg_bytes(&self) -> Option<Vec<u8>> {
        self.mem
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .latest_frame()
            .map(|k| k.jpeg_bytes.clone())
    }

    pub fn keyframe_jpeg_bytes(&self, frame_id: u64) -> Option<Vec<u8>> {
        self.mem
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keyframe_by_id(frame_id)
            .map(|k| k.jpeg_bytes.clone())
    }

    pub fn keyframes_list_json(&self, limit: usize) -> Value {
        self.mem
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .list_keyframes_json(now_epoch_ms(), limit)
    }

    pub fn activity_and_drm(&self) -> (memory::ActivityKind, bool) {
        let mem = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        (mem.activity, mem.drm_blackout)
    }

    pub fn keyframe_catalog_prompt(&self, max_entries: usize) -> (usize, String) {
        let mem = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        let total = mem.keyframes.len();
        let cat = mem.format_keyframe_catalog(now_epoch_ms(), max_entries);
        (total, cat)
    }

    pub fn keyframe_count(&self) -> usize {
        self.mem
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .keyframes
            .len()
    }

    pub fn is_title_private(&self, title: &str) -> bool {
        self.mem
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_title_private(title)
    }

    pub fn latest_frame_json(&self, force_fresh: bool) -> Value {
        if force_fresh {
            let before = self.capture_gen.load(Ordering::Acquire);
            self.capture_now.store(true, Ordering::Release);
            for _ in 0..80 {
                if self.capture_gen.load(Ordering::Acquire) > before {
                    break;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
        }
        let mem = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        match mem.latest_frame() {
            Some(k) => {
                let b64 = base64::engine::general_purpose::STANDARD.encode(&k.jpeg_bytes);
                json!({
                    "ok": true,
                    "frame_id": k.frame_id,
                    "ts_ms": k.ts_ms,
                    "app_title": k.app_title,
                    "width": k.width,
                    "height": k.height,
                    "bytes": k.jpeg_bytes.len(),
                    "mime": "image/jpeg",
                    "data_base64": b64,
                })
            }
            None => json!({ "ok": false, "error": "no frame captured yet" }),
        }
    }

    pub fn set_mode(&self, req: SenseModeRequest) -> Value {
        let mut mem = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ref m) = req.mode {
            mem.mode = SenseMode::from_str_lossy(m);
        }
        if let Some(p) = req.paused {
            mem.paused = p;
        }
        json!({ "ok": true, "sense": mem.metrics() })
    }

    pub fn wipe(&self, req: SenseWipeRequest) -> Value {
        let now = now_epoch_ms();
        let mut mem = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        let removed = mem.wipe(req.last_seconds, now);
        let att_removed = self
            .attachments
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .wipe(req.last_seconds, now);
        json!({ "ok": true, "removed": removed, "attachments_removed": att_removed, "sense": mem.metrics() })
    }

    pub fn add_attachment(&self, req: AttachmentRequest) -> Result<Value, String> {
        let meta = self
            .attachments
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .add(req)?;
        Ok(json!({ "ok": true, "attachment": meta }))
    }

    pub fn list_attachments_json(&self) -> Value {
        self.attachments
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .list_json()
    }

    pub fn clear_attachments(&self, id: Option<&str>) -> Value {
        let mut att = self.attachments.lock().unwrap_or_else(|e| e.into_inner());
        let removed = match id {
            Some(aid) => usize::from(att.remove(aid)),
            None => att.clear(),
        };
        json!({ "ok": true, "removed": removed })
    }

    pub fn attachments_text_prompt(&self, max_chars: usize) -> String {
        self.attachments
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .format_text_prompt(max_chars)
    }

    pub fn attachments_images(&self, max_images: usize) -> Vec<(String, String, String, Vec<u8>)> {
        self.attachments
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .image_attachments(max_images)
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    #[cfg(windows)]
    pub fn spawn_windows_sensor(self: &Arc<Self>, plat: Arc<dyn Platform>, self_hwnd: i64) {
        let svc = Arc::clone(self);
        std::thread::spawn(move || {
            let mut sensor = match dxgi::DxgiSensor::new() {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("[sideline-sense] DXGI init warning (on-demand fallback): {e}");
                    return;
                }
            };
            let mut last_capture = Instant::now() - Duration::from_secs(10);
            let mut last_ocr = Instant::now() - Duration::from_secs(10);
            let mut last_video_kf = Instant::now() - Duration::from_secs(10);
            let mut last_fg_hwnd = 0i64;
            let mut last_fg_title = String::new();
            let mut last_dirty_bbox: Option<(i32, i32, i32, i32)> = None;
            let mut repeating_video_ticks: u32 = 0;
            let mut switch_settle_at: Option<Instant> = None;
            let mut scroll_settle_at: Option<Instant> = None;

            while !svc.stop.load(Ordering::Relaxed) {
                let (mode, paused) = {
                    let mem = svc.mem.lock().unwrap_or_else(|e| e.into_inner());
                    (mem.mode, mem.paused)
                };
                let forced = svc.capture_now.swap(false, Ordering::Relaxed);

                if !forced && (mode == SenseMode::OnDemand || paused) {
                    std::thread::sleep(Duration::from_millis(120));
                    continue;
                }

                // Track foreground window title + user idle time (< 0.1ms)
                let idle_ms = dxgi::user_idle_ms();
                let fg_hwnd = plat.foreground_window().unwrap_or(0);
                let fg_title = if fg_hwnd != 0 && fg_hwnd != self_hwnd {
                    plat.list_visible_windows(self_hwnd)
                        .into_iter()
                        .find(|w| w.hwnd == fg_hwnd)
                        .map(|w| w.title)
                        .unwrap_or_default()
                } else {
                    String::new()
                };

                let focus_changed = fg_hwnd != last_fg_hwnd || fg_title != last_fg_title;
                if focus_changed {
                    last_fg_hwnd = fg_hwnd;
                    last_fg_title = fg_title.clone();
                    // Reset video throttle & stale DRM state cleanly on window switch, and schedule
                    // a +300ms post-switch settle capture so blank loading flashes are replaced by
                    // the rendered page!
                    repeating_video_ticks = 0;
                    last_dirty_bbox = None;
                    switch_settle_at = Some(Instant::now() + Duration::from_millis(300));
                    scroll_settle_at = None;
                }
                let settle_due = switch_settle_at.is_some_and(|t| Instant::now() >= t)
                    || scroll_settle_at.is_some_and(|t| Instant::now() >= t);
                if switch_settle_at.is_some_and(|t| Instant::now() >= t) {
                    switch_settle_at = None;
                }
                if scroll_settle_at.is_some_and(|t| Instant::now() >= t) {
                    scroll_settle_at = None;
                }

                let capture_allowed = {
                    let mut mem = svc.mem.lock().unwrap_or_else(|e| e.into_inner());
                    mem.user_idle_ms = idle_ms;
                    if focus_changed {
                        let is_drm = dxgi::window_has_display_affinity(fg_hwnd);
                        mem.drm_blackout = is_drm;
                        mem.activity = if is_drm {
                            memory::ActivityKind::DrmBlackout
                        } else {
                            memory::ActivityKind::TabSwitch
                        };
                    }
                    if !fg_title.is_empty() {
                        mem.record_focus(fg_hwnd, &fg_title, now_epoch_ms())
                    } else {
                        !mem.paused && !mem.privacy_blocked
                    }
                };

                if !forced && !capture_allowed {
                    std::thread::sleep(Duration::from_millis(200));
                    continue;
                }

                // Event-driven DXGI wait (sleeps cleanly at 0% GPU/CPU when desktop is static)
                // - Post-switch / scroll settle (`settle_due`) captures the crisp settled page + OCR
                // - VideoPlayback relaxes steady talking-head cadence to 8s (while breaking early on scene cuts)
                let min_dirty = if focus_changed || settle_due { 0.05 } else { 0.45 };
                let min_interval_ok = last_capture.elapsed() >= Duration::from_millis(900);
                let in_video_throttle = repeating_video_ticks >= 4
                    && !focus_changed
                    && !settle_due
                    && last_video_kf.elapsed() < Duration::from_secs(8);
                let should_ocr = forced
                    || (settle_due && last_ocr.elapsed() >= Duration::from_millis(1200))
                    || (!in_video_throttle && last_ocr.elapsed() >= Duration::from_millis(2400));

                if forced || focus_changed || settle_due || min_interval_ok {
                    match sensor.poll_frame(120, min_dirty, should_ocr, forced, fg_hwnd, in_video_throttle) {
                        Ok(Some(frame)) => {
                            // Break video throttle early on major scene/slide cuts (>= 55% dirty after >= 2.5s)
                            let mut broke_video_throttle = false;
                            if in_video_throttle
                                && frame.dirty_area_pct >= 55.0
                                && last_video_kf.elapsed() >= Duration::from_millis(2500)
                            {
                                last_video_kf = Instant::now() - Duration::from_secs(10);
                                broke_video_throttle = true;
                            }
                            let same_video_box = match (last_dirty_bbox, frame.dirty_bbox) {
                                (Some(a), Some(b)) if frame.dirty_bbox_area_px >= 40_000 => {
                                    (a.0 - b.0).abs() <= 80
                                        && (a.1 - b.1).abs() <= 80
                                        && (a.2 - b.2).abs() <= 80
                                        && (a.3 - b.3).abs() <= 80
                                }
                                _ => false,
                            };
                            if same_video_box {
                                repeating_video_ticks = repeating_video_ticks.saturating_add(1);
                            } else if frame.dirty_bbox_area_px >= 40_000 {
                                repeating_video_ticks = 1;
                            } else {
                                repeating_video_ticks = 0;
                            }
                            last_dirty_bbox = frame.dirty_bbox;

                            let drm_blackout =
                                frame.fg_affinity_protected || frame.protected_region_black;
                            let activity = memory::classify_tier0_activity(
                                focus_changed,
                                drm_blackout,
                                frame.dirty_area_pct,
                                frame.dirty_bbox_area_px,
                                repeating_video_ticks,
                            );
                            if activity == memory::ActivityKind::Scroll
                                && !settle_due
                                && scroll_settle_at.is_none()
                            {
                                scroll_settle_at = Some(Instant::now() + Duration::from_millis(350));
                            }

                            let mut mem = svc.mem.lock().unwrap_or_else(|e| e.into_inner());
                            mem.dirty_events += 1;
                            mem.activity = activity;
                            let title = if fg_title.is_empty() {
                                "Desktop".to_string()
                            } else {
                                fg_title.clone()
                            };
                            if drm_blackout && !forced {
                                mem.record_drm_blackout(fg_hwnd, &title, now_epoch_ms());
                            } else if frame.jpeg_bytes.is_empty() && !forced {
                                // Metadata-only VideoPlayback throttle tick (0 GPU readback, 0 OCR!)
                                mem.drm_blackout = false;
                            } else {
                                mem.drm_blackout = drm_blackout;
                                let _id = mem.record_frame(
                                    fg_hwnd,
                                    &title,
                                    frame.width,
                                    frame.height,
                                    frame.dhash,
                                    frame.jpeg_bytes,
                                    frame.dirty_area_pct,
                                    frame.ocr_text,
                                    now_epoch_ms(),
                                    forced,
                                );
                                // Refresh video throttle even if dHash deduped a paused video frame
                                if activity == memory::ActivityKind::VideoPlayback {
                                    last_video_kf = Instant::now();
                                }
                            }
                            drop(mem);
                            // Always advance throttle clocks on handled ticks (unless we just broke
                            // video throttle on a scene cut — capture that frame on the very next tick!).
                            if !broke_video_throttle {
                                last_capture = Instant::now();
                            }
                            if should_ocr {
                                last_ocr = Instant::now();
                            }
                            if forced {
                                svc.capture_gen.fetch_add(1, Ordering::Release);
                            }
                        }
                        Ok(None) => {
                            if forced {
                                svc.capture_gen.fetch_add(1, Ordering::Release);
                            } else {
                                // Prevent tight poll loop on mouse-only updates or tiny dirty rects
                                std::thread::sleep(Duration::from_millis(50));
                            }
                        }
                        Err(_) => {
                            if forced {
                                svc.capture_gen.fetch_add(1, Ordering::Release);
                            }
                            std::thread::sleep(Duration::from_millis(300));
                        }
                    }
                } else {
                    std::thread::sleep(Duration::from_millis(80));
                }
            }
        });
    }
}
