# Sideline

A compact (~720 KB), zero-dependency, click-through **spatial screen companion daemon & MCP server** written in Rust for local AI agents.

Sideline sits quietly on the sideline of your desktop — streaming paced multi-bubble replies in unobtrusive blank screen space, or pointing cleanly at **anything** on screen (UI buttons, paragraphs, chart peaks, video frames, code lines, or moving windows) with zero GPU LLM VRAM impact.

---

## Key Features
- **Single Standalone Binary (~720 KB Windows, ~675 KB Linux):** Zero Python, zero Electron, zero runtime DLLs, `0 MiB` LLM VRAM impact.
- **Unanchored Paced Multi-Bubble Replies (`say`):** When answering a question (not pointing at something), Sideline picks the quietest open screen zone via a 48×24 pixel edge-energy grid and streams cohesive, identical-width bubbles one underneath the other with a natural reading-speed pause between bubbles — zero arrows, zero clutter.
- **Point at Anything (`point`):** Anchor to any live window (`window="active"` or title substring, `0px` drag drift, auto edge-flip, Z-order occlusion hiding), raw UIA pixel rects, OR normalized `0.0..1.0` coordinates (`rel_point` / `rel_rect`, screen- or window-relative) with `beacon`, `ring`, `underline`, or `none` target styles.
- **Native Direct2D + DirectWrite Rendering (Windows 11):** ClearType text, dark-obsidian gradient glass cards, luminous accent bars, cubic ease-out entrance, animated Bezier arrows, dual-ring sonar attention pulse, and 100% click-through (`WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE`).
- **Global Overlap Self-Correction & Arrow Untangling:** Symmetric 2D minimum-translation relaxation (`<0.1 ms`) separates clustered callouts and untangles crossing arrows automatically.
- **User-Adjustable Settings (`config.json` + Embedded `/settings` UI):** Served straight from the binary at `http://127.0.0.1:18901/settings` — identical on Windows & macOS, saved to `%APPDATA%\sideline\config.json` / `~/.config/sideline/config.json`.
- **Zero-Dep MCP Server + Reusable Agent Skill:** 6 semantic tools (`say`, `point`, `stream_update`, `clear`, `list_targets`, `configure`) over stdio JSON-RPC 2.0 + drop-in [SKILL.md](SKILL.md).

---

## Quick Start

### 1. Run the Daemon (Windows)
```powershell
sideline.exe serve --port 18901
```
Open Settings & Live Lab: `http://127.0.0.1:18901/settings`

### 2. Wire Up MCP + Skill
```json
{
  "mcpServers": {
    "sideline": {
      "command": "sideline",
      "args": ["mcp", "--port", "18901"]
    }
  }
}
```
Copy `SKILL.md` into your agent's skills directory (e.g. `~/.agents/skills/sideline/SKILL.md`).

### 3. CLI Examples
```bash
# Paced multi-bubble reply in the quietest open spot on screen (no arrow)
sideline say --title "SIDELINE" --text "Checked your logs — all 5 containers are healthy." --text "Latency dropped 42% after the Nginx fix."

# Underline a normalized region (0..1) on screen or inside an app
sideline point --rel-rect 0.35,0.42,0.56,0.46 --target-style underline --style warn --title "KEY METRIC" --text "Revenue delta +300 EUR."

# Point at the active window (tracks moves at 0px drift)
sideline point --window active --title "FOCUS" --text "Drag this window near the edge to see auto-flip."

# Clear one thread or everything
sideline clear --thread reply
sideline clear
```

---

## Testing & Verification

```bash
cargo test                                         # 22 pure-Rust unit tests (<0.01s)
cargo clippy --all-targets -- -D warnings          # 0 warnings (Linux)
cargo clippy --target x86_64-pc-windows-msvc -- -D warnings  # 0 warnings (Windows)
python.exe test_live_rs.py sideline.exe ./test-out # Live Windows Win32 + Direct2D visual suite
```
