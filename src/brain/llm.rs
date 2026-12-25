//! Universal OpenAI-compatible Multimodal LLM client + 60-second local provider
//! auto-discovery (Strata, Ollama, LM Studio, llama.cpp) + resilient spatial JSON parser.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader};
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BrainConfig {
    pub base_url: String,
    pub model: String,
    /// Optional dedicated GUI pointer-grounding endpoint (e.g. `UI-Venus-1.5-8B` on `:8083`).
    /// Only invoked when the primary VLM confirms targets are visible and emits pointers!
    #[serde(default)]
    pub grounder_base_url: String,
    #[serde(default)]
    pub grounder_model: String,
    /// Stored strictly in Windows Credential Manager (never serialized to `brain.json`).
    #[serde(skip_serializing, default)]
    pub api_key: String,
    pub include_screen_image: bool,
    pub max_tokens: u32,
    pub temperature: f32,
}

impl Default for BrainConfig {
    fn default() -> Self {
        Self {
            base_url: "http://127.0.0.1:8081/v1".into(),
            model: "glimmer-gsq-rco-iq3_s".into(),
            grounder_base_url: String::new(),
            grounder_model: String::new(),
            api_key: String::new(),
            include_screen_image: true,
            max_tokens: 700,
            temperature: 0.2,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct DiscoveredProvider {
    pub name: String,
    pub base_url: String,
    pub models: Vec<String>,
}

/// Probes common local OpenAI-compatible LLM ports in parallel (~150 ms total).
pub fn discover_local_providers() -> Vec<DiscoveredProvider> {
    let candidates = [
        ("Sideline VLM (:8082)", "http://127.0.0.1:8082/v1"),
        ("Strata (Local)", "http://127.0.0.1:8081/v1"),
        ("Ollama", "http://127.0.0.1:11434/v1"),
        ("LM Studio", "http://127.0.0.1:1234/v1"),
        ("llama.cpp", "http://127.0.0.1:8080/v1"),
    ];
    let handles: Vec<_> = candidates
        .into_iter()
        .map(|(name, url)| {
            std::thread::spawn(move || {
                let ep = format!("{url}/models");
                let resp = ureq::get(&ep).timeout(Duration::from_millis(350)).call().ok()?;
                let v: Value = resp.into_json().ok()?;
                let models: Vec<String> = v
                    .get("data")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|m| m.get("id").and_then(Value::as_str).map(String::from))
                            .collect()
                    })
                    .unwrap_or_default();
                if models.is_empty() {
                    None
                } else {
                    Some(DiscoveredProvider {
                        name: name.into(),
                        base_url: url.into(),
                        models,
                    })
                }
            })
        })
        .collect();

    handles
        .into_iter()
        .filter_map(|h| h.join().ok().flatten())
        .collect()
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SpatialPointerSpec {
    #[serde(default, alias = "label", alias = "note")]
    pub text: String,
    #[serde(default)]
    pub title: String,
    #[serde(default, alias = "point")]
    pub rel_point: Option<[f32; 2]>,
    #[serde(default, alias = "rect", alias = "box")]
    pub rel_rect: Option<[f32; 4]>,
    #[serde(default)]
    pub window: Option<String>,
    #[serde(default)]
    pub target_style: Option<String>,
    #[serde(default)]
    pub style: Option<String>,
    /// Populated by Tier 1 UIA / Tier 2 OCR snap with the true control bounding box `[x,y,w,h]`
    /// so sibling cards & bubbles never cover this input field or button.
    #[serde(skip)]
    pub protect_rect: Option<[i32; 4]>,
    /// Populated by Tier 1 UIA scrollport discovery (`R_clip` `[x,y,w,h]` in screen coords)
    /// for 4-way edge pinning (`↑/↓/←/→ Scrolled out of view`) during live scrolling.
    #[serde(skip)]
    pub clip_rect: Option<[i32; 4]>,
    /// Live MTA UIA element handle ID for exact zero-drift scroll & reflow tracking.
    #[serde(skip)]
    pub uia_anchor_id: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct SpatialReply {
    #[serde(default)]
    pub outcome: Option<String>,
    #[serde(default)]
    pub bubbles: Vec<String>,
    #[serde(default)]
    pub pointers: Vec<SpatialPointerSpec>,
    #[serde(default)]
    pub speak: Option<String>,
    #[serde(default)]
    pub retention: Option<String>,
    #[serde(default)]
    pub ttl_ms: Option<u64>,
}

#[derive(Debug, Clone)]
pub struct ChatTurn {
    pub role: String,
    pub content: String,
}

/// Calls any OpenAI-compatible `/chat/completions` endpoint with live SSE streaming (`stream: true`),
/// invoking `on_live_bubble(partial_text)` as soon as the first visible bubble tokens arrive and
/// `on_live_pointer(index, ptr)` as soon as each pointer object `{...}` finishes streaming!
/// Automatically falls back to non-streaming JSON if the server returns `application/json`.
///
/// `images` carries `(label, mime, base64)` tuples; when a label is non-empty (e.g. multi-frame
/// temporal lookback `"[Historical frame T-42s | YouTube]"`), it is interleaved as a text block
/// immediately before its `image_url` so `llama.cpp` never merges adjacent frames.
#[allow(clippy::too_many_arguments)]
pub fn query_brain_streaming<F, P>(
    cfg: &BrainConfig,
    system_prompt: &str,
    history: &[ChatTurn],
    user_text: &str,
    images: &[(&str, &str, &str)],
    on_live_bubble: F,
    on_live_pointer: P,
) -> Result<(SpatialReply, String, bool, bool), String>
where
    F: FnMut(&str),
    P: FnMut(usize, SpatialPointerSpec),
{
    query_brain_streaming_timeout(
        cfg,
        system_prompt,
        history,
        user_text,
        images,
        45,
        on_live_bubble,
        on_live_pointer,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn query_brain_streaming_timeout<F, P>(
    cfg: &BrainConfig,
    system_prompt: &str,
    history: &[ChatTurn],
    user_text: &str,
    images: &[(&str, &str, &str)],
    timeout_secs: u64,
    mut on_live_bubble: F,
    mut on_live_pointer: P,
) -> Result<(SpatialReply, String, bool, bool), String>
where
    F: FnMut(&str),
    P: FnMut(usize, SpatialPointerSpec),
{
    let url = format!("{}/chat/completions", cfg.base_url.trim_end_matches('/'));
    let mut messages: Vec<Value> = vec![json!({ "role": "system", "content": system_prompt })];
    for t in history.iter().rev().take(8).rev() {
        messages.push(json!({ "role": t.role, "content": t.content }));
    }

    let user_msg = if cfg.include_screen_image && !images.is_empty() {
        let mut content = vec![json!({ "type": "text", "text": user_text })];
        for (label, mime, b64) in images {
            if !label.is_empty() {
                content.push(json!({ "type": "text", "text": label }));
            }
            content.push(json!({
                "type": "image_url",
                "image_url": { "url": format!("data:{mime};base64,{b64}") }
            }));
        }
        json!({ "role": "user", "content": content })
    } else {
        json!({ "role": "user", "content": user_text })
    };
    messages.push(user_msg);

    let mut body = json!({
        "model": cfg.model,
        "messages": messages,
        "max_tokens": cfg.max_tokens.clamp(128, 4096),
        "temperature": cfg.temperature.clamp(0.0, 1.5),
        "stream": true
    });
    // Local llama.cpp / vLLM servers (R5 Part B hardening):
    // - Pin single KV slot (`id_slot: 0`, `cache_prompt: true`, NEVER `X-Conversation-Id` per #29498)
    // - Strict all-keys-required `json_schema` with first-key `"outcome"` epistemic anchor (bypasses #29006)
    // - `presence_penalty: 0.0` avoids loop/omission drift on Qwen3-VL; `return_progress: true` tracks prefill.
    if sideline_policy::classify_endpoint(&cfg.base_url) == sideline_policy::EndpointClass::LocalLoopback {
        body["id_slot"] = json!(0);
        body["cache_prompt"] = json!(true);
        body["return_progress"] = json!(true);
        body["presence_penalty"] = json!(0.0);
        body["reasoning_effort"] = json!("minimal");
        body["chat_template_kwargs"] = json!({ "enable_thinking": false });
        body["response_format"] = json!({
            "type": "json_schema",
            "json_schema": {
                "name": "sideline_reply",
                "strict": true,
                "schema": {
                    "type": "object",
                    "properties": {
                        "outcome": {
                            "type": "string",
                            "enum": ["answer", "point", "clarify", "abstain"]
                        },
                        "bubbles": {
                            "type": "array",
                            "items": { "type": "string" }
                        },
                        "pointers": {
                            "type": "array",
                            "items": {
                                "type": "object",
                                "properties": {
                                    "rel_point": {
                                        "type": "array",
                                        "items": { "type": "number" },
                                        "minItems": 2,
                                        "maxItems": 2
                                    },
                                    "text": { "type": "string" },
                                    "target_style": {
                                        "type": "string",
                                        "enum": ["beacon", "circle", "box"]
                                    },
                                    "style": {
                                        "type": "string",
                                        "enum": ["info", "action", "warn", "danger"]
                                    }
                                },
                                "required": ["rel_point", "text", "target_style", "style"],
                                "additionalProperties": false
                            }
                        },
                        "retention": {
                            "type": "string",
                            "enum": ["timed", "until_next", "until_dismissed"]
                        },
                        "speak": { "type": "string" }
                    },
                    "required": ["outcome", "bubbles", "pointers", "retention", "speak"],
                    "additionalProperties": false
                }
            }
        });
    }

    let mut req = ureq::post(&url)
        .timeout(Duration::from_secs(timeout_secs.clamp(5, 60)))
        .set("Content-Type", "application/json")
        .set("Accept", "text/event-stream, application/json");
    if !cfg.api_key.trim().is_empty() {
        req = req.set("Authorization", &format!("Bearer {}", cfg.api_key.trim()));
    }

    let resp = req
        .send_json(body)
        .map_err(|e| format!("LLM request to {url} failed: {e}"))?;
    let ctype = resp.content_type().to_ascii_lowercase();

    let (raw, used_stream) = if ctype.contains("event-stream") {
        let mut reader = BufReader::new(resp.into_reader());
        let mut accum = String::new();
        let mut last_emitted = String::new();
        let mut emitted_ptrs = 0usize;
        let mut line = String::new();
        loop {
            line.clear();
            let n = reader
                .read_line(&mut line)
                .map_err(|e| format!("LLM SSE stream read failed: {e}"))?;
            if n == 0 {
                break;
            }
            let trimmed = line.trim();
            if trimmed.is_empty() || trimmed.starts_with(':') {
                continue;
            }
            let Some(data) = trimmed.strip_prefix("data:") else {
                continue;
            };
            let data = data.trim();
            if data == "[DONE]" {
                break;
            }
            if let Ok(chunk) = serde_json::from_str::<Value>(data)
                && let Some(delta) = chunk["choices"][0]["delta"]["content"].as_str()
                && !delta.is_empty()
            {
                accum.push_str(delta);
                if let Some(partial) = extract_live_first_bubble(&accum)
                    && !partial.is_empty()
                    && partial != last_emitted
                {
                    on_live_bubble(&partial);
                    last_emitted = partial;
                }
                if delta.contains('}') {
                    let done_ptrs = extract_completed_pointers(&accum);
                    while emitted_ptrs < done_ptrs.len() {
                        on_live_pointer(emitted_ptrs, done_ptrs[emitted_ptrs].clone());
                        emitted_ptrs += 1;
                    }
                }
            }
        }
        (accum.trim().to_string(), true)
    } else {
        let v: Value = resp
            .into_json()
            .map_err(|e| format!("LLM JSON parse failed: {e}"))?;
        let raw = v["choices"][0]["message"]["content"]
            .as_str()
            .unwrap_or("")
            .trim()
            .to_string();
        (raw, false)
    };

    let (parsed, parsed_json) = parse_spatial_reply_checked(&raw);
    Ok((parsed, raw, parsed_json, used_stream))
}

/// Incrementally extracts the first visible bubble string from a partial SSE JSON stream
/// (e.g. `{"bubbles":["Hello wor` -> `Some("Hello wor")`) without waiting for the closing `}`.
/// Returns `None` while inside an unclosed `<think>` block or before bubble text begins.
pub fn extract_live_first_bubble(raw_so_far: &str) -> Option<String> {
    let s = if let Some(think_start) = raw_so_far.find("<think>") {
        if let Some(think_end) = raw_so_far[think_start..].find("</think>") {
            raw_so_far[think_start + think_end + "</think>".len()..].trim_start()
        } else {
            return None;
        }
    } else {
        raw_so_far.trim_start()
    };
    let s = s
        .strip_prefix("```json")
        .or_else(|| s.strip_prefix("```"))
        .unwrap_or(s)
        .trim_start();
    if s.is_empty() {
        return None;
    }
    if !s.starts_with('{') {
        let plain = s.trim_matches('`').replace("**", "");
        let first = plain.split("\n\n").next().unwrap_or("").trim();
        return if first.is_empty() { None } else { Some(first.to_string()) };
    }

    let b_idx = s.find("\"bubbles\"")?;
    let after_key = &s[b_idx + "\"bubbles\"".len()..];
    let arr_idx = after_key.find('[')?;
    let after_arr = after_key[arr_idx + 1..].trim_start();
    if !after_arr.starts_with('"') {
        return None;
    }
    let chars_slice = &after_arr[1..];
    let mut out = String::new();
    let mut chars = chars_slice.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => break,
            '\\' => match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('/') => out.push('/'),
                Some('n') => out.push('\n'),
                Some('r') => {}
                Some('t') => out.push('\t'),
                Some('u') => {
                    let hex: String = chars.by_ref().take(4).collect();
                    if hex.len() == 4
                        && let Ok(code) = u32::from_str_radix(&hex, 16)
                        && let Some(ch) = char::from_u32(code)
                    {
                        out.push(ch);
                    }
                }
                None => break, // incomplete escape at end of current chunk
                Some(other) => out.push(other),
            },
            other => out.push(other),
        }
    }
    let clean = out.trim_start();
    if clean.is_empty() { None } else { Some(clean.to_string()) }
}

/// Incrementally extracts every completed `{...}` pointer object inside `"pointers":[...]`
/// from an in-progress SSE JSON stream so multi-pointer replies appear one-by-one (~1.5 s first
/// callout) instead of blocking until the entire JSON finishes!
pub fn extract_completed_pointers(raw_so_far: &str) -> Vec<SpatialPointerSpec> {
    let s = if let Some(think_start) = raw_so_far.find("<think>") {
        if let Some(think_end) = raw_so_far[think_start..].find("</think>") {
            raw_so_far[think_start + think_end + "</think>".len()..].trim_start()
        } else {
            return Vec::new();
        }
    } else {
        raw_so_far.trim_start()
    };
    let Some(p_idx) = s.find("\"pointers\"") else {
        return Vec::new();
    };
    let after_key = &s[p_idx + "\"pointers\"".len()..];
    let Some(arr_idx) = after_key.find('[') else {
        return Vec::new();
    };
    let body = &after_key[arr_idx + 1..];
    let bytes = body.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut in_str = false;
    let mut esc = false;
    let mut depth = 0i32;
    let mut obj_start: Option<usize> = None;

    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'{' => {
                if depth == 0 {
                    obj_start = Some(i);
                }
                depth += 1;
            }
            b'}' => {
                depth -= 1;
                if depth == 0
                    && let Some(st) = obj_start.take()
                    && let Ok(mut ptr) = serde_json::from_str::<SpatialPointerSpec>(&body[st..=i])
                {
                    normalize_pointer_coords(&mut ptr);
                    if ptr.rel_point.is_some() || ptr.rel_rect.is_some() {
                        out.push(ptr);
                    }
                }
            }
            b']' if depth == 0 => break,
            _ => {}
        }
        i += 1;
    }
    out
}

/// Refines a single pointer target coordinate using a dedicated GUI-grounding model
/// (e.g., `UI-Venus-1.5-8B` on `:8083`). Uses native `[x, y]` with `[-1, -1]` refusal GBNF
/// grammar (~7 tokens, single KV slot reuse) and normalizes `[0..1000]` coordinates.
pub fn refine_pointer_with_grounder(
    base_url: &str,
    model: &str,
    target_label: &str,
    user_query: &str,
    jpeg_base64: &str,
) -> Result<Option<[f32; 2]>, String> {
    let url = format!("{}/chat/completions", base_url.trim_end_matches('/'));
    let prompt = format!(
        "Locate the exact geometric center of: \"{target_label}\" (user request: \"{user_query}\"). Return [-1, -1] if not clearly visible."
    );
    let body = json!({
        "model": if model.trim().is_empty() { "ui-venus-1.5-8b" } else { model.trim() },
        "max_tokens": 12,
        "temperature": 0.0,
        "stream": false,
        "id_slot": 0,
        "cache_prompt": true,
        "grammar": "root ::= \"[\" num \", \" num \"]\"\nnum ::= \"-1\" | [0-9] [0-9]? [0-9]? [0-9]?\n",
        "chat_template_kwargs": { "enable_thinking": false },
        "messages": [
            {
                "role": "system",
                "content": "You are a pixel-accurate GUI grounder. Respond ONLY with [x, y] in 0..1000 coordinates, or [-1, -1] if the target is absent."
            },
            {
                "role": "user",
                "content": [
                    { "type": "image_url", "image_url": { "url": format!("data:image/jpeg;base64,{jpeg_base64}") } },
                    { "type": "text", "text": prompt }
                ]
            }
        ]
    });
    let resp = ureq::post(&url)
        .timeout(Duration::from_secs(12))
        .set("Content-Type", "application/json")
        .send_json(body)
        .map_err(|e| format!("grounder request to {url} failed: {e}"))?;
    let v: Value = resp
        .into_json()
        .map_err(|e| format!("grounder JSON parse failed: {e}"))?;
    let raw = v["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or("")
        .trim();
    if let Some(start) = raw.find('{')
        && let Some(end) = raw.rfind('}')
        && end > start
        && let Ok(mut ptr) = serde_json::from_str::<SpatialPointerSpec>(&raw[start..=end])
    {
        normalize_pointer_coords(&mut ptr);
        if let Some(pt) = ptr.rel_point {
            return Ok(Some(pt));
        }
        if let Some(r) = ptr.rel_rect {
            return Ok(Some([(r[0] + r[2]) * 0.5, (r[1] + r[3]) * 0.5]));
        }
    }
    // Fallback: parse raw `[x, y]` pair if a specialist grounder omits JSON keys
    if let Some(s) = raw.find('[')
        && let Some(e) = raw[s..].find(']')
        && let Ok(nums) = serde_json::from_str::<Vec<f32>>(&raw[s..=s + e])
        && nums.len() >= 2
    {
        let mut p = SpatialPointerSpec {
            text: String::new(),
            title: String::new(),
            rel_point: Some([nums[0], nums[1]]),
            rel_rect: None,
            window: None,
            target_style: None,
            style: None,
            protect_rect: None,
            clip_rect: None,
            uia_anchor_id: None,
        };
        normalize_pointer_coords(&mut p);
        return Ok(p.rel_point);
    }
    Ok(None)
}

/// Normalizes `[0..1000]` integer grounding outputs (used by UI-Venus-1.5, Holo-3.1, Mage-VL)
/// seamlessly into `[0.0..1.0]` screen-relative floats.
pub fn normalize_pointer_coords(ptr: &mut SpatialPointerSpec) {
    if let Some(ref mut pt) = ptr.rel_point {
        if pt[0] < 0.0 || pt[1] < 0.0 {
            // Native UI-Venus [-1, -1] abstention / refusal coordinate
            ptr.rel_point = None;
        } else if pt[0] > 1.0 || pt[1] > 1.0 {
            if pt[0] <= 1000.0 && pt[1] <= 1000.0 {
                pt[0] = (pt[0] / 1000.0).clamp(0.0, 1.0);
                pt[1] = (pt[1] / 1000.0).clamp(0.0, 1.0);
            } else {
                ptr.rel_point = None;
            }
        } else {
            pt[0] = pt[0].clamp(0.0, 1.0);
            pt[1] = pt[1].clamp(0.0, 1.0);
        }
    }
    if let Some(ref mut rc) = ptr.rel_rect {
        if rc.iter().any(|&v| v < 0.0) {
            ptr.rel_rect = None;
        } else if rc.iter().any(|&v| v > 1.0) {
            if rc.iter().all(|&v| (0.0..=1000.0).contains(&v)) {
                for v in rc.iter_mut() {
                    *v = (*v / 1000.0).clamp(0.0, 1.0);
                }
            } else {
                ptr.rel_rect = None;
            }
        } else {
            for v in rc.iter_mut() {
                *v = v.clamp(0.0, 1.0);
            }
        }
    }
}

/// Calls `parse_spatial_reply_checked` and returns `(SpatialReply, parsed_as_json)`.
pub fn parse_spatial_reply_checked(raw: &str) -> (SpatialReply, bool) {
    // Strip optional <think>...</think> reasoning block if a reasoning model emits one
    let stripped = if let Some(end) = raw.rfind("</think>") {
        raw[end + "</think>".len()..].trim()
    } else {
        raw.trim()
    };

    // Extract first valid JSON object (handles models that emit a second object or trailing text).
    // NEVER fall through valid JSON to the prose fallback — an empty JSON object must NOT render
    // raw `{"bubbles":[],"pointers":...}` onto the user's screen!
    if let Some(start) = stripped.find('{') {
        let mut de = serde_json::Deserializer::from_str(&stripped[start..]).into_iter::<SpatialReply>();
        if let Some(Ok(mut parsed)) = de.next() {
            parsed.bubbles.retain(|b| !b.trim().is_empty());
            for p in &mut parsed.pointers {
                normalize_pointer_coords(p);
            }
            parsed.pointers.retain(|p| p.rel_point.is_some() || p.rel_rect.is_some());
            if parsed.bubbles.is_empty()
                && parsed.pointers.is_empty()
                && let Some(ref sp) = parsed.speak
                && !sp.trim().is_empty()
            {
                parsed.bubbles.push(sp.trim().to_string());
            }
            return (parsed, true);
        }
    }

    // Graceful prose fallback: split into up to 3 clean scannable bubbles
    let clean = stripped
        .trim_matches('`')
        .replace("**", "")
        .trim()
        .to_string();
    let mut bubbles: Vec<String> = clean
        .split("\n\n")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .take(3)
        .collect();
    if bubbles.is_empty() && !clean.is_empty() {
        bubbles.push(clean.clone());
    }
    (
        SpatialReply {
            outcome: None,
            speak: bubbles.first().cloned(),
            bubbles,
            pointers: Vec::new(),
            retention: None,
            ttl_ms: None,
        },
        false,
    )
}

/// Parses structured JSON `SpatialReply` (even inside markdown fences or `<think>` blocks),
/// falling back gracefully to clean 1-3 bubble splitting for raw prose models.
#[cfg_attr(not(test), allow(dead_code))]
pub fn parse_spatial_reply(raw: &str) -> SpatialReply {
    parse_spatial_reply_checked(raw).0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fenced_and_think_wrapped_spatial_json() {
        let raw = "<think>Looking at screen...</think>\n```json\n{\"bubbles\":[\"Your port 18901 is bound.\",\"Run sideline shutdown first.\"],\"pointers\":[{\"rel_point\":[0.5,0.4],\"target_style\":\"beacon\",\"text\":\"Error line here\",\"style\":\"danger\"}],\"speak\":\"Port 18901 is already bound.\"}\n```";
        let r = parse_spatial_reply(raw);
        assert_eq!(r.bubbles.len(), 2);
        assert_eq!(r.pointers.len(), 1);
        assert_eq!(r.pointers[0].rel_point, Some([0.5, 0.4]));
        assert_eq!(r.speak.as_deref(), Some("Port 18901 is already bound."));
    }

    #[test]
    fn gracefully_splits_plain_prose_into_bubbles() {
        let raw = "First concise point about the chart.\n\nSecond takeaway right underneath.";
        let (r, is_json) = parse_spatial_reply_checked(raw);
        assert!(!is_json);
        assert_eq!(r.bubbles.len(), 2);
        assert!(r.pointers.is_empty());
    }

    #[test]
    fn parses_pointers_with_label_or_point_aliases_and_missing_text() {
        let raw = r#"{"bubbles":["Here they are."],"pointers":[{"point":[0.2,0.3],"label":"Theme Preset"},{"rel_rect":[0.2,0.4,0.4,0.45],"title":"Font Size"}]}"#;
        let (r, is_json) = parse_spatial_reply_checked(raw);
        assert!(is_json);
        assert_eq!(r.pointers.len(), 2);
        assert_eq!(r.pointers[0].text, "Theme Preset");
        assert_eq!(r.pointers[0].rel_point, Some([0.2, 0.3]));
        assert_eq!(r.pointers[1].rel_rect, Some([0.2, 0.4, 0.4, 0.45]));
    }

    #[test]
    fn incremental_sse_bubble_extractor_handles_partial_json_escapes_and_think() {
        assert_eq!(extract_live_first_bubble("<think>reasoning..."), None);
        assert_eq!(extract_live_first_bubble("{\"bubbles\":["), None);
        assert_eq!(
            extract_live_first_bubble("{\"bubbles\":[\"Hello \\\"world"),
            Some("Hello \"world".into())
        );
        assert_eq!(
            extract_live_first_bubble("<think>ok</think>\n```json\n{\"bubbles\":[\"Line 1\\nLine 2\"],\"pointers\":[]}"),
            Some("Line 1\nLine 2".into())
        );
        assert_eq!(
            extract_live_first_bubble("Plain streaming prose"),
            Some("Plain streaming prose".into())
        );
    }

    #[test]
    fn normalizes_0_to_1000_grounding_coordinates_automatically() {
        let raw = r#"{"bubbles":["Found it."],"pointers":[{"rel_point":[467,983],"text":"Search"},{"rel_rect":[100,200,300,400],"text":"Box"}]}"#;
        let (r, is_json) = parse_spatial_reply_checked(raw);
        assert!(is_json);
        assert_eq!(r.pointers.len(), 2);
        let pt = r.pointers[0].rel_point.unwrap();
        assert!((pt[0] - 0.467).abs() < 1e-4 && (pt[1] - 0.983).abs() < 1e-4);
        let rc = r.pointers[1].rel_rect.unwrap();
        assert!((rc[0] - 0.1).abs() < 1e-4 && (rc[3] - 0.4).abs() < 1e-4);

        // Two concatenated JSON objects must still parse the first cleanly (never leak raw JSON!)
        let dup = "{\"bubbles\":[\"Not visible.\"],\"pointers\":[]}\n\n{\"bubbles\":[\"Duplicate\"],\"pointers\":[]}";
        let (r2, ok2) = parse_spatial_reply_checked(dup);
        assert!(ok2 && r2.bubbles == vec!["Not visible."] && r2.pointers.is_empty());
    }

    #[test]
    fn incremental_sse_pointer_extractor_streams_one_by_one() {
        let partial1 = r#"{"outcome":"point","bubbles":[],"pointers":[{"rel_point":[0.25,0.40],"text":"Wake Word"}"#;
        let p1 = extract_completed_pointers(partial1);
        assert_eq!(p1.len(), 1);
        assert_eq!(p1[0].text, "Wake Word");

        let partial2 = r#"{"outcome":"point","bubbles":[],"pointers":[{"rel_point":[0.25,0.40],"text":"Wake Word"},{"rel_point":[500,600],"text":"STT Endpoint"},{"rel_point":[0.8"#;
        let p2 = extract_completed_pointers(partial2);
        assert_eq!(p2.len(), 2);
        assert_eq!(p2[1].text, "STT Endpoint");
        assert!((p2[1].rel_point.unwrap()[0] - 0.5).abs() < 1e-4);
    }

    #[test]
    fn empty_json_never_leaks_raw_json_and_negative_coords_abstain() {
        let empty = r#"{"outcome":"answer","bubbles":[],"pointers":[],"speak":"","retention":"timed"}"#;
        let (r, ok) = parse_spatial_reply_checked(empty);
        assert!(ok, "valid empty JSON must parse as JSON, never leak raw JSON prose");
        assert!(r.bubbles.is_empty() && r.pointers.is_empty());

        let speak_only = r#"{"outcome":"answer","bubbles":[],"pointers":[],"speak":"Cleared those out.","retention":"timed"}"#;
        let (r2, ok2) = parse_spatial_reply_checked(speak_only);
        assert!(ok2 && r2.bubbles == vec!["Cleared those out."]);

        let refuse = r#"{"outcome":"abstain","bubbles":["Not visible."],"pointers":[{"rel_point":[-1,-1],"text":"Ghost"}]}"#;
        let (r3, ok3) = parse_spatial_reply_checked(refuse);
        assert!(ok3 && r3.pointers.is_empty());
    }
}
