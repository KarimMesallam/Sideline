//! Phase 2 Pure-Rust Audio & Voice Engine (`sideline-audio`).
//!
//! Coordinates:
//!   - Live WASAPI Microphone + optional WASAPI System Loopback (Meeting Copilot / Learning)
//!   - Adaptive VAD + pre-roll WAV capture + `< 50 ms` barge-in cancellation
//!   - Fuzzy `"Sideline"` wake word + 15-second natural follow-up window
//!   - Pluggable OpenAI-compatible STT (local Phonon-2 `:2023`, sherpa-onnx, cloud)
//!   - Pluggable TTS (Visual-Only, Kokoro/Pocket-TTS HTTP, Windows native)

#![allow(dead_code)]

pub mod aec;
pub mod capture;
pub mod onnx_turn;
pub mod speech;
pub mod vad;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use speech::{speak_text, SttConfig, TtsConfig};
#[cfg(windows)]
use speech::transcribe_wav;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use vad::{match_wake_word, now_ms, TranscriptLog};
#[cfg(windows)]
use vad::{encode_wav_16k_mono, VadEvent, VadTracker};

pub type UtteranceCallback = Arc<dyn Fn(String, String) + Send + Sync>; // (speaker, query)
pub type PillLevelCallback = Arc<dyn Fn(&str, &str, f32) + Send + Sync>; // (state, text, level)

const DEFAULT_FOLLOW_UP_WINDOW_MS: u64 = 15_000;
const TIMEOUT_BANNER_MS: u64 = 2_500;
const FAILED_BANNER_MS: u64 = 3_500;
const CANCELLED_BANNER_MS: u64 = 1_500;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VoiceState {
    Idle,
    WakeArmed,
    Listening,
    Processing,
    Speaking,
    Timeout,
    Failed,
    Cancelled,
}

impl VoiceState {
    pub fn pill_state(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::WakeArmed | Self::Listening => "listening",
            Self::Processing => "thinking",
            Self::Speaking => "speaking",
            Self::Timeout => "timeout",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
        }
    }
}

fn lock_unpoisoned<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct AudioConfigPatch {
    pub enabled: Option<bool>,
    pub loopback_enabled: Option<bool>,
    pub continuous_listen: Option<bool>,
    pub wake_word: Option<String>,
    pub stt_url: Option<String>,
    pub stt_model: Option<String>,
    pub stt_api_key: Option<String>,
    pub stt_language: Option<String>,
    pub tts_mode: Option<String>,
    pub tts_url: Option<String>,
    pub tts_voice: Option<String>,
    pub turn_silence_ms: Option<u32>,
    pub follow_up_window_ms: Option<u64>,
    #[serde(default)]
    pub mic_consent: Option<bool>,
    #[serde(default)]
    pub loopback_consent: Option<bool>,
}

#[derive(Debug, Clone, Serialize)]
pub struct AudioStatus {
    pub enabled: bool,
    pub mic_active: bool,
    pub mic_muted: bool,
    pub loopback_enabled: bool,
    pub loopback_active: bool,
    pub continuous_listen: bool,
    pub wake_word: String,
    pub mic_level: f32,
    pub speaking: bool,
    pub follow_up_active: bool,
    pub voice_state: VoiceState,
    pub state_detail: String,
    pub queued_utterances: usize,
    pub stt_url: String,
    pub tts_mode: String,
    pub turn_silence_ms: u32,
    pub follow_up_window_ms: u64,
    pub transcript_count: usize,
    pub aec3_active: bool,
    pub silero_vad_active: bool,
    pub smart_turn_active: bool,
    pub last_error: Option<String>,
}

pub struct AudioState {
    pub enabled: bool,
    pub mic_active: bool,
    pub mic_muted: bool,
    pub loopback_enabled: bool,
    pub loopback_active: bool,
    pub continuous_listen: bool,
    pub wake_word: String,
    pub mic_level: f32,
    pub voice_state: VoiceState,
    pub state_detail: String,
    pub state_reset_at: Option<Instant>,
    pub follow_up_until: Option<Instant>,
    pub follow_up_window_ms: u64,
    pub queued_utterances: usize,
    pub user_speaking: bool,
    pub stt: SttConfig,
    pub tts: TtsConfig,
    pub turn_silence_ms: u32,
    pub transcripts: TranscriptLog,
    pub aec3_active: bool,
    pub silero_vad_active: bool,
    pub smart_turn_active: bool,
    pub last_error: Option<String>,
}

impl Default for AudioState {
    fn default() -> Self {
        Self {
            enabled: false, // Opt-in toggle (starts cleanly without surprising mic icon in unit/CI tests)
            mic_active: false,
            mic_muted: false,
            loopback_enabled: false,
            loopback_active: false,
            continuous_listen: false,
            wake_word: "sideline".into(),
            mic_level: 0.0,
            voice_state: VoiceState::Idle,
            state_detail: String::new(),
            state_reset_at: None,
            follow_up_until: None,
            follow_up_window_ms: DEFAULT_FOLLOW_UP_WINDOW_MS,
            queued_utterances: 0,
            user_speaking: false,
            stt: SttConfig::default(),
            tts: TtsConfig::default(),
            turn_silence_ms: 1150,
            transcripts: TranscriptLog::new(1800),
            aec3_active: false,
            silero_vad_active: false,
            smart_turn_active: false,
            last_error: None,
        }
    }
}

pub struct AudioService {
    pub inner: Mutex<AudioState>,
    pub cancel_tts: Arc<AtomicBool>,
    pub speaking: Arc<AtomicBool>,
    pub stop: AtomicBool,
    on_query: Mutex<Option<UtteranceCallback>>,
    on_pill: Mutex<Option<PillLevelCallback>>,
    aec_render_tx: Mutex<Option<std::sync::mpsc::Sender<Vec<i16>>>>,
}

impl AudioService {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(AudioState::default()),
            cancel_tts: Arc::new(AtomicBool::new(false)),
            speaking: Arc::new(AtomicBool::new(false)),
            stop: AtomicBool::new(false),
            on_query: Mutex::new(None),
            on_pill: Mutex::new(None),
            aec_render_tx: Mutex::new(None),
        })
    }

    pub fn set_callbacks(&self, on_query: UtteranceCallback, on_pill: PillLevelCallback) {
        *lock_unpoisoned(&self.on_query) = Some(on_query);
        *lock_unpoisoned(&self.on_pill) = Some(on_pill);
    }

    fn emit_pill(&self, state: VoiceState, text: &str, level: f32) {
        if let Some(pill) = lock_unpoisoned(&self.on_pill).clone() {
            pill(state.pill_state(), text, level);
        }
    }

    fn transition_state(
        &self,
        state: VoiceState,
        detail: impl Into<String>,
        level: f32,
        reset_after: Option<Duration>,
    ) {
        let detail = detail.into();
        {
            let mut st = lock_unpoisoned(&self.inner);
            st.voice_state = state;
            st.state_detail = detail.clone();
            st.state_reset_at = reset_after.map(|d| Instant::now() + d);
        }
        self.emit_pill(state, &detail, level);
    }

    pub fn mark_processing(&self, detail: &str) {
        self.transition_state(VoiceState::Processing, detail, 0.38, None);
    }

    pub fn mark_idle(&self) {
        self.transition_state(VoiceState::Idle, "", 0.0, None);
    }

    pub fn mark_timeout(&self, detail: &str) {
        lock_unpoisoned(&self.inner).follow_up_until = None;
        self.transition_state(
            VoiceState::Timeout,
            detail,
            0.25,
            Some(Duration::from_millis(TIMEOUT_BANNER_MS)),
        );
    }

    pub fn mark_failed(&self, detail: &str) {
        {
            let mut st = lock_unpoisoned(&self.inner);
            st.follow_up_until = None;
            st.last_error = Some(detail.to_string());
        }
        self.transition_state(
            VoiceState::Failed,
            detail,
            0.25,
            Some(Duration::from_millis(FAILED_BANNER_MS)),
        );
    }

    /// Advances deadline-based state transitions (`WakeArmed`/`Listening` -> `Timeout`,
    /// and terminal `Timeout`/`Failed`/`Cancelled` banners -> `Idle`).
    pub fn tick(&self, now: Instant) {
        let next = {
            let mut st = lock_unpoisoned(&self.inner);
            match st.voice_state {
                VoiceState::WakeArmed | VoiceState::Listening => {
                    // NEVER time out while the user is actively speaking a long follow-up!
                    if st.user_speaking {
                        let wms = st.follow_up_window_ms.max(100);
                        st.follow_up_until = Some(now + Duration::from_millis(wms));
                        None
                    } else if st.queued_utterances == 0
                        && st.follow_up_until.is_some_and(|t| now >= t)
                    {
                        st.follow_up_until = None;
                        st.voice_state = VoiceState::Timeout;
                        st.state_detail = "Listening timed out".into();
                        st.state_reset_at = Some(now + Duration::from_millis(TIMEOUT_BANNER_MS));
                        Some((VoiceState::Timeout, st.state_detail.clone(), 0.22))
                    } else {
                        None
                    }
                }
                VoiceState::Timeout | VoiceState::Failed | VoiceState::Cancelled => {
                    if st.state_reset_at.is_some_and(|t| now >= t) {
                        st.voice_state = VoiceState::Idle;
                        st.state_detail.clear();
                        st.state_reset_at = None;
                        Some((VoiceState::Idle, String::new(), 0.0))
                    } else {
                        None
                    }
                }
                _ => None,
            }
        };
        if let Some((vs, detail, level)) = next {
            self.emit_pill(vs, &detail, level);
        }
    }

    pub fn status(&self) -> AudioStatus {
        self.tick(Instant::now());
        let st = lock_unpoisoned(&self.inner);
        let follow = st
            .follow_up_until
            .is_some_and(|t| Instant::now() < t);
        AudioStatus {
            enabled: st.enabled,
            mic_active: st.mic_active,
            mic_muted: st.mic_muted,
            loopback_enabled: st.loopback_enabled,
            loopback_active: st.loopback_active,
            continuous_listen: st.continuous_listen,
            wake_word: st.wake_word.clone(),
            mic_level: st.mic_level,
            speaking: self.speaking.load(Ordering::Relaxed),
            follow_up_active: follow,
            voice_state: st.voice_state,
            state_detail: st.state_detail.clone(),
            queued_utterances: st.queued_utterances,
            stt_url: st.stt.url.clone(),
            tts_mode: st.tts.mode.clone(),
            turn_silence_ms: st.turn_silence_ms,
            follow_up_window_ms: st.follow_up_window_ms,
            transcript_count: st.transcripts.entries.len(),
            aec3_active: st.aec3_active,
            silero_vad_active: st.silero_vad_active,
            smart_turn_active: st.smart_turn_active,
            last_error: st.last_error.clone(),
        }
    }

    pub fn apply_config(&self, patch: AudioConfigPatch) -> Value {
        let mut st = lock_unpoisoned(&self.inner);
        if let Some(v) = patch.enabled {
            st.enabled = v;
        }
        if let Some(v) = patch.loopback_enabled {
            st.loopback_enabled = v;
        }
        if let Some(v) = patch.continuous_listen {
            st.continuous_listen = v;
        }
        if let Some(v) = patch.wake_word {
            let clean = v.trim().to_string();
            if !clean.is_empty() {
                st.wake_word = clean;
            }
        }
        if let Some(v) = patch.stt_url {
            st.stt.url = v;
        }
        if let Some(v) = patch.stt_model {
            st.stt.model = v;
        }
        if let Some(v) = patch.stt_api_key {
            st.stt.api_key = v;
        }
        if let Some(v) = patch.stt_language {
            st.stt.language = v;
        }
        if let Some(v) = patch.tts_mode {
            st.tts.mode = match v.trim().to_ascii_lowercase().as_str() {
                "http" | "native" => v.trim().to_ascii_lowercase(),
                _ => "visual_only".into(),
            };
        }
        if let Some(v) = patch.tts_url {
            st.tts.url = v;
        }
        if let Some(v) = patch.tts_voice {
            st.tts.voice = v;
        }
        if let Some(v) = patch.turn_silence_ms {
            st.turn_silence_ms = v.clamp(300, 2500);
        }
        if let Some(v) = patch.follow_up_window_ms {
            st.follow_up_window_ms = v.clamp(500, 60_000);
        }
        drop(st);
        json!({ "ok": true, "audio": self.status() })
    }

    /// Instant `< 50 ms` barge-in cutoff for any in-progress TTS playback or armed listening window.
    pub fn barge_in(&self) {
        self.cancel_tts.store(true, Ordering::Release);
        let was_active = {
            let mut st = lock_unpoisoned(&self.inner);
            let active = self.speaking.load(Ordering::Relaxed)
                || matches!(
                    st.voice_state,
                    VoiceState::WakeArmed
                        | VoiceState::Listening
                        | VoiceState::Speaking
                        | VoiceState::Processing
                );
            st.follow_up_until = None;
            active
        };
        if was_active {
            self.transition_state(
                VoiceState::Cancelled,
                "Cancelled",
                0.20,
                Some(Duration::from_millis(CANCELLED_BANNER_MS)),
            );
        }
    }

    pub fn open_follow_up_window_ms(&self, ms: u64) {
        lock_unpoisoned(&self.inner).follow_up_until =
            Some(Instant::now() + Duration::from_millis(ms.max(100)));
    }

    pub fn refresh_follow_up_if_active(&self) {
        let mut st = lock_unpoisoned(&self.inner);
        if st.follow_up_until.is_some() {
            let wms = st.follow_up_window_ms.max(100);
            st.follow_up_until = Some(Instant::now() + Duration::from_millis(wms));
        }
    }

    pub fn tts_is_audible(&self) -> bool {
        lock_unpoisoned(&self.inner).tts.mode != "visual_only"
    }

    pub fn speak_async(self: &Arc<Self>, text: String) {
        let svc = Arc::clone(self);
        self.cancel_tts.store(false, Ordering::Release);
        let cfg = lock_unpoisoned(&self.inner).tts.clone();
        if cfg.mode == "visual_only" {
            self.mark_idle();
            return;
        }
        self.transition_state(VoiceState::Speaking, "Speaking...", 0.72, None);
        let aec_tx = lock_unpoisoned(&self.aec_render_tx).clone();
        std::thread::spawn(move || {
            svc.speaking.store(true, Ordering::Relaxed);
            let res = speak_text(&cfg, &text, &svc.cancel_tts, aec_tx.as_ref());
            svc.speaking.store(false, Ordering::Relaxed);
            if svc.cancel_tts.load(Ordering::Acquire) {
                svc.transition_state(
                    VoiceState::Cancelled,
                    "Speech interrupted",
                    0.20,
                    Some(Duration::from_millis(CANCELLED_BANNER_MS)),
                );
            } else if let Err(e) = res {
                svc.mark_failed(&format!("TTS failed: {e}"));
            } else {
                svc.mark_idle();
            }
        });
    }

    pub fn recent_transcript_prompt(&self, max_chars: usize) -> String {
        lock_unpoisoned(&self.inner)
            .transcripts
            .format_prompt(now_ms(), max_chars)
    }

    /// Formats recent audio transcript while omitting a trailing `"You"` entry that duplicates
    /// the active turn's `current_query` (prevents sending the user's question twice to the LLM).
    pub fn recent_transcript_prompt_for_turn(&self, max_chars: usize, current_query: &str) -> String {
        let q_norm = current_query.trim().to_ascii_lowercase();
        let inner = lock_unpoisoned(&self.inner);
        if inner.transcripts.entries.is_empty() {
            return String::new();
        }
        let now = now_ms();
        let mut lines = Vec::new();
        let last_idx = inner.transcripts.entries.len().saturating_sub(1);
        for (idx, e) in inner.transcripts.entries.iter().enumerate() {
            if idx == last_idx
                && e.speaker == "You"
                && !q_norm.is_empty()
                && e.text.trim().to_ascii_lowercase() == q_norm
            {
                continue;
            }
            let ago = now.saturating_sub(e.ts_ms) / 1000;
            lines.push(format!("- [-{ago}s] {}: {}", e.speaker, e.text));
        }
        if lines.is_empty() {
            return String::new();
        }
        let mut out = String::from("<audio_transcript>\n");
        let mut used = out.len() + 20;
        let mut kept = Vec::new();
        for l in lines.into_iter().rev() {
            if used + l.len() + 1 > max_chars {
                break;
            }
            used += l.len() + 1;
            kept.push(l);
        }
        kept.reverse();
        for l in kept {
            out.push_str(&l);
            out.push('\n');
        }
        out.push_str("</audio_transcript>");
        out
    }

    pub fn wipe_transcripts(&self, last_seconds: Option<u64>) -> usize {
        lock_unpoisoned(&self.inner)
            .transcripts
            .wipe(last_seconds, now_ms())
    }

    /// Handles a transcribed utterance from either `"You"` (mic) or `"Speaker"` (system loopback).
    pub fn handle_transcribed_text(&self, speaker: &str, text: &str) -> Option<String> {
        self.tick(Instant::now());
        let clean = text.trim();
        if clean.is_empty() {
            return None;
        }
        let (wake, continuous, in_follow_up, window_ms) = {
            let st = lock_unpoisoned(&self.inner);
            let follow = st.follow_up_until.is_some_and(|t| Instant::now() < t);
            (
                st.wake_word.clone(),
                st.continuous_listen,
                follow,
                st.follow_up_window_ms,
            )
        };

        if speaker == "Speaker" {
            lock_unpoisoned(&self.inner)
                .transcripts
                .push(speaker, clean, now_ms());
            // Remote meeting/lecture audio goes into rolling transcript (and triggers callback in continuous meeting mode)
            if continuous
                && let Some(cb) = lock_unpoisoned(&self.on_query).clone() {
                    cb("Speaker".into(), clean.to_string());
                }
            return None;
        }

        // Mic utterance: trigger on wake word OR active follow-up window OR continuous mode
        let (wake_matched, query) = if let Some(rest) = match_wake_word(clean, &wake) {
            if rest.is_empty() {
                // Bare "Sideline" -> arm follow-up window & show Listening pill with automatic timeout!
                self.open_follow_up_window_ms(window_ms);
                self.transition_state(VoiceState::WakeArmed, "Listening...", 0.45, None);
                return Some(String::new());
            }
            (true, Some(rest))
        } else if in_follow_up || continuous {
            (false, Some(clean.to_string()))
        } else {
            (false, None)
        };

        if let Some(ref q) = query {
            let norm = normalize_short_phrase(q);
            // Explicit voice stop/cancel ("Stop it", "Hey sideline, stop it", "Cancel", "Never mind")
            // immediately cancels & closes the follow-up window instead of looping through the LLM!
            if is_stop_command(&norm) {
                self.barge_in();
                return None;
            }
            // Casual conversational backchannels ("Okay", "Yeah", "Mm-hmm") during follow-up
            // must NOT trigger unwanted LLM replies or endlessly re-extend the follow-up window.
            if !wake_matched && is_backchannel_filler(&norm) {
                return None;
            }
            // Thinking-aloud holds ("Let me think", "Hold on", "Um, that's great, but uh well um uh"):
            // stay quietly in Listening and extend the follow-up window without interrupting via LLM!
            if !wake_matched && is_thinking_aloud_hold(&norm) {
                self.open_follow_up_window_ms(window_ms);
                self.transition_state(VoiceState::Listening, "Listening...", 0.40, None);
                return None;
            }
            // Only log genuine spoken queries into rolling transcripts (never bare wake/stop/filler/holds!)
            lock_unpoisoned(&self.inner)
                .transcripts
                .push(speaker, q, now_ms());
            self.open_follow_up_window_ms(window_ms);
            self.transition_state(VoiceState::Processing, "Thinking...", 0.38, None);
            if let Some(cb) = lock_unpoisoned(&self.on_query).clone() {
                cb("You".into(), q.clone());
            }
        }
        query
    }

    /// Processes an STT outcome from the ordered FIFO mic queue, ensuring STT errors
    /// never leave the assistant stuck in `WakeArmed` / `Listening`.
    pub fn handle_mic_stt_result(&self, res: Result<String, String>) -> Option<String> {
        self.handle_mic_stt_result_with_followup(res, false)
    }

    pub fn handle_mic_stt_result_with_followup(
        &self,
        res: Result<String, String>,
        captured_in_follow_up: bool,
    ) -> Option<String> {
        if captured_in_follow_up {
            let mut st = lock_unpoisoned(&self.inner);
            if st.follow_up_until.is_none() {
                let wms = st.follow_up_window_ms.max(100);
                st.follow_up_until = Some(Instant::now() + Duration::from_millis(wms));
            }
        }
        match res {
            Ok(txt) if !txt.trim().is_empty() => {
                lock_unpoisoned(&self.inner).last_error = None;
                self.handle_transcribed_text("You", &txt)
            }
            Ok(_) => {
                self.tick(Instant::now());
                None
            }
            Err(e) => {
                let armed = {
                    let mut st = lock_unpoisoned(&self.inner);
                    st.last_error = Some(e.clone());
                    matches!(st.voice_state, VoiceState::WakeArmed | VoiceState::Listening)
                };
                if armed {
                    self.mark_failed("Speech recognition failed");
                }
                None
            }
        }
    }

    /// Runs a batch of raw utterances strictly in FIFO order through `transcribe`,
    /// matching the dedicated single-worker mic STT channel semantics.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn process_mic_queue_fifo<T, F>(&self, items: Vec<T>, mut transcribe: F) -> Vec<Option<String>>
    where
        F: FnMut(T) -> Result<String, String>,
    {
        lock_unpoisoned(&self.inner).queued_utterances = items.len();
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let res = transcribe(item);
            {
                let mut st = lock_unpoisoned(&self.inner);
                st.queued_utterances = st.queued_utterances.saturating_sub(1);
            }
            out.push(self.handle_mic_stt_result(res));
        }
        out
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.barge_in();
    }

    /// Background audio loop managing WASAPI Mic + optional WASAPI System Loopback streams
    /// with ordered per-channel FIFO STT workers (prevents separated wake/question reordering).
    #[cfg(windows)]
    pub fn spawn_worker(self: &Arc<Self>) {
        let svc = Arc::clone(self);

        // Dedicated FIFO Mic STT worker: Utterance 1 ("Sideline") always completes before Utterance 2!
        let (mic_stt_tx, mic_stt_rx) = std::sync::mpsc::sync_channel::<(SttConfig, Vec<u8>, bool)>(8);
        let svc_mic_stt = Arc::clone(&svc);
        std::thread::spawn(move || {
            while let Ok((cfg, wav, was_in_followup)) = mic_stt_rx.recv() {
                if svc_mic_stt.stop.load(Ordering::Relaxed) {
                    break;
                }
                let res = transcribe_wav(&cfg, &wav);
                {
                    let mut st = lock_unpoisoned(&svc_mic_stt.inner);
                    st.queued_utterances = st.queued_utterances.saturating_sub(1);
                }
                svc_mic_stt.handle_mic_stt_result_with_followup(res, was_in_followup);
            }
        });

        // Dedicated FIFO Loopback STT worker (isolated so remote audio never stalls mic wake/question)
        let (lb_stt_tx, lb_stt_rx) = std::sync::mpsc::sync_channel::<(SttConfig, Vec<u8>)>(8);
        let svc_lb_stt = Arc::clone(&svc);
        std::thread::spawn(move || {
            while let Ok((cfg, wav)) = lb_stt_rx.recv() {
                if svc_lb_stt.stop.load(Ordering::Relaxed) {
                    break;
                }
                if let Ok(txt) = transcribe_wav(&cfg, &wav)
                    && !txt.trim().is_empty()
                {
                    svc_lb_stt.handle_transcribed_text("Speaker", &txt);
                }
            }
        });

        std::thread::spawn(move || {
            let mut mic_stream: Option<cpal::Stream> = None;
            let mut mic_rx: Option<std::sync::mpsc::Receiver<Vec<i16>>> = None;
            let mut mic_failed = Arc::new(AtomicBool::new(false));
            let mut mic_last_pcm = Instant::now();
            let mut mic_last_nonzero = Instant::now();
            let mut last_mute_poll = Instant::now() - Duration::from_secs(5);
            let mut was_muted = false;
            let mut lb_stream: Option<cpal::Stream> = None;
            let mut lb_rx: Option<std::sync::mpsc::Receiver<Vec<i16>>> = None;
            let mut lb_failed = Arc::new(AtomicBool::new(false));

            // Phase 2C Slice 3 embedded audio pipeline:
            //   - Pure-Rust WebRTC AEC3 (`sonora-aec3`, BSD-3-Clause)
            //   - Optional shared-DLL ONNX Silero VAD v6 (MIT) + Pipecat Smart Turn v3.2 (BSD-2-Clause)
            let mut aec = aec::Aec3Processor::new();
            let (aec_tx, aec_rx) = std::sync::mpsc::channel::<Vec<i16>>();
            *lock_unpoisoned(&svc.aec_render_tx) = Some(aec_tx);
            let mut silero_vad = onnx_turn::SileroVadOnnx::load_default();
            let mut smart_turn = onnx_turn::SmartTurnOnnx::load_default();
            {
                let mut st = lock_unpoisoned(&svc.inner);
                st.aec3_active = true;
                st.silero_vad_active = silero_vad.is_some();
                st.smart_turn_active = smart_turn.is_some();
            }

            let mut mic_vad = VadTracker::new(1150);
            let mut lb_vad = VadTracker::new(1150);

            while !svc.stop.load(Ordering::Relaxed) {
                svc.tick(Instant::now());

                let (enabled, lb_enabled, turn_ms, stt_cfg) = {
                    let st = lock_unpoisoned(&svc.inner);
                    (st.enabled, st.loopback_enabled, st.turn_silence_ms, st.stt.clone())
                };
                mic_vad.set_turn_silence_ms(turn_ms);

                // Poll Windows hardware/OS mute state every ~1.2s so Sideline warns immediately if
                // muted AND immediately reopens a stuck silent WASAPI handle the instant you unmute!
                let mut unmuted_edge = false;
                if enabled && last_mute_poll.elapsed() >= Duration::from_millis(1200) {
                    last_mute_poll = Instant::now();
                    let cur_muted = capture::is_default_mic_muted().unwrap_or(false);
                    if was_muted && !cur_muted {
                        unmuted_edge = true;
                    }
                    was_muted = cur_muted;
                    lock_unpoisoned(&svc.inner).mic_muted = cur_muted;
                }

                // Auto-recover WASAPI mic stream if:
                //  (a) cpal reported an error or callbacks stalled > 4s,
                //  (b) user just unmuted the Windows/hardware mic (prevents stuck AUDCLNT_BUFFERFLAGS_SILENT), or
                //  (c) unmuted mic delivered > 6s of exact digital zeros (0 thermal noise = stuck USB WASAPI handle).
                let stuck_zero_handle = !was_muted && mic_last_nonzero.elapsed() > Duration::from_secs(6);
                if enabled
                    && mic_stream.is_some()
                    && (mic_failed.load(Ordering::Acquire)
                        || mic_last_pcm.elapsed() > Duration::from_secs(4)
                        || unmuted_edge
                        || stuck_zero_handle)
                {
                    mic_stream = None;
                    mic_rx = None;
                    mic_vad.reset();
                    if let Some(ref mut sv) = silero_vad {
                        sv.reset();
                    }
                    let mut st = lock_unpoisoned(&svc.inner);
                    st.mic_active = false;
                    if !unmuted_edge && !stuck_zero_handle {
                        st.last_error = Some("Mic stream interrupted — reconnecting...".into());
                    }
                }

                // Manage Mic stream lifecycle dynamically
                if enabled && mic_stream.is_none() {
                    let (tx, rx) = std::sync::mpsc::channel();
                    let flag = Arc::new(AtomicBool::new(false));
                    match capture::open_mic_stream(tx, Arc::clone(&flag)) {
                        Ok(s) => {
                            mic_stream = Some(s);
                            mic_rx = Some(rx);
                            mic_failed = flag;
                            mic_last_pcm = Instant::now();
                            mic_last_nonzero = Instant::now();
                            mic_vad.reset();
                            if let Some(ref mut sv) = silero_vad {
                                sv.reset();
                            }
                            let mut st = lock_unpoisoned(&svc.inner);
                            st.mic_active = true;
                            st.last_error = None;
                        }
                        Err(e) => {
                            lock_unpoisoned(&svc.inner).last_error = Some(e);
                            std::thread::sleep(Duration::from_millis(800));
                        }
                    }
                } else if !enabled && mic_stream.is_some() {
                    mic_stream = None;
                    mic_rx = None;
                    mic_vad.reset();
                    let mut st = lock_unpoisoned(&svc.inner);
                    st.mic_active = false;
                    st.mic_level = 0.0;
                }

                // Auto-recover WASAPI loopback stream on error
                if enabled && lb_enabled && lb_stream.is_some() && lb_failed.load(Ordering::Acquire) {
                    lb_stream = None;
                    lb_rx = None;
                    lb_vad.reset();
                    lock_unpoisoned(&svc.inner).loopback_active = false;
                }

                // Manage System Loopback stream lifecycle dynamically (Meeting / Learning mode)
                if enabled && lb_enabled && lb_stream.is_none() {
                    let (tx, rx) = std::sync::mpsc::channel();
                    let flag = Arc::new(AtomicBool::new(false));
                    match capture::open_loopback_stream(tx, Arc::clone(&flag)) {
                        Ok(s) => {
                            lb_stream = Some(s);
                            lb_rx = Some(rx);
                            lb_failed = flag;
                            lb_vad.reset();
                            lock_unpoisoned(&svc.inner).loopback_active = true;
                        }
                        Err(e) => {
                            lock_unpoisoned(&svc.inner).last_error = Some(e);
                        }
                    }
                } else if (!enabled || !lb_enabled) && lb_stream.is_some() {
                    lb_stream = None;
                    lb_rx = None;
                    lb_vad.reset();
                    lock_unpoisoned(&svc.inner).loopback_active = false;
                }

                if !enabled {
                    std::thread::sleep(Duration::from_millis(120));
                    continue;
                }

                // Drain TTS / far-end render samples first (causal render-before-capture for AEC3!)
                while let Ok(render_pcm) = aec_rx.try_recv() {
                    aec.feed_render(&render_pcm);
                }

                // Drain loopback chunks (also feeds AEC3 render reference so open speakers never self-wake!)
                if let Some(ref rx) = lb_rx {
                    while let Ok(pcm) = rx.try_recv() {
                        aec.feed_render(&pcm);
                        for ev in lb_vad.push_samples(&pcm) {
                            if let VadEvent::UtteranceReady(utt) = ev {
                                let wav = encode_wav_16k_mono(&utt);
                                let _ = lb_stt_tx.try_send((stt_cfg.clone(), wav));
                            }
                        }
                    }
                }

                // Drain mic chunks through pure-Rust WebRTC AEC3 -> Silero VAD + Smart Turn v3.2!
                if let Some(ref rx) = mic_rx {
                    while let Ok(raw_pcm) = rx.try_recv() {
                        mic_last_pcm = Instant::now();
                        if raw_pcm.iter().any(|&s| s != 0) {
                            mic_last_nonzero = Instant::now();
                        }
                        let pcm = aec.process_capture(&raw_pcm);
                        if pcm.is_empty() {
                            continue;
                        }
                        for ev in mic_vad.push_samples_smart(
                            &pcm,
                            |win| silero_vad.as_mut().and_then(|v| v.predict_chunk_512(win)),
                            |utt| smart_turn.as_mut().and_then(|st| st.predict_complete(utt)),
                        ) {
                            match ev {
                                VadEvent::SpeechStart => {
                                    if svc.speaking.load(Ordering::Relaxed) {
                                        svc.barge_in();
                                    } else {
                                        let was_armed = {
                                            let mut st = lock_unpoisoned(&svc.inner);
                                            if st.voice_state == VoiceState::WakeArmed {
                                                let wms = st.follow_up_window_ms;
                                                st.voice_state = VoiceState::Listening;
                                                st.state_detail = "Listening...".into();
                                                st.follow_up_until =
                                                    Some(Instant::now() + Duration::from_millis(wms));
                                                true
                                            } else {
                                                false
                                            }
                                        };
                                        if was_armed {
                                            svc.emit_pill(VoiceState::Listening, "Listening...", 0.65);
                                        }
                                    }
                                }
                                VadEvent::UtteranceReady(utt) => {
                                    let wav = encode_wav_16k_mono(&utt);
                                    let in_follow = {
                                        let st = lock_unpoisoned(&svc.inner);
                                        st.follow_up_until.is_some_and(|t| Instant::now() < t)
                                            || matches!(st.voice_state, VoiceState::WakeArmed | VoiceState::Listening)
                                    };
                                    if mic_stt_tx.try_send((stt_cfg.clone(), wav, in_follow)).is_ok() {
                                        lock_unpoisoned(&svc.inner).queued_utterances += 1;
                                    } else {
                                        lock_unpoisoned(&svc.inner).last_error =
                                            Some("Mic STT queue full; utterance dropped".into());
                                    }
                                }
                            }
                        }
                        {
                            let mut st = lock_unpoisoned(&svc.inner);
                            st.mic_level = mic_vad.last_level;
                            st.user_speaking = mic_vad.is_in_speech();
                            // Keep follow-up window alive continuously while the user is actively speaking!
                            if st.user_speaking && st.follow_up_until.is_some() {
                                let wms = st.follow_up_window_ms.max(100);
                                st.follow_up_until = Some(Instant::now() + Duration::from_millis(wms));
                            }
                        }
                    }
                }

                std::thread::sleep(Duration::from_millis(18));
            }
        });
    }
}

fn normalize_short_phrase(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_alphanumeric() || c.is_whitespace() { c.to_ascii_lowercase() } else { ' ' })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_stop_command(norm: &str) -> bool {
    if matches!(
        norm,
        "stop"
            | "stop it"
            | "stop it stop it"
            | "cancel"
            | "never mind"
            | "nevermind"
            | "dismiss"
            | "clear screen"
            | "hide that"
            | "close that"
            | "stop listening"
            | "wrong stop"
            | "quiet"
            | "be quiet"
            | "shut up"
    ) {
        return true;
    }
    // Repeated frustration "no no" / "no no no..." cancels instead of looping into the LLM
    let words: Vec<&str> = norm.split_whitespace().collect();
    words.len() >= 2 && words.iter().all(|&w| w == "no" || w == "nope")
}

fn is_backchannel_filler(norm: &str) -> bool {
    matches!(
        norm,
        "ok" | "okay"
            | "yeah"
            | "yes"
            | "yep"
            | "yup"
            | "mm hmm"
            | "mmhmm"
            | "uh huh"
            | "uhhuh"
            | "hmm"
            | "huh"
            | "thanks"
            | "thank you"
            | "got it"
            | "cool"
            | "nice"
            | "alright"
            | "all right"
            | "but"
            | "and"
            | "so"
            | "or"
            | "um"
            | "uh"
            | "umm"
            | "uhh"
            | "where"
            | "like"
            | "well"
            | "actually"
            | "basically"
    )
}

/// Detects natural thinking-aloud pauses ("let me think", "hold on", "wait a second",
/// or short utterances trailing off into "um"/"uh"/"hmm") so Sideline keeps listening
/// quietly instead of jumping in prematurely while the user is still formulating a question.
/// Strictly avoids swallowing real questions ("What are you thinking?", "Let me see the error").
fn is_thinking_aloud_hold(norm: &str) -> bool {
    let words: Vec<&str> = norm.split_whitespace().collect();
    if words.is_empty() {
        return false;
    }
    // Never treat questions ("what are you thinking", "what is this ER?") as thinking-aloud holds!
    if matches!(
        words[0],
        "what" | "whats" | "why" | "how" | "where" | "when" | "who" | "which" | "can" | "could"
            | "do" | "does" | "is" | "are" | "show"
    ) {
        return false;
    }
    let trailing_hesitation = matches!(
        words.last().copied(),
        Some("um" | "uh" | "umm" | "uhh" | "hmm" | "hmmm" | "erm")
    );
    if trailing_hesitation && words.len() <= 10 {
        return true;
    }
    // Exact or short prefix-only hold phrases (never arbitrary substring like "let me see the error")
    matches!(
        norm,
        "let me think"
            | "let me think for a second"
            | "let me think for a sec"
            | "let me think about it"
            | "let me think about that"
            | "let me see"
            | "hold on"
            | "hold on a second"
            | "hold on a sec"
            | "hang on"
            | "hang on a second"
            | "wait a second"
            | "wait a sec"
            | "one second"
            | "one sec"
            | "give me a second"
            | "give me a sec"
            | "just a second"
            | "just a moment"
            | "im thinking"
            | "i am thinking"
            | "hmm let me think"
            | "um let me think"
            | "uh let me think"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn separated_wake_word_and_question_succeed_over_20_fifo_trials() {
        let svc = AudioService::new();
        let captured = Arc::new(Mutex::new(Vec::<String>::new()));
        let cap_c = Arc::clone(&captured);
        let pills = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
        let pills_c = Arc::clone(&pills);
        svc.set_callbacks(
            Arc::new(move |speaker, q| {
                if speaker == "You" {
                    lock_unpoisoned(&cap_c).push(q);
                }
            }),
            Arc::new(move |st, txt, _| {
                lock_unpoisoned(&pills_c).push((st.to_string(), txt.to_string()));
            }),
        );

        // 20 separated-wake smoke trials: Utterance 1 ("Sideline") followed by Utterance 2 (question),
        // even when Utterance 1 simulates slower STT turnaround than Utterance 2.
        for i in 0..20 {
            svc.mark_idle();
            lock_unpoisoned(&svc.inner).follow_up_until = None;
            let expected = format!("question number {i}");
            let res = svc.process_mic_queue_fifo(
                vec![("Sideline", 5u64), (expected.as_str(), 0u64)],
                |(txt, delay_ms)| {
                    if delay_ms > 0 {
                        std::thread::sleep(Duration::from_millis(delay_ms));
                    }
                    Ok(txt.to_string())
                },
            );
            assert_eq!(res[0].as_deref(), Some(""));
            assert_eq!(res[1].as_deref(), Some(expected.as_str()));
            assert_eq!(svc.status().voice_state, VoiceState::Processing);
        }
        assert_eq!(lock_unpoisoned(&captured).len(), 20);
        assert_eq!(svc.status().queued_utterances, 0);
    }

    #[test]
    fn bare_wake_times_out_recovers_on_stt_error_and_cancels_on_barge_in() {
        let svc = AudioService::new();
        let pills = Arc::new(Mutex::new(Vec::<String>::new()));
        let pills_c = Arc::clone(&pills);
        svc.set_callbacks(
            Arc::new(|_, _| {}),
            Arc::new(move |st, _, _| lock_unpoisoned(&pills_c).push(st.to_string())),
        );

        // 1. Bare wake -> WakeArmed -> deadline passes -> Timeout -> reset -> Idle
        svc.apply_config(AudioConfigPatch {
            follow_up_window_ms: Some(500),
            ..Default::default()
        });
        assert_eq!(svc.handle_transcribed_text("You", "Sideline"), Some(String::new()));
        assert_eq!(svc.status().voice_state, VoiceState::WakeArmed);

        let after_deadline = Instant::now() + Duration::from_millis(600);
        svc.tick(after_deadline);
        assert_eq!(lock_unpoisoned(&svc.inner).voice_state, VoiceState::Timeout);

        svc.tick(after_deadline + Duration::from_millis(TIMEOUT_BANNER_MS + 100));
        assert_eq!(lock_unpoisoned(&svc.inner).voice_state, VoiceState::Idle);

        // 2. Armed wake + STT error -> Failed (never stuck in Listening) -> Idle
        assert_eq!(svc.handle_transcribed_text("You", "Sideline"), Some(String::new()));
        assert_eq!(svc.handle_mic_stt_result(Err("502 bad gateway".into())), None);
        assert_eq!(lock_unpoisoned(&svc.inner).voice_state, VoiceState::Failed);
        assert!(lock_unpoisoned(&svc.inner).follow_up_until.is_none());
        svc.tick(Instant::now() + Duration::from_millis(FAILED_BANNER_MS + 100));
        assert_eq!(lock_unpoisoned(&svc.inner).voice_state, VoiceState::Idle);

        // 3. Armed wake + barge_in -> Cancelled -> Idle
        assert_eq!(svc.handle_transcribed_text("You", "Sideline"), Some(String::new()));
        svc.barge_in();
        assert_eq!(lock_unpoisoned(&svc.inner).voice_state, VoiceState::Cancelled);
        svc.tick(Instant::now() + Duration::from_millis(CANCELLED_BANNER_MS + 100));
        assert_eq!(lock_unpoisoned(&svc.inner).voice_state, VoiceState::Idle);

        let log = lock_unpoisoned(&pills);
        assert!(log.iter().any(|s| s == "listening"));
        assert!(log.iter().any(|s| s == "timeout"));
        assert!(log.iter().any(|s| s == "failed"));
        assert!(log.iter().any(|s| s == "cancelled"));
    }

    #[test]
    fn follow_up_ignores_backchannel_fillers_and_stops_on_stop_command() {
        let svc = AudioService::new();
        let queries = Arc::new(Mutex::new(Vec::<String>::new()));
        let qc = Arc::clone(&queries);
        svc.set_callbacks(
            Arc::new(move |_, q| lock_unpoisoned(&qc).push(q)),
            Arc::new(|_, _, _| {}),
        );
        svc.open_follow_up_window_ms(15_000);
        // Backchannels during follow-up must NOT dispatch LLM queries!
        assert_eq!(svc.handle_transcribed_text("You", "Okay."), None);
        assert_eq!(svc.handle_transcribed_text("You", "Mm-hmm."), None);
        assert_eq!(svc.handle_transcribed_text("You", "Yeah."), None);
        assert_eq!(svc.handle_transcribed_text("You", "where"), None);
        assert!(lock_unpoisoned(&queries).is_empty());

        // Thinking-aloud phrases & trailing "uh"/"um" hold Listening open without firing LLM!
        assert_eq!(svc.handle_transcribed_text("You", "Let me think."), None);
        assert_eq!(svc.handle_transcribed_text("You", "Let me think. Uh"), None);
        assert_eq!(svc.handle_transcribed_text("You", "Um, that's great, but uh well um uh"), None);
        assert_eq!(svc.status().voice_state, VoiceState::Listening);
        assert!(svc.status().follow_up_active);
        assert!(lock_unpoisoned(&queries).is_empty());

        // Real questions containing "thinking" / "let me see" / "hold on" / "ER" must NOT be swallowed!
        assert!(!is_thinking_aloud_hold("what are you thinking"));
        assert!(!is_thinking_aloud_hold("let me see the error"));
        assert!(!is_thinking_aloud_hold("what does hold on mean"));
        assert!(!is_thinking_aloud_hold("what is this er"));

        // "Hey sideline, stop it." cancels & clears follow-up without calling LLM!
        assert_eq!(svc.handle_transcribed_text("You", "Hey sideline, stop it."), None);
        assert!(lock_unpoisoned(&queries).is_empty());
        assert!(!svc.status().follow_up_active);
        // None of the wake/backchannel/hold/stop control phrases may pollute <audio_transcript>!
        assert_eq!(svc.status().transcript_count, 0);

        // Long follow-up (> 15s while user is actively speaking) must NEVER time out or drop!
        let _ = svc.handle_transcribed_text("You", "Sideline");
        {
            let mut st = lock_unpoisoned(&svc.inner);
            st.user_speaking = true;
            st.follow_up_until = Some(Instant::now() - Duration::from_secs(2));
        }
        svc.tick(Instant::now());
        assert_ne!(
            svc.status().voice_state,
            VoiceState::Timeout,
            "must never time out while user is actively speaking"
        );
        lock_unpoisoned(&svc.inner).user_speaking = false;
        lock_unpoisoned(&svc.inner).follow_up_until = None;
        let q = svc.handle_mic_stt_result_with_followup(
            Ok("Check the long explanation on this page".into()),
            true,
        );
        assert_eq!(q.as_deref(), Some("Check the long explanation on this page"));
        // Active query is recorded for future turns, but omitted from THIS turn's <audio_transcript> so it's never sent twice!
        assert_eq!(svc.status().transcript_count, 1);
        assert!(svc
            .recent_transcript_prompt_for_turn(800, "Check the long explanation on this page")
            .is_empty());
        assert!(svc
            .recent_transcript_prompt_for_turn(800, "next question")
            .contains("Check the long explanation"));
    }
}
