//! Pure-Rust adaptive Voice Activity Detection (VAD), pre-roll WAV encoder,
//! fuzzy wake-word ("Sideline") & 15s follow-up detector, and bounded dual-channel
//! `[You]` / `[Speaker]` transcript memory.

#![allow(dead_code)]

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};

pub const SAMPLE_RATE: u32 = 16_000;
const FRAME_SAMPLES: usize = 320; // 20 ms at 16 kHz
const PRE_ROLL_FRAMES: usize = 16; // 320 ms pre-roll so wake word onset is never clipped
const MAX_UTTERANCE_SAMPLES: usize = SAMPLE_RATE as usize * 25; // 25s safety cap

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VadEvent {
    SpeechStart,
    UtteranceReady(Vec<i16>),
}

/// Adaptive RMS + noise-floor VAD with pre-roll buffer & configurable turn-end patience.
pub struct VadTracker {
    noise_rms: f32,
    in_speech: bool,
    speech_frames: usize,
    silence_frames: usize,
    onset_frames: usize,
    end_silence_frames: usize,
    pre_roll: VecDeque<Vec<i16>>,
    utterance: Vec<i16>,
    pub last_level: f32,
}

impl VadTracker {
    pub fn new(turn_silence_ms: u32) -> Self {
        let end_frames = (turn_silence_ms.clamp(300, 2500) / 20) as usize;
        Self {
            noise_rms: 110.0,
            in_speech: false,
            speech_frames: 0,
            silence_frames: 0,
            onset_frames: 4, // 80 ms sustained speech so first syllable ("Side-") is never clipped
            end_silence_frames: end_frames,
            pre_roll: VecDeque::with_capacity(PRE_ROLL_FRAMES + 1),
            utterance: Vec::new(),
            last_level: 0.0,
        }
    }

    pub fn reset(&mut self) {
        self.noise_rms = 110.0;
        self.in_speech = false;
        self.speech_frames = 0;
        self.silence_frames = 0;
        self.pre_roll.clear();
        self.utterance.clear();
        self.last_level = 0.0;
    }

    pub fn set_turn_silence_ms(&mut self, ms: u32) {
        self.end_silence_frames = (ms.clamp(300, 2500) / 20) as usize;
    }

    /// Feed 16 kHz mono PCM16 samples; emits SpeechStart (for barge-in) and UtteranceReady.
    /// Uses dual-threshold hysteresis (higher onset threshold to reject background noise,
    /// lower hold threshold so trailing soft syllables are never chopped mid-sentence).
    pub fn push_samples(&mut self, samples: &[i16]) -> Vec<VadEvent> {
        let mut events = Vec::new();
        for chunk in samples.chunks(FRAME_SAMPLES) {
            if chunk.is_empty() {
                continue;
            }
            let rms = frame_rms(chunk);
            // Smooth visual meter level (0.0..1.0)
            let norm = ((rms - 60.0) / 3600.0).clamp(0.0, 1.0);
            self.last_level = self.last_level * 0.55 + norm * 0.45;

            let onset_thresh = (self.noise_rms * 2.4).clamp(180.0, 1400.0);
            let hold_thresh = (onset_thresh * 0.50).max(100.0);
            let is_voice = if self.in_speech {
                rms >= hold_thresh
            } else {
                rms >= onset_thresh
            };

            if !self.in_speech {
                if !is_voice {
                    // Cap noise floor adaptation so transient clicks/knocks never deafen VAD
                    let capped = rms.min(600.0);
                    self.noise_rms = (self.noise_rms * 0.96 + capped * 0.04).clamp(40.0, 600.0);
                    self.speech_frames = 0;
                } else {
                    self.speech_frames += 1;
                }
                if self.pre_roll.len() >= PRE_ROLL_FRAMES {
                    self.pre_roll.pop_front();
                }
                self.pre_roll.push_back(chunk.to_vec());

                if self.speech_frames >= self.onset_frames {
                    self.in_speech = true;
                    self.silence_frames = 0;
                    self.utterance.clear();
                    for f in self.pre_roll.drain(..) {
                        self.utterance.extend_from_slice(&f);
                    }
                    events.push(VadEvent::SpeechStart);
                }
            } else {
                self.utterance.extend_from_slice(chunk);
                if is_voice {
                    self.silence_frames = 0;
                } else {
                    self.silence_frames += 1;
                }

                if self.silence_frames >= self.end_silence_frames
                    || self.utterance.len() >= MAX_UTTERANCE_SAMPLES
                {
                    let pcm = std::mem::take(&mut self.utterance);
                    self.in_speech = false;
                    self.speech_frames = 0;
                    self.silence_frames = 0;
                    if pcm.len() >= (SAMPLE_RATE as usize / 4) {
                        events.push(VadEvent::UtteranceReady(pcm));
                    }
                }
            }
        }
        events
    }
}

pub fn frame_rms(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples.iter().map(|&s| (s as f64) * (s as f64)).sum();
    (sum / samples.len() as f64).sqrt() as f32
}

/// Encodes 16 kHz mono signed 16-bit PCM into a standard RIFF WAV byte buffer.
pub fn encode_wav_16k_mono(pcm: &[i16]) -> Vec<u8> {
    let data_bytes = (pcm.len() * 2) as u32;
    let riff_size = 36 + data_bytes;
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    out.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes()); // byte rate
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in pcm {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// Detects wake word (`"sideline"` + common Phonon-2 phonetic aliases or custom wake word)
/// and returns `Some(remaining_query)` when triggered.
pub fn match_wake_word(transcript: &str, custom_wake: &str) -> Option<String> {
    let trimmed = transcript.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    let custom = custom_wake.trim().to_ascii_lowercase();
    let mut aliases: Vec<String> = Vec::new();
    if !custom.is_empty() && custom != "sideline" {
        aliases.push(format!("hey {custom}"));
        aliases.push(format!("ok {custom}"));
        aliases.push(custom);
    }
    for base in [
        "hey sideline",
        "ok sideline",
        "okay sideline",
        "hey side line",
        "ok side line",
        "okay side line",
        "hey said land",
        "hey said, land",
        "hey said lane",
        "hey said, lane",
        "hey site line",
        "hey side-line",
        "they said line",
        "beside line",
        "payside line",
        "pay side line",
        "sideline",
        "side-line",
        "side line",
        "side, line",
        "site line",
        "sidelines",
    ] {
        aliases.push(base.to_string());
    }

    for alias in &aliases {
        if let Some(pos) = lower.find(alias.as_str()) {
            // Require word boundary before alias so "offsideline" doesn't misfire
            let before_ok = pos == 0
                || lower[..pos]
                    .chars()
                    .next_back()
                    .is_some_and(|c| !c.is_alphanumeric());
            if !before_ok {
                continue;
            }
            let after_idx = pos + alias.len();
            let rest = trimmed[after_idx..]
                .trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ',' | '.' | ':' | ';' | '!' | '?' | '-'))
                .trim()
                .to_string();
            return Some(rest);
        }
    }
    None
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TranscriptEntry {
    pub ts_ms: u64,
    pub speaker: String, // "You" | "Speaker"
    pub text: String,
}

pub struct TranscriptLog {
    pub entries: VecDeque<TranscriptEntry>,
    pub retention_ms: u64,
    pub max_entries: usize,
}

impl TranscriptLog {
    pub fn new(retention_secs: u64) -> Self {
        Self {
            entries: VecDeque::new(),
            retention_ms: retention_secs.saturating_mul(1000).max(60_000),
            max_entries: 400,
        }
    }

    pub fn push(&mut self, speaker: &str, text: &str, ts_ms: u64) {
        let clean = text.trim();
        if clean.is_empty() {
            return;
        }
        self.entries.push_back(TranscriptEntry {
            ts_ms,
            speaker: speaker.to_string(),
            text: clean.to_string(),
        });
        let cutoff = ts_ms.saturating_sub(self.retention_ms);
        while self.entries.len() > self.max_entries
            || self.entries.front().is_some_and(|e| e.ts_ms < cutoff)
        {
            self.entries.pop_front();
        }
    }

    pub fn wipe(&mut self, last_seconds: Option<u64>, now_ms: u64) -> usize {
        let before = self.entries.len();
        match last_seconds {
            None => self.entries.clear(),
            Some(secs) => {
                let cutoff = now_ms.saturating_sub(secs.saturating_mul(1000));
                self.entries.retain(|e| e.ts_ms < cutoff);
            }
        }
        before.saturating_sub(self.entries.len())
    }

    pub fn format_prompt(&self, now_ms: u64, max_chars: usize) -> String {
        if self.entries.is_empty() {
            return String::new();
        }
        let mut lines = Vec::new();
        for e in &self.entries {
            let ago = now_ms.saturating_sub(e.ts_ms) / 1000;
            lines.push(format!("- [-{ago}s] [{}]: {}", e.speaker, e.text));
        }
        let mut out = String::from("<audio_transcript>\n");
        let mut used = out.len() + 24;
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vad_detects_speech_start_and_utterance_with_preroll() {
        let mut vad = VadTracker::new(400);
        // Feed 0.4s quiet noise
        let quiet = vec![40i16; 6400];
        assert!(vad.push_samples(&quiet).is_empty());

        // Feed 0.5s voiced signal (sine-like square wave amplitude 4000)
        let loud: Vec<i16> = (0..8000).map(|i| if (i / 16) % 2 == 0 { 4000 } else { -4000 }).collect();
        let ev1 = vad.push_samples(&loud);
        assert!(ev1.contains(&VadEvent::SpeechStart));

        // Feed 0.5s silence -> emits UtteranceReady with pre-roll + speech
        let end_sil = vec![30i16; 8000];
        let ev2 = vad.push_samples(&end_sil);
        let utt = ev2.into_iter().find_map(|e| match e {
            VadEvent::UtteranceReady(pcm) => Some(pcm),
            _ => None,
        });
        let pcm = utt.expect("expected finalized utterance");
        assert!(pcm.len() > 8000, "expected pre-roll + speech samples, got {}", pcm.len());

        let wav = encode_wav_16k_mono(&pcm);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(wav.len(), 44 + pcm.len() * 2);
    }

    #[test]
    fn wake_word_matches_sideline_and_fuzzy_aliases() {
        assert_eq!(
            match_wake_word("Hey Sideline, what's this Rust error?", "sideline"),
            Some("what's this Rust error?".into())
        );
        assert_eq!(
            match_wake_word("Side line explain this chart", "sideline"),
            Some("explain this chart".into())
        );
        assert_eq!(
            match_wake_word("Hey said, Lane, what's on my screen?", "sideline"),
            Some("what's on my screen?".into())
        );
        assert_eq!(
            match_wake_word("Hey said Land what's up", "sideline"),
            Some("what's up".into())
        );
        assert_eq!(
            match_wake_word("Payside line.", "sideline"),
            Some(String::new())
        );
        assert_eq!(match_wake_word("Sideline", "sideline"), Some(String::new()));
        assert_eq!(match_wake_word("Just talking about code", "sideline"), None);
        assert_eq!(
            match_wake_word("Hey Atlas summarize this", "atlas"),
            Some("summarize this".into())
        );
    }

    #[test]
    fn transcript_log_formats_dual_speakers_and_wipes() {
        let mut log = TranscriptLog::new(600);
        log.push("Speaker", "Can you confirm Q3 EMEA revenue?", 100_000);
        log.push("You", "Let me check the sheet right now.", 105_000);
        let p = log.format_prompt(110_000, 1000);
        assert!(p.contains("[Speaker]: Can you confirm Q3 EMEA revenue?"));
        assert!(p.contains("[You]: Let me check the sheet right now."));
        assert_eq!(log.wipe(Some(6), 110_000), 1);
        assert_eq!(log.entries.len(), 1);
    }
}
