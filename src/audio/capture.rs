//! Pure-Rust `cpal` audio capture (Windows WASAPI Mic + System Loopback) with
//! real-time linear downsampling to 16 kHz mono PCM16.

#![allow(dead_code)]

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{SampleFormat, Stream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;

/// Downsamples interleaved f32 samples at `in_rate` with `channels` to 16 kHz mono i16.
pub fn resample_to_16k_mono(interleaved: &[f32], channels: usize, in_rate: u32) -> Vec<i16> {
    if interleaved.is_empty() || channels == 0 || in_rate == 0 {
        return Vec::new();
    }
    let frames = interleaved.len() / channels;
    if frames == 0 {
        return Vec::new();
    }
    let out_frames = ((frames as u64 * 16_000) / in_rate as u64).max(1) as usize;
    let mut out = Vec::with_capacity(out_frames);
    let step = frames as f64 / out_frames as f64;
    for i in 0..out_frames {
        let src_pos = (i as f64 * step) as usize;
        let f_idx = src_pos.min(frames - 1);
        let mut mono = 0.0f32;
        for c in 0..channels {
            mono += interleaved[f_idx * channels + c];
        }
        mono /= channels as f32;
        out.push((mono.clamp(-1.0, 1.0) * 32767.0) as i16);
    }
    out
}

pub fn open_mic_stream(tx: Sender<Vec<i16>>, stream_failed: Arc<AtomicBool>) -> Result<Stream, String> {
    let host = cpal::default_host();
    let device = host
        .default_input_device()
        .ok_or_else(|| "no microphone input device found".to_string())?;
    let supported = device
        .default_input_config()
        .map_err(|e| format!("mic default config: {e}"))?;
    build_input_stream(&device, &supported, tx, stream_failed)
}

/// Captures system playback audio via WASAPI loopback (Windows) for Meeting Copilot & Learning Mode!
#[cfg(windows)]
pub fn open_loopback_stream(tx: Sender<Vec<i16>>, stream_failed: Arc<AtomicBool>) -> Result<Stream, String> {
    let host = cpal::default_host();
    let device = host
        .default_output_device()
        .ok_or_else(|| "no audio output device for WASAPI loopback".to_string())?;
    let supported = device
        .default_output_config()
        .map_err(|e| format!("loopback default config: {e}"))?;
    // On Windows WASAPI, building an input stream on an output device automatically enables AUDCLNT_STREAMFLAGS_LOOPBACK!
    build_input_stream(&device, &supported, tx, stream_failed)
}

#[cfg(not(windows))]
pub fn open_loopback_stream(_tx: Sender<Vec<i16>>, _stream_failed: Arc<AtomicBool>) -> Result<Stream, String> {
    Err("system loopback capture is currently implemented on Windows WASAPI".into())
}

/// Checks whether the Windows default console microphone is currently muted at the OS/hardware
/// endpoint level (`IAudioEndpointVolume::GetMute`, `< 0.2 ms`, zero subprocesses).
#[cfg(windows)]
pub fn is_default_mic_muted() -> Option<bool> {
    use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
    use windows::Win32::Media::Audio::{
        eCapture, eConsole, IMMDeviceEnumerator, MMDeviceEnumerator,
    };
    use windows::Win32::System::Com::{
        CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
    };
    unsafe {
        let hr_init = CoInitializeEx(None, COINIT_MULTITHREADED);
        let res = (|| -> Option<bool> {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
            let dev = enumerator.GetDefaultAudioEndpoint(eCapture, eConsole).ok()?;
            let vol: IAudioEndpointVolume = dev.Activate(CLSCTX_ALL, None).ok()?;
            Some(vol.GetMute().ok()?.as_bool())
        })();
        if hr_init.is_ok() {
            CoUninitialize();
        }
        res
    }
}

#[cfg(not(windows))]
pub fn is_default_mic_muted() -> Option<bool> {
    None
}

fn build_input_stream(
    device: &cpal::Device,
    supported: &cpal::SupportedStreamConfig,
    tx: Sender<Vec<i16>>,
    stream_failed: Arc<AtomicBool>,
) -> Result<Stream, String> {
    let channels = supported.channels() as usize;
    let in_rate = supported.sample_rate().0;
    let cfg: cpal::StreamConfig = supported.clone().into();
    let err_flag = Arc::clone(&stream_failed);
    let err_cb = move |e: cpal::StreamError| {
        eprintln!("[sideline-audio] WASAPI stream error (auto-recovering): {e}");
        err_flag.store(true, Ordering::Release);
    };
    let stream = match supported.sample_format() {
        SampleFormat::F32 => device
            .build_input_stream(
                &cfg,
                move |data: &[f32], _| {
                    let pcm = resample_to_16k_mono(data, channels, in_rate);
                    let _ = tx.send(pcm);
                },
                err_cb,
                None,
            )
            .map_err(|e| format!("f32 input stream: {e}"))?,
        SampleFormat::I16 => device
            .build_input_stream(
                &cfg,
                move |data: &[i16], _| {
                    let f: Vec<f32> = data.iter().map(|&s| s as f32 / 32768.0).collect();
                    let pcm = resample_to_16k_mono(&f, channels, in_rate);
                    let _ = tx.send(pcm);
                },
                err_cb,
                None,
            )
            .map_err(|e| format!("i16 input stream: {e}"))?,
        SampleFormat::U16 => device
            .build_input_stream(
                &cfg,
                move |data: &[u16], _| {
                    let f: Vec<f32> = data.iter().map(|&s| (s as f32 / 32768.0) - 1.0).collect();
                    let pcm = resample_to_16k_mono(&f, channels, in_rate);
                    let _ = tx.send(pcm);
                },
                err_cb,
                None,
            )
            .map_err(|e| format!("u16 input stream: {e}"))?,
        other => return Err(format!("unsupported sample format: {other:?}")),
    };
    stream.play().map_err(|e| format!("stream play: {e}"))?;
    Ok(stream)
}
