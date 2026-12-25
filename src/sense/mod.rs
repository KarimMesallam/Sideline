//! Event-driven Always-On screen sensor & bounded RAM episodic memory (`sideline-sense`).
//!
//! Runs zero-copy DXGI Desktop Duplication on a dedicated background thread when
//! `SenseMode::AlwaysOn` is enabled, or sleeps completely when `SenseMode::OnDemand`.

pub mod memory;
#[cfg(windows)]
pub mod dxgi;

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
        let mut mem = self.mem.lock().unwrap_or_else(|e| e.into_inner());
        let removed = mem.wipe(req.last_seconds, now_epoch_ms());
        json!({ "ok": true, "removed": removed, "sense": mem.metrics() })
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
            let mut last_fg_hwnd = 0i64;
            let mut last_fg_title = String::new();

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
                }

                let capture_allowed = {
                    let mut mem = svc.mem.lock().unwrap_or_else(|e| e.into_inner());
                    mem.user_idle_ms = idle_ms;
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
                let min_dirty = if focus_changed { 0.05 } else { 0.45 };
                let min_interval_ok = last_capture.elapsed() >= Duration::from_millis(900);
                let should_ocr = forced || last_ocr.elapsed() >= Duration::from_millis(2400);

                if forced || focus_changed || min_interval_ok {
                    match sensor.poll_frame(120, min_dirty, should_ocr, forced) {
                        Ok(Some(frame)) => {
                            let mut mem = svc.mem.lock().unwrap_or_else(|e| e.into_inner());
                            mem.dirty_events += 1;
                            let title = if fg_title.is_empty() {
                                "Desktop".to_string()
                            } else {
                                fg_title.clone()
                            };
                            let fid = mem.record_frame(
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
                            drop(mem);
                            if fid.is_some() {
                                last_capture = Instant::now();
                                if should_ocr {
                                    last_ocr = Instant::now();
                                }
                            }
                            if forced {
                                svc.capture_gen.fetch_add(1, Ordering::Release);
                            }
                        }
                        Ok(None) => {
                            if forced {
                                svc.capture_gen.fetch_add(1, Ordering::Release);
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
