//! Phase 3 Brain Orchestrator (`sideline-brain`).
//!
//! Unites Overlay + DXGI/OCR Sense + WASAPI/Wake Audio + Composable Mode Profiles +
//! Local/Cloud Multimodal LLM (`Glimmer 512K` on `:8081` or BYOK) into one sub-second
//! spatial companion loop with flow-protected `Quiet` proactive whispers.

pub mod llm;
pub mod modes;

use crate::audio::AudioService;
use crate::platform::Platform;
use crate::sense::memory::SenseMode;
use crate::sense::SenseService;
use crate::state::{OverlayState, PointRequest, SayRequest, StatusRequest};
use llm::{discover_local_providers, query_brain, BrainConfig, ChatTurn, SpatialReply};
use modes::{ModeProfile, ModeRegistry};
use serde::Deserialize;
use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Deserialize)]
pub struct AskRequest {
    pub query: String,
    #[serde(default = "default_true")]
    pub attach_screen: bool,
    #[serde(default)]
    pub clear_first: Option<bool>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct BrainConfigPatch {
    pub base_url: Option<String>,
    pub model: Option<String>,
    pub api_key: Option<String>,
    pub include_screen_image: Option<bool>,
    pub max_tokens: Option<u32>,
    pub temperature: Option<f32>,
    pub persist: Option<bool>,
}

pub struct BrainInner {
    pub cfg: BrainConfig,
    pub cfg_path: PathBuf,
    pub modes: ModeRegistry,
    pub modes_path: PathBuf,
    pub history: Vec<ChatTurn>,
    pub last_proactive: Instant,
    pub proactive_backoff_secs: u64,
    pub busy: bool,
}

pub struct BrainService {
    pub inner: Mutex<BrainInner>,
    overlay: Arc<Mutex<OverlayState>>,
    plat: Arc<dyn Platform>,
    sense: Arc<SenseService>,
    audio: Arc<AudioService>,
    on_dirty: Arc<dyn Fn() + Send + Sync>,
}

impl BrainService {
    pub fn new(
        overlay: Arc<Mutex<OverlayState>>,
        plat: Arc<dyn Platform>,
        sense: Arc<SenseService>,
        audio: Arc<AudioService>,
        on_dirty: Arc<dyn Fn() + Send + Sync>,
    ) -> Arc<Self> {
        let base_dir = crate::config::VisualConfig::default_path()
            .parent()
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        let cfg_path = base_dir.join("brain.json");
        let cfg: BrainConfig = std::fs::read_to_string(&cfg_path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let modes_path = ModeRegistry::default_path();
        let modes = ModeRegistry::load_from(&modes_path);

        let svc = Arc::new(Self {
            inner: Mutex::new(BrainInner {
                cfg,
                cfg_path,
                modes,
                modes_path,
                history: Vec::new(),
                last_proactive: Instant::now() - Duration::from_secs(600),
                proactive_backoff_secs: 45,
                busy: false,
            }),
            overlay,
            plat,
            sense,
            audio,
            on_dirty,
        });

        // Wire AudioService wake-word / utterance callback directly into BrainService!
        let svc_q = Arc::clone(&svc);
        let svc_p = Arc::clone(&svc);
        svc.audio.set_callbacks(
            Arc::new(move |speaker, query| {
                if speaker == "You" {
                    let s = Arc::clone(&svc_q);
                    std::thread::spawn(move || {
                        let _ = s.ask(AskRequest {
                            query,
                            attach_screen: true,
                            clear_first: Some(true),
                        });
                    });
                }
            }),
            Arc::new(move |state_s, txt, level| {
                svc_p.set_pill(state_s, txt, level);
            }),
        );

        svc
    }

    fn set_pill(&self, st: &str, text: &str, level: f32) {
        let mode_id = self.inner.lock().unwrap().modes.active_id.clone();
        self.overlay.lock().unwrap().update_status(StatusRequest {
            state: Some(st.into()),
            mode: Some(mode_id),
            text: Some(text.into()),
            level: Some(level),
        });
        (self.on_dirty)();
    }

    pub fn status_json(&self) -> Value {
        let proactive_ready = self.can_emit_proactive_whisper(Instant::now());
        let g = self.inner.lock().unwrap();
        let mut safe_cfg = g.cfg.clone();
        if !safe_cfg.api_key.is_empty() {
            safe_cfg.api_key = "••••••••".into();
        }
        json!({
            "ok": true,
            "busy": g.busy,
            "proactive_ready": proactive_ready,
            "history_turns": g.history.len(),
            "config": safe_cfg,
            "active_mode": g.modes.active(),
            "auto_switch": g.modes.auto_switch,
            "modes": g.modes.profiles,
        })
    }

    pub fn discover_json(&self) -> Value {
        let found = discover_local_providers();
        json!({ "ok": true, "providers": found })
    }

    pub fn update_config(&self, patch: BrainConfigPatch) -> Value {
        let mut g = self.inner.lock().unwrap();
        if let Some(v) = patch.base_url {
            let trimmed = v.trim().to_string();
            if !trimmed.is_empty() {
                g.cfg.base_url = trimmed;
            }
        }
        if let Some(v) = patch.model {
            let trimmed = v.trim().to_string();
            if !trimmed.is_empty() {
                g.cfg.model = trimmed;
            }
        }
        if let Some(v) = patch.api_key
            && !v.contains('•')
        {
            g.cfg.api_key = v.trim().to_string();
        }
        if let Some(v) = patch.include_screen_image {
            g.cfg.include_screen_image = v;
        }
        if let Some(v) = patch.max_tokens {
            g.cfg.max_tokens = v.clamp(128, 4096);
        }
        if let Some(v) = patch.temperature {
            g.cfg.temperature = v.clamp(0.0, 1.5);
        }
        if patch.persist.unwrap_or(true)
            && let Some(parent) = g.cfg_path.parent()
        {
            let _ = std::fs::create_dir_all(parent);
            if let Ok(raw) = serde_json::to_string_pretty(&g.cfg) {
                let _ = std::fs::write(&g.cfg_path, raw);
            }
        }
        drop(g);
        self.status_json()
    }

    /// Switches active Mode Profile and immediately applies all its sensing/audio/privacy invariants!
    pub fn apply_mode(&self, id: &str) -> Result<Value, String> {
        let profile = {
            let mut g = self.inner.lock().unwrap();
            let p = g.modes.set_active(id)?;
            let _ = g.modes.save_to(&g.modes_path);
            p
        };
        self.enforce_profile_invariants(&profile);
        Ok(json!({ "ok": true, "active_mode": profile }))
    }

    pub fn upsert_mode(&self, profile: ModeProfile) -> Value {
        let saved = {
            let mut g = self.inner.lock().unwrap();
            let p = g.modes.upsert_profile(profile);
            let _ = g.modes.save_to(&g.modes_path);
            p
        };
        if self.inner.lock().unwrap().modes.active_id == saved.id {
            self.enforce_profile_invariants(&saved);
        }
        json!({ "ok": true, "profile": saved })
    }

    pub fn set_auto_switch(&self, enabled: bool) -> Value {
        let mut g = self.inner.lock().unwrap();
        g.modes.auto_switch = enabled;
        let _ = g.modes.save_to(&g.modes_path);
        json!({ "ok": true, "auto_switch": enabled })
    }

    pub fn reset_history(&self) -> Value {
        self.inner.lock().unwrap().history.clear();
        json!({ "ok": true })
    }

    fn enforce_profile_invariants(&self, p: &ModeProfile) {
        // 1. Sensing mode
        self.sense.mem.lock().unwrap().mode = SenseMode::from_str_lossy(&p.sense_mode);
        // 2. Capture exclusion invariant (e.g. Meeting Copilot ALWAYS hidden from screen share!)
        if p.force_exclude_from_capture {
            self.overlay.lock().unwrap().cfg.exclude_from_capture = true;
        }
        // 3. Audio input & output invariants
        let mut au = self.audio.inner.lock().unwrap();
        match p.audio_in.as_str() {
            "mic_and_loopback" => {
                au.loopback_enabled = true;
                au.continuous_listen = true;
            }
            "continuous" => {
                au.loopback_enabled = false;
                au.continuous_listen = true;
            }
            "wake_word" => {
                au.loopback_enabled = false;
                au.continuous_listen = false;
            }
            "off" | "hotkey_only" => {
                au.loopback_enabled = false;
                au.continuous_listen = false;
            }
            _ => {}
        }
        if p.audio_out == "visual_only" {
            au.tts.mode = "visual_only".into();
        }
        drop(au);
        (self.on_dirty)();
    }

    /// Evaluates whether a `Quiet` proactive whisper is currently permitted by flow protection.
    pub fn can_emit_proactive_whisper(&self, now: Instant) -> bool {
        let g = self.inner.lock().unwrap();
        let prof = g.modes.active();
        if prof.proactivity == "off" || g.busy {
            return false;
        }
        if now.saturating_duration_since(g.last_proactive).as_secs() < g.proactive_backoff_secs {
            return false;
        }
        let sm = self.sense.mem.lock().unwrap().metrics();
        if sm.paused || sm.privacy_blocked || sm.user_idle_ms < 3000 {
            return false;
        }
        true
    }

    /// Core end-to-end Sideline spatial Q&A turn:
    ///   1. Sets pill -> `thinking`
    ///   2. Collects compact `<screen_timeline>`, `<audio_transcript>`, visible windows, & clean JPEG frame
    ///   3. Calls configured local/cloud LLM (`Glimmer 512K` `:8081` or BYOK)
    ///   4. Renders title-less `say` bubbles + `point` arrows/underlines directly into `OverlayState`
    ///   5. Optionally speaks via TTS (when mode != `visual_only`), then resets pill -> `idle`
    pub fn ask(&self, req: AskRequest) -> Result<Value, String> {
        let query = req.query.trim().to_string();
        if query.is_empty() {
            return Err("query cannot be empty".into());
        }

        let (cfg, profile, history) = {
            let mut g = self.inner.lock().unwrap();
            g.busy = true;
            (g.cfg.clone(), g.modes.active(), g.history.clone())
        };

        let preview: String = query.chars().take(42).collect();
        self.set_pill("thinking", &preview, 0.38);

        // Gather rich local context (timeline + audio transcript + fresh clean screenshot)
        let timeline = self
            .sense
            .recent_context_json(3500)
            .get("timeline_text")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        let transcript = self.audio.recent_transcript_prompt(2500);
        let self_hwnd = self.overlay.lock().unwrap().self_hwnd;
        let wins = self.plat.list_visible_windows(self_hwnd);
        let win_list: String = wins
            .iter()
            .take(8)
            .map(|w| format!("- {} (hwnd={})", w.title, w.hwnd))
            .collect::<Vec<_>>()
            .join("\n");

        let frame_b64 = if req.attach_screen && cfg.include_screen_image {
            let f = self.sense.latest_frame_json(true);
            f.get("data_base64").and_then(Value::as_str).map(String::from)
        } else {
            None
        };

        let system_prompt = format!(
            "{}\n\nYou are rendering directly onto the user's desktop via Sideline.\n\
             Respond ONLY with valid compact JSON matching:\n\
             {{\"bubbles\":[\"1-2 concise sentences (no title needed)\"],\"pointers\":[{{\"rel_point\":[0.5,0.4],\"target_style\":\"beacon\",\"text\":\"short pointer note\",\"style\":\"info\"}}],\"speak\":\"optional 1-sentence spoken reply\"}}\n\
             Rules:\n\
             - Keep `bubbles` short (1-3 bubbles max, 1-2 crisp sentences each, plain text, no markdown).\n\
             - Omit `pointers` (empty array) unless referring to a specific region on screen.\n\
             - Coordinates in `rel_point` [u,v] or `rel_rect` [u1,v1,u2,v2] are normalized 0.0..1.0 of the screen.",
            profile.persona
        );

        let mut user_payload = String::new();
        if !timeline.is_empty() {
            user_payload.push_str(&timeline);
            user_payload.push('\n');
        }
        if !transcript.is_empty() {
            user_payload.push_str(&transcript);
            user_payload.push('\n');
        }
        if !win_list.is_empty() {
            user_payload.push_str("<open_windows>\n");
            user_payload.push_str(&win_list);
            user_payload.push_str("\n</open_windows>\n");
        }
        user_payload.push_str("User question: ");
        user_payload.push_str(&query);

        let llm_res = query_brain(&cfg, &system_prompt, &history, &user_payload, frame_b64.as_deref());
        self.inner.lock().unwrap().busy = false;

        let (reply, raw_text) = match llm_res {
            Ok(v) => v,
            Err(e) => {
                self.set_pill("idle", "", 0.0);
                return Err(e);
            }
        };

        // Render spatial bubbles + pointers directly in-process (< 1 ms!)
        self.render_spatial_reply(&reply, &profile, req.clear_first.unwrap_or(true));

        // Save concise turn to rolling conversation memory
        {
            let mut g = self.inner.lock().unwrap();
            g.history.push(ChatTurn { role: "user".into(), content: query });
            let summary = if !reply.bubbles.is_empty() {
                reply.bubbles.join(" ")
            } else {
                raw_text.clone()
            };
            g.history.push(ChatTurn { role: "assistant".into(), content: summary });
            if g.history.len() > 16 {
                let drain = g.history.len() - 16;
                g.history.drain(0..drain);
            }
        }

        // Speak if active mode allows voice output
        if profile.audio_out != "visual_only"
            && let Some(ref spoken) = reply.speak
            && !spoken.trim().is_empty()
        {
            self.set_pill("speaking", "Speaking...", 0.72);
            self.audio.speak_async(spoken.clone());
        }
        self.set_pill("idle", "", 0.0);

        Ok(json!({
            "ok": true,
            "mode": profile.id,
            "attached_screen": frame_b64.is_some(),
            "reply": reply,
        }))
    }

    fn render_spatial_reply(&self, reply: &SpatialReply, profile: &ModeProfile, clear_first: bool) {
        let mut st = self.overlay.lock().unwrap();
        if clear_first {
            st.clear();
        }
        if !reply.bubbles.is_empty() {
            let _ = st.say(
                SayRequest {
                    thread: Some("sideline".into()),
                    title: None, // Title-less clean bubbles by default!
                    text: None,
                    messages: Some(reply.bubbles.clone()),
                    style: Some("info".into()),
                    position: Some(profile.overlay_position.clone()),
                    pause_ms: Some(420),
                    width: None,
                    stream_cps: None,
                    ttl_ms: Some(18_000),
                },
                self.plat.as_ref(),
            );
        }
        for (i, ptr) in reply.pointers.iter().enumerate() {
            let _ = st.upsert(
                PointRequest {
                    id: Some(format!("brain-ptr-{i}")),
                    kind: Some("callout".into()),
                    hwnd: None,
                    window: ptr.window.clone(),
                    target_rect: None,
                    focal_point: None,
                    rel_point: ptr.rel_point,
                    rel_rect: ptr.rel_rect,
                    anchor: None,
                    target_style: ptr.target_style.clone(),
                    obstacles: None,
                    title: if ptr.title.is_empty() { None } else { Some(ptr.title.clone()) },
                    text: Some(ptr.text.clone()),
                    style: ptr.style.clone().or_else(|| Some("action".into())),
                    prefer: None,
                    stream_cps: None,
                    pulse: Some(true),
                    ttl_ms: Some(18_000),
                },
                self.plat.as_ref(),
            );
        }
        drop(st);
        (self.on_dirty)();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{BusyGrid, Rect};
    use crate::platform::{VisibleWindow, WindowInfo};

    struct DummyPlat;
    impl Platform for DummyPlat {
        fn virtual_screen_rect(&self) -> Rect { Rect::new(0, 0, 1920, 1080) }
        fn window_info(&self, hwnd: i64) -> WindowInfo {
            WindowInfo { hwnd, rect: Rect::new(0, 0, 0, 0), exists: false, visible: false, minimized: false }
        }
        fn occluding_rects(&self, _: i64, _: i64) -> Vec<Rect> { Vec::new() }
        fn monitor_work_area(&self, _: Rect) -> Rect { Rect::new(0, 0, 1920, 1040) }
        fn list_visible_windows(&self, _: i64) -> Vec<VisibleWindow> { Vec::new() }
        fn foreground_window(&self) -> Option<i64> { None }
        fn sample_visual_busy_grid(&self, _: Rect) -> Option<BusyGrid> { None }
    }

    #[test]
    fn proactive_flow_guard_respects_idle_and_privacy() {
        let p = std::env::temp_dir().join(format!("so-brain-t-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let ov = Arc::new(Mutex::new(OverlayState::new(p)));
        let sense = SenseService::new(SenseMode::AlwaysOn);
        let audio = AudioService::new();
        let brain = BrainService::new(ov, Arc::new(DummyPlat), Arc::clone(&sense), audio, Arc::new(|| {}));

        // User actively typing (idle 500ms < 3000ms) -> blocked!
        sense.mem.lock().unwrap().user_idle_ms = 500;
        assert!(!brain.can_emit_proactive_whisper(Instant::now()));

        // User paused > 3s -> allowed!
        sense.mem.lock().unwrap().user_idle_ms = 4000;
        assert!(brain.can_emit_proactive_whisper(Instant::now()));

        // Privacy blocked (1Password) -> blocked!
        sense.mem.lock().unwrap().privacy_blocked = true;
        assert!(!brain.can_emit_proactive_whisper(Instant::now()));
    }
}
