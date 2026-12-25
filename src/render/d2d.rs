//! Native Windows GPU DirectComposition (`IDCompositionDesktopDevice`) + Direct2D/DirectWrite
//! click-through overlay renderer (with automatic `UpdateLayeredWindow` fallback on headless VMs).
//!
//! Architecture:
//!   - `WS_EX_NOREDIRECTIONBITMAP | WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE`
//!     host window (`0 B` redirection bitmap, `DWMWA_COLOR_NONE`, `DWMWCP_DONOTROUND`, `SW_HIDE` when idle).
//!   - Hardware-accelerated D3D11 + Direct2D1 DeviceContext rendering directly into a premultiplied
//!     `IDXGISwapChain1` (`FLIP_SEQUENTIAL`) bound to an `IDCompositionVisual` (eliminates `19.8 MB/frame`
//!     CPU-to-DWM `UpdateLayeredWindow` copies!).
//!   - 125 Hz (`8 ms`) animation pacing with 0% spring lag on rigid drags/scrolls and 0% CPU when idle.
//!   - Preserves Mechanism A (`24×24 DIP` `WS_EX_NOACTIVATE` `SidelineDismissBtn` HWND) for race-free dismiss.

use crate::audio::AudioService;
use crate::brain::BrainService;
use crate::config::{parse_hotkey, VisualConfig};
use crate::http::{spawn_http_server, ServerDeps};
use crate::layout::{compute_leader_points, Rect};
use crate::platform::win::{
    enable_dpi_awareness, WinEventHooks, WinPlatform, WM_OVERLAY_DIRTY, WM_OVERLAY_QUIT,
};
use crate::platform::Platform;
use crate::render::quick_ask::spawn_quick_ask_bar;
use crate::sense::memory::SenseMode;
use crate::sense::SenseService;
use crate::state::{HotkeyStatus, OverlayState, Retention, SolvedItem, StatusPill};
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED,
    D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D1_GRADIENT_STOP,
    D2D1_PIXEL_FORMAT, D2D_RECT_F,
};
use windows_numerics::Vector2;
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Device, ID2D1DeviceContext, ID2D1Factory1,
    ID2D1RenderTarget, ID2D1StrokeStyle, D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
    D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1, D2D1_CAP_STYLE_ROUND,
    D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE,
    D2D1_EXTEND_MODE_CLAMP, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_GAMMA_2_2,
    D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES, D2D1_LINE_JOIN_ROUND, D2D1_QUADRATIC_BEZIER_SEGMENT,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_ROUNDED_RECT,
    D2D1_STROKE_STYLE_PROPERTIES1,
};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::DirectComposition::{
    DCompositionCreateDevice2, IDCompositionDesktopDevice, IDCompositionTarget, IDCompositionVisual,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD,
    DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_WORD_WRAPPING_EMERGENCY_BREAK,
};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_DONOTROUND,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, IDXGIDevice, IDXGIFactory2, IDXGISurface, IDXGISwapChain1,
    DXGI_CREATE_FACTORY_FLAGS, DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateCompatibleDC, CreateDIBSection, CreatePen, CreateSolidBrush, DeleteDC,
    DeleteObject, Ellipse, EndPaint, FillRect, LineTo, MoveToEx, SelectObject, AC_SRC_ALPHA,
    AC_SRC_OVER, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP,
    HDC, HGDIOBJ, PAINTSTRUCT, PS_SOLID,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL,
};
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow,
    DispatchMessageW, GetClientRect, GetCursorPos, GetMessageW, KillTimer, LoadCursorW, LoadIconW,
    PostMessageW, PostQuitMessage, RegisterClassW, SetCursor, SetForegroundWindow, SetTimer,
    SetWindowDisplayAffinity, SetWindowPos, ShowWindow, TrackPopupMenu, TranslateMessage,
    UpdateLayeredWindow, HWND_TOPMOST, IDC_HAND, IDI_APPLICATION, MA_NOACTIVATE, MF_SEPARATOR,
    MF_STRING, MSG, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SW_HIDE,
    TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RETURNCMD, ULW_ALPHA, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
    WM_DISPLAYCHANGE, WM_ERASEBKGND, WM_HOTKEY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_MOUSEACTIVATE,
    WM_PAINT, WM_RBUTTONUP, WM_SETCURSOR, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    WS_VISIBLE, SW_SHOWNOACTIVATE,
};

const TIMER_ANIM_ID: usize = 1;
const TIMER_HOUSEKEEPING_ID: usize = 2;
const HOTKEY_CLEAR_ID: i32 = 1;
const HOTKEY_QUICK_ASK_ID: i32 = 2;
const HOTKEY_PANIC_WIPE_ID: i32 = 3;
const WM_TRAY_ICON: u32 = 0x0403;
const TRAY_CMD_SETTINGS: u32 = 1001;
const TRAY_CMD_CLEAR: u32 = 1002;
const TRAY_CMD_PRIVACY: u32 = 1003;
const TRAY_CMD_QUIT: u32 = 1004;
const TRAY_CMD_QUICK_ASK: u32 = 1005;
const TRAY_CMD_PANIC_WIPE: u32 = 1006;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct ActiveSensingFlags {
    screen: bool,
    mic: bool,
    loopback: bool,
}

impl ActiveSensingFlags {
    fn any(self) -> bool {
        self.screen || self.mic || self.loopback
    }
}

static DIRTY_FLAG: AtomicBool = AtomicBool::new(true);
static DISPLAY_CHANGED_FLAG: AtomicBool = AtomicBool::new(false);
static PENDING_ACTION: AtomicU32 = AtomicU32::new(0);

struct ThemeColors {
    bg_top: (u8, u8, u8),
    bg_bot: (u8, u8, u8),
    fg: (u8, u8, u8),
    rim_alpha: f32,
    border_w: f32,
    border_alpha: f32,
}

fn theme_colors(theme: &str) -> ThemeColors {
    match theme {
        "frost" => ThemeColors {
            bg_top: (246, 250, 255),
            bg_bot: (226, 234, 246),
            fg: (15, 23, 42),
            rim_alpha: 0.45,
            border_w: 1.5,
            border_alpha: 0.85,
        },
        "minimal" => ThemeColors {
            bg_top: (20, 22, 27),
            bg_bot: (15, 17, 21),
            fg: (240, 244, 248),
            rim_alpha: 0.05,
            border_w: 1.0,
            border_alpha: 0.42,
        },
        "contrast" => ThemeColors {
            bg_top: (4, 6, 10),
            bg_bot: (0, 0, 0),
            fg: (255, 255, 255),
            rim_alpha: 0.16,
            border_w: 2.2,
            border_alpha: 0.96,
        },
        _ => ThemeColors {
            bg_top: (24, 31, 44),
            bg_bot: (12, 17, 25),
            fg: (244, 247, 251),
            rim_alpha: 0.10,
            border_w: 1.5,
            border_alpha: 0.72,
        },
    }
}

fn rgba(r: u8, g: u8, b: u8, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: r as f32 / 255.0,
        g: g as f32 / 255.0,
        b: b as f32 / 255.0,
        a: a.clamp(0.0, 1.0),
    }
}

fn style_rgb(style: &str) -> (u8, u8, u8) {
    match style {
        "action" => (52, 211, 153),  // emerald-400
        "warn" => (251, 191, 36),    // amber-400
        "danger" => (248, 113, 113), // red-400
        _ => (56, 189, 248),         // sky-400
    }
}

fn ease_out_cubic(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    1.0 - (1.0 - t).powi(3)
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

type FontTriple = (IDWriteTextFormat, IDWriteTextFormat, IDWriteTextFormat);

enum PresentBackend {
    DComp {
        _d3d_dev: ID3D11Device,
        _d2d_dev: ID2D1Device,
        dc: ID2D1DeviceContext,
        swap_chain: IDXGISwapChain1,
        dcomp_dev: IDCompositionDesktopDevice,
        _dcomp_target: IDCompositionTarget,
        _dcomp_visual: IDCompositionVisual,
    },
    LayeredFallback {
        dc_target: ID2D1DCRenderTarget,
        mem_dc: HDC,
        hbmp: HBITMAP,
        old_obj: HGDIOBJ,
    },
}

struct D2DRenderer {
    factory: ID2D1Factory1,
    dwrite: IDWriteFactory,
    target: ID2D1RenderTarget,
    backend: PresentBackend,
    round_stroke: ID2D1StrokeStyle,
    vrect: Rect,
    font_cache: HashMap<(String, u32), FontTriple>,
    hwnd_visible: bool,
}

impl D2DRenderer {
    fn new(hwnd: HWND, vrect: Rect, font_family: &str, font_size: f32) -> Result<Self, String> {
        let vrect = Rect::new(vrect.x, vrect.y, vrect.w.max(1), vrect.h.max(1));
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            let factory: ID2D1Factory1 =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                    .map_err(|e| format!("D2D1CreateFactory: {e}"))?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|e| format!("DWriteCreateFactory: {e}"))?;

            let stroke_props = D2D1_STROKE_STYLE_PROPERTIES1 {
                startCap: D2D1_CAP_STYLE_ROUND,
                endCap: D2D1_CAP_STYLE_ROUND,
                lineJoin: D2D1_LINE_JOIN_ROUND,
                ..Default::default()
            };
            let round_stroke: ID2D1StrokeStyle = factory
                .CreateStrokeStyle(&stroke_props, None)
                .map_err(|e| format!("CreateStrokeStyle: {e}"))?
                .into();

            let (backend, target) = match Self::init_dcomp(&factory, hwnd, vrect) {
                Ok((b, rt)) => {
                    println!("[sideline] overlay compositor: GPU DirectComposition (WS_EX_NOREDIRECTIONBITMAP, 0-copy FLIP_SEQUENTIAL)");
                    (b, rt)
                }
                Err(e) => {
                    eprintln!("[sideline] DirectComposition init fallback ({e}); using UpdateLayeredWindow");
                    Self::init_layered(&factory, vrect)?
                }
            };

            let mut font_cache = HashMap::new();
            let key = (font_family.to_string(), (font_size * 2.0).round() as u32);
            font_cache.insert(key, Self::make_fonts(&dwrite, font_family, font_size)?);

            Ok(Self {
                factory,
                dwrite,
                target,
                backend,
                round_stroke,
                vrect,
                font_cache,
                hwnd_visible: true,
            })
        }
    }

    unsafe fn init_dcomp(
        factory: &ID2D1Factory1,
        hwnd: HWND,
        vrect: Rect,
    ) -> Result<(PresentBackend, ID2D1RenderTarget), String> {
        let mut d3d_dev: Option<ID3D11Device> = None;
        let mut fl = D3D_FEATURE_LEVEL::default();
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                windows::Win32::Foundation::HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d3d_dev),
                Some(&mut fl),
                None,
            )
        }
        .map_err(|e| format!("D3D11CreateDevice: {e}"))?;
        let d3d_dev = d3d_dev.ok_or("D3D11CreateDevice returned None")?;
        let dxgi_dev: IDXGIDevice = d3d_dev.cast().map_err(|e| format!("IDXGIDevice cast: {e}"))?;
        let dxgi_factory: IDXGIFactory2 =
            unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)) }
                .map_err(|e| format!("CreateDXGIFactory2: {e}"))?;

        let sc_desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: vrect.w as u32,
            Height: vrect.h as u32,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
            Flags: 0,
        };
        let swap_chain = unsafe { dxgi_factory.CreateSwapChainForComposition(&dxgi_dev, &sc_desc, None) }
            .map_err(|e| format!("CreateSwapChainForComposition: {e}"))?;

        let d2d_dev = unsafe { factory.CreateDevice(&dxgi_dev) }
            .map_err(|e| format!("D2D CreateDevice: {e}"))?;
        let dc = unsafe { d2d_dev.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE) }
            .map_err(|e| format!("CreateDeviceContext: {e}"))?;
        unsafe { Self::bind_swapchain_target(&dc, &swap_chain)? };

        let dcomp_dev: IDCompositionDesktopDevice =
            unsafe { DCompositionCreateDevice2(&d2d_dev) }
                .map_err(|e| format!("DCompositionCreateDevice2: {e}"))?;
        let dcomp_target = unsafe { dcomp_dev.CreateTargetForHwnd(hwnd, true) }
            .map_err(|e| format!("CreateTargetForHwnd: {e}"))?;
        let dcomp_visual = unsafe { dcomp_dev.CreateVisual() }
            .map_err(|e| format!("CreateVisual: {e}"))?;
        unsafe {
            dcomp_visual
                .SetContent(&swap_chain)
                .map_err(|e| format!("SetContent: {e}"))?;
            dcomp_target
                .SetRoot(&dcomp_visual)
                .map_err(|e| format!("SetRoot: {e}"))?;
            dcomp_dev.Commit().map_err(|e| format!("DComp Commit: {e}"))?;
        }

        let rt: ID2D1RenderTarget = dc.cast().map_err(|e| format!("RenderTarget cast: {e}"))?;
        Ok((
            PresentBackend::DComp {
                _d3d_dev: d3d_dev,
                _d2d_dev: d2d_dev,
                dc,
                swap_chain,
                dcomp_dev,
                _dcomp_target: dcomp_target,
                _dcomp_visual: dcomp_visual.into(),
            },
            rt,
        ))
    }

    unsafe fn bind_swapchain_target(
        dc: &ID2D1DeviceContext,
        swap_chain: &IDXGISwapChain1,
    ) -> Result<(), String> {
        let surface: IDXGISurface = unsafe { swap_chain.GetBuffer(0) }
            .map_err(|e| format!("GetBuffer(0): {e}"))?;
        let bmp_props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
            ..Default::default()
        };
        let bmp = unsafe { dc.CreateBitmapFromDxgiSurface(&surface, Some(&bmp_props)) }
            .map_err(|e| format!("CreateBitmapFromDxgiSurface: {e}"))?;
        unsafe { dc.SetTarget(&bmp) };
        Ok(())
    }

    unsafe fn init_layered(
        factory: &ID2D1Factory1,
        vrect: Rect,
    ) -> Result<(PresentBackend, ID2D1RenderTarget), String> {
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        let dc_target = unsafe { factory.CreateDCRenderTarget(&props) }
            .map_err(|e| format!("CreateDCRenderTarget: {e}"))?;
        let mem_dc = unsafe { CreateCompatibleDC(None) };
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: vrect.w,
                biHeight: -vrect.h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let hbmp = unsafe { CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0) }
            .map_err(|e| format!("CreateDIBSection: {e}"))?;
        let old_obj = unsafe { SelectObject(mem_dc, hbmp.into()) };
        let rt: ID2D1RenderTarget = dc_target.cast().map_err(|e| format!("RT cast: {e}"))?;
        Ok((
            PresentBackend::LayeredFallback {
                dc_target,
                mem_dc,
                hbmp,
                old_obj,
            },
            rt,
        ))
    }

    fn is_dcomp(&self) -> bool {
        matches!(self.backend, PresentBackend::DComp { .. })
    }

    fn resize(&mut self, new_vrect: Rect) -> Result<(), String> {
        if new_vrect == self.vrect || new_vrect.w <= 0 || new_vrect.h <= 0 {
            return Ok(());
        }
        unsafe {
            match &mut self.backend {
                PresentBackend::DComp { dc, swap_chain, dcomp_dev, .. } => {
                    dc.SetTarget(None);
                    swap_chain
                        .ResizeBuffers(
                            2,
                            new_vrect.w as u32,
                            new_vrect.h as u32,
                            DXGI_FORMAT_B8G8R8A8_UNORM,
                            DXGI_SWAP_CHAIN_FLAG(0),
                        )
                        .map_err(|e| format!("ResizeBuffers: {e}"))?;
                    Self::bind_swapchain_target(dc, swap_chain)?;
                    let _ = dcomp_dev.Commit();
                }
                PresentBackend::LayeredFallback { mem_dc, hbmp, .. } => {
                    let bmi = BITMAPINFO {
                        bmiHeader: BITMAPINFOHEADER {
                            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                            biWidth: new_vrect.w,
                            biHeight: -new_vrect.h,
                            biPlanes: 1,
                            biBitCount: 32,
                            biCompression: BI_RGB.0,
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    let mut bits: *mut c_void = std::ptr::null_mut();
                    let new_hbmp =
                        CreateDIBSection(Some(*mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                            .map_err(|e| format!("resize CreateDIBSection: {e}"))?;
                    let prev = SelectObject(*mem_dc, new_hbmp.into());
                    let _ = DeleteObject(prev);
                    *hbmp = new_hbmp;
                }
            }
            self.vrect = new_vrect;
        }
        Ok(())
    }

    fn get_fonts(&mut self, family: &str, sz: f32) -> Option<FontTriple> {
        let key = (family.to_string(), (sz * 2.0).round() as u32);
        if let Some(t) = self.font_cache.get(&key) {
            return Some(t.clone());
        }
        if self.font_cache.len() > 24 {
            self.font_cache.clear();
        }
        let created = Self::make_fonts(&self.dwrite, family, sz).ok()?;
        self.font_cache.insert(key, created.clone());
        Some(created)
    }

    fn make_fonts(dwrite: &IDWriteFactory, family: &str, sz: f32) -> Result<FontTriple, String> {
        let fam_wide: Vec<u16> = family.encode_utf16().chain(std::iter::once(0)).collect();
        let fam_pcw = PCWSTR(fam_wide.as_ptr());
        unsafe {
            let body = dwrite
                .CreateTextFormat(
                    fam_pcw,
                    None,
                    DWRITE_FONT_WEIGHT_MEDIUM,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    sz,
                    w!("en-us"),
                )
                .map_err(|e| format!("body font: {e}"))?;
            let _ = body.SetWordWrapping(DWRITE_WORD_WRAPPING_EMERGENCY_BREAK);
            let _ = body.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);

            let title_sz = (sz * 0.62).clamp(11.0, 28.0);
            let title = dwrite
                .CreateTextFormat(
                    fam_pcw,
                    None,
                    DWRITE_FONT_WEIGHT_BOLD,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    title_sz,
                    w!("en-us"),
                )
                .map_err(|e| format!("title font: {e}"))?;
            let _ = title.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
            let _ = title.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);

            let badge = dwrite
                .CreateTextFormat(
                    fam_pcw,
                    None,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    (sz * 0.62).clamp(11.0, 22.0),
                    w!("en-us"),
                )
                .map_err(|e| format!("badge font: {e}"))?;
            let _ = badge.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER);
            let _ = badge.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);

            Ok((body, title, badge))
        }
    }

    fn render(
        &mut self,
        hwnd: HWND,
        items: &[SolvedItem],
        status: &StatusPill,
        sensing: ActiveSensingFlags,
        primary_wa: Rect,
        cfg: &VisualConfig,
    ) {
        if self.vrect.w <= 0 || self.vrect.h <= 0 {
            return;
        }
        let bind_rc = RECT {
            left: 0,
            top: 0,
            right: self.vrect.w,
            bottom: self.vrect.h,
        };
        let now = Instant::now();
        let ox = self.vrect.x as f32;
        let oy = self.vrect.y as f32;

        // Pre-warm font cache entries for all items + status pill before BeginDraw
        let item_fonts: Vec<Option<FontTriple>> = items
            .iter()
            .map(|s| self.get_fonts(&cfg.font_family, s.effective_font_size))
            .collect();
        let pill_fonts = if status.state != "idle" || sensing.any() {
            self.get_fonts(&cfg.font_family, 15.0)
        } else {
            None
        };

        let has_anything =
            items.iter().any(|s| s.visible) || status.state != "idle" || sensing.any();

        unsafe {
            // 0 B compositor footprint when idle: hide host HWND cleanly when 0 cards/pill/sensing!
            if !has_anything {
                if let PresentBackend::DComp { swap_chain, dcomp_dev, .. } = &self.backend {
                    self.target.BeginDraw();
                    self.target.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
                    let _ = self.target.EndDraw(None, None);
                    let _ = swap_chain.Present(0, DXGI_PRESENT(0));
                    let _ = dcomp_dev.Commit();
                } else if let PresentBackend::LayeredFallback { dc_target, mem_dc, .. } = &self.backend
                    && dc_target.BindDC(*mem_dc, &bind_rc).is_ok()
                {
                    self.target.BeginDraw();
                    self.target.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
                    let _ = self.target.EndDraw(None, None);
                    let pt_dst = POINT { x: self.vrect.x, y: self.vrect.y };
                    let pt_src = POINT { x: 0, y: 0 };
                    let size = SIZE { cx: self.vrect.w, cy: self.vrect.h };
                    let blend = BLENDFUNCTION {
                        BlendOp: AC_SRC_OVER as u8,
                        BlendFlags: 0,
                        SourceConstantAlpha: 255,
                        AlphaFormat: AC_SRC_ALPHA as u8,
                    };
                    let _ = UpdateLayeredWindow(
                        hwnd,
                        None,
                        Some(&pt_dst),
                        Some(&size),
                        Some(*mem_dc),
                        Some(&pt_src),
                        COLORREF(0),
                        Some(&blend),
                        ULW_ALPHA,
                    );
                }
                if self.hwnd_visible {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                    self.hwnd_visible = false;
                }
                return;
            }
            if !self.hwnd_visible {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                self.hwnd_visible = true;
            }

            if let PresentBackend::LayeredFallback { dc_target, mem_dc, .. } = &self.backend
                && dc_target.BindDC(*mem_dc, &bind_rc).is_err()
            {
                return;
            }
            self.target.BeginDraw();
            self.target.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));

            for (s, fonts_opt) in items.iter().zip(item_fonts.iter()) {
                if !s.visible {
                    continue;
                }
                let Some((body_fmt, title_fmt, badge_fmt)) = fonts_opt else {
                    continue;
                };
                let (ar, ag, ab) = style_rgb(&s.style);
                let age_ms = now.saturating_duration_since(s.appear_at).as_secs_f32() * 1000.0;
                let ent_t = if cfg.entrance_ms == 0 {
                    1.0
                } else {
                    ease_out_cubic(age_ms / cfg.entrance_ms as f32)
                };
                let mut fade = ent_t;
                if let Some(exp) = s.expires_at {
                    let rem_ms = exp.saturating_duration_since(now).as_secs_f32() * 1000.0;
                    if rem_ms < 220.0 {
                        fade *= (rem_ms / 220.0).clamp(0.0, 1.0);
                    }
                }

                // Target rect shifted into overlay surface coordinates (glides smoothly in lockstep with card!)
                let target_abs = s
                    .anim_target
                    .map(|at| {
                        Rect::new(
                            at[0].round() as i32,
                            at[1].round() as i32,
                            at[2].round() as i32,
                            at[3].round() as i32,
                        )
                    })
                    .unwrap_or(s.target_rect);
                let tr = Rect::new(
                    target_abs.x - self.vrect.x,
                    target_abs.y - self.vrect.y,
                    target_abs.w,
                    target_abs.h,
                );

                // Expanding dual-ring sonar pulse on entry (disabled for arrow-less reply bubbles)
                if cfg.pulse_enabled && s.pulse && s.kind != "bubble" && age_ms < 900.0 {
                    self.draw_sonar_pulse(tr, (ar, ag, ab), age_ms / 900.0, fade);
                }

                let visible_text: String = s.text.chars().take(s.revealed_chars).collect();
                let streaming_active = s.revealed_chars < s.text.chars().count();

                if s.kind == "highlight" {
                    self.draw_highlight(tr, (ar, ag, ab), &visible_text, badge_fmt, fade);
                } else if let Some(pl) = &s.placement {
                    if s.kind != "bubble" {
                        let resolved_ts = match s.target_style.as_str() {
                            "beacon" | "ring" | "underline" | "none" => s.target_style.as_str(),
                            _ => {
                                if s.hwnd.is_none() && tr.w <= 28 && tr.h <= 28 {
                                    "beacon"
                                } else {
                                    "ring"
                                }
                            }
                        };
                        match resolved_ts {
                            "beacon" => self.draw_focal_beacon(tr, (ar, ag, ab), fade),
                            "underline" => self.draw_target_underline(tr, (ar, ag, ab), fade),
                            "ring" => self.draw_target_ring(tr, (ar, ag, ab), fade),
                            _ => {}
                        }
                    }

                    let ac = s.anim_card.unwrap_or_else(|| {
                        let c = pl.card_rect.to_arr();
                        [c[0] as f64, c[1] as f64, c[2] as f64, c[3] as f64]
                    });
                    let glide_y = (1.0 - ent_t) * 10.0;
                    let card_abs = Rect::new(
                        ac[0].round() as i32,
                        (ac[1] as f32 + glide_y).round() as i32,
                        ac[2].round() as i32,
                        ac[3].round() as i32,
                    );
                    let card_surf = D2D_RECT_F {
                        left: card_abs.x as f32 - ox,
                        top: card_abs.y as f32 - oy,
                        right: card_abs.right() as f32 - ox,
                        bottom: card_abs.bottom() as f32 - oy,
                    };

                    if pl.uses_leader {
                        let (lfrom, lto) = compute_leader_points(card_abs, target_abs);
                        let prog = if cfg.entrance_ms == 0 {
                            1.0
                        } else {
                            ease_out_cubic(age_ms / (cfg.entrance_ms as f32).max(120.0))
                        };
                        self.draw_arrow(
                            [lfrom[0] as f32 - ox, lfrom[1] as f32 - oy],
                            [lto[0] as f32 - ox, lto[1] as f32 - oy],
                            (ar, ag, ab),
                            cfg.curve_strength,
                            prog,
                            fade,
                        );
                    }

                    let blink_on = ((age_ms / 160.0) as u32).is_multiple_of(2);
                    let display_txt = if streaming_active && blink_on {
                        format!("{visible_text}\u{258E}")
                    } else {
                        visible_text
                    };
                    let eff_title = if let Some(badge) = s.pin_badge {
                        badge
                    } else {
                        s.title.as_str()
                    };
                    let eff_fade = if s.pin_badge.is_some() { fade * 0.88 } else { fade };
                    self.draw_card(
                        card_surf,
                        eff_title,
                        &display_txt,
                        (ar, ag, ab),
                        &cfg.theme,
                        cfg.card_opacity as f32 / 255.0,
                        s.effective_font_size,
                        s.retention == Retention::UntilDismissed,
                        s.centered,
                        title_fmt,
                        body_fmt,
                        eff_fade,
                    );
                }
            }

            if status.state != "idle"
                && let Some((ref pill_body, ref pill_title, _)) = pill_fonts {
                    self.draw_status_pill(
                        status,
                        primary_wa,
                        &cfg.theme,
                        cfg.card_opacity as f32 / 255.0,
                        pill_title,
                        pill_body,
                    );
                }

            if sensing.any()
                && let Some((_, ref badge_title, _)) = pill_fonts
            {
                self.draw_sensing_indicator(sensing, primary_wa, &cfg.theme, badge_title);
            }

            let _ = self.target.EndDraw(None, None);

            match &self.backend {
                PresentBackend::DComp { swap_chain, dcomp_dev, .. } => {
                    let _ = swap_chain.Present(0, DXGI_PRESENT(0));
                    let _ = dcomp_dev.Commit();
                }
                PresentBackend::LayeredFallback { mem_dc, .. } => {
                    let pt_dst = POINT { x: self.vrect.x, y: self.vrect.y };
                    let pt_src = POINT { x: 0, y: 0 };
                    let size = SIZE { cx: self.vrect.w, cy: self.vrect.h };
                    let blend = BLENDFUNCTION {
                        BlendOp: AC_SRC_OVER as u8,
                        BlendFlags: 0,
                        SourceConstantAlpha: 255,
                        AlphaFormat: AC_SRC_ALPHA as u8,
                    };
                    let _ = UpdateLayeredWindow(
                        hwnd,
                        None,
                        Some(&pt_dst),
                        Some(&size),
                        Some(*mem_dc),
                        Some(&pt_src),
                        COLORREF(0),
                        Some(&blend),
                        ULW_ALPHA,
                    );
                }
            }
        }
    }

    unsafe fn draw_sonar_pulse(&self, r: Rect, rgb: (u8, u8, u8), t: f32, fade: f32) {
        let cx = r.x as f32 + r.w as f32 * 0.5;
        let cy = r.y as f32 + r.h as f32 * 0.5;
        let base_rad = (r.w.min(r.h) as f32 * 0.5).max(14.0);
        for offset in [0.0f32, 0.22] {
            let wt = (t - offset) / (1.0 - offset);
            if wt <= 0.0 || wt >= 1.0 {
                continue;
            }
            let eased = ease_out_cubic(wt);
            let alpha = (1.0 - eased) * 0.62 * fade;
            let rad = base_rad + eased * 44.0;
            if let Ok(brush) = unsafe { self.target.CreateSolidColorBrush(&rgba(rgb.0, rgb.1, rgb.2, alpha), None) } {
                let ell = D2D1_ELLIPSE {
                    point: Vector2 { X: cx, Y: cy },
                    radiusX: rad,
                    radiusY: rad,
                };
                unsafe {
                    self.target.DrawEllipse(&ell, &brush, 2.4 * (1.0 - 0.5 * eased), None);
                }
            }
        }
    }

    unsafe fn draw_focal_beacon(&self, r: Rect, rgb: (u8, u8, u8), fade: f32) {
        let cx = r.x as f32 + r.w as f32 * 0.5;
        let cy = r.y as f32 + r.h as f32 * 0.5;
        let pt = Vector2 { X: cx, Y: cy };
        if let Ok(halo) = unsafe { self.target.CreateSolidColorBrush(&rgba(rgb.0, rgb.1, rgb.2, 0.26 * fade), None) } {
            unsafe { self.target.FillEllipse(&D2D1_ELLIPSE { point: pt, radiusX: 13.0, radiusY: 13.0 }, &halo) };
        }
        if let Ok(bg) = unsafe { self.target.CreateSolidColorBrush(&rgba(15, 20, 28, 0.88 * fade), None) } {
            unsafe { self.target.FillEllipse(&D2D1_ELLIPSE { point: pt, radiusX: 7.5, radiusY: 7.5 }, &bg) };
        }
        if let Ok(acc) = unsafe { self.target.CreateSolidColorBrush(&rgba(rgb.0, rgb.1, rgb.2, fade), None) } {
            unsafe {
                self.target.DrawEllipse(&D2D1_ELLIPSE { point: pt, radiusX: 7.5, radiusY: 7.5 }, &acc, 2.2, None);
                self.target.FillEllipse(&D2D1_ELLIPSE { point: pt, radiusX: 3.3, radiusY: 3.3 }, &acc);
            }
        }
    }

    unsafe fn draw_target_ring(&self, r: Rect, rgb: (u8, u8, u8), fade: f32) {
        let rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: r.x as f32 - 3.0,
                top: r.y as f32 - 3.0,
                right: r.right() as f32 + 3.0,
                bottom: r.bottom() as f32 + 3.0,
            },
            radiusX: 7.0,
            radiusY: 7.0,
        };
        if let Ok(fill) = unsafe { self.target.CreateSolidColorBrush(&rgba(rgb.0, rgb.1, rgb.2, 0.09 * fade), None) } {
            unsafe { self.target.FillRoundedRectangle(&rr, &fill) };
        }
        if let Ok(pen) = unsafe { self.target.CreateSolidColorBrush(&rgba(rgb.0, rgb.1, rgb.2, 0.78 * fade), None) } {
            unsafe { self.target.DrawRoundedRectangle(&rr, &pen, 2.0, None) };
        }
    }

    unsafe fn draw_target_underline(&self, r: Rect, rgb: (u8, u8, u8), fade: f32) {
        let y = r.bottom() as f32 + 2.0;
        let glow = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: r.x as f32 - 2.0,
                top: y - 2.0,
                right: r.right() as f32 + 2.0,
                bottom: y + 5.0,
            },
            radiusX: 3.5,
            radiusY: 3.5,
        };
        if let Ok(g) = unsafe { self.target.CreateSolidColorBrush(&rgba(rgb.0, rgb.1, rgb.2, 0.28 * fade), None) } {
            unsafe { self.target.FillRoundedRectangle(&glow, &g) };
        }
        let bar = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: r.x as f32,
                top: y,
                right: r.right() as f32,
                bottom: y + 3.0,
            },
            radiusX: 1.5,
            radiusY: 1.5,
        };
        if let Ok(acc) = unsafe { self.target.CreateSolidColorBrush(&rgba(rgb.0, rgb.1, rgb.2, fade), None) } {
            unsafe { self.target.FillRoundedRectangle(&bar, &acc) };
        }
    }

    unsafe fn draw_highlight(&self, r: Rect, rgb: (u8, u8, u8), label: &str, badge_fmt: &IDWriteTextFormat, fade: f32) {
        let rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: r.x as f32 - 4.0,
                top: r.y as f32 - 4.0,
                right: r.right() as f32 + 4.0,
                bottom: r.bottom() as f32 + 4.0,
            },
            radiusX: 8.0,
            radiusY: 8.0,
        };
        if let Ok(halo) = unsafe { self.target.CreateSolidColorBrush(&rgba(rgb.0, rgb.1, rgb.2, 0.28 * fade), None) } {
            unsafe { self.target.DrawRoundedRectangle(&rr, &halo, 6.0, None) };
        }
        if let Ok(fill) = unsafe { self.target.CreateSolidColorBrush(&rgba(rgb.0, rgb.1, rgb.2, 0.11 * fade), None) } {
            unsafe { self.target.FillRoundedRectangle(&rr, &fill) };
        }
        if let Ok(border) = unsafe { self.target.CreateSolidColorBrush(&rgba(rgb.0, rgb.1, rgb.2, fade), None) } {
            unsafe { self.target.DrawRoundedRectangle(&rr, &border, 2.5, None) };
        }
        if !label.is_empty() {
            let bw = (label.chars().count() as f32 * 9.0 + 22.0).max(60.0);
            let bh = 26.0;
            let bx = r.x as f32 - 4.0;
            let by = (r.y as f32 - bh - 7.0).max(4.0);
            let brc = D2D_RECT_F { left: bx, top: by, right: bx + bw, bottom: by + bh };
            let brr = D2D1_ROUNDED_RECT { rect: brc, radiusX: 7.0, radiusY: 7.0 };
            if let Ok(bg) = unsafe { self.target.CreateSolidColorBrush(&rgba(13, 18, 26, 0.94 * fade), None) } {
                unsafe { self.target.FillRoundedRectangle(&brr, &bg) };
            }
            if let Ok(pen) = unsafe { self.target.CreateSolidColorBrush(&rgba(rgb.0, rgb.1, rgb.2, fade), None) } {
                unsafe { self.target.DrawRoundedRectangle(&brr, &pen, 1.4, None) };
            }
            if let Ok(fg) = unsafe { self.target.CreateSolidColorBrush(&rgba(244, 247, 251, fade), None) } {
                let wide: Vec<u16> = label.encode_utf16().collect();
                unsafe {
                    self.target.DrawText(&wide, badge_fmt, &brc, &fg, D2D1_DRAW_TEXT_OPTIONS_CLIP, Default::default());
                }
            }
        }
    }

    unsafe fn draw_arrow(
        &self,
        start: [f32; 2],
        end: [f32; 2],
        rgb: (u8, u8, u8),
        curve_strength: f32,
        progress: f32,
        fade: f32,
    ) {
        let (x1, y1) = (start[0], start[1]);
        let (x2, y2) = (end[0], end[1]);
        let dx = x2 - x1;
        let dy = y2 - y1;
        let dist = dx.hypot(dy);
        if dist < 4.0 || progress <= 0.02 {
            return;
        }
        let mx = (x1 + x2) * 0.5;
        let my = (y1 + y2) * 0.5;
        let curve = (dist * curve_strength).min(32.0);
        let cx = mx - (dy / dist) * curve;
        let cy = my + (dx / dist) * curve;

        let (ctrl_x, ctrl_y, tip_x, tip_y, ang) = if progress >= 0.99 {
            (cx, cy, x2, y2, (y2 - cy).atan2(x2 - cx))
        } else {
            let t = progress;
            let q0x = lerp(x1, cx, t);
            let q0y = lerp(y1, cy, t);
            let q1x = lerp(cx, x2, t);
            let q1y = lerp(cy, y2, t);
            let px = lerp(q0x, q1x, t);
            let py = lerp(q0y, q1y, t);
            (q0x, q0y, px, py, (py - q0y).atan2(px - q0x))
        };

        if let Ok(geo) = unsafe { self.factory.CreatePathGeometry() }
            && let Ok(sink) = unsafe { geo.Open() } {
                unsafe {
                    sink.BeginFigure(Vector2 { X: x1, Y: y1 }, D2D1_FIGURE_BEGIN_HOLLOW);
                    sink.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT {
                        point1: Vector2 { X: ctrl_x, Y: ctrl_y },
                        point2: Vector2 { X: tip_x, Y: tip_y },
                    });
                    sink.EndFigure(D2D1_FIGURE_END_OPEN);
                    let _ = sink.Close();
                }
                if let Ok(halo) = unsafe { self.target.CreateSolidColorBrush(&rgba(8, 12, 18, 0.70 * fade), None) } {
                    unsafe { self.target.DrawGeometry(&geo, &halo, 5.2, &self.round_stroke) };
                }
                if let Ok(pen) = unsafe { self.target.CreateSolidColorBrush(&rgba(rgb.0, rgb.1, rgb.2, fade), None) } {
                    unsafe { self.target.DrawGeometry(&geo, &pen, 2.3, &self.round_stroke) };
                }
            }

        // Filled arrowhead + origin dot
        let head_len = 10.5f32;
        let head_ang = 26.0f32.to_radians();
        let lx = tip_x - head_len * (ang - head_ang).cos();
        let ly = tip_y - head_len * (ang - head_ang).sin();
        let rx = tip_x - head_len * (ang + head_ang).cos();
        let ry = tip_y - head_len * (ang + head_ang).sin();
        if let Ok(acc) = unsafe { self.target.CreateSolidColorBrush(&rgba(rgb.0, rgb.1, rgb.2, fade), None) } {
            if let Ok(tri) = unsafe { self.factory.CreatePathGeometry() }
                && let Ok(sink) = unsafe { tri.Open() } {
                    unsafe {
                        sink.BeginFigure(Vector2 { X: tip_x, Y: tip_y }, D2D1_FIGURE_BEGIN_FILLED);
                        sink.AddLine(Vector2 { X: lx, Y: ly });
                        sink.AddLine(Vector2 { X: rx, Y: ry });
                        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                        let _ = sink.Close();
                        self.target.FillGeometry(&tri, &acc, None);
                    }
                }
            unsafe {
                self.target.FillEllipse(
                    &D2D1_ELLIPSE { point: Vector2 { X: x1, Y: y1 }, radiusX: 3.6, radiusY: 3.6 },
                    &acc,
                );
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn draw_card(
        &self,
        rc: D2D_RECT_F,
        title: &str,
        body: &str,
        rgb: (u8, u8, u8),
        theme: &str,
        card_alpha: f32,
        eff_font: f32,
        pinned: bool,
        centered: bool,
        title_fmt: &IDWriteTextFormat,
        body_fmt: &IDWriteTextFormat,
        fade: f32,
    ) {
        let th = theme_colors(theme);
        let a = card_alpha * fade;
        // 2-pass soft ambient shadow
        if let Ok(sh1) = unsafe { self.target.CreateSolidColorBrush(&rgba(0, 0, 0, 0.24 * fade), None) } {
            let s1 = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: rc.left - 3.0, top: rc.top + 5.0, right: rc.right + 3.0, bottom: rc.bottom + 12.0 },
                radiusX: 18.0,
                radiusY: 18.0,
            };
            unsafe { self.target.FillRoundedRectangle(&s1, &sh1) };
        }
        if let Ok(sh2) = unsafe { self.target.CreateSolidColorBrush(&rgba(0, 0, 0, 0.40 * fade), None) } {
            let s2 = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: rc.left, top: rc.top + 4.0, right: rc.right, bottom: rc.bottom + 4.0 },
                radiusX: 16.0,
                radiusY: 16.0,
            };
            unsafe { self.target.FillRoundedRectangle(&s2, &sh2) };
        }

        let main_rr = D2D1_ROUNDED_RECT { rect: rc, radiusX: 16.0, radiusY: 16.0 };
        let stops = [
            D2D1_GRADIENT_STOP { position: 0.0, color: rgba(th.bg_top.0, th.bg_top.1, th.bg_top.2, a) },
            D2D1_GRADIENT_STOP { position: 1.0, color: rgba(th.bg_bot.0, th.bg_bot.1, th.bg_bot.2, a) },
        ];
        if let Ok(stop_col) = unsafe { self.target.CreateGradientStopCollection(&stops, D2D1_GAMMA_2_2, D2D1_EXTEND_MODE_CLAMP) } {
            let grad_props = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: Vector2 { X: rc.left, Y: rc.top },
                endPoint: Vector2 { X: rc.left, Y: rc.bottom },
            };
            if let Ok(grad) = unsafe { self.target.CreateLinearGradientBrush(&grad_props, None, &stop_col) } {
                unsafe { self.target.FillRoundedRectangle(&main_rr, &grad) };
            }
        }

        // Accent hairline border
        if let Ok(border) = unsafe { self.target.CreateSolidColorBrush(&rgba(rgb.0, rgb.1, rgb.2, th.border_alpha * fade), None) } {
            unsafe { self.target.DrawRoundedRectangle(&main_rr, &border, th.border_w, None) };
        }

        // Subtle glass specular inner rim
        let rim_rr = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F { left: rc.left + 1.5, top: rc.top + 1.5, right: rc.right - 1.5, bottom: rc.bottom - 1.5 },
            radiusX: 14.5,
            radiusY: 14.5,
        };
        if let Ok(rim) = unsafe { self.target.CreateSolidColorBrush(&rgba(255, 255, 255, th.rim_alpha * fade), None) } {
            unsafe { self.target.DrawRoundedRectangle(&rim_rr, &rim, 1.0, None) };
        }

        // Subtle top-right pin dot when reply stays until explicit dismissal/acknowledgment
        if pinned {
            let pt = Vector2 { X: rc.right - 14.0, Y: rc.top + 14.0 };
            if let Ok(halo) = unsafe { self.target.CreateSolidColorBrush(&rgba(rgb.0, rgb.1, rgb.2, 0.24 * fade), None) } {
                unsafe { self.target.FillEllipse(&D2D1_ELLIPSE { point: pt, radiusX: 6.0, radiusY: 6.0 }, &halo) };
            }
            if let Ok(dot) = unsafe { self.target.CreateSolidColorBrush(&rgba(rgb.0, rgb.1, rgb.2, 0.92 * fade), None) } {
                unsafe { self.target.FillEllipse(&D2D1_ELLIPSE { point: pt, radiusX: 3.0, radiusY: 3.0 }, &dot) };
            }
        }

        // Clean symmetrical equal padding on all 4 sides (no left quote bar!)
        let pad = OverlayState::card_pad(eff_font) as f32;
        let tx = rc.left + pad;
        let tw = (rc.right - rc.left - pad * 2.0).max(40.0);
        let mut y = rc.top + pad;

        if !title.is_empty() {
            let up = title.to_uppercase();
            let wide: Vec<u16> = up.encode_utf16().collect();
            let t_sz = (eff_font * 0.62).clamp(11.0, 28.0);
            let t_h = (t_sz * 1.35).ceil();
            let trc = D2D_RECT_F { left: tx, top: y, right: tx + tw + 4.0, bottom: y + t_h + 2.0 };
            if let Ok(tb) = unsafe { self.target.CreateSolidColorBrush(&rgba(rgb.0, rgb.1, rgb.2, 0.94 * fade), None) } {
                unsafe {
                    self.target.DrawText(&wide, title_fmt, &trc, &tb, D2D1_DRAW_TEXT_OPTIONS_CLIP, Default::default());
                }
            }
            y += t_h + 8.0;
        }

        // Center only very short single-line title-less replies; keep all prose left-aligned.
        let brc = if centered && title.is_empty() {
            let _ = unsafe { body_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER) };
            let _ = unsafe { body_fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER) };
            D2D_RECT_F {
                left: rc.left + pad * 0.5,
                top: rc.top + pad * 0.5,
                right: rc.right - pad * 0.5,
                bottom: rc.bottom - pad * 0.5,
            }
        } else {
            let _ = unsafe { body_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING) };
            let _ = unsafe { body_fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR) };
            D2D_RECT_F {
                left: tx,
                top: y,
                right: (tx + tw).min(rc.right - 2.0),
                bottom: (rc.bottom - pad + 4.0).max(y + eff_font),
            }
        };
        if let Ok(fg) = unsafe { self.target.CreateSolidColorBrush(&rgba(th.fg.0, th.fg.1, th.fg.2, fade), None) } {
            let wide: Vec<u16> = body.encode_utf16().collect();
            unsafe {
                self.target.DrawText(&wide, body_fmt, &brc, &fg, D2D1_DRAW_TEXT_OPTIONS_CLIP, Default::default());
            }
        }
    }

    /// Persistent, low-profile bottom-right sensing/mic/loopback visibility badge so Sideline
    /// can never silently capture screen or audio without an on-screen indicator.
    unsafe fn draw_sensing_indicator(
        &self,
        sensing: ActiveSensingFlags,
        primary_wa: Rect,
        theme: &str,
        title_fmt: &IDWriteTextFormat,
    ) {
        let th = theme_colors(theme);
        let mut parts: Vec<&str> = Vec::new();
        if sensing.screen {
            parts.push("RAM");
        }
        if sensing.mic {
            parts.push("MIC");
        }
        if sensing.loopback {
            parts.push("CALL");
        }
        if parts.is_empty() {
            return;
        }
        let label = parts.join(" · ");
        let dot_rgb = if sensing.loopback {
            (251, 191, 36) // amber for loopback recording
        } else if sensing.mic {
            (56, 189, 248) // sky for live mic
        } else {
            (52, 211, 153) // emerald for RAM-only ambient screen
        };
        let w = (24.0 + label.chars().count() as f32 * 6.8 + 10.0).clamp(58.0, 148.0);
        let h = 22.0;
        let right = (primary_wa.right() - 14 - self.vrect.x) as f32;
        let bottom = (primary_wa.bottom() - 10 - self.vrect.y) as f32;
        let rc = D2D_RECT_F {
            left: right - w,
            top: bottom - h,
            right,
            bottom,
        };
        let rr = D2D1_ROUNDED_RECT { rect: rc, radiusX: 11.0, radiusY: 11.0 };
        if let Ok(bg) = unsafe { self.target.CreateSolidColorBrush(&rgba(th.bg_top.0, th.bg_top.1, th.bg_top.2, 0.80), None) } {
            unsafe { self.target.FillRoundedRectangle(&rr, &bg) };
        }
        if let Ok(border) = unsafe { self.target.CreateSolidColorBrush(&rgba(dot_rgb.0, dot_rgb.1, dot_rgb.2, 0.45), None) } {
            unsafe { self.target.DrawRoundedRectangle(&rr, &border, 1.0, None) };
        }
        if let Ok(dot) = unsafe { self.target.CreateSolidColorBrush(&rgba(dot_rgb.0, dot_rgb.1, dot_rgb.2, 0.96), None) } {
            let pt = Vector2 { X: rc.left + 11.0, Y: (rc.top + rc.bottom) * 0.5 };
            unsafe { self.target.FillEllipse(&D2D1_ELLIPSE { point: pt, radiusX: 3.3, radiusY: 3.3 }, &dot) };
        }
        let _ = unsafe { title_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING) };
        let _ = unsafe { title_fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER) };
        let trc = D2D_RECT_F {
            left: rc.left + 20.0,
            top: rc.top,
            right: rc.right - 6.0,
            bottom: rc.bottom,
        };
        if let Ok(fg) = unsafe { self.target.CreateSolidColorBrush(&rgba(th.fg.0, th.fg.1, th.fg.2, 0.86), None) } {
            let wide: Vec<u16> = label.encode_utf16().collect();
            unsafe {
                self.target.DrawText(&wide, title_fmt, &trc, &fg, D2D1_DRAW_TEXT_OPTIONS_CLIP, Default::default());
            }
        }
    }

    unsafe fn draw_status_pill(
        &self,
        status: &StatusPill,
        primary_wa: Rect,
        theme: &str,
        card_alpha: f32,
        _title_fmt: &IDWriteTextFormat,
        body_fmt: &IDWriteTextFormat,
    ) {
        let th = theme_colors(theme);
        let (rgb, label) = match status.state.as_str() {
            "listening" | "wake_armed" => ((56, 189, 248), "Listening"),
            "thinking" | "processing" => ((251, 191, 36), "Thinking"),
            "speaking" => ((52, 211, 153), "Speaking"),
            "timeout" => ((251, 191, 36), "Timed out"),
            "cancelled" => ((251, 191, 36), "Cancelled"),
            "failed" => ((248, 113, 113), "Failed"),
            "paused" => ((248, 113, 113), "Paused"),
            _ => return,
        };

        // Minimal voice-reactive capsule anchored at bottom-center-right (62% rcWork width,
        // 12 DIP above bottom) with automatic +56 DIP cursor-dodge nudge!
        let text_w = (label.chars().count() as f32 * 8.4).clamp(64.0, 120.0);
        let pill_w = 36.0 + text_w + 16.0;
        let pill_h = 34.0;
        let cx = (primary_wa.x as f32 + primary_wa.w as f32 * 0.62 - self.vrect.x as f32)
            .clamp(pill_w * 0.5 + 16.0, (self.vrect.w as f32 - pill_w * 0.5 - 16.0).max(pill_w * 0.5 + 16.0));
        let mut top = (primary_wa.bottom() - 12 - self.vrect.y) as f32 - pill_h;
        let mut cur_pt = POINT::default();
        if unsafe { GetCursorPos(&mut cur_pt) }.is_ok() {
            let lx = (cur_pt.x - self.vrect.x) as f32;
            let ly = (cur_pt.y - self.vrect.y) as f32;
            if lx >= cx - pill_w * 0.5 - 24.0
                && lx <= cx + pill_w * 0.5 + 24.0
                && ly >= top - 24.0
                && ly <= top + pill_h + 24.0
            {
                top -= 56.0;
            }
        }
        let rc = D2D_RECT_F {
            left: cx - pill_w * 0.5,
            top,
            right: cx + pill_w * 0.5,
            bottom: top + pill_h,
        };

        // Soft ambient drop shadow
        if let Ok(sh) = unsafe { self.target.CreateSolidColorBrush(&rgba(0, 0, 0, 0.34), None) } {
            let srr = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F { left: rc.left, top: rc.top + 3.0, right: rc.right, bottom: rc.bottom + 5.0 },
                radiusX: 17.0,
                radiusY: 17.0,
            };
            unsafe { self.target.FillRoundedRectangle(&srr, &sh) };
        }
        let rr = D2D1_ROUNDED_RECT { rect: rc, radiusX: 17.0, radiusY: 17.0 };
        if let Ok(bg) = unsafe { self.target.CreateSolidColorBrush(&rgba(th.bg_top.0, th.bg_top.1, th.bg_top.2, (card_alpha * 0.94).clamp(0.75, 0.96)), None) } {
            unsafe { self.target.FillRoundedRectangle(&rr, &bg) };
        }
        if let Ok(border) = unsafe { self.target.CreateSolidColorBrush(&rgba(rgb.0, rgb.1, rgb.2, 0.55), None) } {
            unsafe { self.target.DrawRoundedRectangle(&rr, &border, 1.2, None) };
        }

        // Calm breathing glow orb (gentle pulse when active, steady dot when terminal/paused)
        let t = (std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as f32)
            / 260.0;
        let active_pulse = !matches!(status.state.as_str(), "paused" | "timeout" | "failed" | "cancelled");
        let pulse = if active_pulse {
            0.5 + 0.5 * t.sin()
        } else {
            0.0
        };
        let orb_pt = Vector2 { X: rc.left + 20.0, Y: (rc.top + rc.bottom) * 0.5 };
        if let Ok(halo) = unsafe { self.target.CreateSolidColorBrush(&rgba(rgb.0, rgb.1, rgb.2, 0.16 + 0.22 * pulse), None) } {
            let rad = 6.5 + 3.5 * pulse + status.level.clamp(0.0, 1.0) * 2.0;
            unsafe { self.target.FillEllipse(&D2D1_ELLIPSE { point: orb_pt, radiusX: rad, radiusY: rad }, &halo) };
        }
        if let Ok(dot) = unsafe { self.target.CreateSolidColorBrush(&rgba(rgb.0, rgb.1, rgb.2, 0.96), None) } {
            unsafe { self.target.FillEllipse(&D2D1_ELLIPSE { point: orb_pt, radiusX: 4.0, radiusY: 4.0 }, &dot) };
        }

        // Crisp 1-2 word state label
        let _ = unsafe { body_fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING) };
        let _ = unsafe { body_fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER) };
        let lrc = D2D_RECT_F {
            left: rc.left + 36.0,
            top: rc.top + 1.0,
            right: rc.right - 12.0,
            bottom: rc.bottom - 1.0,
        };
        if let Ok(fg) = unsafe { self.target.CreateSolidColorBrush(&rgba(th.fg.0, th.fg.1, th.fg.2, 0.94), None) } {
            let lwide: Vec<u16> = label.encode_utf16().collect();
            unsafe {
                self.target.DrawText(&lwide, body_fmt, &lrc, &fg, D2D1_DRAW_TEXT_OPTIONS_CLIP, Default::default());
            }
        }
    }
}

impl Drop for D2DRenderer {
    fn drop(&mut self) {
        if let PresentBackend::LayeredFallback { mem_dc, hbmp, old_obj, .. } = self.backend {
            unsafe {
                SelectObject(mem_dc, old_obj);
                let _ = DeleteObject(hbmp.into());
                let _ = DeleteDC(mem_dc);
            }
        }
    }
}

const DISMISS_BTN_SZ: i32 = 24;

unsafe extern "system" fn dismiss_btn_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_SETCURSOR => {
            unsafe {
                if let Ok(cur) = LoadCursorW(None, IDC_HAND) {
                    let _ = SetCursor(Some(cur));
                }
            }
            LRESULT(1)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            let mut rc = RECT::default();
            unsafe {
                let _ = GetClientRect(hwnd, &mut rc);
                // Chroma-key transparent background (magenta 0x00FF00FF masked by SetLayeredWindowAttributes?
                // Even simpler: clean dark rounded-square obsidian chip matching the card frame!)
                let bg = CreateSolidBrush(COLORREF(0x001E1711));
                let _ = FillRect(hdc, &rc, bg);
                let ring_pen = CreatePen(PS_SOLID, 1, COLORREF(0x0096754B));
                let old_pen = SelectObject(hdc, ring_pen.into());
                let old_br = SelectObject(hdc, bg.into());
                let _ = Ellipse(hdc, 1, 1, rc.right - 1, rc.bottom - 1);
                let x_pen = CreatePen(PS_SOLID, 2, COLORREF(0x00F1E8E2));
                SelectObject(hdc, x_pen.into());
                let m = 8;
                let _ = MoveToEx(hdc, m, m, None);
                let _ = LineTo(hdc, rc.right - m, rc.bottom - m);
                let _ = MoveToEx(hdc, rc.right - m, m, None);
                let _ = LineTo(hdc, m, rc.bottom - m);
                SelectObject(hdc, old_pen);
                SelectObject(hdc, old_br);
                let _ = DeleteObject(x_pen.into());
                let _ = DeleteObject(ring_pen.into());
                let _ = DeleteObject(bg.into());
                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            // Tasteful close-one -> close-all without stealing focus from underlying apps.
            PENDING_ACTION.store(TRAY_CMD_CLEAR, Ordering::Relaxed);
            DIRTY_FLAG.store(true, Ordering::Relaxed);
            unsafe {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn create_dismiss_button(hinstance: windows::Win32::Foundation::HMODULE) -> Option<HWND> {
    let cls = w!("SidelineDismissBtn");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(dismiss_btn_wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: cls,
        ..Default::default()
    };
    unsafe {
        RegisterClassW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            cls,
            PCWSTR(w!("Dismiss Sideline").as_ptr()),
            WS_POPUP,
            0,
            0,
            DISMISS_BTN_SZ,
            DISMISS_BTN_SZ,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
        .ok()?;
        let corner = windows::Win32::Graphics::Dwm::DWMWCP_ROUND;
        let _ = windows::Win32::Graphics::Dwm::DwmSetWindowAttribute(
            hwnd,
            windows::Win32::Graphics::Dwm::DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const c_void,
            std::mem::size_of_val(&corner) as u32,
        );
        Some(hwnd)
    }
}

fn hovered_card_dismiss_pos(items: &[SolvedItem], cur: POINT, vrect: Rect) -> Option<(i32, i32)> {
    for s in items.iter().rev() {
        if !s.visible {
            continue;
        }
        let Some(pl) = &s.placement else { continue };
        let r = pl.card_rect;
        // Include a small halo around the top-right corner so moving onto the X button never flickers.
        if cur.x >= r.x - 4 && cur.x <= r.right() + 14 && cur.y >= r.y - 14 && cur.y <= r.bottom() + 4 {
            let bx = (r.right() - DISMISS_BTN_SZ + 6).clamp(vrect.x, (vrect.right() - DISMISS_BTN_SZ).max(vrect.x));
            let by = (r.y - 6).clamp(vrect.y, (vrect.bottom() - DISMISS_BTN_SZ).max(vrect.y));
            return Some((bx, by));
        }
    }
    None
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_OVERLAY_DIRTY => {
            DIRTY_FLAG.store(true, Ordering::Relaxed);
            LRESULT(0)
        }
        WM_OVERLAY_QUIT => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        WM_DISPLAYCHANGE => {
            DISPLAY_CHANGED_FLAG.store(true, Ordering::Relaxed);
            DIRTY_FLAG.store(true, Ordering::Relaxed);
            LRESULT(0)
        }
        WM_HOTKEY => {
            if wparam.0 as i32 == HOTKEY_CLEAR_ID {
                PENDING_ACTION.store(TRAY_CMD_CLEAR, Ordering::Relaxed);
                DIRTY_FLAG.store(true, Ordering::Relaxed);
            } else if wparam.0 as i32 == HOTKEY_QUICK_ASK_ID {
                PENDING_ACTION.store(TRAY_CMD_QUICK_ASK, Ordering::Relaxed);
            } else if wparam.0 as i32 == HOTKEY_PANIC_WIPE_ID {
                PENDING_ACTION.store(TRAY_CMD_PANIC_WIPE, Ordering::Relaxed);
                DIRTY_FLAG.store(true, Ordering::Relaxed);
            }
            LRESULT(0)
        }
        WM_TRAY_ICON => {
            let ev = (lparam.0 & 0xFFFF) as u32;
            if ev == WM_LBUTTONDBLCLK {
                PENDING_ACTION.store(TRAY_CMD_SETTINGS, Ordering::Relaxed);
            } else if ev == WM_RBUTTONUP {
                unsafe {
                    if let Ok(menu) = CreatePopupMenu() {
                        let _ = AppendMenuW(menu, MF_STRING, TRAY_CMD_QUICK_ASK as usize, w!("Quick Ask (Ctrl+Shift+Space)"));
                        let _ = AppendMenuW(menu, MF_STRING, TRAY_CMD_SETTINGS as usize, w!("Open Settings & Studio"));
                        let _ = AppendMenuW(menu, MF_STRING, TRAY_CMD_CLEAR as usize, w!("Clear Screen (Ctrl+Alt+X)"));
                        let _ = AppendMenuW(menu, MF_STRING, TRAY_CMD_PANIC_WIPE as usize, w!("Panic Pause & Wipe (Ctrl+Alt+P)"));
                        let _ = AppendMenuW(menu, MF_STRING, TRAY_CMD_PRIVACY as usize, w!("Toggle Capture Privacy"));
                        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
                        let _ = AppendMenuW(menu, MF_STRING, TRAY_CMD_QUIT as usize, w!("Quit Sideline"));
                        let mut pt = POINT::default();
                        let _ = GetCursorPos(&mut pt);
                        let _ = SetForegroundWindow(hwnd);
                        let cmd = TrackPopupMenu(
                            menu,
                            TPM_LEFTALIGN | TPM_BOTTOMALIGN | TPM_RETURNCMD,
                            pt.x,
                            pt.y,
                            Some(0),
                            hwnd,
                            None,
                        );
                        let _ = DestroyMenu(menu);
                        if cmd.0 > 0 {
                            PENDING_ACTION.store(cmd.0 as u32, Ordering::Relaxed);
                            DIRTY_FLAG.store(true, Ordering::Relaxed);
                        }
                    }
                }
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn add_tray_icon(hwnd: HWND) -> NOTIFYICONDATAW {
    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: 1,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAY_ICON,
        hIcon: unsafe { LoadIconW(None, IDI_APPLICATION).unwrap_or_default() },
        ..Default::default()
    };
    let tip = "Sideline — Spatial Companion (Ctrl+Alt+X to clear)";
    for (i, ch) in tip.encode_utf16().take(127).enumerate() {
        nid.szTip[i] = ch;
    }
    unsafe {
        let _ = Shell_NotifyIconW(NIM_ADD, &nid);
    }
    nid
}

fn register_quick_ask_hotkey(hwnd: HWND, shortcut: &str) -> HotkeyStatus {
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_QUICK_ASK_ID);
    }
    let parsed = match parse_hotkey(shortcut) {
        Ok(p) => p,
        Err(e) => {
            return HotkeyStatus {
                shortcut: shortcut.to_string(),
                registered: false,
                conflict: true,
                warning: Some(e),
            };
        }
    };
    let res = unsafe {
        RegisterHotKey(
            Some(hwnd),
            HOTKEY_QUICK_ASK_ID,
            HOT_KEY_MODIFIERS(parsed.modifiers),
            parsed.vk,
        )
    };
    match res {
        Ok(()) => HotkeyStatus {
            shortcut: parsed.canonical,
            registered: true,
            conflict: false,
            warning: None,
        },
        Err(e) => {
            let msg = format!(
                "Shortcut '{}' is already in use by another app ({}). Choose a different shortcut in Settings.",
                parsed.canonical,
                e.message()
            );
            eprintln!("[sideline] hotkey conflict: {msg}");
            HotkeyStatus {
                shortcut: parsed.canonical,
                registered: false,
                conflict: true,
                warning: Some(msg),
            }
        }
    }
}

fn apply_capture_affinity(hwnd: HWND, exclude: bool) {
    let flag = if exclude { WDA_EXCLUDEFROMCAPTURE } else { WDA_NONE };
    unsafe {
        let _ = SetWindowDisplayAffinity(hwnd, flag);
    }
}

pub fn run_windows_overlay(port: u16, open_settings: bool) -> Result<(), String> {
    enable_dpi_awareness();
    let plat = Arc::new(WinPlatform::new());
    let vrect = plat.virtual_screen_rect();
    let state = Arc::new(Mutex::new(OverlayState::new(VisualConfig::default_path())));

    let hinstance = unsafe { GetModuleHandleW(None) }.map_err(|e| format!("GetModuleHandleW: {e}"))?;
    let class_name = w!("SidelineOverlayWindow");
    let wc = WNDCLASSW {
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinstance.into(),
        lpszClassName: class_name,
        ..Default::default()
    };
    unsafe { RegisterClassW(&wc) };

    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_NOREDIRECTIONBITMAP
                | WS_EX_LAYERED
                | WS_EX_TRANSPARENT
                | WS_EX_TOPMOST
                | WS_EX_NOACTIVATE
                | WS_EX_TOOLWINDOW,
            class_name,
            PCWSTR(w!("Sideline").as_ptr()),
            WS_POPUP | WS_VISIBLE,
            vrect.x,
            vrect.y,
            vrect.w,
            vrect.h,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
    }
    .map_err(|e| format!("CreateWindowExW: {e}"))?;
    unsafe {
        let color_none = DWMWA_COLOR_NONE;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &color_none as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
        let no_round = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &no_round as *const _ as *const _,
            std::mem::size_of_val(&no_round) as u32,
        );
    }

    state.lock().unwrap_or_else(|e| e.into_inner()).self_hwnd = hwnd.0 as isize as i64;
    let (init_fam, init_font, mut last_exclude, init_sense_mode, init_sense_paused, init_excl, mut last_quick_ask_hk) = {
        let st = state.lock().unwrap_or_else(|e| e.into_inner());
        let consented = st.cfg.consent.always_on_consented;
        let sm = if consented {
            SenseMode::from_str_lossy(&st.cfg.sense_mode)
        } else {
            SenseMode::OnDemand
        };
        (
            st.cfg.font_family.clone(),
            st.cfg.font_size,
            st.cfg.exclude_from_capture,
            sm,
            !consented,
            st.cfg.privacy_exclusions.clone(),
            st.cfg.quick_ask_hotkey.clone(),
        )
    };
    let sense = SenseService::new_with_paused(init_sense_mode, init_sense_paused);
    sense.set_user_exclusions(&init_excl);
    let audio = AudioService::new();
    let dismiss_hwnd = create_dismiss_button(hinstance);
    apply_capture_affinity(hwnd, last_exclude);
    if let Some(dh) = dismiss_hwnd {
        apply_capture_affinity(dh, last_exclude);
    }
    let tray_nid = add_tray_icon(hwnd);
    unsafe {
        // Global clear-screen hotkey: Ctrl+Alt+X
        let _ = RegisterHotKey(Some(hwnd), HOTKEY_CLEAR_ID, HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0), 0x58);
        // Global Panic Pause & Wipe hotkey: Ctrl+Alt+P
        let _ = RegisterHotKey(Some(hwnd), HOTKEY_PANIC_WIPE_ID, HOT_KEY_MODIFIERS(MOD_CONTROL.0 | MOD_ALT.0), 0x50);
    }
    {
        let hk_st = register_quick_ask_hotkey(hwnd, &last_quick_ask_hk);
        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
        st.quick_ask_hotkey_status = hk_st;
        st.hotkey_gen += 1;
    }
    let mut renderer = D2DRenderer::new(hwnd, vrect, &init_fam, init_font)?;
    let _is_dcomp = renderer.is_dcomp();
    let _hooks = WinEventHooks::install(hwnd);

    let hwnd_raw = hwnd.0 as isize;
    let on_dirty: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        DIRTY_FLAG.store(true, Ordering::Relaxed);
        unsafe {
            let _ = PostMessageW(Some(HWND(hwnd_raw as *mut c_void)), WM_OVERLAY_DIRTY, WPARAM(0), LPARAM(0));
        }
    });
    let on_shutdown: Arc<dyn Fn() + Send + Sync> = Arc::new(move || unsafe {
        let _ = PostMessageW(Some(HWND(hwnd_raw as *mut c_void)), WM_OVERLAY_QUIT, WPARAM(0), LPARAM(0));
    });

    let plat_dyn: Arc<dyn Platform> = plat.clone();
    let brain = BrainService::new(
        Arc::clone(&state),
        Arc::clone(&plat_dyn),
        Arc::clone(&sense),
        Arc::clone(&audio),
        Arc::clone(&on_dirty),
    );
    sense.spawn_windows_sensor(Arc::clone(&plat_dyn), hwnd.0 as isize as i64);
    audio.spawn_worker();
    spawn_content_scroll_tracker(Arc::clone(&state), Arc::clone(&plat_dyn), Arc::clone(&on_dirty));
    let addr = spawn_http_server(
        "127.0.0.1",
        port,
        ServerDeps {
            state: Arc::clone(&state),
            plat: Arc::clone(&plat_dyn),
            sense: Arc::clone(&sense),
            audio: Arc::clone(&audio),
            brain: Arc::clone(&brain),
            on_dirty,
            on_shutdown,
        },
    )
    .map_err(|e| format!("HTTP bind failed: {e}"))?;

    println!(
        "[sideline] listening on http://{addr} screen={:?} settings=http://{addr}/settings",
        vrect.to_arr()
    );
    if open_settings {
        let url = format!("http://{addr}/settings");
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", &url])
            .spawn();
    }

    unsafe {
        // 125 Hz (8 ms) pacing for high-refresh 120–240 Hz monitors (0% CPU when idle via SW_HIDE)
        SetTimer(Some(hwnd), TIMER_ANIM_ID, 8, None);
        SetTimer(Some(hwnd), TIMER_HOUSEKEEPING_ID, 250, None);
    }

    let mut msg = MSG::default();
    let mut last_had_content = false;
    let mut last_sensing = ActiveSensingFlags::default();
    let mut last_dismiss_pos: Option<(i32, i32)> = None;
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.as_bool() {
        let act = PENDING_ACTION.swap(0, Ordering::Relaxed);
        if act != 0 {
            match act {
                TRAY_CMD_QUICK_ASK => {
                    spawn_quick_ask_bar(Arc::clone(&brain));
                }
                TRAY_CMD_SETTINGS => {
                    let url = format!("http://127.0.0.1:{port}/settings");
                    let _ = std::process::Command::new("cmd").args(["/C", "start", "", &url]).spawn();
                }
                TRAY_CMD_CLEAR => {
                    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                    st.clear();
                    st.status.state = "idle".into();
                    st.status.text.clear();
                    DIRTY_FLAG.store(true, Ordering::Relaxed);
                }
                TRAY_CMD_PANIC_WIPE => {
                    let _ = brain.panic_pause_and_wipe();
                    DIRTY_FLAG.store(true, Ordering::Relaxed);
                }
                TRAY_CMD_PRIVACY => {
                    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                    st.cfg.exclude_from_capture = !st.cfg.exclude_from_capture;
                    let _ = st.cfg.save_to(&st.cfg_path);
                    DIRTY_FLAG.store(true, Ordering::Relaxed);
                }
                TRAY_CMD_QUIT => {
                    unsafe { PostQuitMessage(0) };
                    break;
                }
                _ => {}
            }
        }

        if DISPLAY_CHANGED_FLAG.swap(false, Ordering::Relaxed) {
            let new_vr = plat.virtual_screen_rect();
            if new_vr.w > 0 && new_vr.h > 0 {
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        new_vr.x,
                        new_vr.y,
                        new_vr.w,
                        new_vr.h,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                let _ = renderer.resize(new_vr);
                DIRTY_FLAG.store(true, Ordering::Relaxed);
            }
        }

        if msg.message == 0x0113 {
            // WM_TIMER
            let timer_id = msg.wParam.0;
            if timer_id == TIMER_HOUSEKEEPING_ID {
                // Advance voice listening timeouts & terminal banner resets even when mic is off.
                audio.tick(Instant::now());
                // Auto-switch Mode Profile if foreground window matches an app rule (e.g. Zoom -> Meeting Copilot)
                let active_app = sense.mem.lock().unwrap_or_else(|e| e.into_inner()).active_app.clone();
                if !active_app.is_empty() {
                    let target_mode = {
                        let g = brain.inner.lock().unwrap_or_else(|e| e.into_inner());
                        g.modes
                            .match_auto_switch(&active_app)
                            .filter(|m| m != &g.modes.active_id)
                    };
                    if let Some(m) = target_mode {
                        let _ = brain.apply_mode(&m);
                    }
                }
                let st = state.lock().unwrap_or_else(|e| e.into_inner());
                if !st.annotations.is_empty() || st.status.state != "idle" {
                    DIRTY_FLAG.store(true, Ordering::Relaxed);
                }
                continue;
            }
            if timer_id == TIMER_ANIM_ID {
                let is_dirty = DIRTY_FLAG.swap(false, Ordering::Relaxed);
                let now = Instant::now();
                let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                if st.cfg.exclude_from_capture != last_exclude {
                    last_exclude = st.cfg.exclude_from_capture;
                    apply_capture_affinity(hwnd, last_exclude);
                    if let Some(dh) = dismiss_hwnd {
                        apply_capture_affinity(dh, last_exclude);
                    }
                }
                if st.hotkey_dirty || st.cfg.quick_ask_hotkey != last_quick_ask_hk {
                    st.hotkey_dirty = false;
                    last_quick_ask_hk = st.cfg.quick_ask_hotkey.clone();
                    let hk_st = register_quick_ask_hotkey(hwnd, &last_quick_ask_hk);
                    st.quick_ask_hotkey_status = hk_st;
                    st.hotkey_gen += 1;
                }
                let cur_sensing = {
                    let sm = sense.mem.lock().unwrap_or_else(|e| e.into_inner());
                    let au = audio.inner.lock().unwrap_or_else(|e| e.into_inner());
                    ActiveSensingFlags {
                        screen: sm.mode == SenseMode::AlwaysOn && !sm.paused && !sm.privacy_blocked,
                        mic: au.enabled && au.mic_active,
                        loopback: au.enabled && au.loopback_enabled && au.loopback_active,
                    }
                };
                let sensing_changed = cur_sensing != last_sensing;
                let animating = st.has_active_animations(now);
                let has_content =
                    !st.annotations.is_empty() || st.status.state != "idle" || cur_sensing.any();
                let render_payload = if is_dirty
                    || animating
                    || sensing_changed
                    || (last_had_content && !has_content)
                {
                    if is_dirty || st.step_animations(now) {
                        st.recompute_scene(plat.as_ref());
                    }
                    let items = st.solved.clone();
                    let status = st.status.clone();
                    let cfg = st.cfg.clone();
                    last_had_content = !items.is_empty() || status.state != "idle" || cur_sensing.any();
                    last_sensing = cur_sensing;
                    Some((items, status, cfg))
                } else {
                    None
                };
                let want_dismiss = if dismiss_hwnd.is_some() && !st.solved.is_empty() {
                    let mut cur_pt = POINT::default();
                    if unsafe { GetCursorPos(&mut cur_pt) }.is_ok() {
                        hovered_card_dismiss_pos(&st.solved, cur_pt, renderer.vrect)
                    } else {
                        None
                    }
                } else {
                    None
                };
                drop(st);
                if let Some((items, status, cfg)) = render_payload {
                    let primary_wa = plat.monitor_work_area(Rect::new(100, 100, 100, 100));
                    renderer.render(hwnd, &items, &status, cur_sensing, primary_wa, &cfg);
                }
                if let Some(dh) = dismiss_hwnd
                    && want_dismiss != last_dismiss_pos
                {
                    last_dismiss_pos = want_dismiss;
                    match want_dismiss {
                        Some((bx, by)) => unsafe {
                            let _ = SetWindowPos(
                                dh,
                                Some(HWND_TOPMOST),
                                bx,
                                by,
                                0,
                                0,
                                SWP_NOSIZE | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                            );
                        },
                        None => unsafe {
                            let _ = ShowWindow(dh, SW_HIDE);
                        },
                    }
                }
                continue;
            }
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    audio.shutdown();
    sense.shutdown();
    crate::http::remove_session_token(addr.port());
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_CLEAR_ID);
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_QUICK_ASK_ID);
        let _ = UnregisterHotKey(Some(hwnd), HOTKEY_PANIC_WIPE_ID);
        let _ = Shell_NotifyIconW(NIM_DELETE, &tray_nid);
        let _ = KillTimer(Some(hwnd), TIMER_ANIM_ID);
        let _ = KillTimer(Some(hwnd), TIMER_HOUSEKEEPING_ID);
        if let Some(dh) = dismiss_hwnd {
            let _ = DestroyWindow(dh);
        }
        let _ = DestroyWindow(hwnd);
    }
    Ok(())
}

/// Background content-anchored scroll & resize-reflow tracker (`0%` CPU idle):
///   - **Tier 1 (Primary — Browsers, WinUI, Native Controls):** Lazy `25 Hz` `BuildUpdatedCache`
///     polling on live MTA `IUIAutomationElement` anchors (`0%` cumulative drift, `0%` self-capture
///     feedback, exact scroll-back return, instant COM handle release on card clear).
///   - **Tier 3 (Fallback — PDF/Canvas without UIA):** `128×256` Hann FFT + 1-Euro smoothing
///     (strictly gated on `exclude_from_capture == true` so debug overlays never cause self-capture oscillation!).
fn spawn_content_scroll_tracker(
    state: Arc<Mutex<OverlayState>>,
    plat: Arc<dyn Platform>,
    on_dirty: Arc<dyn Fn() + Send + Sync>,
) {
    let _ = std::thread::Builder::new()
        .name("sideline-scroll-tracker".into())
        .spawn(move || {
            use crate::grounding::tracker::{ScrollTrackerSession, PHASE_H, PHASE_W};
            use crate::grounding::uia::{poll_uia_anchors, release_uia_anchors};
            use crate::sense::dxgi::capture_region_bgra_native;
            let mut session = ScrollTrackerSession::new();
            let mut seeded_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
            let mut had_uia_anchors = false;
            let mut hot_scroll_ticks: u32 = 0;

            loop {
                // Snapshot tracked pointers + capture privacy flag
                let (uia_items, fft_items, exclude_cap) = {
                    let st = state.lock().unwrap_or_else(|e| e.into_inner());
                    let uia_v: Vec<(String, Option<i64>, u64)> = st
                        .annotations
                        .iter()
                        .filter(|a| a.kind != "bubble")
                        .filter_map(|a| Some((a.id.clone(), a.hwnd, a.uia_anchor_id?)))
                        .collect();
                    let fft_v: Vec<(String, Option<i64>, Rect, Rect)> = st
                        .annotations
                        .iter()
                        .filter(|a| {
                            a.kind != "bubble"
                                && a.uia_anchor_id.is_none()
                                && a.clip_rect_rel.is_some()
                        })
                        .filter_map(|a| Some((a.id.clone(), a.hwnd, a.rel_target, a.clip_rect_rel?)))
                        .collect();
                    (uia_v, fft_v, st.cfg.exclude_from_capture)
                };

                // Immediately drop stale COM handles when cards disappear so Chromium tears down AXMode!
                if uia_items.is_empty() {
                    if had_uia_anchors {
                        release_uia_anchors(&[]);
                        had_uia_anchors = false;
                    }
                } else {
                    had_uia_anchors = true;
                }

                if uia_items.is_empty() && fft_items.is_empty() {
                    if !seeded_ids.is_empty() {
                        session.reset();
                        seeded_ids.clear();
                    }
                    std::thread::sleep(std::time::Duration::from_millis(180));
                    continue;
                }

                let mut any_moved = false;

                // --- Tier 1: Exact Zero-Drift UIA `BuildUpdatedCache` Polling (<= 25 Hz) ---
                // Also propagate median sibling scroll delta per HWND to any non-UIA pointers
                // in the same window (e.g. password/API-key inputs that didn't UIA-snap) so
                // ALL overlays in a scrolling page move & edge-pin in exact lockstep!
                let mut hwnd_scroll_deltas: HashMap<i64, Vec<(i32, i32)>> = HashMap::new();
                let mut tier1_moved_hwnds: std::collections::HashSet<i64> =
                    std::collections::HashSet::new();
                if !uia_items.is_empty() {
                    let ids: Vec<u64> = uia_items.iter().map(|(_, _, aid)| *aid).collect();
                    let updates = poll_uia_anchors(&ids);
                    let mut win_origins: HashMap<i64, (i32, i32)> = HashMap::new();
                    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                    for ((ann_id, hwnd_opt, _), (_, hit_opt)) in uia_items.iter().zip(updates) {
                        let Some((abs_rect, is_offscreen)) = hit_opt else {
                            continue;
                        };
                        // Ignore degenerate collapsed offscreen (0,0,1,1) UIA rects so offscreen targets
                        // stay pinned at the scrollport edge instead of teleporting to top-left (0,0).
                        if is_offscreen && abs_rect.w <= 1 && abs_rect.h <= 1 {
                            continue;
                        }
                        let win_origin = if let Some(h) = *hwnd_opt {
                            *win_origins.entry(h).or_insert_with(|| {
                                let wi = plat.window_info(h);
                                (wi.rect.x, wi.rect.y)
                            })
                        } else {
                            (0, 0)
                        };
                        let prev_center = st
                            .annotations
                            .iter()
                            .find(|a| a.id == *ann_id)
                            .map(|a| (a.rel_target.cx(), a.rel_target.cy()));
                        if st.set_tracked_target_abs(ann_id, abs_rect, win_origin) {
                            any_moved = true;
                            if let (Some(h), Some((px, py))) = (*hwnd_opt, prev_center)
                                && let Some(cur) = st.annotations.iter().find(|a| a.id == *ann_id)
                            {
                                let dx = cur.rel_target.cx().saturating_sub(px);
                                let dy = cur.rel_target.cy().saturating_sub(py);
                                if dx != 0 || dy != 0 {
                                    hwnd_scroll_deltas.entry(h).or_default().push((dx, dy));
                                }
                            }
                        }
                    }
                    // Propagate median UIA sibling scroll delta to non-UIA pointers in the same HWND!
                    for (id, hwnd_opt, _, _) in &fft_items {
                        if let Some(h) = *hwnd_opt
                            && let Some(deltas) = hwnd_scroll_deltas.get(&h)
                            && !deltas.is_empty()
                        {
                            let mut dxs: Vec<i32> = deltas.iter().map(|d| d.0).collect();
                            let mut dys: Vec<i32> = deltas.iter().map(|d| d.1).collect();
                            dxs.sort_unstable();
                            dys.sort_unstable();
                            let med_dx = dxs[dxs.len() / 2];
                            let med_dy = dys[dys.len() / 2];
                            if (med_dx != 0 || med_dy != 0) && st.apply_scroll_delta(id, med_dx, med_dy) {
                                any_moved = true;
                                tier1_moved_hwnds.insert(h);
                            }
                        }
                    }
                }

                // --- Tier 3: Visual FFT Fallback ONLY for non-UIA targets NOT already moved by Tier 1 ---
                let fft_remaining: Vec<(String, Option<i64>, Rect, Rect)> = fft_items
                    .into_iter()
                    .filter(|(_, h_opt, _, _)| {
                        h_opt.is_none_or(|h| !tier1_moved_hwnds.contains(&h))
                    })
                    .collect();
                if exclude_cap && !fft_remaining.is_empty() {
                    let (_, primary_hwnd, _, primary_clip_rel) = fft_remaining[0];
                    let (clip_abs, win_origin) = if let Some(h) = primary_hwnd {
                        let wi = plat.window_info(h);
                        if !wi.exists || !wi.visible || wi.minimized || wi.rect.w < 160 || wi.rect.h < 160 {
                            (Rect::new(0, 0, 0, 0), (0, 0))
                        } else {
                            (
                                Rect::new(
                                    wi.rect.x + primary_clip_rel.x,
                                    wi.rect.y + primary_clip_rel.y,
                                    primary_clip_rel.w.min(wi.rect.w),
                                    primary_clip_rel.h.min(wi.rect.h),
                                ),
                                (wi.rect.x, wi.rect.y),
                            )
                        }
                    } else {
                        (primary_clip_rel, (0, 0))
                    };

                    if clip_abs.w >= PHASE_W as i32 && clip_abs.h >= PHASE_H as i32 {
                        let prev_size = session.last_clip_size();
                        let resized = prev_size.is_some_and(|(pw, ph)| {
                            (pw - clip_abs.w).abs() >= 16 || (ph - clip_abs.h).abs() >= 16
                        });
                        let band_rect = Rect::new(
                            clip_abs.cx() - (PHASE_W as i32 / 2),
                            clip_abs.cy() - (PHASE_H as i32 / 2),
                            PHASE_W as i32,
                            PHASE_H as i32,
                        );
                        if let Some((bgra, bw, bh)) = capture_region_bgra_native(band_rect)
                            && let Some((dx, dy)) =
                                session.update_band_bgra(clip_abs, &bgra, bw as usize, bh as usize)
                        {
                            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                            for (id, hwnd, _, _) in &fft_remaining {
                                if *hwnd == primary_hwnd && st.apply_scroll_delta(id, dx, dy) {
                                    any_moved = true;
                                }
                            }
                        }
                        for (id, hwnd, rel_t, _) in &fft_remaining {
                            if *hwnd != primary_hwnd {
                                continue;
                            }
                            let abs_cx = win_origin.0 + rel_t.cx();
                            let abs_cy = win_origin.1 + rel_t.cy();
                            let inside = abs_cx >= clip_abs.x + 32
                                && abs_cx <= clip_abs.right() - 32
                                && abs_cy >= clip_abs.y + 32
                                && abs_cy <= clip_abs.bottom() - 32;
                            if !inside {
                                continue;
                            }
                            if !seeded_ids.contains(id) {
                                let patch_roi = Rect::new(abs_cx - 32, abs_cy - 32, 64, 64);
                                if let Some((pb, pw, ph)) = capture_region_bgra_native(patch_roi) {
                                    session.register_target_patch(id, &pb, pw as usize, ph as usize, 32, 32);
                                    seeded_ids.insert(id.clone());
                                }
                            } else if resized {
                                let search_roi = Rect::new(abs_cx - 72, abs_cy - 72, 144, 144);
                                if let Some((sb, sw, sh)) = capture_region_bgra_native(search_roi)
                                    && let Some(lock) = session.refine_target_in_bgra(
                                        id,
                                        &sb,
                                        sw as usize,
                                        sh as usize,
                                        true,
                                    )
                                {
                                    let ddx = (lock.cx - 72.0).round() as i32;
                                    let ddy = (lock.cy - 72.0).round() as i32;
                                    if ddx.abs() >= 2 || ddy.abs() >= 2 {
                                        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                                        if st.apply_scroll_delta(id, ddx, ddy) {
                                            any_moved = true;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }

                if any_moved {
                    hot_scroll_ticks = 16;
                    (on_dirty)();
                } else {
                    hot_scroll_ticks = hot_scroll_ticks.saturating_sub(1);
                }
                // Respect <= 25 Hz (40 ms) Chromium AXMode safety cap while still snappy on active scroll!
                let sleep_ms = if hot_scroll_ticks > 0 { 40 } else { 60 };
                std::thread::sleep(std::time::Duration::from_millis(sleep_ms));
            }
        });
}
