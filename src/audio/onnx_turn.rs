//! Embedded zero-bloat ONNX audio front-end (`ort` `load-dynamic` with one shared `onnxruntime.dll`):
//!   - **Silero VAD v6.x** (`silero_vad.onnx`, MIT, ~2.2 MB): neural speech onset/offset probability
//!   - **Pipecat Smart Turn v3.2** (`smart-turn-v3.2-cpu.onnx`, BSD-2-Clause, ~8.3 MB):
//!     audio-native prosodic end-of-turn detector (English + Arabic + code-switching)
//!     using a pure-Rust `realfft` Whisper 80-mel log-spectrogram (`[1, 80, 800]`).
//!
//! Gracefully returns `None` when `onnxruntime.dll` or model files are not yet installed,
//! so Sideline keeps zero hard runtime failure modes and falls back to hysteresis RMS VAD.

#![allow(dead_code)]

use ort::environment::Environment;
use ort::session::Session;
use ort::value::Tensor;
use realfft::RealFftPlanner;
use std::f32::consts::PI;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const WHISPER_SR: usize = 16_000;
const WHISPER_N_FFT: usize = 400;
const WHISPER_HOP: usize = 160;
const WHISPER_N_MELS: usize = 80;
const WHISPER_MAX_FRAMES: usize = 800; // 8.0 seconds at 100 fps
const WHISPER_MAX_SAMPLES: usize = WHISPER_SR * 8; // 128,000 samples

static ORT_ENV: OnceLock<Option<Environment>> = OnceLock::new();
static MEL_FB: OnceLock<Vec<f32>> = OnceLock::new();

/// Resolves the directory containing local Tier-1 audio ONNX models (`silero_vad.onnx`,
/// `smart-turn-v3.2-cpu.onnx`). Checks `SIDELINE_MODELS_DIR`, `<exe_dir>/models`, and
/// `%LOCALAPPDATA%/Sideline/models`.
pub fn resolve_models_dir() -> Option<PathBuf> {
    if let Ok(env_dir) = std::env::var("SIDELINE_MODELS_DIR") {
        let p = PathBuf::from(env_dir);
        if p.is_dir() {
            return Some(p);
        }
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        let beside = dir.join("models");
        if beside.is_dir() {
            return Some(beside);
        }
    }
    #[cfg(windows)]
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        let p = PathBuf::from(local).join("sideline").join("models");
        if p.is_dir() {
            return Some(p);
        }
    }
    None
}

/// Returns the canonical Tier-1/Tier-2 models directory path (even if not yet created).
pub fn default_models_dir() -> PathBuf {
    if let Some(existing) = resolve_models_dir() {
        return existing;
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA")
        && !local.trim().is_empty()
    {
        return PathBuf::from(local).join("sideline").join("models");
    }
    crate::config::VisualConfig::default_path()
        .parent()
        .map(|p| p.join("models"))
        .unwrap_or_else(|| PathBuf::from("models"))
}

/// Initializes the shared `onnxruntime` dynamic library once (zero binary bloat!).
pub fn ort_environment() -> Option<&'static Environment> {
    ORT_ENV
        .get_or_init(|| {
            let mut candidates: Vec<PathBuf> = Vec::new();
            if let Ok(p) = std::env::var("ORT_DYLIB_PATH") {
                candidates.push(PathBuf::from(p));
            }
            #[cfg(windows)]
            let lib_name = "onnxruntime.dll";
            #[cfg(not(windows))]
            let lib_name = "libonnxruntime.so";

            if let Ok(exe) = std::env::current_exe()
                && let Some(dir) = exe.parent()
            {
                candidates.push(dir.join(lib_name));
                candidates.push(dir.join("models").join(lib_name));
            }
            #[cfg(windows)]
            if let Ok(local) = std::env::var("LOCALAPPDATA") {
                candidates.push(PathBuf::from(&local).join("sideline").join(lib_name));
                candidates.push(PathBuf::from(&local).join("Sideline").join(lib_name));
            }

            for cand in candidates {
                if cand.is_file()
                    && let Ok(builder) = ort::init_from(&cand)
                    && let Ok(env) = builder.with_name("sideline").build()
                {
                    eprintln!("[sideline-audio] ONNX Runtime loaded from {}", cand.display());
                    return Some(env);
                }
            }
            None
        })
        .as_ref()
}

/// Neural Voice Activity Detector wrapping `silero_vad.onnx` (MIT, 512-sample / 32 ms frames).
pub struct SileroVadOnnx {
    session: Session,
    state: Vec<f32>,   // [2, 1, 128]
    context: [f32; 64],
}

impl SileroVadOnnx {
    pub fn load_default() -> Option<Self> {
        let dir = resolve_models_dir()?;
        Self::load_from(&dir.join("silero_vad.onnx"))
    }

    pub fn load_from(path: &Path) -> Option<Self> {
        if !path.is_file() {
            return None;
        }
        let env = ort_environment()?;
        let session = Session::builder(env)
            .ok()?
            .with_intra_threads(1)
            .ok()?
            .commit_from_file(path)
            .ok()?;
        eprintln!("[sideline-audio] Silero VAD ONNX active ({})", path.display());
        Some(Self {
            session,
            state: vec![0.0f32; 2 * 128],
            context: [0.0f32; 64],
        })
    }

    pub fn reset(&mut self) {
        self.state.fill(0.0);
        self.context.fill(0.0);
    }

    /// Evaluates one 512-sample (32 ms at 16 kHz) PCM16 chunk and returns speech probability `[0..1]`.
    pub fn predict_chunk_512(&mut self, chunk_i16: &[i16]) -> Option<f32> {
        if chunk_i16.len() != 512 {
            return None;
        }
        let mut buf = Vec::with_capacity(576);
        buf.extend_from_slice(&self.context);
        for &s in chunk_i16 {
            buf.push(s as f32 / 32768.0);
        }
        self.context.copy_from_slice(&buf[512..576]);

        let in_t = Tensor::from_array(([1usize, 576], buf)).ok()?;
        let st_t = Tensor::from_array(([2usize, 1, 128], self.state.clone())).ok()?;
        let sr_t = Tensor::from_array(([0usize; 0], vec![16_000i64])).ok()?;
        let outputs = self
            .session
            .run(ort::inputs!["input" => in_t, "state" => st_t, "sr" => sr_t])
            .ok()?;
        let (_, prob_slice) = outputs[0].try_extract_tensor::<f32>().ok()?;
        let prob = *prob_slice.first()?;
        if let Ok((_, next_state)) = outputs[1].try_extract_tensor::<f32>()
            && next_state.len() == self.state.len()
        {
            self.state.copy_from_slice(next_state);
        }
        Some(prob.clamp(0.0, 1.0))
    }
}

/// Pipecat Smart Turn v3.2 prosodic end-of-turn detector (`smart-turn-v3.2-cpu.onnx`, BSD-2-Clause).
/// Evaluates the raw waveform (last 8.0 s) in ~12–20 ms CPU to distinguish completed turns
/// from mid-thought hesitations across English, Arabic, and code-switching.
pub struct SmartTurnOnnx {
    session: Session,
}

impl SmartTurnOnnx {
    pub fn load_default() -> Option<Self> {
        let dir = resolve_models_dir()?;
        Self::load_from(&dir.join("smart-turn-v3.2-cpu.onnx"))
    }

    pub fn load_from(path: &Path) -> Option<Self> {
        if !path.is_file() {
            return None;
        }
        let env = ort_environment()?;
        let session = Session::builder(env)
            .ok()?
            .with_intra_threads(2)
            .ok()?
            .commit_from_file(path)
            .ok()?;
        eprintln!("[sideline-audio] Smart Turn v3.2 ONNX active ({})", path.display());
        Some(Self { session })
    }

    /// Returns completion probability `[0.0..1.0]` (`>= threshold` means speaker finished their turn).
    pub fn predict_complete(&mut self, pcm_16k: &[i16]) -> Option<f32> {
        let feats = compute_whisper_log_mel_8s(pcm_16k);
        let in_t = Tensor::from_array(([1usize, WHISPER_N_MELS, WHISPER_MAX_FRAMES], feats)).ok()?;
        let outputs = self
            .session
            .run(ort::inputs!["input_features" => in_t])
            .ok()?;
        let (_, out_slice) = outputs[0].try_extract_tensor::<f32>().ok()?;
        let p = *out_slice.first()?;
        Some(p.clamp(0.0, 1.0))
    }
}

/// Computes exact Whisper 80-mel log-spectrogram `[80, 800]` (row-major `mel * 800 + frame`)
/// for the last 8.0 seconds of 16 kHz PCM16 audio (left zero-padded when shorter, matching
/// Pipecat Smart Turn v3.2 `truncate_audio_to_last_n_seconds` + `WhisperFeatureExtractor`).
pub fn compute_whisper_log_mel_8s(pcm_16k: &[i16]) -> Vec<f32> {
    // 1. Left-pad with zeros to 128,000 samples or keep the trailing 128,000 samples,
    //    normalized to zero-mean / unit-std (`do_normalize=True` in WhisperFeatureExtractor)
    //    Wait: WhisperFeatureExtractor `do_normalize` actually scales raw audio to [-1, 1] only
    //    when unnormalized, and applies `(log_spec + 4.0) / 4.0` after `clamp(max - 8.0)`.
    let mut audio = vec![0.0f32; WHISPER_MAX_SAMPLES];
    if pcm_16k.len() >= WHISPER_MAX_SAMPLES {
        let start = pcm_16k.len() - WHISPER_MAX_SAMPLES;
        for (dst, &s) in audio.iter_mut().zip(&pcm_16k[start..]) {
            *dst = s as f32 / 32768.0;
        }
    } else {
        let pad = WHISPER_MAX_SAMPLES - pcm_16k.len();
        for (dst, &s) in audio[pad..].iter_mut().zip(pcm_16k) {
            *dst = s as f32 / 32768.0;
        }
    }

    // 2. Center-reflect padding (n_fft / 2 = 200 samples on each side, matching PyTorch/Whisper STFT)
    let pad = WHISPER_N_FFT / 2;
    let mut padded = Vec::with_capacity(WHISPER_MAX_SAMPLES + WHISPER_N_FFT);
    for i in (1..=pad).rev() {
        padded.push(audio[i.min(audio.len() - 1)]);
    }
    padded.extend_from_slice(&audio);
    for i in 0..pad {
        let idx = audio.len().saturating_sub(2 + i);
        padded.push(audio[idx]);
    }

    // 3. Periodic Hann window + 400-point real FFT (`201` frequency bins)
    let hann: Vec<f32> = (0..WHISPER_N_FFT)
        .map(|i| 0.5 * (1.0 - (2.0 * PI * i as f32 / WHISPER_N_FFT as f32).cos()))
        .collect();
    let mut planner = RealFftPlanner::<f32>::new();
    let r2c = planner.plan_fft_forward(WHISPER_N_FFT);
    let mut time_buf = vec![0.0f32; WHISPER_N_FFT];
    let mut spec_buf = r2c.make_output_vec();
    let mut scratch = r2c.make_scratch_vec();

    let n_bins = WHISPER_N_FFT / 2 + 1; // 201
    let mel_fb = whisper_slaney_mel_filterbank();
    let mut log_spec = vec![0.0f32; WHISPER_N_MELS * WHISPER_MAX_FRAMES];
    let mut mag_sq = vec![0.0f32; n_bins];
    let mut max_log = f32::NEG_INFINITY;

    for frame in 0..WHISPER_MAX_FRAMES {
        let start = frame * WHISPER_HOP;
        for i in 0..WHISPER_N_FFT {
            time_buf[i] = padded[start + i] * hann[i];
        }
        let _ = r2c.process_with_scratch(&mut time_buf, &mut spec_buf, &mut scratch);
        for b in 0..n_bins {
            let c = spec_buf[b];
            mag_sq[b] = c.re * c.re + c.im * c.im;
        }
        for m in 0..WHISPER_N_MELS {
            let fb_row = &mel_fb[m * n_bins..(m + 1) * n_bins];
            let mut sum = 0.0f32;
            for b in 0..n_bins {
                sum += fb_row[b] * mag_sq[b];
            }
            let lg = sum.max(1e-10).log10();
            if lg > max_log {
                max_log = lg;
            }
            log_spec[m * WHISPER_MAX_FRAMES + frame] = lg;
        }
    }

    // 4. Whisper dynamic-range clamp & normalization: `max(x, max_log - 8.0); (x + 4.0) / 4.0`
    let floor = max_log - 8.0;
    for v in &mut log_spec {
        *v = (v.max(floor) + 4.0) * 0.25;
    }
    log_spec
}

/// Slaney-scale 80-mel triangular filterbank with Slaney area normalization (matches Whisper/librosa).
fn whisper_slaney_mel_filterbank() -> &'static [f32] {
    MEL_FB.get_or_init(|| {
        let n_bins = WHISPER_N_FFT / 2 + 1;
        let hz_to_mel = |hz: f32| -> f32 {
            let f_sp = 200.0 / 3.0;
            let min_log_hz = 1000.0;
            let min_log_mel = min_log_hz / f_sp;
            let logstep = (6.4f32).ln() / 27.0;
            if hz >= min_log_hz {
                min_log_mel + (hz / min_log_hz).ln() / logstep
            } else {
                hz / f_sp
            }
        };
        let mel_to_hz = |mel: f32| -> f32 {
            let f_sp = 200.0 / 3.0;
            let min_log_hz = 1000.0;
            let min_log_mel = min_log_hz / f_sp;
            let logstep = (6.4f32).ln() / 27.0;
            if mel >= min_log_mel {
                min_log_hz * (logstep * (mel - min_log_mel)).exp()
            } else {
                mel * f_sp
            }
        };

        let mel_min = hz_to_mel(0.0);
        let mel_max = hz_to_mel(WHISPER_SR as f32 * 0.5);
        let n_pts = WHISPER_N_MELS + 2;
        let mel_freqs: Vec<f32> = (0..n_pts)
            .map(|i| mel_to_hz(mel_min + (mel_max - mel_min) * (i as f32 / (n_pts - 1) as f32)))
            .collect();
        let fft_freqs: Vec<f32> = (0..n_bins)
            .map(|i| (WHISPER_SR as f32 * 0.5) * (i as f32 / (n_bins - 1) as f32))
            .collect();

        let mut fb = vec![0.0f32; WHISPER_N_MELS * n_bins];
        for m in 0..WHISPER_N_MELS {
            let f_left = mel_freqs[m];
            let f_center = mel_freqs[m + 1];
            let f_right = mel_freqs[m + 2];
            let enorm = 2.0 / (f_right - f_left).max(1e-6);
            for (b, &f) in fft_freqs.iter().enumerate() {
                let lower = (f - f_left) / (f_center - f_left).max(1e-6);
                let upper = (f_right - f) / (f_right - f_center).max(1e-6);
                let w = lower.min(upper).max(0.0) * enorm;
                fb[m * n_bins + b] = w;
            }
        }
        fb
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whisper_mel_spectrogram_has_exact_80x800_shape_and_normalized_range() {
        let pcm: Vec<i16> = (0..16_000)
            .map(|i| ((i as f32 * 2.0 * PI * 440.0 / 16_000.0).sin() * 12_000.0) as i16)
            .collect();
        let mel = compute_whisper_log_mel_8s(&pcm);
        assert_eq!(mel.len(), WHISPER_N_MELS * WHISPER_MAX_FRAMES);
        assert!(mel.iter().all(|v| v.is_finite()));
        let min_v = mel.iter().copied().fold(f32::INFINITY, f32::min);
        let max_v = mel.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        assert!(max_v - min_v <= 2.05, "Whisper dynamic range clamp should keep span <= 2.0, got {:.3}", max_v - min_v);
        assert!(max_v > min_v + 0.5, "440 Hz tone should produce strong spectral contrast");
    }
}
