# Sideline

> **Open-source, local-first spatial AI desktop companion — built in pure Rust.**
> **Author:** Karim Mesallam · **Website:** [getsideline.dev](https://getsideline.dev) · **License:** MIT

Sideline (`v0.2.0-beta.2`) renders click-through, GPU-accelerated spatial overlays (Windows 11 DirectComposition + Direct2D/DirectWrite) directly onto your desktop with **0 MiB extra GPU VRAM**, paired with zero-GPU continuous DXGI perception, bounded RAM-only episodic memory, pure-Rust embedded voice DSP (`sonora-aec3`, Silero VAD, Pipecat Smart Turn v3.2, native WinRT EN+AR TTS), composable Mode Profiles, a Silent Quick-Ask Bar, and a zero-dependency MCP server.

---

## Highlights (v0.2 Windows Beta)

- **~4.0 MB Native Rust Single Binary (`sideline.exe`):** Zero Python, zero Electron, dynamic UCRT linking, `223/223` permissive SPDX packages audited in CI (`~17.4 MB` compressed Tier-1 portable ZIP including ONNX Runtime + Silero VAD + Smart Turn v3.2).
- **Zero-Jitter DirectComposition Spatial Overlay (`125 Hz`, `0` Idle CPU):**
  - Exact DirectWrite text measurement across **every installed system font** (`GET /fonts`), 4 themes (`Obsidian`, `Frost`, `Minimal`, `High-Contrast`), title-less compact bubbles, smooth 125 Hz scroll-gliding callouts, hover-reveal dismiss-all (`×`), and 4-way scrollport edge pinning (`↑/↓/←/→ Scrolled out of view`).
  - Hybrid 3-tier grounding: Tier-1 lazy MTA UIA center-snap (`AutoDisableAccessibility` safe), Tier-2 2× bilingual WinRT OCR, and optional dedicated GUI grounder (`UI-Venus-1.5-8B`).
- **Zero-GPU Continuous Perception & On-Demand Multi-Frame Lookback (Option 4):**
  - Event-driven DXGI Desktop Duplication (`0%` idle GPU) with Tier-0 desktop activity classification (`idle`, `text_edit`, `scroll`, `tab_switch`, `video_playback`, `drm_blackout`) and a 3-gate DRM blackout guard.
  - Hard-capped RAM-only episodic ring (`128 MB`, `0` disk writes by default), pure-Rust bilingual English + Arabic BM25 + character-trigram search (`GET /context/search`), and 3-way temporal routing (`text_only` / `recall_text` / `live_screen` / `multi_frame_lookback`).
- **Embedded Pure-Rust & ONNX Bilingual Audio Stack:**
  - Pure-Rust `sonora-aec3` acoustic echo cancellation + `ort` (`load-dynamic` shared `onnxruntime.dll`) running **Silero VAD** + **Pipecat Smart Turn v3.2** + 0-MB native WinRT `Windows.Media.SpeechSynthesis` (EN + `ar-EG`, `~10 ms` barge-in flush) + thinking-aloud pause hold + WASAPI silent-handle self-heal.
- **Trust, Consent & Outside-the-Model Rust Policy Gate (`sideline-policy`):**
  - Consent-first boot (`on_demand` + paused, mic/loopback OFF), strict loopback `Origin`/`Host`/`Sec-Fetch-Site` + per-boot 256-bit `X-Sideline-Token`, Windows Credential Manager secret storage (zero plaintext keys), Panic Pause & Wipe (`Ctrl+Alt+P`), and `0.0%` compromised-model ASR across adversarial replay suites.
  - *Note on capture visibility:* `exclude_from_capture` defaults to `false` during developer QA builds so screenshots capture overlays cleanly, and is flagged to flip to `true` as screen-share hygiene for public GA (Meeting Copilot always enforces `true`).
- **Product Readiness & Support Tooling:**
  - Keyboard-accessible `/welcome` 3-step onboarding wizard, automatic loopback provider failover + offline RAM-timeline keyword search fallback, versioned config migrations with `.bak` backups, redacted zero-PII `sideline doctor`, and clean `sideline uninstall [--purge-models]`.

---

## Quick Start

```powershell
# Launch daemon + tray + Studio UI
sideline serve --port 18901 --open

# Open 3-step accessible onboarding or full Studio settings
sideline welcome
sideline settings

# Redacted zero-PII diagnostics & clean uninstall
sideline doctor
sideline uninstall --purge-models          # dry-run preview (add --yes to execute)

# Use as an MCP server in Antigravity / Claude Code / Cursor / OpenCode
sideline mcp --port 18901
```

## Build, Verify & Package

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
python3 scripts/check_licenses.py
cargo build --release --target x86_64-pc-windows-msvc
python3 scripts/package_v02_beta.py
```

See [docs/PLAN.md](docs/PLAN.md) and [docs/RESEARCH_LOG.md](docs/RESEARCH_LOG.md) for the full architecture, empirical benchmarks, and roadmap.
