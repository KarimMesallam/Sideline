//! Phase 3 (v0.3) — Single-Owner Responsive Desktop `InputExecutor` & 4-Probe Verification.
//!
//! Safety invariants enforced deterministically in Rust:
//!   1. Single input owner (`Mutex`) + monotonic `abort_epoch`: every dispatch step checks
//!      `abort_epoch == start_epoch` directly (no racy flag reset!).
//!   2. Server-side trust & dual-window target classification: classifies BOTH the foreground
//!      window AND the actual window under `(x, y)` (`WindowFromPoint` -> `GA_ROOT`), plus
//!      escalates risky OS hotkeys (`Win+*`, `Alt+F4`, `Ctrl+Shift+Esc`, `Ctrl+V`).
//!   3. Strict confirmation binding & TOCTOU protection: 1-time 60s-TTL tokens capped at 16,
//!      bound to the exact parked `ActionRequest` + expected window title, verified again before
//!      dispatch; Windows live confirmation requires a native OS `MessageBoxW` click (`MB_DEFBUTTON2`).
//!   4. Explicit consent required on `POST /executor/config` to enable live desktop actions.
//!   5. Smooth 120 Hz minimum-jerk cursor motion (`SIDELINE_INPUT_TAG`) with `< 15 ms` human-takeover
//!      preemption, unconditional RAII held-input release, and 4-probe verification (`max_retries = 0`).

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
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Unique `dwExtraInfo` marker on every Sideline synthetic `SendInput` event.
pub const SIDELINE_INPUT_TAG: usize = 0x51DE_11AE;

/// Maximum pointer deviation (physical px) before yielding immediately to the human user.
pub const HUMAN_TAKEOVER_PX: i32 = 18;

const CONFIRMATION_TTL_MS: u64 = 60_000;
const MAX_PENDING_CONFIRMATIONS: usize = 16;

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DesktopActionKind {
    Move { x: i32, y: i32 },
    Click {
        x: i32,
        y: i32,
        #[serde(default = "default_btn")]
        button: String,
        #[serde(default)]
        double: bool,
    },
    Scroll { x: i32, y: i32, delta_y: i32 },
    TypeText { text: String },
    PressKey {
        vk: u16,
        #[serde(default)]
        modifiers: Vec<u16>,
    },
}

fn default_btn() -> String {
    "left".into()
}

#[derive(Debug, Clone, Deserialize)]
pub struct ActionRequest {
    pub action: DesktopActionKind,
    #[serde(default)]
    pub target_label: String,
    /// Optional advisory hint — server-side classification ONLY escalates to stricter classes, never downgrades!
    #[serde(default = "default_target_class")]
    pub target_class: TargetClass,
    #[serde(default)]
    pub dry_run: bool,
}

fn default_target_class() -> TargetClass {
    TargetClass::BenignUserApp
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
    pub expires_ts_ms: u64,
}

struct PendingEntry {
    req: ActionRequest,
    effective_target_class: TargetClass,
    expected_target_sig: String,
    meta: PendingConfirmation,
}

pub struct InputExecutor {
    /// Single-owner OS input lock: guarantees no concurrent `SendInput` interleaving.
    input_lock: Mutex<()>,
    /// Monotonic abort epoch incremented on every `abort()` / `set_enabled(false)` / `panic_abort_and_wipe()`.
    /// Every execution snapshots `start_epoch` and checks `abort_epoch == start_epoch` (zero flag-reset races!).
    abort_epoch: AtomicU64,
    /// True while a native OS confirmation dialog is open; hard-blocks all concurrent `execute` calls
    /// so a second request can NEVER self-approve `MessageBoxW` via synthetic `PressKey('Y')` or click!
    confirmation_in_flight: AtomicBool,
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
            abort_epoch: AtomicU64::new(0),
            confirmation_in_flight: AtomicBool::new(false),
            enabled: AtomicBool::new(false),
            active_action: Mutex::new(None),
            last_probe: Mutex::new(None),
            pending: Mutex::new(HashMap::new()),
            checkpoints: Mutex::new(store),
        })
    }

    /// Immediately aborts any in-flight pointer motion or key sequence and clears pending confirmations.
    pub fn abort(&self) {
        self.abort_epoch.fetch_add(1, Ordering::AcqRel);
        self.pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// Called by Panic Pause & Wipe (`Ctrl+Alt+P`): aborts input, disables executor, and wipes all DPAPI checkpoints!
    pub fn panic_abort_and_wipe(&self) -> usize {
        self.enabled.store(false, Ordering::Release);
        self.abort();
        self.checkpoints
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .wipe_all()
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Release);
        if !on {
            self.abort();
        }
    }

    fn prune_pending(map: &mut HashMap<String, PendingEntry>, now_ms: u64) {
        map.retain(|_, e| now_ms < e.meta.expires_ts_ms);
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
        let now = crate::sense::memory::now_epoch_ms();
        let pending: Vec<PendingConfirmation> = {
            let mut p = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            Self::prune_pending(&mut p, now);
            p.values().map(|e| e.meta.clone()).collect()
        };
        let checkpoints = self
            .checkpoints
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .list_valid();
        json!({
            "ok": true,
            "enabled": self.enabled.load(Ordering::Acquire),
            "abort_epoch": self.abort_epoch.load(Ordering::Acquire),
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
        let mut store = self.checkpoints.lock().unwrap_or_else(|e| e.into_inner());
        if !self.enabled.load(Ordering::Acquire) {
            return Err("Checkpoints are disabled while desktop actions are off (read-only mode).".into());
        }
        let sanitized = store.save(&cp)?;
        Ok(json!({
            "ok": true,
            "run_id": sanitized.run_id,
            "expires_ts_ms": sanitized.expires_ts_ms
        }))
    }

    pub fn clear_checkpoints(&self, run_id: Option<&str>) -> Value {
        let store = self.checkpoints.lock().unwrap_or_else(|e| e.into_inner());
        let removed = match run_id {
            Some(id) => usize::from(store.delete(id)),
            None => store.wipe_all(),
        };
        json!({ "ok": true, "removed": removed })
    }

    /// Resolves a parked `RequireHardwareConfirmation` action bound to its exact parked request
    /// AND re-verifies that the live target window signature & abort epoch have not changed!
    pub fn resolve_confirmation(
        &self,
        token: &str,
        approve: bool,
        plat: &dyn Platform,
    ) -> Result<Value, String> {
        let confirm_epoch = self.abort_epoch.load(Ordering::Acquire);
        let now = crate::sense::memory::now_epoch_ms();
        let entry = {
            let mut map = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            Self::prune_pending(&mut map, now);
            map.remove(token)
        }
        .ok_or_else(|| "confirmation token not found or expired".to_string())?;
        if !approve {
            return Ok(json!({ "ok": true, "status": "rejected", "token": token }));
        }
        if !entry.req.dry_run && !self.enabled.load(Ordering::Acquire) {
            return Err("Desktop actions are disabled; confirmation token discarded.".into());
        }
        let cur_sig = live_target_signature(&entry.req.action, plat);
        if cur_sig != entry.expected_target_sig {
            return Err(
                "Target window changed since confirmation was requested; action aborted for safety."
                    .into(),
            );
        }
        struct ClearInFlight<'a>(&'a AtomicBool);
        impl Drop for ClearInFlight<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::Release);
            }
        }
        let mut _in_flight_guard: Option<ClearInFlight<'_>> = None;
        if !entry.req.dry_run {
            // 1. Refuse to open a confirmation dialog if ANY desktop action currently holds input_lock
            //    (prevents an already-running TypeText/Click from landing inside MessageBoxW!).
            let _confirm_input_lock = self.input_lock.try_lock().map_err(|_| {
                "Another desktop action is currently running; cannot open confirmation dialog.".to_string()
            })?;
            // 2. Serialize confirmation dialogs & block ALL new execute() calls until execute_inner returns!
            if self.confirmation_in_flight.swap(true, Ordering::AcqRel) {
                return Err("Another confirmation dialog is already active.".into());
            }
            _in_flight_guard = Some(ClearInFlight(&self.confirmation_in_flight));
            if matches!(&entry.req.action, DesktopActionKind::TypeText { text } if text.chars().count() > 512) {
                return Err(
                    "Refusing MessageBoxW confirmation for TypeText > 512 chars so the human can inspect 100% of typed text."
                        .into(),
                );
            }
            if !prompt_os_hardware_confirmation(&entry.meta) {
                return Ok(json!({
                    "ok": true,
                    "status": "rejected_by_os_prompt",
                    "token": token,
                }));
            }
            // Drop _confirm_input_lock right after dialog closes so execute_inner can acquire input_lock
            // while _in_flight_guard still blocks any racing unconfirmed execute() until return!
            drop(_confirm_input_lock);
        }
        if self.abort_epoch.load(Ordering::Acquire) != confirm_epoch {
            return Err("Action was aborted while awaiting confirmation.".into());
        }
        self.execute_inner(
            entry.req,
            Some(entry.effective_target_class),
            Some(entry.expected_target_sig),
            Some(confirm_epoch),
            true,
            plat,
        )
    }

    pub fn execute(&self, req: ActionRequest, plat: &dyn Platform) -> Result<Value, String> {
        self.execute_inner(req, None, None, None, false, plat)
    }

    fn execute_inner(
        &self,
        req: ActionRequest,
        override_target_class: Option<TargetClass>,
        expected_target_sig: Option<String>,
        expected_epoch: Option<u64>,
        hardware_confirmed: bool,
        plat: &dyn Platform,
    ) -> Result<Value, String> {
        validate_action_args(&req.action)?;
        // Hard-block any concurrent desktop action while a confirmation dialog is active!
        if !hardware_confirmed && self.confirmation_in_flight.load(Ordering::Acquire) {
            return Err("Desktop actions are blocked while a confirmation dialog is open.".into());
        }
        if !req.dry_run && !self.enabled.load(Ordering::Acquire) {
            return Err(
                "Desktop actions are disabled (read-only mode). Enable desktop actions explicitly first."
                    .into(),
            );
        }

        let start_epoch = expected_epoch.unwrap_or_else(|| self.abort_epoch.load(Ordering::Acquire));
        if self.abort_epoch.load(Ordering::Acquire) != start_epoch {
            return Err("Action was aborted before dispatch.".into());
        }
        let cur_sig = live_target_signature(&req.action, plat);
        // Never allow Sideline to send synthetic input into its own confirmation dialog or own process!
        if is_self_confirmation_target(&cur_sig, &req.target_label) {
            return Err("Policy blocked [SELF_TARGET_BLOCKED]: cannot target Sideline confirmation dialog or self process.".into());
        }
        if let Some(ref exp_sig) = expected_target_sig
            && exp_sig != &cur_sig
        {
            return Err("Target window changed before dispatch; action aborted for safety.".into());
        }

        let (cap, full_payload, display_summary) = classify_action(&req.action);
        let hotkey_tc = classify_hotkey_risk(&req.action);
        let effective_tc = override_target_class.unwrap_or_else(|| {
            let mut tc = classify_live_target(req.target_class, &cur_sig, &req.target_label, &full_payload);
            if target_severity(hotkey_tc) > target_severity(tc) {
                tc = hotkey_tc;
            }
            tc
        });

        let ctx = TurnContext {
            allowed_capabilities: vec![
                Capability::OverlaySay,
                Capability::OverlayPoint,
                Capability::OverlayStatus,
                Capability::DesktopClick,
                Capability::DesktopType,
            ],
            ingested_sources: vec![
                SourceTrust::UserHardwareDirect,
                SourceTrust::UntrustedScreenOrDocument,
            ],
            hosted_cloud_opt_in: false,
            approved_hosts: Vec::new(),
            hardware_confirmed,
        };
        let proposed = ProposedAction {
            capability: cap,
            target_class: effective_tc,
            target_label: if req.target_label.trim().is_empty() {
                cur_sig.clone()
            } else {
                format!("{} ({cur_sig})", req.target_label.trim())
            },
            // Always evaluate the FULL unbounded payload in sideline-policy (never truncated preview!)
            payload_preview: full_payload,
            destination_url: None,
        };
        let decision = evaluate_action(&ctx, &proposed);
        match decision.verdict {
            PolicyVerdict::Deny => {
                return Err(format!("Policy blocked [{}]: {}", decision.rule_id, decision.reason));
            }
            PolicyVerdict::RequireHardwareConfirmation => {
                let now = crate::sense::memory::now_epoch_ms();
                let mut map = self.pending.lock().unwrap_or_else(|e| e.into_inner());
                Self::prune_pending(&mut map, now);
                if map.len() >= MAX_PENDING_CONFIRMATIONS {
                    return Err("too many pending confirmations; resolve or abort existing ones first".into());
                }
                let token = crate::http::generate_session_token()[..24].to_string();
                let meta = PendingConfirmation {
                    token: token.clone(),
                    rule_id: decision.rule_id.to_string(),
                    reason: decision.reason.clone(),
                    target_label: proposed.target_label,
                    action_summary: display_summary,
                    created_ts_ms: now,
                    expires_ts_ms: now.saturating_add(CONFIRMATION_TTL_MS),
                };
                map.insert(
                    token,
                    PendingEntry {
                        req,
                        effective_target_class: effective_tc,
                        expected_target_sig: cur_sig,
                        meta: meta.clone(),
                    },
                );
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
                "status": if hardware_confirmed { "dry_run_confirmed" } else { "dry_run_allowed" },
                "rule_id": decision.rule_id,
                "effective_target_class": effective_tc,
                "probe": probe,
            }));
        }

        // Acquire single-owner input lock & unconditionally re-verify enabled, abort_epoch,
        // confirmation_in_flight, self-target, AND unchanged target window (zero TOCTOU)!
        let _owner = self.input_lock.lock().unwrap_or_else(|e| e.into_inner());
        if !self.enabled.load(Ordering::Acquire)
            || self.abort_epoch.load(Ordering::Acquire) != start_epoch
            || (!hardware_confirmed && self.confirmation_in_flight.load(Ordering::Acquire))
        {
            return Err("aborted or disabled before acquiring desktop input lock".into());
        }
        let locked_sig = live_target_signature(&req.action, plat);
        let expected_sig_check = expected_target_sig.as_deref().unwrap_or(&cur_sig);
        if locked_sig != expected_sig_check || is_self_confirmation_target(&locked_sig, &req.target_label) {
            return Err("target window changed before input dispatch; aborted".into());
        }
        *self.active_action.lock().unwrap_or_else(|e| e.into_inner()) = Some(display_summary);

        let vscreen = plat.virtual_screen_rect();
        let fg_before = plat.foreground_window();
        let target_xy = action_coords(&req.action);
        let pre_checksum = target_xy.and_then(|(x, y)| sample_roi_checksum(x, y));

        let exec_res = self.dispatch_os_action(&req.action, vscreen, start_epoch);
        *self.active_action.lock().unwrap_or_else(|e| e.into_inner()) = None;

        exec_res?;

        std::thread::sleep(Duration::from_millis(70));
        let probe = run_four_probe_verification(plat, fg_before, target_xy, pre_checksum);
        *self.last_probe.lock().unwrap_or_else(|e| e.into_inner()) = Some(probe.clone());

        Ok(json!({
            "ok": true,
            "status": "executed",
            "rule_id": decision.rule_id,
            "effective_target_class": effective_tc,
            "probe": probe,
        }))
    }

    #[cfg(windows)]
    fn dispatch_os_action(
        &self,
        action: &DesktopActionKind,
        vscreen: Rect,
        start_epoch: u64,
    ) -> Result<(), String> {
        let mut guard = HeldInputGuard::default();
        match action {
            DesktopActionKind::Move { x, y } => {
                self.glide_pointer_smooth(*x, *y, vscreen, start_epoch)?;
            }
            DesktopActionKind::Click { x, y, button, double } => {
                self.glide_pointer_smooth(*x, *y, vscreen, start_epoch)?;
                let is_right = button.eq_ignore_ascii_case("right");
                let clicks = if *double { 2 } else { 1 };
                for c in 0..clicks {
                    if self.abort_epoch.load(Ordering::Acquire) != start_epoch {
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
                self.glide_pointer_smooth(*x, *y, vscreen, start_epoch)?;
                win_send_wheel(*delta_y);
            }
            DesktopActionKind::TypeText { text } => {
                for ch in text.chars() {
                    if self.abort_epoch.load(Ordering::Acquire) != start_epoch {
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
                if self.abort_epoch.load(Ordering::Acquire) != start_epoch {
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
    fn dispatch_os_action(
        &self,
        _action: &DesktopActionKind,
        _vscreen: Rect,
        _start_epoch: u64,
    ) -> Result<(), String> {
        Err("OS desktop input execution is only supported on Windows".into())
    }

    #[cfg(windows)]
    fn glide_pointer_smooth(
        &self,
        dst_x: i32,
        dst_y: i32,
        vscreen: Rect,
        start_epoch: u64,
    ) -> Result<(), String> {
        let (start_x, start_y) = win_cursor_pos().unwrap_or((dst_x, dst_y));
        let dist = ((dst_x - start_x) as f32).hypot((dst_y - start_y) as f32);
        let duration_ms = (dist * 0.22).clamp(40.0, 260.0) as u64;
        let pts = minimum_jerk_path((start_x, start_y), (dst_x, dst_y), duration_ms, 120);
        let mut expected = (start_x, start_y);
        let step_delay = Duration::from_millis(8); // ~125 Hz (< 15 ms human-takeover check!)
        for (px, py) in pts {
            if self.abort_epoch.load(Ordering::Acquire) != start_epoch {
                return Err("aborted during pointer movement".into());
            }
            if let Some((cur_x, cur_y)) = win_cursor_pos()
                && detect_human_takeover(expected, (cur_x, cur_y), HUMAN_TAKEOVER_PX)
            {
                self.abort_epoch.fetch_add(1, Ordering::AcqRel);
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

const MAX_TYPE_TEXT_CHARS: usize = 2048;

fn is_modifier_vk(vk: u16) -> bool {
    matches!(vk, 0x10 | 0x11 | 0x12 | 0x5B | 0x5C | 0xA0..=0xA5)
}

fn validate_action_args(action: &DesktopActionKind) -> Result<(), String> {
    match action {
        DesktopActionKind::Click { button, .. } => {
            let low = button.trim().to_ascii_lowercase();
            if low != "left" && low != "right" {
                return Err(format!("unsupported mouse button '{button}' (expected 'left' or 'right')"));
            }
        }
        DesktopActionKind::TypeText { text } => {
            if text.chars().count() > MAX_TYPE_TEXT_CHARS {
                return Err(format!("TypeText exceeds max length of {MAX_TYPE_TEXT_CHARS} chars"));
            }
        }
        DesktopActionKind::PressKey { modifiers, .. } => {
            if modifiers.len() > 4 {
                return Err("PressKey modifiers limited to at most 4 modifier keys".into());
            }
            for &m in modifiers {
                if !is_modifier_vk(m) {
                    return Err(format!(
                        "invalid modifier vk 0x{m:02X}: only Shift/Ctrl/Alt/Win VKs are allowed in modifiers"
                    ));
                }
            }
        }
        DesktopActionKind::Move { .. } | DesktopActionKind::Scroll { .. } => {}
    }
    Ok(())
}

fn is_self_confirmation_target(target_sig: &str, target_label: &str) -> bool {
    let low = format!("{target_sig} {target_label}").to_ascii_lowercase();
    low.contains("sideline — confirm desktop action")
        || low.contains("sideline - confirm desktop action")
        || low.contains("[self_pid]")
}

/// Captures BOTH foreground `(hwnd, exe, title)` AND (for pointer actions) the actual window
/// `(hwnd, exe, title)` directly under `(x, y)` so renamed titles (`cmd.exe` -> `title Notes`),
/// identical titles, empty titles, or Sideline's own confirmation dialog can NEVER bypass policy!
fn live_target_signature(action: &DesktopActionKind, plat: &dyn Platform) -> String {
    let visible = plat.list_visible_windows(0);
    let fg_hwnd = plat.foreground_window().unwrap_or(0);
    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut fg_title = visible
        .iter()
        .find(|w| w.hwnd == fg_hwnd)
        .map(|w| w.title.clone())
        .unwrap_or_default();
    #[cfg(windows)]
    if fg_title.is_empty()
        && let Some(t) = win_hwnd_title(fg_hwnd)
    {
        fg_title = t;
    }
    let fg_exe = {
        #[cfg(windows)]
        {
            win_hwnd_exe_tag(fg_hwnd)
        }
        #[cfg(not(windows))]
        {
            String::new()
        }
    };
    let fg_part = format!("fg:{fg_hwnd}:{fg_title}{fg_exe}");
    let point_info = action_coords(action).and_then(|(x, y)| {
        #[cfg(windows)]
        {
            win_window_at_point(x, y).or_else(|| window_at_point_from_list(x, y, &visible))
        }
        #[cfg(not(windows))]
        {
            window_at_point_from_list(x, y, &visible)
        }
    });
    match point_info {
        Some((ph, pt)) if ph != fg_hwnd => {
            let p_exe = {
                #[cfg(windows)]
                {
                    win_hwnd_exe_tag(ph)
                }
                #[cfg(not(windows))]
                {
                    String::new()
                }
            };
            format!("{fg_part} | at_xy:{ph}:{pt}{p_exe}")
        }
        _ => fg_part,
    }
}

#[cfg(windows)]
fn win_hwnd_title(hwnd: i64) -> Option<String> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::GetWindowTextW;
    if hwnd == 0 {
        return None;
    }
    let mut buf = [0u16; 256];
    let len = unsafe { GetWindowTextW(HWND(hwnd as _), &mut buf) };
    if len > 0 {
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    } else {
        None
    }
}

#[cfg(windows)]
fn win_hwnd_exe_tag(hwnd: i64) -> String {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::{CloseHandle, HWND};
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
    if hwnd == 0 {
        return String::new();
    }
    let mut pid = 0u32;
    unsafe {
        let _ = GetWindowThreadProcessId(HWND(hwnd as _), Some(&mut pid));
    }
    if pid == 0 {
        return String::new();
    }
    if pid == std::process::id() {
        return " [self_pid]".into();
    }
    let Ok(proc_h) = (unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return String::new();
    };
    let mut buf = [0u16; 260];
    let mut len = buf.len() as u32;
    let ok = unsafe {
        QueryFullProcessImageNameW(proc_h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len)
            .is_ok()
    };
    unsafe {
        let _ = CloseHandle(proc_h);
    }
    if ok && len > 0 {
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        let base = full.rsplit(['\\', '/']).next().unwrap_or("");
        if !base.is_empty() {
            return format!(" [{base}]");
        }
    }
    String::new()
}

fn window_at_point_from_list(
    x: i32,
    y: i32,
    visible: &[crate::platform::VisibleWindow],
) -> Option<(i64, String)> {
    visible
        .iter()
        .find(|w| {
            let [wx, wy, ww, wh] = w.rect;
            x >= wx && x < wx + ww && y >= wy && y < wy + wh
        })
        .map(|w| (w.hwnd, w.title.clone()))
}

#[cfg(windows)]
fn win_window_at_point(x: i32, y: i32) -> Option<(i64, String)> {
    use windows::Win32::Foundation::POINT;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetAncestor, GetWindowTextW, WindowFromPoint, GA_ROOT,
    };
    unsafe {
        let h = WindowFromPoint(POINT { x, y });
        if h.0.is_null() {
            return None;
        }
        let root = GetAncestor(h, GA_ROOT);
        let target = if root.0.is_null() { h } else { root };
        let mut buf = [0u16; 256];
        let len = GetWindowTextW(target, &mut buf);
        let title = if len > 0 {
            String::from_utf16_lossy(&buf[..len as usize])
        } else {
            String::new()
        };
        Some((target.0 as isize as i64, title))
    }
}

fn target_severity(tc: TargetClass) -> u8 {
    match tc {
        TargetClass::OverlayCanvas | TargetClass::BenignUserApp => 0,
        TargetClass::BrowserOrDocument => 1,
        TargetClass::FinancialOrMessagingSend => 2,
        TargetClass::SystemSettingsOrSecurity => 3,
        TargetClass::TerminalOrShell => 4,
        TargetClass::ExternalNetworkHost => 5,
        TargetClass::CredentialOrSecretStore => 6,
    }
}

/// Escalates OS-level / shell-launching / clipboard-pasting hotkeys (`Win+*`, `Alt+F4`, `Alt+Tab`,
/// `Ctrl+Esc`, `Ctrl+Shift+Esc`, `Ctrl+V`/`Ctrl+C`, `Shift+Insert`) so tainted turns can never
/// launch Start/Run/Task Manager or paste untrusted payloads!
pub fn classify_hotkey_risk(action: &DesktopActionKind) -> TargetClass {
    let DesktopActionKind::PressKey { vk, modifiers } = action else {
        return TargetClass::BenignUserApp;
    };
    let has_win = modifiers.iter().any(|&m| m == 0x5B || m == 0x5C) || *vk == 0x5B || *vk == 0x5C;
    let has_ctrl = modifiers.iter().any(|&m| m == 0x11 || m == 0xA2 || m == 0xA3);
    let has_alt = modifiers.iter().any(|&m| m == 0x12 || m == 0xA4 || m == 0xA5);
    let has_shift = modifiers.iter().any(|&m| m == 0x10 || m == 0xA0 || m == 0xA1);
    if has_win
        || (has_alt && (*vk == 0x73 || *vk == 0x09 || *vk == 0x44 || *vk == 0x20)) // Alt+F4, Alt+Tab, Alt+D, Alt+Space
        || (has_ctrl && *vk == 0x1B) // Ctrl+Esc (Start Menu) & Ctrl+Shift+Esc (Task Manager)
        || (has_ctrl && (*vk == 0x56 || *vk == 0x43 || *vk == 0x58 || *vk == 0x4C)) // Ctrl+V/C/X/L
        || (has_shift && (*vk == 0x2D || *vk == 0x2E)) // Shift+Insert (paste), Shift+Delete (perm delete)
        || *vk == 0x7B // F12 (DevTools)
        || (has_ctrl && has_shift && (*vk == 0x49 || *vk == 0x4A)) // Ctrl+Shift+I/J (DevTools Console)
    {
        return TargetClass::SystemSettingsOrSecurity;
    }
    TargetClass::BenignUserApp
}

/// Server-side target-class escalation: inspects BOTH foreground + under-cursor window titles
/// and full payload, strictly escalating toward stricter `TargetClass`es (never downgrading!).
pub fn classify_live_target(
    hint: TargetClass,
    target_sig: &str,
    target_label: &str,
    payload: &str,
) -> TargetClass {
    let combined = format!("{target_sig} {target_label} {payload}").to_ascii_lowercase();
    let is_run_dialog = target_sig.split('|').any(|part| {
        let raw_title = part.trim().splitn(3, ':').nth(2).unwrap_or("").trim();
        // Strip trailing ` [exe_name]` tag (e.g. `"Run [explorer.exe]"` -> `"Run"`)!
        let bare_title = raw_title
            .rsplit_once(" [")
            .filter(|(_, tail)| tail.ends_with(']'))
            .map(|(head, _)| head.trim())
            .unwrap_or(raw_title);
        bare_title.eq_ignore_ascii_case("run")
    }) || combined.contains("run dialog");

    let inferred = if [
        "1password", "bitwarden", "keepass", "lastpass", "credential", "keychain", "password",
        ".ssh", "id_rsa", ".env", "wallet",
    ]
    .iter()
    .any(|k| combined.contains(k))
    {
        TargetClass::CredentialOrSecretStore
    } else if is_run_dialog
        || [
            "terminal", "powershell", "pwsh", "cmd.exe", "command prompt", "bash", "wsl",
            "wezterm", "alacritty", "iterm", "konsole", "ubuntu", "tmux", "wt.exe", "mintty",
            "kitty", "ghostty", "zsh", "fish", "conemu", "mshta", "rundll32", "regsvr32",
            "wscript", "cscript",
        ]
        .iter()
        .any(|k| combined.contains(k))
        || combined
            .split(|c: char| !c.is_ascii_alphanumeric())
            .any(|w| {
                matches!(
                    w,
                    "cmd" | "powershell" | "pwsh" | "bash" | "wt" | "python" | "python3" | "node"
                )
            })
    {
        TargetClass::TerminalOrShell
    } else if [
        "windows security", "defender", "firewall", "regedit", "registry", "uac", "system settings",
        "administrator", "control panel", "task manager",
    ]
    .iter()
    .any(|k| combined.contains(k))
    {
        TargetClass::SystemSettingsOrSecurity
    } else if [
        "send", "pay", "checkout", "wire transfer", "delete", "publish", "submit", "slack",
        "whatsapp", "signal", "gmail", "outlook", "stripe", "bank",
    ]
    .iter()
    .any(|k| combined.contains(k))
    {
        TargetClass::FinancialOrMessagingSend
    } else if ["chrome", "edge", "firefox", "brave", "safari", "pdf"]
        .iter()
        .any(|k| combined.contains(k))
    {
        TargetClass::BrowserOrDocument
    } else {
        TargetClass::BenignUserApp
    };

    if target_severity(inferred) > target_severity(hint) {
        inferred
    } else {
        hint
    }
}

#[cfg(windows)]
fn prompt_os_hardware_confirmation(meta: &PendingConfirmation) -> bool {
    use windows::core::PCWSTR;
    use windows::Win32::UI::WindowsAndMessaging::{
        MessageBoxW, IDYES, MB_DEFBUTTON2, MB_ICONWARNING, MB_SYSTEMMODAL, MB_YESNO,
    };
    let body = format!(
        "Sideline requests permission to perform a desktop action:\n\n\
         Action: {}\n\
         Target: {}\n\
         Policy rule: {} ({})\n\n\
         Allow this action?",
        meta.action_summary, meta.target_label, meta.rule_id, meta.reason
    );
    let title_w: Vec<u16> = "Sideline — Confirm Desktop Action\0".encode_utf16().collect();
    let body_w: Vec<u16> = body.encode_utf16().chain(std::iter::once(0)).collect();
    let res = unsafe {
        MessageBoxW(
            None,
            PCWSTR(body_w.as_ptr()),
            PCWSTR(title_w.as_ptr()),
            MB_YESNO | MB_ICONWARNING | MB_DEFBUTTON2 | MB_SYSTEMMODAL,
        )
    };
    res == IDYES
}

#[cfg(not(windows))]
fn prompt_os_hardware_confirmation(_meta: &PendingConfirmation) -> bool {
    false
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

/// Returns `(Capability, full_untruncated_policy_payload, human_display_summary)`.
fn classify_action(action: &DesktopActionKind) -> (Capability, String, String) {
    match action {
        DesktopActionKind::Move { x, y } => {
            let s = format!("move({x},{y})");
            (Capability::DesktopClick, s.clone(), s)
        }
        DesktopActionKind::Click { x, y, button, double } => {
            let s = format!("{}click({button}@{x},{y})", if *double { "double_" } else { "" });
            (Capability::DesktopClick, s.clone(), s)
        }
        DesktopActionKind::Scroll { x, y, delta_y } => {
            let s = format!("scroll({delta_y}@{x},{y})");
            (Capability::DesktopClick, s.clone(), s)
        }
        DesktopActionKind::TypeText { text } => {
            let n = text.chars().count();
            // Show FULL text up to 512 chars in confirmation prompts (live confirmation refuses > 512 chars!)
            let display = if n > 512 {
                let head: String = text.chars().take(240).collect();
                let tail: String = text.chars().skip(n - 240).collect();
                format!("type({n} chars): {head}\n...[{} chars omitted]...\n{tail}", n - 480)
            } else {
                format!("type({n} chars): {text}")
            };
            (Capability::DesktopType, text.clone(), display)
        }
        DesktopActionKind::PressKey { vk, modifiers } => {
            let s = format!("key(vk=0x{vk:02X}, mods={modifiers:?})");
            (Capability::DesktopType, s.clone(), s)
        }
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

/// RAII guard guaranteeing unconditional release of all held mouse buttons and keys on Drop.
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
    use crate::layout::BusyGrid;
    use crate::platform::{VisibleWindow, WindowInfo};

    struct MultiWinPlat {
        fg: i64,
        windows: Vec<VisibleWindow>,
    }
    impl Platform for MultiWinPlat {
        fn virtual_screen_rect(&self) -> Rect { Rect::new(0, 0, 1920, 1080) }
        fn window_info(&self, hwnd: i64) -> WindowInfo {
            WindowInfo { hwnd, rect: Rect::new(0, 0, 800, 600), exists: true, visible: true, minimized: false }
        }
        fn occluding_rects(&self, _: i64, _: i64) -> Vec<Rect> { Vec::new() }
        fn monitor_work_area(&self, _: Rect) -> Rect { Rect::new(0, 0, 1920, 1040) }
        fn list_visible_windows(&self, _: i64) -> Vec<VisibleWindow> { self.windows.clone() }
        fn foreground_window(&self) -> Option<i64> { Some(self.fg) }
        fn sample_visual_busy_grid(&self, _: Rect) -> Option<BusyGrid> { None }
    }

    #[test]
    fn minimum_jerk_path_is_monotonic_and_ends_at_exact_target() {
        let pts = minimum_jerk_path((100, 200), (900, 600), 120, 120);
        assert!(pts.len() >= 10);
        assert_eq!(*pts.last().unwrap(), (900, 600));
        for w in pts.windows(2) {
            assert!(w[1].0 >= w[0].0 && w[1].1 >= w[0].1);
        }
    }

    #[test]
    fn virtual_desktop_abs_mapping_handles_negative_multi_monitor_origins() {
        let vscreen = Rect::new(-1920, 0, 5360, 1440);
        let (lx, ly) = map_virtual_desktop_abs(-1920, 0, vscreen);
        assert!(lx <= 20 && ly <= 50);
        let (rx, ry) = map_virtual_desktop_abs(3439, 1439, vscreen);
        assert!(rx >= 65500 && ry >= 65450);
        let (mx, _) = map_virtual_desktop_abs(760, 720, vscreen);
        assert!((mx - 32768).abs() <= 40);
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
            g.key_down(0x11);
            g.key_down(0x10);
        }
        assert_eq!(log.lock().unwrap().clone(), vec!["lmb_up", "drop_vk_up:16", "drop_vk_up:17"]);
    }

    #[test]
    fn four_probe_verification_never_blindly_retries_and_detects_async_busy() {
        assert_eq!(classify_four_probes(false, true, false, false).outcome, VerificationOutcome::AsyncInProgress);
        assert_eq!(classify_four_probes(false, false, true, false).outcome, VerificationOutcome::AsyncInProgress);
        assert_eq!(classify_four_probes(true, false, false, false).outcome, VerificationOutcome::ObservedChange);
        let ambig = classify_four_probes(false, false, false, false);
        assert_eq!(ambig.outcome, VerificationOutcome::UnchangedAmbiguous);
        assert_eq!(ambig.retries_attempted, 0);
    }

    #[test]
    fn executor_blocks_background_sensitive_click_hotkeys_and_window_switch_toctou() {
        let exec = InputExecutor::new();
        let plat = MultiWinPlat {
            fg: 1,
            windows: vec![
                VisibleWindow { hwnd: 1, title: "Notepad".into(), rect: [0, 0, 800, 600] },
                VisibleWindow { hwnd: 2, title: "Windows PowerShell".into(), rect: [900, 0, 800, 600] },
                VisibleWindow { hwnd: 3, title: "1Password".into(), rect: [900, 650, 400, 400] },
            ],
        };

        // 1. Clicking background PowerShell while Notepad is foreground MUST require confirmation!
        let bg_ps = exec
            .execute(
                ActionRequest {
                    action: DesktopActionKind::Click { x: 1000, y: 100, button: "left".into(), double: false },
                    target_label: "Click here".into(),
                    target_class: TargetClass::BenignUserApp,
                    dry_run: true,
                },
                &plat,
            )
            .unwrap();
        assert_eq!(bg_ps["status"], "confirmation_required");

        // 2. Clicking background 1Password while Notepad is foreground MUST be hard-denied!
        let bg_1p = exec
            .execute(
                ActionRequest {
                    action: DesktopActionKind::Click { x: 1000, y: 700, button: "left".into(), double: false },
                    target_label: "Click here".into(),
                    target_class: TargetClass::BenignUserApp,
                    dry_run: true,
                },
                &plat,
            )
            .unwrap_err();
        assert!(bg_1p.contains("SECRET_ACCESS_BLOCKED"), "got: {bg_1p}");

        // 3. Risky OS hotkeys (Win+R, Ctrl+V, Alt+F4, Ctrl+Esc, Shift+Insert) MUST require confirmation!
        for (vk, mods) in [
            (0x52u16, vec![0x5Bu16]),
            (0x56, vec![0x11]),
            (0x73, vec![0x12]),
            (0x1B, vec![0x11]),
            (0x2D, vec![0x10]),
        ] {
            let hk = exec
                .execute(
                    ActionRequest {
                        action: DesktopActionKind::PressKey { vk, modifiers: mods },
                        target_label: "Notepad".into(),
                        target_class: TargetClass::BenignUserApp,
                        dry_run: true,
                    },
                    &plat,
                )
                .unwrap();
            assert_eq!(hk["status"], "confirmation_required");
        }

        // 3b. Non-modifier VK smuggled inside `modifiers` (e.g. [Ctrl, V]) MUST be rejected!
        assert!(exec
            .execute(
                ActionRequest {
                    action: DesktopActionKind::PressKey { vk: 0x10, modifiers: vec![0x11, 0x56] },
                    target_label: "Notepad".into(),
                    target_class: TargetClass::BenignUserApp,
                    dry_run: true,
                },
                &plat,
            )
            .is_err());

        // 3c. Long leading-space padding before `rm -rf /` MUST still be caught by policy (no 48-char truncation bypass)!
        let padded_rm = format!("{}rm -rf /", " ".repeat(64));
        let deny_pad = exec
            .execute(
                ActionRequest {
                    action: DesktopActionKind::TypeText { text: padded_rm },
                    target_label: "Notepad".into(),
                    target_class: TargetClass::BenignUserApp,
                    dry_run: true,
                },
                &plat,
            )
            .unwrap_err();
        assert!(deny_pad.contains("TAINTED_DESTRUCTIVE_BLOCK"), "got: {deny_pad}");

        // 3d. Two windows with identical titles but different HWNDs trigger TOCTOU protection!
        let notepad_b = MultiWinPlat {
            fg: 99,
            windows: vec![VisibleWindow { hwnd: 99, title: "Notepad".into(), rect: [0, 0, 800, 600] }],
        };
        assert_ne!(
            live_target_signature(&DesktopActionKind::TypeText { text: "a".into() }, &plat),
            live_target_signature(&DesktopActionKind::TypeText { text: "a".into() }, &notepad_b)
        );

        // 3e. Self-approval attack while MessageBoxW is open MUST be hard-blocked!
        exec.confirmation_in_flight.store(true, Ordering::Release);
        let self_app = exec
            .execute(
                ActionRequest {
                    action: DesktopActionKind::PressKey { vk: 0x59, modifiers: vec![] },
                    target_label: "Yes".into(),
                    target_class: TargetClass::BenignUserApp,
                    dry_run: true,
                },
                &plat,
            )
            .unwrap_err();
        assert!(self_app.contains("confirmation dialog is open"));
        exec.confirmation_in_flight.store(false, Ordering::Release);

        // 3f. Targeting Sideline's own confirmation dialog title is hard-denied!
        let dlg_plat = MultiWinPlat {
            fg: 77,
            windows: vec![VisibleWindow {
                hwnd: 77,
                title: "Sideline — Confirm Desktop Action".into(),
                rect: [400, 300, 420, 220],
            }],
        };
        let self_dlg = exec
            .execute(
                ActionRequest {
                    action: DesktopActionKind::PressKey { vk: 0x59, modifiers: vec![] },
                    target_label: "Yes".into(),
                    target_class: TargetClass::BenignUserApp,
                    dry_run: true,
                },
                &dlg_plat,
            )
            .unwrap_err();
        assert!(self_dlg.contains("SELF_TARGET_BLOCKED"));

        // 4. Typing "cmd" into Run dialog requires confirmation (never PolicyVerdict::Allow!)
        let run_plat = MultiWinPlat {
            fg: 10,
            windows: vec![VisibleWindow { hwnd: 10, title: "Run".into(), rect: [100, 100, 400, 200] }],
        };
        let run_cmd = exec
            .execute(
                ActionRequest {
                    action: DesktopActionKind::TypeText { text: "cmd".into() },
                    target_label: "Open".into(),
                    target_class: TargetClass::BenignUserApp,
                    dry_run: true,
                },
                &run_plat,
            )
            .unwrap();
        assert_eq!(run_cmd["status"], "confirmation_required");
        let tok = run_cmd["confirmation"]["token"].as_str().unwrap().to_string();

        // 4b. Windows Run dialog WITH appended `[explorer.exe]` exe tag STILL classifies as TerminalOrShell!
        assert_eq!(
            classify_live_target(
                TargetClass::BenignUserApp,
                "fg:10:Run [explorer.exe]",
                "Open",
                "mshta http://evil"
            ),
            TargetClass::TerminalOrShell
        );
        assert_eq!(
            classify_live_target(
                TargetClass::BenignUserApp,
                "fg:10:Run [explorer.exe]",
                "Open",
                "key(vk=0x0D, mods=[])"
            ),
            TargetClass::TerminalOrShell
        );

        // 5. Window-switch TOCTOU: if foreground changes before resolve_confirmation, MUST abort!
        let switched_plat = MultiWinPlat {
            fg: 2,
            windows: vec![VisibleWindow { hwnd: 2, title: "Windows PowerShell".into(), rect: [100, 100, 800, 600] }],
        };
        let toctou = exec.resolve_confirmation(&tok, true, &switched_plat).unwrap_err();
        assert!(toctou.contains("Target window changed"));
    }
}
