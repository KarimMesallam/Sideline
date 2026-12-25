#![cfg_attr(not(windows), allow(dead_code))]
//! Phase 2C Multi-Signal Grounding Fusion (`sideline-grounding`).
//!
//! Combines three zero-VRAM, pure-Rust/WinRT signals to eliminate vision-only coordinate drift:
//!   - **Adaptive 2-Path Capture Router**: 1:1 native foreground window crop (`<= 2.6 MP`) vs full desktop.
//!   - **Tier 1 (Lazy MTA UIA `IUIAutomation6`)**: 4-step interactive control center-snap
//!     (whitelist + area cap + upward composite promotion + 9-point ring probe), zero browser event sinks,
//!     and Acrobat Protected Mode bypass.
//!   - **Tier 2 (`2×` Upscaled Bilingual `en`+`ar` WinRT OCR)**: fuzzy text/phrase bounding-box matching
//!     that handles STT spelling drift (e.g. `"Vendana"` / `"Van Dana"` -> `"Vandana"`) in ~15–25 ms CPU.

#[cfg(windows)]
pub mod ocr_snap;
pub mod tracker;
#[cfg(windows)]
pub mod uia;

use crate::layout::Rect;

pub const MAX_NATIVE_CROP_AREA_PX: i64 = 2_600_000; // 2.6 MP (covers half-UWQHD 1720x1392 & 1920x1200)

#[derive(Debug, Clone)]
pub struct OcrWordBox {
    pub text: String,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct SnapResult {
    pub screen_x: f32,
    pub screen_y: f32,
    pub rect: Rect,
    pub clip_rect: Option<Rect>,
    pub uia_anchor_id: Option<u64>,
    pub tier: &'static str,
    pub label: String,
    pub is_enabled: bool,
    pub score: f32,
}

/// Decides whether to use **Path 1 (`1:1` native foreground window crop)** or **Path 2 (full desktop)**.
/// Uses Path 1 whenever the active foreground window fits within `2.6 MP` (keeping 12 px UI text at
/// crisp 8.0–8.6 px cap-height!) and the query does not ask about desktop/taskbar/multi-window items.
pub fn choose_capture_region(fg_rect: Option<Rect>, vscreen: Rect, query: &str) -> Option<Rect> {
    let fg = fg_rect?;
    if fg.w < 320 || fg.h < 240 {
        return None;
    }
    let area = (fg.w as i64) * (fg.h as i64);
    if area <= 0 || area > MAX_NATIVE_CROP_AREA_PX {
        return None;
    }
    // If foreground already covers >= 85% of the screen, full screen path is equivalent
    let vs_area = ((vscreen.w.max(1)) as i64) * ((vscreen.h.max(1)) as i64);
    if area * 100 >= vs_area * 85 {
        return None;
    }
    let low = query.to_ascii_lowercase();
    let global_cues = [
        "taskbar",
        "windows search",
        "start menu",
        "start button",
        "system tray",
        "notification",
        "desktop",
        "other window",
        "both windows",
        "all windows",
        "every window",
        "second monitor",
        "other monitor",
        "left monitor",
        "right monitor",
        "left window",
        "right window",
    ];
    if global_cues.iter().any(|kw| low.contains(kw)) {
        return None;
    }
    // Clamp crop strictly inside virtual screen
    let left = fg.x.max(vscreen.x);
    let top = fg.y.max(vscreen.y);
    let right = fg.right().min(vscreen.right());
    let bottom = fg.bottom().min(vscreen.bottom());
    let cw = right - left;
    let ch = bottom - top;
    if cw < 320 || ch < 240 {
        return None;
    }
    Some(Rect::new(left, top, cw, ch))
}

/// Maps normalized `[u, v]` inside a cropped window region back into `[0.0..1.0]` virtual-screen space.
pub fn remap_crop_norm_to_screen(crop: Rect, vscreen: Rect, u: f32, v: f32) -> [f32; 2] {
    let sx = crop.x as f32 + u.clamp(0.0, 1.0) * (crop.w as f32);
    let sy = crop.y as f32 + v.clamp(0.0, 1.0) * (crop.h as f32);
    let nu = ((sx - vscreen.x as f32) / (vscreen.w.max(1) as f32)).clamp(0.0, 1.0);
    let nv = ((sy - vscreen.y as f32) / (vscreen.h.max(1) as f32)).clamp(0.0, 1.0);
    [nu, nv]
}

/// Normalizes a Unicode word for matching (lowercased, strips punctuation & possessive `'s`/`’s`).
pub fn normalize_token(raw: &str) -> String {
    let trimmed = raw
        .trim()
        .trim_end_matches("'s")
        .trim_end_matches("’s")
        .trim_end_matches("'S")
        .trim_end_matches("’S");
    trimmed
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Extracts salient searchable keywords from a pointer label (e.g. `"Vandana’s message"` -> `["vandana"]`).
pub fn extract_target_tokens(label: &str) -> Vec<String> {
    const STOP: &[&str] = &[
        "the", "a", "an", "to", "of", "on", "in", "at", "for", "from", "this", "that", "here",
        "button", "btn", "icon", "field", "input", "box", "dropdown", "slider", "tab", "link",
        "menu", "item", "control", "element", "message", "msg", "chat", "row", "line", "heading",
        "title", "label", "section", "header", "bar", "panel", "card", "area", "option", "click",
        "point", "select", "open", "show", "your", "my", "is", "are",
        // Conceptual UI widget/region descriptors that are almost never literal on-screen labels
        // (prevents e.g. "terminal prompt" from matching random "Terminal" text in a sidebar/log!)
        "terminal", "prompt", "command", "console", "shell", "sidebar", "pane", "window",
        "cursor", "editor", "canvas", "text", "textbox", "textarea", "screen", "region",
    ];
    label
        .split(|c: char| !c.is_alphanumeric() && c != '\'' && c != '’')
        .map(normalize_token)
        .filter(|t| t.chars().count() >= 2 && !STOP.contains(&t.as_str()))
        .collect()
}

/// Standard Levenshtein edit distance over Unicode scalar values.
pub fn levenshtein(a: &str, b: &str) -> usize {
    let av: Vec<char> = a.chars().collect();
    let bv: Vec<char> = b.chars().collect();
    if av.is_empty() {
        return bv.len();
    }
    if bv.is_empty() {
        return av.len();
    }
    let mut prev: Vec<usize> = (0..=bv.len()).collect();
    let mut curr = vec![0usize; bv.len() + 1];
    for (i, &ac) in av.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &bc) in bv.iter().enumerate() {
            let cost = usize::from(ac != bc);
            curr[j + 1] = (prev[j + 1] + 1).min(curr[j] + 1).min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[bv.len()]
}

fn char_similarity(a: &str, b: &str) -> f32 {
    let max_len = a.chars().count().max(b.chars().count());
    if max_len == 0 {
        return 0.0;
    }
    let d = levenshtein(a, b);
    1.0 - (d as f32 / max_len as f32)
}

/// Fuzzy-matches a pointer label against extracted native OCR word boxes.
/// Handles:
///   - Single-word exact & typo matches (`"Vendana"` -> `"Vandana"`, `sim >= 0.72`),
///   - Split STT names (`"Van Dana"` joined -> `"Vandana"`, `sim = 1.0`),
///   - Multi-word phrases (`"Save Defaults"`, `"Theme Preset"`),
///   - Proximity disambiguation toward `hint_xy` when duplicate labels exist on screen!
pub fn match_ocr_target(
    words: &[OcrWordBox],
    target_label: &str,
    hint_xy: Option<(f32, f32)>,
    screen_diag: f32,
) -> Option<SnapResult> {
    if words.is_empty() {
        return None;
    }
    let tokens = extract_target_tokens(target_label);
    if tokens.is_empty() {
        return None;
    }
    // Never let a single generic platform/app token (e.g. "Windows Terminal" -> ["windows"])
    // hijack unrelated status text like "Online · windows 3440x1440"!
    if tokens.len() == 1
        && matches!(
            tokens[0].as_str(),
            "windows" | "chrome" | "edge" | "browser" | "desktop" | "app" | "sideline"
        )
    {
        return None;
    }
    let joined_target: String = tokens.concat();
    let norm_words: Vec<String> = words.iter().map(|w| normalize_token(&w.text)).collect();
    let diag = screen_diag.max(1000.0);

    let mut best: Option<SnapResult> = None;
    let consider = |best: &mut Option<SnapResult>,
                    sim: f32,
                    x0: f32,
                    y0: f32,
                    x1: f32,
                    y1: f32,
                    matched_lbl: String| {
        if sim < 0.72 {
            return;
        }
        let cx = (x0 + x1) * 0.5;
        let cy = (y0 + y1) * 0.5;
        let prox_bonus = if let Some((hx, hy)) = hint_xy {
            let dist = ((cx - hx).hypot(cy - hy) / diag).min(1.0);
            (1.0 - dist) * 0.16
        } else {
            0.0
        };
        let total = sim + prox_bonus;
        let replace = match best {
            None => true,
            Some(cur) => total > cur.score,
        };
        if replace {
            *best = Some(SnapResult {
                screen_x: cx,
                screen_y: cy,
                rect: Rect::new(
                    x0.round() as i32,
                    y0.round() as i32,
                    (x1 - x0).max(1.0).round() as i32,
                    (y1 - y0).max(1.0).round() as i32,
                ),
                clip_rect: None,
                uia_anchor_id: None,
                tier: "ocr",
                label: matched_lbl,
                is_enabled: true,
                score: total,
            });
        }
    };

    // 1. Single-word match (also matches joined STT splits like "van dana" -> "vandana")
    for (i, w) in words.iter().enumerate() {
        let nw = &norm_words[i];
        if nw.chars().count() < 2 {
            continue;
        }
        if tokens.len() == 1 {
            let sim = char_similarity(&tokens[0], nw);
            // Require stricter match on short 2-3 char tokens to avoid false positives
            let min_sim = if tokens[0].chars().count() <= 3 { 0.99 } else { 0.74 };
            if sim >= min_sim {
                consider(&mut best, sim, w.x, w.y, w.x + w.w, w.y + w.h, w.text.clone());
            }
        } else if joined_target.chars().count() >= 5 {
            let sim = char_similarity(&joined_target, nw);
            if sim >= 0.80 {
                consider(&mut best, sim, w.x, w.y, w.x + w.w, w.y + w.h, w.text.clone());
            }
        }
    }

    // 2. Contiguous multi-word phrase match on the same visual line (e.g. "Save Defaults")
    if tokens.len() >= 2 && tokens.len() <= 5 {
        let n = tokens.len();
        for start in 0..words.len() {
            if start + n > words.len() {
                break;
            }
            let first = &words[start];
            let mut x0 = first.x;
            let mut y0 = first.y;
            let mut x1 = first.x + first.w;
            let mut y1 = first.y + first.h;
            let mut sim_sum = char_similarity(&tokens[0], &norm_words[start]);
            if sim_sum < 0.70 {
                continue;
            }
            let mut ok = true;
            let mut prev = first;
            let mut matched_parts = vec![first.text.clone()];
            for k in 1..n {
                let cur = &words[start + k];
                let line_h = prev.h.max(cur.h).max(12.0);
                let dy = ((cur.y + cur.h * 0.5) - (prev.y + prev.h * 0.5)).abs();
                let dx = cur.x - (prev.x + prev.w);
                if dy > line_h * 1.15 || dx < -line_h * 0.5 || dx > line_h * 3.2 {
                    ok = false;
                    break;
                }
                let s = char_similarity(&tokens[k], &norm_words[start + k]);
                if s < 0.70 {
                    ok = false;
                    break;
                }
                sim_sum += s;
                x0 = x0.min(cur.x);
                y0 = y0.min(cur.y);
                x1 = x1.max(cur.x + cur.w);
                y1 = y1.max(cur.y + cur.h);
                matched_parts.push(cur.text.clone());
                prev = cur;
            }
            if ok {
                let avg_sim = sim_sum / (n as f32);
                consider(&mut best, avg_sim + 0.06, x0, y0, x1, y1, matched_parts.join(" "));
            }
        }
    }

    // 3. Fallback: if multi-word label has one distinctive long token (e.g. a person's name >= 5 chars)
    // and no full phrase matched, allow matching that unique proper token (skipping generic app name "sideline"),
    // ONLY within 30% of screen diagonal from `hint_xy` when a VLM hint is present (prevents cross-screen hijacks!).
    if best.is_none()
        && tokens.len() >= 2
        && let Some(longest) = tokens
            .iter()
            .filter(|t| t.as_str() != "sideline")
            .max_by_key(|t| t.chars().count())
        && longest.chars().count() >= 5
    {
        for (i, w) in words.iter().enumerate() {
            if let Some((hx, hy)) = hint_xy {
                let cx = w.x + w.w * 0.5;
                let cy = w.y + w.h * 0.5;
                if (cx - hx).hypot(cy - hy) > diag * 0.30 {
                    continue;
                }
            }
            let sim = char_similarity(longest, &norm_words[i]);
            if sim >= 0.80 {
                consider(&mut best, sim, w.x, w.y, w.x + w.w, w.y + w.h, w.text.clone());
            }
        }
    }

    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adaptive_capture_router_uses_1to1_crop_for_half_ultrawide_and_skips_for_taskbar() {
        let vs = Rect::new(0, 0, 3440, 1440);
        let half_win = Rect::new(0, 0, 1720, 1392); // 2.39 MP <= 2.6 MP
        assert_eq!(
            choose_capture_region(Some(half_win), vs, "Point to Vandana's message"),
            Some(half_win)
        );
        // Taskbar query forces full virtual desktop (Path 2)
        assert_eq!(
            choose_capture_region(Some(half_win), vs, "Point to the Windows Search icon on the taskbar"),
            None
        );
        // Maximized 3440x1440 (> 2.6 MP) forces full desktop (Path 2)
        let max_win = Rect::new(0, 0, 3440, 1392);
        assert_eq!(
            choose_capture_region(Some(max_win), vs, "Point to Vandana's message"),
            None
        );
    }

    #[test]
    fn remap_crop_norm_to_screen_preserves_exact_coordinates() {
        let vs = Rect::new(0, 0, 3440, 1440);
        let crop = Rect::new(1720, 0, 1720, 1440);
        let mapped = remap_crop_norm_to_screen(crop, vs, 0.5, 0.25);
        assert!((mapped[0] - 0.75).abs() < 1e-4);
        assert!((mapped[1] - 0.25).abs() < 1e-4);
    }

    #[test]
    fn ocr_fuzzy_matcher_handles_stt_typos_split_names_phrases_and_arabic() {
        let words = vec![
            OcrWordBox { text: "Sophia".into(), x: 180.0, y: 170.0, w: 62.0, h: 18.0 },
            OcrWordBox { text: "Emmy".into(), x: 180.0, y: 240.0, w: 50.0, h: 18.0 },
            OcrWordBox { text: "Vandana".into(), x: 180.0, y: 310.0, w: 74.0, h: 18.0 },
            OcrWordBox { text: "Save".into(), x: 1888.0, y: 497.0, w: 46.0, h: 20.0 },
            OcrWordBox { text: "Defaults".into(), x: 1940.0, y: 497.0, w: 72.0, h: 20.0 },
            OcrWordBox { text: "حفظ".into(), x: 600.0, y: 500.0, w: 40.0, h: 20.0 },
            OcrWordBox { text: "الإعدادات".into(), x: 646.0, y: 500.0, w: 80.0, h: 20.0 },
            OcrWordBox { text: "Sideline".into(), x: 40.0, y: 20.0, w: 80.0, h: 24.0 },
            OcrWordBox { text: "Terminal".into(), x: 3200.0, y: 1000.0, w: 74.0, h: 20.0 },
        ];

        // STT typo "Vendana’s message" -> snaps dead-center on "Vandana"!
        let m1 = match_ocr_target(&words, "Vendana’s message", Some((200.0, 300.0)), 3729.0).unwrap();
        assert_eq!(m1.label, "Vandana");
        assert!((m1.screen_x - 217.0).abs() < 0.5 && (m1.screen_y - 319.0).abs() < 0.5);

        // Split STT name "Van Dana's message" -> joins to "vandana" and snaps dead-center!
        let m2 = match_ocr_target(&words, "Van Dana's message", None, 3729.0).unwrap();
        assert_eq!(m2.label, "Vandana");

        // Multi-word phrase "Save Defaults button" -> spans both words!
        let m3 = match_ocr_target(&words, "Save Defaults button", None, 3729.0).unwrap();
        assert_eq!(m3.label, "Save Defaults");
        assert!((m3.screen_x - 1950.0).abs() < 0.5);

        // Arabic phrase match!
        let m4 = match_ocr_target(&words, "حفظ الإعدادات", None, 3729.0).unwrap();
        assert_eq!(m4.label, "حفظ الإعدادات");
        assert!((m4.screen_x - 663.0).abs() < 0.5);

        // Missing element must return None (never false-lock!)
        assert!(match_ocr_target(&words, "Launch Nuclear Reactor", None, 3729.0).is_none());
        // Generic "Sideline" header must NOT falsely match "Quick Ask Sideline" when "Quick Ask" isn't present!
        assert!(match_ocr_target(&words, "Quick Ask Sideline", None, 3729.0).is_none());
        // Conceptual widgets like "terminal prompt" must NEVER hijack random "Terminal" text in a sidebar!
        assert!(match_ocr_target(&words, "terminal prompt", Some((500.0, 1170.0)), 3729.0).is_none());
        assert!(match_ocr_target(&words, "Terminal input field", Some((500.0, 1170.0)), 3729.0).is_none());
    }
}
