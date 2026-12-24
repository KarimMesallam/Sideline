//! macOS / non-Windows Platform stub matching the exact `Platform` trait contract.
//! Fill in via `objc2-app-kit` + `core-graphics` (`CGWindowListCopyWindowInfo`,
//! `NSScreen::visibleFrame`, `AXObserver`) when building on macOS.

use crate::layout::{BusyGrid, Rect};
use crate::platform::{Platform, VisibleWindow, WindowInfo};

pub struct StubPlatform;

impl Platform for StubPlatform {
    fn virtual_screen_rect(&self) -> Rect {
        Rect::new(0, 0, 1920, 1080)
    }
    fn window_info(&self, hwnd: i64) -> WindowInfo {
        WindowInfo {
            hwnd,
            rect: Rect::new(0, 0, 0, 0),
            exists: false,
            visible: false,
            minimized: false,
        }
    }
    fn occluding_rects(&self, _target_hwnd: i64, _ignore_hwnd: i64) -> Vec<Rect> {
        Vec::new()
    }
    fn monitor_work_area(&self, _rect: Rect) -> Rect {
        Rect::new(0, 0, 1920, 1040)
    }
    fn list_visible_windows(&self, _ignore_hwnd: i64) -> Vec<VisibleWindow> {
        Vec::new()
    }
    fn foreground_window(&self) -> Option<i64> {
        None
    }
    fn sample_visual_busy_grid(&self, _work_area: Rect) -> Option<BusyGrid> {
        None
    }
}
