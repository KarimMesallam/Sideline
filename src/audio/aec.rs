//! Pure-Rust WebRTC AEC3 acoustic echo canceller (`sonora-aec3`, BSD-3-Clause, zero C++ FFI).
//!
//! Operates at 16 kHz mono in 64-sample (4 ms) blocks with causal render-before-capture
//! feeding and idle zero-fill when playback is silent so open-speaker TTS or video audio
//! never self-triggers wake words or barge-in.

#![allow(dead_code)]

use sonora_aec3::block::Block;
use sonora_aec3::block_processor::BlockProcessor;
use sonora_aec3::common::BLOCK_SIZE;
use sonora_aec3::config::EchoCanceller3Config;
use std::collections::VecDeque;

/// 16 kHz mono WebRTC AEC3 wrapper with bounded render ring buffer + idle zero-fill.
pub struct Aec3Processor {
    bp: BlockProcessor,
    render_ring: VecDeque<f32>,
    capture_acc: Vec<f32>,
    render_active_blocks: u32,
}

impl Default for Aec3Processor {
    fn default() -> Self {
        Self::new()
    }
}

impl Aec3Processor {
    pub fn new() -> Self {
        let mut cfg = EchoCanceller3Config::default();
        let _ = cfg.validate();
        let mut bp = BlockProcessor::new(&cfg, 16_000, 1, 1);
        bp.set_capture_output_usage(true);
        // Prime one silent render block so AEC3 activates cleanly on the first capture frame.
        let silent = Block::new(1, 1);
        bp.buffer_render(&silent);
        Self {
            bp,
            render_ring: VecDeque::with_capacity(16_000 / 2),
            capture_acc: Vec::with_capacity(BLOCK_SIZE * 4),
            render_active_blocks: 0,
        }
    }

    /// Feeds far-end speaker / TTS playback samples (16 kHz mono PCM16) into the render reference.
    pub fn feed_render(&mut self, samples: &[i16]) {
        const MAX_RING: usize = 16_000; // cap at 1.0s to prevent stale lag accumulation
        for &s in samples {
            if self.render_ring.len() >= MAX_RING {
                self.render_ring.pop_front();
            }
            self.render_ring.push_back(s as f32);
        }
    }

    /// True if non-silent far-end playback audio was fed recently (within the last ~200 ms).
    pub fn has_recent_render(&self) -> bool {
        self.render_active_blocks > 0
    }

    /// Cancels speaker echo from 16 kHz mono microphone samples in 64-sample (4 ms) blocks.
    /// Any trailing remainder (< 64 samples) is buffered until the next call.
    pub fn process_capture(&mut self, mic_samples: &[i16]) -> Vec<i16> {
        self.capture_acc.extend(mic_samples.iter().map(|&s| s as f32));
        let mut out = Vec::with_capacity(self.capture_acc.len());

        let mut offset = 0usize;
        while offset + BLOCK_SIZE <= self.capture_acc.len() {
            // Causal render-before-capture feed (with idle zero-fill when speaker is quiet)
            let mut render_block = Block::new(1, 1);
            let mut render_energy = 0.0f32;
            if self.render_ring.len() >= BLOCK_SIZE {
                let dst = render_block.view_mut(0, 0);
                for slot in dst.iter_mut() {
                    let v = self.render_ring.pop_front().unwrap_or(0.0);
                    render_energy += v.abs();
                    *slot = v;
                }
            }
            if render_energy > 64.0 * 12.0 {
                self.render_active_blocks = 50; // ~200 ms tail hold
            } else {
                self.render_active_blocks = self.render_active_blocks.saturating_sub(1);
            }
            self.bp.buffer_render(&render_block);

            let mut cap_block = Block::new(1, 1);
            cap_block
                .view_mut(0, 0)
                .copy_from_slice(&self.capture_acc[offset..offset + BLOCK_SIZE]);
            self.bp.process_capture(false, false, None, &mut cap_block);
            self.bp.update_echo_leakage_status(false);

            for &v in cap_block.view(0, 0) {
                out.push(v.round().clamp(i16::MIN as f32, i16::MAX as f32) as i16);
            }
            offset += BLOCK_SIZE;
        }
        if offset > 0 {
            self.capture_acc.drain(0..offset);
        }
        out
    }

    pub fn erle_db(&self) -> f64 {
        self.bp.get_metrics().echo_return_loss_enhancement
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aec3_attenuates_delayed_speaker_echo_in_pure_rust() {
        let mut aec = Aec3Processor::new();
        // Synthesize 2.5 seconds of broadband far-end speaker signal (pseudorandom + harmonics)
        let n = 16_000 * 5 / 2;
        let mut state: u32 = 0x1234_5678;
        let far: Vec<i16> = (0..n)
            .map(|i| {
                state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                let noise = ((state >> 16) as i16) as f32 * 0.25;
                let tone = (i as f32 * 0.08).sin() * 4000.0;
                (noise + tone).clamp(-20000.0, 20000.0) as i16
            })
            .collect();

        // Simulate acoustic echo path: 24 ms delay (384 samples) at 0.55 attenuation
        let delay = 384usize;
        let mut raw_tail_energy = 0.0f64;
        let mut clean_tail_energy = 0.0f64;
        let chunk = 320usize; // 20 ms chunks
        for start in (0..n).step_by(chunk) {
            let end = (start + chunk).min(n);
            let far_chunk = &far[start..end];
            aec.feed_render(far_chunk);

            let mic_chunk: Vec<i16> = (start..end)
                .map(|i| {
                    if i >= delay {
                        (far[i - delay] as f32 * 0.55) as i16
                    } else {
                        0
                    }
                })
                .collect();
            let cleaned = aec.process_capture(&mic_chunk);

            // Measure echo residual in the final 0.8s after adaptive filter converges
            if start >= 16_000 * 17 / 10 {
                for &s in &mic_chunk {
                    raw_tail_energy += (s as f64) * (s as f64);
                }
                for &s in &cleaned {
                    clean_tail_energy += (s as f64) * (s as f64);
                }
            }
        }
        let ratio = clean_tail_energy / raw_tail_energy.max(1.0);
        assert!(
            ratio < 0.25,
            "expected sonora-aec3 to attenuate >= 75% of speaker echo power, residual ratio={ratio:.3}"
        );
    }
}
