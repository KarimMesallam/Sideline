//! Native Windows DXGI Desktop Duplication capturer (`IDXGIOutputDuplication`),
//! `GetFrameDirtyRects` change detection, single reusable staging texture (zero leak),
//! compact JPEG encoding, and built-in Windows 11 `Windows.Media.Ocr` (WinRT, 0 VRAM).

#![cfg(windows)]

use crate::sense::memory::compute_dhash_9x8;
use jpeg_encoder::{ColorType, Encoder};
use windows::core::Interface;
use windows::Graphics::Imaging::{BitmapPixelFormat, SoftwareBitmap};
use windows::Media::Ocr::OcrEngine;
use windows::Storage::Streams::DataWriter;
use windows::Win32::Foundation::{HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIFactory1, IDXGIOutput1, IDXGIOutputDuplication,
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO,
};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetDC, ReleaseDC, SelectObject,
    SetStretchBltMode, StretchBlt, BITMAPINFO, BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HALFTONE,
    SRCCOPY,
};
use windows::Win32::System::Com::{CoInitializeEx, COINIT_MULTITHREADED};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::WindowsAndMessaging::{
    GetSystemMetrics, GetWindowDisplayAffinity, SM_CXSCREEN, SM_CYSCREEN,
};

pub type DirtyBbox = (i32, i32, i32, i32);

pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub dhash: u64,
    pub jpeg_bytes: Vec<u8>,
    pub dirty_area_pct: f32,
    pub dirty_bbox_area_px: u64,
    pub dirty_bbox: Option<DirtyBbox>,
    /// Gate 2: foreground window itself has `WDA_MONITOR`/`WDA_EXCLUDEFROMCAPTURE`.
    pub fg_affinity_protected: bool,
    /// Gate 1 (`ProtectedContentMaskedOut`) AND Gate 3 (localized dirty box rendered pure black).
    /// Requiring both prevents false positives from Sideline's own or Skydive's `WDA_EXCLUDEFROMCAPTURE` overlay!
    pub protected_region_black: bool,
    pub ocr_text: Option<String>,
}

/// Captured region for an interactive `/ask` turn: supports both **Adaptive Path 1**
/// (`1:1` native foreground window crop, `<= 2.6 MP`) and **Path 2** (`<= 1920px` full virtual screen),
/// returning BOTH JPEG bytes (for VLM) and raw BGRA bytes (for zero-VRAM Tier 2 `2×` WinRT OCR!).
pub struct AskCapture {
    pub width: u32,
    pub height: u32,
    pub screen_rect: crate::layout::Rect,
    pub jpeg_bytes: Vec<u8>,
    pub bgra_bytes: Vec<u8>,
}

pub fn capture_screen_for_ask(
    crop_rect: Option<crate::layout::Rect>,
    vscreen: crate::layout::Rect,
) -> Result<AskCapture, String> {
    let (src_rect, is_native_crop) = match crop_rect {
        Some(r) => (r, true),
        None => (vscreen, false),
    };
    let sw = src_rect.w.max(1) as u32;
    let sh = src_rect.h.max(1) as u32;
    let (out_w, out_h) = if is_native_crop {
        (sw, sh)
    } else {
        let max_w = 1920u32;
        if sw > max_w {
            (max_w, ((sh as u64 * max_w as u64) / sw as u64).max(1) as u32)
        } else {
            (sw, sh)
        }
    };

    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return Err("GetDC failed".into());
        }
        let mem_dc = CreateCompatibleDC(Some(screen_dc));
        if mem_dc.is_invalid() {
            ReleaseDC(None, screen_dc);
            return Err("CreateCompatibleDC failed".into());
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: out_w as i32,
                biHeight: -(out_h as i32), // top-down BGRA
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits_ptr = std::ptr::null_mut();
        let dib = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0);
        let Ok(dib) = dib else {
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
            return Err("CreateDIBSection failed".into());
        };
        if bits_ptr.is_null() {
            let _ = DeleteObject(dib.into());
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
            return Err("CreateDIBSection returned null bits".into());
        }
        let old = SelectObject(mem_dc, dib.into());
        let _ = SetStretchBltMode(mem_dc, HALFTONE);
        let ok = StretchBlt(
            mem_dc,
            0,
            0,
            out_w as i32,
            out_h as i32,
            Some(screen_dc),
            src_rect.x,
            src_rect.y,
            sw as i32,
            sh as i32,
            SRCCOPY,
        )
        .as_bool();

        let len = (out_w as usize) * (out_h as usize) * 4;
        let bgra_bytes = if ok {
            std::slice::from_raw_parts(bits_ptr as *const u8, len).to_vec()
        } else {
            Vec::new()
        };
        SelectObject(mem_dc, old);
        let _ = DeleteObject(dib.into());
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);

        if !ok || bgra_bytes.is_empty() {
            return Err("StretchBlt screen capture failed".into());
        }

        let mut rgb = Vec::with_capacity((out_w * out_h * 3) as usize);
        for px in bgra_bytes.chunks_exact(4) {
            rgb.push(px[2]);
            rgb.push(px[1]);
            rgb.push(px[0]);
        }
        let mut jpeg_bytes = Vec::with_capacity(128 * 1024);
        let encoder = Encoder::new(&mut jpeg_bytes, 82);
        encoder
            .encode(&rgb, out_w as u16, out_h as u16, ColorType::Rgb)
            .map_err(|e| format!("jpeg encode: {e}"))?;

        Ok(AskCapture {
            width: out_w,
            height: out_h,
            screen_rect: src_rect,
            jpeg_bytes,
            bgra_bytes,
        })
    }
}

/// Fast 1:1 native-resolution BGRA capture of a bounded screen `region` (used for `<25 ms`
/// top-header native OCR strips on ultrawide/4K monitors and for Tier-3 scroll-band tracking).
pub fn capture_region_bgra_native(region: crate::layout::Rect) -> Option<(Vec<u8>, u32, u32)> {
    let w = region.w.clamp(1, 3840) as u32;
    let h = region.h.clamp(1, 2160) as u32;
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
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits_ptr = std::ptr::null_mut();
        let Ok(dib) = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits_ptr, None, 0)
        else {
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
            return None;
        };
        if bits_ptr.is_null() {
            let _ = DeleteObject(dib.into());
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
            return None;
        }
        let old = SelectObject(mem_dc, dib.into());
        let ok = StretchBlt(
            mem_dc,
            0,
            0,
            w as i32,
            h as i32,
            Some(screen_dc),
            region.x,
            region.y,
            w as i32,
            h as i32,
            SRCCOPY,
        )
        .as_bool();
        let len = (w as usize) * (h as usize) * 4;
        let bgra = if ok {
            Some(std::slice::from_raw_parts(bits_ptr as *const u8, len).to_vec())
        } else {
            None
        };
        SelectObject(mem_dc, old);
        let _ = DeleteObject(dib.into());
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);
        bgra.map(|b| (b, w, h))
    }
}

pub fn user_idle_ms() -> u64 {
    let mut lii = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    unsafe {
        if GetLastInputInfo(&mut lii).as_bool() {
            let now = GetTickCount();
            return now.wrapping_sub(lii.dwTime) as u64;
        }
    }
    0
}

pub struct DxgiSensor {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    dupl: IDXGIOutputDuplication,
    staging: Option<(u32, u32, ID3D11Texture2D)>,
    ocr: Option<OcrEngine>,
    dirty_buf: Vec<RECT>,
}

impl DxgiSensor {
    pub fn new() -> Result<Self, String> {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let (device, context, dupl) = create_duplication()?;
        let ocr = OcrEngine::TryCreateFromUserProfileLanguages().ok();
        Ok(Self {
            device,
            context,
            dupl,
            staging: None,
            ocr,
            dirty_buf: Vec::with_capacity(64),
        })
    }

    pub fn recreate(&mut self) -> Result<(), String> {
        let (device, context, dupl) = create_duplication()?;
        self.device = device;
        self.context = context;
        self.dupl = dupl;
        self.staging = None;
        Ok(())
    }

    /// Waits up to `timeout_ms` for a DWM compositor frame update (0% CPU/GPU when idle!).
    /// Returns `Ok(None)` on timeout or negligible change (`dirty_area_pct < min_dirty_pct` unless `force`).
    /// When `skip_pixels` is true (or `fg_affinity_protected` without `force`), returns metadata-only
    /// with ZERO GPU->CPU staging copy, ZERO JPEG encode, and ZERO OCR!
    #[allow(clippy::too_many_arguments)]
    pub fn poll_frame(
        &mut self,
        timeout_ms: u32,
        min_dirty_pct: f32,
        run_ocr: bool,
        force: bool,
        fg_hwnd: i64,
        skip_pixels: bool,
    ) -> Result<Option<CapturedFrame>, String> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut res = None;
        let hr = unsafe { self.dupl.AcquireNextFrame(timeout_ms, &mut info, &mut res) };
        let fg_affinity_protected = window_has_display_affinity(fg_hwnd);
        if let Err(e) = hr {
            if e.code() == DXGI_ERROR_WAIT_TIMEOUT {
                if force {
                    return self.capture_gdi_fallback(run_ocr, fg_affinity_protected).map(Some);
                }
                return Ok(None);
            }
            if e.code() == DXGI_ERROR_ACCESS_LOST {
                let _ = self.recreate();
                if force {
                    return self.capture_gdi_fallback(run_ocr, fg_affinity_protected).map(Some);
                }
                return Ok(None);
            }
            if force {
                return self.capture_gdi_fallback(run_ocr, fg_affinity_protected).map(Some);
            }
            return Err(format!("AcquireNextFrame: {e}"));
        }

        // LastPresentTime == 0 means mouse-pointer-only update (no desktop pixel change)
        if !force && info.LastPresentTime == 0 {
            unsafe {
                let _ = self.dupl.ReleaseFrame();
            }
            return Ok(None);
        }

        let result = self.process_acquired_frame(
            res,
            info.TotalMetadataBufferSize,
            min_dirty_pct,
            run_ocr,
            force,
            info.ProtectedContentMaskedOut.as_bool(),
            fg_affinity_protected,
            skip_pixels,
        );
        unsafe {
            let _ = self.dupl.ReleaseFrame();
        }
        result
    }

    /// Instant GDI fallback used ONLY when an on-demand `force` capture fires while the
    /// desktop is completely static (DXGI WaitTimeout) or transitioning across UAC/lock.
    fn capture_gdi_fallback(&self, run_ocr: bool, drm_blackout: bool) -> Result<CapturedFrame, String> {
        unsafe {
            let sw = GetSystemMetrics(SM_CXSCREEN).max(1) as u32;
            let sh = GetSystemMetrics(SM_CYSCREEN).max(1) as u32;
            let max_w = 1920u32;
            let (out_w, out_h) = if sw > max_w {
                (max_w, ((sh as u64 * max_w as u64) / sw as u64).max(1) as u32)
            } else {
                (sw, sh)
            };
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return Err("GetDC failed".into());
            }
            let mem_dc = CreateCompatibleDC(Some(screen_dc));
            if mem_dc.is_invalid() {
                ReleaseDC(None, screen_dc);
                return Err("CreateCompatibleDC failed".into());
            }
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: out_w as i32,
                    biHeight: -(out_h as i32),
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
            let hbmp = CreateDIBSection(Some(mem_dc), &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                .map_err(|e| format!("CreateDIBSection: {e}"))?;
            let old = SelectObject(mem_dc, hbmp.into());
            let _ = SetStretchBltMode(mem_dc, HALFTONE);
            let ok = StretchBlt(
                mem_dc,
                0,
                0,
                out_w as i32,
                out_h as i32,
                Some(screen_dc),
                0,
                0,
                sw as i32,
                sh as i32,
                SRCCOPY,
            )
            .as_bool();

            let res = if ok && !bits.is_null() {
                let pitch = (out_w * 4) as usize;
                let bgra = std::slice::from_raw_parts(bits as *const u8, pitch * out_h as usize);
                let dhash = sample_dhash_bgra(bgra, out_w as usize, out_h as usize, pitch);
                let mut rgb = Vec::with_capacity((out_w * out_h * 3) as usize);
                for px in bgra.chunks_exact(4) {
                    rgb.push(px[2]);
                    rgb.push(px[1]);
                    rgb.push(px[0]);
                }
                let mut jpeg_bytes = Vec::with_capacity(96 * 1024);
                Encoder::new(&mut jpeg_bytes, 80)
                    .encode(&rgb, out_w as u16, out_h as u16, ColorType::Rgb)
                    .map_err(|e| format!("jpeg encode: {e}"))?;
                let ocr_text = if run_ocr && !drm_blackout {
                    self.run_winrt_ocr(bgra, out_w as i32, out_h as i32)
                } else {
                    None
                };
                Ok(CapturedFrame {
                    width: out_w,
                    height: out_h,
                    dhash,
                    jpeg_bytes,
                    dirty_area_pct: 100.0,
                    dirty_bbox_area_px: (out_w as u64).saturating_mul(out_h as u64),
                    dirty_bbox: None,
                    fg_affinity_protected: drm_blackout,
                    protected_region_black: false,
                    ocr_text,
                })
            } else {
                Err("GDI StretchBlt failed".into())
            };

            SelectObject(mem_dc, old);
            let _ = DeleteObject(hbmp.into());
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
            res
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn process_acquired_frame(
        &mut self,
        res: Option<windows::Win32::Graphics::Dxgi::IDXGIResource>,
        metadata_bytes: u32,
        min_dirty_pct: f32,
        run_ocr: bool,
        force: bool,
        dxgi_protected_masked: bool,
        fg_affinity_protected: bool,
        skip_pixels: bool,
    ) -> Result<Option<CapturedFrame>, String> {
        let res = res.ok_or_else(|| "missing DXGI resource".to_string())?;
        let tex: ID3D11Texture2D = res.cast().map_err(|e| format!("cast tex: {e}"))?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { tex.GetDesc(&mut desc) };
        let w = desc.Width;
        let h = desc.Height;
        if w == 0 || h == 0 {
            return Ok(None);
        }

        // Measure dirty rect coverage + union bbox before doing any CPU readback!
        // When metadata_bytes == 0 on a presented frame (e.g. initial full frame), treat as 100% fresh.
        let (dirty_pct, dirty_bbox_area_px, dirty_bbox) = if metadata_bytes == 0 {
            (100.0, (w as u64).saturating_mul(h as u64), None)
        } else {
            self.query_dirty_stats(w, h, metadata_bytes)
        };
        if !force && !fg_affinity_protected && dirty_pct < min_dirty_pct {
            return Ok(None);
        }

        // Zero-GPU metadata-only fast path: skip CopyResource/Map/JPEG/OCR completely during
        // Gate 2 protected windows or VideoPlayback 5s pacing throttle!
        if !force && (fg_affinity_protected || skip_pixels) {
            return Ok(Some(CapturedFrame {
                width: w,
                height: h,
                dhash: 0,
                jpeg_bytes: Vec::new(),
                dirty_area_pct: dirty_pct,
                dirty_bbox_area_px,
                dirty_bbox,
                fg_affinity_protected,
                protected_region_black: false,
                ocr_text: None,
            }));
        }

        // Reuse one persistent staging texture (zero per-frame GPU allocation)
        let need_new = self
            .staging
            .as_ref()
            .is_none_or(|(sw, sh, _)| *sw != w || *sh != h);
        if need_new {
            let mut sdesc = desc;
            sdesc.Usage = D3D11_USAGE_STAGING;
            sdesc.BindFlags = 0;
            sdesc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
            sdesc.MiscFlags = 0;
            let mut stex = None;
            unsafe { self.device.CreateTexture2D(&sdesc, None, Some(&mut stex)) }
                .map_err(|e| format!("CreateTexture2D staging: {e}"))?;
            let stex = stex.ok_or_else(|| "CreateTexture2D returned null staging texture".to_string())?;
            self.staging = Some((w, h, stex));
        }

        let staging_tex = &self
            .staging
            .as_ref()
            .ok_or_else(|| "staging texture unavailable".to_string())?
            .2;
        unsafe {
            self.context.CopyResource(staging_tex, &tex);
        }

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        unsafe {
            self.context
                .Map(staging_tex, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
        }
        .map_err(|e| format!("Map staging: {e}"))?;

        let pitch = mapped.RowPitch as usize;
        if mapped.pData.is_null() || pitch < (w as usize).saturating_mul(4) {
            unsafe {
                self.context.Unmap(staging_tex, 0);
            }
            return Ok(None);
        }
        let bgra_slice = unsafe {
            std::slice::from_raw_parts(mapped.pData as *const u8, pitch * h as usize)
        };

        // 1. Compute 64-bit dHash directly from BGRA surface (< 0.05 ms)
        let dhash = sample_dhash_bgra(bgra_slice, w as usize, h as usize, pitch);

        // Conjunction of Gate 1 (`ProtectedContentMaskedOut`) AND Gate 3 (dirty box or full-frame pure black):
        // catches Widevine/PlayReady/Netflix blackouts (including full-frame metadata_bytes==0 updates!)
        // while ignoring benign `WDA_EXCLUDEFROMCAPTURE` overlays!
        let protected_region_black = dxgi_protected_masked
            && dirty_bbox_area_px >= 40_000
            && is_region_pure_black(bgra_slice, w as usize, h as usize, pitch, dirty_bbox);

        // 2. Keep Always-On background RAM JPEGs compact (<= 960px), while running WinRT OCR
        //    at <= 1920px so ultrawide/4K UI text stays sharp & searchable (0% GPU cost)!
        let max_w = if force { 1920u32 } else { 960u32 };
        let (out_w, out_h) = if w > max_w {
            (max_w, ((h as u64 * max_w as u64) / w as u64).max(1) as u32)
        } else {
            (w, h)
        };
        let collect_ocr = run_ocr && !fg_affinity_protected && !protected_region_black && self.ocr.is_some();
        let ocr_max_w = 1920u32;
        let (ocr_w, ocr_h) = if w > ocr_max_w {
            (ocr_max_w, ((h as u64 * ocr_max_w as u64) / w as u64).max(1) as u32)
        } else {
            (w, h)
        };
        let mut rgb = Vec::with_capacity((out_w * out_h * 3) as usize);
        let mut ocr_bgra = if collect_ocr {
            Vec::with_capacity((ocr_w * ocr_h * 4) as usize)
        } else {
            Vec::new()
        };

        if collect_ocr && out_w == ocr_w && out_h == ocr_h {
            for y in 0..out_h as usize {
                let sy = (y * h as usize) / out_h as usize;
                let row_off = sy * pitch;
                for x in 0..out_w as usize {
                    let sx = (x * w as usize) / out_w as usize;
                    let off = row_off + sx * 4;
                    let b = bgra_slice[off];
                    let g = bgra_slice[off + 1];
                    let r = bgra_slice[off + 2];
                    rgb.push(r);
                    rgb.push(g);
                    rgb.push(b);
                    ocr_bgra.push(b);
                    ocr_bgra.push(g);
                    ocr_bgra.push(r);
                    ocr_bgra.push(255);
                }
            }
        } else {
            for y in 0..out_h as usize {
                let sy = (y * h as usize) / out_h as usize;
                let row_off = sy * pitch;
                for x in 0..out_w as usize {
                    let sx = (x * w as usize) / out_w as usize;
                    let off = row_off + sx * 4;
                    rgb.push(bgra_slice[off + 2]);
                    rgb.push(bgra_slice[off + 1]);
                    rgb.push(bgra_slice[off]);
                }
            }
            if collect_ocr {
                for y in 0..ocr_h as usize {
                    let sy = (y * h as usize) / ocr_h as usize;
                    let row_off = sy * pitch;
                    for x in 0..ocr_w as usize {
                        let sx = (x * w as usize) / ocr_w as usize;
                        let off = row_off + sx * 4;
                        ocr_bgra.push(bgra_slice[off]);
                        ocr_bgra.push(bgra_slice[off + 1]);
                        ocr_bgra.push(bgra_slice[off + 2]);
                        ocr_bgra.push(255);
                    }
                }
            }
        }

        unsafe {
            self.context.Unmap(staging_tex, 0);
        }

        let mut jpeg_bytes = Vec::with_capacity(if force { 96 * 1024 } else { 48 * 1024 });
        let encoder = Encoder::new(&mut jpeg_bytes, if force { 80 } else { 74 });
        encoder
            .encode(&rgb, out_w as u16, out_h as u16, ColorType::Rgb)
            .map_err(|e| format!("jpeg encode: {e}"))?;

        let ocr_text = if collect_ocr {
            self.run_winrt_ocr(&ocr_bgra, ocr_w as i32, ocr_h as i32)
        } else {
            None
        };

        Ok(Some(CapturedFrame {
            width: out_w,
            height: out_h,
            dhash,
            jpeg_bytes,
            dirty_area_pct: dirty_pct,
            dirty_bbox_area_px,
            dirty_bbox,
            fg_affinity_protected,
            protected_region_black,
            ocr_text,
        }))
    }

    fn query_dirty_stats(
        &mut self,
        w: u32,
        h: u32,
        metadata_bytes: u32,
    ) -> (f32, u64, Option<DirtyBbox>) {
        // IMPORTANT (Win32 DXGI): `GetFrameDirtyRects` returns `E_INVALIDARG` when passed
        // a NULL buffer pointer! Always size `dirty_buf` from `TotalMetadataBufferSize` up front
        // and pass a non-null pointer so DXGI fills `req_bytes` reliably.
        let rect_sz = std::mem::size_of::<RECT>().max(1);
        let max_rects = ((metadata_bytes as usize).div_ceil(rect_sz)).clamp(1, 4096);
        if self.dirty_buf.len() < max_rects {
            self.dirty_buf.resize(max_rects, RECT::default());
        }
        let buf_bytes = (self.dirty_buf.len() * rect_sz) as u32;
        let mut req_bytes = 0u32;
        let res = unsafe {
            self.dupl
                .GetFrameDirtyRects(buf_bytes, self.dirty_buf.as_mut_ptr(), &mut req_bytes)
        };
        if let Err(e) = res {
            if req_bytes > buf_bytes {
                let needed = ((req_bytes as usize).div_ceil(rect_sz)).min(8192);
                self.dirty_buf.resize(needed, RECT::default());
                let retry_bytes = (self.dirty_buf.len() * rect_sz) as u32;
                if unsafe {
                    self.dupl
                        .GetFrameDirtyRects(retry_bytes, self.dirty_buf.as_mut_ptr(), &mut req_bytes)
                }
                .is_err()
                {
                    return (100.0, (w as u64).saturating_mul(h as u64), None);
                }
            } else {
                let _ = e;
                return (100.0, (w as u64).saturating_mul(h as u64), None);
            }
        }
        let count = ((req_bytes as usize) / rect_sz).min(self.dirty_buf.len());
        if count == 0 {
            // Frame had metadata (e.g. MoveRects from scrolling) without DirtyRects — treat as a
            // real desktop change rather than dropping the frame!
            let quarter = ((w as u64).saturating_mul(h as u64)) / 4;
            return (25.0, quarter, None);
        }
        let mut area = 0u64;
        let mut min_l = i32::MAX;
        let mut min_t = i32::MAX;
        let mut max_r = i32::MIN;
        let mut max_b = i32::MIN;
        for r in &self.dirty_buf[..count] {
            let rw = r.right.saturating_sub(r.left).max(0) as u64;
            let rh = r.bottom.saturating_sub(r.top).max(0) as u64;
            if rw > 0 && rh > 0 {
                area += rw * rh;
                min_l = min_l.min(r.left);
                min_t = min_t.min(r.top);
                max_r = max_r.max(r.right);
                max_b = max_b.max(r.bottom);
            }
        }
        let total = (w as u64 * h as u64).max(1);
        let pct = ((area as f64 / total as f64) * 100.0).min(100.0) as f32;
        let (bbox_area, bbox) = if min_l < max_r && min_t < max_b {
            let bw = max_r.saturating_sub(min_l) as u64;
            let bh = max_b.saturating_sub(min_t) as u64;
            (bw.saturating_mul(bh), Some((min_l, min_t, max_r, max_b)))
        } else {
            (0, None)
        };
        (pct, bbox_area, bbox)
    }

    fn run_winrt_ocr(&self, bgra: &[u8], w: i32, h: i32) -> Option<String> {
        let engine = self.ocr.as_ref()?;
        let writer = DataWriter::new().ok()?;
        writer.WriteBytes(bgra).ok()?;
        let ibuf = writer.DetachBuffer().ok()?;
        let sb = SoftwareBitmap::CreateCopyFromBuffer(&ibuf, BitmapPixelFormat::Bgra8, w, h).ok()?;
        let async_op = engine.RecognizeAsync(&sb).ok()?;
        let res = async_op.get().ok()?;
        let txt = res.Text().ok()?.to_string();
        if txt.trim().is_empty() { None } else { Some(txt) }
    }
}

fn create_duplication() -> Result<(ID3D11Device, ID3D11DeviceContext, IDXGIOutputDuplication), String> {
    let mut device = None;
    let mut context = None;
    let mut fl = D3D_FEATURE_LEVEL::default();
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_HARDWARE,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            Some(&mut fl),
            Some(&mut context),
        )
    }
    .map_err(|e| format!("D3D11CreateDevice: {e}"))?;
    let device = device.ok_or_else(|| "D3D11CreateDevice returned null device".to_string())?;
    let context = context.ok_or_else(|| "D3D11CreateDevice returned null context".to_string())?;

    let factory: IDXGIFactory1 =
        unsafe { CreateDXGIFactory1() }.map_err(|e| format!("CreateDXGIFactory1: {e}"))?;
    let adapter = unsafe { factory.EnumAdapters1(0) }.map_err(|e| format!("EnumAdapters1: {e}"))?;
    let output = unsafe { adapter.EnumOutputs(0) }.map_err(|e| format!("EnumOutputs: {e}"))?;
    let output1: IDXGIOutput1 = output.cast().map_err(|e| format!("cast IDXGIOutput1: {e}"))?;
    let dupl = unsafe { output1.DuplicateOutput(&device) }
        .map_err(|e| format!("DuplicateOutput: {e}"))?;
    Ok((device, context, dupl))
}

/// Gate 2: checks for `WDA_MONITOR` (`0x1`, DRM/protected monitor-only display affinity).
/// Explicitly excludes `WDA_EXCLUDEFROMCAPTURE` (`0x11`, used by Zoom/Teams/Sideline overlays)
/// so normal capture-excluded apps never false-trigger DRM blackout!
pub fn window_has_display_affinity(hwnd: i64) -> bool {
    if hwnd == 0 {
        return false;
    }
    let mut affinity = 0u32;
    const WDA_MONITOR: u32 = 0x0000_0001;
    unsafe { GetWindowDisplayAffinity(HWND(hwnd as _), &mut affinity).is_ok() && affinity == WDA_MONITOR }
}

/// Gate 3 DRM check: samples a 16×16 interior grid of the active dirty bounding box.
/// Returns `true` only when every sampled pixel is near-zero black (`max_luma <= 4`),
/// catching hardware-overlay / Widevine DRM video blackouts without false positives on dark UIs.
fn is_region_pure_black(
    bgra: &[u8],
    w: usize,
    h: usize,
    pitch: usize,
    bbox: Option<DirtyBbox>,
) -> bool {
    let (x0, y0, x1, y1) = match bbox {
        Some((l, t, r, b)) => {
            let lx = l.clamp(0, w as i32) as usize;
            let ty = t.clamp(0, h as i32) as usize;
            let rx = r.clamp(0, w as i32) as usize;
            let by = b.clamp(0, h as i32) as usize;
            if rx <= lx + 32 || by <= ty + 32 {
                return false;
            }
            // Inset 12% so player chrome/borders outside the video surface don't fool Gate 3
            let mx = (rx - lx) / 8;
            let my = (by - ty) / 8;
            (lx + mx, ty + my, rx - mx, by - my)
        }
        None => (w / 4, h / 4, (w * 3) / 4, (h * 3) / 4),
    };
    let bw = x1.saturating_sub(x0);
    let bh = y1.saturating_sub(y0);
    if bw < 16 || bh < 16 {
        return false;
    }
    let mut sum_luma = 0u64;
    let mut max_luma = 0u8;
    let mut count = 0u64;
    for gy in 0..16 {
        let sy = y0 + (gy * bh) / 16;
        let row = sy * pitch;
        for gx in 0..16 {
            let sx = x0 + (gx * bw) / 16;
            let off = row + sx * 4;
            if off + 2 < bgra.len() {
                let b = bgra[off] as u32;
                let g = bgra[off + 1] as u32;
                let r = bgra[off + 2] as u32;
                let luma = ((r * 77 + g * 150 + b * 29) >> 8) as u8;
                sum_luma += luma as u64;
                if luma > max_luma {
                    max_luma = luma;
                }
                count += 1;
            }
        }
    }
    count >= 64 && max_luma <= 4 && (sum_luma / count) <= 2
}

fn sample_dhash_bgra(bgra: &[u8], w: usize, h: usize, pitch: usize) -> u64 {
    let mut luma = [0u8; 72];
    for r in 0..8 {
        let sy = (r * h + h / 16) / 8;
        let row = sy * pitch;
        for c in 0..9 {
            let sx = (c * w + w / 18) / 9;
            let off = row + sx * 4;
            let b = bgra[off] as u32;
            let g = bgra[off + 1] as u32;
            let r_ch = bgra[off + 2] as u32;
            luma[r * 9 + c] = ((r_ch * 77 + g * 150 + b * 29) >> 8) as u8;
        }
    }
    compute_dhash_9x8(&luma)
}
