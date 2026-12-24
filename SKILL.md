---
name: sideline
description: >
  Draw unobtrusive, click-through spatial annotations, pointers, underlines, and paced
  multi-bubble replies directly on the user's screen via the local `sideline` MCP server
  (`say`, `point`, `stream_update`, `clear`, `list_targets`, `configure`). Use whenever
  guiding the user visually, answering questions directly on screen without cluttering
  their active window, or pointing at UI controls, text lines, charts, video regions, or windows.
---

# Sideline — On-Screen Spatial Communication

Sideline renders click-through glass overlays directly on the user's desktop (`0 MiB` GPU VRAM, `0px` window tracking drift, automatic blank-space placement, and overlap self-correction).

## 1. Pick the Right Primitive (`say` vs `point`)

- **Unanchored conversational replies, summaries, or status updates → `say` (NO arrow, NO title by default):**
  - Never draw a pointer arrow when you are simply answering a question or explaining something.
  - Omit `title` on conversational bubbles (clean body-only bubbles look calmer and less noisy); only add `title` for explicit alerts or step labels.
  - Break multi-part answers into **2–3 short, scannable bubbles** (`messages: [...]`, 1–2 concise sentences per bubble) so Sideline streams Bubble 1 at reading speed, pauses naturally (`pause_ms: 520`), and glides Bubble 2 right underneath at identical width in the quietest blank zone of the screen.
  - Reuse the same `thread` name (e.g. `"reply"`) to continue stacking under an active conversation; call `clear({thread: "reply"})` before starting a new topic.
- **Referring to something specific on screen → `point`:**
  - **Window by name or active window:** `window: "active"` or `window: "Chrome"` (tracks window drags at `0px` drift, auto-flips at screen edges, hides automatically if covered).
  - **UI button / panel (from `cua-driver`):** pass `hwnd` + `target_rect: [x, y, w, h]`, `target_style: "ring"`.
  - **Non-button visual targets (chart peak, video frame, Blender viewport, paragraph, metric):** pass normalized `0.0..1.0` coordinates via `rel_point: [u, v]` (`target_style: "beacon"`) or `rel_rect: [u1, v1, u2, v2]` (`target_style: "underline"` for lines of text/numbers!). Works screen-wide OR window-relative when `window` is also set.

## 2. Keep the Screen Calm & Respectful
- **Short copy:** 1 sentence per callout, 1–2 sentences per `say` bubble. Never dump markdown walls or code blocks onto the screen.
- **Live updates:** Use `stream_update({id, append})` to stream incremental findings or status changes into an existing card instead of spawning duplicates.
- **Semantic styles:** `info` (sky, neutral guidance), `action` (emerald, confirmed/next step), `warn` (amber, caution/discrepancy), `danger` (coral, destructive/error).
- **Clean up:** Set `ttl_ms` (e.g. `8000`–`15000`) on transient tips, or call `clear()` once the user finishes the task so their desktop stays spotless.
