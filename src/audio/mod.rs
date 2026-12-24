//! Phase 2 Pure-Rust Audio & Voice Engine (`sideline-audio`).
//!
//! Coordinates:
//!   - Live WASAPI Microphone + optional WASAPI System Loopback (Meeting Copilot / Learning)
//!   - Adaptive VAD + pre-roll WAV capture + `< 50 ms` barge-in cancellation
//!   - Fuzzy `"Sideline"` wake word + 15-second natural follow-up window
//!   - Pluggable OpenAI-compatible STT (local Phonon-2 `:2023`, sherpa-onnx, cloud)
//!   - Pluggable TTS (Visual-Only, Kokoro/Pocket-TTS HTTP, Windows native)

#![allow(dead_code)]

pub mod capture;
pub mod speech;
pub mod vad;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use speech::{speak_text, SttConfig, TtsConfig};
#[cfg(windows)]
use speech::transcribe_wav;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use vad::{match_wake_word, now_ms, TranscriptLog};
#[cfg(windows)]
use vad::{encode_wav_16k_mono, VadEvent, VadTracker};

pub type UtteranceCallback = Arc<dyn Fn(String, String) + Send + Sync>; // (speaker, query)
pub type PillLevelCallback = Arc<dyn Fn(&str, &str, f32) + Send + Sync>; // (state, text, level)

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
}

#[derive(Debug, Clone, Serialize)]
pub struct AudioStatus {
    pub enabled: bool,
    pub mic_active: bool,
    pub loopback_enabled: bool,
    pub loopback_active: bool,
    pub continuous_listen: bool,
    pub wake_word: String,
    pub mic_level: f32,
    pub speaking: bool,
    pub follow_up_active: bool,
    pub stt_url: String,
    pub tts_mode: String,
    pub turn_silence_ms: u32,
    pub transcript_count: usize,
    pub last_error: Option<String>,
}

pub struct AudioState {
    pub enabled: bool,
    pub mic_active: bool,
    pub loopback_enabled: bool,
    pub loopback_active: bool,
    pub continuous_listen: bool,
    pub wake_word: String,
    pub mic_level: f32,
    pub follow_up_until: Option<Instant>,
    pub stt: SttConfig,
    pub tts: TtsConfig,
    pub turn_silence_ms: u32,
    pub transcripts: TranscriptLog,
    pub last_error: Option<String>,
}

impl Default for AudioState {
    fn default() -> Self {
        Self {
            enabled: false, // Opt-in toggle (starts cleanly without surprising mic icon in unit/CI tests)
            mic_active: false,
            loopback_enabled: false,
            loopback_active: false,
            continuous_listen: false,
            wake_word: "sideline".into(),
            mic_level: 0.0,
            follow_up_until: None,
            stt: SttConfig::default(),
            tts: TtsConfig::default(),
            turn_silence_ms: 820,
            transcripts: TranscriptLog::new(1800),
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
        })
    }

    pub fn set_callbacks(&self, on_query: UtteranceCallback, on_pill: PillLevelCallback) {
        *self.on_query.lock().unwrap() = Some(on_query);
        *self.on_pill.lock().unwrap() = Some(on_pill);
    }

    pub fn status(&self) -> AudioStatus {
        let st = self.inner.lock().unwrap();
        let follow = st
            .follow_up_until
            .is_some_and(|t| Instant::now() < t);
        AudioStatus {
            enabled: st.enabled,
            mic_active: st.mic_active,
            loopback_enabled: st.loopback_enabled,
            loopback_active: st.loopback_active,
            continuous_listen: st.continuous_listen,
            wake_word: st.wake_word.clone(),
            mic_level: st.mic_level,
            speaking: self.speaking.load(Ordering::Relaxed),
            follow_up_active: follow,
            stt_url: st.stt.url.clone(),
            tts_mode: st.tts.mode.clone(),
            turn_silence_ms: st.turn_silence_ms,
            transcript_count: st.transcripts.entries.len(),
            last_error: st.last_error.clone(),
        }
    }

    pub fn apply_config(&self, patch: AudioConfigPatch) -> Value {
        let mut st = self.inner.lock().unwrap();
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
        drop(st);
        json!({ "ok": true, "audio": self.status() })
    }

    /// Instant `< 50 ms` barge-in cutoff for any in-progress TTS playback.
    pub fn barge_in(&self) {
        self.cancel_tts.store(true, Ordering::Release);
    }

    pub fn open_follow_up_window(&self, secs: u64) {
        self.inner.lock().unwrap().follow_up_until =
            Some(Instant::now() + Duration::from_secs(secs));
    }

    pub fn speak_async(self: &Arc<Self>, text: String) {
        let svc = Arc::clone(self);
        self.cancel_tts.store(false, Ordering::Release);
        std::thread::spawn(move || {
            let cfg = svc.inner.lock().unwrap().tts.clone();
            if cfg.mode == "visual_only" {
                return;
            }
            svc.speaking.store(true, Ordering::Relaxed);
            let _ = speak_text(&cfg, &text, &svc.cancel_tts);
            svc.speaking.store(false, Ordering::Relaxed);
        });
    }

    pub fn recent_transcript_prompt(&self, max_chars: usize) -> String {
        self.inner
            .lock()
            .unwrap()
            .transcripts
            .format_prompt(now_ms(), max_chars)
    }

    pub fn wipe_transcripts(&self, last_seconds: Option<u64>) -> usize {
        self.inner.lock().unwrap().transcripts.wipe(last_seconds, now_ms())
    }

    /// Handles a transcribed utterance from either `"You"` (mic) or `"Speaker"` (system loopback).
    pub fn handle_transcribed_text(&self, speaker: &str, text: &str) -> Option<String> {
        let clean = text.trim();
        if clean.is_empty() {
            return None;
        }
        let (wake, continuous, in_follow_up) = {
            let mut st = self.inner.lock().unwrap();
            st.transcripts.push(speaker, clean, now_ms());
            let follow = st.follow_up_until.is_some_and(|t| Instant::now() < t);
            (st.wake_word.clone(), st.continuous_listen, follow)
        };

        if speaker == "Speaker" {
            // Remote meeting/lecture audio goes into rolling transcript (and triggers callback in continuous meeting mode)
            if continuous
                && let Some(cb) = self.on_query.lock().unwrap().clone() {
                    cb("Speaker".into(), clean.to_string());
                }
            return None;
        }

        // Mic utterance: trigger on wake word OR active 15s follow-up window OR continuous mode
        let query = if let Some(rest) = match_wake_word(clean, &wake) {
            if rest.is_empty() {
                // Bare "Sideline" -> open follow-up window & light up pill!
                self.open_follow_up_window(15);
                if let Some(pill) = self.on_pill.lock().unwrap().clone() {
                    pill("listening", "Listening...", 0.45);
                }
                return Some(String::new());
            }
            Some(rest)
        } else if in_follow_up || continuous {
            Some(clean.to_string())
        } else {
            None
        };

        if let Some(ref q) = query {
            self.open_follow_up_window(15);
            if let Some(cb) = self.on_query.lock().unwrap().clone() {
                cb("You".into(), q.clone());
            }
        }
        query
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn shutdown(&self) {
        self.stop.store(true, Ordering::Relaxed);
        self.barge_in();
    }

    /// Background audio loop managing WASAPI Mic + optional WASAPI System Loopback streams.
    #[cfg(windows)]
    pub fn spawn_worker(self: &Arc<Self>) {
        let svc = Arc::clone(self);
        std::thread::spawn(move || {
            let mut mic_stream: Option<cpal::Stream> = None;
            let mut mic_rx: Option<std::sync::mpsc::Receiver<Vec<i16>>> = None;
            let mut lb_stream: Option<cpal::Stream> = None;
            let mut lb_rx: Option<std::sync::mpsc::Receiver<Vec<i16>>> = None;

            let mut mic_vad = VadTracker::new(820);
            let mut lb_vad = VadTracker::new(950);

            while !svc.stop.load(Ordering::Relaxed) {
                let (enabled, lb_enabled, turn_ms, stt_cfg) = {
                    let st = svc.inner.lock().unwrap();
                    (st.enabled, st.loopback_enabled, st.turn_silence_ms, st.stt.clone())
                };
                mic_vad.set_turn_silence_ms(turn_ms);

                // Manage Mic stream lifecycle dynamically
                if enabled && mic_stream.is_none() {
                    let (tx, rx) = std::sync::mpsc::channel();
                    match capture::open_mic_stream(tx) {
                        Ok(s) => {
                            mic_stream = Some(s);
                            mic_rx = Some(rx);
                            let mut st = svc.inner.lock().unwrap();
                            st.mic_active = true;
                            st.last_error = None;
                        }
                        Err(e) => {
                            svc.inner.lock().unwrap().last_error = Some(e);
                            std::thread::sleep(Duration::from_millis(800));
                        }
                    }
                } else if !enabled && mic_stream.is_some() {
                    mic_stream = None;
                    mic_rx = None;
                    let mut st = svc.inner.lock().unwrap();
                    st.mic_active = false;
                    st.mic_level = 0.0;
                }

                // Manage System Loopback stream lifecycle dynamically (Meeting / Learning mode)
                if enabled && lb_enabled && lb_stream.is_none() {
                    let (tx, rx) = std::sync::mpsc::channel();
                    match capture::open_loopback_stream(tx) {
                        Ok(s) => {
                            lb_stream = Some(s);
                            lb_rx = Some(rx);
                            svc.inner.lock().unwrap().loopback_active = true;
                        }
                        Err(e) => {
                            svc.inner.lock().unwrap().last_error = Some(e);
                        }
                    }
                } else if (!enabled || !lb_enabled) && lb_stream.is_some() {
                    lb_stream = None;
                    lb_rx = None;
                    svc.inner.lock().unwrap().loopback_active = false;
                }

                if !enabled {
                    std::thread::sleep(Duration::from_millis(120));
                    continue;
                }

                // Drain mic chunks
                if let Some(ref rx) = mic_rx {
                    while let Ok(pcm) = rx.try_recv() {
                        for ev in mic_vad.push_samples(&pcm) {
                            match ev {
                                VadEvent::SpeechStart => {
                                    if svc.speaking.load(Ordering::Relaxed) {
                                        svc.barge_in();
                                    }
                                }
                                VadEvent::UtteranceReady(utt) => {
                                    let wav = encode_wav_16k_mono(&utt);
                                    let svc_c = Arc::clone(&svc);
                                    let cfg_c = stt_cfg.clone();
                                    std::thread::spawn(move || match transcribe_wav(&cfg_c, &wav) {
                                        Ok(txt) if !txt.is_empty() => {
                                            svc_c.handle_transcribed_text("You", &txt);
                                        }
                                        Ok(_) => {}
                                        Err(e) => {
                                            svc_c.inner.lock().unwrap().last_error = Some(e);
                                        }
                                    });
                                }
                            }
                        }
                        svc.inner.lock().unwrap().mic_level = mic_vad.last_level;
                    }
                }

                // Drain loopback chunks (Meeting Copilot / Learning video speaker audio)
                if let Some(ref rx) = lb_rx {
                    while let Ok(pcm) = rx.try_recv() {
                        for ev in lb_vad.push_samples(&pcm) {
                            if let VadEvent::UtteranceReady(utt) = ev {
                                let wav = encode_wav_16k_mono(&utt);
                                let svc_c = Arc::clone(&svc);
                                let cfg_c = stt_cfg.clone();
                                std::thread::spawn(move || {
                                    if let Ok(txt) = transcribe_wav(&cfg_c, &wav)
                                        && !txt.is_empty()
                                    {
                                        svc_c.handle_transcribed_text("Speaker", &txt);
                                    }
                                });
                            }
                        }
                    }
                }

                std::thread::sleep(Duration::from_millis(18));
            }
        });
    }
}
