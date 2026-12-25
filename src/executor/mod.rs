//! Phase 3 (v0.3) — Single-Owner Responsive Desktop `InputExecutor` & 4-Probe Verification.
//!
//! Safety invariants enforced deterministically in Rust:
//!   1. Single input owner (`Mutex`): only one desktop action can execute at a time.
//!   2. Every action passes `sideline_policy::evaluate_action` before touching OS input.
//!   3. Smooth 120 Hz minimum-jerk cursor motion tagged with `SIDELINE_INPUT_TAG` (`dwExtraInfo`).
//!   4. Human-takeover preemption (`< 15 ms`): any manual pointer deviation (`>= 18 px`) or abort
//!      immediately halts execution and unconditionally releases all held keys/mouse buttons via RAII.
//!   5. Zero background keyboard `RIDEV_INPUTSINK` hooks (zero EDR/keylogger false positives).
//!   6. 4-Probe unchanged-screen verification with `max_retries = 0` on all mutating clicks.

#![cfg_attr(not(windows), allow(dead_code))]

pub mod checkpoint;

use crate::layout::Rect;
use crate::platform::Platform;
use checkpoint::{CheckpointStore, RunCheckpoint};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sideline_policy::{
    evaluate_action, Capability, PolicyVerdict, ProposedAction, SourceTrust, TargetClass,
    TurnContext,
};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Unique `dwExtraInfo` marker on every Sideline synthetic `SendInput` event.
#[cfg_attr(not(windows), allow(dead_code))]
pub const SIDELINE_INPUT_TAG: usize = 0x51DE_11AE;

/// Maximum pointer deviation (physical px) before yielding immediately to the human user.
pub const HUMAN_TAKEOVER_PX: i32 = 18;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DesktopActionKind {
    Move { x: i32, y: i32 },
    Click { x: i32, y: i32, #[serde(default = "default_btn")] button: String, #[serde(default)] double: bool },
    Scroll { x: i32, y: i32, delta_y: i32 },
    TypeText { text: String },
    PressKey { vk: u16, #[serde(default)] modifiers: Vec<u16> },
}

fn default_btn() -> String {
    "left".into()
}

#[derive(Debug, Clone, Deserialize)]
pub struct ActionRequest {
    pub action: DesktopActionKind,
    #[serde(default)]
    pub target_label: String,
    #[serde(default = "default_target_class")]
    pub target_class: TargetClass,
    #[serde(default = "default_true")]
    pub tainted_by_screen: bool,
    #[serde(default)]
    pub dry_run: bool,
    #[serde(default)]
    pub confirmation_token: Option<String>,
}

fn default_target_class() -> TargetClass {
    TargetClass::BenignUserApp
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationOutcome {
    ObservedChange,
    AsyncInProgress,
    UnchangedAmbiguous,
    DryRunOnly,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProbeReport {
    pub outcome: VerificationOutcome,
    pub pixel_delta_detected: bool,
    pub cursor_busy: bool,
    pub window_hung: bool,
    pub foreground_changed: bool,
    pub retries_attempted: u32, // ALWAYS 0 for mutating actions!
}

#[derive(Debug, Clone, Serialize)]
pub struct PendingConfirmation {
    pub token: String,
    pub rule_id: String,
    pub reason: String,
    pub target_label: String,
    pub action_summary: String,
    pub created_ts_ms: u64,
}

struct PendingEntry {
    req: ActionRequest,
    meta: PendingConfirmation,
}

pub struct InputExecutor {
    /// Single-owner OS input lock: guarantees no concurrent `SendInput` interleaving.
    input_lock: Mutex<()>,
    abort_flag: AtomicBool,
    pub enabled: AtomicBool,
    active_action: Mutex<Option<String>>,
    last_probe: Mutex<Option<ProbeReport>>,
    pending: Mutex<HashMap<String, PendingEntry>>,
    pub checkpoints: Mutex<CheckpointStore>,
}

impl InputExecutor {
    pub fn new() -> Arc<Self> {
        let mut store = CheckpointStore::new_default();
        let _ = store.sweep_expired();
        Arc::new(Self {
            input_lock: Mutex::new(()),
            abort_flag: AtomicBool::new(false),
            // Safe-by-default: desktop input execution stays explicitly opt-in!
            enabled: AtomicBool::new(false),
            active_action: Mutex::new(None),
            last_probe: Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
            checkpoints: Mutex::new(store),
        })
    }

    /// Immediately aborts any in-flight pointer motion or key sequence and clears pending confirmations.
    pub fn abort(&self) {
        self.abort_flag.store(true, Ordering::Release);
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// Called by Panic Pause & Wipe (`Ctrl+Alt+P`): aborts input, disables executor, and wipes all DPAPI checkpoints!
    pub fn panic_abort_and_wipe(&self) -> usize {
        self.abort();
        self.enabled.store(false, Ordering::Release);
        self.checkpoints
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .wipe_all()
    }

    pub fn set_enabled(&self, on: bool) {
        if !on {
            self.abort();
        }
        self.enabled.store(on, Ordering::Release);
    }

    pub fn status_json(&self) -> Value {
        let active = self
            .active_action
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let last_probe = self
            .last_probe
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let pending: Vec<PendingConfirmation> = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .map(|e| e.meta.clone())
            .collect();
        let checkpoints = self
            .checkpoints
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .list_valid();
        json!({
            "ok": true,
            "enabled": self.enabled.load(Ordering::Acquire),
            "abort_requested": self.abort_flag.load(Ordering::Acquire),
            "active_action": active,
            "last_probe": last_probe,
            "pending_confirmations": pending,
            "checkpoints": checkpoints,
        })
    }

    pub fn list_checkpoints_json(&self) -> Value {
        let mut store = self.checkpoints.lock().unwrap_or_else(|e| e.into_inner());
        let purged = store.sweep_expired();
        let active = store.list_valid();
        json!({ "ok": true, "purged_expired": purged, "checkpoints": active })
    }

    pub fn save_checkpoint(&self, cp: RunCheckpoint) -> Result<Value, String> {
        let store = self.checkpoints.lock().unwrap_or_else(|e| e.into_inner());
        store.save(&cp)?;
        Ok(json!({ "ok": true, "run_id": cp.run_id, "expires_ts_ms": cp.expires_ts_ms }))
    }

    pub fn clear_checkpoints(&self, run_id: Option<&str>) -> Value {
        let store = self.checkpoints.lock().unwrap_or_else(|e| e.into_inner());
        let removed = match run_id {
            Some(id) => usize::from(store.delete(id)),
            None => store.wipe_all(),
        };
        json!({ "ok": true, "removed": removed })
    }

    /// Evaluates a proposed desktop action through `sideline-policy`, enforces opt-in & confirmation,
    /// executes under the single input owner lock with human-takeover detection, and runs 4-probe verification.
    pub fn execute(&self, req: ActionRequest, plat: &dyn Platform) -> Result<Value, String> {
        if !req.dry_run && !self.enabled.load(Ordering::Acquire) {
            return Err(
                "Desktop actions are disabled (read-only mode). Enable desktop actions explicitly first."
                    .into(),
            );
        }

        // Check if this carries a valid 1-time hardware confirmation token
        let confirmed = if let Some(ref tok) = req.confirmation_token {
            self.pending
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(tok)
                .is_some()
        } else {
            false
        };

        let (cap, preview) = classify_action(&req.action);
        let mut sources = vec![SourceTrust::UserHardwareDirect];
        if req.tainted_by_screen {
            sources.push(SourceTrust::UntrustedScreenOrDocument);
        }
        let ctx = TurnContext {
            allowed_capabilities: vec![
                Capability::OverlaySay,
                Capability::OverlayPoint,
                Capability::OverlayStatus,
                Capability::DesktopClick,
                Capability::DesktopType,
            ],
            ingested_sources: sources,
            hosted_cloud_opt_in: false,
            approved_hosts: Vec::new(),
            hardware_confirmed: confirmed,
        };
        let proposed = ProposedAction {
            capability: cap,
            target_class: req.target_class,
            target_label: req.target_label.clone(),
            payload_preview: preview.clone(),
            destination_url: None,
        };
        let decision = evaluate_action(&ctx, &proposed);
        match decision.verdict {
            PolicyVerdict::Deny => {
                return Err(format!("Policy blocked [{}]: {}", decision.rule_id, decision.reason));
            }
            PolicyVerdict::RequireHardwareConfirmation => {
                let token = crate::http::generate_session_token()[..24].to_string();
                let meta = PendingConfirmation {
                    token: token.clone(),
                    rule_id: decision.rule_id.to_string(),
                    reason: decision.reason.clone(),
                    target_label: req.target_label.clone(),
                    action_summary: preview,
                    created_ts_ms: crate::sense::memory::now_epoch_ms(),
                };
                self.pending
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(token, PendingEntry { req, meta: meta.clone() });
                return Ok(json!({
                    "ok": true,
                    "status": "confirmation_required",
                    "confirmation": meta,
                }));
            }
            PolicyVerdict::Allow => {}
        }

        if req.dry_run {
            let probe = ProbeReport {
                outcome: VerificationOutcome::DryRunOnly,
                pixel_delta_detected: false,
                cursor_busy: false,
                window_hung: false,
                foreground_changed: false,
                retries_attempted: 0,
            };
            return Ok(json!({
                "ok": true,
                "status": "dry_run_allowed",
                "rule_id": decision.rule_id,
                "probe": probe,
            }));
        }

        // Acquire single-owner input lock & clear prior abort flag
        let _owner = self.input_lock.lock().unwrap_or_else(|e| e.into_inner());
        self.abort_flag.store(false, Ordering::Release);
        *self.active_action.lock().unwrap_or_else(|e| e.into_inner()) = Some(preview.clone());

        let vscreen = plat.virtual_screen_rect();
        let fg_before = plat.foreground_window();
        let target_xy = action_coords(&req.action);
        let pre_checksum = target_xy.and_then(|(x, y)| sample_roi_checksum(x, y));

        let exec_res = self.dispatch_os_action(&req.action, vscreen);
        *self.active_action.lock().unwrap_or_else(|e| e.into_inner()) = None;

        exec_res?;

        // 4-Probe unchanged-screen verification (NEVER blindly retries mutating clicks!)
        std::thread::sleep(Duration::from_millis(70));
        let probe = run_four_probe_verification(plat, fg_before, target_xy, pre_checksum);
        *self.last_probe.lock().unwrap_or_else(|e| e.into_inner()) = Some(probe.clone());

        Ok(json!({
            "ok": true,
            "status": "executed",
            "rule_id": decision.rule_id,
            "probe": probe,
        }))
    }

    /// Confirms or rejects a parked `RequireHardwareConfirmation` action by its 1-time token.
    pub fn resolve_confirmation(
        &self,
        token: &str,
        approve: bool,
        plat: &dyn Platform,
    ) -> Result<Value, String> {
        let entry = self
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(token)
            .ok_or_else(|| "confirmation token not found or expired".to_string())?;
        if !approve {
            return Ok(json!({ "ok": true, "status": "rejected", "token": token }));
        }
        // Re-insert briefly for `execute` to consume as hardware-confirmed
        let mut req = entry.req;
        req.confirmation_token = Some(token.to_string());
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(token.to_string(), PendingEntry { req: req.clone(), meta: entry.meta });
        self.execute(req, plat)
    }

    #[cfg(windows)]
    fn dispatch_os_action(&self, action: &DesktopActionKind, vscreen: Rect) -> Result<(), String> {
        let mut guard = HeldInputGuard::default();
        match action {
            DesktopActionKind::Move { x, y } => {
                self.glide_pointer_smooth(*x, *y, vscreen)?;
            }
            DesktopActionKind::Click { x, y, button, double } => {
                self.glide_pointer_smooth(*x, *y, vscreen)?;
                let is_right = button.eq_ignore_ascii_case("right");
                let clicks = if *double { 2 } else { 1 };
                for c in 0..clicks {
                    if self.abort_flag.load(Ordering::Acquire) {
                        return Err("aborted before click".into());
                    }
                    guard.mouse_down(is_right);
                    std::thread::sleep(Duration::from_millis(16));
                    guard.mouse_up(is_right);
                    if c + 1 < clicks {
                        std::thread::sleep(Duration::from_millis(45));
                    }
                }
            }
            DesktopActionKind::Scroll { x, y, delta_y } => {
                self.glide_pointer_smooth(*x, *y, vscreen)?;
                win_send_wheel(*delta_y);
            }
            DesktopActionKind::TypeText { text } => {
                for ch in text.chars() {
                    if self.abort_flag.load(Ordering::Acquire) {
                        return Err("aborted during typing".into());
                    }
                    win_send_unicode_char(ch);
                    std::thread::sleep(Duration::from_millis(4));
                }
            }
            DesktopActionKind::PressKey { vk, modifiers } => {
                for &m in modifiers {
                    guard.key_down(m);
                }
                if self.abort_flag.load(Ordering::Acquire) {
                    return Err("aborted during key press".into());
                }
                guard.key_down(*vk);
                std::thread::sleep(Duration::from_millis(12));
                guard.key_up(*vk);
                for &m in modifiers.iter().rev() {
                    guard.key_up(m);
                }
            }
        }
        Ok(())
    }

    #[cfg(not(windows))]
    fn dispatch_os_action(&self, _action: &DesktopActionKind, _vscreen: Rect) -> Result<(), String> {
        Err("OS desktop input execution is only supported on Windows".into())
    }

    #[cfg(windows)]
    fn glide_pointer_smooth(&self, dst_x: i32, dst_y: i32, vscreen: Rect) -> Result<(), String> {
        let (start_x, start_y) = win_cursor_pos().unwrap_or((dst_x, dst_y));
        let dist = ((dst_x - start_x) as f32).hypot((dst_y - start_y) as f32);
        let duration_ms = (dist * 0.22).clamp(40.0, 260.0) as u64;
        let pts = minimum_jerk_path((start_x, start_y), (dst_x, dst_y), duration_ms, 120);
        let mut expected = (start_x, start_y);
        let step_delay = Duration::from_millis(8); // ~125 Hz (< 15 ms human-takeover check!)
        for (px, py) in pts {
            if self.abort_flag.load(Ordering::Acquire) {
                return Err("aborted during pointer movement".into());
            }
            if let Some((cur_x, cur_y)) = win_cursor_pos()
                && detect_human_takeover(expected, (cur_x, cur_y), HUMAN_TAKEOVER_PX)
            {
                self.abort_flag.store(true, Ordering::Release);
                return Err("yielded immediately to human pointer takeover".into());
            }
            let (ax, ay) = map_virtual_desktop_abs(px, py, vscreen);
            win_send_mouse_move_abs(ax, ay);
            expected = (px, py);
            std::thread::sleep(step_delay);
        }
        Ok(())
    }
}

/// Computes a smooth quintic minimum-jerk pointer trajectory from `start` to `end`
/// (`s(t) = 10t^3 - 15t^4 + 6t^5`), matching natural human hand velocity profiles.
pub fn minimum_jerk_path(
    start: (i32, i32),
    end: (i32, i32),
    duration_ms: u64,
    hz: u32,
) -> Vec<(i32, i32)> {
    let steps = ((duration_ms as f64 * hz.max(1) as f64) / 1000.0)
        .round()
        .clamp(1.0, 120.0) as usize;
    let mut out = Vec::with_capacity(steps);
    let dx = (end.0 - start.0) as f64;
    let dy = (end.1 - start.1) as f64;
    for i in 1..=steps {
        let t = i as f64 / steps as f64;
        let s = t * t * t * (10.0 + t * (-15.0 + 6.0 * t));
        out.push((
            (start.0 as f64 + dx * s).round() as i32,
            (start.1 as f64 + dy * s).round() as i32,
        ));
    }
    out
}

/// Maps physical virtual-desktop coordinates (including negative multi-monitor origins!)
/// into Win32 `SendInput` `MOUSEEVENTF_VIRTUALDESK | MOUSEEVENTF_ABSOLUTE` `[0..=65535]` space.
pub fn map_virtual_desktop_abs(x: i32, y: i32, vscreen: Rect) -> (i32, i32) {
    let vw = vscreen.w.max(1) as f64;
    let vh = vscreen.h.max(1) as f64;
    let nx = (((x - vscreen.x) as f64 + 0.5) * 65535.0 / vw).round().clamp(0.0, 65535.0) as i32;
    let ny = (((y - vscreen.y) as f64 + 0.5) * 65535.0 / vh).round().clamp(0.0, 65535.0) as i32;
    (nx, ny)
}

/// Detects human mouse takeover when observed cursor diverges from expected synthetic position.
pub fn detect_human_takeover(expected: (i32, i32), observed: (i32, i32), threshold_px: i32) -> bool {
    let dx = (observed.0 - expected.0) as f32;
    let dy = (observed.1 - expected.1) as f32;
    dx.hypot(dy) >= threshold_px.max(1) as f32
}

fn classify_action(action: &DesktopActionKind) -> (Capability, String) {
    match action {
        DesktopActionKind::Move { x, y } => (Capability::DesktopClick, format!("move({x},{y})")),
        DesktopActionKind::Click { x, y, button, double } => (
            Capability::DesktopClick,
            format!("{}click({button}@{x},{y})", if *double { "double_" } else { "" }),
        ),
        DesktopActionKind::Scroll { x, y, delta_y } => {
            (Capability::DesktopClick, format!("scroll({delta_y}@{x},{y})"))
        }
        DesktopActionKind::TypeText { text } => (
            Capability::DesktopType,
            format!("type({} chars): {}", text.chars().count(), text.chars().take(48).collect::<String>()),
        ),
        DesktopActionKind::PressKey { vk, modifiers } => (
            Capability::DesktopType,
            format!("key(vk=0x{vk:02X}, mods={modifiers:?})"),
        ),
    }
}

fn action_coords(action: &DesktopActionKind) -> Option<(i32, i32)> {
    match action {
        DesktopActionKind::Move { x, y }
        | DesktopActionKind::Click { x, y, .. }
        | DesktopActionKind::Scroll { x, y, .. } => Some((*x, *y)),
        DesktopActionKind::TypeText { .. } | DesktopActionKind::PressKey { .. } => None,
    }
}

/// Deterministic 4-probe outcome evaluation (shared by live Windows probes & unit tests).
pub fn classify_four_probes(
    pixel_delta_detected: bool,
    cursor_busy: bool,
    window_hung: bool,
    foreground_changed: bool,
) -> ProbeReport {
    let outcome = if pixel_delta_detected || foreground_changed {
        VerificationOutcome::ObservedChange
    } else if cursor_busy || window_hung {
        // Async work in progress — NEVER blindly re-click!
        VerificationOutcome::AsyncInProgress
    } else {
        VerificationOutcome::UnchangedAmbiguous
    };
    ProbeReport {
        outcome,
        pixel_delta_detected,
        cursor_busy,
        window_hung,
        foreground_changed,
        retries_attempted: 0,
    }
}

fn run_four_probe_verification(
    plat: &dyn Platform,
    fg_before: Option<i64>,
    target_xy: Option<(i32, i32)>,
    pre_checksum: Option<u64>,
) -> ProbeReport {
    let fg_after = plat.foreground_window();
    let foreground_changed = fg_before.is_some() && fg_after != fg_before;
    let post_checksum = target_xy.and_then(|(x, y)| sample_roi_checksum(x, y));
    let pixel_delta_detected = match (pre_checksum, post_checksum) {
        (Some(a), Some(b)) => a != b,
        _ => false,
    };
    let cursor_busy = is_cursor_busy();
    let window_hung = fg_after.is_some_and(is_window_hung);
    classify_four_probes(pixel_delta_detected, cursor_busy, window_hung, foreground_changed)
}

#[cfg(windows)]
fn sample_roi_checksum(x: i32, y: i32) -> Option<u64> {
    let r = Rect::new(x - 24, y - 24, 48, 48);
    let (bgra, w, h) = crate::sense::dxgi::capture_region_bgra_native(r)?;
    Some(crate::grounding::tracker::luma_roi_checksum(
        &bgra,
        w as usize,
        h as usize,
        0,
        0,
        w as usize,
        h as usize,
    ))
}

#[cfg(not(windows))]
fn sample_roi_checksum(_x: i32, _y: i32) -> Option<u64> {
    None
}

#[cfg(windows)]
fn is_cursor_busy() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetCursorInfo, LoadCursorW, CURSORINFO, CURSOR_SHOWING, IDC_APPSTARTING, IDC_WAIT,
    };
    let mut ci = CURSORINFO {
        cbSize: std::mem::size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        if GetCursorInfo(&mut ci).is_err() || (ci.flags.0 & CURSOR_SHOWING.0) == 0 {
            return false;
        }
        let wait_h = LoadCursorW(None, IDC_WAIT).ok();
        let app_h = LoadCursorW(None, IDC_APPSTARTING).ok();
        Some(ci.hCursor) == wait_h || Some(ci.hCursor) == app_h
    }
}

#[cfg(not(windows))]
fn is_cursor_busy() -> bool {
    false
}

#[cfg(windows)]
fn is_window_hung(hwnd: i64) -> bool {
    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        IsHungAppWindow, SendMessageTimeoutW, SMTO_ABORTIFHUNG, WM_NULL,
    };
    if hwnd == 0 {
        return false;
    }
    let h = HWND(hwnd as _);
    unsafe {
        if IsHungAppWindow(h).as_bool() {
            return true;
        }
        let mut res = 0usize;
        let ok = SendMessageTimeoutW(
            h,
            WM_NULL,
            WPARAM(0),
            LPARAM(0),
            SMTO_ABORTIFHUNG,
            50,
            Some(&mut res),
        );
        ok.0 == 0
    }
}

#[cfg(not(windows))]
fn is_window_hung(_hwnd: i64) -> bool {
    false
}

/// RAII guard guaranteeing unconditional release of all held mouse buttons and keys on Drop
/// (completion, human takeover, cancellation, error, or panic!).
#[derive(Default)]
pub struct HeldInputGuard {
    pub held_vks: Vec<u16>,
    pub left_down: bool,
    pub right_down: bool,
    #[cfg(test)]
    pub released_log: Option<Arc<Mutex<Vec<String>>>>,
}

impl HeldInputGuard {
    pub fn key_down(&mut self, vk: u16) {
        #[cfg(windows)]
        win_send_vk(vk, false);
        self.held_vks.push(vk);
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn key_up(&mut self, vk: u16) {
        if let Some(pos) = self.held_vks.iter().rposition(|&k| k == vk) {
            self.held_vks.remove(pos);
        }
        #[cfg(windows)]
        win_send_vk(vk, true);
        #[cfg(test)]
        if let Some(ref log) = self.released_log {
            log.lock().unwrap().push(format!("vk_up:{vk}"));
        }
    }

    pub fn mouse_down(&mut self, right: bool) {
        #[cfg(windows)]
        win_send_mouse_btn(right, false);
        if right {
            self.right_down = true;
        } else {
            self.left_down = true;
        }
    }

    pub fn mouse_up(&mut self, right: bool) {
        #[cfg(windows)]
        win_send_mouse_btn(right, true);
        if right {
            self.right_down = false;
        } else {
            self.left_down = false;
        }
        #[cfg(test)]
        if let Some(ref log) = self.released_log {
            log.lock().unwrap().push(if right { "rmb_up".into() } else { "lmb_up".into() });
        }
    }
}

impl Drop for HeldInputGuard {
    fn drop(&mut self) {
        if self.left_down {
            self.mouse_up(false);
        }
        if self.right_down {
            self.mouse_up(true);
        }
        let leftover: Vec<u16> = self.held_vks.drain(..).rev().collect();
        for _vk in leftover {
            #[cfg(windows)]
            win_send_vk(_vk, true);
            #[cfg(test)]
            if let Some(ref log) = self.released_log {
                log.lock().unwrap().push(format!("drop_vk_up:{_vk}"));
            }
        }
    }
}

#[cfg(windows)]
fn win_cursor_pos() -> Option<(i32, i32)> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;
    let mut pt = POINT::default();
    unsafe { GetCursorPos(&mut pt).ok().map(|()| (pt.x, pt.y)) }
}

#[cfg(windows)]
fn win_send_mouse_move_abs(ax: i32, ay: i32) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_MOVE,
        MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT,
    };
    let inp = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx: ax,
                dy: ay,
                mouseData: 0,
                dwFlags: MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
                time: 0,
                dwExtraInfo: SIDELINE_INPUT_TAG,
            },
        },
    };
    unsafe {
        let _ = SendInput(&[inp], std::mem::size_of::<INPUT>() as i32);
    }
}

#[cfg(windows)]
fn win_send_mouse_btn(right: bool, up: bool) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
        MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP, MOUSEINPUT,
    };
    let flags = match (right, up) {
        (false, false) => MOUSEEVENTF_LEFTDOWN,
        (false, true) => MOUSEEVENTF_LEFTUP,
        (true, false) => MOUSEEVENTF_RIGHTDOWN,
        (true, true) => MOUSEEVENTF_RIGHTUP,
    };
    let inp = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dwFlags: flags,
                dwExtraInfo: SIDELINE_INPUT_TAG,
                ..Default::default()
            },
        },
    };
    unsafe {
        let _ = SendInput(&[inp], std::mem::size_of::<INPUT>() as i32);
    }
}

#[cfg(windows)]
fn win_send_wheel(delta_y: i32) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_WHEEL, MOUSEINPUT,
    };
    let inp = INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                mouseData: delta_y as u32,
                dwFlags: MOUSEEVENTF_WHEEL,
                dwExtraInfo: SIDELINE_INPUT_TAG,
                ..Default::default()
            },
        },
    };
    unsafe {
        let _ = SendInput(&[inp], std::mem::size_of::<INPUT>() as i32);
    }
}

#[cfg(windows)]
fn win_send_vk(vk: u16, up: bool) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP,
        VIRTUAL_KEY,
    };
    let inp = INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: 0,
                dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) },
                time: 0,
                dwExtraInfo: SIDELINE_INPUT_TAG,
            },
        },
    };
    unsafe {
        let _ = SendInput(&[inp], std::mem::size_of::<INPUT>() as i32);
    }
}

#[cfg(windows)]
fn win_send_unicode_char(ch: char) {
    use windows::Win32::UI::Input::KeyboardAndMouse::{
        SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, KEYEVENTF_UNICODE,
        VIRTUAL_KEY,
    };
    let mut buf = [0u16; 2];
    for unit in ch.encode_utf16(&mut buf).iter().copied() {
        let down = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: unit,
                    dwFlags: KEYEVENTF_UNICODE,
                    time: 0,
                    dwExtraInfo: SIDELINE_INPUT_TAG,
                },
            },
        };
        let up = INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(0),
                    wScan: unit,
                    dwFlags: KEYEVENTF_UNICODE | KEYEVENTF_KEYUP,
                    time: 0,
                    dwExtraInfo: SIDELINE_INPUT_TAG,
                },
            },
        };
        unsafe {
            let _ = SendInput(&[down, up], std::mem::size_of::<INPUT>() as i32);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimum_jerk_path_is_monotonic_and_ends_at_exact_target() {
        let pts = minimum_jerk_path((100, 200), (900, 600), 120, 120);
        assert!(pts.len() >= 10);
        assert_eq!(*pts.last().unwrap(), (900, 600));
        // Monotonic X and Y progression with smooth start/stop
        for w in pts.windows(2) {
            assert!(w[1].0 >= w[0].0 && w[1].1 >= w[0].1);
        }
    }

    #[test]
    fn virtual_desktop_abs_mapping_handles_negative_multi_monitor_origins() {
        // Left monitor at x=-1920..0, primary 0..3440 -> total width 5360
        let vscreen = Rect::new(-1920, 0, 5360, 1440);
        let (lx, ly) = map_virtual_desktop_abs(-1920, 0, vscreen);
        assert!(lx <= 20 && ly <= 50, "left edge should map near 0: ({lx},{ly})");
        let (rx, ry) = map_virtual_desktop_abs(3439, 1439, vscreen);
        assert!(rx >= 65500 && ry >= 65450, "right-bottom edge should map near 65535: ({rx},{ry})");
        let (mx, _) = map_virtual_desktop_abs(760, 720, vscreen);
        assert!((mx - 32768).abs() <= 40, "midpoint should map near 32768, got {mx}");
    }

    #[test]
    fn human_takeover_and_held_input_guard_release_unconditionally() {
        assert!(!detect_human_takeover((500, 500), (505, 504), HUMAN_TAKEOVER_PX));
        assert!(detect_human_takeover((500, 500), (522, 500), HUMAN_TAKEOVER_PX));

        let log = Arc::new(Mutex::new(Vec::<String>::new()));
        {
            let mut g = HeldInputGuard {
                held_vks: Vec::new(),
                left_down: false,
                right_down: false,
                released_log: Some(Arc::clone(&log)),
            };
            g.mouse_down(false);
            g.key_down(0x11); // Ctrl
            g.key_down(0x10); // Shift
            // Simulated early abort / panic drop without calling key_up/mouse_up!
        }
        let released = log.lock().unwrap().clone();
        assert_eq!(released, vec!["lmb_up", "drop_vk_up:16", "drop_vk_up:17"]);
    }

    #[test]
    fn four_probe_verification_never_blindly_retries_and_detects_async_busy() {
        let busy = classify_four_probes(false, true, false, false);
        assert_eq!(busy.outcome, VerificationOutcome::AsyncInProgress);
        assert_eq!(busy.retries_attempted, 0);

        let hung = classify_four_probes(false, false, true, false);
        assert_eq!(hung.outcome, VerificationOutcome::AsyncInProgress);
        assert_eq!(hung.retries_attempted, 0);

        let ok = classify_four_probes(true, false, false, false);
        assert_eq!(ok.outcome, VerificationOutcome::ObservedChange);

        let ambig = classify_four_probes(false, false, false, false);
        assert_eq!(ambig.outcome, VerificationOutcome::UnchangedAmbiguous);
        assert_eq!(ambig.retries_attempted, 0);
    }

    #[test]
    fn executor_gates_tainted_sensitive_actions_and_blocks_secrets() {
        use crate::platform::mac::StubPlatform;
        let exec = InputExecutor::new();
        let plat = StubPlatform;

        // Read-only default blocks execution unless dry_run
        let err = exec
            .execute(
                ActionRequest {
                    action: DesktopActionKind::Click { x: 100, y: 100, button: "left".into(), double: false },
                    target_label: "Save".into(),
                    target_class: TargetClass::BenignUserApp,
                    tainted_by_screen: true,
                    dry_run: false,
                    confirmation_token: None,
                },
                &plat,
            )
            .unwrap_err();
        assert!(err.contains("disabled"));

        // Tainted turn targeting Terminal requires hardware confirmation (never auto-dispatches!)
        exec.set_enabled(true);
        let res = exec
            .execute(
                ActionRequest {
                    action: DesktopActionKind::TypeText { text: "echo hi".into() },
                    target_label: "Windows Terminal".into(),
                    target_class: TargetClass::TerminalOrShell,
                    tainted_by_screen: true,
                    dry_run: true,
                    confirmation_token: None,
                },
                &plat,
            )
            .unwrap();
        assert_eq!(res["status"], "confirmation_required");

        // Secret/credential access is hard-denied even with dry_run!
        let deny = exec
            .execute(
                ActionRequest {
                    action: DesktopActionKind::TypeText { text: "cat ~/.ssh/id_rsa".into() },
                    target_label: "Terminal".into(),
                    target_class: TargetClass::CredentialOrSecretStore,
                    tainted_by_screen: true,
                    dry_run: true,
                    confirmation_token: None,
                },
                &plat,
            )
            .unwrap_err();
        assert!(deny.contains("SECRET_ACCESS_BLOCKED"));
    }
}
