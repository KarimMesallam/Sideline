//! Platform-agnostic scene state machine, semantic `/point` resolver, reading-speed
//! streaming reveal, focal placement locking, and global overlap self-correction.

use crate::config::{parse_hotkey, ConfigPatch, VisualConfig};
use crate::layout::{
    clamp_rect, clip_target_to_scrollport, compute_leader_points, intersect_area,
    is_target_occluded, resolve_card_overlaps_with_obstacles, solve_bubble_stack_origin_sticky,
    solve_callout_placement, solve_focal_placement, solve_near_cursor_placement, Placement, Rect,
    ScrollEdgePin,
};
use crate::platform::{Platform, WindowInfo};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

pub const DEFAULT_TIMED_TTL_MS: u64 = 15_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum Retention {
    /// Auto-fades after `ttl_ms` (measured after streaming finishes) and clears on next request.
    Timed,
    /// Stays visible with no timer until the next request replaces it or explicit clear/dismiss.
    #[default]
    UntilNext,
    /// Stays visible across subsequent requests with no timer; removed only by explicit dismissal/ack.
    UntilDismissed,
}

impl Retention {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Timed => "timed",
            Self::UntilNext => "until_next",
            Self::UntilDismissed => "until_dismissed",
        }
    }
}

pub fn parse_retention(raw: &str) -> Result<Retention, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "timed" | "auto" | "ephemeral" => Ok(Retention::Timed),
        "until_next" | "next" | "replace" => Ok(Retention::UntilNext),
        "until_dismissed" | "pinned" | "sticky" | "ack" => Ok(Retention::UntilDismissed),
        other => Err(format!(
            "invalid retention '{other}' (expected 'timed', 'until_next', or 'until_dismissed')"
        )),
    }
}

pub fn resolve_explicit_retention(
    retention: Option<&str>,
    ttl_ms: Option<u64>,
) -> Result<(Retention, Option<u64>), String> {
    match retention.map(str::trim).filter(|s| !s.is_empty()) {
        Some(raw) => {
            let r = parse_retention(raw)?;
            let eff_ttl = match r {
                Retention::Timed => Some(ttl_ms.filter(|&ms| ms > 0).unwrap_or(DEFAULT_TIMED_TTL_MS)),
                Retention::UntilNext | Retention::UntilDismissed => None,
            };
            Ok((r, eff_ttl))
        }
        None => {
            if let Some(ms) = ttl_ms.filter(|&ms| ms > 0) {
                Ok((Retention::Timed, Some(ms)))
            } else {
                Ok((Retention::UntilNext, None))
            }
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PointRequest {
    pub id: Option<String>,
    pub kind: Option<String>,
    pub hwnd: Option<i64>,
    pub window: Option<String>,
    pub target_rect: Option<[i32; 4]>,
    pub focal_point: Option<[i32; 2]>,
    pub rel_point: Option<[f32; 2]>,
    pub rel_rect: Option<[f32; 4]>,
    pub anchor: Option<String>,
    pub target_style: Option<String>, // "auto" | "beacon" | "ring" | "underline" | "none"
    pub obstacles: Option<Vec<[i32; 4]>>,
    pub clip_rect: Option<[i32; 4]>,
    #[serde(default)]
    pub uia_anchor_id: Option<u64>,
    pub title: Option<String>,
    pub text: Option<String>,
    pub style: Option<String>,
    pub prefer: Option<String>,
    pub stream_cps: Option<f32>,
    pub pulse: Option<bool>,
    pub ttl_ms: Option<u64>,
    pub retention: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct SayRequest {
    pub thread: Option<String>,
    pub title: Option<String>,
    pub text: Option<String>,
    pub messages: Option<Vec<String>>,
    pub style: Option<String>,
    pub position: Option<String>,
    pub pause_ms: Option<u64>,
    pub width: Option<i32>,
    pub stream_cps: Option<f32>,
    pub ttl_ms: Option<u64>,
    pub retention: Option<String>,
    #[serde(default)]
    pub cursor_xy: Option<[i32; 2]>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PatchRequest {
    pub append: Option<String>,
    pub text: Option<String>,
    pub title: Option<String>,
    pub style: Option<String>,
    pub ttl_ms: Option<u64>,
    pub retention: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct AckRequest {
    pub id: Option<String>,
    pub thread: Option<String>,
    #[serde(default)]
    pub pinned_only: bool,
}

#[derive(Debug, Clone)]
pub struct Annotation {
    pub id: String,
    pub kind: String,         // "callout" | "highlight" | "note" | "bubble"
    pub thread: Option<String>,
    pub target_style: String, // "auto" | "beacon" | "ring" | "underline" | "none"
    pub hwnd: Option<i64>,
    pub rel_target: Rect,
    pub rel_obstacles: Vec<Rect>,
    pub clip_rect_rel: Option<Rect>,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub uia_anchor_id: Option<u64>,
    pub scroll_pin: ScrollEdgePin,
    pub rigid_snap: bool,
    pub last_win_origin: Option<(i32, i32)>,
    pub title: String,
    pub text: String,
    pub style: String, // "info" | "action" | "warn" | "danger"
    pub prefer: String,
    pub fixed_width: Option<i32>,
    pub stream_cps: Option<f32>,
    pub pulse: bool,
    pub appear_at: Instant,
    pub stream_started_at: Instant,
    pub revealed_base: usize,
    pub retention: Retention,
    pub expires_at: Option<Instant>,
    pub anim_card: Option<[f64; 4]>,
    pub anim_target: Option<[f64; 4]>,
    pub locked_focal: Option<((i32, i32), Placement)>,
}

#[derive(Debug, Clone)]
#[cfg_attr(not(windows), allow(dead_code))]
pub struct SolvedItem {
    pub ann_id: String,
    pub kind: String,
    pub thread: Option<String>,
    pub target_style: String,
    pub mode: &'static str,
    pub hwnd: Option<i64>,
    pub title: String,
    pub text: String,
    pub style: String,
    pub pulse: bool,
    pub appear_at: Instant,
    pub retention: Retention,
    pub expires_at: Option<Instant>,
    pub window_rect: Rect,
    pub target_rect: Rect,
    pub placement: Option<Placement>,
    pub anim_card: Option<[f64; 4]>,
    pub anim_target: Option<[f64; 4]>,
    pub visible: bool,
    pub occluded: bool,
    pub minimized: bool,
    pub revealed_chars: usize,
    pub effective_font_size: f32,
    pub centered: bool,
    pub scroll_pin: &'static str,
    pub pin_badge: Option<&'static str>,
}

#[derive(Debug, Serialize)]
pub struct DebugSceneItem {
    pub id: String,
    pub kind: String,
    pub thread: Option<String>,
    pub target_style: String,
    pub mode: &'static str,
    pub hwnd: Option<i64>,
    pub title: String,
    pub text: String,
    pub revealed_chars: usize,
    pub effective_font_size: f32,
    pub centered: bool,
    pub style: String,
    pub retention: Retention,
    pub expires_in_ms: Option<u64>,
    pub window_rect: [i32; 4],
    pub target_rect: [i32; 4],
    pub visible: bool,
    pub occluded: bool,
    pub minimized: bool,
    pub side: Option<String>,
    pub card_rect: Option<[i32; 4]>,
    pub arrow_from: Option<[i32; 2]>,
    pub arrow_to: Option<[i32; 2]>,
    pub scroll_pin: &'static str,
    pub pin_badge: Option<&'static str>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct StatusRequest {
    pub state: Option<String>, // "idle" | "listening" | "thinking" | "speaking" | "paused"
    pub mode: Option<String>,  // "ambient" | "meeting" | "copilot" | "tutor" | "watch" | custom
    pub text: Option<String>,  // optional partial transcript / short status label
    pub level: Option<f32>,    // 0.0..1.0 audio level for live waveform bars
}

#[derive(Debug, Clone, Serialize)]
pub struct StatusPill {
    pub state: String,
    pub mode: String,
    pub text: String,
    pub level: f32,
}

impl Default for StatusPill {
    fn default() -> Self {
        Self {
            state: "idle".into(),
            mode: "ambient".into(),
            text: String::new(),
            level: 0.0,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct HotkeyStatus {
    pub shortcut: String,
    pub registered: bool,
    pub conflict: bool,
    pub warning: Option<String>,
}

impl HotkeyStatus {
    pub fn pending(shortcut: &str) -> Self {
        Self {
            shortcut: shortcut.to_string(),
            registered: false,
            conflict: false,
            warning: None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ThreadAnchor {
    pub origin_x: i32,
    pub origin_y: i32,
    pub width: i32,
    pub explicit_width: Option<i32>,
    pub position: String,
}

pub struct OverlayState {
    pub cfg: VisualConfig,
    pub cfg_path: PathBuf,
    pub annotations: Vec<Annotation>, // preserves insertion order deterministically
    pub threads: HashMap<String, ThreadAnchor>,
    pub last_bubble_zone: Option<&'static str>,
    pub solved: Vec<SolvedItem>,
    pub status: StatusPill,
    pub quick_ask_hotkey_status: HotkeyStatus,
    pub hotkey_dirty: bool,
    pub hotkey_gen: u64,
    pub self_hwnd: i64,
    next_id: u64,
}

impl OverlayState {
    pub fn new(cfg_path: PathBuf) -> Self {
        let cfg = VisualConfig::load_from(&cfg_path);
        let hk_status = HotkeyStatus::pending(&cfg.quick_ask_hotkey);
        Self {
            cfg,
            cfg_path,
            annotations: Vec::new(),
            threads: HashMap::new(),
            last_bubble_zone: None,
            solved: Vec::new(),
            status: StatusPill::default(),
            quick_ask_hotkey_status: hk_status,
            hotkey_dirty: false,
            hotkey_gen: 0,
            self_hwnd: 0,
            next_id: 1,
        }
    }

    pub fn update_status(&mut self, req: StatusRequest) -> StatusPill {
        if let Some(s) = req.state {
            self.status.state = match s.trim().to_ascii_lowercase().as_str() {
                "listening" | "thinking" | "speaking" | "paused" => s.trim().to_ascii_lowercase(),
                _ => "idle".into(),
            };
        }
        if let Some(m) = req.mode {
            let clean = m.trim().to_string();
            if !clean.is_empty() {
                self.status.mode = clean;
            }
        }
        if let Some(t) = req.text {
            self.status.text = t;
        }
        if let Some(lv) = req.level {
            self.status.level = lv.clamp(0.0, 1.0);
        }
        if self.status.state == "idle" {
            self.status.text.clear();
            self.status.level = 0.0;
        }
        self.status.clone()
    }

    pub fn update_config(&mut self, patch: &ConfigPatch) -> Result<VisualConfig, String> {
        if let Some(ref raw_hk) = patch.quick_ask_hotkey {
            parse_hotkey(raw_hk)?;
            self.hotkey_dirty = true;
        }
        self.cfg.apply_patch(patch);
        if patch.persist.unwrap_or(false) {
            self.cfg
                .save_to(&self.cfg_path)
                .map_err(|e| format!("failed to persist config: {e}"))?;
        }
        Ok(self.cfg.clone())
    }

    pub fn revealed_len(&self, ann: &Annotation, now: Instant) -> usize {
        if now < ann.appear_at {
            return 0;
        }
        let total = ann.text.chars().count();
        let cps = ann.stream_cps.unwrap_or(self.cfg.stream_cps);
        if cps <= 0.0 || total == 0 {
            return total;
        }
        let elapsed = now.saturating_duration_since(ann.stream_started_at).as_secs_f32();
        (ann.revealed_base + (elapsed * cps) as usize).min(total)
    }

    /// Screen-aware baseline font size: preserves full user font size on 1440p+ monitors,
    /// gently scales down on smaller laptops/screens so cards never overwhelm the display.
    pub fn screen_adapted_font(&self, work_area: Rect) -> f32 {
        let scale = (work_area.h as f32 / 1280.0).clamp(0.68, 1.0);
        (self.cfg.font_size * scale).clamp(12.0, 72.0)
    }

    /// Equal symmetrical padding around card text (matches renderer 1:1).
    pub fn card_pad(font_size: f32) -> i32 {
        (font_size * 0.92).round().clamp(16.0, 44.0) as i32
    }

    /// Compact minimum card width: lets very short reply bubbles like `"4."` stay crisp and
    /// compact while keeping titled callouts/notes legible.
    pub fn compact_min_width(kind: &str, title: &str, font_size: f32) -> i32 {
        if kind == "bubble" && title.is_empty() {
            (font_size * 3.4).round().clamp(64.0, 140.0) as i32
        } else {
            (font_size * 6.5).round().clamp(140.0, 260.0) as i32
        }
    }

    /// Center ONLY very short, single-line, title-less reply bubbles (e.g., `"4."`, `"Yes."`,
    /// `"Done!"`, `"42 ms"`). All sentences and multiline prose stay left-aligned.
    pub fn should_center_bubble(
        kind: &str,
        title: &str,
        text: &str,
        body_w: i32,
        body_h: i32,
        font_size: f32,
    ) -> bool {
        let trimmed = text.trim();
        if kind != "bubble" || !title.is_empty() || trimmed.is_empty() || trimmed.contains('\n') {
            return false;
        }
        let single_line = body_h <= (font_size * 1.9).ceil() as i32;
        let char_count = trimmed.chars().count();
        single_line && char_count <= 12 && body_w <= (font_size * 7.5).ceil() as i32
    }

    fn screen_cap_width(work_area: Rect) -> i32 {
        let max_fit = (work_area.w - 40).max(160);
        ((work_area.w as f32 * 0.62) as i32).min(max_fit).clamp(160, 1400)
    }

    fn measure_body_inner(
        &self,
        text: &str,
        font_size: f32,
        inner_w: i32,
        plat: &dyn Platform,
    ) -> (i32, i32) {
        let clean = text.trim_end_matches(['\n', '\r']);
        if clean.is_empty() {
            return (
                (font_size * 1.5).ceil() as i32,
                (font_size * 1.32).ceil() as i32,
            );
        }
        if let Some((mw, mh)) =
            plat.measure_text(&self.cfg.font_family, font_size, false, clean, inner_w as f32)
        {
            // Match DirectWrite DrawText wrapping width 1:1 (only +2px subpixel rounding) so
            // measured line count == rendered line count with zero phantom extra blank lines!
            return ((mw.ceil() as i32 + 2).min(inner_w), mh.ceil() as i32);
        }
        // Calibrated Unicode-aware fallback (with emergency mid-word break for unbroken tokens).
        let base_char_w = (font_size * 0.50).max(6.0);
        let line_h = (font_size * 1.32).ceil() as i32;
        let max_px = inner_w.max(40) as f32;
        let char_px = |ch: char| -> f32 {
            let cp = ch as u32;
            if cp >= 0x2E80 {
                // CJK ideographs, Hangul, Kana, and Emoji occupy ~1.8x Latin advance width.
                base_char_w * 1.8
            } else if matches!(ch, 'i' | 'l' | 'I' | '.' | ',' | ':' | ';' | '!' | '|' | '\'' | ' ') {
                base_char_w * 0.55
            } else {
                base_char_w
            }
        };
        let space_px = base_char_w * 0.55;
        let mut lines = 0usize;
        let mut longest_px = 0.0f32;
        for para in text.split('\n') {
            if para.trim().is_empty() {
                lines += 1;
                continue;
            }
            let mut cur_px = 0.0f32;
            for word in para.split_whitespace() {
                let w_px: f32 = word.chars().map(&char_px).sum();
                if cur_px == 0.0 {
                    if w_px <= max_px {
                        cur_px = w_px;
                    } else {
                        // Emergency break for long unbroken tokens (URLs, hashes, unspaced CJK)
                        let mut seg_px = 0.0f32;
                        for ch in word.chars() {
                            let cp = char_px(ch);
                            if seg_px > 0.0 && seg_px + cp > max_px {
                                lines += 1;
                                longest_px = longest_px.max(seg_px);
                                seg_px = cp;
                            } else {
                                seg_px += cp;
                            }
                        }
                        cur_px = seg_px;
                    }
                } else if cur_px + space_px + w_px <= max_px {
                    cur_px += space_px + w_px;
                } else {
                    lines += 1;
                    longest_px = longest_px.max(cur_px);
                    if w_px <= max_px {
                        cur_px = w_px;
                    } else {
                        let mut seg_px = 0.0f32;
                        for ch in word.chars() {
                            let cp = char_px(ch);
                            if seg_px > 0.0 && seg_px + cp > max_px {
                                lines += 1;
                                longest_px = longest_px.max(seg_px);
                                seg_px = cp;
                            } else {
                                seg_px += cp;
                            }
                        }
                        cur_px = seg_px;
                    }
                }
            }
            lines += 1;
            longest_px = longest_px.max(cur_px);
        }
        ((longest_px.ceil() as i32 + 4).min(inner_w), lines as i32 * line_h)
    }

    /// Measure card dimensions at an exact `font_size` with equal padding on all 4 sides.
    /// Uses OS-native DirectWrite layout metrics on Windows so line breaks & padding match 1:1.
    #[allow(clippy::too_many_arguments)]
    pub fn measure_card_at(
        &self,
        title: &str,
        text: &str,
        kind: &str,
        fixed_width: Option<i32>,
        font_size: f32,
        work_area: Rect,
        plat: &dyn Platform,
    ) -> (i32, i32) {
        let (w, h, _) =
            self.measure_card_detail(title, text, kind, fixed_width, font_size, work_area, plat);
        (w, h)
    }

    #[allow(clippy::too_many_arguments)]
    fn measure_card_detail(
        &self,
        title: &str,
        text: &str,
        kind: &str,
        fixed_width: Option<i32>,
        font_size: f32,
        work_area: Rect,
        plat: &dyn Platform,
    ) -> (i32, i32, bool) {
        let screen_cap_w = Self::screen_cap_width(work_area);
        let min_w = Self::compact_min_width(kind, title, font_size).min(screen_cap_w);
        let base_max_w = if let Some(fw) = fixed_width {
            fw.clamp(min_w.min(64), screen_cap_w)
        } else if kind == "note" || kind == "bubble" {
            (self.cfg.max_card_width + 40).min(screen_cap_w).max(min_w)
        } else {
            self.cfg.max_card_width.min(screen_cap_w).max(min_w)
        };

        let pad = Self::card_pad(font_size);
        let inner_w = (base_max_w - pad * 2).max(32);

        let (body_w, body_h) = self.measure_body_inner(text, font_size, inner_w, plat);

        let (title_w, title_h) = if title.is_empty() {
            (0, 0)
        } else {
            let t_sz = (font_size * 0.62).clamp(11.0, 28.0);
            let up = title.to_uppercase();
            let base_th = (t_sz * 1.35).ceil() as i32;
            if let Some((tw, th)) =
                plat.measure_text(&self.cfg.font_family, t_sz, true, &up, inner_w as f32)
            {
                ((tw.ceil() as i32 + 4).min(inner_w), (th.ceil() as i32).max(base_th) + 8)
            } else {
                let tw = (up.chars().count() as f32 * (t_sz * 0.60 + 0.6)).ceil() as i32;
                ((tw + 4).min(inner_w), base_th + 8)
            }
        };

        let w = fixed_width
            .map(|fw| fw.clamp(min_w.min(64), screen_cap_w))
            .unwrap_or_else(|| (body_w.max(title_w) + pad * 2).clamp(min_w, base_max_w));
        let min_h = pad * 2 + (font_size * 1.30).ceil() as i32;
        let max_h = (work_area.h - 40).max(min_h);
        let h = (title_h + body_h + pad * 2).clamp(min_h, max_h);
        let centered = Self::should_center_bubble(kind, title, text, body_w, body_h, font_size);
        (w, h, centered)
    }

    /// Adapt font size & card dimensions so a card or bubble stack fits cleanly inside the
    /// screen's non-obstruction budget (<=52% monitor height) with O(1) math (<0.05 ms).
    pub fn fit_card_to_screen(
        &self,
        title: &str,
        text: &str,
        kind: &str,
        fixed_width: Option<i32>,
        work_area: Rect,
        plat: &dyn Platform,
    ) -> (f32, (i32, i32)) {
        let mut sz = self.screen_adapted_font(work_area);
        let max_h = ((work_area.h as f32) * 0.52) as i32;
        for _ in 0..8 {
            let dim = self.measure_card_at(title, text, kind, fixed_width, sz, work_area, plat);
            if dim.1 <= max_h || sz <= 13.0 {
                return (sz, dim);
            }
            sz = (sz * 0.88).max(13.0);
        }
        let dim = self.measure_card_at(title, text, kind, fixed_width, sz, work_area, plat);
        (sz, dim)
    }

    pub fn say(&mut self, req: SayRequest, plat: &dyn Platform) -> Result<Value, String> {
        let mut msgs: Vec<String> = Vec::new();
        if let Some(list) = req.messages {
            for m in list {
                let t = m.trim().to_string();
                if !t.is_empty() {
                    msgs.push(t);
                }
            }
        }
        if let Some(single) = req.text {
            let t = single.trim().to_string();
            if !t.is_empty() {
                msgs.push(t);
            }
        }
        if msgs.is_empty() {
            return Err("say requires non-empty `text` or `messages`".into());
        }

        let thread = req
            .thread
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| "reply".into());
        let style = req.style.unwrap_or_else(|| "info".into());
        let position = req.position.unwrap_or_else(|| "auto".into());
        let pause_ms = req.pause_ms.unwrap_or(520);
        let cps = req.stream_cps.unwrap_or(self.cfg.stream_cps);
        let now = Instant::now();

        let existing_in_thread: Vec<&Annotation> = self
            .annotations
            .iter()
            .filter(|a| a.thread.as_deref() == Some(thread.as_str()))
            .collect();
        let is_new_thread = existing_in_thread.is_empty();

        // Size bubble thread snugly to its rendered content (uniform width across multi-bubble stacks,
        // compact for ultra-short single answers like "4.", capped cleanly at max_card_width).
        let vs = plat.virtual_screen_rect();
        let wa = plat.monitor_work_area(vs);
        let eff_sz = self.screen_adapted_font(wa);
        let screen_cap_w = Self::screen_cap_width(wa);
        let title_first = req.title.unwrap_or_default();
        let max_bubble_w = (self.cfg.max_card_width + 40).min(screen_cap_w).max(64);
        let stack_width = if let Some(w) = req.width {
            w.clamp(64, screen_cap_w.max(64))
        } else if let Some(anchor) = self.threads.get(&thread) {
            let mut max_w = anchor.width.min(max_bubble_w);
            for m in &msgs {
                max_w = max_w.max(self.measure_card_at("", m, "bubble", None, eff_sz, wa, plat).0);
            }
            let min_bw = Self::compact_min_width("bubble", "", eff_sz).min(max_bubble_w);
            max_w.clamp(min_bw, max_bubble_w)
        } else {
            let min_bw = Self::compact_min_width("bubble", &title_first, eff_sz).min(max_bubble_w);
            let mut max_w = min_bw;
            for (i, m) in msgs.iter().enumerate() {
                let t = if i == 0 { title_first.as_str() } else { "" };
                max_w = max_w.max(self.measure_card_at(t, m, "bubble", None, eff_sz, wa, plat).0);
            }
            max_w.clamp(min_bw, max_bubble_w)
        };

        // Pick & lock quiet screen zone on brand-new thread
        if is_new_thread || !self.threads.contains_key(&thread) {
            let mut est_h = 0i32;
            for (i, m) in msgs.iter().enumerate() {
                let t = if i == 0 { title_first.as_str() } else { "" };
                est_h += self.measure_card_at(t, m, "bubble", Some(stack_width), eff_sz, wa, plat).1 + 12;
            }
            let busy = plat.sample_visual_busy_grid(wa);
            let existing_cards: Vec<Rect> = self
                .solved
                .iter()
                .filter(|s| s.visible && self.annotations.iter().any(|a| a.id == s.ann_id))
                .filter_map(|s| s.placement.as_ref().map(|p| p.card_rect))
                .collect();
            let (origin, resolved_zone) = if position == "near_cursor" || req.cursor_xy.is_some() {
                let cxy = req.cursor_xy.unwrap_or([wa.cx(), wa.cy()]);
                let cwa = plat.monitor_work_area(Rect::new(cxy[0], cxy[1], 1, 1));
                solve_near_cursor_placement(
                    cxy,
                    (stack_width, est_h.max(80)),
                    cwa,
                    &existing_cards,
                    busy.as_ref(),
                    self.last_bubble_zone,
                )
            } else {
                // Probe candidate corners using a canonical reference footprint (not tiny 1-token streaming width)
                // plus sticky home-zone hysteresis so bubbles never jump across the monitor mid-reply!
                let probe_size = if position == "auto" {
                    (self.cfg.max_card_width.clamp(300, 480), est_h.clamp(120, 220))
                } else {
                    (stack_width, est_h.max(80))
                };
                let (probe_origin, z) = solve_bubble_stack_origin_sticky(
                    probe_size,
                    wa,
                    &existing_cards,
                    busy.as_ref(),
                    &position,
                    self.last_bubble_zone,
                );
                let orig = if position == "auto" {
                    solve_bubble_stack_origin_sticky(
                        (stack_width, est_h.max(80)),
                        wa,
                        &existing_cards,
                        None,
                        z,
                        None,
                    )
                    .0
                } else {
                    probe_origin
                };
                (orig, z)
            };
            if !resolved_zone.starts_with("cursor_") {
                self.last_bubble_zone = Some(resolved_zone);
            }
            self.threads.insert(
                thread.clone(),
                ThreadAnchor {
                    origin_x: origin.x,
                    origin_y: origin.y,
                    width: stack_width,
                    explicit_width: req.width,
                    position: resolved_zone.to_string(),
                },
            );
        }

        // Schedule paced entrance right after the previous bubble finishes reading-speed stream + pause_ms
        let mut next_appear = now;
        if let Some(last) = existing_in_thread.last() {
            let last_cps = last.stream_cps.unwrap_or(self.cfg.stream_cps);
            let stream_ms = if last_cps > 0.0 {
                ((last.text.chars().count() as f32 / last_cps) * 1000.0) as u64
            } else {
                0
            };
            let last_done = last.appear_at + Duration::from_millis(stream_ms + pause_ms);
            if last_done > next_appear {
                next_appear = last_done;
            }
        }

        let (retention, eff_ttl_ms) =
            resolve_explicit_retention(req.retention.as_deref(), req.ttl_ms)?;

        let mut created_ids = Vec::with_capacity(msgs.len());
        for (i, msg) in msgs.into_iter().enumerate() {
            let id = format!("say-{}-{}", thread, self.next_id);
            self.next_id += 1;
            let appear = next_appear;
            let stream_ms = if cps > 0.0 {
                ((msg.chars().count() as f32 / cps) * 1000.0) as u64
            } else {
                0
            };
            let expires_at = eff_ttl_ms.map(|ms| appear + Duration::from_millis(stream_ms + ms));
            let title = if is_new_thread && i == 0 {
                title_first.clone()
            } else {
                String::new()
            };

            self.annotations.push(Annotation {
                id: id.clone(),
                kind: "bubble".into(),
                thread: Some(thread.clone()),
                target_style: "none".into(),
                hwnd: None,
                rel_target: Rect::new(0, 0, 0, 0),
                rel_obstacles: Vec::new(),
                clip_rect_rel: None,
                uia_anchor_id: None,
                scroll_pin: ScrollEdgePin::None,
                rigid_snap: false,
                last_win_origin: None,
                title,
                text: msg,
                style: style.clone(),
                prefer: "auto".into(),
                fixed_width: Some(stack_width),
                stream_cps: req.stream_cps,
                pulse: false,
                appear_at: appear,
                stream_started_at: appear,
                revealed_base: 0,
                retention,
                expires_at,
                anim_card: None,
                anim_target: None,
                locked_focal: None,
            });
            created_ids.push(id);
            next_appear = appear + Duration::from_millis(stream_ms + pause_ms);
        }

        Ok(json!({
            "ok": true,
            "thread": thread,
            "ids": created_ids,
            "width": stack_width,
            "retention": retention.as_str(),
            "ttl_ms": eff_ttl_ms,
        }))
    }

    /// Sets the exact ground-truth target rect (from Tier-1 UIA `BuildUpdatedCache`) with
    /// zero cumulative drift and smooth glide (no arrow detachment and no teleport jitter!).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn set_tracked_target_abs(
        &mut self,
        ann_id: &str,
        abs_rect: Rect,
        win_origin: (i32, i32),
    ) -> bool {
        let Some(ann) = self.annotations.iter_mut().find(|a| a.id == ann_id) else {
            return false;
        };
        // CRITICAL: For focal beacon pointers (initially 20x20 around target center), preserve
        // the compact beacon rect centered at `(abs_rect.cx(), abs_rect.cy())` instead of
        // replacing it with a 480x49 UIA control box — otherwise `compute_leader_points` aims
        // the arrow at the outer box edge (240px away from the dot!) and breaks/hides the arrow!
        let keep_beacon = ann.target_style == "beacon"
            || (ann.rel_target.w <= 28 && ann.rel_target.h <= 28);
        let new_rel = if keep_beacon {
            let bw = ann.rel_target.w.clamp(12, 24);
            let bh = ann.rel_target.h.clamp(12, 24);
            Rect::new(
                abs_rect.cx().saturating_sub(win_origin.0).saturating_sub(bw / 2),
                abs_rect.cy().saturating_sub(win_origin.1).saturating_sub(bh / 2),
                bw,
                bh,
            )
        } else {
            Rect::new(
                abs_rect.x.saturating_sub(win_origin.0),
                abs_rect.y.saturating_sub(win_origin.1),
                abs_rect.w.max(1),
                abs_rect.h.max(1),
            )
        };
        let dx = new_rel.cx() - ann.rel_target.cx();
        let dy = new_rel.cy() - ann.rel_target.cy();
        if dx.abs() < 2 && dy.abs() < 2 && (new_rel.w - ann.rel_target.w).abs() < 4 {
            return false;
        }
        ann.rel_target = new_rel;
        if let Some((_, ref mut pl)) = ann.locked_focal {
            pl.card_rect.x = pl.card_rect.x.saturating_add(dx);
            pl.card_rect.y = pl.card_rect.y.saturating_add(dy);
            pl.arrow_from[0] = pl.arrow_from[0].saturating_add(dx);
            pl.arrow_from[1] = pl.arrow_from[1].saturating_add(dy);
            pl.arrow_to[0] = pl.arrow_to[0].saturating_add(dx);
            pl.arrow_to[1] = pl.arrow_to[1].saturating_add(dy);
        }
        // Do NOT set `rigid_snap = true` here: Chromium batches UIA BoundingRectangle updates
        // during GPU-composited wheel scroll, so letting `anim_target` + `anim_card` smoothly
        // glide (~40 ms critically damped) eliminates harsh teleport jumps!
        true
    }

    /// Applies a live content-scroll delta `(dx, dy)` (from Tier-3 FFT/ZNCC tracker) to a tracked
    /// pointer annotation, translating its locked card placement smoothly (no side-flipping jitter!)
    /// with immediate 0%-lag repositioning and 4-way edge pinning.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn apply_scroll_delta(&mut self, ann_id: &str, dx: i32, dy: i32) -> bool {
        if dx == 0 && dy == 0 {
            return false;
        }
        let Some(ann) = self.annotations.iter_mut().find(|a| a.id == ann_id) else {
            return false;
        };
        ann.rel_target.x = ann.rel_target.x.saturating_add(dx);
        ann.rel_target.y = ann.rel_target.y.saturating_add(dy);
        if let Some((_, ref mut pl)) = ann.locked_focal {
            pl.card_rect.x = pl.card_rect.x.saturating_add(dx);
            pl.card_rect.y = pl.card_rect.y.saturating_add(dy);
            pl.arrow_from[0] = pl.arrow_from[0].saturating_add(dx);
            pl.arrow_from[1] = pl.arrow_from[1].saturating_add(dy);
            pl.arrow_to[0] = pl.arrow_to[0].saturating_add(dx);
            pl.arrow_to[1] = pl.arrow_to[1].saturating_add(dy);
        }
        ann.rigid_snap = true;
        true
    }

    pub fn remove_thread(&mut self, thread: &str) -> Value {
        let before = self.annotations.len();
        self.annotations
            .retain(|a| a.thread.as_deref() != Some(thread));
        self.threads.remove(thread);
        json!({ "ok": true, "removed": before - self.annotations.len(), "thread": thread })
    }

    pub fn upsert(&mut self, req: PointRequest, plat: &dyn Platform) -> Result<Value, String> {
        let kind = req.kind.unwrap_or_else(|| "callout".into());
        if !matches!(kind.as_str(), "callout" | "highlight" | "note") {
            return Err(format!("invalid kind: {kind}"));
        }
        let id = match req.id {
            Some(s) if !s.trim().is_empty() => s,
            _ => {
                let s = format!("ann-{}", self.next_id);
                self.next_id += 1;
                s
            }
        };

        // Resolve window handle from explicit `hwnd` OR semantic `window` ("active" or title substring)
        let mut resolved_hwnd = req.hwnd.filter(|&h| h != 0);
        if resolved_hwnd.is_none()
            && let Some(ref wspec) = req.window {
                let wtrim = wspec.trim();
                if wtrim.eq_ignore_ascii_case("active") || wtrim.eq_ignore_ascii_case("foreground") {
                    resolved_hwnd = plat.foreground_window().filter(|&h| h != self.self_hwnd && h != 0);
                    if resolved_hwnd.is_none() {
                        return Err("no active foreground window found".into());
                    }
                } else if !wtrim.is_empty() {
                    let needle = wtrim.to_lowercase();
                    let wins = plat.list_visible_windows(self.self_hwnd);
                    resolved_hwnd = wins
                        .into_iter()
                        .find(|w| w.title.to_lowercase().contains(&needle))
                        .map(|w| w.hwnd);
                    if resolved_hwnd.is_none() {
                        return Err(format!("no visible window matching '{wtrim}'"));
                    }
                }
            }

        let now = Instant::now();
        let (rel_target, rel_obstacles, win_rect_out) = if let Some(hwnd) = resolved_hwnd {
            let winfo = plat.window_info(hwnd);
            if !winfo.exists {
                return Err(format!("window hwnd={hwnd} does not exist"));
            }
            let wr = winfo.rect;
            let abs_target = if let Some(tr) = req.target_rect {
                Rect::from_arr(tr)
            } else if let Some(rr) = req.rel_rect {
                rel_rect_in_bounds(wr, rr)
            } else if let Some(rp) = req.rel_point {
                rel_point_in_bounds(wr, rp)
            } else if let Some(fp) = req.focal_point {
                Rect::new(fp[0] - 10, fp[1] - 10, 20, 20)
            } else {
                anchor_rect_in_window(wr, req.anchor.as_deref().unwrap_or("center"))
            };
            let rel_t = Rect::new(abs_target.x - wr.x, abs_target.y - wr.y, abs_target.w, abs_target.h);
            let rel_obs: Vec<Rect> = match req.obstacles {
                Some(list) if !list.is_empty() => list
                    .into_iter()
                    .map(|o| Rect::new(o[0] - wr.x, o[1] - wr.y, o[2], o[3]))
                    .collect(),
                None if req.window.is_some() => {
                    vec![Rect::new(12, 12, (wr.w - 24).max(10), (wr.h - 24).max(10))]
                }
                _ => Vec::new(),
            };
            (rel_t, rel_obs, Some(wr.to_arr()))
        } else {
            let vs = plat.virtual_screen_rect();
            let wa = plat.monitor_work_area(vs);
            // Screen-normalized [0..1] coords come from full-screen DXGI captures (which include the taskbar),
            // so map them into full `vs` rather than taskbar-cropped `wa` (prevents 0..48px upward drift!).
            let abs_target = if let Some(tr) = req.target_rect {
                Rect::from_arr(tr)
            } else if let Some(rr) = req.rel_rect {
                rel_rect_in_bounds(vs, rr)
            } else if let Some(rp) = req.rel_point {
                rel_point_in_bounds(vs, rp)
            } else if let Some(fp) = req.focal_point {
                Rect::new(fp[0] - 10, fp[1] - 10, 20, 20)
            } else {
                Rect::new(wa.cx() - 10, wa.cy() - 10, 20, 20)
            };
            let rel_obs = req
                .obstacles
                .unwrap_or_default()
                .into_iter()
                .map(Rect::from_arr)
                .collect();
            (abs_target, rel_obs, None)
        };

        let target_style = req.target_style.unwrap_or_else(|| "auto".into());
        let prefer = req.prefer.unwrap_or_else(|| {
            if kind == "note" && resolved_hwnd.is_some() {
                "margin".into()
            } else {
                "auto".into()
            }
        });
        let (retention, eff_ttl_ms) =
            resolve_explicit_retention(req.retention.as_deref(), req.ttl_ms)?;
        let text = req.text.unwrap_or_default();
        let cps = req.stream_cps.unwrap_or(self.cfg.stream_cps);
        let stream_ms = if cps > 0.0 {
            ((text.chars().count() as f32 / cps) * 1000.0) as u64
        } else {
            0
        };
        let expires_at = eff_ttl_ms.map(|ms| now + Duration::from_millis(stream_ms + ms));

        let clip_rect_rel = req.clip_rect.map(|c| {
            let cr = Rect::from_arr(c);
            if let Some(wr) = win_rect_out {
                Rect::new(cr.x - wr[0], cr.y - wr[1], cr.w, cr.h)
            } else {
                cr
            }
        });

        let ann = Annotation {
            id: id.clone(),
            kind,
            thread: None,
            target_style,
            hwnd: resolved_hwnd,
            rel_target,
            rel_obstacles,
            clip_rect_rel,
            uia_anchor_id: req.uia_anchor_id,
            scroll_pin: ScrollEdgePin::None,
            rigid_snap: false,
            last_win_origin: win_rect_out.map(|w| (w[0], w[1])),
            title: req.title.unwrap_or_default(),
            text,
            style: req.style.unwrap_or_else(|| "info".into()),
            prefer,
            fixed_width: None,
            stream_cps: req.stream_cps,
            pulse: req.pulse.unwrap_or(true),
            appear_at: now,
            stream_started_at: now,
            revealed_base: 0,
            retention,
            expires_at,
            anim_card: None,
            anim_target: None,
            locked_focal: None,
        };

        if let Some(pos) = self.annotations.iter().position(|a| a.id == id) {
            self.annotations[pos] = ann;
        } else {
            self.annotations.push(ann);
        }

        Ok(json!({
            "ok": true,
            "id": id,
            "mode": if resolved_hwnd.is_some() { "window" } else { "focal" },
            "hwnd": resolved_hwnd,
            "window_rect": win_rect_out,
            "retention": retention.as_str(),
            "ttl_ms": eff_ttl_ms,
        }))
    }

    pub fn patch(&mut self, id: &str, req: PatchRequest) -> Result<Value, String> {
        let now = Instant::now();
        let idx = self
            .annotations
            .iter()
            .position(|a| a.id == id)
            .ok_or_else(|| format!("annotation not found: {id}"))?;
        let parsed_ret = match req.retention.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            Some(raw) => Some(parse_retention(raw)?),
            None => None,
        };
        let cur_rev = self.revealed_len(&self.annotations[idx], now);
        let ann = &mut self.annotations[idx];
        if let Some(chunk) = req.append
            && !chunk.is_empty() {
                ann.revealed_base = cur_rev;
                ann.stream_started_at = now;
                ann.text.push_str(&chunk);
            }
        if let Some(full) = req.text {
            // Preserve live reading-speed reveal cursor when SSE appends monotonically!
            let monotonic_grow = !ann.text.is_empty() && full.starts_with(&ann.text);
            ann.text = full;
            if monotonic_grow {
                ann.revealed_base = cur_rev;
                ann.stream_started_at = now;
            } else {
                ann.revealed_base = 0;
                ann.stream_started_at = now;
            }
            if ann.kind == "bubble" {
                ann.fixed_width = None;
            }
        }
        if let Some(t) = req.title {
            ann.title = t;
        }
        if let Some(s) = req.style {
            ann.style = s;
        }
        let cps = ann.stream_cps.unwrap_or(self.cfg.stream_cps);
        let rem_chars = ann.text.chars().count().saturating_sub(ann.revealed_base);
        let rem_stream_ms = if cps > 0.0 {
            ((rem_chars as f32 / cps) * 1000.0) as u64
        } else {
            0
        };
        if let Some(r) = parsed_ret {
            ann.retention = r;
            ann.expires_at = match r {
                Retention::Timed => {
                    let ms = req.ttl_ms.filter(|&m| m > 0).unwrap_or(DEFAULT_TIMED_TTL_MS);
                    Some(now + Duration::from_millis(rem_stream_ms + ms))
                }
                Retention::UntilNext | Retention::UntilDismissed => None,
            };
        } else if let Some(ms) = req.ttl_ms {
            if ms > 0 {
                ann.retention = Retention::Timed;
                ann.expires_at = Some(now + Duration::from_millis(rem_stream_ms + ms));
            } else {
                ann.expires_at = None;
                if ann.retention == Retention::Timed {
                    ann.retention = Retention::UntilNext;
                }
            }
        }
        Ok(json!({
            "ok": true,
            "id": id,
            "text_len": ann.text.chars().count(),
            "retention": ann.retention.as_str(),
        }))
    }

    fn prune_unused_threads(&mut self) {
        self.threads
            .retain(|tk, _| self.annotations.iter().any(|a| a.thread.as_deref() == Some(tk.as_str())));
    }

    pub fn remove(&mut self, id: &str) -> Value {
        let before = self.annotations.len();
        self.annotations.retain(|a| a.id != id);
        self.prune_unused_threads();
        json!({ "ok": true, "removed": self.annotations.len() < before })
    }

    /// Replaces transient (`timed` and `until_next`) items when a new request arrives,
    /// while preserving `until_dismissed` items until explicit dismissal or acknowledgment.
    pub fn clear_for_next_request(&mut self) -> Value {
        let before = self.annotations.len();
        self.annotations
            .retain(|a| a.retention == Retention::UntilDismissed);
        self.solved
            .retain(|s| self.annotations.iter().any(|a| a.id == s.ann_id));
        self.prune_unused_threads();
        let removed = before - self.annotations.len();
        json!({
            "ok": true,
            "removed": removed,
            "kept_until_dismissed": self.annotations.len(),
        })
    }

    /// Explicitly dismisses/acknowledges an item by `id`, a `thread`, all `until_dismissed`
    /// items (`pinned_only: true`), or all active items (default).
    pub fn acknowledge(&mut self, req: &AckRequest) -> Value {
        let before = self.annotations.len();
        if let Some(id) = req.id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            self.annotations.retain(|a| a.id != id);
        } else if let Some(th) = req.thread.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            self.annotations.retain(|a| a.thread.as_deref() != Some(th));
        } else if req.pinned_only {
            self.annotations
                .retain(|a| a.retention != Retention::UntilDismissed);
        } else {
            self.annotations.clear();
            self.threads.clear();
            self.solved.clear();
        }
        self.solved
            .retain(|s| self.annotations.iter().any(|a| a.id == s.ann_id));
        self.prune_unused_threads();
        let dismissed = before - self.annotations.len();
        json!({
            "ok": true,
            "dismissed": dismissed,
            "remaining": self.annotations.len(),
        })
    }

    pub fn clear(&mut self) -> Value {
        let n = self.annotations.len();
        self.annotations.clear();
        self.threads.clear();
        self.solved.clear();
        json!({ "ok": true, "cleared": n })
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn has_active_animations(&self, now: Instant) -> bool {
        // Keep 60Hz animation alive when the status pill is actively listening/thinking/speaking!
        if matches!(self.status.state.as_str(), "listening" | "thinking" | "speaking") {
            return true;
        }
        // Keep 60Hz animation timer alive while any staggered bubble is waiting to appear!
        if self.annotations.iter().any(|a| now < a.appear_at) {
            return true;
        }
        for s in &self.solved {
            if !s.visible {
                continue;
            }
            let age_ms = now.saturating_duration_since(s.appear_at).as_millis() as u32;
            let max_anim = (self.cfg.entrance_ms + 80).max(if s.pulse && self.cfg.pulse_enabled { 920 } else { 300 });
            if age_ms < max_anim {
                return true;
            }
            if s.revealed_chars < s.text.chars().count() {
                return true;
            }
            if let Some(exp) = s.expires_at
                && exp.saturating_duration_since(now).as_millis() < 350 {
                    return true;
                }
            if let (Some(pl), Some(anim)) = (&s.placement, s.anim_card) {
                let cr = pl.card_rect.to_arr();
                if (0..4).any(|i| (anim[i] - cr[i] as f64).abs() > 0.6) {
                    return true;
                }
            }
            if let Some(anim_t) = s.anim_target {
                let tr = s.target_rect.to_arr();
                if (0..4).any(|i| (anim_t[i] - tr[i] as f64).abs() > 0.6) {
                    return true;
                }
            }
        }
        false
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn step_animations(&mut self, now: Instant) -> bool {
        let mut need_recompute = false;
        // Detect any staggered bubble whose appear_at just crossed `now` -> trigger recompute!
        for ann in &self.annotations {
            if now >= ann.appear_at && !self.solved.iter().any(|s| s.ann_id == ann.id && s.visible) && ann.kind == "bubble" {
                need_recompute = true;
            }
        }
        for s in &mut self.solved {
            if let Some(ann) = self.annotations.iter_mut().find(|a| a.id == s.ann_id) {
                let total = ann.text.chars().count();
                let cps = ann.stream_cps.unwrap_or(self.cfg.stream_cps);
                s.revealed_chars = if now < ann.appear_at {
                    0
                } else if cps <= 0.0 || total == 0 {
                    total
                } else {
                    let elapsed = now.saturating_duration_since(ann.stream_started_at).as_secs_f32();
                    (ann.revealed_base + (elapsed * cps) as usize).min(total)
                };
                if let Some(pl) = &s.placement {
                    let cr = pl.card_rect.to_arr();
                    let anim = ann.anim_card.get_or_insert([cr[0] as f64, cr[1] as f64, cr[2] as f64, cr[3] as f64]);
                    for i in 0..2 {
                        anim[i] += (cr[i] as f64 - anim[i]) * 0.34;
                    }
                    anim[2] = cr[2] as f64;
                    anim[3] = cr[3] as f64;
                    s.anim_card = Some(*anim);
                }
                let tr = s.target_rect.to_arr();
                let anim_t = ann.anim_target.get_or_insert([tr[0] as f64, tr[1] as f64, tr[2] as f64, tr[3] as f64]);
                for i in 0..2 {
                    anim_t[i] += (tr[i] as f64 - anim_t[i]) * 0.34;
                }
                anim_t[2] = tr[2] as f64;
                anim_t[3] = tr[3] as f64;
                s.anim_target = Some(*anim_t);
            }
        }
        need_recompute
    }

    pub fn recompute_scene(&mut self, plat: &dyn Platform) {
        let now = Instant::now();
        let mut dead_ids: Vec<String> = Vec::new();
        let mut placed_cards: Vec<Rect> = Vec::new();
        let mut solved: Vec<SolvedItem> = Vec::new();

        let mut win_cache: HashMap<i64, WindowInfo> = HashMap::new();
        let mut occ_cache: HashMap<i64, Vec<Rect>> = HashMap::new();
        let mut desktop_wins: Option<Vec<Rect>> = None;

        // Pre-collect ALL live pointer target keep-out boxes (minimum 64x36 halo around beacon
        // plus any exact UIA/OCR control bounding boxes in `rel_obstacles`) so NO sibling card
        // or reply bubble ever lands on top of another pointer's input field!
        let mut all_target_zones: Vec<Rect> = Vec::new();
        for ann in &self.annotations {
            if ann.kind == "bubble" {
                continue;
            }
            if let Some(exp) = ann.expires_at
                && now >= exp
            {
                continue;
            }
            if let Some(h) = ann.hwnd {
                let wi = win_cache.entry(h).or_insert_with(|| plat.window_info(h));
                if wi.exists && wi.visible && !wi.minimized && wi.rect.w > 0 && wi.rect.h > 0 {
                    let tr = Rect::new(
                        wi.rect.x.saturating_add(ann.rel_target.x),
                        wi.rect.y.saturating_add(ann.rel_target.y),
                        ann.rel_target.w.max(1),
                        ann.rel_target.h.max(1),
                    );
                    all_target_zones.push(Rect::new(
                        tr.cx() - tr.w.max(64) / 2,
                        tr.cy() - tr.h.max(36) / 2,
                        tr.w.max(64),
                        tr.h.max(36),
                    ));
                    for o in &ann.rel_obstacles {
                        if o.w <= 720 && o.h <= 220 {
                            all_target_zones.push(Rect::new(wi.rect.x + o.x, wi.rect.y + o.y, o.w, o.h));
                        }
                    }
                }
            } else {
                let tr = ann.rel_target;
                all_target_zones.push(Rect::new(
                    tr.cx() - tr.w.max(64) / 2,
                    tr.cy() - tr.h.max(36) / 2,
                    tr.w.max(64),
                    tr.h.max(36),
                ));
                for &o in &ann.rel_obstacles {
                    if o.w <= 720 && o.h <= 220 {
                        all_target_zones.push(o);
                    }
                }
            }
        }

        let gutter = self.cfg.gutter;
        let self_hwnd = self.self_hwnd;
        let bubble_gap = 12i32;

        // Pre-pass: compute adaptive font size, matched width & collision-free top_y for every bubble thread!
        let vs_default = plat.virtual_screen_rect();
        let wa_default = plat.monitor_work_area(vs_default);
        let mut thread_plan: HashMap<String, (i32, i32, i32, f32, String)> = HashMap::new(); // (x, next_y, width, eff_font, pos)
        {
            let mut by_thread: HashMap<String, Vec<usize>> = HashMap::new();
            for (idx, ann) in self.annotations.iter().enumerate() {
                if ann.kind == "bubble" && now >= ann.appear_at {
                    if let Some(exp) = ann.expires_at
                        && now >= exp {
                            continue;
                        }
                    let tk = ann.thread.clone().unwrap_or_else(|| "reply".into());
                    by_thread.entry(tk).or_default().push(idx);
                }
            }
            for (tk, idxs) in by_thread {
                let anchor = self.threads.get(&tk).cloned().unwrap_or(ThreadAnchor {
                    origin_x: wa_default.right() - 28 - self.cfg.max_card_width,
                    origin_y: wa_default.y + 60,
                    width: self.cfg.max_card_width,
                    explicit_width: None,
                    position: "auto".into(),
                });
                let screen_cap_w = Self::screen_cap_width(wa_default).max(64);
                let max_bubble_w = (self.cfg.max_card_width + 40).min(screen_cap_w).max(64);
                let max_stack_h = ((wa_default.h as f32) * 0.78) as i32;

                // Adapt font size & live content-fitted width so the stack responds immediately to
                // settings, stays compact for short replies ("4."), and fits cleanly within display bounds.
                let mut eff_sz = self.screen_adapted_font(wa_default);
                let mut width = anchor.explicit_width.unwrap_or(anchor.width).clamp(64, screen_cap_w);
                let mut total_h = 0i32;
                for _ in 0..8 {
                    if anchor.explicit_width.is_none() {
                        let mut dyn_w = 0i32;
                        for &ai in &idxs {
                            let a = &self.annotations[ai];
                            dyn_w = dyn_w.max(
                                self.measure_card_at(&a.title, &a.text, "bubble", None, eff_sz, wa_default, plat).0,
                            );
                        }
                        let floor_w = Self::compact_min_width(
                            "bubble",
                            idxs.first().map(|&i| self.annotations[i].title.as_str()).unwrap_or(""),
                            eff_sz,
                        );
                        width = dyn_w.clamp(floor_w.min(max_bubble_w), max_bubble_w);
                    }
                    total_h = 0;
                    for (k, &ai) in idxs.iter().enumerate() {
                        let a = &self.annotations[ai];
                        total_h += self
                            .measure_card_at(&a.title, &a.text, "bubble", Some(width), eff_sz, wa_default, plat)
                            .1;
                        if k + 1 < idxs.len() {
                            total_h += bubble_gap;
                        }
                    }
                    if total_h <= max_stack_h || eff_sz <= 13.0 {
                        break;
                    }
                    eff_sz = (eff_sz * 0.88).max(13.0);
                }

                // Preserve right-edge alignment when right-side stacks grow wider, and shift whole stack
                // upward cleanly if it would touch the bottom edge (prevents piling!).
                let raw_x = if anchor.position.ends_with("right") || anchor.origin_x > wa_default.cx() {
                    wa_default.right() - 28 - width
                } else {
                    anchor.origin_x
                };
                let x = raw_x.clamp(wa_default.x + 20, (wa_default.right() - 20 - width).max(wa_default.x + 20));
                let top_y = anchor
                    .origin_y
                    .min(wa_default.bottom() - 20 - total_h)
                    .max(wa_default.y + 20);
                thread_plan.insert(tk, (x, top_y, width, eff_sz, anchor.position));
            }
        }

        for idx in 0..self.annotations.len() {
            if let Some(exp) = self.annotations[idx].expires_at
                && now >= exp {
                    dead_ids.push(self.annotations[idx].id.clone());
                    continue;
                }

            let rev = self.revealed_len(&self.annotations[idx], now);
            let is_bubble = self.annotations[idx].kind == "bubble";

            // --- Arrow-less floating bubble / multi-bubble thread stack ---
            if is_bubble {
                let ready = now >= self.annotations[idx].appear_at;
                let th_key = self.annotations[idx].thread.clone().unwrap_or_else(|| "reply".into());
                let (bx, by, bw, eff_sz, pos_label) = thread_plan
                    .get(&th_key)
                    .cloned()
                    .unwrap_or((wa_default.right() - 28 - self.cfg.max_card_width, wa_default.y + 60, self.cfg.max_card_width, self.screen_adapted_font(wa_default), "auto".into()));
                let (_, bh, centered) = self.measure_card_detail(
                    &self.annotations[idx].title,
                    &self.annotations[idx].text,
                    "bubble",
                    Some(bw),
                    eff_sz,
                    wa_default,
                    plat,
                );
                let ann = &mut self.annotations[idx];
                let rect = Rect::new(bx, by, bw, bh);
                if ready {
                    if let Some(tp) = thread_plan.get_mut(&th_key) {
                        tp.1 = rect.bottom() + bubble_gap;
                    }
                    placed_cards.push(rect);
                }
                let pl = Placement {
                    card_rect: rect,
                    side: format!("bubble_{pos_label}"),
                    arrow_from: [0, 0],
                    arrow_to: [0, 0],
                    uses_leader: false,
                };
                solved.push(SolvedItem {
                    ann_id: ann.id.clone(),
                    kind: ann.kind.clone(),
                    thread: ann.thread.clone(),
                    target_style: "none".into(),
                    mode: "bubble",
                    hwnd: None,
                    title: ann.title.clone(),
                    text: ann.text.clone(),
                    style: ann.style.clone(),
                    pulse: false,
                    appear_at: ann.appear_at,
                    retention: ann.retention,
                    expires_at: ann.expires_at,
                    window_rect: wa_default,
                    target_rect: rect,
                    placement: if ready { Some(pl) } else { None },
                    anim_card: ann.anim_card,
                    anim_target: ann.anim_target,
                    visible: ready,
                    occluded: false,
                    minimized: false,
                    revealed_chars: rev,
                    effective_font_size: eff_sz,
                    centered,
                    scroll_pin: "",
                    pin_badge: None,
                });
                continue;
            }

            let (target_wa, preview_pin) = if let Some(h) = self.annotations[idx].hwnd {
                let wi = win_cache.entry(h).or_insert_with(|| plat.window_info(h));
                let wr = wi.rect;
                let pin = if let Some(cr_rel) = self.annotations[idx].clip_rect_rel {
                    let raw_t = Rect::new(
                        wr.x.saturating_add(self.annotations[idx].rel_target.x),
                        wr.y.saturating_add(self.annotations[idx].rel_target.y),
                        self.annotations[idx].rel_target.w.max(1),
                        self.annotations[idx].rel_target.h.max(1),
                    );
                    let clip_abs = Rect::new(
                        wr.x.saturating_add(cr_rel.x),
                        wr.y.saturating_add(cr_rel.y),
                        cr_rel.w,
                        cr_rel.h,
                    );
                    clip_target_to_scrollport(raw_t, clip_abs).1
                } else {
                    ScrollEdgePin::None
                };
                (plat.monitor_work_area(wr), pin)
            } else {
                let pin = if let Some(clip) = self.annotations[idx].clip_rect_rel {
                    clip_target_to_scrollport(self.annotations[idx].rel_target, clip).1
                } else {
                    ScrollEdgePin::None
                };
                (plat.monitor_work_area(self.annotations[idx].rel_target), pin)
            };
            // Measure card using the effective rendered title (including "↑ Scrolled out of view" badge!)
            // so out-of-view cards grow cleanly and NEVER clip their body text!
            let eff_measure_title = preview_pin
                .badge_text()
                .unwrap_or(self.annotations[idx].title.as_str());
            let (eff_sz, card_size) = self.fit_card_to_screen(
                eff_measure_title,
                &self.annotations[idx].text,
                &self.annotations[idx].kind,
                self.annotations[idx].fixed_width,
                target_wa,
                plat,
            );
            let ann = &mut self.annotations[idx];

            if ann.hwnd.is_none() {
                // --- Windowless focal-point mode (locked once placed so our own card never causes bounce!) ---
                let (target_rect, scroll_pin) = if let Some(clip) = ann.clip_rect_rel {
                    clip_target_to_scrollport(ann.rel_target, clip)
                } else {
                    (ann.rel_target, ScrollEdgePin::None)
                };
                ann.scroll_pin = scroll_pin;
                let work_area = plat.monitor_work_area(target_rect);
                let mut placement: Option<Placement> = None;

                if ann.kind == "callout" || ann.kind == "note" {
                    let locked_clear = if let Some((_, ref old_pl)) = ann.locked_focal {
                        !placed_cards.iter().any(|&pr| intersect_area(old_pl.card_rect.inflate(gutter / 2), pr) > 0)
                            && !all_target_zones.iter().any(|&tz| intersect_area(old_pl.card_rect.inflate(4), tz) > 0)
                    } else {
                        false
                    };
                    let pl = if locked_clear
                        && let Some((_, ref old_pl)) = ann.locked_focal
                    {
                        let clamped = clamp_rect(
                            Rect::new(old_pl.card_rect.x, old_pl.card_rect.y, card_size.0, card_size.1),
                            work_area,
                            14,
                        );
                        let (pf, pt) = compute_leader_points(clamped, target_rect);
                        let updated = Placement {
                            card_rect: clamped,
                            side: old_pl.side.clone(),
                            arrow_from: pf,
                            arrow_to: pt,
                            uses_leader: true,
                        };
                        ann.locked_focal = Some((card_size, updated.clone()));
                        updated
                    } else {
                        let busy = plat.sample_visual_busy_grid(work_area);
                        if busy.is_none() && desktop_wins.is_none() {
                            desktop_wins = Some(
                                plat.list_visible_windows(self_hwnd)
                                    .into_iter()
                                    .map(|w| Rect::from_arr(w.rect))
                                    .collect(),
                            );
                        }
                        let mut obs = all_target_zones.clone();
                        if busy.is_none()
                            && let Some(ref dw) = desktop_wins
                        {
                            obs.extend_from_slice(dw);
                        }
                        let p = solve_focal_placement(
                            target_rect,
                            card_size,
                            work_area,
                            &obs,
                            &placed_cards,
                            &ann.prefer,
                            busy.as_ref(),
                            gutter,
                        );
                        ann.locked_focal = Some((card_size, p.clone()));
                        p
                    };
                    placed_cards.push(pl.card_rect);
                    placement = Some(pl);
                }

                solved.push(SolvedItem {
                    ann_id: ann.id.clone(),
                    kind: ann.kind.clone(),
                    thread: None,
                    target_style: ann.target_style.clone(),
                    mode: "focal",
                    hwnd: None,
                    title: ann.title.clone(),
                    text: ann.text.clone(),
                    style: ann.style.clone(),
                    pulse: ann.pulse,
                    appear_at: ann.appear_at,
                    retention: ann.retention,
                    expires_at: ann.expires_at,
                    window_rect: work_area,
                    target_rect,
                    placement,
                    anim_card: ann.anim_card,
                    anim_target: ann.anim_target,
                    visible: true,
                    occluded: false,
                    minimized: false,
                    revealed_chars: rev,
                    effective_font_size: eff_sz,
                    centered: false,
                    scroll_pin: scroll_pin.as_str(),
                    pin_badge: scroll_pin.badge_text(),
                });
                continue;
            }

            // --- Window-anchored mode ---
            let Some(hwnd) = ann.hwnd else {
                continue;
            };
            let winfo = win_cache
                .entry(hwnd)
                .or_insert_with(|| plat.window_info(hwnd))
                .clone();
            if !winfo.exists {
                dead_ids.push(ann.id.clone());
                continue;
            }
            let wr = winfo.rect;
            let degenerate_min = wr.w <= 0 || wr.h <= 0 || wr.x <= -30_000 || wr.y <= -30_000;
            if !degenerate_min && ann.last_win_origin != Some((wr.x, wr.y)) {
                ann.rigid_snap = true;
                ann.last_win_origin = Some((wr.x, wr.y));
            }
            let raw_target = Rect::new(
                wr.x.saturating_add(ann.rel_target.x),
                wr.y.saturating_add(ann.rel_target.y),
                ann.rel_target.w.max(1),
                ann.rel_target.h.max(1),
            );
            let (target_rect, scroll_pin) = if let Some(cr_rel) = ann.clip_rect_rel {
                let clip_abs = Rect::new(
                    wr.x.saturating_add(cr_rel.x),
                    wr.y.saturating_add(cr_rel.y),
                    cr_rel.w,
                    cr_rel.h,
                );
                clip_target_to_scrollport(raw_target, clip_abs)
            } else {
                (raw_target, ScrollEdgePin::None)
            };
            ann.scroll_pin = scroll_pin;

            if !winfo.visible || winfo.minimized || degenerate_min {
                ann.locked_focal = None;
                solved.push(SolvedItem {
                    ann_id: ann.id.clone(),
                    kind: ann.kind.clone(),
                    thread: None,
                    target_style: ann.target_style.clone(),
                    mode: "window",
                    hwnd: Some(hwnd),
                    title: ann.title.clone(),
                    text: ann.text.clone(),
                    style: ann.style.clone(),
                    pulse: ann.pulse,
                    appear_at: ann.appear_at,
                    retention: ann.retention,
                    expires_at: ann.expires_at,
                    window_rect: wr,
                    target_rect,
                    placement: None,
                    anim_card: ann.anim_card,
                    anim_target: ann.anim_target,
                    visible: false,
                    occluded: false,
                    minimized: winfo.minimized || degenerate_min,
                    revealed_chars: rev,
                    effective_font_size: eff_sz,
                    centered: false,
                    scroll_pin: scroll_pin.as_str(),
                    pin_badge: scroll_pin.badge_text(),
                });
                continue;
            }

            let occluders = occ_cache
                .entry(hwnd)
                .or_insert_with(|| plat.occluding_rects(hwnd, self_hwnd));
            if is_target_occluded(target_rect, occluders, 0.55) {
                solved.push(SolvedItem {
                    ann_id: ann.id.clone(),
                    kind: ann.kind.clone(),
                    thread: None,
                    target_style: ann.target_style.clone(),
                    mode: "window",
                    hwnd: Some(hwnd),
                    title: ann.title.clone(),
                    text: ann.text.clone(),
                    style: ann.style.clone(),
                    pulse: ann.pulse,
                    appear_at: ann.appear_at,
                    retention: ann.retention,
                    expires_at: ann.expires_at,
                    window_rect: wr,
                    target_rect,
                    placement: None,
                    anim_card: ann.anim_card,
                    anim_target: ann.anim_target,
                    visible: false,
                    occluded: true,
                    minimized: false,
                    revealed_chars: rev,
                    effective_font_size: eff_sz,
                    centered: false,
                    scroll_pin: scroll_pin.as_str(),
                    pin_badge: scroll_pin.badge_text(),
                });
                continue;
            }

            let mut placement: Option<Placement> = None;
            if ann.kind == "callout" || ann.kind == "note" {
                let work_area = plat.monitor_work_area(wr);
                let obs_abs: Vec<Rect> = ann
                    .rel_obstacles
                    .iter()
                    .map(|o| Rect::new(wr.x + o.x, wr.y + o.y, o.w, o.h))
                    .collect();
                let mut pl = solve_callout_placement(
                    wr,
                    target_rect,
                    card_size,
                    work_area,
                    &obs_abs,
                    &placed_cards,
                    &ann.prefer,
                    gutter,
                );
                // When window is maximized & has no outside margin ("dock"), use visual blank-space
                // near the target (locked to window offset so it never bounces) instead of a 1500px corner laser!
                if pl.side == "dock" {
                    if let Some((old_sz, ref old_pl)) = ann.locked_focal {
                        let shifted = clamp_rect(
                            Rect::new(wr.x + old_pl.card_rect.x, wr.y + old_pl.card_rect.y, card_size.0, card_size.1),
                            work_area,
                            14,
                        );
                        let (pf, pt) = compute_leader_points(shifted, target_rect);
                        pl = Placement {
                            card_rect: shifted,
                            side: old_pl.side.clone(),
                            arrow_from: pf,
                            arrow_to: pt,
                            uses_leader: true,
                        };
                        if old_sz != card_size {
                            let rel_pl = Placement {
                                card_rect: Rect::new(shifted.x - wr.x, shifted.y - wr.y, shifted.w, shifted.h),
                                ..pl.clone()
                            };
                            ann.locked_focal = Some((card_size, rel_pl));
                        }
                    } else if let Some(busy) = plat.sample_visual_busy_grid(work_area) {
                        pl = solve_focal_placement(
                            target_rect,
                            card_size,
                            work_area,
                            &[],
                            &placed_cards,
                            &ann.prefer,
                            Some(&busy),
                            gutter,
                        );
                        let rel_pl = Placement {
                            card_rect: Rect::new(pl.card_rect.x - wr.x, pl.card_rect.y - wr.y, pl.card_rect.w, pl.card_rect.h),
                            ..pl.clone()
                        };
                        ann.locked_focal = Some((card_size, rel_pl));
                    }
                } else {
                    ann.locked_focal = None;
                }
                placed_cards.push(pl.card_rect);
                placement = Some(pl);
            }

            solved.push(SolvedItem {
                ann_id: ann.id.clone(),
                kind: ann.kind.clone(),
                thread: None,
                target_style: ann.target_style.clone(),
                mode: "window",
                hwnd: Some(hwnd),
                title: ann.title.clone(),
                text: ann.text.clone(),
                style: ann.style.clone(),
                pulse: ann.pulse,
                appear_at: ann.appear_at,
                retention: ann.retention,
                expires_at: ann.expires_at,
                window_rect: wr,
                target_rect,
                placement,
                anim_card: ann.anim_card,
                anim_target: ann.anim_target,
                visible: true,
                occluded: false,
                minimized: false,
                revealed_chars: rev,
                effective_font_size: eff_sz,
                centered: false,
                scroll_pin: scroll_pin.as_str(),
                pin_badge: scroll_pin.badge_text(),
            });
        }

        // --- Global self-correction pass per monitor ---
        // Keeps pointer callout cards strictly clear of:
        //   (1) each other (`>= gutter`),
        //   (2) ALL visible reply bubble stacks (fixed obstacles), AND
        //   (3) ALL target control / input-field keep-out boxes!
        let mut by_monitor: HashMap<Rect, Vec<usize>> = HashMap::new();
        let mut bubbles_by_monitor: HashMap<Rect, Vec<Rect>> = HashMap::new();
        for (i, s) in solved.iter().enumerate() {
            if !s.visible {
                continue;
            }
            if let Some(ref pl) = s.placement {
                let wa = plat.monitor_work_area(s.target_rect);
                if s.kind == "bubble" {
                    bubbles_by_monitor.entry(wa).or_default().push(pl.card_rect);
                } else {
                    by_monitor.entry(wa).or_default().push(i);
                }
            }
        }
        for (wa, indices) in by_monitor {
            let valid: Vec<(usize, Rect)> = indices
                .into_iter()
                .filter_map(|i| solved[i].placement.as_ref().map(|p| (i, p.card_rect)))
                .collect();
            if valid.is_empty() {
                continue;
            }
            let raw_cards: Vec<Rect> = valid.iter().map(|&(_, r)| r).collect();
            let all_targets: Vec<Rect> = valid.iter().map(|&(i, _)| solved[i].target_rect).collect();
            let mut fixed_obs: Vec<Rect> = bubbles_by_monitor.get(&wa).cloned().unwrap_or_default();
            for &tz in &all_target_zones {
                if intersect_area(tz, wa) > 0 {
                    fixed_obs.push(tz);
                }
            }
            let relaxed = resolve_card_overlaps_with_obstacles(
                &raw_cards,
                &all_targets,
                &fixed_obs,
                wa,
                gutter,
                12,
                48,
            );
            for (idx_pos, &(si, _)) in valid.iter().enumerate() {
                let new_r = relaxed[idx_pos];
                let item = &mut solved[si];
                if let Some(ref mut pl) = item.placement
                    && new_r != pl.card_rect
                {
                    let (pf, pt) = compute_leader_points(new_r, item.target_rect);
                    pl.card_rect = new_r;
                    pl.arrow_from = pf;
                    pl.arrow_to = pt;
                    if item.hwnd.is_none()
                        && let Some(ann) = self.annotations.iter_mut().find(|a| a.id == item.ann_id)
                        && let Some((sz, _)) = ann.locked_focal
                    {
                        ann.locked_focal = Some((sz, pl.clone()));
                    }
                }
            }
        }

        // Update critically-damped visual glide rects for BOTH card & target beacon
        // (0% lag on OS window drags via `rigid_snap`, silky ~40 ms glide on batched Chromium UIA scrolls!)
        for s in &mut solved {
            if s.visible
                && let Some(pl) = &s.placement
            {
                let cr = pl.card_rect.to_arr();
                let tr = s.target_rect.to_arr();
                if let Some(ann) = self.annotations.iter_mut().find(|a| a.id == s.ann_id) {
                    let target_card = [cr[0] as f64, cr[1] as f64, cr[2] as f64, cr[3] as f64];
                    let target_dot = [tr[0] as f64, tr[1] as f64, tr[2] as f64, tr[3] as f64];
                    if ann.rigid_snap {
                        ann.anim_card = Some(target_card);
                        ann.anim_target = Some(target_dot);
                        ann.rigid_snap = false;
                        s.anim_card = Some(target_card);
                        s.anim_target = Some(target_dot);
                    } else {
                        let anim = ann.anim_card.get_or_insert(target_card);
                        for i in 0..2 {
                            anim[i] += (target_card[i] - anim[i]) * 0.34;
                        }
                        // Never lag width/height smaller than measured text box (prevents extra wrap mid-stream!)
                        anim[2] = target_card[2];
                        anim[3] = target_card[3];
                        s.anim_card = Some(*anim);

                        let anim_t = ann.anim_target.get_or_insert(target_dot);
                        for i in 0..2 {
                            anim_t[i] += (target_dot[i] - anim_t[i]) * 0.34;
                        }
                        anim_t[2] = target_dot[2];
                        anim_t[3] = target_dot[3];
                        s.anim_target = Some(*anim_t);
                    }
                }
            }
        }

        if !dead_ids.is_empty() {
            self.annotations.retain(|a| !dead_ids.contains(&a.id));
            self.prune_unused_threads();
        }
        self.solved = solved;
    }

    pub fn debug_scene(&mut self, plat: &dyn Platform) -> Value {
        self.recompute_scene(plat);
        let now = Instant::now();
        let items: Vec<DebugSceneItem> = self
            .solved
            .iter()
            .map(|s| DebugSceneItem {
                id: s.ann_id.clone(),
                kind: s.kind.clone(),
                thread: s.thread.clone(),
                target_style: s.target_style.clone(),
                mode: s.mode,
                hwnd: s.hwnd,
                title: s.title.clone(),
                text: s.text.clone(),
                revealed_chars: s.revealed_chars,
                effective_font_size: s.effective_font_size,
                centered: s.centered,
                style: s.style.clone(),
                retention: s.retention,
                expires_in_ms: s
                    .expires_at
                    .map(|exp| exp.saturating_duration_since(now).as_millis() as u64),
                window_rect: s.window_rect.to_arr(),
                target_rect: s.target_rect.to_arr(),
                visible: s.visible,
                occluded: s.occluded,
                minimized: s.minimized,
                side: s.placement.as_ref().map(|p| p.side.clone()),
                card_rect: s.placement.as_ref().map(|p| p.card_rect.to_arr()),
                arrow_from: s.placement.as_ref().map(|p| p.arrow_from),
                arrow_to: s.placement.as_ref().map(|p| p.arrow_to),
                scroll_pin: s.scroll_pin,
                pin_badge: s.pin_badge,
            })
            .collect();
        json!({
            "virtual_screen": plat.virtual_screen_rect().to_arr(),
            "count": items.len(),
            "config": self.cfg,
            "status": self.status,
            "quick_ask_hotkey_status": self.quick_ask_hotkey_status,
            "items": items,
        })
    }
}

fn rel_point_in_bounds(bounds: Rect, rp: [f32; 2]) -> Rect {
    let u = rp[0].clamp(0.0, 1.0);
    let v = rp[1].clamp(0.0, 1.0);
    let px = bounds.x + (u * bounds.w as f32).round() as i32;
    let py = bounds.y + (v * bounds.h as f32).round() as i32;
    Rect::new(px - 10, py - 10, 20, 20)
}

fn rel_rect_in_bounds(bounds: Rect, rr: [f32; 4]) -> Rect {
    let u1 = rr[0].clamp(0.0, 1.0);
    let v1 = rr[1].clamp(0.0, 1.0);
    let u2 = rr[2].clamp(u1, 1.0);
    let v2 = rr[3].clamp(v1, 1.0);
    let x1 = bounds.x + (u1 * bounds.w as f32).round() as i32;
    let y1 = bounds.y + (v1 * bounds.h as f32).round() as i32;
    let w = ((u2 - u1) * bounds.w as f32).round().max(16.0) as i32;
    let h = ((v2 - v1) * bounds.h as f32).round().max(12.0) as i32;
    Rect::new(x1, y1, w, h)
}

fn anchor_rect_in_window(wr: Rect, anchor: &str) -> Rect {
    let aw = 140.min((wr.w / 3).max(24));
    let ah = 36.min((wr.h / 4).max(20));
    match anchor {
        "top-left" => Rect::new(wr.x + 24, wr.y + 44, aw, ah),
        "top-right" => Rect::new(wr.right() - aw - 24, wr.y + 44, aw, ah),
        "bottom-left" => Rect::new(wr.x + 24, wr.bottom() - ah - 24, aw, ah),
        "bottom-right" => Rect::new(wr.right() - aw - 24, wr.bottom() - ah - 24, aw, ah),
        "top" => Rect::new(wr.cx() - aw / 2, wr.y + 44, aw, ah),
        "bottom" => Rect::new(wr.cx() - aw / 2, wr.bottom() - ah - 24, aw, ah),
        _ => Rect::new(wr.cx() - aw / 2, wr.cy() - ah / 2, aw, ah),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::BusyGrid;
    use crate::platform::VisibleWindow;
    use std::sync::Mutex;

    struct MockPlatform {
        win_rect: Mutex<Rect>,
        visible: Mutex<bool>,
        occluders: Mutex<Vec<Rect>>,
    }

    impl MockPlatform {
        fn new(r: Rect) -> Self {
            Self {
                win_rect: Mutex::new(r),
                visible: Mutex::new(true),
                occluders: Mutex::new(Vec::new()),
            }
        }
    }

    impl Platform for MockPlatform {
        fn virtual_screen_rect(&self) -> Rect {
            Rect::new(0, 0, 1920, 1080)
        }
        fn window_info(&self, hwnd: i64) -> WindowInfo {
            let r = *self.win_rect.lock().unwrap();
            let vis = *self.visible.lock().unwrap();
            WindowInfo { hwnd, rect: r, exists: hwnd == 42, visible: vis, minimized: !vis }
        }
        fn occluding_rects(&self, _t: i64, _ig: i64) -> Vec<Rect> {
            self.occluders.lock().unwrap().clone()
        }
        fn monitor_work_area(&self, _r: Rect) -> Rect {
            Rect::new(0, 0, 1920, 1040)
        }
        fn list_visible_windows(&self, _ig: i64) -> Vec<VisibleWindow> {
            let r = *self.win_rect.lock().unwrap();
            vec![VisibleWindow { hwnd: 42, title: "Google Chrome - Ops Portal".into(), rect: r.to_arr() }]
        }
        fn foreground_window(&self) -> Option<i64> {
            Some(42)
        }
        fn sample_visual_busy_grid(&self, _wa: Rect) -> Option<BusyGrid> {
            Some(BusyGrid { cols: 16, rows: 8, cells: vec![0.0; 128] })
        }
    }

    fn fresh_state() -> OverlayState {
        let p = std::env::temp_dir().join(format!("so-state-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&p);
        OverlayState::new(p)
    }

    #[test]
    fn semantic_window_substring_tracks_moves_and_flips() {
        let plat = MockPlatform::new(Rect::new(400, 200, 420, 280));
        let mut st = fresh_state();
        let res = st
            .upsert(
                PointRequest {
                    id: Some("w1".into()),
                    kind: Some("callout".into()),
                    hwnd: None,
                    window: Some("chrome".into()),
                    target_rect: None,
                    focal_point: None,
                    rel_point: None,
                    rel_rect: None,
                    anchor: Some("center".into()),
                    target_style: None,
                    obstacles: None, clip_rect: None, uia_anchor_id: None,
                    title: Some("NAV".into()),
                    text: Some("Check the second invoice".into()),
                    style: Some("info".into()),
                    prefer: None,
                    stream_cps: Some(0.0),
                    pulse: Some(true),
                    ttl_ms: None,
                    retention: None,
                },
                &plat,
            )
            .unwrap();
        assert_eq!(res["hwnd"], 42);
        let sc1 = st.debug_scene(&plat);
        assert_eq!(sc1["items"][0]["side"], "out_right");

        // Move Chrome to far right edge -> auto-flips to out_left!
        *plat.win_rect.lock().unwrap() = Rect::new(1480, 200, 420, 280);
        let sc2 = st.debug_scene(&plat);
        assert_eq!(sc2["items"][0]["side"], "out_left");
        assert_eq!(sc2["items"][0]["visible"], true);

        // Cover Chrome -> hides cleanly!
        *plat.occluders.lock().unwrap() = vec![Rect::new(1460, 180, 460, 320)];
        let sc3 = st.debug_scene(&plat);
        assert_eq!(sc3["items"][0]["occluded"], true);
        assert_eq!(sc3["items"][0]["visible"], false);
    }

    #[test]
    fn focal_cluster_self_corrects_and_streams_patch() {
        let plat = MockPlatform::new(Rect::new(0, 0, 1920, 1040));
        let mut st = fresh_state();
        for i in 0..4 {
            st.upsert(
                PointRequest {
                    id: Some(format!("f{i}")),
                    kind: Some("callout".into()),
                    hwnd: None,
                    window: None,
                    target_rect: None,
                    focal_point: Some([960 + i * 16, 520 + i * 12]),
                    rel_point: None,
                    rel_rect: None,
                    anchor: None,
                    target_style: None,
                    obstacles: None, clip_rect: None, uia_anchor_id: None,
                    title: Some(format!("PT {i}")),
                    text: Some("Initial chunk ".into()),
                    style: Some("action".into()),
                    prefer: None,
                    stream_cps: Some(0.0),
                    pulse: Some(true),
                    ttl_ms: None,
                    retention: None,
                },
                &plat,
            )
            .unwrap();
        }
        st.patch(
            "f0",
            PatchRequest {
                append: Some("appended live token stream.".into()),
                text: None,
                title: None,
                style: None,
                ttl_ms: None,
                retention: None,
            },
        )
        .unwrap();

        let sc = st.debug_scene(&plat);
        let items = sc["items"].as_array().unwrap();
        assert_eq!(items.len(), 4);
        assert!(items[0]["text"].as_str().unwrap().ends_with("appended live token stream."));
        let rects: Vec<Rect> = items
            .iter()
            .map(|it| {
                let a = it["card_rect"].as_array().unwrap();
                Rect::new(
                    a[0].as_i64().unwrap() as i32,
                    a[1].as_i64().unwrap() as i32,
                    a[2].as_i64().unwrap() as i32,
                    a[3].as_i64().unwrap() as i32,
                )
            })
            .collect();
        for i in 0..4 {
            for j in (i + 1)..4 {
                assert_eq!(intersect_area(rects[i], rects[j]), 0, "overlap {i}&{j}");
            }
        }
    }

    #[test]
    fn maximized_window_uses_visual_blank_space_near_target() {
        let plat = MockPlatform::new(Rect::new(0, 0, 1920, 1040));
        let mut st = fresh_state();
        st.upsert(
            PointRequest {
                id: Some("max-win".into()),
                kind: Some("callout".into()),
                hwnd: None,
                window: Some("active".into()),
                target_rect: None,
                focal_point: None,
                rel_point: None,
                rel_rect: None,
                anchor: Some("center".into()),
                target_style: None,
                obstacles: None, clip_rect: None, uia_anchor_id: None,
                title: Some("MAXIMIZED".into()),
                text: Some("Short arrow near target instead of far corner!".into()),
                style: Some("info".into()),
                prefer: None,
                stream_cps: Some(0.0),
                pulse: Some(true),
                ttl_ms: None,
                retention: None,
            },
            &plat,
        )
        .unwrap();
        let sc = st.debug_scene(&plat);
        let it = &sc["items"][0];
        let side = it["side"].as_str().unwrap();
        assert!(side.starts_with("focal_"), "expected near-target visual slot on maximized window, got {side}");
        let cr = it["card_rect"].as_array().unwrap();
        let tr = it["target_rect"].as_array().unwrap();
        let dist = (cr[0].as_i64().unwrap() - tr[0].as_i64().unwrap()).abs()
            + (cr[1].as_i64().unwrap() - tr[1].as_i64().unwrap()).abs();
        assert!(dist < 420, "expected short ergonomic arrow (<420px), got {dist}px");
    }

    #[test]
    fn say_multi_bubble_stack_matches_width_and_staggers() {
        let plat = MockPlatform::new(Rect::new(0, 0, 1920, 1040));
        let mut st = fresh_state();
        let res = st
            .say(
                SayRequest {
                    thread: Some("chat".into()),
                    title: Some("SIDELINE".into()),
                    text: None,
                    messages: Some(vec![
                        "First concise reply bubble.".into(),
                        "Second follow-up bubble right underneath.".into(),
                        "Third wrap-up.".into(),
                    ]),
                    style: Some("info".into()),
                    position: Some("top-right".into()),
                    pause_ms: Some(400),
                    width: Some(320),
                    stream_cps: Some(40.0),
                    ttl_ms: None,
                    retention: None,
                    cursor_xy: None,
                },
                &plat,
            )
            .unwrap();
        assert_eq!(res["ids"].as_array().unwrap().len(), 3);
        assert_eq!(res["width"], 320);

        // Immediately: bubble 0 visible, bubbles 1 & 2 staggered in the future!
        assert!(st.annotations[1].appear_at > st.annotations[0].appear_at);
        assert!(st.annotations[2].appear_at > st.annotations[1].appear_at);
        assert_eq!(st.annotations[0].title, "SIDELINE");
        assert_eq!(st.annotations[1].title, "");

        // Force all 3 appear_at to now and verify exact vertical stack alignment & identical width!
        let now = Instant::now();
        for a in &mut st.annotations {
            a.appear_at = now;
        }
        let sc = st.debug_scene(&plat);
        let items = sc["items"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        let r0 = items[0]["card_rect"].as_array().unwrap();
        let r1 = items[1]["card_rect"].as_array().unwrap();
        let r2 = items[2]["card_rect"].as_array().unwrap();
        assert_eq!(r0[0], r1[0]); // exact same X!
        assert_eq!(r1[0], r2[0]);
        assert_eq!(r0[2], 320);   // exact same matched width!
        assert_eq!(r1[2], 320);
        assert_eq!(r2[2], 320);
        assert_eq!(r1[1].as_i64().unwrap(), r0[1].as_i64().unwrap() + r0[3].as_i64().unwrap() + 12);
        assert_eq!(r2[1].as_i64().unwrap(), r1[1].as_i64().unwrap() + r1[3].as_i64().unwrap() + 12);
    }

    #[test]
    fn bottom_right_large_font_multi_bubble_shifts_up_with_zero_overlap() {
        // Reproduces user-reported bug: bottom-right stack + large font previously clamped all bubbles onto bottom edge!
        let plat = MockPlatform::new(Rect::new(0, 0, 1920, 1040));
        let mut st = fresh_state();
        st.cfg.font_size = 28.0;
        st.cfg.max_card_width = 460;
        st.say(
            SayRequest {
                thread: Some("br".into()),
                title: Some("SIDELINE".into()),
                text: None,
                messages: Some(vec![
                    "Hey — I placed this reply cleanly in the quietest open spot on your screen.".into(),
                    "Notice there's no arrow when I'm just answering you conversationally.".into(),
                    "Each bubble shares the exact same width and glides in right after you finish reading the one above it.".into(),
                ]),
                style: Some("info".into()),
                position: Some("bottom-right".into()),
                pause_ms: Some(0),
                width: None,
                stream_cps: Some(0.0),
                ttl_ms: None,
                retention: None,
                cursor_xy: None,
            },
            &plat,
        )
        .unwrap();
        let now = Instant::now();
        for a in &mut st.annotations {
            a.appear_at = now;
        }
        let sc = st.debug_scene(&plat);
        let items = sc["items"].as_array().unwrap();
        assert_eq!(items.len(), 3);
        let rects: Vec<Rect> = items
            .iter()
            .map(|it| {
                let a = it["card_rect"].as_array().unwrap();
                Rect::new(
                    a[0].as_i64().unwrap() as i32,
                    a[1].as_i64().unwrap() as i32,
                    a[2].as_i64().unwrap() as i32,
                    a[3].as_i64().unwrap() as i32,
                )
            })
            .collect();
        for i in 0..3 {
            assert!(rects[i].y >= 0 && rects[i].bottom() <= 1040, "escaped work_area: {:?}", rects[i]);
            for j in (i + 1)..3 {
                assert_eq!(intersect_area(rects[i], rects[j]), 0, "bubbles {i}&{j} overlapped: {:?}", rects);
            }
        }
        assert_eq!(rects[1].y, rects[0].bottom() + 12);
        assert_eq!(rects[2].y, rects[1].bottom() + 12);
    }

    #[test]
    fn small_screen_auto_adapts_font_to_fit_stack() {
        struct SmallScreenPlat;
        impl Platform for SmallScreenPlat {
            fn virtual_screen_rect(&self) -> Rect { Rect::new(0, 0, 1280, 720) }
            fn window_info(&self, hwnd: i64) -> WindowInfo {
                WindowInfo { hwnd, rect: Rect::new(0, 0, 0, 0), exists: false, visible: false, minimized: false }
            }
            fn occluding_rects(&self, _t: i64, _i: i64) -> Vec<Rect> { Vec::new() }
            fn monitor_work_area(&self, _r: Rect) -> Rect { Rect::new(0, 0, 1280, 680) }
            fn list_visible_windows(&self, _i: i64) -> Vec<VisibleWindow> { Vec::new() }
            fn foreground_window(&self) -> Option<i64> { None }
            fn sample_visual_busy_grid(&self, _wa: Rect) -> Option<BusyGrid> { None }
        }
        let mut st = fresh_state();
        st.cfg.font_size = 32.0;
        st.say(
            SayRequest {
                thread: Some("small".into()),
                title: Some("SIDELINE".into()),
                text: None,
                messages: Some(vec![
                    "First bubble with enough text to test screen-aware scaling on a compact 720p laptop display.".into(),
                    "Second bubble also carrying multiple lines of readable explanation right underneath.".into(),
                    "Third bubble verifying total stack fits cleanly without ever obstructing the entire screen.".into(),
                ]),
                style: Some("info".into()),
                position: Some("bottom-right".into()),
                pause_ms: Some(0),
                width: None,
                stream_cps: Some(0.0),
                ttl_ms: None,
                retention: None,
                cursor_xy: None,
            },
            &SmallScreenPlat,
        )
        .unwrap();
        let now = Instant::now();
        for a in &mut st.annotations {
            a.appear_at = now;
        }
        let sc = st.debug_scene(&SmallScreenPlat);
        let items = sc["items"].as_array().unwrap();
        let eff = items[0]["effective_font_size"].as_f64().unwrap();
        assert!((13.0..24.0).contains(&eff), "expected adaptive downscale on 720p screen, got {eff}");
        let top = items[0]["card_rect"][1].as_i64().unwrap();
        let bot = items[2]["card_rect"][1].as_i64().unwrap() + items[2]["card_rect"][3].as_i64().unwrap();
        assert!(bot - top <= 560 && top >= 0 && bot <= 680, "stack too tall on 720p: top={top} bot={bot}");
    }

    #[test]
    fn same_focal_point_keeps_exact_target_while_separating_cards() {
        let plat = MockPlatform::new(Rect::new(100, 100, 800, 600));
        let mut st = fresh_state();
        for i in 0..4 {
            st.upsert(
                PointRequest {
                    id: Some(format!("same-{i}")),
                    kind: Some("callout".into()),
                    hwnd: None,
                    window: None,
                    target_rect: None,
                    focal_point: Some([960, 520]),
                    rel_point: None,
                    rel_rect: None,
                    anchor: None,
                    target_style: None,
                    obstacles: None, clip_rect: None, uia_anchor_id: None,
                    title: Some(format!("POINT #{i}")),
                    text: Some("All four cards point at the exact same pixel while cards never overlap.".into()),
                    style: Some("info".into()),
                    prefer: None,
                    stream_cps: Some(0.0),
                    pulse: Some(false),
                    ttl_ms: None,
                    retention: None,
                },
                &plat,
            )
            .unwrap();
        }
        let sc = st.debug_scene(&plat);
        let items = sc["items"].as_array().unwrap();
        assert_eq!(items.len(), 4);
        let cards: Vec<Rect> = items
            .iter()
            .map(|it| {
                assert_eq!(it["target_rect"], json!([950, 510, 20, 20]), "target point must NEVER drift!");
                let c = it["card_rect"].as_array().unwrap();
                Rect::new(
                    c[0].as_i64().unwrap() as i32,
                    c[1].as_i64().unwrap() as i32,
                    c[2].as_i64().unwrap() as i32,
                    c[3].as_i64().unwrap() as i32,
                )
            })
            .collect();
        for i in 0..4 {
            for j in (i + 1)..4 {
                assert_eq!(intersect_area(cards[i], cards[j]), 0, "cards {i}&{j} overlapped");
            }
        }
    }

    #[test]
    fn rel_point_and_rel_rect_map_normalized_coords() {
        let plat = MockPlatform::new(Rect::new(100, 50, 1000, 500));
        let mut st = fresh_state();
        st.upsert(
            PointRequest {
                id: Some("rel-u".into()),
                kind: Some("callout".into()),
                hwnd: None,
                window: Some("chrome".into()),
                target_rect: None,
                focal_point: None,
                rel_point: None,
                rel_rect: Some([0.2, 0.4, 0.5, 0.5]),
                anchor: None,
                target_style: Some("underline".into()),
                obstacles: None, clip_rect: None, uia_anchor_id: None,
                title: Some("METRIC".into()),
                text: Some("Important line underlined".into()),
                style: Some("warn".into()),
                prefer: None,
                stream_cps: Some(0.0),
                pulse: Some(true),
                ttl_ms: None,
                retention: None,
            },
            &plat,
        )
        .unwrap();
        let sc = st.debug_scene(&plat);
        let it = &sc["items"][0];
        assert_eq!(it["target_style"], "underline");
        // x = 100 + 0.2*1000 = 300, y = 50 + 0.4*500 = 250, w = 300, h = 50
        assert_eq!(it["target_rect"], json!([300, 250, 300, 50]));

        // Screen-normalized rel_point must map against full virtual_screen (1080h), NOT taskbar-cropped work_area (1040h)!
        st.upsert(
            PointRequest {
                id: Some("rel-scr".into()),
                rel_point: Some([0.5, 0.5]),
                text: Some("Screen center".into()),
                ..Default::default()
            },
            &plat,
        )
        .unwrap();
        let sc2 = st.debug_scene(&plat);
        let scr_it = sc2["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["id"] == "rel-scr")
            .unwrap();
        assert_eq!(scr_it["target_rect"], json!([950, 530, 20, 20]));
    }

    #[test]
    fn status_pill_transitions_and_config_privacy_theme() {
        let plat = MockPlatform::new(Rect::new(100, 100, 800, 600));
        let mut st = fresh_state();
        assert_eq!(st.status.state, "idle");
        assert!(!st.cfg.exclude_from_capture);
        assert_eq!(st.cfg.theme, "obsidian");

        let p = st.update_status(StatusRequest {
            state: Some("listening".into()),
            mode: Some("meeting".into()),
            text: Some("Capturing call...".into()),
            level: Some(1.5),
        });
        assert_eq!(p.state, "listening");
        assert_eq!(p.mode, "meeting");
        assert_eq!(p.level, 1.0);
        assert!(st.has_active_animations(Instant::now()));

        let p2 = st.update_status(StatusRequest {
            state: Some("idle".into()),
            mode: None,
            text: None,
            level: None,
        });
        assert_eq!(p2.state, "idle");
        assert!(p2.text.is_empty());
        assert_eq!(p2.level, 0.0);

        let cfg = st
            .update_config(&ConfigPatch {
                theme: Some("frost".into()),
                exclude_from_capture: Some(true),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(cfg.theme, "frost");
        assert!(cfg.exclude_from_capture);
        let sc = st.debug_scene(&plat);
        assert_eq!(sc["status"]["state"], "idle");
    }

    #[test]
    fn retention_lifecycle_timed_until_next_and_until_dismissed() {
        let plat = MockPlatform::new(Rect::new(100, 100, 800, 600));
        let mut st = fresh_state();

        // 1. Timed bubble expires after TTL; until_next & until_dismissed have no timer
        st.say(
            SayRequest {
                thread: Some("t-timed".into()),
                text: Some("Quick ephemeral confirmation.".into()),
                stream_cps: Some(0.0),
                ttl_ms: Some(15),
                retention: Some("timed".into()),
                ..Default::default()
            },
            &plat,
        )
        .unwrap();
        st.say(
            SayRequest {
                thread: Some("t-next".into()),
                text: Some("Substantive answer kept until next request.".into()),
                stream_cps: Some(0.0),
                retention: Some("until_next".into()),
                ..Default::default()
            },
            &plat,
        )
        .unwrap();
        st.say(
            SayRequest {
                thread: Some("t-pin".into()),
                text: Some("Critical checklist kept until explicit dismissal.".into()),
                stream_cps: Some(0.0),
                retention: Some("until_dismissed".into()),
                ..Default::default()
            },
            &plat,
        )
        .unwrap();

        let sc0 = st.debug_scene(&plat);
        assert_eq!(sc0["count"], 3);
        let by_th: HashMap<&str, &Value> = sc0["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|it| (it["thread"].as_str().unwrap(), it))
            .collect();
        assert_eq!(by_th["t-timed"]["retention"], "timed");
        assert!(by_th["t-timed"]["expires_in_ms"].is_u64());
        assert_eq!(by_th["t-next"]["retention"], "until_next");
        assert!(by_th["t-next"]["expires_in_ms"].is_null());
        assert_eq!(by_th["t-pin"]["retention"], "until_dismissed");
        assert!(by_th["t-pin"]["expires_in_ms"].is_null());

        // 2. After TTL elapses, ONLY the timed item disappears (and its thread anchor is pruned)
        std::thread::sleep(Duration::from_millis(30));
        let sc1 = st.debug_scene(&plat);
        assert_eq!(sc1["count"], 2);
        assert!(!st.threads.contains_key("t-timed"));

        // 3. Next request clears `until_next` while preserving `until_dismissed`
        let clr = st.clear_for_next_request();
        assert_eq!(clr["removed"], 1);
        assert_eq!(clr["kept_until_dismissed"], 1);
        let sc2 = st.debug_scene(&plat);
        assert_eq!(sc2["count"], 1);
        assert_eq!(sc2["items"][0]["thread"], "t-pin");

        // 4. Explicit acknowledgment removes `until_dismissed`
        let ack = st.acknowledge(&AckRequest {
            pinned_only: true,
            ..Default::default()
        });
        assert_eq!(ack["dismissed"], 1);
        assert_eq!(ack["remaining"], 0);
        assert!(st.threads.is_empty());
    }

    #[test]
    fn reply_bubble_sizing_compact_short_prose_unbroken_unicode_and_streaming() {
        let plat = MockPlatform::new(Rect::new(0, 0, 1920, 1040));
        let mut st = fresh_state();

        // 1. Ultra-short answer "4." -> compact pill, centered!
        let r_short = st
            .say(
                SayRequest {
                    thread: Some("b-short".into()),
                    text: Some("4.".into()),
                    stream_cps: Some(0.0),
                    position: Some("top-left".into()),
                    ..Default::default()
                },
                &plat,
            )
            .unwrap();
        let short_id = r_short["ids"][0].as_str().unwrap().to_string();

        // 2. Short sentence -> snug content width (wider than "4.", narrower than max), left-aligned!
        st.say(
            SayRequest {
                thread: Some("b-sent".into()),
                text: Some("Port 8081 is healthy and ready.".into()),
                stream_cps: Some(0.0),
                position: Some("mid-left".into()),
                ..Default::default()
            },
            &plat,
        )
        .unwrap();

        // 3. Long multiline prose + unbroken URL -> wraps readably inside max width, left-aligned!
        st.say(
            SayRequest {
                thread: Some("b-long".into()),
                text: Some(
                    "First line of a longer explanation that wraps across multiple lines.\n\nSecond paragraph with an unbroken URL: https://example.com/very/long/unbroken/path/segment/alpha/beta/gamma/1234567890abcdef"
                        .into(),
                ),
                stream_cps: Some(0.0),
                position: Some("bottom-right".into()),
                ..Default::default()
            },
            &plat,
        )
        .unwrap();

        // 4. Unicode (Arabic + Emoji + CJK) -> stays bounded inside display without overflow
        st.say(
            SayRequest {
                thread: Some("b-uni".into()),
                text: Some("مرحباً! 👋 テスト文字列 — Unicode wraps cleanly.".into()),
                stream_cps: Some(0.0),
                position: Some("top-right".into()),
                ..Default::default()
            },
            &plat,
        )
        .unwrap();

        let sc = st.debug_scene(&plat);
        let by_th: HashMap<&str, &Value> = sc["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|it| (it["thread"].as_str().unwrap(), it))
            .collect();

        let cr_short = by_th["b-short"]["card_rect"].as_array().unwrap();
        let w_short = cr_short[2].as_i64().unwrap();
        let h_short = cr_short[3].as_i64().unwrap();
        assert!(w_short <= 110 && h_short <= 96, "expected compact box for '4.', got {w_short}x{h_short}");
        assert_eq!(by_th["b-short"]["centered"], true);

        let cr_sent = by_th["b-sent"]["card_rect"].as_array().unwrap();
        let w_sent = cr_sent[2].as_i64().unwrap();
        assert!(w_sent > w_short && w_sent < 520, "expected snug width for short sentence, got {w_sent}");
        assert_eq!(by_th["b-sent"]["centered"], false);

        let cr_long = by_th["b-long"]["card_rect"].as_array().unwrap();
        let w_long = cr_long[2].as_i64().unwrap();
        let h_long = cr_long[3].as_i64().unwrap();
        assert!(w_long <= 560 && h_long > h_short * 2, "expected wrapped multiline box, got {w_long}x{h_long}");
        assert_eq!(by_th["b-long"]["centered"], false);

        let cr_uni = by_th["b-uni"]["card_rect"].as_array().unwrap();
        assert!(cr_uni[2].as_i64().unwrap() <= 560 && cr_uni[0].as_i64().unwrap() >= 0);
        assert_eq!(by_th["b-uni"]["centered"], false);

        // 5. Streaming append grows compact "4." cleanly into left-aligned prose without escaping bounds
        st.patch(
            &short_id,
            PatchRequest {
                append: Some(" Because 2 + 2 equals 4 in standard arithmetic.".into()),
                ..Default::default()
            },
        )
        .unwrap();
        let sc2 = st.debug_scene(&plat);
        let grew = sc2["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|it| it["id"] == short_id)
            .unwrap();
        let cr_grew = grew["card_rect"].as_array().unwrap();
        assert!(cr_grew[2].as_i64().unwrap() > w_short && cr_grew[2].as_i64().unwrap() <= 560);
        assert_eq!(grew["centered"], false);
    }

    #[test]
    fn fifty_cycle_minimize_maximize_and_degenerate_rect_stress_has_zero_panics() {
        let p = std::env::temp_dir().join(format!("so-minmax-50-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let plat = MockPlatform::new(Rect::new(400, 200, 700, 500));
        let mut st = OverlayState::new(p);
        st.upsert(
            PointRequest {
                id: Some("mm-1".into()),
                hwnd: Some(42),
                target_rect: Some([480, 260, 140, 36]),
                text: Some("Anchored callout across minimize/maximize cycles.".into()),
                ..Default::default()
            },
            &plat,
        )
        .unwrap();
        st.say(
            SayRequest {
                thread: Some("mm-bub".into()),
                text: Some("4.".into()),
                ..Default::default()
            },
            &plat,
        )
        .unwrap();

        for i in 0..50 {
            // Minimized iconic rect (-32000, -32000)
            *plat.win_rect.lock().unwrap() = if i % 2 == 0 {
                Rect::new(-32000, -32000, 160, 28)
            } else {
                Rect::new(0, 0, 0, 0)
            };
            *plat.visible.lock().unwrap() = true; // even if IsWindowVisible transiently true!
            let sc_min = st.debug_scene(&plat);
            let it_min = sc_min["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|x| x["id"] == "mm-1")
                .unwrap();
            assert_eq!(it_min["visible"], false);

            // Maximized full work-area jump
            *plat.win_rect.lock().unwrap() = Rect::new(0, 0, 1920, 1040);
            *plat.visible.lock().unwrap() = true;
            let sc_max = st.debug_scene(&plat);
            let it_max = sc_max["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|x| x["id"] == "mm-1")
                .unwrap();
            assert_eq!(it_max["visible"], true);

            // Normal restored rect
            *plat.win_rect.lock().unwrap() = Rect::new(400, 200, 700, 500);
            let sc_norm = st.debug_scene(&plat);
            let it_norm = sc_norm["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|x| x["id"] == "mm-1")
                .unwrap();
            assert_eq!(it_norm["visible"], true);
        }
    }

    #[test]
    fn dense_six_field_form_and_bubble_have_zero_card_or_field_overlaps() {
        let p = std::env::temp_dir().join(format!("so-dense-6-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&p);
        let mut st = OverlayState::new(p);
        let plat = MockPlatform::new(Rect::new(0, 0, 1920, 1080));

        // 1. Place a floating reply bubble stack in top-right (just like a real /ask reply)
        st.say(
            SayRequest {
                thread: Some("sideline".into()),
                text: Some("Here are the six form fields on this settings panel.".into()),
                position: Some("top-right".into()),
                stream_cps: Some(0.0),
                ..Default::default()
            },
            &plat,
        )
        .unwrap();

        // 2. Place 6 tightly stacked vertical input fields (like Wake Word, STT URL, Base URL, Model, API Key, Quick Ask)
        let field_rects: Vec<[i32; 4]> = (0..6)
            .map(|i| [720, 180 + i * 74, 420, 44])
            .collect();
        for (i, fr) in field_rects.iter().enumerate() {
            st.upsert(
                PointRequest {
                    id: Some(format!("field-{i}")),
                    kind: Some("callout".into()),
                    focal_point: Some([fr[0] + fr[2] / 2, fr[1] + fr[3] / 2]),
                    obstacles: Some(field_rects.clone()),
                    text: Some(format!("Input Field #{i}")),
                    ..Default::default()
                },
                &plat,
            )
            .unwrap();
        }

        let sc = st.debug_scene(&plat);
        let items = sc["items"].as_array().unwrap();
        let bubbles: Vec<Rect> = items
            .iter()
            .filter(|it| it["kind"] == "bubble")
            .map(|it| {
                let a = it["card_rect"].as_array().unwrap();
                Rect::new(a[0].as_i64().unwrap() as i32, a[1].as_i64().unwrap() as i32, a[2].as_i64().unwrap() as i32, a[3].as_i64().unwrap() as i32)
            })
            .collect();
        let cards: Vec<(String, Rect)> = items
            .iter()
            .filter(|it| it["kind"] != "bubble")
            .map(|it| {
                let a = it["card_rect"].as_array().unwrap();
                (
                    it["id"].as_str().unwrap().to_string(),
                    Rect::new(a[0].as_i64().unwrap() as i32, a[1].as_i64().unwrap() as i32, a[2].as_i64().unwrap() as i32, a[3].as_i64().unwrap() as i32),
                )
            })
            .collect();
        assert_eq!(bubbles.len(), 1);
        assert_eq!(cards.len(), 6);

        // Zero card<->card overlap
        for i in 0..cards.len() {
            for j in (i + 1)..cards.len() {
                assert_eq!(
                    intersect_area(cards[i].1, cards[j].1),
                    0,
                    "Cards {} {:?} and {} {:?} overlapped!",
                    cards[i].0, cards[i].1, cards[j].0, cards[j].1
                );
            }
            // Zero card<->bubble overlap
            for b in &bubbles {
                assert_eq!(
                    intersect_area(cards[i].1, *b),
                    0,
                    "Card {} {:?} overlapped reply bubble {:?}!",
                    cards[i].0, cards[i].1, b
                );
            }
            // Zero card<->ANY input field overlap!
            for (fi, fr) in field_rects.iter().enumerate() {
                let field_r = Rect::from_arr(*fr);
                assert_eq!(
                    intersect_area(cards[i].1, field_r),
                    0,
                    "Card {} {:?} covered input field #{fi} {:?}!",
                    cards[i].0, cards[i].1, field_r
                );
            }
        }
    }

    #[test]
    fn t1_t6_scroll_delta_pins_edges_and_snaps_rigidly_with_zero_spring_lag() {
        let plat = MockPlatform::new(Rect::new(100, 100, 1200, 800));
        let mut st = OverlayState::new(PathBuf::from("/tmp/sideline-scroll-test.json"));
        st.upsert(
            PointRequest {
                id: Some("tracked-field".into()),
                kind: Some("callout".into()),
                focal_point: Some([500, 300]),
                clip_rect: Some([100, 160, 1000, 700]),
                text: Some("Font Family".into()),
                ..Default::default()
            },
            &plat,
        )
        .unwrap();
        st.recompute_scene(&plat);
        assert_eq!(st.solved[0].scroll_pin, "");
        assert_eq!(st.solved[0].pin_badge, None);
        let h_visible = st.solved[0].placement.as_ref().unwrap().card_rect.h;

        // Scroll content UP by 220 px -> target moves from y=300 to y=80 (above clip.y=160)
        assert!(st.apply_scroll_delta("tracked-field", 0, -220));
        st.recompute_scene(&plat);
        assert_eq!(st.solved[0].scroll_pin, "top");
        assert_eq!(st.solved[0].pin_badge, Some("↑ Scrolled out of view"));
        // Card MUST grow vertically to fit the "↑ Scrolled out of view" kicker cleanly (zero clipping!)
        let pl_r = st.solved[0].placement.as_ref().unwrap().card_rect;
        assert!(pl_r.h > h_visible, "out-of-view card must grow for badge ({} vs {})", pl_r.h, h_visible);
        assert!(pl_r.y >= 10, "out-of-view card must stay fully inside work area: {:?}", pl_r);
        // Rigid snap: anim_card matches placement.card_rect with ZERO spring lag!
        let pl_arr = pl_r.to_arr();
        let anim = st.solved[0].anim_card.unwrap();
        assert!((anim[0] - pl_arr[0] as f64).abs() < 0.01 && (anim[1] - pl_arr[1] as f64).abs() < 0.01);

        // Scroll back DOWN by 220 px -> cleanly re-enters scrollport!
        assert!(st.apply_scroll_delta("tracked-field", 0, 220));
        st.recompute_scene(&plat);
        assert_eq!(st.solved[0].scroll_pin, "");
        assert_eq!(st.solved[0].pin_badge, None);

        // Tier-1 UIA tracking update on a 480x49 input box MUST preserve compact 20x20 beacon size
        // centered on the input (never detaching the arrow 240px away!) and smoothly glide instead of teleporting!
        assert!(st.set_tracked_target_abs("tracked-field", Rect::new(400, 420, 480, 49), (0, 0)));
        st.recompute_scene(&plat);
        let t_after = st.solved[0].target_rect;
        assert!(t_after.w <= 24 && t_after.h <= 24, "beacon target must stay compact, got {}x{}", t_after.w, t_after.h);
        assert_eq!(t_after.cx(), 400 + 240);
        assert_eq!(t_after.cy(), 420 + 24);
        let at = st.solved[0].anim_target.unwrap();
        assert!((at[1] - t_after.y as f64).abs() > 1.0, "UIA scroll update should glide smoothly rather than teleporting");
        assert!(st.has_active_animations(Instant::now()));
    }
}
