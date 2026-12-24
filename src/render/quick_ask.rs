//! Native Windows Silent Quick-Ask Glass Input Bar (`Ctrl+Shift+Space`).
//!
//! Pops a compact, borderless dark-obsidian input bar near bottom-center of the screen
//! so users in open offices, calls, or quiet rooms can ask Sideline silently via keyboard:
//!   - `Enter` submits directly to `BrainService::ask(...)` and closes immediately
//!   - `Esc` dismisses cleanly

#![cfg(windows)]

use crate::brain::{AskRequest, BrainService};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DeleteObject, SetBkColor, SetTextColor, FONT_CHARSET,
    FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FONT_QUALITY, FW_MEDIUM, HBRUSH, HDC, HFONT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetSystemMetrics, GetWindowTextLengthW, GetWindowTextW, PostQuitMessage, RegisterClassW,
    SendMessageW, SetForegroundWindow, ShowWindow, TranslateMessage, ES_AUTOHSCROLL, MSG,
    SM_CXSCREEN, SM_CYSCREEN, SW_SHOW, WM_CLOSE, WM_CTLCOLOREDIT, WM_KEYDOWN, WM_SETFONT,
    WNDCLASSW, WS_CHILD, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};

static QUICK_ASK_OPEN: AtomicBool = AtomicBool::new(false);

struct QuickAskCtx {
    edit_hwnd: HWND,
    bg_brush: HBRUSH,
    font: HFONT,
    submitted: Option<String>,
}

unsafe extern "system" fn qa_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CTLCOLOREDIT => {
            let hdc = HDC(wparam.0 as *mut _);
            unsafe {
                SetTextColor(hdc, COLORREF(0x00FBF7F4)); // crisp light text
                SetBkColor(hdc, COLORREF(0x001E1711));   // dark obsidian bg
            }
            let ptr = unsafe {
                windows::Win32::UI::WindowsAndMessaging::GetWindowLongPtrW(
                    hwnd,
                    windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
                )
            } as *mut QuickAskCtx;
            if !ptr.is_null() {
                return LRESULT(unsafe { (*ptr).bg_brush.0 } as isize);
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
            });
        }
    });
}

fn run_quick_ask_dialog() -> Option<String> {
    unsafe {
        let hinst = GetModuleHandleW(None).ok()?;
        let class_name = w!("SidelineQuickAskBar");
        let bg_brush = CreateSolidBrush(COLORREF(0x001E1711));
        let wc = WNDCLASSW {
            lpfnWndProc: Some(qa_wnd_proc),
            hInstance: hinst.into(),
            hbrBackground: bg_brush,
            lpszClassName: class_name,
            ..Default::default()
        };
        let _ = RegisterClassW(&wc);

        let sw = GetSystemMetrics(SM_CXSCREEN).max(800);
        let sh = GetSystemMetrics(SM_CYSCREEN).max(600);
        let bar_w = 620;
        let bar_h = 58;
        let x = (sw - bar_w) / 2;
        let y = sh - 180;

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
            class_name,
            PCWSTR(w!("Ask Sideline...").as_ptr()),
            WS_POPUP | WS_VISIBLE,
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
            WS_CHILD | WS_VISIBLE | windows::Win32::UI::WindowsAndMessaging::WINDOW_STYLE(ES_AUTOHSCROLL as u32),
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
        let _ = SendMessageW(edit_hwnd, WM_SETFONT, Some(WPARAM(font.0 as usize)), Some(LPARAM(1)));

        let mut ctx = Box::new(QuickAskCtx {
            edit_hwnd,
            bg_brush,
            font,
            submitted: None,
        });
        windows::Win32::UI::WindowsAndMessaging::SetWindowLongPtrW(
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::GWLP_USERDATA,
            ctx.as_mut() as *mut QuickAskCtx as isize,
        );

        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = SetForegroundWindow(hwnd);
        let _ = SetFocus(Some(edit_hwnd));

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_KEYDOWN {
                let vk = msg.wParam.0 as u32;
                if vk == 0x1B {
                    // VK_ESCAPE -> cancel
                    break;
                }
                if vk == 0x0D {
                    // VK_RETURN -> submit text
                    let len = GetWindowTextLengthW(ctx.edit_hwnd);
                    if len > 0 {
                        let mut buf = vec![0u16; len as usize + 1];
                        let got = GetWindowTextW(ctx.edit_hwnd, &mut buf);
                        let txt = String::from_utf16_lossy(&buf[..got as usize]).trim().to_string();
                        if !txt.is_empty() {
                            ctx.submitted = Some(txt);
                        }
                    }
                    break;
                }
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        let out = ctx.submitted.take();
        let _ = DestroyWindow(hwnd);
        let _ = DeleteObject(ctx.font.into());
        let _ = DeleteObject(ctx.bg_brush.into());
        out
    }
}
