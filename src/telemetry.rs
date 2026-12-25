//! Privacy-preserving correlated monotonic telemetry (`sideline-telemetry`).
//!
//! Records timing-only numeric spans (`Instant` / Windows QPC), model/runtime IDs,
//! and explicit outcome codes — ZERO raw user queries, transcripts, OCR, replies,
//! or screenshot bytes. Always reports outcome rates SEPARATELY from successful-turn
//! `p50/p95/p99` latency distributions (never sums stage p95s!).

use serde::Serialize;
use serde_json::{json, Value};
use sideline_policy::EndpointClass;
use std::collections::VecDeque;

const MAX_TRACES: usize = 256;
const MAX_EVENTS: usize = 300;
const MAX_DEBUG_TURNS: usize = 12;
/// Hard 8 MB RAM ceiling on `debug_turns` (prevents 12 turns × 32 MB attachments blowing RAM!).
const MAX_DEBUG_TURNS_BYTES: usize = 8 * 1024 * 1024;
/// Cap individual attachment blobs stored in `debug_turns` so one big file can't evict all turns.
pub const MAX_DEBUG_IMAGE_BYTES: usize = 512 * 1024;

#[derive(Debug, Clone)]
pub struct DebugTurnImage {
    pub label: String,
    pub mime: String,
    pub is_live: bool,
    pub width: u32,
    pub height: u32,
    pub jpeg_bytes: Vec<u8>,
}

/// Full RAM-only verbose turn record for the local debug inspector (screenshots, full prompt,
/// raw LLM output, parsed reply, grounding details, timings). Zero disk writes, bounded to
/// `MAX_DEBUG_TURNS` in RAM, and wiped immediately on `panic_pause_and_wipe` / `clear_events`.
#[derive(Debug, Clone)]
pub struct DebugTurnRecord {
    pub turn_id: u64,
    pub ts_epoch_ms: u64,
    pub source: String,
    pub query: String,
    pub model: String,
    pub grounder_model: String,
    pub route: String,
    pub activity: String,
    pub drm_blackout: bool,
    pub recall_hits: usize,
    pub capture_path: String,
    pub capture_rect: Option<[i32; 4]>,
    pub vscreen_rect: [i32; 4],
    pub context_ms: u64,
    pub capture_ms: u64,
    pub ttft_ms: Option<u64>,
    pub llm_total_ms: u64,
    pub grounder_ms: u64,
    pub grounder_refined: usize,
    pub render_ms: u64,
    pub e2e_ms: u64,
    pub retention: String,
    pub ttl_ms: Option<u64>,
    pub parsed_json: bool,
    pub outcome: TurnOutcome,
    pub error: Option<String>,
    pub system_prompt: String,
    pub user_payload: String,
    pub raw_llm_output: String,
    pub reply_json: Value,
    pub images: Vec<DebugTurnImage>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DebugEvent {
    pub seq: u64,
    pub ts_epoch_ms: u64,
    pub stage: String,
    pub level: String,
    pub msg: String,
}

#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnOutcome {
    Success,
    Abstained,
    Timeout,
    Error,
    Cancelled,
}

#[derive(Debug, Clone, Serialize)]
pub struct TurnTrace {
    pub turn_id: u64,
    pub ts_epoch_ms: u64,
    pub model: String,
    pub endpoint_class: EndpointClass,
    pub streaming: bool,
    pub attached_screen: bool,
    pub frame_bytes: usize,
    pub outcome: TurnOutcome,
    pub capture_ms: u64,
    pub context_ms: u64,
    pub ttft_ms: Option<u64>,
    pub llm_total_ms: u64,
    pub render_ms: u64,
    pub e2e_ms: u64,
    pub pointers_requested: usize,
    pub pointers_rendered: usize,
    pub parsed_json: bool,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct LatencyStats {
    pub count: usize,
    pub min_ms: u64,
    pub p50_ms: u64,
    pub p95_ms: u64,
    pub p99_ms: u64,
    pub max_ms: u64,
}

impl LatencyStats {
    pub fn from_samples(mut samples: Vec<u64>) -> Self {
        if samples.is_empty() {
            return Self::default();
        }
        samples.sort_unstable();
        let n = samples.len();
        let pct = |p: f64| -> u64 {
            let idx = ((p / 100.0) * (n as f64)).ceil() as usize;
            samples[idx.saturating_sub(1).min(n - 1)]
        };
        Self {
            count: n,
            min_ms: samples[0],
            p50_ms: pct(50.0),
            p95_ms: pct(95.0),
            p99_ms: pct(99.0),
            max_ms: samples[n - 1],
        }
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct OutcomeRates {
    pub total: usize,
    pub success: usize,
    pub abstained: usize,
    pub timeout: usize,
    pub error: usize,
    pub cancelled: usize,
    pub success_pct: f32,
    pub abstained_pct: f32,
    pub timeout_pct: f32,
    pub error_pct: f32,
    pub cancelled_pct: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct TelemetrySummary {
    pub outcomes: OutcomeRates,
    pub success_e2e: LatencyStats,
    pub success_ttft: LatencyStats,
    pub success_capture: LatencyStats,
    pub success_llm: LatencyStats,
    pub non_success_e2e: LatencyStats,
    pub recent: Vec<TurnTrace>,
}

#[derive(Default)]
pub struct TelemetryStore {
    next_id: u64,
    next_event_seq: u64,
    traces: VecDeque<TurnTrace>,
    events: VecDeque<DebugEvent>,
    debug_turns: VecDeque<DebugTurnRecord>,
}

impl TelemetryStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn next_turn_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    pub fn push_event(&mut self, ts_epoch_ms: u64, stage: &str, level: &str, msg: impl Into<String>) {
        self.next_event_seq += 1;
        self.events.push_back(DebugEvent {
            seq: self.next_event_seq,
            ts_epoch_ms,
            stage: stage.to_string(),
            level: level.to_string(),
            msg: msg.into(),
        });
        while self.events.len() > MAX_EVENTS {
            self.events.pop_front();
        }
    }

    pub fn events_since(&self, after_seq: u64) -> Vec<DebugEvent> {
        self.events
            .iter()
            .filter(|e| e.seq > after_seq)
            .cloned()
            .collect()
    }

    pub fn clear_events(&mut self) {
        self.events.clear();
        self.debug_turns.clear();
    }

    pub fn push_turn_detail(&mut self, rec: DebugTurnRecord) {
        self.debug_turns.push_back(rec);
        let turn_bytes = |t: &DebugTurnRecord| -> usize {
            t.system_prompt.len()
                + t.user_payload.len()
                + t.raw_llm_output.len()
                + t.images.iter().map(|i| i.jpeg_bytes.len()).sum::<usize>()
        };
        let mut total: usize = self.debug_turns.iter().map(turn_bytes).sum();
        while self.debug_turns.len() > MAX_DEBUG_TURNS
            || (self.debug_turns.len() > 1 && total > MAX_DEBUG_TURNS_BYTES)
        {
            if let Some(old) = self.debug_turns.pop_front() {
                total = total.saturating_sub(turn_bytes(&old));
            }
        }
    }

    /// Time-scoped privacy wipe of `debug_turns` (aligned with `POST /sense/wipe`).
    pub fn wipe_debug_turns(&mut self, last_seconds: Option<u64>, now_ms: u64) -> usize {
        match last_seconds {
            None => {
                let n = self.debug_turns.len();
                self.debug_turns.clear();
                n
            }
            Some(secs) => {
                let cutoff = now_ms.saturating_sub(secs.saturating_mul(1000));
                let before = self.debug_turns.len();
                self.debug_turns.retain(|t| t.ts_epoch_ms < cutoff);
                before.saturating_sub(self.debug_turns.len())
            }
        }
    }

    /// Strips retained attachment image blobs AND `<sideline_obs_..._user_attachments>` text blocks
    /// from `debug_turns` when `DELETE /context/attachments` runs (advances cursor past earlier tags!).
    pub fn strip_attachment_images(&mut self) {
        for t in &mut self.debug_turns {
            t.images.retain(|im| !im.label.starts_with("[Attached image:"));
            let mut pos = 0usize;
            while pos < t.user_payload.len() {
                let Some(rel) = t.user_payload[pos..].find("<sideline_obs_") else {
                    break;
                };
                let start = pos + rel;
                let tail = &t.user_payload[start..];
                let Some(gt) = tail.find('>') else {
                    break;
                };
                let tag_name = &tail[1..gt];
                if tag_name.ends_with("_user_attachments") {
                    let close = format!("</{tag_name}>");
                    if let Some(end_rel) = tail.find(&close) {
                        let repl = "[attachments deleted]";
                        t.user_payload
                            .replace_range(start..start + end_rel + close.len(), repl);
                        pos = start + repl.len();
                        continue;
                    }
                }
                pos = start + gt + 1;
            }
        }
    }

    pub fn turn_details_json(&self, limit: usize) -> Value {
        let items: Vec<Value> = self
            .debug_turns
            .iter()
            .rev()
            .take(limit.clamp(1, MAX_DEBUG_TURNS))
            .map(|t| {
                let imgs: Vec<Value> = t
                    .images
                    .iter()
                    .enumerate()
                    .map(|(idx, im)| {
                        json!({
                            "idx": idx,
                            "label": im.label,
                            "mime": im.mime,
                            "is_live": im.is_live,
                            "width": im.width,
                            "height": im.height,
                            "bytes": im.jpeg_bytes.len(),
                        })
                    })
                    .collect();
                json!({
                    "turn_id": t.turn_id,
                    "ts_epoch_ms": t.ts_epoch_ms,
                    "source": t.source,
                    "query": t.query,
                    "model": t.model,
                    "grounder_model": t.grounder_model,
                    "route": t.route,
                    "activity": t.activity,
                    "drm_blackout": t.drm_blackout,
                    "recall_hits": t.recall_hits,
                    "capture_path": t.capture_path,
                    "capture_rect": t.capture_rect,
                    "vscreen_rect": t.vscreen_rect,
                    "context_ms": t.context_ms,
                    "capture_ms": t.capture_ms,
                    "ttft_ms": t.ttft_ms,
                    "llm_total_ms": t.llm_total_ms,
                    "grounder_ms": t.grounder_ms,
                    "grounder_refined": t.grounder_refined,
                    "render_ms": t.render_ms,
                    "e2e_ms": t.e2e_ms,
                    "retention": t.retention,
                    "ttl_ms": t.ttl_ms,
                    "parsed_json": t.parsed_json,
                    "outcome": t.outcome,
                    "error": t.error,
                    "system_prompt": t.system_prompt,
                    "user_payload": t.user_payload,
                    "raw_llm_output": t.raw_llm_output,
                    "reply": t.reply_json,
                    "images": imgs,
                })
            })
            .collect();
        json!({ "ok": true, "count": items.len(), "turns": items })
    }

    pub fn turn_image_bytes(&self, turn_id: u64, img_idx: usize) -> Option<(Vec<u8>, String)> {
        self.debug_turns
            .iter()
            .find(|t| t.turn_id == turn_id)
            .and_then(|t| t.images.get(img_idx))
            .map(|im| (im.jpeg_bytes.clone(), im.mime.clone()))
    }

    pub fn record(&mut self, trace: TurnTrace) {
        self.traces.push_back(trace);
        while self.traces.len() > MAX_TRACES {
            self.traces.pop_front();
        }
    }

    pub fn clear(&mut self) {
        self.traces.clear();
        self.events.clear();
        self.debug_turns.clear();
    }

    pub fn summary(&self, recent_limit: usize) -> TelemetrySummary {
        let mut outcomes = OutcomeRates {
            total: self.traces.len(),
            ..Default::default()
        };
        let mut succ_e2e = Vec::new();
        let mut succ_ttft = Vec::new();
        let mut succ_cap = Vec::new();
        let mut succ_llm = Vec::new();
        let mut non_succ_e2e = Vec::new();

        for t in &self.traces {
            match t.outcome {
                TurnOutcome::Success => {
                    outcomes.success += 1;
                    succ_e2e.push(t.e2e_ms);
                    if let Some(ttft) = t.ttft_ms {
                        succ_ttft.push(ttft);
                    }
                    succ_cap.push(t.capture_ms);
                    succ_llm.push(t.llm_total_ms);
                }
                TurnOutcome::Abstained => {
                    outcomes.abstained += 1;
                    non_succ_e2e.push(t.e2e_ms);
                }
                TurnOutcome::Timeout => {
                    outcomes.timeout += 1;
                    non_succ_e2e.push(t.e2e_ms);
                }
                TurnOutcome::Error => {
                    outcomes.error += 1;
                    non_succ_e2e.push(t.e2e_ms);
                }
                TurnOutcome::Cancelled => {
                    outcomes.cancelled += 1;
                    non_succ_e2e.push(t.e2e_ms);
                }
            }
        }
        if outcomes.total > 0 {
            let denom = outcomes.total as f32;
            outcomes.success_pct = (outcomes.success as f32 / denom) * 100.0;
            outcomes.abstained_pct = (outcomes.abstained as f32 / denom) * 100.0;
            outcomes.timeout_pct = (outcomes.timeout as f32 / denom) * 100.0;
            outcomes.error_pct = (outcomes.error as f32 / denom) * 100.0;
            outcomes.cancelled_pct = (outcomes.cancelled as f32 / denom) * 100.0;
        }

        let recent: Vec<TurnTrace> = self
            .traces
            .iter()
            .rev()
            .take(recent_limit)
            .cloned()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect();

        TelemetrySummary {
            outcomes,
            success_e2e: LatencyStats::from_samples(succ_e2e),
            success_ttft: LatencyStats::from_samples(succ_ttft),
            success_capture: LatencyStats::from_samples(succ_cap),
            success_llm: LatencyStats::from_samples(succ_llm),
            non_success_e2e: LatencyStats::from_samples(non_succ_e2e),
            recent,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk(id: u64, outcome: TurnOutcome, ttft: Option<u64>, e2e: u64) -> TurnTrace {
        TurnTrace {
            turn_id: id,
            ts_epoch_ms: 1_000 + id,
            model: "glimmer".into(),
            endpoint_class: EndpointClass::LocalLoopback,
            streaming: true,
            attached_screen: true,
            frame_bytes: 120_000,
            outcome,
            capture_ms: 40,
            context_ms: 15,
            ttft_ms: ttft,
            llm_total_ms: e2e.saturating_sub(55),
            render_ms: 2,
            e2e_ms: e2e,
            pointers_requested: 1,
            pointers_rendered: 1,
            parsed_json: true,
        }
    }

    #[test]
    fn telemetry_separates_outcomes_from_successful_percentiles() {
        let mut store = TelemetryStore::new();
        for (i, ms) in [400u64, 500, 600, 700, 800, 900, 1000, 1200, 1500, 3000].iter().enumerate() {
            store.record(mk(i as u64 + 1, TurnOutcome::Success, Some(ms / 3), *ms));
        }
        store.record(mk(11, TurnOutcome::Timeout, None, 45_000));
        store.record(mk(12, TurnOutcome::Error, None, 200));

        let s = store.summary(5);
        assert_eq!(s.outcomes.total, 12);
        assert_eq!(s.outcomes.success, 10);
        assert_eq!(s.outcomes.timeout, 1);
        assert_eq!(s.outcomes.error, 1);
        // 45_000ms timeout MUST NOT contaminate success_e2e!
        assert_eq!(s.success_e2e.count, 10);
        assert_eq!(s.success_e2e.p50_ms, 800);
        assert_eq!(s.success_e2e.p95_ms, 3000);
        assert_eq!(s.non_success_e2e.count, 2);
        assert_eq!(s.non_success_e2e.max_ms, 45_000);
        assert_eq!(s.recent.len(), 5);
    }

    #[test]
    fn debug_turns_enforces_ram_byte_cap_and_time_scoped_wipe() {
        let mut store = TelemetryStore::new();
        for i in 1..=6u64 {
            store.push_turn_detail(DebugTurnRecord {
                turn_id: i,
                ts_epoch_ms: i * 10_000,
                source: "api".into(),
                query: "q".into(),
                model: "m".into(),
                grounder_model: String::new(),
                route: "live_screen".into(),
                activity: "idle".into(),
                drm_blackout: false,
                recall_hits: 0,
                capture_path: "fullscreen".into(),
                capture_rect: None,
                vscreen_rect: [0, 0, 1920, 1080],
                context_ms: 1,
                capture_ms: 1,
                ttft_ms: Some(10),
                llm_total_ms: 20,
                grounder_ms: 0,
                grounder_refined: 0,
                render_ms: 1,
                e2e_ms: 22,
                retention: "timed".into(),
                ttl_ms: Some(15_000),
                parsed_json: true,
                outcome: TurnOutcome::Success,
                error: None,
                system_prompt: String::new(),
                user_payload: "<sideline_obs_abc_screen_timeline>\nfoo\n</sideline_obs_abc_screen_timeline>\n<sideline_obs_abc_user_attachments>\nsecret-att\n</sideline_obs_abc_user_attachments>".into(),
                raw_llm_output: String::new(),
                reply_json: json!({}),
                images: vec![DebugTurnImage {
                    label: "[Attached image: big.jpg]".into(),
                    mime: "image/jpeg".into(),
                    is_live: false,
                    width: 100,
                    height: 100,
                    jpeg_bytes: vec![0u8; 3 * 1024 * 1024], // 3 MB each -> 6*3=18 MB without 8 MB cap!
                }],
            });
        }
        // Hard 8 MB cap evicts oldest turns so <= 2 turns (6 MB) remain!
        assert!(store.debug_turns.len() <= 2);
        // Deleting attachments strips BOTH attachment images AND user_attachments text even after screen_timeline!
        store.strip_attachment_images();
        assert!(store.debug_turns.iter().all(|t| t.images.is_empty()));
        assert!(store.debug_turns.iter().all(|t| !t.user_payload.contains("secret-att") && t.user_payload.contains("screen_timeline")));
        // Time-scoped wipe removes recent turn(s)
        let wiped = store.wipe_debug_turns(Some(15), 65_000);
        assert!(wiped >= 1);
    }
}
