//! Native Windows 11 platform adapter (DWM bounds, Z-order occlusion, GDI visual
//! emptiness sampling, and SetWinEventHook live tracking).

use crate::layout::{BusyGrid, Rect};
use crate::platform::{Platform, VisibleWindow, WindowInfo};
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::Mutex;
use std::time::Instant;
use windows::core::{w, BOOL, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteFontCollection, IDWriteTextFormat,
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_BOLD, DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_METRICS, DWRITE_WORD_WRAPPING_EMERGENCY_BREAK,
};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, GetMonitorInfoW,
    MonitorFromRect, ReleaseDC, SelectObject, SetStretchBltMode, StretchBlt, BITMAPINFO,
    BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HALFTONE, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    SRCCOPY,
};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetForegroundWindow, GetSystemMetrics, GetWindowLongW, GetWindowRect,
    GetWindowTextW, IsIconic, IsWindow, IsWindowVisible, PostMessageW, EVENT_OBJECT_DESTROY,
    EVENT_OBJECT_HIDE, EVENT_OBJECT_LOCATIONCHANGE, EVENT_SYSTEM_FOREGROUND,
    EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MOVESIZEEND,
    EVENT_SYSTEM_MOVESIZESTART, GWL_EXSTYLE, OBJID_WINDOW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
    WS_EX_LAYERED, WS_EX_TRANSPARENT,
};

pub const WM_OVERLAY_DIRTY: u32 = 0x0401; // WM_USER + 1
pub const WM_OVERLAY_QUIT: u32 = 0x0402;  // WM_USER + 2

pub fn enable_dpi_awareness() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked: u32 = 0;
    let hr = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut c_void,
            std::mem::size_of::<u32>() as u32,
        )
    };
    hr.is_ok() && cloaked != 0
}

fn dwm_rect(hwnd: HWND) -> Option<Rect> {
    let mut rc = RECT::default();
    let ok = unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rc as *mut RECT as *mut c_void,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_ok()
            || GetWindowRect(hwnd, &mut rc).is_ok()
    };
    if !ok {
        return None;
    }
    let w = rc.right - rc.left;
    let h = rc.bottom - rc.top;
    if w <= 0 || h <= 0 {
        None
    } else {
        Some(Rect::new(rc.left, rc.top, w, h))
    }
}

struct DWriteMeasurer {
    factory: IDWriteFactory,
    formats: HashMap<(String, u32, bool), IDWriteTextFormat>,
}

// DirectWrite shared factory & text formats are free-threaded; access is serialized by Mutex.
unsafe impl Send for DWriteMeasurer {}

impl DWriteMeasurer {
    fn new() -> Option<Self> {
        let factory: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }.ok()?;
        Some(Self {
            factory,
            formats: HashMap::new(),
        })
    }

    fn measure(&mut self, font_family: &str, font_size: f32, bold: bool, text: &str, max_width: f32) -> Option<(f32, f32)> {
        let key = (font_family.to_string(), (font_size * 2.0).round() as u32, bold);
        if !self.formats.contains_key(&key) {
            if self.formats.len() > 32 {
                self.formats.clear();
            }
            let fam_wide: Vec<u16> = font_family.encode_utf16().chain(std::iter::once(0)).collect();
            let weight = if bold { DWRITE_FONT_WEIGHT_BOLD } else { DWRITE_FONT_WEIGHT_MEDIUM };
            let fmt = unsafe {
                self.factory.CreateTextFormat(
                    PCWSTR(fam_wide.as_ptr()),
                    None,
                    weight,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    font_size,
                    w!("en-us"),
                )
            }
            .ok()?;
            unsafe {
                let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_EMERGENCY_BREAK);
                let _ = fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            }
            self.formats.insert(key.clone(), fmt);
        }
        let fmt = self.formats.get(&key)?;
        let wide: Vec<u16> = text.encode_utf16().collect();
        let layout = unsafe {
            self.factory
                .CreateTextLayout(&wide, fmt, max_width.max(40.0), 4096.0)
        }
        .ok()?;
        let mut metrics = DWRITE_TEXT_METRICS::default();
        unsafe { layout.GetMetrics(&mut metrics) }.ok()?;
        Some((
            metrics.widthIncludingTrailingWhitespace.max(metrics.width),
            metrics.height,
        ))
    }

    fn list_fonts(&self) -> Vec<String> {
        let mut col: Option<IDWriteFontCollection> = None;
        if unsafe { self.factory.GetSystemFontCollection(&mut col, false) }.is_err() {
            return Vec::new();
        }
        let Some(col) = col else { return Vec::new() };
        let count = unsafe { col.GetFontFamilyCount() };
        let mut names: Vec<String> = Vec::with_capacity(count as usize);
        for i in 0..count {
            let Ok(fam) = (unsafe { col.GetFontFamily(i) }) else { continue };
            let Ok(loc) = (unsafe { fam.GetFamilyNames() }) else { continue };
            let mut idx = 0u32;
            let mut exists = BOOL(0);
            let _ = unsafe { loc.FindLocaleName(w!("en-us"), &mut idx, &mut exists) };
            if !exists.as_bool() {
                idx = 0;
            }
            let Ok(len) = (unsafe { loc.GetStringLength(idx) }) else { continue };
            if len == 0 || len > 256 {
                continue;
            }
            let mut buf = vec![0u16; len as usize + 1];
            if unsafe { loc.GetString(idx, &mut buf) }.is_ok() {
                let name = String::from_utf16_lossy(&buf[..len as usize]).trim().to_string();
                if !name.is_empty() && !name.starts_with('@') {
                    names.push(name);
                }
            }
        }
        names.sort_by_key(|a| a.to_ascii_lowercase());
        names.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
        names
    }
}

pub struct WinPlatform {
    busy_cache: Mutex<Option<(Instant, Rect, BusyGrid)>>,
    dwrite: Mutex<Option<DWriteMeasurer>>,
}

impl WinPlatform {
    pub fn new() -> Self {
        Self {
            busy_cache: Mutex::new(None),
            dwrite: Mutex::new(DWriteMeasurer::new()),
        }
    }
}

impl Platform for WinPlatform {
    fn virtual_screen_rect(&self) -> Rect {
        unsafe {
            Rect::new(
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )
        }
    }

    fn window_info(&self, hwnd_raw: i64) -> WindowInfo {
        let hwnd = HWND(hwnd_raw as isize as *mut c_void);
        unsafe {
            if hwnd_raw == 0 || !IsWindow(Some(hwnd)).as_bool() {
                return WindowInfo {
                    hwnd: hwnd_raw,
                    rect: Rect::new(0, 0, 0, 0),
                    exists: false,
                    visible: false,
                    minimized: false,
                };
            }
            let minimized = IsIconic(hwnd).as_bool();
            let visible = IsWindowVisible(hwnd).as_bool() && !minimized && !is_cloaked(hwnd);
            let rect = dwm_rect(hwnd).unwrap_or(Rect::new(0, 0, 0, 0));
            WindowInfo {
                hwnd: hwnd_raw,
                rect,
                exists: true,
                visible,
                minimized,
            }
        }
    }

    fn occluding_rects(&self, target_hwnd: i64, ignore_hwnd: i64) -> Vec<Rect> {
        struct Ctx {
            target: i64,
            ignore: i64,
            out: Vec<Rect>,
        }
        unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let ctx = unsafe { &mut *(lparam.0 as *mut Ctx) };
            let h = hwnd.0 as isize as i64;
            if h == ctx.target {
                return BOOL(0); // Reached target in Z-order
            }
            if h == ctx.ignore {
                return BOOL(1);
            }
            unsafe {
                if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() || is_cloaked(hwnd) {
                    return BOOL(1);
                }
                let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
                if (ex & WS_EX_TRANSPARENT.0) != 0 && (ex & WS_EX_LAYERED.0) != 0 {
                    return BOOL(1);
                }
                if let Some(r) = dwm_rect(hwnd)
                    && r.w > 16 && r.h > 16 {
                        ctx.out.push(r);
                    }
            }
            BOOL(1)
        }
        let mut ctx = Ctx {
            target: target_hwnd,
            ignore: ignore_hwnd,
            out: Vec::new(),
        };
        unsafe {
            let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut Ctx as isize));
        }
        ctx.out
    }

    fn monitor_work_area(&self, rect: Rect) -> Rect {
        let rc = RECT {
            left: rect.x,
            top: rect.y,
            right: rect.x + rect.w.max(1),
            bottom: rect.y + rect.h.max(1),
        };
        unsafe {
            let hmon = MonitorFromRect(&rc, MONITOR_DEFAULTTONEAREST);
            if hmon.is_invalid() {
                return self.virtual_screen_rect();
            }
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if !GetMonitorInfoW(hmon, &mut mi).as_bool() {
                return self.virtual_screen_rect();
            }
            let w = mi.rcWork.right - mi.rcWork.left;
            let h = mi.rcWork.bottom - mi.rcWork.top;
            Rect::new(mi.rcWork.left, mi.rcWork.top, w, h)
        }
    }

    fn list_visible_windows(&self, ignore_hwnd: i64) -> Vec<VisibleWindow> {
        struct Ctx {
            ignore: i64,
            out: Vec<VisibleWindow>,
        }
        unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
            let ctx = unsafe { &mut *(lparam.0 as *mut Ctx) };
            let h = hwnd.0 as isize as i64;
            if h == ctx.ignore {
                return BOOL(1);
            }
            unsafe {
                if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() || is_cloaked(hwnd) {
                    return BOOL(1);
                }
                let ex = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
                if (ex & WS_EX_TRANSPARENT.0) != 0 && (ex & WS_EX_LAYERED.0) != 0 {
                    return BOOL(1);
                }
                if let Some(r) = dwm_rect(hwnd)
                    && r.w >= 40 && r.h >= 40 {
                        let mut buf = [0u16; 256];
                        let len = GetWindowTextW(hwnd, &mut buf);
                        if len > 0 {
                            let title = String::from_utf16_lossy(&buf[..len as usize]).trim().to_string();
                            if !title.is_empty() {
                                ctx.out.push(VisibleWindow {
                                    hwnd: h,
                                    title,
                                    rect: r.to_arr(),
                                });
                            }
                        }
                    }
            }
            BOOL(1)
        }
        let mut ctx = Ctx {
            ignore: ignore_hwnd,
            out: Vec::new(),
        };
        unsafe {
            let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut Ctx as isize));
        }
        ctx.out
    }

    fn foreground_window(&self) -> Option<i64> {
        let h = unsafe { GetForegroundWindow() };
        let v = h.0 as isize as i64;
        if v == 0 { None } else { Some(v) }
    }

    fn sample_visual_busy_grid(&self, work_area: Rect) -> Option<BusyGrid> {
        let now = Instant::now();
        {
            let guard = self.busy_cache.lock().unwrap();
            if let Some((ts, cached_wa, ref grid)) = *guard
                && cached_wa == work_area && now.saturating_duration_since(ts).as_millis() < 1500 {
                    return Some(grid.clone());
                }
        }

        const COLS: usize = 48;
        const ROWS: usize = 24;
        let sw = (COLS * 4) as i32;
        let sh = (ROWS * 4) as i32;

        unsafe {
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return None;
            }
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            if mem_dc.is_invalid() {
                ReleaseDC(None, screen_dc);
                return None;
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: sw,
                    biHeight: -sh, // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut bits: *mut c_void = std::ptr::null_mut();
            let hbmp = match CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(h) if !bits.is_null() => h,
                _ => {
                    let _ = DeleteDC(mem_dc);
                    ReleaseDC(None, screen_dc);
                    return None;
                }
            };
            let old = SelectObject(mem_dc, hbmp.into());
            let _ = SetStretchBltMode(mem_dc, HALFTONE);
            let ok = StretchBlt(
                mem_dc,
                0,
                0,
                sw,
                sh,
                Some(screen_dc),
                work_area.x,
                work_area.y,
                work_area.w,
                work_area.h,
                SRCCOPY,
            )
            .as_bool();

            let grid = if ok {
                let slice = std::slice::from_raw_parts(bits as *const u8, (sw * sh * 4) as usize);
                let luma = |x: usize, y: usize| -> i32 {
                    let off = (y * sw as usize + x) * 4;
                    let b = slice[off] as i32;
                    let g = slice[off + 1] as i32;
                    let r = slice[off + 2] as i32;
                    (r * 77 + g * 150 + b * 29) >> 8
                };
                let mut cells = Vec::with_capacity(COLS * ROWS);
                for gr in 0..ROWS {
                    let y0 = gr * 4;
                    for gc in 0..COLS {
                        let x0 = gc * 4;
                        let mut energy = 0i32;
                        for dy in 0..4 {
                            let y = y0 + dy;
                            let yn = (y + 1).min(sh as usize - 1);
                            for dx in 0..4 {
                                let x = x0 + dx;
                                let xn = (x + 1).min(sw as usize - 1);
                                let c = luma(x, y);
                                energy += (c - luma(xn, y)).abs() + (c - luma(x, yn)).abs();
                            }
                        }
                        cells.push((energy as f32 / 700.0).min(1.0));
                    }
                }
                Some(BusyGrid { cols: COLS, rows: ROWS, cells })
            } else {
                None
            };

            SelectObject(mem_dc, old);
            let _ = DeleteObject(hbmp.into());
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);

            if let Some(ref g) = grid {
                *self.busy_cache.lock().unwrap() = Some((now, work_area, g.clone()));
            }
            grid
        }
    }

    fn measure_text(
        &self,
        font_family: &str,
        font_size: f32,
        bold: bool,
        text: &str,
        max_width: f32,
    ) -> Option<(f32, f32)> {
        let mut guard = self.dwrite.lock().ok()?;
        let measurer = guard.as_mut()?;
        measurer.measure(font_family, font_size, bold, text, max_width)
    }

    fn list_fonts(&self) -> Vec<String> {
        if let Ok(guard) = self.dwrite.lock()
            && let Some(ref m) = *guard {
                let fonts = m.list_fonts();
                if !fonts.is_empty() {
                    return fonts;
                }
            }
        vec!["Segoe UI".into(), "Consolas".into(), "Arial".into()]
    }
}

static NOTIFY_HWND: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

unsafe extern "system" fn win_event_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if id_object != OBJID_WINDOW.0 || hwnd.0.is_null() {
        return;
    }
    let target = NOTIFY_HWND.load(std::sync::atomic::Ordering::Relaxed);
    if target != 0 {
        unsafe {
            let _ = PostMessageW(
                Some(HWND(target as *mut c_void)),
                WM_OVERLAY_DIRTY,
                Default::default(),
                Default::default(),
            );
        }
    }
}

pub struct WinEventHooks {
    hooks: Vec<HWINEVENTHOOK>,
}

impl WinEventHooks {
    pub fn install(overlay_hwnd: HWND) -> Self {
        NOTIFY_HWND.store(overlay_hwnd.0 as isize, std::sync::atomic::Ordering::Relaxed);
        let ranges = [
            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            (EVENT_SYSTEM_MOVESIZESTART, EVENT_SYSTEM_MOVESIZEEND),
            (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
            (EVENT_OBJECT_DESTROY, EVENT_OBJECT_HIDE),
            (EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE),
        ];
        let mut hooks = Vec::new();
        for (lo, hi) in ranges {
            let h = unsafe {
                SetWinEventHook(
                    lo,
                    hi,
                    None,
                    Some(win_event_proc),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                )
            };
            if !h.is_invalid() {
                hooks.push(h);
            }
        }
        Self { hooks }
    }
}

impl Drop for WinEventHooks {
    fn drop(&mut self) {
        NOTIFY_HWND.store(0, std::sync::atomic::Ordering::Relaxed);
        for h in self.hooks.drain(..) {
            unsafe {
                let _ = UnhookWinEvent(h);
            }
        }
    }
}
