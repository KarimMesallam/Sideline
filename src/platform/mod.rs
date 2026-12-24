//! Cross-platform OS window-tracking & screen-sampling trait boundary.
//! All Windows calls live in `win.rs`; macOS drop-in lives in `mac.rs`.

use crate::layout::{BusyGrid, Rect};
use serde::Serialize;

#[cfg(windows)]
pub mod win;
#[cfg(not(windows))]
pub mod mac;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowInfo {
    pub hwnd: i64,
    pub rect: Rect,
    pub exists: bool,
    pub visible: bool,
    pub minimized: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct VisibleWindow {
    pub hwnd: i64,
    pub title: String,
    pub rect: [i32; 4],
}

pub trait Platform: Send + Sync {
    fn virtual_screen_rect(&self) -> Rect;
    fn window_info(&self, hwnd: i64) -> WindowInfo;
    fn occluding_rects(&self, target_hwnd: i64, ignore_hwnd: i64) -> Vec<Rect>;
    fn monitor_work_area(&self, rect: Rect) -> Rect;
    fn list_visible_windows(&self, ignore_hwnd: i64) -> Vec<VisibleWindow>;
    fn foreground_window(&self) -> Option<i64>;
    fn sample_visual_busy_grid(&self, work_area: Rect) -> Option<BusyGrid>;

    /// Optional OS-native exact text layout measurement (DirectWrite on Windows, CoreText on macOS).
    /// Returns `(longest_line_width_px, total_height_px)` when wrapped within `max_width`.
    fn measure_text(
        &self,
        _font_family: &str,
        _font_size: f32,
        _bold: bool,
        _text: &str,
        _max_width: f32,
    ) -> Option<(f32, f32)> {
        None
    }

    /// Enumerates all installed system font family names, sorted alphabetically.
    fn list_fonts(&self) -> Vec<String> {
        vec![
            "Arial".into(),
            "Cascadia Code".into(),
            "Consolas".into(),
            "Georgia".into(),
            "Inter".into(),
            "Segoe UI".into(),
            "Segoe UI Variable Display".into(),
        ]
    }
}
