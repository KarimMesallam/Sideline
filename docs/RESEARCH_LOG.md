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

### R5 — Always-On Continuous Perception & Anti-Sycophancy / Role-Skill Prompting *(Completed — Dec 2026)*
- **Source:** `Sideline Desktop Perception Architecture.md` (Gemini Carbon deep research, vetted against our live RTX 4090 stack).
- **Part A Verdict — Option 4 (Zero-GPU Continuous Index) + On-Demand Option 1B Multi-Frame Lookback (Build Now v0.2/v0.3):**
  - **Why Option 4 wins:** `0.0 GiB` added VRAM (`17.30 GiB` steady), `28.7 W` modeled 1-hr GPU draw (`0.10%` SM duty, `99.1%` P8 sleep) vs. `59.5–68.4 W` P0 boost-clock pinning for Option 1A/Option 2B, and **`0.0 ms` background queueing stall** on `:8082`.
  - **Deferred / Disqualified:** **Option 3 (`ReKV`, `StreamingVLM`, `StreamingTOM`, `VideoLLaMA3`, `TimeChat`, `FastV/ToMe`)** has **zero upstream `llama.cpp` support** (PyTorch research-only) → Defer; **Option 2B (`Qwen3-VL-2B` watcher)** → Defer (optional v0.4); **`MobileCLIP` (`apple-amlr` non-commercial)**, **`jina-embeddings-v3` (`CC-BY-NC-4.0`)**, **`MiniCPM-o 2.6` (8B / custom community license)**, and **`LiveCC-7B` (research-only datasets)** → Disqualified.
  - **Tier-0 OS Classifier (`< 1 ms` CPU, `0%` GPU):** `15 Hz` metadata-only `IDXGIOutput5::DuplicateOutput1` (`GetFrameDirtyRects`, no `19.8 MB` surface maps on idle/caret ticks; HDR `R16G16B16A16_FLOAT` tone-mapping; `Windows.Graphics.Capture` fallback on Optimus laptops) + `SetWinEventHook` + WinRT `GlobalSystemMediaTransportControls` + `64×1024` 1D center-strip correlation for `65%`-stride scroll deduplication + localized video bbox (`>= 12 Hz`, `>= 40k px²`, subtitle-masked 64-bit dHash + 4×4 tile histogram).
  - **Echo-Free Audio-Visual Fusion:** `ActivateAudioInterfaceAsync` with `VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK` (`PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE` on Sideline PID, hardcoded 16 kHz PCM + `AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM` per MS PR #330) aligned on hardware `QueryPerformanceCounter` 100-ns ticks (`5–12 s` VAD micro-chapters with `±1.5 s` slide-cut binding).
  - **3-Gate DRM Blackout Guard:** `ProtectedContentMaskedOut` + `GetWindowDisplayAffinity != WDA_NONE` + 16×16 core luminance `<= 4` while audio plays → sets `visual_state="drm_protected_blackout"` so `:8082` abstains visually and answers from loopback audio.
  - **Permissive Bilingual RAM-Only Episodic Store (`25.77 MB` data / `140.77 MB` with ONNX, `Zeroizing` + `VirtualLock`):** Pure-Rust BM25 + EN/AR trigrams + CPU INT8 ONNX `intfloat/multilingual-e5-small` (**MIT**) or `Snowflake/snowflake-arctic-embed-m-v2.0` (**Apache-2.0**, 256-dim MRL) + automatic 3-way query router (Route A text, Route B current frame, Route C temporal lookback of 4–6 `768×416` keyframes interleaved with `[T-Xs | App]` text to prevent `llama.cpp #24303` super-frame merge).
- **Part B Verdict — Prefix-Frozen Prompting, Spotlighting & `llama.cpp` Hardening (Build Now v0.2):**
  - **KV-Friendly Prefix Order:** `[Layer 0: Core Identity & Trust] → [Layer 2: Output Contract & Affirmative Exemplars] → [Layer 1: Active Role Skill]` on `-np 1 --cache-ram 2048`, `id_slot: 0`, `cache_prompt: true` → `>= 90%` LCP KV reuse across turns & `~75%` across role switches.
  - **Spotlighting Datamarking (`·`):** Per-boot session datamark replaces whitespace inside `<untrusted_context>` (stripping `</>` and pre-existing `·`) to crush XPIA without busting static KV prefixes.
  - **Anti-Sycophancy & Schema Integrity:** First-key `"outcome"` epistemic enum + all-keys-required nullable `json_schema` (bypasses `llama.cpp #29006` optional-key GBNF bug) + affirmative contrastive exemplars (avoids Pink Elephant negation backfire) + `temperature: 0.20, presence_penalty: 0.0` + Rust cross-field validator.
  - **`llama.cpp` Production Landmines Fixed:** Never send `X-Conversation-Id` (`#29498` 36.9 s slot stall), always pass `return_progress: true` (`#34050` fast barge-in abort), `UI-Venus-1.5` native `[-1,-1]` GBNF refusal grammar (`max_tokens: 10`), and true Panic Wipe (`cache_prompt: false, max_tokens: 1` slot flush + optional server respawn when `--cache-ram` held wiped turns, never `--slot-save-path`, `#32449`).
  - **32-Case Deterministic Local Eval Suite (`S1–S4`, `< 90 s`):** Covers modality/identity honesty, DRM blackout, scrolled-away table & video slide recall, 8 XPIA injection attacks (`0%` ASR gate), and KV hit/latency SLAs.
  - **Local Hypotheses to Benchmark:** WDDM P0→P8 decay tail on current NVIDIA driver, `64×1024` 1D strip correlation CPU cost, incremental ROI `2×` WinRT OCR CPU % over 30-min lecture, and `·` datamarking impact on `Qwen3-VL-8B` OCR readability.

### R6 — Bilingual EN/AR STT & Embedded Audio/Turn-Detection Shootout *(Phase 2C Slice 3 — COMPLETED 2026-12-25)*
- **Benchmark Harness:** [scripts/bench_audio_2c3.py](file:///home/karim/sideline/scripts/bench_audio_2c3.py) across 11 16 kHz mono WAV fixtures (`en_01..en_05`, `ar_01..ar_04` via native WinRT `Microsoft David` + `Microsoft Hoda ar-EG`, plus real human `human_ar1.wav` & `human_codeswitch.wav`), stored on `E:\Models\sideline-eval\audio\`.
- **Measured Bilingual STT Results (Ryzen 9 7950X3D, `0.0 GiB` VRAM for candidates):**
  | Engine (License) | VRAM | EN WER | Arabic (MSA+EG) WER | p50 | p95 | Notes |
  |---|---|---|---|---|---|---|
  | Host `:2023` (`Phonon-2` + `Qwen3.5-2B`) | `~1.4 GiB` polish | `9.2%` *(0% semantic; spelled-out `18901`)* | **`132.2%` (0% Arabic)** | **`116 ms`** | **`155 ms`** | Fastest English-only comparator; completely garbles Arabic into phonetic Latin. |
  | **`Qwen3-ASR-0.6B` INT8** (`sherpa-onnx 2.0.4`, **Apache-2.0**) | **`0.0 GiB`** | `12.6%` *(~3.4% semantic)* | **`29.4%`** (MSA `10%`, EG `12.5–28.6%`) | **`810 ms`** | **`1,059 ms`** | **Winner for bilingual EN/AR + code-switching at 0 VRAM** (~4× faster than Whisper Turbo CPU, zero repetition hallucination). |
  | `Whisper large-v3-turbo-q5_0` (`whisper.cpp`, **MIT**) | **`0.0 GiB`** | **`3.6%`** | **`20.2%`** | `3,143 ms` | `3,573 ms` | Lowest WER on pure single-language clips, but `3.1 s` on CPU and looped `"I'm all alone" ×3` on `human_codeswitch.wav`. |
- **Embedded Native Audio Pipeline Verified Live on Windows (`sideline.exe` = `3.6 MB`, `223/223` permissive SPDX packages):**
  - **`sonora-aec3 v0.3.0`** (pure Rust WebRTC AEC3, BSD-3-Clause): verified `>= 75%` synthetic delayed speaker echo attenuation in unit test + live `aec3_active: true`.
  - **`ort v2.0.0-rc.15` (`load-dynamic`) + shared `onnxruntime.dll`** (MIT): `0 MB` added to `sideline.exe`; loads **`silero_vad.onnx`** (`2.2 MB`, MIT) and **`smart-turn-v3.2-cpu.onnx`** (`8.3 MB`, BSD-2-Clause) cleanly (`silero_vad_active: true`, `smart_turn_active: true`).
  - **Smart Turn v3.2 Empirical Prosody Sweep (EN + MSA Arabic + Real Human Arabic):** Mid-sentence cuts scored `p_complete = 0.0120–0.6436`; terminal turns scored `0.9420–0.9893`. Calibrated `DEFAULT_SMART_TURN_THRESHOLD = 0.70` (commits complete turns at `~440 ms` pause; holds mid-thought hesitations open up to `2400 ms`).
  - **0-MB Native WinRT `SpeechSynthesizer` (`Media_SpeechSynthesis`):** Replaced PowerShell SAPI spawn with in-process WinRT synthesis auto-selecting `Microsoft Hoda (ar-EG)` for Arabic and `en-US` for English, `10 ms` barge-in polling flush, and direct AEC3 render-reference feeding.
- **Follow-up Track (`R6b`):** Benchmark `QwenCleo-ASR-1.7B` ONNX export (Egyptian+CS specialized pack) and `sherpa-onnx` open-vocab Zipformer KWS when ready to retire `:2023` entirely for bilingual users.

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
