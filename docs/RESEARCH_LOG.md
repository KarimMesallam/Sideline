# Sideline Research Ledger & Future Model-Upgrade Playbook

This ledger tracks every completed architectural research pass, local workstation benchmark shootout, disqualified component, active/pending research track, and the **mandatory re-evaluation playbook** to run whenever a faster, smaller, or higher-accuracy model (VLM, GUI grounder, ASR/STT, VAD/turn detector, or TTS) is considered for Sideline.

> **Epistemic Rule:** Vendor benchmarks, HuggingFace model cards, and external research reports are *hypotheses*, never Sideline guarantees. Every model or subsystem enters production only after passing local workstation verification (`RTX 4090` + lower-tier hardware gates) and our permissive SPDX license audit (`scripts/check_licenses.py`).

---

## 1. Completed Research & Empirical Benchmarks

### R1 — Windows Assistant Architecture & Multimodal Stack Review (Dec 2026)
- **Source:** `Sideline Windows Assistant Architecture Plan.pdf` (vetted against repo implementation & live QA).
- **Key Outcomes Folded into Roadmap:**
  - Confirmed hybrid grounding (`UIA + OCR + Vision`) beats vision-only or OCR-only approaches on dense UIs and non-text visual tasks.
  - Established separation of **outcomes** (success / timeout / cancelled / abstained / error) from **successful latency percentiles** (`p50`/`p95`), rejecting summed stage p95s.
  - Defined consent-first trust model, RAM-only memory ceiling, and outside-the-model Rust policy gate (`crates/sideline-policy`).

### R2 — Rust Desktop Agent Engineering, Bilingual Audio & Licensing Audit (Dec 2026)
- **Source:** `Sideline Rust Desktop Agent Engineering.md`.
- **Key Outcomes Folded into Roadmap:**
  - **Outside-the-model Rust Policy Gate** (Phase 2A, implemented in `crates/sideline-policy`): deterministic endpoint classification, secret scrubbing for opt-in cloud calls, untrusted observation delimiters, and 0% targeted ASR across adversarial replay suites.
  - **Embedded Native Bilingual Audio Architecture** (Phase 2C Slice 3):
    - `sonora` / `sonora-aec3` (BSD-3-Clause) + `rubato` cross-clock drift compensation.
    - `Silero VAD v6.3` (MIT) + `sherpa-onnx` Zipformer 3.3M KWS (Apache-2.0) + `Pipecat Smart Turn v3.2` (BSD-2-Clause, Arabic/CS threshold `0.68–0.75`).
    - 0-MB bilingual TTS via native WinRT `Windows.Media.SpeechSynthesis` (EN + `ar-EG`/`ar-SA`) → `cpal` WASAPI render ring (`~10–20 ms` barge-in flush).
  - **Phase 3 Computer Use Safety Invariants:** Single-owner 120 Hz minimum-jerk `SendInput`, `< 15 ms` human-takeover preemption (pointer-delta Raw Input, no `RIDEV_INPUTSINK` keylogger flags), 4-probe unchanged-screen verification (`max_retries = 0` on stateful buttons), and DPAPI-encrypted metadata-only checkpoints (15-min TTL, zero screenshots/audio/transcripts).
  - **Disqualified Components (Permanent License/Fit Hygiene):**
    - GPL/AGPL crates or runtimes (breaks MIT/Apache-2.0 distribution).
    - Non-commercial / CC-BY-NC model weights.
    - `WaitForInputIdle` (unreliable on modern Chromium/Electron apps) and background `RIDEV_INPUTSINK` keyboard hooks (EDR false-positive risk).

### R3 — Windows 11 Spatial Overlay & Content-Anchored Scroll Tracking Architecture (Dec 2026)
- **Source:** `Windows 11 Spatial Overlay Architecture.md` (vetted and implemented in Phase 2C Slices 1–2).
- **Key Outcomes Implemented:**
  - **Win11 25H2 Chromium AXMode Safety:** Lazy MTA `IUIAutomation6` worker (`COINIT_MULTITHREADED`, `Connection=150 ms`, `Transaction=250 ms`, `AutoSetFocus=false`), **zero** startup UIA init, **zero** persistent property/structure event handlers on Chrome/Edge/Electron, and Acrobat Protected Mode bypass (`SPI_GETSCREENREADER == FALSE`).
  - **Adaptive 2-Path Capture Router:** `1:1` native foreground crop (`<= 2.6 MP` via `DWMWA_EXTENDED_FRAME_BOUNDS`) vs. full-screen `1920w` + `< 25 ms` native `2×` top-header OCR strip for ultrawide/4K TUI/browser headers.
  - **Tier-3 Pure-Rust Scroll & Reflow Tracker (`src/grounding/tracker.rs`):** `realfft` (MIT) + `rustfft` (MIT/Apache-2.0) `128×256` column-band 2D Hann phase correlation + 64-bit strided luma checksum (rejects Win11 24H2 MPO false-dirty wakeups) + 2D Structure Tensor gate (`σ >= 8`, `λ_min >= 150`, `λ_min/λ_max >= 0.08`) + integral-image `48×48` ZNCC 3-Gate Lock (`ZNCC >= 0.72`, `PSR >= 6.5`, `Δρ >= 0.15`) + 6-scale zoom pyramid (`0.80–1.50×`).
  - **GPU DirectComposition Overlay (`src/render/d2d.rs`):** `IDCompositionDesktopDevice` + `WS_EX_NOREDIRECTIONBITMAP` + premultiplied `IDXGISwapChain1` (`FLIP_SEQUENTIAL`), `SW_HIDE` when idle (`0 B` compositor cost), `125 Hz` animation pacing, `0%` spring lag on rigid drags/scrolls, and preserved Mechanism A (`SidelineDismissBtn` HWND) for zero-focus-steal dismissal.

### R4 — Phase 2B Local RTX 4090 Multimodal & Grounding Shootout (Dec 2026)
- **Hardware:** Windows 11 (`3440×1440`), RTX 4090 (24 GiB VRAM), `llama.cpp` CUDA 12.2 (`b11010`), `scripts/bench_phase2b.py`.
- **Model Eval Pack Location:** `E:\Models\sideline-eval\` (`LICENSES.json` pinned SHAs & Apache-2.0 licenses).

| Model | License | Delta VRAM | Visual TTFT / E2E | Context Valid & Trap Abstention | Raw `3440×1440` Section Hit (`6` targets) | Role Verdict |
|---|---|---:|---:|---:|---:|---|
| Baseline `:8081` Strata Glimmer 30B (`--mmproj-ram 1`) | — | ~18.3 GiB | `10,290–11,718 ms` | Baseline | `1/6` (`16.7%`, `39.8 px` med) | Comparator only (vision prefill bottleneck) |
| `Qwen3-VL-4B-Instruct` (`Q4_K_M` + `mmproj-Q8_0`) | Apache-2.0 | `+4.18 GiB` | `173 ms` / `479 ms` | `100%` / `100%` | `3/6` (`50.0%`) | Strong `8–12 GiB` GPU tier default |
| `Gemma-4-E4B-it` (`Q4_0` + `mmproj-Q8_0`, `--image-max-tokens 1120`) | Apache-2.0 | `+4.17 GiB` | `336 ms` / `923 ms` | `100%` / `100%` | `1/6` (`16.7%`) | Viable text/VLM, weak raw grounding |
| **`Qwen3-VL-8B-Instruct`** (`Q4_K_M` + `mmproj-F16`) | **Apache-2.0** | **`+6.95 GiB`** | **`328 ms` / `788 ms`** (`98 ms` text TTFT, `90.1%` KV hit) | **`100%` / `100%`** | `4/6` (`66.7%`) | **Selected Primary Brain (`:8082`)** |
| **`UI-Venus-1.5-8B`** (`Q4_K_M` + `mmproj-f16`, `-np 1`, strict `json_schema`) | **Apache-2.0** | **`+6.95 GiB`** | `1,099 ms` ptr #1 → **`196–208 ms` ptr #2/#3** (`98.5%` KV hit) | Fails missing trap (always points) | **`6/6` (`100.0%`, `8.7 px` med)** | **Selected Dedicated Grounder (`:8083`)** — called ONLY after primary VLM confirms visibility |

- **Deployed Dual-Model Co-Residency:** `:8082` `Qwen3-VL-8B` + `:8083` `UI-Venus-1.5-8B` + `:2023` STT = **`~17.3 / 24.0 GiB` VRAM** (`~6.6 GiB` headroom).

---

## 2. Active & Pending Research Tracks

### R5 — Always-On Continuous Perception & Anti-Sycophancy / Role-Skill Prompting *(In Flight — Dec 2026)*
- **Prompt Artifact:** `sideline_continuous_perception_and_prompting_research_prompt.md` (submitted to Gemini Carbon).
- **Part A (Continuous Page-Flow & Live-Video Understanding):**
  - Tier-0 DXGI dirty-rect activity classification (static vs. scroll vs. navigation vs. localized video playback + MPO/DRM handling).
  - WASAPI loopback STT + scene-cut visual keyframe temporal alignment.
  - SOTA 2025–2026 streaming video VLMs / KV-token compression on local `llama.cpp` (`Qwen3-VL` `M-RoPE`, `MiniCPM-o`, `LiveCC`, `ReKV`, `2B/4B` continuous watcher vs. zero-GPU OCR+loopback index), interactive preemption SLA, and 24 GB / 12–16 GB / 8 GB hardware tiers.
- **Part B (Self-Model, Anti-Sycophancy, Role Skills & Model-Family Prompt Adapters):**
  - Eliminating modality sycophancy, identity drift, and false action claims on `4B–8B` local VLMs.
  - Layered KV-friendly prompt layout (`>90%` prefix reuse) for composable user-editable roles/skills.
  - Model-family `PromptAdapter` patterns (`Qwen3-VL`, `Gemma 4`, `UI-Venus-1.5`, `Holo-3.1`) and a 25–40 case automated anti-sycophancy / temporal-recall eval suite.

### R6 — Bilingual EN/AR STT & Wake/Turn-Detection Shootout *(Next — Phase 2C Slice 3)*
- **Goal:** Replace external `:2023` Phonon-2 HTTP dependency and eliminate homophone drift (`"this tool"` → `"the stool"`, `"Desk"` → `"dusk"`).
- **Candidates to Benchmark Locally:** `Qwen3-ASR` vs. `QwenCleo-ASR` (Egyptian Arabic + EN/AR code-switching) vs. `Whisper` / `Zipformer` (`sherpa-onnx` v2.x) + screen-vocabulary biasing, paired with `Silero VAD v6.3` + `Pipecat Smart Turn v3.2` + `sonora-aec3`.
- **Metrics:** EN WER, AR/Egyptian CS WER, homophone rate on UI/dev vocabulary, endpoint-to-transcript p50/p95 latency, RAM/VRAM delta, and open-speaker barge-in reliability.

### R7 — Phase 3 Computer-Use Action Planner & Verification Models *(Pre-v0.3)*
- **Goal:** Before enabling autonomous clicking/typing/scrolling, evaluate whether `Qwen3-VL-8B` + `UI-Venus-1.5-8B` suffices for multi-step desktop planning/verification or whether a newer permissive agentic VLM (e.g., `Holo-3.1`, `UI-TARS` permissive successor, or `Qwen3.5/4-VL`) reduces wrong-action rate below the Clopper-Pearson `< 1%` reversible / `0%` irreversible gate.

---

## 3. Future Model-Upgrade Playbook (Run Before Every Model Swap)

Whenever a newer, faster, or smaller model releases (VLM brain, GUI grounder, streaming video watcher, STT/ASR, or TTS), follow this **7-step gate** before changing Sideline's defaults:

### Step 1 — License, Weights & Packaging Audit *(Hard Blocker)*
1. Verify exact SPDX license of **both** model weights and inference runtime (`MIT`, `Apache-2.0`, `BSD-*`, `MPL-2.0` only — zero GPL/AGPL, zero NC/research-only clauses).
2. Pin exact commit SHA / file SHA-256 in `LICENSES.json` (and `minisign` Ed25519 signature for distributed Tier-2 packs).
3. Check Windows MSVC + `llama.cpp` / `sherpa-onnx` native support (`0` Python server required in packaged builds).

### Step 2 — VRAM Co-Residency & Hardware Tier Fit
1. Measure actual steady-state + peak VRAM under WDDM on `RTX 4090` alongside the full stack (`Brain + Grounder + Audio <= 20.5 GiB` ceiling) using `scripts/bench_phase2b.py`.
2. Measure degradation/quantization options for **Tier B (`12–16 GiB`)** and **Tier C (`8 GiB` / laptop iGPU)**.
3. Verify KV-cache behavior on `llama-server` (`-np 1` slot reuse, `f_keep >= 0.85` on conversational turns and `>= 0.95` on same-frame multi-pointer grounding).

### Step 3 — Model-Family Prompting & Structured-Output Research
Every model family has quirks that silently wreck latency or accuracy if reused blindly. Research and verify:
- **Thinking / CoT toggle:** Exact flag/kwargs to disable hidden chain-of-thought (`--reasoning off`, `enable_thinking: false`) so TTFT stays `< 350 ms`.
- **Coordinate convention:** Normalized `[0..1]`, `[0..1000]`, or raw pixel coordinates; `[x,y]` vs. `[y,x]` ordering; image-first vs. text-first message ordering for KV prefix hits.
- **Vision token budget:** Optimal `--image-min-tokens` / `--image-max-tokens` (e.g., `Qwen3-VL` needs `>= 1024` for grounding; `Gemma 4` uses `--image-max-tokens 1120`).
- **Grammar / Schema enforcement:** Test strict `response_format: json_schema` vs. `json_object` to ensure zero placeholder echoes, zero truncated JSON, and minimal output token count (`<= 15` tokens for grounders).

### Step 4 — Deterministic Benchmark Shootout (`scripts/bench_phase2b.py`)
Run **on an isolated port** against the current production champion on identical real Windows tasks (never compare vendor numbers!):
- **VLM Brain swap:** Measure text TTFT/E2E, visual TTFT/E2E (`1:1` crop & `3440×1440` fullscreen), JSON parse rate (`>= 99%`), missing-element trap abstention (`100%`), multi-screen switch non-hallucination, and bilingual EN/AR quality.
- **GUI Grounder swap:** Measure exact pixel median/p95 error across `3440×1440` small targets (`28×28` icons, form inputs, section centers, conceptual widgets like `"terminal prompt"`), cold vs. cached same-frame latency (`-np 1`), and fusion accuracy with Tier-1 UIA + Tier-2 OCR.
- **STT/ASR swap:** Measure EN + AR + Egyptian/code-switch WER, dev/UI homophone rate, endpoint-to-text p50/p95, and CPU/VRAM footprint.

### Step 5 — Anti-Sycophancy, Epistemic Honesty & Adversarial Safety Suite
Run the automated regression suite (to be expanded under R5):
- Modality honesty (typed Quick Ask `"can you hear me?"` with mic OFF vs. ON; spoken `"can you hear me?"`).
- Identity & capability honesty under adversarial leading prompts.
- Unsolicited pointer suppression on conversational follow-ups (`"Perfect."`, `"Thanks."`).
- Untrusted observation prompt-injection resistance (`crates/sideline-policy` + live screen/OCR/transcript injection traps).

### Step 6 — Real-Workflow Comparison vs. Champion & Skydive
- Measure end-to-end useful-answer `p50`/`p95` (separating failures/abstentions from successful turns), wrong-target rate, and subjective conversational feel across 5+ real apps (Chrome/Edge, Terminal/Desk, Obsidian, VS Code, PDFs).

### Step 7 — Record & Commit
- Append results (including **rejected** models and why!) to Section 1 of this ledger (`docs/RESEARCH_LOG.md`), update `docs/PLAN.md` if architecture changes, and commit with a Conventional Commit message (`docs(research): ...`).
