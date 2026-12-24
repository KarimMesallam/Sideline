# Sideline

> **Open-source, local-first spatial AI desktop companion — built in pure Rust.**
> **Website:** [getsideline.dev](https://getsideline.dev) · **License:** MIT

Sideline renders click-through, GPU-accelerated spatial overlays (Direct2D + DirectWrite) directly onto your desktop with **0 MiB extra GPU VRAM**, backed by an event-driven DXGI Always-On screen sensor, bounded RAM-only episodic memory, dual-channel WASAPI voice & system-loopback audio, composable auto-switching Mode Profiles, a Silent Quick-Ask Bar (`Ctrl+Shift+Space`), and a zero-dependency MCP server.

---

## Highlights

- **Single ~1.8 MB Native Rust Binary (`sideline.exe` / `sideline`):** Zero Python, zero Electron, zero DLL sprawl.
- **Native Direct2D + DirectWrite Spatial Overlay:**
  - Exact DirectWrite text measurement (pixel-perfect line wrapping & equal padding for **every installed system font** via `GET /fonts`).
  - Title-less conversational multi-bubble stacks (`say`), curved Bezier pointers/underlines/beacons (`point`), `0px` window drag tracking, automatic edge-flipping, Z-order occlusion hiding, overlap self-correction, and `WDA_EXCLUDEFROMCAPTURE` (hidden from screenshots & screen sharing by default).
  - 4 theme presets (`Obsidian`, `Frost`, `Minimal`, `High-Contrast`), live top-center waveform status pill (`POST /status`), Windows system tray, `Ctrl+Alt+X` instant clear, `Ctrl+Shift+Space` Silent Quick-Ask Bar, and `WM_DISPLAYCHANGE` hot-plug resilience.
- **Event-Driven Always-On Ambient Sensor (with 1-Click On-Demand Opt-Out):**
  - Windows DXGI Desktop Duplication (`GetFrameDirtyRects` — 0% GPU/CPU when static) + built-in Windows 11 `Windows.Media.Ocr` (0 VRAM) + `dHash` deduplication.
  - Explicit app-session RAM-only ring buffer (hard `128 MB` cap, 0 disk writes by default), automatic privacy pause on password managers & Incognito windows, and 1-click Panic Wipe.
- **Composable Auto-Switching Mode Profiles (`modes.json`):**
  - **Ambient Assistant *(Default)*** · **Meeting Copilot** *(local Mic + WASAPI system loopback, zero call bots, forced silent + forced hidden from screen share)* · **Desktop Co-Pilot** · **Learning / Tutor** · **Focus / Watch** · **Agent / MCP Canvas** · **Custom User Profiles**.
- **Bring Your Own Brain (Local or Cloud):**
  - 1-click local auto-discovery (`Strata`, `Ollama`, `LM Studio`, `llama.cpp`) OR BYOK (`OpenRouter`, `OpenAI`, `Anthropic`, `Gemini`, `Groq`) via native Windows Schannel / rustls HTTPS.
- **Zero-Dependency MCP Server (`sideline mcp`):**
  - Drop-in spatial canvas for Antigravity, Claude Code, OpenCode, Cursor, and Windsurf (`say`, `point`, `stream_update`, `clear`, `list_targets`, `configure`).

---

## Quick Start

```powershell
# Launch daemon + tray + Studio UI at http://127.0.0.1:18901/settings
sideline serve --port 18901 --open

# Ask Sideline silently from anywhere
#   Hotkey: Ctrl+Shift+Space  (Quick-Ask bar)
#   Hotkey: Ctrl+Alt+X        (Clear screen)
#   CLI:    sideline ask --query "What is causing this error?"

# Use as an MCP server in Claude Code / Cursor / OpenCode / Antigravity
sideline mcp --port 18901
```

## Build & Verify

```bash
cargo test
cargo clippy --all-targets -- -D warnings
cargo build --release
```

See [docs/PLAN.md](docs/PLAN.md) for the full architecture and roadmap.
