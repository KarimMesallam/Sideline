//! Zero-VRAM pluggable Speech I/O:
//!   - STT: OpenAI-compatible HTTP multipart client (works out of the box with local
//!     Phonon-2 `:2023`, `sherpa-onnx` server, `whisper.cpp`, Groq, or OpenAI Whisper).
//!   - TTS: Visual-only (silent), OpenAI/Kokoro/Pocket-TTS HTTP endpoint, OR Windows
//!     built-in SpeechSynthesizer fallback — all with `< 50 ms` atomic barge-in cancel.

#![allow(dead_code)]

use serde_json::Value;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

#[derive(Debug, Clone)]
pub struct SttConfig {
    pub url: String,
    pub model: String,
    pub api_key: String,
    pub language: String,
}

impl Default for SttConfig {
    fn default() -> Self {
        Self {
            url: "http://127.0.0.1:2023/v1/audio/transcriptions".into(),
            model: "whisper-1".into(),
            api_key: String::new(),
            language: String::new(), // auto-detect (English, Arabic, 99 langs)
        }
    }
}

/// Posts a 16 kHz mono WAV buffer to an OpenAI-compatible `/v1/audio/transcriptions` endpoint.
pub fn transcribe_wav(cfg: &SttConfig, wav_bytes: &[u8]) -> Result<String, String> {
    if cfg.url.trim().is_empty() {
        return Err("STT URL not configured".into());
    }
    let boundary = "----SidelineAudioBoundary7f9a";
    let mut body = Vec::with_capacity(wav_bytes.len() + 512);

    // model field
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\n{}\r\n",
            if cfg.model.is_empty() { "whisper-1" } else { &cfg.model }
        )
        .as_bytes(),
    );
    if !cfg.language.trim().is_empty() {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"language\"\r\n\r\n{}\r\n",
                cfg.language.trim()
            )
            .as_bytes(),
        );
    }
    // audio file field
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"utterance.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(wav_bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let mut req = ureq::post(&cfg.url)
        .timeout(Duration::from_secs(12))
        .set("Content-Type", &format!("multipart/form-data; boundary={boundary}"));
    if !cfg.api_key.trim().is_empty() {
        req = req.set("Authorization", &format!("Bearer {}", cfg.api_key.trim()));
    }

    let resp = req.send_bytes(&body).map_err(|e| format!("STT request failed: {e}"))?;
    let raw = resp.into_string().map_err(|e| format!("STT read failed: {e}"))?;
    if let Ok(v) = serde_json::from_str::<Value>(&raw)
        && let Some(t) = v.get("text").and_then(Value::as_str)
    {
        return Ok(t.trim().to_string());
    }
    Ok(raw.trim().to_string())
}

#[derive(Debug, Clone)]
pub struct TtsConfig {
    pub mode: String, // "visual_only" | "native" | "http"
    pub url: String,  // e.g. http://127.0.0.1:8880/v1/audio/speech (Kokoro / Pocket-TTS / OpenAI)
    pub voice: String,
    pub api_key: String,
}

impl Default for TtsConfig {
    fn default() -> Self {
        Self {
            mode: "visual_only".into(),
            url: String::new(),
            voice: "af_heart".into(),
            api_key: String::new(),
        }
    }
}

/// Speaks text according to `TtsConfig`, polling `cancel` so barge-in stops audio in `~10–20 ms`.
/// Optional `aec_render_tx` receives 16 kHz mono playback PCM frames for `sonora-aec3` echo cancellation.
pub fn speak_text(
    cfg: &TtsConfig,
    text: &str,
    cancel: &Arc<AtomicBool>,
    aec_render_tx: Option<&std::sync::mpsc::Sender<Vec<i16>>>,
) -> Result<(), String> {
    let clean = text.trim();
    if clean.is_empty() || cfg.mode == "visual_only" || cancel.load(Ordering::Relaxed) {
        return Ok(());
    }

    if cfg.mode == "http" && !cfg.url.trim().is_empty() {
        let mut req = ureq::post(&cfg.url)
            .timeout(Duration::from_secs(15))
            .set("Content-Type", "application/json");
        if !cfg.api_key.trim().is_empty() {
            req = req.set("Authorization", &format!("Bearer {}", cfg.api_key.trim()));
        }
        let payload = serde_json::json!({
            "model": "kokoro",
            "input": clean,
            "voice": if cfg.voice.is_empty() { "af_heart" } else { &cfg.voice },
            "response_format": "wav"
        });
        let resp = req.send_json(payload).map_err(|e| format!("TTS HTTP failed: {e}"))?;
        let mut wav_bytes = Vec::new();
        resp.into_reader()
            .read_to_end(&mut wav_bytes)
            .map_err(|e| format!("TTS read failed: {e}"))?;
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        return play_wav_cancellable(&wav_bytes, cancel, aec_render_tx);
    }

    // 0-MB native in-process WinRT SpeechSynthesizer (EN + Arabic OneCore voices, ~10-20ms barge-in flush!)
    #[cfg(windows)]
    if cfg.mode == "native" {
        let wav = synthesize_winrt_wav(clean, &cfg.voice)?;
        if cancel.load(Ordering::Relaxed) {
            return Ok(());
        }
        return play_wav_cancellable(&wav, cancel, aec_render_tx);
    }

    Ok(())
}

fn play_wav_cancellable(
    wav: &[u8],
    cancel: &Arc<AtomicBool>,
    aec_render_tx: Option<&std::sync::mpsc::Sender<Vec<i16>>>,
) -> Result<(), String> {
    if wav.len() < 44 || &wav[0..4] != b"RIFF" {
        return Err("invalid WAV audio".into());
    }
    let channels = u16::from_le_bytes([wav[22], wav[23]]).max(1);
    let sample_rate = u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]).max(8000);
    // Find "data" chunk
    let mut pos = 12usize;
    let mut pcm_bytes: &[u8] = &[];
    while pos + 8 <= wav.len() {
        let id = &wav[pos..pos + 4];
        let sz = u32::from_le_bytes([wav[pos + 4], wav[pos + 5], wav[pos + 6], wav[pos + 7]]) as usize;
        pos += 8;
        if id == b"data" {
            pcm_bytes = &wav[pos..(pos + sz).min(wav.len())];
            break;
        }
        pos = pos.saturating_add(sz);
    }
    if pcm_bytes.is_empty() {
        return Ok(());
    }

    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| "no audio output device".to_string())?;
    let samples: Vec<f32> = pcm_bytes
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0)
        .collect();
    let cfg = cpal::StreamConfig {
        channels,
        sample_rate: cpal::SampleRate(sample_rate),
        buffer_size: cpal::BufferSize::Default,
    };
    let idx = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let done = Arc::new(AtomicBool::new(false));
    let idx_c = Arc::clone(&idx);
    let done_c = Arc::clone(&done);
    let cancel_c = Arc::clone(cancel);
    let aec_tx = aec_render_tx.cloned();
    let ch_usize = channels as usize;
    let stream = device
        .build_output_stream(
            &cfg,
            move |out: &mut [f32], _| {
                if cancel_c.load(Ordering::Relaxed) {
                    out.fill(0.0);
                    done_c.store(true, Ordering::Relaxed);
                    return;
                }
                let mut cur = idx_c.load(Ordering::Relaxed);
                for slot in out.iter_mut() {
                    if cur < samples.len() {
                        *slot = samples[cur];
                        cur += 1;
                    } else {
                        *slot = 0.0;
                        done_c.store(true, Ordering::Relaxed);
                    }
                }
                idx_c.store(cur, Ordering::Relaxed);
                if let Some(ref tx) = aec_tx {
                    let ref_16k = crate::audio::capture::resample_to_16k_mono(out, ch_usize, sample_rate);
                    let _ = tx.send(ref_16k);
                }
            },
            |_| {},
            None,
        )
        .map_err(|e| format!("output stream: {e}"))?;
    stream.play().map_err(|e| format!("play: {e}"))?;
    while !done.load(Ordering::Relaxed) && !cancel.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_millis(10));
    }
    drop(stream);
    Ok(())
}

/// Synthesizes text directly to an in-memory RIFF WAV using 0-MB native WinRT
/// `Windows.Media.SpeechSynthesis` OneCore voices — auto-selecting installed `ar-*`
/// (e.g. Microsoft Hoda `ar-EG`) when Arabic script is detected, and `en-US` otherwise.
#[cfg(windows)]
pub fn synthesize_winrt_wav(text: &str, preferred_voice: &str) -> Result<Vec<u8>, String> {
    use windows::core::HSTRING;
    use windows::Media::SpeechSynthesis::SpeechSynthesizer;
    use windows::Storage::Streams::DataReader;
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    struct ComGuard;
    impl Drop for ComGuard {
        fn drop(&mut self) {
            unsafe {
                CoUninitialize();
            }
        }
    }
    let _guard = ComGuard;

    let synth = SpeechSynthesizer::new().map_err(|e| format!("WinRT SpeechSynthesizer::new: {e}"))?;
    let has_arabic = text.chars().any(|c| ('\u{0600}'..='\u{06FF}').contains(&c));
    if let Ok(voices) = SpeechSynthesizer::AllVoices() {
        let pref_low = preferred_voice.trim().to_ascii_lowercase();
        let mut chosen = None;
        for i in 0..voices.Size().unwrap_or(0) {
            let Ok(v) = voices.GetAt(i) else { continue };
            let lang = v.Language().map(|s| s.to_string().to_ascii_lowercase()).unwrap_or_default();
            let name = v.DisplayName().map(|s| s.to_string().to_ascii_lowercase()).unwrap_or_default();
            if has_arabic {
                if lang.starts_with("ar") {
                    chosen = Some(v);
                    break;
                }
            } else if !pref_low.is_empty() && (name.contains(&pref_low) || lang == pref_low) {
                chosen = Some(v);
                break;
            } else if chosen.is_none() && lang.starts_with("en") {
                chosen = Some(v);
            }
        }
        if let Some(v) = chosen {
            let _ = synth.SetVoice(&v);
        }
    }

    let op = synth
        .SynthesizeTextToStreamAsync(&HSTRING::from(text))
        .map_err(|e| format!("WinRT SynthesizeTextToStreamAsync: {e}"))?;
    let stream = op.get().map_err(|e| format!("WinRT synth await: {e}"))?;
    let size = stream.Size().map_err(|e| format!("WinRT stream size: {e}"))? as u32;
    if size == 0 {
        return Err("WinRT synthesizer returned empty stream".into());
    }
    let input = stream
        .GetInputStreamAt(0)
        .map_err(|e| format!("WinRT GetInputStreamAt: {e}"))?;
    let reader = DataReader::CreateDataReader(&input).map_err(|e| format!("WinRT DataReader: {e}"))?;
    let loaded = reader
        .LoadAsync(size)
        .map_err(|e| format!("WinRT LoadAsync: {e}"))?
        .get()
        .map_err(|e| format!("WinRT LoadAsync await: {e}"))?;
    let mut wav = vec![0u8; loaded as usize];
    reader
        .ReadBytes(&mut wav)
        .map_err(|e| format!("WinRT ReadBytes: {e}"))?;
    Ok(wav)
}
