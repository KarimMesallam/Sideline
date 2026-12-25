//! Pure-Rust deterministic spatial layout, visual emptiness & overlap relaxation solver.
//!
//! 100% OS-independent and sub-millisecond (<0.1 ms). All coordinates are unified
//! physical desktop pixels `[x, y, w, h]` (supporting negative multi-monitor origins).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }
    pub const fn from_arr(a: [i32; 4]) -> Self {
        Self::new(a[0], a[1], a[2], a[3])
    }
    pub const fn to_arr(self) -> [i32; 4] {
        [self.x, self.y, self.w, self.h]
    }
    pub const fn right(self) -> i32 {
        self.x + self.w
    }
    pub const fn bottom(self) -> i32 {
        self.y + self.h
    }
    pub const fn area(self) -> i64 {
        if self.w <= 0 || self.h <= 0 {
            0
        } else {
            self.w as i64 * self.h as i64
        }
    }
    pub const fn cx(self) -> i32 {
        self.x + self.w / 2
    }
    pub const fn cy(self) -> i32 {
        self.y + self.h / 2
    }
    pub const fn inflate(self, pad: i32) -> Self {
        Self::new(self.x - pad, self.y - pad, self.w + 2 * pad, self.h + 2 * pad)
    }
}

pub type Point = [i32; 2];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Placement {
    pub card_rect: Rect,
    pub side: String,
    pub arrow_from: Point,
    pub arrow_to: Point,
    pub uses_leader: bool,
}

pub fn intersect_area(a: Rect, b: Rect) -> i64 {
    let ix1 = a.x.max(b.x);
    let iy1 = a.y.max(b.y);
    let ix2 = a.right().min(b.right());
    let iy2 = a.bottom().min(b.bottom());
    if ix2 <= ix1 || iy2 <= iy1 {
        0
    } else {
        (ix2 - ix1) as i64 * (iy2 - iy1) as i64
    }
}

pub fn inside_rect(inner: Rect, outer: Rect, margin: i32) -> bool {
    inner.x >= outer.x + margin
        && inner.y >= outer.y + margin
        && inner.right() <= outer.right() - margin
        && inner.bottom() <= outer.bottom() - margin
}

/// Direction in which a content-anchored target has scrolled past its scrollport (`R_clip`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScrollEdgePin {
    #[default]
    None,
    Top,
    Bottom,
    Left,
    Right,
}

impl ScrollEdgePin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "",
            Self::Top => "top",
            Self::Bottom => "bottom",
            Self::Left => "left",
            Self::Right => "right",
        }
    }

    pub fn badge_text(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Top => Some("↑ Scrolled out of view"),
            Self::Bottom => Some("↓ Scrolled out of view"),
            Self::Left => Some("← Scrolled out of view"),
            Self::Right => Some("→ Scrolled out of view"),
        }
    }
}

/// Clips a tracked `target` against its active scrollport `clip` (`R_clip`).
/// When the target scrolls outside `clip`, pins the beacon cleanly to the nearest
/// scrollport boundary edge and reports the 4-way `ScrollEdgePin` direction.
pub fn clip_target_to_scrollport(target: Rect, clip: Rect) -> (Rect, ScrollEdgePin) {
    if clip.w < 32 || clip.h < 32 {
        return (target, ScrollEdgePin::None);
    }
    let cx = target.cx();
    let cy = target.cy();
    let inset = 10;
    let clamped_x = cx.clamp(clip.x + inset, (clip.right() - inset).max(clip.x + inset));
    let clamped_y = cy.clamp(clip.y + inset, (clip.bottom() - inset).max(clip.y + inset));

    let dx_out = if cx < clip.x {
        clip.x - cx
    } else if cx > clip.right() {
        cx - clip.right()
    } else {
        0
    };
    let dy_out = if cy < clip.y {
        clip.y - cy
    } else if cy > clip.bottom() {
        cy - clip.bottom()
    } else {
        0
    };

    if dx_out == 0 && dy_out == 0 {
        return (target, ScrollEdgePin::None);
    }

    if dy_out >= dx_out {
        if cy < clip.y {
            (Rect::new(clamped_x - 8, clip.y + 4, 16, 16), ScrollEdgePin::Top)
        } else {
            (Rect::new(clamped_x - 8, clip.bottom() - 20, 16, 16), ScrollEdgePin::Bottom)
        }
    } else if cx < clip.x {
        (Rect::new(clip.x + 4, clamped_y - 8, 16, 16), ScrollEdgePin::Left)
    } else {
        (Rect::new(clip.right() - 20, clamped_y - 8, 16, 16), ScrollEdgePin::Right)
    }
}

pub fn clamp_rect(r: Rect, bounds: Rect, margin: i32) -> Rect {
    let min_x = bounds.x + margin;
    let min_y = bounds.y + margin;
    let max_x = min_x.max(bounds.right() - margin - r.w);
    let max_y = min_y.max(bounds.bottom() - margin - r.h);
    Rect::new(r.x.clamp(min_x, max_x), r.y.clamp(min_y, max_y), r.w, r.h)
}

/// Returns true if higher-Z windows cover >= `threshold` of `target`.
pub fn is_target_occluded(target: Rect, occluders: &[Rect], threshold: f64) -> bool {
    let area = target.area();
    if area <= 0 || occluders.is_empty() {
        return false;
    }
    for &occ in occluders {
        if intersect_area(target, occ) as f64 / area as f64 >= threshold {
            return true;
        }
    }
    if occluders.len() == 1 {
        return false;
    }
    // 8x8 sample grid for multi-window union coverage (ponytail: 64 pts vs polygon boolean union)
    let mut covered = 0u32;
    for gx in 0..8 {
        let px = target.x as f64 + (gx as f64 + 0.5) * target.w as f64 / 8.0;
        for gy in 0..8 {
            let py = target.y as f64 + (gy as f64 + 0.5) * target.h as f64 / 8.0;
            if occluders.iter().any(|o| {
                px >= o.x as f64
                    && px <= o.right() as f64
                    && py >= o.y as f64
                    && py <= o.bottom() as f64
            }) {
                covered += 1;
            }
        }
    }
    (covered as f64 / 64.0) >= threshold
}

/// Connects the nearest facing edges between `card` and `target`.
pub fn compute_leader_points(card: Rect, target: Rect) -> (Point, Point) {
    let dx = target.cx() - card.cx();
    let dy = target.cy() - card.cy();
    if dx.abs() >= dy.abs() {
        if dx >= 0 {
            let fy = target.cy().clamp(card.y + 10, (card.bottom() - 10).max(card.y + 10));
            let ty = fy.clamp(target.y + 4, (target.bottom() - 4).max(target.y + 4));
            ([card.right(), fy], [target.x, ty])
        } else {
            let fy = target.cy().clamp(card.y + 10, (card.bottom() - 10).max(card.y + 10));
            let ty = fy.clamp(target.y + 4, (target.bottom() - 4).max(target.y + 4));
            ([card.x, fy], [target.right(), ty])
        }
    } else if dy >= 0 {
        let fx = target.cx().clamp(card.x + 12, (card.right() - 12).max(card.x + 12));
        let tx = fx.clamp(target.x + 4, (target.right() - 4).max(target.x + 4));
        ([fx, card.bottom()], [tx, target.y])
    } else {
        let fx = target.cx().clamp(card.x + 12, (card.right() - 12).max(card.x + 12));
        let tx = fx.clamp(target.x + 4, (target.right() - 4).max(target.x + 4));
        ([fx, card.y], [tx, target.bottom()])
    }
}

fn overlap_total(cand: Rect, blockers: &[Rect], pad: i32) -> i64 {
    let c = if pad > 0 { cand.inflate(pad) } else { cand };
    blockers.iter().map(|&b| intersect_area(c, b)).sum()
}

/// Picks the quietest, least-obstructive non-anchored zone on screen for a floating reply
/// bubble (or multi-bubble conversational stack) with hysteresis so bubbles never jump
/// across the monitor on small pixel-busyness jitter.
pub fn solve_bubble_stack_origin_sticky(
    stack_size: (i32, i32),
    work_area: Rect,
    placed_rects: &[Rect],
    busy_grid: Option<&BusyGrid>,
    position: &str,
    preferred_zone: Option<&str>,
) -> (Rect, &'static str) {
    let (sw, sh) = stack_size;
    let pad = 28;
    let rx = work_area.right() - pad - sw;
    let lx = work_area.x + pad;
    let ty = work_area.y + pad + 32;
    let my = work_area.cy() - sh / 2;
    let by = work_area.bottom() - pad - sh;

    let explicit: Option<(Rect, &'static str)> = match position {
        "top-right" => Some((Rect::new(rx, ty, sw, sh), "top-right")),
        "mid-right" | "right" => Some((Rect::new(rx, my, sw, sh), "mid-right")),
        "bottom-right" => Some((Rect::new(rx, by, sw, sh), "bottom-right")),
        "top-left" => Some((Rect::new(lx, ty, sw, sh), "top-left")),
        "mid-left" | "left" => Some((Rect::new(lx, my, sw, sh), "mid-left")),
        "bottom-left" => Some((Rect::new(lx, by, sw, sh), "bottom-left")),
        _ => None,
    };
    if let Some((r, name)) = explicit {
        return (clamp_rect(r, work_area, 16), name);
    }

    // Calm, predictable corner hierarchy: strongly favor top-right HUD home so bubbles
    // stay in one reliable spot unless the right side is genuinely cluttered or occupied.
    let zones: [(&'static str, Rect, f64); 5] = [
        ("top-right", Rect::new(rx, ty, sw, sh), 0.0),
        ("mid-right", Rect::new(rx, my, sw, sh), 65.0),
        ("bottom-right", Rect::new(rx, by, sw, sh), 85.0),
        ("top-left", Rect::new(lx, ty, sw, sh), 220.0),
        ("bottom-left", Rect::new(lx, by, sw, sh), 260.0),
    ];

    let mut best = (clamp_rect(zones[0].1, work_area, 16), zones[0].0);
    let mut best_cost = f64::INFINITY;
    for (name, raw, bias) in zones {
        let cand = clamp_rect(raw, work_area, 16);
        let ov_placed = overlap_total(cand, placed_rects, 14) as f64 * 400.0;
        let busy_pen = busy_grid.map_or(0.0, |g| g.avg_busyness(cand, work_area) * 420.0);
        let sticky_bonus = if preferred_zone == Some(name) { -180.0 } else { 0.0 };
        let cost = ov_placed + busy_pen + bias + sticky_bonus;
        if cost < best_cost {
            best_cost = cost;
            best = (cand, name);
        }
    }
    best
}

/// Places a window-anchored callout/note cleanly without covering target, controls, or sibling cards.
///
/// Priority:
/// 1. Open whitespace INSIDE `win_rect` adjacent to `target_rect`.
/// 2. Outside `win_rect` margin (right -> left -> bottom -> top) inside `work_area`,
///    auto-flipping when the window approaches a screen edge.
/// 3. Least-overlapping corner dock inside `work_area` (maximized dense app fallback).
#[allow(clippy::too_many_arguments)]
pub fn solve_callout_placement(
    win_rect: Rect,
    target_rect: Rect,
    card_size: (i32, i32),
    work_area: Rect,
    obstacles: &[Rect],
    placed_rects: &[Rect],
    prefer: &str,
    gutter: i32,
) -> Placement {
    let (cw, ch) = card_size;
    let gap = 14;
    let screen_pad = 10;
    let t_cx = target_rect.cx();
    let t_cy = target_rect.cy();

    let fit_clear = |cand: Rect, vertical: bool| -> Option<Rect> {
        let c = clamp_rect(cand, work_area, screen_pad);
        if overlap_total(c, placed_rects, gutter) == 0 {
            return Some(c);
        }
        let step = if vertical { ch + gutter } else { cw + gutter };
        for mult in [1, -1, 2, -2, 3, -3] {
            let shifted = if vertical {
                Rect::new(c.x, c.y + mult * step, cw, ch)
            } else {
                Rect::new(c.x + mult * step, c.y, cw, ch)
            };
            if inside_rect(shifted, work_area, screen_pad)
                && overlap_total(shifted, placed_rects, gutter) == 0
            {
                return Some(shifted);
            }
        }
        None
    };

    // Tier 1: Inside-window whitespace
    if prefer != "margin" {
        let in_cands = [
            ("in_right", Rect::new(target_rect.right() + gap, t_cy - ch / 2, cw, ch)),
            ("in_bottom", Rect::new(t_cx - cw / 2, target_rect.bottom() + gap, cw, ch)),
            ("in_left", Rect::new(target_rect.x - gap - cw, t_cy - ch / 2, cw, ch)),
            ("in_top", Rect::new(t_cx - cw / 2, target_rect.y - gap - ch, cw, ch)),
        ];
        let mut blockers = Vec::with_capacity(obstacles.len() + 1);
        blockers.push(target_rect);
        blockers.extend_from_slice(obstacles);

        for (side, raw) in in_cands {
            if inside_rect(raw, win_rect, 10)
                && inside_rect(raw, work_area, screen_pad)
                && overlap_total(raw, &blockers, 6) == 0
                && overlap_total(raw, placed_rects, gutter) == 0
            {
                let (pf, pt) = compute_leader_points(raw, target_rect);
                return Placement {
                    card_rect: raw,
                    side: side.into(),
                    arrow_from: pf,
                    arrow_to: pt,
                    uses_leader: true,
                };
            }
        }
    }

    // Tier 2: Outside-window margins (auto-flips at screen edge)
    let mg = 16;
    let base_out = [
        ("out_right", Rect::new(win_rect.right() + mg, t_cy - ch / 2, cw, ch), true),
        ("out_left", Rect::new(win_rect.x - mg - cw, t_cy - ch / 2, cw, ch), true),
        ("out_bottom", Rect::new(t_cx - cw / 2, win_rect.bottom() + mg, cw, ch), false),
        ("out_top", Rect::new(t_cx - cw / 2, win_rect.y - mg - ch, cw, ch), false),
    ];
    let order = match prefer {
        "left" | "out_left" => [1, 0, 2, 3],
        "top" | "out_top" => [3, 2, 0, 1],
        "bottom" | "out_bottom" => [2, 3, 0, 1],
        _ => [0, 1, 2, 3],
    };

    for idx in order {
        let (side, mut raw, vert) = base_out[idx];
        if !inside_rect(raw, work_area, screen_pad) {
            let clamped = clamp_rect(raw, work_area, screen_pad);
            if intersect_area(clamped, win_rect) > 0 {
                continue;
            }
            raw = clamped;
        }
        if let Some(fitted) = fit_clear(raw, vert)
            && intersect_area(fitted, win_rect) == 0 {
                let (pf, pt) = compute_leader_points(fitted, target_rect);
                return Placement {
                    card_rect: fitted,
                    side: side.into(),
                    arrow_from: pf,
                    arrow_to: pt,
                    uses_leader: true,
                };
            }
    }

    // Tier 3: Maximized dense fallback corner dock
    let dp = 18;
    let corners = [
        Rect::new(work_area.right() - dp - cw, work_area.y + dp, cw, ch),
        Rect::new(work_area.right() - dp - cw, work_area.bottom() - dp - ch, cw, ch),
        Rect::new(work_area.x + dp, work_area.bottom() - dp - ch, cw, ch),
        Rect::new(work_area.x + dp, work_area.y + dp, cw, ch),
    ];
    let mut best_rect = corners[0];
    let mut best_cost = f64::INFINITY;
    for c in corners {
        let cand = fit_clear(c, true).unwrap_or_else(|| clamp_rect(c, work_area, screen_pad));
        let t_ov = intersect_area(cand.inflate(8), target_rect) as f64 * 100.0;
        let p_ov = overlap_total(cand, placed_rects, gutter) as f64 * 50.0;
        let o_ov = overlap_total(cand, obstacles, 4) as f64;
        let dist = ((cand.cx() - t_cx).abs() + (cand.cy() - t_cy).abs()) as f64;
        let cost = t_ov + p_ov + o_ov + dist * 0.5;
        if cost < best_cost {
            best_cost = cost;
            best_rect = cand;
        }
    }
    let (pf, pt) = compute_leader_points(best_rect, target_rect);
    Placement {
        card_rect: best_rect,
        side: "dock".into(),
        arrow_from: pf,
        arrow_to: pt,
        uses_leader: true,
    }
}

/// Normalized visual edge-energy grid (`rows x cols`, values `0.0..=1.0`).
#[derive(Debug, Clone)]
pub struct BusyGrid {
    pub cols: usize,
    pub rows: usize,
    pub cells: Vec<f32>,
}

impl BusyGrid {
    pub fn avg_busyness(&self, cand: Rect, work_area: Rect) -> f64 {
        if self.cols == 0 || self.rows == 0 || work_area.w <= 0 || work_area.h <= 0 {
            return 0.0;
        }
        let x0 = (((cand.x - work_area.x) as i64 * self.cols as i64) / work_area.w as i64)
            .clamp(0, self.cols as i64 - 1) as usize;
        let x1 = ((((cand.right() - work_area.x) as i64 * self.cols as i64) / work_area.w as i64) + 1)
            .clamp(x0 as i64 + 1, self.cols as i64) as usize;
        let y0 = (((cand.y - work_area.y) as i64 * self.rows as i64) / work_area.h as i64)
            .clamp(0, self.rows as i64 - 1) as usize;
        let y1 = ((((cand.bottom() - work_area.y) as i64 * self.rows as i64) / work_area.h as i64) + 1)
            .clamp(y0 as i64 + 1, self.rows as i64) as usize;

        let mut sum = 0.0f64;
        let mut cnt = 0usize;
        for gy in y0..y1 {
            let row_off = gy * self.cols;
            for gx in x0..x1 {
                sum += self.cells[row_off + gx] as f64;
                cnt += 1;
            }
        }
        sum / cnt.max(1) as f64
    }
}

/// Places a windowless focal-point card in the cleanest blank visual space around `focal_rect`.
#[allow(clippy::too_many_arguments)]
pub fn solve_focal_placement(
    focal_rect: Rect,
    card_size: (i32, i32),
    work_area: Rect,
    obstacles: &[Rect],
    placed_rects: &[Rect],
    prefer: &str,
    busy_grid: Option<&BusyGrid>,
    gutter: i32,
) -> Placement {
    let (cw, ch) = card_size;
    let fcx = focal_rect.cx();
    let fcy = focal_rect.cy();
    let screen_pad = 14;

    let mut cands: Vec<(String, Rect)> = Vec::with_capacity(32);
    for (ring_idx, gap) in [28, 82, 156, 240].into_iter().enumerate() {
        let suf = if ring_idx == 0 { String::new() } else { format!("_r{ring_idx}") };
        cands.push((format!("focal_right{suf}"), Rect::new(focal_rect.right() + gap, fcy - ch / 2, cw, ch)));
        cands.push((format!("focal_left{suf}"), Rect::new(focal_rect.x - gap - cw, fcy - ch / 2, cw, ch)));
        cands.push((format!("focal_top{suf}"), Rect::new(fcx - cw / 2, focal_rect.y - gap - ch, cw, ch)));
        cands.push((format!("focal_bottom{suf}"), Rect::new(fcx - cw / 2, focal_rect.bottom() + gap, cw, ch)));
        cands.push((format!("focal_tr{suf}"), Rect::new(focal_rect.right() + gap, focal_rect.y - gap - ch, cw, ch)));
        cands.push((format!("focal_tl{suf}"), Rect::new(focal_rect.x - gap - cw, focal_rect.y - gap - ch, cw, ch)));
        cands.push((format!("focal_br{suf}"), Rect::new(focal_rect.right() + gap, focal_rect.bottom() + gap, cw, ch)));
        cands.push((format!("focal_bl{suf}"), Rect::new(focal_rect.x - gap - cw, focal_rect.bottom() + gap, cw, ch)));
    }

    let mut best_side = "focal_right".to_string();
    let mut best_rect = clamp_rect(cands[0].1, work_area, screen_pad);
    let mut best_cost = f64::INFINITY;

    for (side, raw) in cands {
        let cand = clamp_rect(raw, work_area, screen_pad);
        let clamp_shift = ((cand.x - raw.x).abs() + (cand.y - raw.y).abs()) as f64;
        let focal_ov = intersect_area(cand.inflate(12), focal_rect) as f64 * 900.0;
        let placed_ov = overlap_total(cand, placed_rects, gutter) as f64 * 500.0;
        // Always penalize overlapping explicit target/field obstacles even when busy_grid is present!
        let obs_ov = overlap_total(cand, obstacles, 10) as f64 * 700.0;
        let dist = ((cand.cx() - fcx) as f64).hypot((cand.cy() - fcy) as f64);
        let busy_pen = busy_grid.map_or(0.0, |g| g.avg_busyness(cand, work_area) * 4500.0);
        let prefer_bonus = if prefer != "auto" && side.contains(prefer) { -140.0 } else { 0.0 };
        let cost = focal_ov + placed_ov + obs_ov + busy_pen + clamp_shift * 5.0 + dist * 1.2 + prefer_bonus;
        if cost < best_cost {
            best_cost = cost;
            best_side = side;
            best_rect = cand;
        }
    }

    let (pf, pt) = compute_leader_points(best_rect, focal_rect);
    Placement {
        card_rect: best_rect,
        side: best_side,
        arrow_from: pf,
        arrow_to: pt,
        uses_leader: true,
    }
}

/// Checks if two line segments (p1->p2) and (p3->p4) properly intersect.
fn segments_cross(p1: Point, p2: Point, p3: Point, p4: Point) -> bool {
    let orient = |a: Point, b: Point, c: Point| -> i64 {
        (b[0] - a[0]) as i64 * (c[1] - a[1]) as i64 - (b[1] - a[1]) as i64 * (c[0] - a[0]) as i64
    };
    let o1 = orient(p1, p2, p3);
    let o2 = orient(p1, p2, p4);
    let o3 = orient(p3, p4, p1);
    let o4 = orient(p3, p4, p2);
    ((o1 > 0 && o2 < 0) || (o1 < 0 && o2 > 0)) && ((o3 > 0 && o4 < 0) || (o3 < 0 && o4 > 0))
}

/// Deterministically separates overlapping cards with symmetric minimum-translation relaxation,
/// and untangles crossing leader arrows when swapping two nearby cards reduces crossings.
#[cfg_attr(not(test), allow(dead_code))]
pub fn resolve_card_overlaps(
    cards: &[Rect],
    targets: &[Rect],
    work_area: Rect,
    gutter: i32,
    screen_pad: i32,
    max_iters: usize,
) -> Vec<Rect> {
    resolve_card_overlaps_with_obstacles(cards, targets, &[], work_area, gutter, screen_pad, max_iters)
}

/// Full collision solver: separates movable cards from each other, from ALL pointer target fields,
/// AND from fixed obstacles (e.g. visible reply bubble stacks & UIA/OCR control bounding boxes),
/// with a deterministic spiral free-slot fallback if MTV cannot clear a dense cluster.
#[allow(clippy::too_many_arguments)]
pub fn resolve_card_overlaps_with_obstacles(
    cards: &[Rect],
    targets: &[Rect],
    fixed_obstacles: &[Rect],
    work_area: Rect,
    gutter: i32,
    screen_pad: i32,
    max_iters: usize,
) -> Vec<Rect> {
    let n = cards.len();
    if n == 0 {
        return Vec::new();
    }

    let mut pos: Vec<[f64; 4]> = cards
        .iter()
        .map(|c| [c.x as f64, c.y as f64, c.w as f64, c.h as f64])
        .collect();

    let min_x = (work_area.x + screen_pad) as f64;
    let min_y = (work_area.y + screen_pad) as f64;
    let max_xb = (work_area.right() - screen_pad) as f64;
    let max_yb = (work_area.bottom() - screen_pad) as f64;

    let clamp_box = |b: &mut [f64; 4]| {
        b[0] = b[0].clamp(min_x, min_x.max(max_xb - b[2]));
        b[1] = b[1].clamp(min_y, min_y.max(max_yb - b[3]));
    };

    for b in &mut pos {
        clamp_box(b);
    }

    // Combined immutable keep-out zones: all pointer targets + all fixed bubbles/control boxes
    let mut keepout: Vec<Rect> = Vec::with_capacity(targets.len() + fixed_obstacles.len());
    keepout.extend_from_slice(targets);
    keepout.extend_from_slice(fixed_obstacles);

    // 1. Untangle crossing leader arrows by swapping card positions when sizes match closely
    if n >= 2 && targets.len() == n {
        for _ in 0..4 {
            let mut swapped = false;
            for i in 0..n {
                for j in (i + 1)..n {
                    let ri = Rect::new(pos[i][0] as i32, pos[i][1] as i32, pos[i][2] as i32, pos[i][3] as i32);
                    let rj = Rect::new(pos[j][0] as i32, pos[j][1] as i32, pos[j][2] as i32, pos[j][3] as i32);
                    let (fi, ti) = compute_leader_points(ri, targets[i]);
                    let (fj, tj) = compute_leader_points(rj, targets[j]);
                    if segments_cross(fi, ti, fj, tj) {
                        let cx_i = pos[i][0] + pos[i][2] * 0.5;
                        let cy_i = pos[i][1] + pos[i][3] * 0.5;
                        let cx_j = pos[j][0] + pos[j][2] * 0.5;
                        let cy_j = pos[j][1] + pos[j][3] * 0.5;
                        pos[i][0] = cx_j - pos[i][2] * 0.5;
                        pos[i][1] = cy_j - pos[i][3] * 0.5;
                        pos[j][0] = cx_i - pos[j][2] * 0.5;
                        pos[j][1] = cy_i - pos[j][3] * 0.5;
                        clamp_box(&mut pos[i]);
                        clamp_box(&mut pos[j]);
                        swapped = true;
                    }
                }
            }
            if !swapped {
                break;
            }
        }
    }

    // 2. Symmetric 2D MTV relaxation (card<->card AND card<->keepout)
    for _ in 0..max_iters.max(36) {
        let mut moved = false;
        for i in 0..n {
            for j in (i + 1)..n {
                let ov_x = pos[i][0]
                    .add_w(pos[i][2])
                    .min(pos[j][0] + pos[j][2])
                    - pos[i][0].max(pos[j][0])
                    + gutter as f64;
                let ov_y = pos[i][1]
                    .add_w(pos[i][3])
                    .min(pos[j][1] + pos[j][3])
                    - pos[i][1].max(pos[j][1])
                    + gutter as f64;
                if ov_x <= 0.0 || ov_y <= 0.0 {
                    continue;
                }
                moved = true;
                let acx = pos[i][0] + pos[i][2] * 0.5;
                let acy = pos[i][1] + pos[i][3] * 0.5;
                let bcx = pos[j][0] + pos[j][2] * 0.5;
                let bcy = pos[j][1] + pos[j][3] * 0.5;

                if ov_y <= ov_x * 1.15 {
                    let sign = if acy < bcy || (acy == bcy && i < j) { -1.0 } else { 1.0 };
                    let shift = ov_y * 0.52;
                    pos[i][1] += sign * shift;
                    pos[j][1] -= sign * shift;
                } else {
                    let sign = if acx < bcx || (acx == bcx && i < j) { -1.0 } else { 1.0 };
                    let shift = ov_x * 0.52;
                    pos[i][0] += sign * shift;
                    pos[j][0] -= sign * shift;
                }
                clamp_box(&mut pos[i]);
                clamp_box(&mut pos[j]);
            }
        }

        // Keep separated cards off every target control, input field, and fixed bubble stack!
        for b in &mut pos {
            for &t in &keepout {
                let ov_x = (b[0] + b[2]).min(t.right() as f64) - b[0].max(t.x as f64) + 10.0;
                let ov_y = (b[1] + b[3]).min(t.bottom() as f64) - b[1].max(t.y as f64) + 10.0;
                if ov_x <= 0.0 || ov_y <= 0.0 {
                    continue;
                }
                moved = true;
                let acx = b[0] + b[2] * 0.5;
                let acy = b[1] + b[3] * 0.5;
                if ov_y <= ov_x {
                    b[1] += if acy <= t.cy() as f64 { -ov_y } else { ov_y };
                } else {
                    b[0] += if acx <= t.cx() as f64 { -ov_x } else { ov_x };
                }
                clamp_box(b);
            }
        }

        if !moved {
            break;
        }
    }

    // 3. Deterministic free-slot rescue: if a dense multi-field form still trapped any card
    //    overlapping a sibling card or target/bubble keepout, search expanding radial rings
    //    around its target to find the nearest 100% collision-free slot!
    let mut out: Vec<Rect> = pos
        .into_iter()
        .map(|b| Rect::new(b[0].round() as i32, b[1].round() as i32, b[2].round() as i32, b[3].round() as i32))
        .collect();

    for i in 0..n {
        let cur = out[i];
        let hits_peer = out
            .iter()
            .enumerate()
            .any(|(j, &r)| j != i && intersect_area(cur.inflate(gutter / 2), r) > 0);
        let hits_keep = overlap_total(cur, &keepout, 6) > 0;
        if !hits_peer && !hits_keep {
            continue;
        }
        let anchor = targets.get(i).copied().unwrap_or(cur);
        let cw = cur.w;
        let ch = cur.h;
        let mut best_cand = cur;
        let mut best_cost = f64::INFINITY;
        for step in 1..=14 {
            let rx = step * 58;
            let ry = step * 44;
            let dirs = [
                (rx, 0), (-rx, 0), (0, ry), (0, -ry),
                (rx, -ry), (-rx, -ry), (rx, ry), (-rx, ry),
                (rx * 2, 0), (-rx * 2, 0), (rx * 2, -ry), (-rx * 2, -ry),
                (rx * 2, ry), (-rx * 2, ry),
            ];
            for (dx, dy) in dirs {
                let raw = Rect::new(anchor.cx() - cw / 2 + dx, anchor.cy() - ch / 2 + dy, cw, ch);
                let cand = clamp_rect(raw, work_area, screen_pad);
                let peer_ov: i64 = out
                    .iter()
                    .enumerate()
                    .filter(|&(j, _)| j != i)
                    .map(|(_, &r)| intersect_area(cand.inflate(gutter / 2), r))
                    .sum();
                let keep_ov = overlap_total(cand, &keepout, 8);
                let dist = ((cand.cx() - anchor.cx()) as f64).hypot((cand.cy() - anchor.cy()) as f64);
                let cost = (peer_ov as f64) * 5000.0 + (keep_ov as f64) * 3000.0 + dist;
                if cost < best_cost {
                    best_cost = cost;
                    best_cand = cand;
                    if peer_ov == 0 && keep_ov == 0 {
                        break;
                    }
                }
            }
            if best_cost < 3000.0 {
                break;
            }
        }
        out[i] = best_cand;
    }

    out
}

/// Phase 3B — Trigger-time cursor-aware reply placement (stable, never chases a moving cursor).
/// Evaluates 8 legible standoff slots around `cursor_xy` within `work_area` (supporting mixed DPI
/// and negative multi-monitor origins), strictly avoiding a 48×48 cursor/caret keepout zone and
/// every rect in `avoid_rects`. Falls back safely to `solve_bubble_stack_origin_sticky` if crowded.
pub fn solve_near_cursor_placement(
    cursor_xy: Point,
    card_size: (i32, i32),
    work_area: Rect,
    avoid_rects: &[Rect],
    busy: Option<&BusyGrid>,
    fallback_zone: Option<&str>,
) -> (Rect, &'static str) {
    let (cw, ch) = (card_size.0.max(60), card_size.1.max(36));
    let [cx, cy] = cursor_xy;
    let margin = 16;
    let gap = 28;
    let cursor_keepout = Rect::new(cx - 24, cy - 24, 48, 48);

    let candidates: [(&'static str, Rect); 8] = [
        ("cursor_right_below", Rect::new(cx + gap, cy + 16, cw, ch)),
        ("cursor_right_above", Rect::new(cx + gap, cy - ch - 16, cw, ch)),
        ("cursor_left_below", Rect::new(cx - cw - gap, cy + 16, cw, ch)),
        ("cursor_left_above", Rect::new(cx - cw - gap, cy - ch - 16, cw, ch)),
        ("cursor_below", Rect::new(cx - cw / 2, cy + gap + 8, cw, ch)),
        ("cursor_above", Rect::new(cx - cw / 2, cy - ch - gap - 8, cw, ch)),
        ("cursor_far_right", Rect::new(cx + gap + 96, cy - ch / 2, cw, ch)),
        ("cursor_far_left", Rect::new(cx - cw - gap - 96, cy - ch / 2, cw, ch)),
    ];

    let mut best: Option<(f64, Rect, &'static str)> = None;
    for (idx, (label, raw)) in candidates.iter().enumerate() {
        let clamped = clamp_rect(*raw, work_area, margin);
        if !inside_rect(clamped, work_area, margin.min(8)) {
            continue;
        }
        // Hard reject if clamping pushed the card back over the cursor/caret keepout or avoid_rects!
        if intersect_area(clamped, cursor_keepout) > 0 {
            continue;
        }
        if avoid_rects.iter().any(|&a| intersect_area(clamped.inflate(6), a) > 0) {
            continue;
        }
        let busy_pen = busy
            .map(|b| b.avg_busyness(clamped, work_area) * 180.0)
            .unwrap_or(0.0);
        let dist = ((clamped.cx() - cx) as f64).hypot((clamped.cy() - cy) as f64);
        let order_bias = (idx as f64) * 6.0;
        let cost = busy_pen + dist * 0.25 + order_bias;
        if best.as_ref().is_none_or(|(bc, _, _)| cost < *bc) {
            best = Some((cost, clamped, *label));
        }
    }

    if let Some((_, rect, label)) = best {
        (rect, label)
    } else {
        solve_bubble_stack_origin_sticky((cw, ch), work_area, avoid_rects, busy, "auto", fallback_zone)
    }
}

trait AddW {
    fn add_w(self, w: f64) -> f64;
}
impl AddW for f64 {
    fn add_w(self, w: f64) -> f64 {
        self + w
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_inside_whitespace_when_free() {
        let work = Rect::new(0, 0, 1920, 1040);
        let win = Rect::new(200, 150, 900, 600);
        let target = Rect::new(240, 220, 120, 36);
        let obs = [Rect::new(240, 280, 120, 36)];
        let p = solve_callout_placement(win, target, (220, 64), work, &obs, &[], "auto", 12);
        assert!(p.side.starts_with("in_"), "got {:?}", p);
        assert!(inside_rect(p.card_rect, win, 0));
        assert_eq!(intersect_area(p.card_rect, target), 0);
        assert_eq!(intersect_area(p.card_rect, obs[0]), 0);
    }

    #[test]
    fn uses_outside_margin_on_dense_window() {
        let work = Rect::new(0, 0, 1920, 1040);
        let win = Rect::new(400, 200, 420, 320);
        let target = Rect::new(460, 280, 140, 40);
        let obs = [Rect::new(410, 210, 400, 300)];
        let p = solve_callout_placement(win, target, (240, 72), work, &obs, &[], "auto", 12);
        assert_eq!(p.side, "out_right");
        assert_eq!(intersect_area(p.card_rect, win), 0);
        assert!(inside_rect(p.card_rect, work, 0));
    }

    #[test]
    fn auto_flips_right_to_left_at_screen_edge() {
        let work = Rect::new(0, 0, 1920, 1040);
        let win = Rect::new(1470, 200, 420, 320);
        let target = Rect::new(1530, 280, 140, 40);
        let obs = [Rect::new(1480, 210, 400, 300)];
        let p = solve_callout_placement(win, target, (240, 72), work, &obs, &[], "auto", 12);
        assert_eq!(p.side, "out_left");
        assert_eq!(intersect_area(p.card_rect, win), 0);
        assert!(inside_rect(p.card_rect, work, 0));
    }

    #[test]
    fn multi_monitor_negative_x_origin() {
        let work = Rect::new(-1920, 0, 1920, 1040);
        let win = Rect::new(-460, 200, 420, 320);
        let target = Rect::new(-400, 280, 140, 40);
        let obs = [Rect::new(-450, 210, 400, 300)];
        let p = solve_callout_placement(win, target, (240, 72), work, &obs, &[], "auto", 12);
        assert_eq!(p.side, "out_left");
        assert!(inside_rect(p.card_rect, work, 0));
    }

    #[test]
    fn maximized_dense_falls_back_to_dock_without_covering_target() {
        let work = Rect::new(0, 0, 1920, 1040);
        let target = Rect::new(900, 500, 140, 40);
        let obs = [Rect::new(20, 20, 1880, 1000)];
        let p = solve_callout_placement(work, target, (260, 80), work, &obs, &[], "auto", 12);
        assert_eq!(p.side, "dock");
        assert!(inside_rect(p.card_rect, work, 0));
        assert_eq!(intersect_area(p.card_rect, target), 0);
    }

    #[test]
    fn occlusion_single_and_multi_window_union() {
        let t = Rect::new(500, 500, 100, 40);
        assert!(!is_target_occluded(t, &[], 0.55));
        assert!(!is_target_occluded(t, &[Rect::new(500, 500, 40, 40)], 0.55));
        assert!(is_target_occluded(t, &[Rect::new(500, 500, 70, 40)], 0.55));
        assert!(is_target_occluded(
            t,
            &[Rect::new(500, 500, 35, 40), Rect::new(535, 500, 35, 40)],
            0.55
        ));
    }

    #[test]
    fn focal_picks_blank_visual_space_inside_maximized_app() {
        let work = Rect::new(0, 0, 1920, 1080);
        let focal = Rect::new(960, 540, 20, 20);
        let mut cells = Vec::with_capacity(48 * 24);
        for _ in 0..24 {
            for gx in 0..48 {
                cells.push(if gx < 24 { 0.9 } else { 0.0 });
            }
        }
        let grid = BusyGrid { cols: 48, rows: 24, cells };
        let p = solve_focal_placement(focal, (260, 80), work, &[], &[], "auto", Some(&grid), 12);
        assert!(p.side.contains("right"), "got {:?}", p);
        assert!(p.card_rect.x >= 960);
        assert_eq!(intersect_area(p.card_rect, focal), 0);
    }

    #[test]
    fn relaxation_separates_four_identical_spots_cleanly() {
        let work = Rect::new(0, 0, 1920, 1080);
        let cards = vec![Rect::new(800, 400, 260, 76); 4];
        let targets = vec![
            Rect::new(700, 400, 20, 20),
            Rect::new(700, 424, 20, 20),
            Rect::new(700, 448, 20, 20),
            Rect::new(700, 472, 20, 20),
        ];
        let res = resolve_card_overlaps(&cards, &targets, work, 12, 12, 24);
        for i in 0..4 {
            assert!(inside_rect(res[i], work, 0));
            for &t in &targets {
                assert_eq!(intersect_area(res[i], t), 0);
            }
            for j in (i + 1)..4 {
                assert_eq!(intersect_area(res[i], res[j]), 0);
            }
        }
    }

    #[test]
    fn relaxation_handles_streaming_height_growth() {
        let work = Rect::new(0, 0, 1920, 1080);
        let cards = [Rect::new(900, 300, 280, 160), Rect::new(900, 390, 280, 76)];
        let targets = [Rect::new(820, 340, 20, 20), Rect::new(820, 420, 20, 20)];
        let res = resolve_card_overlaps(&cards, &targets, work, 12, 12, 24);
        assert_eq!(intersect_area(res[0], res[1]), 0);
        assert!(res[1].y - res[0].bottom() >= 10);
    }

    #[test]
    fn relaxation_untangles_crossing_arrows() {
        let work = Rect::new(0, 0, 1920, 1080);
        // Card 0 sits at bottom pointing to top target; Card 1 sits at top pointing to bottom target -> X cross!
        let cards = [Rect::new(900, 600, 240, 72), Rect::new(900, 300, 240, 72)];
        let targets = [Rect::new(700, 320, 20, 20), Rect::new(700, 620, 20, 20)];
        let res = resolve_card_overlaps(&cards, &targets, work, 12, 12, 24);
        let (f0, t0) = compute_leader_points(res[0], targets[0]);
        let (f1, t1) = compute_leader_points(res[1], targets[1]);
        assert!(!segments_cross(f0, t0, f1, t1), "arrows should be untangled: {:?}", res);
    }

    #[test]
    fn bubble_stack_picks_quiet_unobtrusive_zone() {
        let work = Rect::new(0, 0, 1920, 1040);
        // Right side busy (0.85), top-left quiet (0.05) -> auto should pick top-left!
        let mut cells = Vec::with_capacity(48 * 24);
        for gy in 0..24 {
            for gx in 0..48 {
                let val = if gx >= 24 { 0.85 } else if gy < 12 { 0.05 } else { 0.60 };
                cells.push(val);
            }
        }
        let grid = BusyGrid { cols: 48, rows: 24, cells };
        let (r, z) = solve_bubble_stack_origin_sticky((340, 220), work, &[], Some(&grid), "auto", None);
        assert_eq!(z, "top-left");
        assert!(r.x < 100 && r.y < 120, "expected quiet top-left zone, got {:?}", r);
        assert!(inside_rect(r, work, 0));
    }

    #[test]
    fn bubble_stack_stays_stable_under_minor_busyness_jitter_and_hysteresis() {
        let work = Rect::new(0, 0, 3440, 1400);
        // Normal desktop jitter: right slightly busier (0.28) than left (0.08) -> still stays top-right!
        let mut cells = Vec::with_capacity(48 * 24);
        for _gy in 0..24 {
            for gx in 0..48 {
                cells.push(if gx >= 24 { 0.28 } else { 0.08 });
            }
        }
        let grid = BusyGrid { cols: 48, rows: 24, cells };
        let (r1, z1) = solve_bubble_stack_origin_sticky((420, 140), work, &[], Some(&grid), "auto", None);
        assert_eq!(z1, "top-right");
        assert!(r1.x > work.cx());

        // Even if right temporarily spikes moderately (0.55 vs 0.08), hysteresis keeps the locked home corner!
        let mut cells2 = Vec::with_capacity(48 * 24);
        for _gy in 0..24 {
            for gx in 0..48 {
                cells2.push(if gx >= 24 { 0.55 } else { 0.08 });
            }
        }
        let grid2 = BusyGrid { cols: 48, rows: 24, cells: cells2 };
        let (_r2, z2) = solve_bubble_stack_origin_sticky((420, 140), work, &[], Some(&grid2), "auto", Some(z1));
        assert_eq!(z2, "top-right");
    }

    #[test]
    fn t1_scrollport_4way_edge_pinning_top_bottom_left_right_and_reentry() {
        // Scrollport inset below a 64px sticky header: [100, 164, 1000, 700]
        let clip = Rect::new(100, 164, 1000, 700);
        // Inside viewport -> no pin
        let inside = Rect::new(400, 320, 120, 36);
        let (r_in, p_in) = clip_target_to_scrollport(inside, clip);
        assert_eq!(p_in, ScrollEdgePin::None);
        assert_eq!(r_in, inside);

        // Scrolled above sticky header -> Top edge pin
        let above = Rect::new(400, 110, 120, 36);
        let (r_top, p_top) = clip_target_to_scrollport(above, clip);
        assert_eq!(p_top, ScrollEdgePin::Top);
        assert_eq!(p_top.badge_text(), Some("↑ Scrolled out of view"));
        assert!((r_top.y - (clip.y + 4)).abs() <= 2);

        // Scrolled below bottom -> Bottom edge pin
        let below = Rect::new(400, 920, 120, 36);
        let (r_bot, p_bot) = clip_target_to_scrollport(below, clip);
        assert_eq!(p_bot, ScrollEdgePin::Bottom);
        assert_eq!(p_bot.badge_text(), Some("↓ Scrolled out of view"));
        assert!((r_bot.bottom() - (clip.bottom() - 4)).abs() <= 2);

        // Scrolled left / right
        let left = Rect::new(10, 400, 40, 30);
        assert_eq!(clip_target_to_scrollport(left, clip).1, ScrollEdgePin::Left);
        let right = Rect::new(1180, 400, 40, 30);
        assert_eq!(clip_target_to_scrollport(right, clip).1, ScrollEdgePin::Right);
    }

    #[test]
    fn near_cursor_placement_avoids_cursor_edges_obstacles_and_negative_origins() {
        // 1. Standard center cursor -> clean near-cursor slot without covering cursor
        let work = Rect::new(0, 0, 1920, 1040);
        let (r1, z1) = solve_near_cursor_placement([600, 400], (320, 96), work, &[], None, None);
        assert!(z1.starts_with("cursor_"), "expected cursor slot, got {z1}");
        assert!(inside_rect(r1, work, 8));
        assert_eq!(intersect_area(r1, Rect::new(576, 376, 48, 48)), 0);

        // 2. Right screen edge -> flips cleanly to left of cursor without covering cursor
        let (r2, z2) = solve_near_cursor_placement([1890, 400], (320, 96), work, &[], None, None);
        assert!(z2.contains("left"), "expected left flip near right edge, got {z2}");
        assert!(inside_rect(r2, work, 8));
        assert_eq!(intersect_area(r2, Rect::new(1866, 376, 48, 48)), 0);

        // 3. Negative-origin left monitor (mixed multi-monitor!)
        let neg_work = Rect::new(-1920, 0, 1920, 1040);
        let (r3, _) = solve_near_cursor_placement([-300, 500], (300, 90), neg_work, &[], None, None);
        assert!(inside_rect(r3, neg_work, 8));
        assert_eq!(intersect_area(r3, Rect::new(-324, 476, 48, 48)), 0);

        // 4. Obstacle/caret directly right of cursor -> avoids obstacle cleanly
        let caret_box = Rect::new(620, 380, 360, 140);
        let (r4, _) = solve_near_cursor_placement([600, 400], (300, 90), work, &[caret_box], None, None);
        assert_eq!(intersect_area(r4, caret_box), 0);
        assert_eq!(intersect_area(r4, Rect::new(576, 376, 48, 48)), 0);
    }
}
