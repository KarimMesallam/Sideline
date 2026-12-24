//! Persistent user-adjustable visual & behavior configuration.
//! Stored at `%APPDATA%\sideline\config.json` (Windows) or
//! `~/.config/sideline/config.json` (macOS/Linux).

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct VisualConfig {
    pub font_family: String,
    pub font_size: f32,
    pub theme: String,
    pub exclude_from_capture: bool,
    pub sense_mode: String,
    pub card_opacity: u8,
    pub curve_strength: f32,
    pub entrance_ms: u32,
    pub pulse_enabled: bool,
    pub stream_cps: f32,
    pub gutter: i32,
    pub max_card_width: i32,
    pub port: u16,
}

impl Default for VisualConfig {
    fn default() -> Self {
        Self {
            font_family: "Segoe UI".into(),
            font_size: 24.0,
            theme: "obsidian".into(),
            exclude_from_capture: true,
            sense_mode: "always_on".into(),
            card_opacity: 238,
            curve_strength: 0.16,
            entrance_ms: 240,
            pulse_enabled: true,
            stream_cps: 34.0,
            gutter: 14,
            max_card_width: 520,
            port: 18901,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ConfigPatch {
    pub font_family: Option<String>,
    pub font_size: Option<f32>,
    pub theme: Option<String>,
    pub exclude_from_capture: Option<bool>,
    pub sense_mode: Option<String>,
    pub card_opacity: Option<u8>,
    pub curve_strength: Option<f32>,
    pub entrance_ms: Option<u32>,
    pub pulse_enabled: Option<bool>,
    pub stream_cps: Option<f32>,
    pub gutter: Option<i32>,
    pub max_card_width: Option<i32>,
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
        self.font_size = self.font_size.clamp(12.0, 72.0);
        self.card_opacity = self.card_opacity.clamp(110, 255);
        self.curve_strength = self.curve_strength.clamp(0.0, 0.40);
        self.entrance_ms = self.entrance_ms.clamp(0, 800);
        self.stream_cps = self.stream_cps.clamp(0.0, 240.0);
        self.gutter = self.gutter.clamp(6, 64);
        self.max_card_width = self.max_card_width.clamp(240, 1400);
        self
    }

    pub fn apply_patch(&mut self, patch: &ConfigPatch) {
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

    pub fn load_from(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(raw) => serde_json::from_str::<VisualConfig>(&raw)
                .map(VisualConfig::clamp)
                .unwrap_or_default(),
            Err(_) => Self::default(),
        }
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
        let _ = fs::remove_dir_all(&dir);
    }
}
