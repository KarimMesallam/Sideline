//! Cross-platform OS window-tracking & screen-sampling trait boundary.
//! All Windows calls live in `win.rs`; macOS drop-in lives in `mac.rs`.

#![cfg_attr(not(windows), allow(dead_code))]

use crate::layout::{BusyGrid, Rect};
use serde::Serialize;
use std::collections::BTreeMap;

#[cfg(windows)]
pub mod win;
#[cfg(not(windows))]
pub mod mac;

pub const DWM_CLOAKED_APP: u32 = 0x1;
pub const DWM_CLOAKED_SHELL: u32 = 0x2;
pub const DWM_CLOAKED_INHERITED: u32 = 0x4;

pub const EX_TOOLWINDOW: u32 = 0x0000_0080;
pub const EX_APPWINDOW: u32 = 0x0004_0000;
pub const EX_LAYERED: u32 = 0x0008_0000;
pub const EX_TRANSPARENT: u32 = 0x0000_0020;
pub const EX_NOACTIVATE: u32 = 0x0800_0000;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowAccess {
    Full,
    ReadOnlyUipiBlocked,
    MetadataRestricted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskWindow {
    pub hwnd: i64,
    pub title: String,
    pub rect: [i32; 4],
    pub pid: u32,
    pub app_id: String,
    pub app_name: String,
    pub exe_name: String,
    pub minimized: bool,
    pub on_current_desktop: bool,
    pub cloaked_flags: u32,
    pub access: WindowAccess,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AppGroup {
    pub app_id: String,
    pub app_name: String,
    pub window_count: usize,
    pub minimized_count: usize,
    pub other_desktop_count: usize,
    pub uipi_blocked_count: usize,
    pub titles: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct WindowInventory {
    pub total_windows: usize,
    pub total_apps: usize,
    pub current_desktop_windows: usize,
    pub other_desktop_windows: usize,
    pub minimized_windows: usize,
    pub uipi_blocked_windows: usize,
    pub scope: String,
    pub uncertainty: Vec<String>,
    pub apps: Vec<AppGroup>,
    pub windows: Vec<TaskWindow>,
}

#[derive(Debug, Clone)]
pub struct TaskWindowCandidate<'a> {
    pub is_visible: bool,
    pub title: &'a str,
    pub class_name: &'a str,
    pub ex_style: u32,
    pub has_owner: bool,
    pub is_root_owner_popup: bool,
    pub cloaked_flags: u32,
    pub on_current_desktop: Option<bool>,
}

/// Primary-verified Windows 11 Task View top-level window classifier:
/// - Keeps visible, minimized, and other-virtual-desktop windows (`DWM_CLOAKED_SHELL` when `!on_current_desktop`).
/// - Rejects `DWM_CLOAKED_APP` / `DWM_CLOAKED_INHERITED`, tool/noactivate windows (unless `WS_EX_APPWINDOW`),
///   owned secondary popups, transparent click-through overlays, and Windows shell chrome.
pub fn is_task_view_window(c: &TaskWindowCandidate<'_>) -> bool {
    if !c.is_visible || c.title.trim().is_empty() {
        return false;
    }
    if matches!(
        c.class_name,
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "Windows.UI.Core.CoreWindow"
            | "DummyDWMListenerWindow"
            | "EdgeUiInputTopWndClass"
            | "ApplicationManager_ImmersiveShellWindow"
    ) {
        return false;
    }
    let is_app_window = (c.ex_style & EX_APPWINDOW) != 0;
    if (c.ex_style & EX_LAYERED) != 0 && (c.ex_style & EX_TRANSPARENT) != 0 {
        return false;
    }
    if !is_app_window && (c.ex_style & EX_TOOLWINDOW) != 0 {
        return false;
    }
    if !is_app_window && (c.ex_style & EX_NOACTIVATE) != 0 {
        return false;
    }
    if !is_app_window && c.has_owner && !c.is_root_owner_popup {
        return false;
    }
    if (c.cloaked_flags & (DWM_CLOAKED_APP | DWM_CLOAKED_INHERITED)) != 0 {
        return false;
    }
    if (c.cloaked_flags & DWM_CLOAKED_SHELL) != 0 {
        // Keep shell-cloaked windows ONLY when confirmed to belong to another virtual desktop.
        return c.on_current_desktop == Some(false);
    }
    true
}

/// 3-tier app identity resolution:
///   1. Window `PKEY_AppUserModel_ID`
///   2. Process `GetApplicationUserModelId`
///   3. Normalized executable filename from `QueryFullProcessImageNameW`
pub fn resolve_app_identity(
    window_aumid: Option<&str>,
    process_aumid: Option<&str>,
    exe_path: Option<&str>,
) -> (String, String, String) {
    let exe_name = exe_path
        .and_then(|p| p.rsplit(['\\', '/']).next())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("unknown")
        .to_string();

    let clean_w = window_aumid.map(str::trim).filter(|s| !s.is_empty());
    let clean_p = process_aumid.map(str::trim).filter(|s| !s.is_empty());

    let app_id = if let Some(a) = clean_w {
        a.to_ascii_lowercase()
    } else if let Some(a) = clean_p {
        a.to_ascii_lowercase()
    } else if exe_name != "unknown" {
        exe_name.to_ascii_lowercase()
    } else {
        "unknown".into()
    };

    let app_name = friendly_app_name(clean_w.or(clean_p), &exe_name);
    (app_id, app_name, exe_name)
}

fn friendly_app_name(aumid: Option<&str>, exe_name: &str) -> String {
    let exe_low = exe_name.to_ascii_lowercase();
    let known = match exe_low.as_str() {
        "chrome.exe" => Some("Google Chrome"),
        "msedge.exe" => Some("Microsoft Edge"),
        "firefox.exe" => Some("Mozilla Firefox"),
        "code.exe" => Some("Visual Studio Code"),
        "windowsterminal.exe" => Some("Windows Terminal"),
        "explorer.exe" => Some("File Explorer"),
        "notepad.exe" => Some("Notepad"),
        "slack.exe" => Some("Slack"),
        "discord.exe" => Some("Discord"),
        "spotify.exe" => Some("Spotify"),
        "winword.exe" => Some("Microsoft Word"),
        "excel.exe" => Some("Microsoft Excel"),
        "powerpnt.exe" => Some("Microsoft PowerPoint"),
        "outlook.exe" | "olk.exe" => Some("Microsoft Outlook"),
        "calculatorapp.exe" => Some("Calculator"),
        "systemsettings.exe" => Some("Windows Settings"),
        _ => None,
    };
    if let Some(name) = known {
        return name.into();
    }
    if let Some(raw) = aumid {
        let base = raw.split('!').next().unwrap_or(raw);
        let without_pub = base.split('_').next().unwrap_or(base);
        let tail = without_pub.rsplit('.').next().unwrap_or(without_pub).trim();
        if !tail.is_empty() && !tail.eq_ignore_ascii_case("app") {
            return tail.to_string();
        }
    }
    let stem = exe_name
        .strip_suffix(".exe")
        .or_else(|| exe_name.strip_suffix(".EXE"))
        .unwrap_or(exe_name)
        .trim();
    if stem.is_empty() {
        "Unknown App".into()
    } else {
        stem.to_string()
    }
}

impl WindowInventory {
    pub fn from_windows(windows: Vec<TaskWindow>, mut uncertainty: Vec<String>) -> Self {
        let mut by_app: BTreeMap<String, AppGroup> = BTreeMap::new();
        let mut current_desktop_windows = 0usize;
        let mut other_desktop_windows = 0usize;
        let mut minimized_windows = 0usize;
        let mut uipi_blocked_windows = 0usize;

        for w in &windows {
            if w.on_current_desktop {
                current_desktop_windows += 1;
            } else {
                other_desktop_windows += 1;
            }
            if w.minimized {
                minimized_windows += 1;
            }
            if w.access != WindowAccess::Full {
                uipi_blocked_windows += 1;
            }
            let entry = by_app.entry(w.app_id.clone()).or_insert_with(|| AppGroup {
                app_id: w.app_id.clone(),
                app_name: w.app_name.clone(),
                window_count: 0,
                minimized_count: 0,
                other_desktop_count: 0,
                uipi_blocked_count: 0,
                titles: Vec::new(),
            });
            entry.window_count += 1;
            if w.minimized {
                entry.minimized_count += 1;
            }
            if !w.on_current_desktop {
                entry.other_desktop_count += 1;
            }
            if w.access != WindowAccess::Full {
                entry.uipi_blocked_count += 1;
            }
            entry.titles.push(w.title.clone());
        }

        if uipi_blocked_windows > 0 {
            uncertainty.push(format!(
                "{uipi_blocked_windows} window(s) run at elevated/restricted integrity (UIPI read-only); app metadata or UI inspection may be partial"
            ));
        }

        let mut apps: Vec<AppGroup> = by_app.into_values().collect();
        apps.sort_by(|a, b| {
            b.window_count
                .cmp(&a.window_count)
                .then_with(|| a.app_name.to_ascii_lowercase().cmp(&b.app_name.to_ascii_lowercase()))
        });

        Self {
            total_windows: windows.len(),
            total_apps: apps.len(),
            current_desktop_windows,
            other_desktop_windows,
            minimized_windows,
            uipi_blocked_windows,
            scope: "top-level user windows across all virtual desktops (visible + minimized), excluding tool/system/app-cloaked windows".into(),
            uncertainty,
            apps,
            windows,
        }
    }

    pub fn format_prompt(&self) -> String {
        let mut out = format!(
            "<open_windows scope=\"{}\" total_windows=\"{}\" total_apps=\"{}\" current_desktop=\"{}\" other_desktops=\"{}\" minimized=\"{}\" uipi_restricted=\"{}\">\n",
            self.scope,
            self.total_windows,
            self.total_apps,
            self.current_desktop_windows,
            self.other_desktop_windows,
            self.minimized_windows,
            self.uipi_blocked_windows
        );
        for app in &self.apps {
            let mut flags = Vec::new();
            if app.minimized_count > 0 {
                flags.push(format!("{} minimized", app.minimized_count));
            }
            if app.other_desktop_count > 0 {
                flags.push(format!("{} on other desktop", app.other_desktop_count));
            }
            if app.uipi_blocked_count > 0 {
                flags.push(format!("{} UIPI-restricted", app.uipi_blocked_count));
            }
            let suffix = if flags.is_empty() {
                String::new()
            } else {
                format!(" [{}]", flags.join(", "))
            };
            out.push_str(&format!(
                "- {} ({} window{}){}: ",
                app.app_name,
                app.window_count,
                if app.window_count == 1 { "" } else { "s" },
                suffix
            ));
            let preview_titles: Vec<String> = app
                .titles
                .iter()
                .map(|t| {
                    let s: String = t.chars().take(64).collect();
                    format!("\"{s}\"")
                })
                .collect();
            out.push_str(&preview_titles.join("; "));
            out.push('\n');
        }
        for note in &self.uncertainty {
            out.push_str(&format!("uncertainty: {note}\n"));
        }
        out.push_str("</open_windows>");
        out
    }
}

pub trait Platform: Send + Sync {
    fn virtual_screen_rect(&self) -> Rect;
    fn window_info(&self, hwnd: i64) -> WindowInfo;
    fn occluding_rects(&self, target_hwnd: i64, ignore_hwnd: i64) -> Vec<Rect>;
    fn monitor_work_area(&self, rect: Rect) -> Rect;
    fn list_visible_windows(&self, ignore_hwnd: i64) -> Vec<VisibleWindow>;
    fn foreground_window(&self) -> Option<i64>;
    fn sample_visual_busy_grid(&self, work_area: Rect) -> Option<BusyGrid>;

    /// Full Task View-equivalent window & app inventory (visible + minimized + other virtual desktops).
    fn task_window_inventory(&self, ignore_hwnd: i64) -> WindowInventory {
        let wins = self
            .list_visible_windows(ignore_hwnd)
            .into_iter()
            .map(|w| TaskWindow {
                hwnd: w.hwnd,
                title: w.title,
                rect: w.rect,
                pid: 0,
                app_id: "unknown".into(),
                app_name: "Unknown App".into(),
                exe_name: "unknown".into(),
                minimized: false,
                on_current_desktop: true,
                cloaked_flags: 0,
                access: WindowAccess::MetadataRestricted,
            })
            .collect();
        WindowInventory::from_windows(
            wins,
            vec!["Platform stub reports currently visible windows only".into()],
        )
    }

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_view_classifier_handles_cloaking_bitmask_toolwindows_and_other_desktops() {
        let base = TaskWindowCandidate {
            is_visible: true,
            title: "Editor - main.rs",
            class_name: "Chrome_WidgetWin_1",
            ex_style: 0,
            has_owner: false,
            is_root_owner_popup: false,
            cloaked_flags: 0,
            on_current_desktop: Some(true),
        };
        assert!(is_task_view_window(&base));

        // Suspended UWP (DWM_CLOAKED_APP) -> rejected
        let mut c = base.clone();
        c.cloaked_flags = DWM_CLOAKED_APP;
        assert!(!is_task_view_window(&c));

        // Inherited cloak -> rejected
        let mut c = base.clone();
        c.cloaked_flags = DWM_CLOAKED_INHERITED;
        assert!(!is_task_view_window(&c));

        // Shell-cloaked on CURRENT desktop (Start/Widgets) -> rejected
        let mut c = base.clone();
        c.cloaked_flags = DWM_CLOAKED_SHELL;
        c.on_current_desktop = Some(true);
        assert!(!is_task_view_window(&c));

        // Shell-cloaked on OTHER virtual desktop -> KEPT!
        let mut c = base.clone();
        c.cloaked_flags = DWM_CLOAKED_SHELL;
        c.on_current_desktop = Some(false);
        assert!(is_task_view_window(&c));

        // Tool window -> rejected unless WS_EX_APPWINDOW
        let mut c = base.clone();
        c.ex_style = EX_TOOLWINDOW;
        assert!(!is_task_view_window(&c));
        c.ex_style = EX_TOOLWINDOW | EX_APPWINDOW;
        assert!(is_task_view_window(&c));

        // Shell tray / Progman -> rejected
        let mut c = base.clone();
        c.class_name = "Shell_TrayWnd";
        assert!(!is_task_view_window(&c));
    }

    #[test]
    fn window_inventory_groups_apps_by_aumid_without_truncation_and_reports_uncertainty() {
        let mut wins = Vec::new();
        // 12 Chrome windows + 3 VS Code windows (1 minimized, 1 other desktop) + 1 elevated Admin terminal
        for i in 0..12 {
            let (app_id, app_name, exe) = resolve_app_identity(
                Some("Chrome"),
                None,
                Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
            );
            wins.push(TaskWindow {
                hwnd: 100 + i,
                title: format!("Chrome Tab Group {i}"),
                rect: [0, 0, 1200, 800],
                pid: 1000,
                app_id,
                app_name,
                exe_name: exe,
                minimized: i % 4 == 0,
                on_current_desktop: i < 10,
                cloaked_flags: if i < 10 { 0 } else { DWM_CLOAKED_SHELL },
                access: WindowAccess::Full,
            });
        }
        for i in 0..3 {
            let (app_id, app_name, exe) = resolve_app_identity(
                None,
                None,
                Some(r"C:\Users\user\AppData\Local\Programs\Microsoft VS Code\Code.exe"),
            );
            wins.push(TaskWindow {
                hwnd: 200 + i,
                title: format!("Workspace {i} - Visual Studio Code"),
                rect: [0, 0, 1400, 900],
                pid: 2000 + i as u32,
                app_id,
                app_name,
                exe_name: exe,
                minimized: i == 1,
                on_current_desktop: i != 2,
                cloaked_flags: if i == 2 { DWM_CLOAKED_SHELL } else { 0 },
                access: WindowAccess::Full,
            });
        }
        let (app_id, app_name, exe) = resolve_app_identity(
            Some("Microsoft.WindowsTerminal_8wekyb3d8bbwe!App"),
            None,
            Some(r"C:\Program Files\WindowsApps\WindowsTerminal.exe"),
        );
        wins.push(TaskWindow {
            hwnd: 300,
            title: "Administrator: PowerShell".into(),
            rect: [0, 0, 900, 600],
            pid: 3000,
            app_id,
            app_name,
            exe_name: exe,
            minimized: false,
            on_current_desktop: true,
            cloaked_flags: 0,
            access: WindowAccess::ReadOnlyUipiBlocked,
        });

        let inv = WindowInventory::from_windows(wins, Vec::new());
        assert_eq!(inv.total_windows, 16);
        assert_eq!(inv.total_apps, 3);
        assert_eq!(inv.other_desktop_windows, 3);
        assert_eq!(inv.minimized_windows, 4);
        assert_eq!(inv.uipi_blocked_windows, 1);
        assert!(!inv.uncertainty.is_empty());

        let prompt = inv.format_prompt();
        assert!(prompt.contains("total_windows=\"16\""));
        assert!(prompt.contains("total_apps=\"3\""));
        assert!(prompt.contains("Google Chrome (12 windows)"));
        assert!(prompt.contains("Visual Studio Code (3 windows)"));
        assert!(prompt.contains("Windows Terminal (1 window)"));
        assert!(prompt.contains("UIPI"));
    }
}
