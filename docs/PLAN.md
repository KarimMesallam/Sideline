# Sideline — Complete Master Plan (Spatial Companion Beyond Skydive)

> **Vision:** An open-source, local-first, single-suite desktop AI companion that rivals OpenAI Skydive in **speed (`~400–650 ms` voice-to-first-action/syllable)** and beats it **100× in customization, privacy, and extensibility** — running **100% locally with `0 MiB` extra VRAM** on top of your resident LLM (`Muse-Glimmer 512K` with native vision on `:8081`), while supporting any local or cloud model.

---

## 1. Verified Hardware & SOTA Stack Audit

We verified your local machine and 2026 open-source SOTA building blocks so every choice below is grounded in measured constraints (not guesswork):

- **Your Host:** AMD Ryzen 9 7950X3D (**32 threads**), **76 GiB RAM** (`54 GiB` free), RTX 4090 (`24 GiB`, `21.1 GiB` used by `glimmer-gsq-rco-iq3_s`).
- **Key Discovery:** Your resident `glimmer-gsq-rco-iq3_s` (`524K` context on `:8081`) **already exposes `"input_modalities": ["text", "image"]` natively** — meaning zero separate VLM is required!
- **Latency & VRAM Budget (0 MiB extra GPU VRAM):**

| Layer | Choice (Default) | Swappable Providers (100× Customization) | Host / Footprint | Target Latency |
|---|---|---|---|---|
| **Spatial Overlay** | **`sideline` (Rust + Direct2D/DirectWrite)** | Themes, fonts (`12–72px`), widths (`240–1400px`), card layouts, animations | Windows native (`~883 KB`, `0 VRAM`) | `60 fps` / `< 2 ms` |
| **Screen Sensor** | **DXGI Desktop Duplication (`GetFrameDirtyRects`)** + `SetWinEventHook` + UIA + Windows built-in `WinRT OCR` | macOS `ScreenCaptureKit` + `AXUIElement` + `Vision.framework` | Windows native (`< 2%` CPU, `0 VRAM`) | `0%` idle / `5–20 ms` on delta |
| **Wake Word** | **`oww-rs` (`tract-onnx`, pure Rust)** + custom **`"Sideline"`** ONNX trained via `livekit-wakeword` / `openWakeWord` | Any custom wake word (`.onnx`), Push-to-Talk hotkey only | CPU (`~0.5%` CPU, `~2 MB`, `0 VRAM`) | `80 ms` chunk |
| **VAD + Turn-Taking** | **Silero VAD v5** + **Pipecat Smart Turn v3** (int8 ONNX, audio-native prosody & filler-word aware, Arabic+English+20 langs) | Adjustable silence fallback / aggressive vs patient turn profile | CPU (`0 VRAM`) | `10–65 ms` |
| **AEC (Barge-In)** | **WASAPI Loopback + WebRTC AEC3** (native or WebRTC audio node) | Headphones pass-through mode | CPU (`0 VRAM`) | `< 50 ms` cutoff |
| **STT (Unified `sherpa-onnx` Rust + HTTP)** | **Parakeet TDT 0.6B v3** (`~6.3%` WER, 10–30× CPU speed, 25 EU langs) + **Nemotron 80ms cache-aware streaming** + **Whisper Large-v3-Turbo / Qwen3-ASR** (Arabic + 99 langs) | **Moonshine** (lite 8 GB laptops), existing **Phonon-2 (`:2023`)**, Groq / Deepgram / OpenAI Whisper API | CPU (`0 VRAM`) | `80–150 ms` |
| **Brain (Text + Vision)** | **Resident Muse-Glimmer `512K` (`:8081`)** — KV-cache prefix reuse (`>95%`) + on-demand clean keyframe crops | Any OpenAI-compatible endpoint (Strata, llama.cpp, Ollama, vLLM, Claude, OpenAI, Gemini) | Existing GPU (`0` extra VRAM) | `150–300 ms` TTFT |
| **TTS (`sherpa-onnx` + `ort`)** | **Kokoro-82M ONNX** (54 voices, Apache 2.0, built into `sherpa-onnx`!) or **Pocket-TTS** (Kyutai, instant local voice cloning, `~200ms` TTFA) | Piper, ElevenLabs, OpenAI TTS, **Silent / Visual-Only** | CPU (`0 VRAM`) | `120–200 ms` TTFB |
| **Computer Use (Optional)** | **Existing `cua-driver 0.85.0`** (`--legacy-mcp --text-only`) + **`playwright` MCP** | Read-only pointer mode (default), Custom MCP servers | Windows High-IL (`0 VRAM`) | `50–250 ms` / step |

**Total end-to-end voice turn:** `~400–650 ms` from end-of-speech to first on-screen streaming bubble + spoken syllable, and **`< 80 ms` barge-in cutoff**.

---

## 2. Operating Modes: Two-Axis Architecture (Always-On Default + Composable Mode Profiles)

Instead of hardcoding rigid modes, Sideline separates **Sensing Foundation** from **Composable Mode Profiles** — so Always-On works seamlessly across meetings, desktop work, learning, and focus, while any user can flip off Always-On with one click or author custom modes in seconds.

### Axis A — Sensing Foundation (1-Click Global Switch)
- **Always-On Ambient *(Default, Consent-First)*:** Event-driven DXGI dirty-rects + UIA + WinRT OCR + bounded RAM episodic memory (`0%` idle, `< 2%` active CPU, `0 MiB` VRAM, `0` disk by default).
- **On-Demand Only *(1-Click Opt-Out)*:** Completely disables background screen sensing & episodic ring buffer. Captures a single frame *only* when summoned by wake word, hotkey, active Guide session, or explicit Watch rule.

### Axis B — Built-In & Custom Mode Profiles (Declarative & Auto-Switchable by App/URL)

Every mode is a clean declarative profile (`~/.config/sideline/modes/*.yaml`, editable live in `/settings`) controlling sensing, audio inputs, proactivity, voice vs visual output, privacy, tools, and persona:

| Mode Profile | Sensing + Audio Input | Output & Privacy | How It Helps You | Auto-Trigger Example |
|---|---|---|---|---|
| **1. Ambient Assistant *(Default)*** | Always-On screen memory + CPU wake word (`"Sideline"`) / hotkey | Voice + Visual (or Visual-Only); `Quiet` whispers on idle > 3s | Instant Q&A with full recent screen timeline (*"what was that terminal error 2 min ago?"*) + rare silent nudges on failures/completions | Everyday desktop default |
| **2. Meeting Copilot** | Always-On screen + **local Mic + WASAPI System Loopback audio** (captures both sides, **zero cloud bot joining the call!**) | **Forced Visual-Only (Silent)** + **Forced `WDA_EXCLUDEFROMCAPTURE`** (invisible even if you screen-share!) | Live unobtrusive side-cards: real-time fact checks, answers pulled from your open docs/recent tabs/MCP tools, suggested talking points, and instant post-call recap & action items | Auto-activates on `Zoom`, `Teams`, `Google Meet`, `Slack Huddle`, `Discord` |
| **3. Desktop Co-Pilot *(Skydive Mode)*** | Active screen stream + multi-turn conversational voice (no repeated wake word, barge-in active) | Voice + Visual pointers (`Step 1 → Step 2 → Done`) + optional CUA | Walks you through complex UIs/dashboards live, updates arrows as you click, or executes steps via `cua-driver` / `playwright` when you say *"do that for me"* (with safety gate on Send/Pay/Delete) | Triggered via *"Sideline, walk me through..."* or hotkey |
| **4. Learning / Tutor Mode** | Always-On screen + optional system audio (lectures/videos) + wake word / follow-up | Configurable **Socratic / Hint-First** tone; underlines concepts & parks compact side notes | Adapts to YouTube lectures, PDFs, codebases, Blender/Figma/Excel: explains jargon in place, connects back to earlier slides in episodic memory, gives hints before spoilers, quizzes on request | Auto-activates on PDFs, Udemy/Coursera/YouTube study tabs, or manual toggle |
| **5. Focus / Watch Mode** | Low-overhead sentinel on explicitly chosen background window(s) only | Strictly silent until watched rule fires | Zero distractions while deep-working; pings you with one crisp callout only if a background build fails, deploy finishes, or metric crosses a threshold | *"Sideline, watch this terminal"* or Focus toggle |
| **6. Agent / MCP Canvas** | Headless (no mic or screen sensor needed) | Spatial overlay only | Pure click-through spatial UI layer for external coding/research agents (`Antigravity`, `Claude Code`, `OpenCode`, `Cursor`) via `sideline mcp` | Always available in background |
| **7. Custom User Modes *(100× Power)*** | Any combination of the above | Custom theme, card position, persona, tools, & rules | Users create **"PR Reviewer"**, **"Sales Wingman"**, **"Language Immersion"**, **"Design Critic"**, **"Stream Producer"** in 30 seconds — and bind them to specific apps/URLs | User-defined `auto_activate_apps` / hotkey |

```mermaid
flowchart LR
    S["Axis A: Sensing<br/>Always-On (Default) | On-Demand (Opt-Out)"] --> E["Mode Profile Engine<br/>(Auto-switch by App/URL or Hotkey)"]
    E --> M1["Ambient Assistant (Default)"]
    E --> M2["Meeting Copilot<br/>(Mic+Loopback, Forced Silent, Capture-Hidden)"]
    E --> M3["Desktop Co-Pilot<br/>(Live Guide + Optional CUA)"]
    E --> M4["Learning / Tutor<br/>(Socratic Hints + Slide Memory)"]
    E --> M5["Focus / Watch<br/>(Silent Background Sentinel)"]
    E --> M6["Custom User Profiles (*.yaml)"]
    M1 & M2 & M3 & M4 & M5 & M6 --> O["Sideline Rust Spatial Overlay + Optional Local TTS"]
```

#### Anatomy of a Declarative Mode Profile (Why Customization Is 100× Skydive)
```yaml
name: meeting-copilot
auto_activate_apps: ["Zoom.exe", "ms-teams.exe", "meet.google.com"]
sensing: always_on
audio_in: mic_and_loopback        # captures both you & remote speakers locally, no bot joins
audio_out: visual_only            # never speaks aloud during a call
exclude_from_capture: true        # guaranteed invisible during screen sharing
proactivity: helpful              # surfaces concise talking points / answers on questions
overlay_position: bottom-right
overlay_max_bubbles: 2
tools: ["sideline:say", "sideline:point", "mcp:linear", "mcp:obsidian"]
persona: "Ultra-concise live meeting wingman. 1-line factual cards only. Never verbose."
```

### How Always-On Default Works (Avoiding Every Screenpipe Pitfall)

Continuous local capture tools like Screenpipe suffered from **100% CPU spikes, 10 GB RAM leaks, OS UI stutter, and 5–10 GB/month disk bloat** because they polled FPS blindly, wrote uncompressed snapshots continuously, and lacked session boundaries. Sideline solves every one of those by design:

1. **Zero-Copy Event-Driven Capture (`0%` Idle, Zero Stutter):**
   - Uses Windows **DXGI Desktop Duplication (`IDXGIOutputDuplication`)** with `GetFrameDirtyRects` + `GetFrameMoveRects` — sleeps at `0%` CPU/GPU when nothing changes, only wakes on real desktop deltas.
   - Sets **`WDA_EXCLUDEFROMCAPTURE`** on Sideline's overlay window so Sideline's own cards/arrows NEVER trigger dirty rects and NEVER appear in captured screenshots.
   - Pairs with `SetWinEventHook` (focus/title switches) and `GetLastInputInfo` (typing bursts vs reading pauses).
2. **Structural First, Pixels Second (`10×` Faster, Sharp Text):**
   - Extracts active-window UIA metadata + shallow delta first (zero OCR errors, exact element rects).
   - Runs Windows built-in **`Windows.Media.Ocr` (WinRT)** *only* on changed dirty regions when a non-UIA surface changes (terminals, PDFs, charts, videos) after an ~800 ms settle debounce + `dHash` dedupe.
3. **Explicit Session-Bounded RAM Ring Buffer (`<= 256 MB` Hard Cap, `0` Disk by Default):**
   - Stores explicit **App Sessions** (`session_id`, `app`, `title`, `start_ts`, `end_ts`, `text_deltas`, bounded LRU of WebP/JPEG keyframes) in RAM for the last 15–60 minutes — **wiped automatically on exit** (opt-in encrypted local SQLite only if user wants multi-day recall).
   - **The "Psychic" Payoff:** Asking *"Sideline, what was that error in the terminal two minutes ago?"* or *"compare this to the tab I just closed"* works immediately without switching windows.
4. **KV-Cache-Friendly Dual-Context Prompting:**
   - Old timeline entries compress into compact 1-line episodic bullets every ~60s of active work; recent 2–3 minutes stay verbatim; current screen attaches clean visual keyframe(s) **only on the active turn** (keeping Glimmer `512K` at **`95%+` KV prefix reuse** and `< 300 ms` TTFT).
5. **Anti-Annoyance Proactive Gate ("Quiet Senior Teammate"):**
   - **Never speaks unprompted.** Proactive hints are strictly silent, subtle, auto-fading visual nudges (`Off` / `Quiet [default]` / `Active`).
   - **Flow Protection:** Hard-blocked while typing (`< 2.5s` since last key), in video calls, fullscreen games/video, or screen sharing.
   - **High-Signal Only:** Background build/deploy failure, error sitting unaddressed while paused >3s, or explicit user Watch rule — with exponential cooldown on dismiss.
6. **Consent-First Privacy Guardrails (On by Default):**
   - **Auto-Pause Blocklist:** Automatically pauses capture on password managers (`1Password`, `Bitwarden`, `KeePass`), Incognito/Private browsers, UAC/login screens, and user-defined app/title patterns.
   - **1-Hotkey Panic Pause & Wipe:** Instantly pauses ambient sensing and purges the last N minutes from RAM.

---

## 3. Global Accessibility & 100× Customization Beyond Skydive

Skydive is a locked, cloud-only macOS app with a single persona, fixed UI, and one model. Sideline is designed so **anyone worldwide** — whether on an RTX 4090 desktop or an 8 GB laptop in a quiet café — can install it in 60 seconds and customize every single layer:

### A. Zero-Friction Worldwide Interface & Distribution
- **100% Pure-Rust Single Binary (~15–25 MB Installer, Zero Python Runtime):**
  - Every model in our stack is ONNX or HTTP (`oww-rs` / `tract-onnx` wake word, `ort` for Silero VAD + Smart Turn v3 + Moonshine/Parakeet STT + Kokoro/Pocket-TTS, `windows-rs` for Direct2D + DXGI + UIA + WinRT OCR, native HTTP/SSE + JSON-RPC for LLM & MCP).
  - Ships as **one native binary/installer** (`Sideline-Setup.exe` / `winget install sideline`, `Sideline.dmg` / `brew install --cask sideline`, Linux AppImage) that auto-downloads lightweight ONNX weights on first run with a progress bar — no Python, no venv, no terminal commands, zero ONNX/Python memory-leak wrappers!
- **Dual Input (Voice + Silent Quick-Ask Bar):**
  - **Multilingual Voice (`"Sideline..."`):** Hands-free across 20+ languages (English, Arabic, Spanish, French, German, Mandarin, Hindi, Japanese).
  - **Silent Quick-Ask Bar (`Ctrl+Shift+Space`):** Pops a sleek glass mini-prompt right on screen for open offices, calls, late nights, or deaf/hard-of-hearing users — type 3 words (*"explain this"*, *"watch this build"*) and get instant silent spatial bubbles + arrows.
- **60-Second First-Run Onboarding (`/welcome`):**
  1. **Auto-Detect Brain:** Automatically discovers running local servers (**Strata, Ollama, LM Studio, llama.cpp**) OR accepts **BYOK cloud API keys** (**OpenRouter, Gemini, OpenAI, Anthropic, Groq**) so users without a GPU get full speed on any laptop.
  2. **Hardware-Matched Audio Tier:** Auto-selects lightweight CPU ONNX models (Moonshine + Kokoro / Visual-Only, ~120 MB) on laptops or full power stack (Phonon-2 / Parakeet TDT + Kokoro / Pocket-TTS) on desktops.
  3. **Transparent Privacy & Mode Picker:** Always-On Ambient *(RAM-only + auto-pause blocklist)* vs On-Demand Only.

### B. 100× Customization Surface (Live `/settings` Studio + Declarative YAML)
1. **Visual & Spatial Studio:**
   - Full theme engine (Obsidian Glass, Translucent Frost, High-Contrast, Solarized, Custom color tokens).
   - **Every installed system font** (`GET /fonts` via DirectWrite / CoreText), sizes `12–72px`, widths `240–1400px`, opacity, corner radius, arrow style (curved Bezier / straight / dotted / none), target markers (`beacon` / `ring` / `underline` / `spotlight`), reading speed (`stream_cps`), multi-bubble pacing, **title-less clean bubbles by default**.
   - **Per-Monitor & Per-App Layout Rules** (e.g., *"in VS Code always dock bottom-right at 20px; on Zoom stay visual-only and compact"*).
2. **Audio, Wake-Word & Voice Customization:**
   - Custom wake word importer/trainer (default `"Sideline"`, or drop in any `.onnx` word) + custom push-to-talk / quick-ask / dismiss / pause hotkeys.
   - Swappable TTS voices (**Kokoro 54 voices** or **Pocket-TTS 5-second local voice clone**), speaking rate, and **Visual-Only vs Voice+Visual** toggle.
   - **Smart Turn personality slider:** *Snappy* (fast replies) ↔ *Patient* (long thinking pauses without cutting you off).
3. **Model, Prompt & Capability Routing:**
   - **Bring Your Own Brain:** Local Strata / llama.cpp / Ollama / LM Studio / vLLM, OR cloud OpenRouter / OpenAI / Anthropic / Gemini — even split routing (*fast local model for quick screen Q&A + frontier model on demand*).
   - **Pluggable MCP Tools:** Sideline calls any MCP server (`cua-driver`, `playwright`, Linear, Slack, Obsidian, filesystem) AND exposes `sideline mcp` to Claude Code, Cursor, Antigravity, OpenCode, and Windsurf.
4. **Proactive Rules & Safety Gate Recipes:**
   - Declarative rules per app/event + granular allow/ask/deny policy (default: read-only pointing always allowed; Send/Pay/Submit/Delete/Shell always requires explicit confirmation).

---

## 4. Phased Implementation Plan (Pure-Rust Modular Workspace)

```text
sideline/ (Cargo workspace — compiles to one ~15–25 MB native binary)
├── crates/sideline-overlay   # Phase 0 (DONE + wrap-up): Direct2D/Write, layout, HTTP/MCP, tray, pill, Quick-Ask bar
├── crates/sideline-sense     # Phase 1: DXGI Desktop Duplication, UIA, WinRT OCR, RAM episodic ring buffer
├── crates/sideline-audio     # Phase 2: cpal + WASAPI loopback, WebRTC AEC3, oww-rs, Silero VAD, Smart Turn v3, STT/TTS via `ort`
└── crates/sideline-brain     # Phase 3: Mode Profile engine, OpenAI-compat SSE/vision client, proactive gate, MCP/CUA bridge
```

### Phase 0 — Wrap Up & Harden the Rust Spatial Overlay (`sideline-overlay`)
*Goal: Ship a standalone, zero-compromise, production-ready OSS spatial overlay ready for both standalone MCP users and Sideline's voice/sensor stack.*

1. **`WDA_EXCLUDEFROMCAPTURE` toggle** (off by default during active debugging so screenshots capture overlays cleanly; **production-readiness release gate: flip default back to `true` before public v0.2 release**; Meeting Copilot always enforces `true` regardless).
2. **Native Status Pill (`POST /status`)** rendered inside the existing Direct2D surface (`idle` = invisible, `listening` / `thinking` / `speaking` / `paused` = compact glass pill with active mode badge, live audio-level waveform, optional partial transcript, and privacy dot).
3. **Windows System Tray + Single-Instance Guard + Global Hotkeys:**
   - Run cleanly without a console window (`--background`), tray menu (*Open Settings*, *Switch Mode*, *Toggle Always-On*, *Clear Screen*, *Pause & Wipe*, *Quit*), optional auto-start.
   - Global dismiss hotkey (`Esc` when cards active / configurable) + push-to-talk trigger hook.
4. **Display Hot-Plug & DPI Resilience (`WM_DISPLAYCHANGE`):** Dynamically recreate the D2D DIB backing surface when monitors/scaling change.
5. **Visual Polish & OSS Repo Hygiene:**
   - **Title-less bubbles by default:** Conversational `say` bubbles render cleanly with body text only (no kicker header unless explicitly needed for an alert/step label); update `/settings` demo & `SKILL.md` to match.
   - **Full Installed System Font Picker (`GET /fonts`):** Enumerate every font installed on the user's machine natively via DirectWrite `IDWriteFactory::GetSystemFontCollection()` on Windows (and CoreText on macOS) — searchable live-preview picker in `/settings`.
   - Theme presets (`Obsidian`, `Frost`, `Minimal`, `High-Contrast`) + custom accent colors in `config.json` & `/settings`.
   - `git init`, MIT `LICENSE`, self-contained `test_live_rs.py`, GitHub Actions CI.
- **Exit Criteria:** `cargo test` green, 0 Clippy warnings (Linux + Windows), all live Windows checks green, screenshot capture confirms Sideline overlay is invisible when `exclude_from_capture=true`, full system font list + tray + `/status` pill + hotkey verified live.

*(Silent Quick-Ask glass input bar `Ctrl+Shift+Space` is wired in Phase 3 directly against the Brain endpoint so Phase 0 stays tight and zero-dead-UI.)*

---

### Phase 1 — Event-Driven Always-On Screen Sensor & Bounded Episodic Memory (`sideline-sense`)
*Goal: SOTA local screen awareness in pure Rust at `< 2%` CPU, `0 MiB` VRAM, `<= 256 MB` RAM, with 1-click Always-On ↔ On-Demand toggle.*

1. **Native Rust DXGI Desktop Duplication capturer** (`windows-rs` `IDXGIOutputDuplication` + `GetFrameDirtyRects` + `GetFrameMoveRects`, automatic recovery on `DXGI_ERROR_ACCESS_LOST` / UAC / lock screen).
2. **Structural + Visual Delta Extractor:**
   - Active-window focus/title hook + targeted shallow UIA snapshot + Windows built-in `Windows.Media.Ocr` on debounced dirty regions (`dHash` dedupe).
   - Auto-Pause privacy filter (password managers, private browsers, blocklist).
3. **Bounded RAM Episodic Ring Buffer:**
   - Explicit session-boundary schema (`app`, `title`, `start_ts`, `end_ts`, `deltas`, bounded LRU keyframes, hard RAM cap, `0` disk writes by default).
   - Exposes local loopback API (`GET /context/recent`, `GET /context/frame`, `POST /sense/pause`, `POST /sense/wipe`, `POST /sense/mode` for `always_on` vs `on_demand`).
- **Exit Criteria:** 30-minute soak test proves `< 2%` average CPU, `0 MiB` VRAM, flat RAM (`< 256 MB`, zero leak), zero desktop stutter, and instant retrieval of *"what was on my terminal 3 minutes ago?"*.

---

### Phase 2 — Ultra-Low-Latency Pure-Rust Voice & Meeting Audio Engine (`sideline-audio`)
*Goal: Sub-650 ms full-duplex voice interaction + dual-channel local meeting transcription in pure Rust + ONNX (`0 MiB` extra VRAM).*

1. **Custom `"Sideline"` Wake Word:** Train & bundle open-source `sideline.onnx` locally via `livekit-wakeword` / `openWakeWord`, run in Rust via `oww-rs` (`tract-onnx`) at `< 0.5%` CPU (plus Push-to-Talk hotkey fallback).
2. **Dual-Channel Audio Front-End + Barge-In:**
   - `cpal` / WASAPI mic capture + **WASAPI System Loopback** serving two jobs at once:
     1. **WebRTC AEC3 reference** for `< 80 ms` speaker barge-in during normal voice use.
     2. **Remote-speaker / video transcription channel** for **Meeting Copilot** and **Learning / Tutor Mode** (separately labeled `[You]` vs `[Speaker/Video]` — zero cloud bot needed!).
   - **Silero VAD v5** + **Pipecat Smart Turn v3** via `ort` (int8 ONNX on CPU, audio-native turn completion — works on English + Arabic + 20+ languages!).
3. **Unified `sherpa-onnx` Zero-VRAM Speech Engine + HTTP Adapter (One Runtime, All SOTA Models):**
   - **Silero VAD v5** + **Parakeet TDT 0.6B v3** (default for English & 25 EU languages: `~6.3%` WER, `10–30×` real-time on CPU).
   - **NVIDIA Nemotron Cache-Aware Streaming** (80 ms chunks for true word-by-word live captions in Meeting Copilot & Learning Mode).
   - **Whisper Large-v3-Turbo / Qwen3-ASR** selectable language pack (Arabic MSA/dialects + English code-switching + 99 languages).
   - **Moonshine Voice** lite pack (~120 MB) for 8 GB CPU-only laptops + **OpenAI-compatible HTTP STT adapter** (your existing **Phonon-2 `:2023`**, Groq, Deepgram, OpenAI).
   - **Kokoro-82M ONNX** TTS built directly into `sherpa-onnx` (54 voices, sentence-streamed, `< 80 ms` barge-in flush) + optional **Pocket-TTS** voice cloning via `ort`.
4. **Live Pill Integration:** Streams mic level, active Mode Profile badge, `listening` / `thinking` / `speaking` state, and partial transcript directly to Phase 0's `POST /status` pill.
- **Exit Criteria:** Measured `< 650 ms` end-of-speech to first spoken syllable + first streaming spatial bubble, `< 80 ms` barge-in flush over open speakers (no self-trigger), clean `[You]` vs `[System]` loopback transcription in Meeting/Learning modes, `0 MiB` VRAM delta.

---

### Phase 3 — The Brain: Composable Mode Profiles, Onboarding, Spatial Q&A & Optional CUA (`sideline-brain`)
*Goal: Unite Overlay + Sensor + Voice/Loopback + Local/Cloud Brain under one declarative Mode Profile engine with 60-second onboarding.*

1. **60-Second Onboarding + Universal Provider Router:**
   - Auto-discovers local OpenAI-compatible servers (`Strata :8081`, `Ollama :11434`, `LM Studio :1234`, `llama.cpp :8080`) or accepts BYOK cloud keys (`OpenRouter`, `Gemini`, `OpenAI`, `Anthropic`, `Groq`).
2. **Declarative Mode Profile Engine + Auto-Switcher:**
   - Ships with the 6 built-in YAML profiles (**Ambient Assistant**, **Meeting Copilot**, **Desktop Co-Pilot**, **Learning / Tutor**, **Focus / Watch**, **Agent / MCP**) + instant auto-switching by foreground app/URL or manual hotkey/tray selection.
   - Enforces hard mode invariants (e.g. **Meeting Copilot** forces `audio_out: visual_only` and `exclude_from_capture: true` so it can never blurt out loud or leak onto a shared screen!).
3. **Dual-Loop Orchestrator (Fast Talker + Async Actor):**
   - Feeds KV-cache-friendly episodic timeline (screen deltas + optional loopback transcript) + on-demand clean keyframe into `Glimmer 512K` (`:8081`) or user's chosen model.
   - Streams spoken reply to TTS *in parallel* with calling Sideline's spatial `say` / `point` / `stream_update` tools so text and arrows appear **as it speaks**!
   - **15-second Natural Follow-Up / Desktop Co-Pilot Loop:** Stays awake after replying so you can steer conversationally without repeating *"Sideline"*; updates pointers live as your screen changes.
4. **Proactive Whisper Engine + Optional Hands-On CUA + Safety Gate:**
   - Flow-protected proactive nudges (`Off` / `Quiet` / `Helpful` / `Socratic`) + warm persistent MCP bridge to `cua-driver` / `playwright` + hard verbal/click confirmation before Send / Pay / Submit / Delete / Shell + instant cursor yield on manual mouse grab (`> 80 px`).
5. **Silent Quick-Ask Input Bar (`Ctrl+Shift+Space`) & Unified `/settings` Studio:**
   - Native glass Quick-Ask bar wired directly to the Brain endpoint for zero-voice typing in offices, calls, or late nights.
   - One web dashboard controlling Onboarding, Overlay visuals (all system fonts + themes), Sensing (`Always-On` vs `On-Demand`), Mode Profiles & Auto-Switch Rules, Privacy Blocklist, Wake Word & Hotkeys, Voice/STT/TTS packs, Brain Provider, and Connected MCP Tools.

---

### Phase 4 — Cross-Platform Packaging & Open-Source / Lemon Squeezy Launch
1. **Cross-Platform Parity:** macOS native backend (`ScreenCaptureKit` + `AXUIElement` + `CoreText` + click-through `NSWindow`) + Linux Wayland/X11 layer.
2. **1-Click Installers:** Windows (`Sideline-Setup.exe` + `winget`), macOS (`Sideline.dmg` + `brew`), Linux (`AppImage`), plus model auto-downloader with checksum verification.

---

## 5. Sustainable Open-Source + Lemon Squeezy Strategy (Zero-Sleaze, High-Trust)

Lemon Squeezy acts as global Merchant of Record (VAT/sales tax, Pay-What-You-Want donations, license keys, and subscriptions out of the box), strictly decoupled from the MIT/Apache core:

| Tier | What Users Get | Pricing (Lemon Squeezy) | Why the OSS Community Loves It |
|---|---|---|---|
| **Sideline Open Source** | **100% of core features forever:** Spatial overlay, Always-On sensor, all Mode Profiles, local models, BYOK cloud keys, `sideline mcp` | **Free (MIT / Apache 2.0)** | Zero crippled free tier, zero telemetry, builds viral GitHub/HN trust |
| **Supporter / Signed Builds** *(Day 1)* | Pay-What-You-Want donation or one-time Supporter license funding Windows EV + Apple notarized code-signing & silent auto-updates | **PWYW / `$15–$29` one-time** | Proven model (Obsidian Catalyst / Aseprite / Screenpipe); source & unsigned builds stay free |
| **Custom Wake-Word Forge** *(Phase 4+)* | Hosted 1-click GPU job: type any custom wake word (`"Hey Atlas"`) → download ready-to-drop `.onnx` in 3 min | **`$5` one-time** | Pure convenience for users without a GPU; training scripts remain open source |
| **Sideline Cloud Relay** *(Phase 4+, Optional)* | Zero-setup stateless vision/LLM relay for non-technical users without a GPU or API keys (works on any laptop in 30s) | **`$9–$15/mo` subscription** | Unlocks massive non-developer global audience; zero server logging; local/BYOK stays `$0` |

---

## 6. Locked Decisions (Ready for Execution)

- **Architecture:** 100% pure-Rust single-binary Cargo workspace (`sideline-overlay`, `sideline-sense`, `sideline-audio`, `sideline-brain`).
- **Default Mode:** Always-On Ambient with **`Quiet`** proactive whispers *(rare silent visual nudges when idle > 3s on high-signal errors/completions)* + 1-click **On-Demand Only** opt-out + auto-switching Mode Profiles (**Meeting Copilot**, **Desktop Co-Pilot**, **Learning / Tutor**, **Focus / Watch**, **Agent / MCP**, **Custom YAML**).
- **Speech Engine:** Unified **`sherpa-onnx`** Rust engine (**Parakeet TDT 0.6B v3** EN/EU default + **Whisper Turbo / Qwen3-ASR** Arabic/99-lang pack + **Nemotron 80ms live streaming** + **Moonshine** lite + **Kokoro-82M TTS**) + **HTTP adapter** (Phonon-2 `:2023` / cloud) + **Pipecat Smart Turn v3** + custom **`sideline.onnx`** wake word.
- **Phase 0 Scope:** Focused spatial overlay wrap-up (`WDA_EXCLUDEFROMCAPTURE`, native `POST /status` pill, full installed system font picker `GET /fonts`, title-less bubbles by default, Windows tray + single-instance + dismiss hotkey, `WM_DISPLAYCHANGE`, themes, `git init` + MIT `LICENSE` + standalone `test_live_rs.py`); Quick-Ask bar wired in Phase 3 with the Brain.

---

## 7. Revision 3.4 Architecture Sync (Verified 2026-12-25)

Original Phase 0–3 scaffolding is implemented and superseded in detail by the empirical **R1–R5** research log ([docs/RESEARCH_LOG.md](file:///home/karim/sideline/docs/RESEARCH_LOG.md)):
- **Verified Local VLM + Grounder Stack (Phase 2B):** Replaced single-model `glimmer-gsq-rco-iq3_s` (`10–11.7 s` visual E2E) with Apache-2.0 dual stack **`Qwen3-VL-8B-Instruct`** (`:8082`, `-np 1 --cache-ram 2048`) + **`UI-Venus-1.5-8B`** (`:8083`, `-np 1`, `98.5%` KV reuse, native `[-1,-1]` refusal GBNF grammar) + Tier-2 2× WinRT OCR + Tier-1 lazy MTA UIA `BuildUpdatedCache` live anchor tracking (`0%` drift).
- **Zero-Jitter Spatial Compositor (Phase 2C Slice 2):** GPU **DirectComposition** (`WS_EX_NOREDIRECTIONBITMAP`, 0-copy `IDXGISwapChain1` `FLIP_SEQUENTIAL`, `125 Hz`, `SW_HIDE` when idle) + 4-way scrollport edge pinning + `OneEuroFilter1D` smoothing + R5 Part B prompting/schema/Spotlighting (`·`) hardening.
- **Bilingual Embedded Audio Stack (Phase 2C Slice 3 — Replaces `oww-rs`, `Parakeet v3`, `Piper`):** Pure-Rust **`sonora-aec3`** (BSD-3-Clause) + **`Silero VAD v6.3`** (MIT) + **`Pipecat Smart Turn v3.2`** (BSD-2-Clause, EN+AR) + **`sherpa-onnx` v2.0.4 Zipformer KWS** (Apache-2.0) + **`Qwen3-ASR` / `QwenCleo-ASR`** (Apache-2.0) + **0-MB WinRT `SpeechSynthesizer`** (EN+AR, `<20 ms` WASAPI ring flush).
- **Continuous Desktop & Video Memory (Phase 2D — R5 Part A Winner: Option 4):** Tier-0 15 Hz metadata-only DXGI classifier + process-excluded WASAPI loopback (`QPC` synced) + 3-gate DRM blackout guard + `~25.8 MB` RAM-only `SQLite :memory:` FTS5 + permissive bilingual dense index (`multilingual-e5-small` MIT / `snowflake-arctic-embed-m-v2.0` Apache-2.0) + 3-way temporal router with on-demand multi-frame `Qwen3-VL-8B` lookback (`0.0 GiB` added VRAM, `0.0 ms` background `:8082` stall).
