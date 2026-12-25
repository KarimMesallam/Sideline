//! Native Windows Silent Quick-Ask Glass Input Bar (configurable global hotkey).
//!
//! Pops a compact, dark-obsidian input bar near bottom-center of the screen so users in
//! open offices, calls, or quiet rooms can ask Sideline silently via keyboard:
//!   - `Enter` submits directly to `BrainService::ask(...)` and closes immediately
//!   - `Esc` dismisses cleanly
//!   - `Ctrl+Backspace` deletes the previous word (never inserts Win32 EDIT `0x7F` DEL boxes)
//!   - `Ctrl+A` selects all text

/// Computes the UTF-16 `[start, end)` range to delete on `Ctrl+Backspace` in a Win32 `EDIT` control.
///
/// - If there is an active selection (`sel_start != sel_end`), deletes that selection.
/// - Otherwise walks backward from the caret: skips trailing whitespace, then deletes one
///   contiguous run of word characters (`alphanumeric` or `_`) OR one run of punctuation/symbols.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn prev_word_range_utf16(units: &[u16], sel_start: usize, sel_end: usize) -> (usize, usize) {
    let len = units.len();
    let (start, end) = if sel_start <= sel_end {
        (sel_start.min(len), sel_end.min(len))
    } else {
        (sel_end.min(len), sel_start.min(len))
    };
    if start != end {
        return (start, end);
    }
    if start == 0 {
        return (0, 0);
    }

    // Decode units[..start] into (utf16_offset, char) pairs so surrogate pairs are never split.
    let mut chars: Vec<(usize, char)> = Vec::new();
    let mut off = 0usize;
    for decoded in char::decode_utf16(units[..start].iter().copied()) {
        match decoded {
            Ok(ch) => {
                chars.push((off, ch));
                off += ch.len_utf16();
            }
            Err(_) => {
                chars.push((off, '\u{FFFD}'));
                off += 1;
            }
        }
    }

    let mut idx = chars.len();
    while idx > 0 && chars[idx - 1].1.is_whitespace() {
        idx -= 1;
    }
    if idx > 0 {
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        if is_word(chars[idx - 1].1) {
            while idx > 0 && is_word(chars[idx - 1].1) {
                idx -= 1;
            }
        } else {
            while idx > 0 && !chars[idx - 1].1.is_whitespace() && !is_word(chars[idx - 1].1) {
                idx -= 1;
            }
        }
    }

    let del_start = if idx < chars.len() { chars[idx].0 } else { start };
    (del_start, start)
}

/// Determines whether Quick Ask should arm or dismiss on a Win32 `WM_ACTIVATE` transition.
/// Returns `(new_armed, should_dismiss)`.
/// - `WA_ACTIVE (1)` / `WA_CLICKACTIVE (2)` arms click-outside dismissal.
/// - `WA_INACTIVE (0)` dismisses only once armed, preventing spurious closes during startup.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn should_dismiss_on_activate(armed: bool, activate_state: u16) -> (bool, bool) {
    match activate_state {
        0 => (false, armed),
        1 | 2 => (true, false),
        _ => (armed, false),
    }
}

#[cfg(windows)]
mod win_impl {
    use super::{prev_word_range_utf16, should_dismiss_on_activate};
    use crate::brain::{AskRequest, BrainService};
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use windows::core::{w, PCWSTR};
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Dwm::{
        DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
        DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    };
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, CreateFontW, CreateSolidBrush, DeleteObject, EndPaint, FillRect, FrameRect,
        InvalidateRect, SetBkColor, SetTextColor, FONT_CHARSET, FONT_CLIP_PRECISION,
        FONT_OUTPUT_PRECISION, FONT_QUALITY, FW_MEDIUM, HBRUSH, HDC, HFONT, PAINTSTRUCT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, SetFocus};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect,
        GetMessageW, GetSystemMetrics, GetWindowLongPtrW, GetWindowTextLengthW, GetWindowTextW,
        PostQuitMessage, RegisterClassW, SendMessageW, SetForegroundWindow, SetWindowLongPtrW,
        ShowWindow, TranslateMessage, ES_AUTOHSCROLL, GWLP_USERDATA, MSG, SM_CXSCREEN, SM_CYSCREEN,
        SW_SHOW, WINDOW_STYLE, WM_ACTIVATE, WM_CHAR, WM_CLOSE, WM_CTLCOLOREDIT, WM_ERASEBKGND,
        WM_KEYDOWN, WM_LBUTTONDOWN, WM_PAINT, WM_SETFONT, WNDCLASSW, WS_CHILD, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
    };

    const EM_GETSEL: u32 = 0x00B0;
    const EM_SETSEL: u32 = 0x00B1;
    const EM_REPLACESEL: u32 = 0x00C2;
    const VK_BACK: u32 = 0x08;
    const VK_RETURN: u32 = 0x0D;
    const VK_ESCAPE: u32 = 0x1B;
    const VK_SHIFT_I32: i32 = 0x10;
    const VK_CONTROL_I32: i32 = 0x11;
    const VK_MENU_I32: i32 = 0x12;

    // Dark obsidian fill (#11171E) and subtle sky-blue hairline border (#3882B0)
    const BG_COLOR: COLORREF = COLORREF(0x001E1711);
    const FG_COLOR: COLORREF = COLORREF(0x00FBF7F4);
    const BORDER_COLOR: COLORREF = COLORREF(0x00B08238);

    static QUICK_ASK_OPEN: AtomicBool = AtomicBool::new(false);

    struct QuickAskCtx {
        edit_hwnd: HWND,
        bg_brush: HBRUSH,
        border_brush: HBRUSH,
        font: HFONT,
        armed: bool,
        submitted: Option<String>,
    }

    unsafe fn ctx_from_hwnd(hwnd: HWND) -> Option<*mut QuickAskCtx> {
        let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut QuickAskCtx;
        if ptr.is_null() { None } else { Some(ptr) }
    }

    unsafe extern "system" fn qa_wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_ERASEBKGND => {
                if let Some(ptr) = unsafe { ctx_from_hwnd(hwnd) } {
                    let hdc = HDC(wparam.0 as *mut c_void);
                    let mut rc = RECT::default();
                    unsafe {
                        let _ = GetClientRect(hwnd, &mut rc);
                        FillRect(hdc, &rc, (*ptr).bg_brush);
                    }
                    return LRESULT(1);
                }
                LRESULT(0)
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
                if let Some(ptr) = unsafe { ctx_from_hwnd(hwnd) } {
                    let mut rc = RECT::default();
                    unsafe {
                        let _ = GetClientRect(hwnd, &mut rc);
                        FillRect(hdc, &rc, (*ptr).bg_brush);
                        FrameRect(hdc, &rc, (*ptr).border_brush);
                    }
                }
                unsafe {
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }
            WM_CTLCOLOREDIT => {
                let hdc = HDC(wparam.0 as *mut c_void);
                unsafe {
                    SetTextColor(hdc, FG_COLOR);
                    SetBkColor(hdc, BG_COLOR);
                }
                if let Some(ptr) = unsafe { ctx_from_hwnd(hwnd) } {
                    return LRESULT(unsafe { (*ptr).bg_brush.0 } as isize);
                }
                LRESULT(0)
            }
            WM_ACTIVATE => {
                if let Some(ptr) = unsafe { ctx_from_hwnd(hwnd) } {
                    let state = (wparam.0 & 0xFFFF) as u16;
                    let (new_armed, dismiss) = should_dismiss_on_activate(unsafe { (*ptr).armed }, state);
                    unsafe { (*ptr).armed = new_armed };
                    if dismiss {
                        // Click-outside / focus-loss dismisses cleanly WITHOUT submitting text.
                        unsafe {
                            (*ptr).submitted = None;
                            PostQuitMessage(0);
                        }
                    }
                }
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                // Clicking the dark padding around the EDIT control keeps focus in the input.
                if let Some(ptr) = unsafe { ctx_from_hwnd(hwnd) } {
                    unsafe {
                        let _ = SetFocus(Some((*ptr).edit_hwnd));
                    }
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    unsafe fn key_down(vk: i32) -> bool {
        (unsafe { GetKeyState(vk) } as u16 & 0x8000) != 0
    }

    unsafe fn delete_prev_word_in_edit(edit_hwnd: HWND) {
        let mut sel_start: u32 = 0;
        let mut sel_end: u32 = 0;
        unsafe {
            let _ = SendMessageW(
                edit_hwnd,
                EM_GETSEL,
                Some(WPARAM(&mut sel_start as *mut u32 as usize)),
                Some(LPARAM(&mut sel_end as *mut u32 as isize)),
            );
            let len = GetWindowTextLengthW(edit_hwnd).max(0) as usize;
            if len == 0 {
                return;
            }
            let mut buf = vec![0u16; len + 1];
            let got = GetWindowTextW(edit_hwnd, &mut buf).max(0) as usize;
            let (del_start, del_end) =
                prev_word_range_utf16(&buf[..got], sel_start as usize, sel_end as usize);
            if del_start < del_end {
                let _ = SendMessageW(
                    edit_hwnd,
                    EM_SETSEL,
                    Some(WPARAM(del_start)),
                    Some(LPARAM(del_end as isize)),
                );
                let empty = [0u16];
                let _ = SendMessageW(
                    edit_hwnd,
                    EM_REPLACESEL,
                    Some(WPARAM(1)),
                    Some(LPARAM(empty.as_ptr() as isize)),
                );
            }
        }
    }

    /// Spawns the native Silent Quick-Ask bar on its own lightweight UI thread so it never
    /// blocks the 60fps overlay renderer.
    pub fn spawn_quick_ask_bar(brain: Arc<BrainService>) {
        if QUICK_ASK_OPEN.swap(true, Ordering::AcqRel) {
            return; // already open
        }
        std::thread::spawn(move || {
            let query = run_quick_ask_dialog();
            QUICK_ASK_OPEN.store(false, Ordering::Release);
            if let Some(q) = query
                && !q.trim().is_empty()
            {
                let _ = brain.ask(AskRequest {
                    query: q,
                    attach_screen: true,
                    clear_first: Some(true),
                    retention: None,
                    ttl_ms: None,
                    source: Some("quick_ask".into()),
                });
            }
        });
    }

    fn run_quick_ask_dialog() -> Option<String> {
        unsafe {
            let hinst = GetModuleHandleW(None).ok()?;
            let class_name = w!("SidelineQuickAskBar");
            // Never store a per-dialog HBRUSH on WNDCLASSW: deleting it on close would leave a
            // dangling brush handle on subsequent opens and cause Windows to paint a white frame.
            let wc = WNDCLASSW {
                lpfnWndProc: Some(qa_wnd_proc),
                hInstance: hinst.into(),
                hbrBackground: HBRUSH::default(),
                lpszClassName: class_name,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);

            let bg_brush = CreateSolidBrush(BG_COLOR);
            let border_brush = CreateSolidBrush(BORDER_COLOR);

            let sw = GetSystemMetrics(SM_CXSCREEN).max(800);
            let sh = GetSystemMetrics(SM_CYSCREEN).max(600);
            let bar_w = 620;
            let bar_h = 58;
            let x = (sw - bar_w) / 2;
            let y = sh - 180;

            // Create hidden first so GWLP_USERDATA + DWM dark/rounded attributes are attached
            // before the very first WM_ERASEBKGND / WM_PAINT runs.
            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                class_name,
                PCWSTR(w!("Ask Sideline...").as_ptr()),
                WS_POPUP,
                x,
                y,
                bar_w,
                bar_h,
                None,
                None,
                Some(hinst.into()),
                None,
            )
            .ok()?;

            let edit_hwnd = CreateWindowExW(
                Default::default(),
                w!("EDIT"),
                PCWSTR(w!("").as_ptr()),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(ES_AUTOHSCROLL as u32),
                18,
                15,
                bar_w - 36,
                28,
                Some(hwnd),
                None,
                Some(hinst.into()),
                None,
            )
            .ok()?;

            let font = CreateFontW(
                -22,
                0,
                0,
                0,
                FW_MEDIUM.0 as i32,
                0,
                0,
                0,
                FONT_CHARSET(0),
                FONT_OUTPUT_PRECISION(0),
                FONT_CLIP_PRECISION(0),
                FONT_QUALITY(5), // CLEARTYPE_QUALITY
                0,
                w!("Segoe UI"),
            );
            let _ = SendMessageW(
                edit_hwnd,
                WM_SETFONT,
                Some(WPARAM(font.0 as usize)),
                Some(LPARAM(1)),
            );

            let mut ctx = Box::new(QuickAskCtx {
                edit_hwnd,
                bg_brush,
                border_brush,
                font,
                armed: false,
                submitted: None,
            });
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, ctx.as_mut() as *mut QuickAskCtx as isize);

            // Apply Windows 11 dark-mode surface, rounded corners, and subtle accent border.
            let dark: u32 = 1;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                &dark as *const u32 as *const c_void,
                std::mem::size_of::<u32>() as u32,
            );
            let corner = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner as *const _ as *const c_void,
                std::mem::size_of_val(&corner) as u32,
            );
            let border = BORDER_COLOR;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                &border as *const COLORREF as *const c_void,
                std::mem::size_of::<COLORREF>() as u32,
            );

            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = InvalidateRect(Some(hwnd), None, true);
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(Some(edit_hwnd));

            let mut msg = MSG::default();
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                if msg.message == WM_CHAR && msg.wParam.0 == 0x7F {
                    // Defense-in-depth: never let ASCII DEL (Ctrl+Backspace glyph) reach EDIT.
                    continue;
                }
                if msg.message == WM_KEYDOWN {
                    let vk = msg.wParam.0 as u32;
                    if vk == VK_ESCAPE {
                        break;
                    }
                    if vk == VK_RETURN {
                        let len = GetWindowTextLengthW(ctx.edit_hwnd);
                        if len > 0 {
                            let mut buf = vec![0u16; len as usize + 1];
                            let got = GetWindowTextW(ctx.edit_hwnd, &mut buf);
                            let txt = String::from_utf16_lossy(&buf[..got as usize])
                                .trim()
                                .to_string();
                            if !txt.is_empty() {
                                ctx.submitted = Some(txt);
                            }
                        }
                        break;
                    }
                    if vk == VK_BACK && key_down(VK_CONTROL_I32) && !key_down(VK_MENU_I32) {
                        delete_prev_word_in_edit(ctx.edit_hwnd);
                        continue;
                    }
                    if vk == b'A' as u32
                        && key_down(VK_CONTROL_I32)
                        && !key_down(VK_MENU_I32)
                        && !key_down(VK_SHIFT_I32)
                    {
                        let _ = SendMessageW(
                            ctx.edit_hwnd,
                            EM_SETSEL,
                            Some(WPARAM(0)),
                            Some(LPARAM(-1)),
                        );
                        continue;
                    }
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }

            let out = ctx.submitted.take();
            ctx.armed = false;
            let _ = DestroyWindow(hwnd);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            let _ = DeleteObject(ctx.font.into());
            let _ = DeleteObject(ctx.bg_brush.into());
            let _ = DeleteObject(ctx.border_brush.into());
            out
        }
    }
}

#[cfg(windows)]
pub use win_impl::spawn_quick_ask_bar;

#[cfg(test)]
mod tests {
    use super::{prev_word_range_utf16, should_dismiss_on_activate};

    fn apply_ctrl_backspace(text: &str, sel_start: usize, sel_end: usize) -> (String, usize) {
        let mut units: Vec<u16> = text.encode_utf16().collect();
        let (a, b) = prev_word_range_utf16(&units, sel_start, sel_end);
        units.drain(a..b);
        (String::from_utf16_lossy(&units), a)
    }

    #[test]
    fn ctrl_backspace_deletes_previous_word_and_trailing_spaces() {
        let (s1, c1) = apply_ctrl_backspace("hello world", 11, 11);
        assert_eq!((s1.as_str(), c1), ("hello ", 6));

        let (s2, c2) = apply_ctrl_backspace(&s1, c1, c1);
        assert_eq!((s2.as_str(), c2), ("", 0));

        let (s3, c3) = apply_ctrl_backspace("hello   world", 8, 8);
        assert_eq!((s3.as_str(), c3), ("world", 0));
    }

    #[test]
    fn ctrl_backspace_handles_punctuation_selection_and_unicode_surrogates() {
        // Punctuation separated from word
        let (s1, c1) = apply_ctrl_backspace("foo.bar?", 8, 8);
        assert_eq!((s1.as_str(), c1), ("foo.bar", 7));
        let (s2, c2) = apply_ctrl_backspace(&s1, c1, c1);
        assert_eq!((s2.as_str(), c2), ("foo.", 4));

        // Active selection deletes only selection
        let (s3, c3) = apply_ctrl_backspace("hello world", 2, 8);
        assert_eq!((s3.as_str(), c3), ("herld", 2));

        // Non-BMP emoji (2 UTF-16 code units) never splits surrogate pair
        let emoji_str = "hi 👋 world";
        let end = emoji_str.encode_utf16().count(); // 3 + 2 + 1 + 5 = 11
        let (s4, c4) = apply_ctrl_backspace(emoji_str, end, end);
        assert_eq!((s4.as_str(), c4), ("hi 👋 ", 6));
        let (s5, c5) = apply_ctrl_backspace(&s4, c4, c4);
        assert_eq!((s5.as_str(), c5), ("hi ", 3));

        // Caret at 0 is a no-op
        assert_eq!(apply_ctrl_backspace("abc", 0, 0), ("abc".into(), 0));
    }

    #[test]
    fn activate_state_arms_on_focus_and_dismisses_on_click_outside() {
        // Stray WA_INACTIVE before initial activation must NOT dismiss
        assert_eq!(should_dismiss_on_activate(false, 0), (false, false));
        // WA_ACTIVE / WA_CLICKACTIVE arms dismissal without closing
        assert_eq!(should_dismiss_on_activate(false, 1), (true, false));
        assert_eq!(should_dismiss_on_activate(false, 2), (true, false));
        // Once armed, WA_INACTIVE (clicking outside / switching windows) dismisses cleanly
        assert_eq!(should_dismiss_on_activate(true, 0), (false, true));
    }
}
