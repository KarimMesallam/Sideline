//! Persistent user-adjustable visual & behavior configuration.
//! Stored at `%APPDATA%\sideline\config.json` (Windows) or
//! `~/.config/sideline/config.json` (macOS/Linux).

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

pub const CONFIG_SCHEMA_VERSION: u32 = 2;
pub const DEFAULT_QUICK_ASK_HOTKEY: &str = "Ctrl+Shift+Space";
pub const CLEAR_SCREEN_HOTKEY: &str = "Ctrl+Alt+X";
pub const PANIC_WIPE_HOTKEY: &str = "Ctrl+Alt+P";

/// Win32 modifier bit flags (matches `MOD_ALT/CONTROL/SHIFT/WIN`).
pub const HK_MOD_ALT: u32 = 0x0001;
pub const HK_MOD_CONTROL: u32 = 0x0002;
pub const HK_MOD_SHIFT: u32 = 0x0004;
pub const HK_MOD_WIN: u32 = 0x0008;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedHotkey {
    pub modifiers: u32,
    pub vk: u32,
    pub canonical: String,
}

/// Parses and normalizes a shortcut string like `"Ctrl+Shift+Space"` or `"alt+shift+k"`.
/// Requires at least one modifier key and rejects collision with Sideline's clear hotkey.
pub fn parse_hotkey(spec: &str) -> Result<ParsedHotkey, String> {
    let mut modifiers = 0u32;
    let mut key_part: Option<(u32, String)> = None;

    for raw_tok in spec.split('+') {
        let tok = raw_tok.trim();
        if tok.is_empty() {
            continue;
        }
        match tok.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => modifiers |= HK_MOD_CONTROL,
            "alt" | "option" => modifiers |= HK_MOD_ALT,
            "shift" => modifiers |= HK_MOD_SHIFT,
            "win" | "super" | "meta" | "cmd" => modifiers |= HK_MOD_WIN,
            other => {
                if key_part.is_some() {
                    return Err(format!("shortcut has multiple main keys: '{spec}'"));
                }
                let parsed = parse_main_vk(other)
                    .ok_or_else(|| format!("unsupported key '{tok}' in shortcut '{spec}'"))?;
                key_part = Some(parsed);
            }
        }
    }

    if modifiers == 0 {
        return Err("shortcut must include at least one modifier (Ctrl, Alt, Shift, or Win)".into());
    }
    let (vk, key_label) = key_part.ok_or_else(|| "shortcut is missing a main key".to_string())?;

    let mut parts: Vec<&str> = Vec::new();
    if (modifiers & HK_MOD_CONTROL) != 0 {
        parts.push("Ctrl");
    }
    if (modifiers & HK_MOD_ALT) != 0 {
        parts.push("Alt");
    }
    if (modifiers & HK_MOD_SHIFT) != 0 {
        parts.push("Shift");
    }
    if (modifiers & HK_MOD_WIN) != 0 {
        parts.push("Win");
    }
    parts.push(&key_label);
    let canonical = parts.join("+");

    if canonical.eq_ignore_ascii_case(CLEAR_SCREEN_HOTKEY) {
        return Err(format!("'{canonical}' is reserved for Sideline Clear Screen"));
    }
    if canonical.eq_ignore_ascii_case(PANIC_WIPE_HOTKEY) {
        return Err(format!("'{canonical}' is reserved for Sideline Panic Pause & Wipe"));
    }

    Ok(ParsedHotkey {
        modifiers,
        vk,
        canonical,
    })
}

fn parse_main_vk(lower: &str) -> Option<(u32, String)> {
    if lower.len() == 1 {
        let b = lower.as_bytes()[0];
        if b.is_ascii_lowercase() {
            let up = b.to_ascii_uppercase();
            return Some((up as u32, (up as char).to_string()));
        }
        if b.is_ascii_digit() {
            return Some((b as u32, (b as char).to_string()));
        }
        return match b as char {
            '/' => Some((0xBF, "/".into())),
            '.' => Some((0xBE, ".".into())),
            ',' => Some((0xBC, ",".into())),
            ';' => Some((0xBA, ";".into())),
            '\'' => Some((0xDE, "'".into())),
            '[' => Some((0xDB, "[".into())),
            ']' => Some((0xDD, "]".into())),
            '-' => Some((0xBD, "-".into())),
            '=' => Some((0xBB, "=".into())),
            '`' => Some((0xC0, "`".into())),
            _ => None,
        };
    }
    match lower {
        "space" | "spacebar" => Some((0x20, "Space".into())),
        "enter" | "return" => Some((0x0D, "Enter".into())),
        "tab" => Some((0x09, "Tab".into())),
        "esc" | "escape" => Some((0x1B, "Esc".into())),
        "backspace" | "back" => Some((0x08, "Backspace".into())),
        _ if lower.starts_with('f') => {
            let n: u32 = lower[1..].parse().ok()?;
            if (1..=12).contains(&n) {
                Some((0x6F + n, format!("F{n}")))
            } else {
                None
            }
        }
        _ => None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct ConsentConfig {
    pub always_on_consented: bool,
    pub mic_consented: bool,
    pub loopback_consented: bool,
    pub hosted_cloud_opt_in: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VisualConfig {
    pub schema_version: u32,
    pub onboarding_completed: bool,
    pub font_family: String,
    pub font_size: f32,
    pub theme: String,
    pub exclude_from_capture: bool,
    pub sense_mode: String,
    pub quick_ask_hotkey: String,
    pub card_opacity: u8,
    pub curve_strength: f32,
    pub entrance_ms: u32,
    pub pulse_enabled: bool,
    pub stream_cps: f32,
    pub gutter: i32,
    pub max_card_width: i32,
    pub port: u16,
    pub consent: ConsentConfig,
    pub privacy_exclusions: Vec<String>,
}

impl Default for VisualConfig {
    fn default() -> Self {
        Self {
            schema_version: CONFIG_SCHEMA_VERSION,
            onboarding_completed: false,
            font_family: "Segoe UI".into(),
            font_size: 24.0,
            theme: "obsidian".into(),
            // Debug/QA default: keep overlay visible in screenshots during active debugging.
            // PRODUCTION READINESS REQUIREMENT: restore default to `true` before public release.
            exclude_from_capture: false,
            // Consent-first boot: fresh installs start On-Demand until Always-On is explicitly opted in.
            sense_mode: "on_demand".into(),
            quick_ask_hotkey: DEFAULT_QUICK_ASK_HOTKEY.into(),
            card_opacity: 238,
            curve_strength: 0.16,
            entrance_ms: 240,
            pulse_enabled: true,
            stream_cps: 34.0,
            gutter: 14,
            max_card_width: 520,
            port: 18901,
            consent: ConsentConfig::default(),
            privacy_exclusions: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ConfigPatch {
    pub onboarding_completed: Option<bool>,
    pub font_family: Option<String>,
    pub font_size: Option<f32>,
    pub theme: Option<String>,
    pub exclude_from_capture: Option<bool>,
    pub sense_mode: Option<String>,
    pub quick_ask_hotkey: Option<String>,
    pub card_opacity: Option<u8>,
    pub curve_strength: Option<f32>,
    pub entrance_ms: Option<u32>,
    pub pulse_enabled: Option<bool>,
    pub stream_cps: Option<f32>,
    pub gutter: Option<i32>,
    pub max_card_width: Option<i32>,
    pub always_on_consented: Option<bool>,
    pub mic_consented: Option<bool>,
    pub loopback_consented: Option<bool>,
    pub hosted_cloud_opt_in: Option<bool>,
    pub privacy_exclusions: Option<Vec<String>>,
    pub persist: Option<bool>,
}

impl VisualConfig {
    pub fn clamp(mut self) -> Self {
        let fam = self.font_family.trim().to_string();
        self.font_family = if fam.is_empty() { "Segoe UI".into() } else { fam };
        self.theme = match self.theme.trim().to_ascii_lowercase().as_str() {
            "frost" | "minimal" | "contrast" => self.theme.trim().to_ascii_lowercase(),
            _ => "obsidian".into(),
        };
        self.sense_mode = match self.sense_mode.trim().to_ascii_lowercase().as_str() {
            "on_demand" | "ondemand" | "off" => "on_demand".into(),
            _ => "always_on".into(),
        };
        self.quick_ask_hotkey = match parse_hotkey(&self.quick_ask_hotkey) {
            Ok(p) => p.canonical,
            Err(_) => DEFAULT_QUICK_ASK_HOTKEY.into(),
        };
        self.font_size = self.font_size.clamp(12.0, 72.0);
        self.card_opacity = self.card_opacity.clamp(110, 255);
        self.curve_strength = self.curve_strength.clamp(0.0, 0.40);
        self.entrance_ms = self.entrance_ms.clamp(0, 800);
        self.stream_cps = self.stream_cps.clamp(0.0, 240.0);
        self.gutter = self.gutter.clamp(6, 64);
        self.max_card_width = self.max_card_width.clamp(240, 1400);
        let mut clean_ex: Vec<String> = self
            .privacy_exclusions
            .iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        clean_ex.sort();
        clean_ex.dedup();
        self.privacy_exclusions = clean_ex;
        self
    }

    pub fn apply_patch(&mut self, patch: &ConfigPatch) {
        if let Some(v) = patch.onboarding_completed {
            self.onboarding_completed = v;
        }
        if let Some(ref v) = patch.font_family {
            self.font_family = v.clone();
        }
        if let Some(v) = patch.font_size {
            self.font_size = v;
        }
        if let Some(ref v) = patch.theme {
            self.theme = v.clone();
        }
        if let Some(v) = patch.exclude_from_capture {
            self.exclude_from_capture = v;
        }
        if let Some(ref v) = patch.sense_mode {
            self.sense_mode = v.clone();
        }
        if let Some(ref v) = patch.quick_ask_hotkey {
            self.quick_ask_hotkey = v.clone();
        }
        if let Some(v) = patch.card_opacity {
            self.card_opacity = v;
        }
        if let Some(v) = patch.curve_strength {
            self.curve_strength = v;
        }
        if let Some(v) = patch.entrance_ms {
            self.entrance_ms = v;
        }
        if let Some(v) = patch.pulse_enabled {
            self.pulse_enabled = v;
        }
        if let Some(v) = patch.stream_cps {
            self.stream_cps = v;
        }
        if let Some(v) = patch.gutter {
            self.gutter = v;
        }
        if let Some(v) = patch.max_card_width {
            self.max_card_width = v;
        }
        if let Some(v) = patch.always_on_consented {
            self.consent.always_on_consented = v;
        }
        if let Some(v) = patch.mic_consented {
            self.consent.mic_consented = v;
        }
        if let Some(v) = patch.loopback_consented {
            self.consent.loopback_consented = v;
        }
        if let Some(v) = patch.hosted_cloud_opt_in {
            self.consent.hosted_cloud_opt_in = v;
        }
        if let Some(ref v) = patch.privacy_exclusions {
            self.privacy_exclusions = v.clone();
        }
        *self = self.clone().clamp();
    }

    pub fn default_path() -> PathBuf {
        if let Ok(appdata) = std::env::var("APPDATA") {
            return PathBuf::from(appdata).join("sideline").join("config.json");
        }
        if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
            return PathBuf::from(xdg).join("sideline").join("config.json");
        }
        let home = std::env::var("HOME").unwrap_or_else(|_| ".".into());
        PathBuf::from(home).join(".config").join("sideline").join("config.json")
    }

    /// Strictly read-only config loader (used by `sideline doctor` — zero disk writes or `.bak` side effects).
    pub fn load_readonly(path: &Path) -> Self {
        fs::read_to_string(path)
            .ok()
            .and_then(|raw| serde_json::from_str::<VisualConfig>(&raw).ok())
            .map(VisualConfig::clamp)
            .unwrap_or_default()
    }

    pub fn load_from(path: &Path) -> Self {
        let Ok(raw) = fs::read_to_string(path) else {
            return Self::default();
        };
        let parsed_val = match serde_json::from_str::<serde_json::Value>(&raw) {
            Ok(v) => v,
            Err(_) => {
                // Preserve corrupt file for support/recovery before falling back to safe defaults
                let bak = path.with_extension("json.corrupt.bak");
                let _ = fs::write(&bak, &raw);
                return Self::default();
            }
        };
        let disk_ver = parsed_val
            .get("schema_version")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(1) as u32;
        let mut cfg = match serde_json::from_value::<VisualConfig>(parsed_val) {
            Ok(c) => c.clamp(),
            Err(_) => {
                // Mistyped field in valid JSON: preserve backup and do NOT overwrite user's file with blank defaults!
                let bak = path.with_extension("json.corrupt.bak");
                let _ = fs::write(&bak, &raw);
                return Self::default();
            }
        };
        if disk_ver < CONFIG_SCHEMA_VERSION {
            let bak = path.with_extension(format!("json.v{disk_ver}.bak"));
            if !bak.exists() {
                let _ = fs::write(&bak, &raw);
            }
            cfg.schema_version = CONFIG_SCHEMA_VERSION;
            let _ = cfg.save_to(path);
        }
        cfg
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        let tmp = path.with_extension("json.tmp");
        fs::write(&tmp, json)?;
        fs::rename(tmp, path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_enforces_safe_ranges() {
        let mut cfg = VisualConfig::default();
        cfg.apply_patch(&ConfigPatch {
            font_size: Some(99.0),
            card_opacity: Some(10),
            curve_strength: Some(-5.0),
            stream_cps: Some(999.0),
            ..Default::default()
        });
        assert_eq!(cfg.font_size, 72.0);
        assert_eq!(cfg.card_opacity, 110);
        assert_eq!(cfg.curve_strength, 0.0);
        assert_eq!(cfg.stream_cps, 240.0);
    }

    #[test]
    fn roundtrip_save_and_load() {
        let dir = std::env::temp_dir().join(format!("so-cfg-test-{}", std::process::id()));
        let path = dir.join("config.json");
        let cfg = VisualConfig {
            font_size: 16.5,
            stream_cps: 42.0,
            pulse_enabled: false,
            ..Default::default()
        };
        cfg.save_to(&path).expect("save config");

        let loaded = VisualConfig::load_from(&path);
        assert_eq!(loaded, cfg);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn corrupt_config_falls_back_to_default() {
        let dir = std::env::temp_dir().join(format!("so-cfg-bad-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("config.json");
        fs::write(&path, "{not valid json").unwrap();
        assert_eq!(VisualConfig::load_from(&path), VisualConfig::default());
        assert!(path.with_extension("json.corrupt.bak").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn schema_migration_backs_up_v1_config_and_upgrades_to_v2() {
        let dir = std::env::temp_dir().join(format!("so-cfg-mig-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("config.json");
        let legacy = r#"{"font_size": 20.0, "theme": "frost"}"#;
        fs::write(&path, legacy).unwrap();

        let loaded = VisualConfig::load_from(&path);
        assert_eq!(loaded.schema_version, CONFIG_SCHEMA_VERSION);
        assert_eq!(loaded.font_size, 20.0);
        assert_eq!(loaded.theme, "frost");
        let bak = path.with_extension("json.v1.bak");
        assert!(bak.exists(), "expected v1 backup file");
        assert_eq!(fs::read_to_string(&bak).unwrap(), legacy);
        // Migrated file on disk now carries schema_version == 2
        let disk_raw = fs::read_to_string(&path).unwrap();
        assert!(disk_raw.contains("\"schema_version\": 2"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn hotkey_parser_normalizes_valid_and_rejects_invalid_or_reserved() {
        let p = parse_hotkey("shift + ctrl + space").unwrap();
        assert_eq!(p.canonical, "Ctrl+Shift+Space");
        assert_eq!(p.modifiers, HK_MOD_CONTROL | HK_MOD_SHIFT);
        assert_eq!(p.vk, 0x20);

        let p2 = parse_hotkey("alt+shift+k").unwrap();
        assert_eq!(p2.canonical, "Alt+Shift+K");
        assert_eq!(p2.modifiers, HK_MOD_ALT | HK_MOD_SHIFT);
        assert_eq!(p2.vk, b'K' as u32);

        let p3 = parse_hotkey("ctrl+f9").unwrap();
        assert_eq!(p3.canonical, "Ctrl+F9");
        assert_eq!(p3.vk, 0x78);

        assert!(parse_hotkey("Space").is_err());
        assert!(parse_hotkey("Ctrl+Alt+X").is_err());
        assert!(parse_hotkey("Ctrl+NopeKey").is_err());

        // Missing quick_ask_hotkey in old config.json preserves default Ctrl+Shift+Space
        let dir = std::env::temp_dir().join(format!("so-cfg-hk-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("config.json");
        fs::write(&path, r#"{"font_size": 24.0}"#).unwrap();
        assert_eq!(VisualConfig::load_from(&path).quick_ask_hotkey, "Ctrl+Shift+Space");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn exclude_from_capture_debug_default_and_persistence() {
        let dir = std::env::temp_dir().join(format!("so-cfg-cap-{}", std::process::id()));
        let path = dir.join("config.json");
        let cfg = VisualConfig::default();
        assert!(!cfg.exclude_from_capture);
        cfg.save_to(&path).expect("save config");
        assert!(!VisualConfig::load_from(&path).exclude_from_capture);

        let mut cfg_on = cfg.clone();
        cfg_on.apply_patch(&ConfigPatch {
            exclude_from_capture: Some(true),
            ..Default::default()
        });
        cfg_on.save_to(&path).expect("save toggled config");
        assert!(VisualConfig::load_from(&path).exclude_from_capture);

        cfg_on.apply_patch(&ConfigPatch {
            exclude_from_capture: Some(false),
            ..Default::default()
        });
        cfg_on.save_to(&path).expect("save unchecked config");
        assert!(!VisualConfig::load_from(&path).exclude_from_capture);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn consent_first_defaults_reserve_panic_hotkey_and_clean_exclusions() {
        let cfg = VisualConfig::default();
        assert_eq!(cfg.sense_mode, "on_demand");
        assert!(!cfg.consent.always_on_consented);
        assert!(!cfg.consent.mic_consented);
        assert!(!cfg.consent.loopback_consented);
        assert!(!cfg.consent.hosted_cloud_opt_in);
        assert!(parse_hotkey("Ctrl+Alt+P").is_err());

        let mut cfg2 = VisualConfig::default();
        cfg2.apply_patch(&ConfigPatch {
            privacy_exclusions: Some(vec![" Bank ".into(), "bank".into(), "".into(), "QuickBooks".into()]),
            ..Default::default()
        });
        assert_eq!(cfg2.privacy_exclusions, vec!["bank".to_string(), "quickbooks".to_string()]);
    }
}
