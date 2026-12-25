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
use windows::Win32::Foundation::{HMODULE, RECT};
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
use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CXSCREEN, SM_CYSCREEN};

pub struct CapturedFrame {
    pub width: u32,
    pub height: u32,
    pub dhash: u64,
    pub jpeg_bytes: Vec<u8>,
    pub dirty_area_pct: f32,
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
    pub fn poll_frame(
        &mut self,
        timeout_ms: u32,
        min_dirty_pct: f32,
        run_ocr: bool,
        force: bool,
    ) -> Result<Option<CapturedFrame>, String> {
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut res = None;
        let hr = unsafe { self.dupl.AcquireNextFrame(timeout_ms, &mut info, &mut res) };
        if let Err(e) = hr {
            if e.code() == DXGI_ERROR_WAIT_TIMEOUT {
                if force {
                    return self.capture_gdi_fallback(run_ocr).map(Some);
                }
                return Ok(None);
            }
            if e.code() == DXGI_ERROR_ACCESS_LOST {
                let _ = self.recreate();
                if force {
                    return self.capture_gdi_fallback(run_ocr).map(Some);
                }
                return Ok(None);
            }
            if force {
                return self.capture_gdi_fallback(run_ocr).map(Some);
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

        // Always release frame before returning
        let result = self.process_acquired_frame(res, info.TotalMetadataBufferSize, min_dirty_pct, run_ocr, force);
        unsafe {
            let _ = self.dupl.ReleaseFrame();
        }
        result
    }

    /// Instant GDI fallback used ONLY when an on-demand `force` capture fires while the
    /// desktop is completely static (DXGI WaitTimeout) or transitioning across UAC/lock.
    fn capture_gdi_fallback(&self, run_ocr: bool) -> Result<CapturedFrame, String> {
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
                let ocr_text = if run_ocr {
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

    fn process_acquired_frame(
        &mut self,
        res: Option<windows::Win32::Graphics::Dxgi::IDXGIResource>,
        metadata_bytes: u32,
        min_dirty_pct: f32,
        run_ocr: bool,
        force: bool,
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

        // Measure dirty rect coverage before doing any CPU readback!
        // When metadata_bytes == 0 on a presented frame (e.g. initial full frame), treat as 100% fresh.
        let dirty_pct = if metadata_bytes == 0 {
            100.0
        } else {
            self.query_dirty_pct(w, h)
        };
        if !force && dirty_pct < min_dirty_pct {
            return Ok(None);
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

        // 2. Keep Always-On background RAM frames compact (<= 960px), while on-demand /ask
        //    captures (`force == true`) use <= 1920px so normal-zoom browser text is sharp on ultrawide/4K!
        let max_w = if force { 1920u32 } else { 960u32 };
        let (out_w, out_h) = if w > max_w {
            (max_w, ((h as u64 * max_w as u64) / w as u64).max(1) as u32)
        } else {
            (w, h)
        };
        let mut rgb = Vec::with_capacity((out_w * out_h * 3) as usize);
        let mut ocr_bgra = if run_ocr && self.ocr.is_some() {
            Vec::with_capacity((out_w * out_h * 4) as usize)
        } else {
            Vec::new()
        };
        let collect_ocr = run_ocr && self.ocr.is_some();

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
                if collect_ocr {
                    ocr_bgra.push(b);
                    ocr_bgra.push(g);
                    ocr_bgra.push(r);
                    ocr_bgra.push(255);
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
            self.run_winrt_ocr(&ocr_bgra, out_w as i32, out_h as i32)
        } else {
            None
        };

        Ok(Some(CapturedFrame {
            width: out_w,
            height: out_h,
            dhash,
            jpeg_bytes,
            dirty_area_pct: dirty_pct,
            ocr_text,
        }))
    }

    fn query_dirty_pct(&mut self, w: u32, h: u32) -> f32 {
        let mut req_bytes = 0u32;
        unsafe {
            let _ = self
                .dupl
                .GetFrameDirtyRects(0, std::ptr::null_mut(), &mut req_bytes);
        }
        if req_bytes == 0 {
            return 0.0;
        }
        let count = (req_bytes as usize) / std::mem::size_of::<RECT>();
        self.dirty_buf.resize(count, RECT::default());
        let ok = unsafe {
            self.dupl
                .GetFrameDirtyRects(req_bytes, self.dirty_buf.as_mut_ptr(), &mut req_bytes)
                .is_ok()
        };
        if !ok {
            return 100.0;
        }
        let mut area = 0u64;
        for r in &self.dirty_buf {
            let rw = (r.right - r.left).max(0) as u64;
            let rh = (r.bottom - r.top).max(0) as u64;
            area += rw * rh;
        }
        let total = (w as u64 * h as u64).max(1);
        ((area as f64 / total as f64) * 100.0).min(100.0) as f32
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
