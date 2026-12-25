//! Tier 1 — Lazy MTA Windows UI Automation (`IUIAutomation6`) Geometric Center-Snap.
//!
//! Hard Win11 25H2 / Chromium safety invariants (from `Windows 11 Spatial Overlay Architecture.md`):
//!   - Runs strictly on a dedicated `COINIT_MULTITHREADED` worker thread (never on the UI STA thread).
//!   - Lazy instantiation: `UIAutomationCore.dll` / `CUIAutomation8` is NEVER touched at startup,
//!     ONLY when a pointer snap is requested, with bounded timeouts (`Connection=150ms`, `Transaction=250ms`)
//!     and `AutoSetFocus(FALSE)`.
//!   - ZERO persistent UIA property/structure event handlers on Chrome/Edge/Electron (prevents
//!     30–100 s UI freezes & 10–20.5 GiB AXMode RAM bloat). Drops all COM handles immediately after snap.
//!   - Acrobat Protected Mode guard: skips document-area UIA in `Acrobat.exe` / `AcroRd32.exe`
//!     when `SPI_GETSCREENREADER == FALSE` (prevents modal "Reading Untagged Document" dialogs).
//!   - 4-step cascade: interactive ControlType whitelist + container area cap -> upward composite
//!     promotion (max 2 parents) -> bounded 9-point ring probe (`r1=16s`, `r2=34s`, never `FindAll`).

#![cfg(windows)]

use crate::grounding::{extract_target_tokens, normalize_token, SnapResult};
use crate::layout::Rect;
use std::collections::HashMap;
use std::sync::mpsc::{self, Sender};
use std::sync::OnceLock;
use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{MonitorFromPoint, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{
    AutomationElementMode_Full, CUIAutomation8, IUIAutomation6, IUIAutomationCacheRequest,
    IUIAutomationElement, TreeScope_Element, UIA_AutomationIdPropertyId,
    UIA_BoundingRectanglePropertyId, UIA_ButtonControlTypeId, UIA_CheckBoxControlTypeId,
    UIA_ComboBoxControlTypeId, UIA_ControlTypePropertyId, UIA_CustomControlTypeId,
    UIA_DataGridControlTypeId, UIA_DataItemControlTypeId, UIA_DocumentControlTypeId,
    UIA_EditControlTypeId, UIA_GroupControlTypeId, UIA_HyperlinkControlTypeId,
    UIA_ImageControlTypeId, UIA_IsControlElementPropertyId, UIA_IsEnabledPropertyId,
    UIA_IsKeyboardFocusablePropertyId, UIA_IsOffscreenPropertyId, UIA_ListControlTypeId,
    UIA_ListItemControlTypeId, UIA_MenuItemControlTypeId, UIA_NamePropertyId,
    UIA_PaneControlTypeId, UIA_ProcessIdPropertyId, UIA_RadioButtonControlTypeId,
    UIA_SliderControlTypeId, UIA_SpinnerControlTypeId, UIA_SplitButtonControlTypeId,
    UIA_TabItemControlTypeId, UIA_TextControlTypeId, UIA_TreeControlTypeId,
    UIA_TreeItemControlTypeId, UIA_WindowControlTypeId,
};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetWindowThreadProcessId, SystemParametersInfoW, WindowFromPoint, GA_ROOT,
    SPI_GETSCREENREADER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

type AnchorPollResult = Vec<(u64, Option<(Rect, bool)>)>;

enum UiaCmd {
    Snap {
        x: i32,
        y: i32,
        hint_label: String,
        prefer_form_control: bool,
        reply: mpsc::SyncSender<Option<SnapResult>>,
    },
    PollAnchors {
        ids: Vec<u64>,
        reply: mpsc::SyncSender<AnchorPollResult>,
    },
    ReleaseAnchors {
        keep_ids: Vec<u64>,
    },
}

static WORKER_TX: OnceLock<Sender<UiaCmd>> = OnceLock::new();

fn worker_tx() -> &'static Sender<UiaCmd> {
    WORKER_TX.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<UiaCmd>();
        std::thread::Builder::new()
            .name("sideline-uia-mta".into())
            .spawn(move || uia_mta_loop(rx))
            .expect("spawn sideline-uia-mta");
        tx
    })
}

/// Lazily spawns the dedicated MTA UIA worker ONLY on the first snap call (0 startup cost!).
pub fn snap_point_uia(
    screen_x: i32,
    screen_y: i32,
    hint_label: &str,
    prefer_form_control: bool,
) -> Option<SnapResult> {
    if is_blocked_acrobat_target(screen_x, screen_y) {
        return None;
    }
    let tx = worker_tx();
    let (rtx, rrx) = mpsc::sync_channel(1);
    if tx
        .send(UiaCmd::Snap {
            x: screen_x,
            y: screen_y,
            hint_label: hint_label.to_string(),
            prefer_form_control,
            reply: rtx,
        })
        .is_err()
    {
        return None;
    }
    rrx.recv_timeout(std::time::Duration::from_millis(320)).ok().flatten()
}

/// Polls live bounding rectangles for active UIA anchors via `BuildUpdatedCache` (zero event sinks!).
/// Returns exact ground-truth screen rects + `is_offscreen` directly from Chromium/WinUI/native apps.
pub fn poll_uia_anchors(ids: &[u64]) -> AnchorPollResult {
    if ids.is_empty() {
        return Vec::new();
    }
    let Some(tx) = WORKER_TX.get() else {
        return Vec::new();
    };
    let (rtx, rrx) = mpsc::sync_channel(1);
    if tx
        .send(UiaCmd::PollAnchors {
            ids: ids.to_vec(),
            reply: rtx,
        })
        .is_err()
    {
        return Vec::new();
    }
    rrx.recv_timeout(std::time::Duration::from_millis(120))
        .unwrap_or_default()
}

/// Drops COM element handles for dismissed cards immediately so Chromium's `AutoDisableAccessibility`
/// tears down AXMode cleanly.
pub fn release_uia_anchors(keep_ids: &[u64]) {
    if let Some(tx) = WORKER_TX.get() {
        let _ = tx.send(UiaCmd::ReleaseAnchors {
            keep_ids: keep_ids.to_vec(),
        });
    }
}

fn uia_mta_loop(rx: mpsc::Receiver<UiaCmd>) {
    unsafe {
        if CoInitializeEx(None, COINIT_MULTITHREADED).is_err() {
            for cmd in rx {
                match cmd {
                    UiaCmd::Snap { reply, .. } => {
                        let _ = reply.send(None);
                    }
                    UiaCmd::PollAnchors { reply, .. } => {
                        let _ = reply.send(Vec::new());
                    }
                    UiaCmd::ReleaseAnchors { .. } => {}
                }
            }
            return;
        }
        let Ok(uia) = CoCreateInstance::<_, IUIAutomation6>(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)
        else {
            for cmd in rx {
                match cmd {
                    UiaCmd::Snap { reply, .. } => {
                        let _ = reply.send(None);
                    }
                    UiaCmd::PollAnchors { reply, .. } => {
                        let _ = reply.send(Vec::new());
                    }
                    UiaCmd::ReleaseAnchors { .. } => {}
                }
            }
            return;
        };
        let _ = uia.SetConnectionTimeout(150);
        let _ = uia.SetTransactionTimeout(250);
        let _ = uia.SetAutoSetFocus(false);

        let Ok(cache_req) = uia.CreateCacheRequest() else {
            for cmd in rx {
                match cmd {
                    UiaCmd::Snap { reply, .. } => {
                        let _ = reply.send(None);
                    }
                    UiaCmd::PollAnchors { reply, .. } => {
                        let _ = reply.send(Vec::new());
                    }
                    UiaCmd::ReleaseAnchors { .. } => {}
                }
            }
            return;
        };
        let _ = cache_req.SetTreeScope(TreeScope_Element);
        let _ = cache_req.SetAutomationElementMode(AutomationElementMode_Full);
        for prop in [
            UIA_ControlTypePropertyId,
            UIA_BoundingRectanglePropertyId,
            UIA_IsOffscreenPropertyId,
            UIA_IsControlElementPropertyId,
            UIA_IsKeyboardFocusablePropertyId,
            UIA_IsEnabledPropertyId,
            UIA_AutomationIdPropertyId,
            UIA_NamePropertyId,
            UIA_ProcessIdPropertyId,
        ] {
            let _ = cache_req.AddProperty(prop);
        }

        let mut anchors: HashMap<u64, IUIAutomationElement> = HashMap::new();
        let mut next_anchor_id: u64 = 1;

        for cmd in rx {
            match cmd {
                UiaCmd::Snap {
                    x,
                    y,
                    hint_label,
                    prefer_form_control,
                    reply,
                } => {
                    let snapped = run_snap_cascade(
                        &uia,
                        &cache_req,
                        x,
                        y,
                        &hint_label,
                        prefer_form_control,
                    )
                    .map(|(mut res, el)| {
                        if anchors.len() >= 32 {
                            anchors.clear();
                        }
                        let aid = next_anchor_id;
                        next_anchor_id += 1;
                        anchors.insert(aid, el);
                        res.uia_anchor_id = Some(aid);
                        res
                    });
                    let _ = reply.send(snapped);
                }
                UiaCmd::PollAnchors { ids, reply } => {
                    let mut out = Vec::with_capacity(ids.len());
                    for id in ids {
                        let val = anchors.get(&id).and_then(|el| {
                            let updated = el.BuildUpdatedCache(&cache_req).ok()?;
                            let br = updated.CachedBoundingRectangle().ok()?;
                            let w = br.right - br.left;
                            let h = br.bottom - br.top;
                            let off = updated
                                .CachedIsOffscreen()
                                .map(|b| b.as_bool())
                                .unwrap_or(false);
                            if w <= 1 || h <= 1 {
                                Some((Rect::new(br.left, br.top, w.max(1), h.max(1)), true))
                            } else {
                                Some((Rect::new(br.left, br.top, w, h), off))
                            }
                        });
                        out.push((id, val));
                    }
                    let _ = reply.send(out);
                }
                UiaCmd::ReleaseAnchors { keep_ids } => {
                    if keep_ids.is_empty() {
                        anchors.clear();
                    } else {
                        anchors.retain(|id, _| keep_ids.contains(id));
                    }
                }
            }
        }
    }
}

fn is_form_input_control(ct: i32) -> bool {
    matches!(
        ct,
        x if x == UIA_EditControlTypeId.0
            || x == UIA_ComboBoxControlTypeId.0
            || x == UIA_SliderControlTypeId.0
            || x == UIA_SpinnerControlTypeId.0
            || x == UIA_CheckBoxControlTypeId.0
            || x == UIA_RadioButtonControlTypeId.0
    )
}

fn is_interactive_control(ct: i32) -> bool {
    matches!(
        ct,
        x if x == UIA_ButtonControlTypeId.0
            || x == UIA_CheckBoxControlTypeId.0
            || x == UIA_ComboBoxControlTypeId.0
            || x == UIA_EditControlTypeId.0
            || x == UIA_HyperlinkControlTypeId.0
            || x == UIA_ListItemControlTypeId.0
            || x == UIA_MenuItemControlTypeId.0
            || x == UIA_RadioButtonControlTypeId.0
            || x == UIA_SliderControlTypeId.0
            || x == UIA_SpinnerControlTypeId.0
            || x == UIA_TabItemControlTypeId.0
            || x == UIA_TreeItemControlTypeId.0
            || x == UIA_DataItemControlTypeId.0
            || x == UIA_SplitButtonControlTypeId.0
    )
}

fn is_giant_container(ct: i32) -> bool {
    matches!(
        ct,
        x if x == UIA_WindowControlTypeId.0
            || x == UIA_DocumentControlTypeId.0
            || x == UIA_PaneControlTypeId.0
            || x == UIA_GroupControlTypeId.0
    )
}

fn is_inner_composite_leaf(ct: i32) -> bool {
    matches!(
        ct,
        x if x == UIA_ImageControlTypeId.0
            || x == UIA_TextControlTypeId.0
            || x == UIA_CustomControlTypeId.0
    )
}

#[derive(Clone)]
struct CachedNode {
    ct: i32,
    rect: Rect,
    is_offscreen: bool,
    is_control: bool,
    is_focusable: bool,
    is_enabled: bool,
    name: String,
    auto_id: String,
}

unsafe fn read_cached(el: &IUIAutomationElement) -> Option<CachedNode> {
    let ct = unsafe { el.CachedControlType() }.ok()?.0;
    let br = unsafe { el.CachedBoundingRectangle() }.ok()?;
    let w = br.right - br.left;
    let h = br.bottom - br.top;
    if w <= 2 || h <= 2 {
        return None;
    }
    let is_offscreen = unsafe { el.CachedIsOffscreen() }.map(|b| b.as_bool()).unwrap_or(false);
    let is_control = unsafe { el.CachedIsControlElement() }.map(|b| b.as_bool()).unwrap_or(true);
    let is_focusable = unsafe { el.CachedIsKeyboardFocusable() }.map(|b| b.as_bool()).unwrap_or(false);
    let is_enabled = unsafe { el.CachedIsEnabled() }.map(|b| b.as_bool()).unwrap_or(true);
    let name = unsafe { el.CachedName() }.map(|s| s.to_string()).unwrap_or_default();
    let auto_id = unsafe { el.CachedAutomationId() }.map(|s| s.to_string()).unwrap_or_default();
    Some(CachedNode {
        ct,
        rect: Rect::new(br.left, br.top, w, h),
        is_offscreen,
        is_control,
        is_focusable,
        is_enabled,
        name,
        auto_id,
    })
}

fn node_passes_area_cap(node: &CachedNode, win_area: i64, dpi_scale: f32) -> bool {
    if !node.is_control || node.is_offscreen || is_giant_container(node.ct) {
        return false;
    }
    let area = (node.rect.w as i64) * (node.rect.h as i64);
    let cap_dpi = (120_000.0 * dpi_scale * dpi_scale) as i64;
    let cap_win = ((win_area as f64) * 0.15) as i64;
    let cap = if cap_win > 0 { cap_win.min(cap_dpi) } else { cap_dpi };
    area > 16 && area <= cap.max(64_000)
}

/// Returns a cost delta for candidate name/auto_id alignment against `hint_tokens`.
/// - Token overlap -> negative bonus (up to `-35.0`).
/// - Explicit non-empty unrelated control name/auto_id with zero overlap -> `+90.0` mismatch penalty
///   (prevents e.g. `"STT Endpoint"` from snapping upward onto `"wake_word"`).
/// - Unnamed controls (empty `name` and `auto_id`) -> `0.0` (neutral).
fn name_match_cost_delta(node: &CachedNode, hint_tokens: &[String]) -> f32 {
    if hint_tokens.is_empty() {
        return 0.0;
    }
    let hay = format!("{} {}", normalize_token(&node.name), normalize_token(&node.auto_id));
    let trimmed = hay.trim();
    if trimmed.len() < 3 {
        return 0.0;
    }
    let hits = hint_tokens.iter().filter(|t| trimmed.contains(t.as_str())).count();
    if hits > 0 {
        -((hits as f32 / hint_tokens.len() as f32) * 35.0)
    } else {
        90.0
    }
}

unsafe fn promote_or_accept(
    uia: &IUIAutomation6,
    cache_req: &IUIAutomationCacheRequest,
    el: IUIAutomationElement,
    win_area: i64,
    dpi_scale: f32,
) -> Option<(CachedNode, IUIAutomationElement)> {
    let first = unsafe { read_cached(&el) }?;
    if is_interactive_control(first.ct) && node_passes_area_cap(&first, win_area, dpi_scale) {
        return Some((first, el));
    }
    // Step 2: Upward composite promotion (max 2 ancestors) for inner icon/text spans inside buttons!
    if is_inner_composite_leaf(first.ct)
        && !first.is_focusable
        && let Ok(walker) = unsafe { uia.ControlViewWalker() }
    {
        let mut cur = el.clone();
        for _ in 0..2 {
            let Ok(parent) = (unsafe { walker.GetParentElementBuildCache(&cur, cache_req) }) else {
                break;
            };
            if let Some(pn) = unsafe { read_cached(&parent) }
                && is_interactive_control(pn.ct)
                && pn.is_enabled
                && node_passes_area_cap(&pn, win_area, dpi_scale)
            {
                return Some((pn, parent));
            }
            cur = parent;
        }
    }
    // Accept tight non-container text leaf if it's small (e.g. a clickable label/heading)
    if first.ct == UIA_TextControlTypeId.0
        && !first.is_offscreen
        && first.rect.w <= (480.0 * dpi_scale) as i32
        && first.rect.h <= (96.0 * dpi_scale) as i32
    {
        return Some((first, el));
    }
    None
}

unsafe fn run_snap_cascade(
    uia: &IUIAutomation6,
    cache_req: &IUIAutomationCacheRequest,
    x: i32,
    y: i32,
    hint_label: &str,
    prefer_form_control: bool,
) -> Option<(SnapResult, IUIAutomationElement)> {
    let pt = POINT { x, y };
    let dpi_scale = monitor_dpi_scale(pt);
    let win_rect = target_window_rect(pt);
    let win_area = win_rect.map_or(0, |r| (r.w as i64) * (r.h as i64));
    let hint_tokens = extract_target_tokens(hint_label);

    // Step 1 + 2: Direct hit + upward composite promotion.
    // Cold-AXTree retry: if Chromium/Edge `AutoDisableAccessibility` just woke up on the first
    // probe and returned a bare Document/Pane container, wait 140 ms once and re-query so the
    // freshly built AXTree exposes exact form inputs and buttons!
    let mut direct_el = unsafe { uia.ElementFromPointBuildCache(pt, cache_req) }.ok();
    let mut direct_pair = direct_el
        .as_ref()
        .and_then(|el| unsafe { promote_or_accept(uia, cache_req, el.clone(), win_area, dpi_scale) });
    if direct_pair.is_none()
        && let Some(ref el) = direct_el
        && let Some(raw_n) = unsafe { read_cached(el) }
        && (raw_n.ct == UIA_DocumentControlTypeId.0 || raw_n.ct == UIA_PaneControlTypeId.0)
    {
        std::thread::sleep(std::time::Duration::from_millis(140));
        direct_el = unsafe { uia.ElementFromPointBuildCache(pt, cache_req) }.ok();
        direct_pair = direct_el
            .as_ref()
            .and_then(|el2| unsafe { promote_or_accept(uia, cache_req, el2.clone(), win_area, dpi_scale) });
    }

    if let Some((ref node, ref el)) = direct_pair
        && (!prefer_form_control || is_form_input_control(node.ct))
    {
        let clip = unsafe { discover_scrollport_clip_rect(uia, cache_req, el, win_rect, dpi_scale) }
            .or(win_rect);
        return Some((to_snap_result(node.clone(), 1.0, clip), el.clone()));
    }

    // Step 1.5 (Form label -> input control promotion):
    // When looking for a form field and the direct hit landed on a `<label>` text leaf (or empty
    // margin next to it), probe strictly DOWNWARD (stacked form input below its label) and
    // RIGHTWARD (inline slider/input beside its label). NEVER probe upward here — in stacked
    // forms, what sits above a label is always the previous field's input!
    if prefer_form_control {
        let is_label_leaf = direct_pair
            .as_ref()
            .is_some_and(|(n, _)| n.ct == UIA_TextControlTypeId.0 && n.rect.h <= (48.0 * dpi_scale) as i32);
        let (down_x, down_base_y, right_base_x, right_cy) = if let Some((ref lbl, _)) = direct_pair
            && is_label_leaf
        {
            (
                (lbl.rect.x + (lbl.rect.w / 2).min((96.0 * dpi_scale) as i32)),
                lbl.rect.y + lbl.rect.h,
                lbl.rect.x + lbl.rect.w,
                lbl.rect.y + lbl.rect.h / 2,
            )
        } else {
            (x, y, x, y)
        };

        let s = dpi_scale;
        let form_probes = [
            // Downward into stacked <input>/<select>/<textarea> directly below label
            POINT { x: down_x, y: down_base_y + (16.0 * s).round() as i32 },
            POINT { x: down_x, y: down_base_y + (32.0 * s).round() as i32 },
            POINT { x: down_x, y: down_base_y + (50.0 * s).round() as i32 },
            // Rightward into inline slider/input/select on the same row
            POINT { x: right_base_x + (36.0 * s).round() as i32, y: right_cy },
            POINT { x: right_base_x + (96.0 * s).round() as i32, y: right_cy },
            POINT { x: right_base_x + (180.0 * s).round() as i32, y: right_cy },
        ];
        for probe_pt in form_probes {
            let Ok(el) = (unsafe { uia.ElementFromPointBuildCache(probe_pt, cache_req) }) else {
                continue;
            };
            let Some((node, target_el)) =
                (unsafe { promote_or_accept(uia, cache_req, el, win_area, dpi_scale) })
            else {
                continue;
            };
            if is_form_input_control(node.ct) {
                let clip =
                    unsafe { discover_scrollport_clip_rect(uia, cache_req, &target_el, win_rect, dpi_scale) }
                        .or(win_rect);
                return Some((to_snap_result(node, 0.94, clip), target_el));
            }
        }
    }

    // Step 4: Bounded ring probe (r1 = 16*s, r2 = 34*s) — NEVER unbounded FindAll!
    let r1 = (16.0 * dpi_scale).round() as i32;
    let r2 = (34.0 * dpi_scale).round() as i32;
    let offsets = [
        (r1, 0), (-r1, 0), (0, r1), (0, -r1),
        (r1, r1), (-r1, r1), (r1, -r1), (-r1, -r1),
        (r2, 0), (-r2, 0), (0, r2), (0, -r2),
    ];
    let mut best: Option<(f32, CachedNode, IUIAutomationElement)> = None;
    for (dx, dy) in offsets {
        let probe_pt = POINT { x: x + dx, y: y + dy };
        let Ok(el) = (unsafe { uia.ElementFromPointBuildCache(probe_pt, cache_req) }) else {
            continue;
        };
        let Some((node, target_el)) =
            (unsafe { promote_or_accept(uia, cache_req, el, win_area, dpi_scale) })
        else {
            continue;
        };
        let ok_type = if prefer_form_control {
            is_form_input_control(node.ct)
        } else {
            is_interactive_control(node.ct)
        };
        if !ok_type {
            continue;
        }
        let cx = node.rect.x as f32 + node.rect.w as f32 * 0.5;
        let cy = node.rect.y as f32 + node.rect.h as f32 * 0.5;
        let dist = (cx - x as f32).hypot(cy - y as f32);
        let name_delta = name_match_cost_delta(&node, &hint_tokens);
        // Penalize jumping upward onto a previous row's control when in form mode (unless name matches!)
        let upward_penalty = if prefer_form_control && dy < 0 && name_delta >= 0.0 {
            70.0
        } else {
            0.0
        };
        let cost = dist + name_delta + upward_penalty;
        if cost >= 85.0 {
            continue;
        }
        if best.as_ref().is_none_or(|(bc, _, _)| cost < *bc) {
            best = Some((cost, node, target_el));
        }
    }
    if let Some((_, n, el)) = best {
        let clip = unsafe { discover_scrollport_clip_rect(uia, cache_req, &el, win_rect, dpi_scale) }
            .or(win_rect);
        return Some((to_snap_result(n, 0.88, clip), el));
    }
    // If we had a direct non-form interactive control (e.g. a button), keep it rather than dropping completely
    direct_pair
        .filter(|(n, _)| is_interactive_control(n.ct))
        .map(|(n, el)| {
            let clip = unsafe { discover_scrollport_clip_rect(uia, cache_req, &el, win_rect, dpi_scale) }
                .or(win_rect);
            (to_snap_result(n, 0.85, clip), el)
        })
}

fn is_scrollport_container(ct: i32) -> bool {
    matches!(
        ct,
        x if x == UIA_DocumentControlTypeId.0
            || x == UIA_PaneControlTypeId.0
            || x == UIA_ListControlTypeId.0
            || x == UIA_TreeControlTypeId.0
            || x == UIA_DataGridControlTypeId.0
    )
}

/// Computes the active scrollport clipping rectangle `R_clip` for a snapped element by walking up
/// at most 6 ancestors (zero persistent event sinks!) and checking for a sticky top header band.
unsafe fn discover_scrollport_clip_rect(
    uia: &IUIAutomation6,
    cache_req: &IUIAutomationCacheRequest,
    el: &IUIAutomationElement,
    win_rect: Option<Rect>,
    dpi_scale: f32,
) -> Option<Rect> {
    let walker = unsafe { uia.ControlViewWalker() }.ok()?;
    let mut cur = el.clone();
    let mut clip: Option<Rect> = None;
    for _ in 0..6 {
        let Ok(parent) = (unsafe { walker.GetParentElementBuildCache(&cur, cache_req) }) else {
            break;
        };
        if let Some(pn) = unsafe { read_cached(&parent) }
            && is_scrollport_container(pn.ct)
            && !pn.is_offscreen
            && pn.rect.w >= 180
            && pn.rect.h >= 120
        {
            clip = Some(pn.rect);
            break;
        }
        cur = parent;
    }
    let mut r = match (clip, win_rect) {
        (Some(c), Some(w)) => {
            let x0 = c.x.max(w.x);
            let y0 = c.y.max(w.y);
            let x1 = c.right().min(w.right());
            let y1 = c.bottom().min(w.bottom());
            if x1 - x0 >= 120 && y1 - y0 >= 80 {
                Rect::new(x0, y0, x1 - x0, y1 - y0)
            } else {
                w
            }
        }
        (Some(c), None) => c,
        (None, Some(w)) => w,
        (None, None) => return None,
    };

    // Sticky top header inset check (single one-shot probe at y_top + 24*s):
    // If a wide banner/header spans >= 50% of scrollport width and <= 96*s tall, inset R_clip.y below it!
    let probe = POINT {
        x: r.cx(),
        y: r.y + (24.0 * dpi_scale).round() as i32,
    };
    if let Ok(hdr_el) = unsafe { uia.ElementFromPointBuildCache(probe, cache_req) }
        && let Some(hn) = unsafe { read_cached(&hdr_el) }
        && !hn.is_offscreen
        && hn.rect.y <= r.y + (16.0 * dpi_scale) as i32
        && hn.rect.h <= (96.0 * dpi_scale) as i32
        && hn.rect.w >= (r.w / 2)
        && hn.rect.bottom() > r.y
        && r.bottom() - hn.rect.bottom() >= 120
    {
        let new_y = hn.rect.bottom();
        r = Rect::new(r.x, new_y, r.w, r.bottom() - new_y);
    }
    Some(r)
}

fn to_snap_result(node: CachedNode, score: f32, clip_rect: Option<Rect>) -> SnapResult {
    let cx = node.rect.x as f32 + node.rect.w as f32 * 0.5;
    let cy = node.rect.y as f32 + node.rect.h as f32 * 0.5;
    SnapResult {
        screen_x: cx,
        screen_y: cy,
        rect: node.rect,
        clip_rect,
        uia_anchor_id: None,
        tier: "uia",
        label: if !node.name.trim().is_empty() { node.name } else { node.auto_id },
        is_enabled: node.is_enabled,
        score,
    }
}

fn monitor_dpi_scale(pt: POINT) -> f32 {
    unsafe {
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut dx = 96u32;
        let mut dy = 96u32;
        if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() && dx >= 96 {
            return dx as f32 / 96.0;
        }
    }
    1.0
}

fn target_window_rect(pt: POINT) -> Option<Rect> {
    unsafe {
        let hwnd = WindowFromPoint(pt);
        if hwnd.0.is_null() {
            return None;
        }
        let root = GetAncestor(hwnd, GA_ROOT);
        let target = if root.0.is_null() { hwnd } else { root };
        let mut r = RECT::default();
        if DwmGetWindowAttribute(
            target,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut RECT as *mut _,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok()
        {
            let w = r.right - r.left;
            let h = r.bottom - r.top;
            if w > 0 && h > 0 {
                return Some(Rect::new(r.left, r.top, w, h));
            }
        }
    }
    None
}

/// Adobe Acrobat / Reader DC Protected Mode guard: never touch UIA inside Acrobat when
/// no screen reader is active (`SPI_GETSCREENREADER == FALSE`), preventing modal dialogs!
fn is_blocked_acrobat_target(x: i32, y: i32) -> bool {
    unsafe {
        let mut sr: i32 = 0;
        let _ = SystemParametersInfoW(
            SPI_GETSCREENREADER,
            0,
            Some(&mut sr as *mut i32 as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
        if sr != 0 {
            return false;
        }
        let hwnd: HWND = WindowFromPoint(POINT { x, y });
        if hwnd.0.is_null() {
            return false;
        }
        let mut pid = 0u32;
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return false;
        }
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut buf = [0u16; 260];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(h);
        if !ok || len == 0 {
            return false;
        }
        let lower = String::from_utf16_lossy(&buf[..len as usize]).to_ascii_lowercase();
        lower.ends_with("\\acrobat.exe") || lower.ends_with("\\acrord32.exe")
    }
}
