//! Zero-dependency stdio JSON-RPC 2.0 MCP server for LLMs (`sideline mcp`).
//!
//! Lean 6-tool semantic surface:
//!   - `say`           : unobtrusive floating reply bubble(s) with NO arrow — supports paced multi-bubble stacks!
//!   - `point`         : anchored spatial pointer (window, button, text, chart, video region via pixels or 0..1 rel coords)
//!   - `stream_update` : live-append text or update title/style without re-entering
//!   - `clear`         : remove one annotation/thread or clear all
//!   - `list_targets`  : list visible open windows + active overlay scene
//!   - `configure`     : adjust/persist user settings (reading speed, font size, opacity, pulse, curve)

use serde_json::{json, Value};
use std::io::{BufRead, Write};

pub trait DaemonTransport {
    fn request(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, String>;
}

pub fn tools_manifest() -> Value {
    json!({
        "tools": [
            {
                "name": "say",
                "description": "Show unobtrusive floating reply bubble(s) in a quiet blank zone of the screen with NO pointer arrow. Supports a single message OR a paced multi-bubble conversational stack (`messages: [...]`) where each bubble appears smoothly underneath the previous one at the same width after a reading-speed beat.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "text": { "type": "string", "description": "Single bubble text (appends under the thread if `thread` already exists)." },
                        "messages": { "type": "array", "items": { "type": "string" }, "description": "Ordered list of short bubbles that appear one after another right underneath each other at matching width." },
                        "thread": { "type": "string", "description": "Optional thread ID (default 'reply') so consecutive bubbles stack cleanly underneath each other." },
                        "title": { "type": "string", "description": "Optional uppercase kicker shown on the first bubble of the thread (e.g. 'SIDELINE')." },
                        "style": { "type": "string", "enum": ["info", "action", "warn", "danger"], "default": "info" },
                        "position": { "type": "string", "enum": ["auto", "top-right", "mid-right", "bottom-right", "top-left", "mid-left", "bottom-left"], "default": "auto" },
                        "pause_ms": { "type": "integer", "default": 520, "description": "Natural beat pause (ms) after one bubble finishes streaming before the next appears." },
                        "width": { "type": "integer", "description": "Optional fixed bubble width in px (otherwise matched automatically across the thread)." },
                        "stream_cps": { "type": "number", "description": "Optional reading-speed override in chars/sec (0 = instant)." },
                        "ttl_ms": { "type": "integer", "description": "Optional auto-fade timeout in ms after the bubble finishes streaming (implies retention='timed')." },
                        "retention": { "type": "string", "enum": ["timed", "until_next", "until_dismissed"], "description": "Reply visibility policy: 'timed' auto-fades after ttl_ms, 'until_next' stays until next request, 'until_dismissed' stays across requests until explicit dismissal/ack." }
                    }
                }
            },
            {
                "name": "point",
                "description": "Point at ANYTHING on screen (button, paragraph, chart peak, video frame, code line, window) with a crisp glass callout, highlight, or note. Supports window names ('active' or substring), raw pixel rects, OR normalized 0..1 coordinates (`rel_point` / `rel_rect`) relative to the screen or a named window.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "text": { "type": "string", "description": "Concise guidance text shown in the card or highlight badge." },
                        "title": { "type": "string", "description": "Optional short uppercase kicker header." },
                        "kind": { "type": "string", "enum": ["callout", "note", "highlight"], "default": "callout" },
                        "style": { "type": "string", "enum": ["info", "action", "warn", "danger"], "default": "info" },
                        "target_style": { "type": "string", "enum": ["auto", "beacon", "ring", "underline", "none"], "default": "auto", "description": "Visual marker on the target: 'beacon' (dot for points/charts), 'ring' (box for UI controls), 'underline' (clean line under text/metrics), 'none'." },
                        "window": { "type": "string", "description": "Target window: 'active' for foreground window, case-insensitive title substring (e.g. 'Chrome'), or omit for screen-wide targeting." },
                        "hwnd": { "type": "integer", "description": "Optional exact window handle." },
                        "target_rect": { "type": "array", "items": { "type": "integer" }, "minItems": 4, "maxItems": 4, "description": "Exact physical [x, y, w, h] rect." },
                        "focal_point": { "type": "array", "items": { "type": "integer" }, "minItems": 2, "maxItems": 2, "description": "Exact physical [x, y] screen focal point." },
                        "rel_point": { "type": "array", "items": { "type": "number" }, "minItems": 2, "maxItems": 2, "description": "Normalized [u, v] in 0.0..1.0 (relative to `window` if given, else full monitor work area) — ideal for vision models pointing at anything!" },
                        "rel_rect": { "type": "array", "items": { "type": "number" }, "minItems": 4, "maxItems": 4, "description": "Normalized [u1, v1, u2, v2] in 0.0..1.0 (relative to `window` if given, else monitor) — great for underlining text or circling regions." },
                        "anchor": { "type": "string", "enum": ["center", "top-left", "top-right", "bottom-left", "bottom-right", "top", "bottom"] },
                        "prefer": { "type": "string", "enum": ["auto", "margin", "left", "top", "bottom"], "default": "auto" },
                        "id": { "type": "string" },
                        "stream_cps": { "type": "number" },
                        "ttl_ms": { "type": "integer" },
                        "retention": { "type": "string", "enum": ["timed", "until_next", "until_dismissed"] },
                        "pulse": { "type": "boolean", "default": true }
                    },
                    "required": ["text"]
                }
            },
            {
                "name": "stream_update",
                "description": "Append live streaming text or update title/style/ttl on an existing annotation or bubble without replaying its entrance animation.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "append": { "type": "string" },
                        "text": { "type": "string" },
                        "title": { "type": "string" },
                        "style": { "type": "string", "enum": ["info", "action", "warn", "danger"] },
                        "ttl_ms": { "type": "integer" },
                        "retention": { "type": "string", "enum": ["timed", "until_next", "until_dismissed"] }
                    },
                    "required": ["id"]
                }
            },
            {
                "name": "clear",
                "description": "Remove one annotation by `id`, one bubble stack by `thread`, or omit both to clear everything from the screen.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "id": { "type": "string" },
                        "thread": { "type": "string" }
                    }
                }
            },
            {
                "name": "list_targets",
                "description": "List visible open desktop windows (hwnd, title, rect) and currently active Sideline annotations/bubbles.",
                "inputSchema": {
                    "type": "object",
                    "properties": {}
                }
            },
            {
                "name": "configure",
                "description": "Adjust user Sideline settings (reading speed, font size, opacity, arrow curve, sonar pulse). Set persist=true to save to config.json.",
                "inputSchema": {
                    "type": "object",
                    "properties": {
                        "font_family": { "type": "string", "description": "Any installed system font family name (see GET /fonts)." },
                        "font_size": { "type": "number", "description": "Preferred font size in px (12..72, default 24; adapts automatically on smaller screens)." },
                        "theme": { "type": "string", "enum": ["obsidian", "frost", "minimal", "contrast"], "description": "Visual theme preset." },
                        "exclude_from_capture": { "type": "boolean", "description": "Hide overlay from screenshots/screen-sharing via WDA_EXCLUDEFROMCAPTURE (false during debugging; true at production readiness)." },
                        "stream_cps": { "type": "number" },
                        "card_opacity": { "type": "integer" },
                        "max_card_width": { "type": "integer", "description": "Maximum card width in px (240..1400, default 520)." },
                        "curve_strength": { "type": "number" },
                        "entrance_ms": { "type": "integer" },
                        "pulse_enabled": { "type": "boolean" },
                        "persist": { "type": "boolean", "default": false }
                    }
                }
            }
        ]
    })
}

pub fn handle_rpc(req: &Value, transport: &dyn DaemonTransport) -> Option<Value> {
    let method = req.get("method").and_then(Value::as_str).unwrap_or("");
    let id = req.get("id").cloned()?;

    let result = match method {
        "initialize" => Ok(json!({
            "protocolVersion": "2024-11-05",
            "capabilities": { "tools": {} },
            "serverInfo": {
                "name": "sideline",
                "version": env!("CARGO_PKG_VERSION")
            }
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(tools_manifest()),
        "tools/call" => {
            let params = req.get("params").cloned().unwrap_or(Value::Null);
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            match dispatch_tool(name, &args, transport) {
                Ok(val) => Ok(json!({
                    "content": [{ "type": "text", "text": serde_json::to_string(&val).unwrap_or_default() }],
                    "isError": false
                })),
                Err(msg) => Ok(json!({
                    "content": [{ "type": "text", "text": msg }],
                    "isError": true
                })),
            }
        }
        _ => Err((-32601, format!("Method not found: {method}"))),
    };

    match result {
        Ok(res) => Some(json!({ "jsonrpc": "2.0", "id": id, "result": res })),
        Err((code, msg)) => Some(json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": { "code": code, "message": msg }
        })),
    }
}

fn dispatch_tool(name: &str, args: &Value, transport: &dyn DaemonTransport) -> Result<Value, String> {
    match name {
        "say" => transport.request("POST", "/say", Some(args)),
        "point" => transport.request("POST", "/point", Some(args)),
        "stream_update" => {
            let id = args
                .get("id")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "missing required 'id'".to_string())?;
            transport.request("PATCH", &format!("/annotations/{id}"), Some(args))
        }
        "clear" => {
            if let Some(id) = args.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                transport.request("DELETE", &format!("/annotations/{id}"), None)
            } else if let Some(th) = args.get("thread").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                transport.request("DELETE", &format!("/threads/{th}"), None)
            } else {
                transport.request("DELETE", "/annotations", None)
            }
        }
        "list_targets" => {
            let wins = transport.request("GET", "/windows", None)?;
            let scene = transport.request("GET", "/debug/scene", None)?;
            Ok(json!({
                "windows": wins.get("windows").cloned().unwrap_or(json!([])),
                "annotations": scene.get("items").cloned().unwrap_or(json!([])),
                "virtual_screen": scene.get("virtual_screen").cloned().unwrap_or(json!([]))
            }))
        }
        "configure" => transport.request("POST", "/config", Some(args)),
        _ => Err(format!("Unknown tool: {name}")),
    }
}

pub fn serve_stdio<R: BufRead, W: Write>(
    mut reader: R,
    mut writer: W,
    transport: &dyn DaemonTransport,
) -> std::io::Result<()> {
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line)?;
        if n == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Value = match serde_json::from_str(trimmed) {
            Ok(v) => v,
            Err(e) => {
                let err = json!({
                    "jsonrpc": "2.0",
                    "id": Value::Null,
                    "error": { "code": -32700, "message": format!("Parse error: {e}") }
                });
                writeln!(writer, "{err}")?;
                writer.flush()?;
                continue;
            }
        };
        if let Some(resp) = handle_rpc(&req, transport) {
            writeln!(writer, "{resp}")?;
            writer.flush()?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct MockTransport {
        calls: RefCell<Vec<(String, String, Option<Value>)>>,
    }

    impl MockTransport {
        fn new() -> Self {
            Self { calls: RefCell::new(Vec::new()) }
        }
    }

    impl DaemonTransport for MockTransport {
        fn request(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, String> {
            self.calls.borrow_mut().push((method.into(), path.into(), body.cloned()));
            match path {
                "/windows" => Ok(json!({ "windows": [{ "hwnd": 101, "title": "Chrome", "rect": [0, 0, 1200, 800] }] })),
                "/debug/scene" => Ok(json!({ "virtual_screen": [0, 0, 1920, 1080], "items": [] })),
                _ => Ok(json!({ "ok": true, "id": "p1" })),
            }
        }
    }

    #[test]
    fn mcp_initialize_and_six_tools_list() {
        let tr = MockTransport::new();
        let init = handle_rpc(&json!({"jsonrpc":"2.0","id":1,"method":"initialize"}), &tr).unwrap();
        assert_eq!(init["result"]["serverInfo"]["name"], "sideline");

        let list = handle_rpc(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}), &tr).unwrap();
        let tools = list["result"]["tools"].as_array().unwrap();
        let names: Vec<&str> = tools.iter().map(|t| t["name"].as_str().unwrap()).collect();
        assert_eq!(names, vec!["say", "point", "stream_update", "clear", "list_targets", "configure"]);
    }

    #[test]
    fn mcp_say_point_stream_and_clear_thread() {
        let tr = MockTransport::new();
        let r0 = handle_rpc(
            &json!({"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"say","arguments":{"thread":"chat","messages":["One","Two"]}}}),
            &tr,
        ).unwrap();
        assert_eq!(r0["result"]["isError"], false);

        let r1 = handle_rpc(
            &json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"point","arguments":{"rel_point":[0.5,0.4],"target_style":"underline","text":"Key line"}}}),
            &tr,
        ).unwrap();
        assert_eq!(r1["result"]["isError"], false);

        let r2 = handle_rpc(
            &json!({"jsonrpc":"2.0","id":12,"method":"tools/call","params":{"name":"clear","arguments":{"thread":"chat"}}}),
            &tr,
        ).unwrap();
        assert_eq!(r2["result"]["isError"], false);

        let calls = tr.calls.borrow();
        assert_eq!(calls[0].1, "/say");
        assert_eq!(calls[1].1, "/point");
        assert_eq!(calls[2].0, "DELETE");
        assert_eq!(calls[2].1, "/threads/chat");
    }

    #[test]
    fn mcp_stdio_ignores_notifications_and_replies_to_requests() {
        let tr = MockTransport::new();
        let input = b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"ping\"}\n";
        let mut out = Vec::new();
        serve_stdio(&input[..], &mut out, &tr).unwrap();
        let txt = String::from_utf8(out).unwrap();
        let lines: Vec<&str> = txt.lines().collect();
        assert_eq!(lines.len(), 1);
        let v: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(v["id"], 9);
    }
}
