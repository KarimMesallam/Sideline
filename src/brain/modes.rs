//! Composable Declarative Mode Profile Engine (100x Skydive customization).
//!
//! Ships with 6 built-in profiles (Ambient Assistant, Meeting Copilot, Desktop Co-Pilot,
//! Learning / Tutor, Focus / Watch, Agent / MCP) + unlimited custom user profiles and
//! foreground-app auto-switching with hard privacy/silence invariants.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ModeProfile {
    pub id: String,
    pub name: String,
    pub description: String,
    pub auto_activate_apps: Vec<String>,
    pub sense_mode: String,              // "always_on" | "on_demand"
    pub audio_in: String,                // "wake_word" | "mic_and_loopback" | "continuous" | "hotkey_only" | "off"
    pub audio_out: String,               // "visual_only" | "voice_and_visual"
    pub force_exclude_from_capture: bool,
    pub proactivity: String,             // "off" | "quiet" | "helpful" | "socratic"
    pub overlay_position: String,        // "auto" | "bottom-right" | "top-right" | ...
    pub persona: String,
}

impl Default for ModeProfile {
    fn default() -> Self {
        Self {
            id: "custom".into(),
            name: "Custom Mode".into(),
            description: "User-defined Sideline companion profile.".into(),
            auto_activate_apps: Vec::new(),
            sense_mode: "always_on".into(),
            audio_in: "wake_word".into(),
            audio_out: "visual_only".into(),
            force_exclude_from_capture: false,
            proactivity: "quiet".into(),
            overlay_position: "auto".into(),
            persona: "Be concise, accurate, and directly helpful on screen.".into(),
        }
    }
}

pub fn builtin_modes() -> Vec<ModeProfile> {
    vec![
        ModeProfile {
            id: "ambient".into(),
            name: "Ambient Assistant".into(),
            description: "Always-On screen memory, 'Sideline' wake word, and quiet visual nudges on idle.".into(),
            auto_activate_apps: Vec::new(),
            sense_mode: "always_on".into(),
            audio_in: "wake_word".into(),
            audio_out: "visual_only".into(),
            force_exclude_from_capture: false,
            proactivity: "quiet".into(),
            overlay_position: "auto".into(),
            persona: "Talk naturally like a warm, sharp, genuinely helpful friend sitting beside the user. Answer directly without robotic self-intros, keep text crisp and easy to scan, and point to screen elements only when asked or clearly helpful.".into(),
        },
        ModeProfile {
            id: "meeting".into(),
            name: "Meeting Copilot".into(),
            description: "Local mic + system loopback audio (zero call bots), forced silent & hidden from screen sharing.".into(),
            auto_activate_apps: vec![
                "zoom".into(),
                "microsoft teams".into(),
                "ms-teams".into(),
                "meet.google".into(),
                "google meet".into(),
                "huddle".into(),
            ],
            sense_mode: "always_on".into(),
            audio_in: "mic_and_loopback".into(),
            audio_out: "visual_only".into(), // hard invariant: never speaks aloud during calls!
            force_exclude_from_capture: true, // hard invariant: never leaks on shared screen!
            proactivity: "helpful".into(),
            overlay_position: "bottom-right".into(),
            persona: "You are an ultra-concise silent meeting wingman. Give 1-line factual answers, talking points, or context pulled from the user's screen and live transcript. Never verbose.".into(),
        },
        ModeProfile {
            id: "copilot".into(),
            name: "Desktop Co-Pilot".into(),
            description: "Skydive-style live multi-turn guidance with step-by-step spatial pointers.".into(),
            auto_activate_apps: Vec::new(),
            sense_mode: "always_on".into(),
            audio_in: "continuous".into(),
            audio_out: "voice_and_visual".into(),
            force_exclude_from_capture: false,
            proactivity: "helpful".into(),
            overlay_position: "auto".into(),
            persona: "Guide the user step-by-step through the UI on screen. Emit exact `pointers` with normalized [u, v] coordinates for the next button/control to click, plus 1 concise bubble.".into(),
        },
        ModeProfile {
            id: "tutor".into(),
            name: "Learning / Tutor".into(),
            description: "Socratic hint-first study companion for videos, PDFs, codebases, and new apps.".into(),
            auto_activate_apps: vec![
                "coursera".into(),
                "udemy".into(),
                "khan academy".into(),
                "arxiv".into(),
            ],
            sense_mode: "always_on".into(),
            audio_in: "mic_and_loopback".into(),
            audio_out: "visual_only".into(),
            force_exclude_from_capture: false,
            proactivity: "socratic".into(),
            overlay_position: "auto".into(),
            persona: "You are a patient Socratic tutor. Explain jargon clearly in short bubbles, underline key concepts on screen, connect back to earlier material from the timeline, and give hints before full spoilers.".into(),
        },
        ModeProfile {
            id: "watch".into(),
            name: "Focus / Watch".into(),
            description: "Zero distractions — silently watches for background build failures, completions, or errors.".into(),
            auto_activate_apps: Vec::new(),
            sense_mode: "always_on".into(),
            audio_in: "hotkey_only".into(),
            audio_out: "visual_only".into(),
            force_exclude_from_capture: false,
            proactivity: "quiet".into(),
            overlay_position: "top-right".into(),
            persona: "Stay completely silent unless an explicit error, test failure, or watched completion occurs. When triggered, emit a single ultra-short alert bubble.".into(),
        },
        ModeProfile {
            id: "mcp".into(),
            name: "Agent / MCP Canvas".into(),
            description: "Headless spatial overlay controlled purely by external MCP coding agents.".into(),
            auto_activate_apps: Vec::new(),
            sense_mode: "on_demand".into(),
            audio_in: "off".into(),
            audio_out: "visual_only".into(),
            force_exclude_from_capture: false,
            proactivity: "off".into(),
            overlay_position: "auto".into(),
            persona: "External MCP agent control mode.".into(),
        },
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModeRegistry {
    pub active_id: String,
    pub auto_switch: bool,
    pub profiles: Vec<ModeProfile>,
}

impl Default for ModeRegistry {
    fn default() -> Self {
        Self {
            active_id: "ambient".into(),
            auto_switch: true,
            profiles: builtin_modes(),
        }
    }
}

impl ModeRegistry {
    pub fn default_path() -> PathBuf {
        crate::config::VisualConfig::default_path()
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("modes.json")
    }

    pub fn load_from(path: &Path) -> Self {
        match fs::read_to_string(path) {
            Ok(raw) => serde_json::from_str::<Self>(&raw).unwrap_or_default(),
            Err(_) => Self::default(),
        }
    }

    pub fn save_to(&self, path: &Path) -> std::io::Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let json = serde_json::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        fs::write(path, json)
    }

    pub fn active(&self) -> ModeProfile {
        self.profiles
            .iter()
            .find(|p| p.id == self.active_id)
            .cloned()
            .unwrap_or_else(|| builtin_modes().into_iter().next().unwrap())
    }

    pub fn set_active(&mut self, id: &str) -> Result<ModeProfile, String> {
        if let Some(p) = self.profiles.iter().find(|p| p.id.eq_ignore_ascii_case(id)) {
            self.active_id = p.id.clone();
            Ok(p.clone())
        } else {
            Err(format!("unknown mode profile: {id}"))
        }
    }

    pub fn upsert_profile(&mut self, mut p: ModeProfile) -> ModeProfile {
        // Enforce hard Meeting Copilot invariants even if user edits it
        if p.id == "meeting" {
            p.audio_out = "visual_only".into();
            p.force_exclude_from_capture = true;
        }
        if let Some(pos) = self.profiles.iter().position(|x| x.id == p.id) {
            self.profiles[pos] = p.clone();
        } else {
            self.profiles.push(p.clone());
        }
        p
    }

    /// Returns a matching mode profile ID if `auto_switch` is enabled and `window_title`
    /// matches a profile's `auto_activate_apps` rules.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn match_auto_switch(&self, window_title: &str) -> Option<String> {
        if !self.auto_switch || window_title.trim().is_empty() {
            return None;
        }
        let lower = window_title.to_ascii_lowercase();
        for p in &self.profiles {
            if p.auto_activate_apps
                .iter()
                .any(|pat| !pat.is_empty() && lower.contains(&pat.to_ascii_lowercase()))
            {
                return Some(p.id.clone());
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_switch_detects_meeting_and_tutor_apps() {
        let reg = ModeRegistry::default();
        assert_eq!(reg.match_auto_switch("Zoom Workplace - Weekly Sync"), Some("meeting".into()));
        assert_eq!(reg.match_auto_switch("Coursera - Deep Learning - Chrome"), Some("tutor".into()));
        assert_eq!(reg.match_auto_switch("Visual Studio Code"), None);
    }

    #[test]
    fn meeting_profile_enforces_hard_privacy_and_silent_invariants() {
        let mut reg = ModeRegistry::default();
        let mut m = reg.profiles.iter().find(|p| p.id == "meeting").unwrap().clone();
        m.audio_out = "voice_and_visual".into();
        m.force_exclude_from_capture = false;
        let saved = reg.upsert_profile(m);
        assert_eq!(saved.audio_out, "visual_only");
        assert!(saved.force_exclude_from_capture);
    }
}
