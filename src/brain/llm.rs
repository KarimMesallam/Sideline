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
            api_key: String::new(),
            include_screen_image: true,
            max_tokens: 700,
            temperature: 0.3,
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
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SpatialReply {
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
/// invoking `on_live_bubble(partial_text)` as soon as the first visible bubble tokens arrive!
/// Automatically falls back to non-streaming JSON if the server returns `application/json`.
pub fn query_brain_streaming<F>(
    cfg: &BrainConfig,
    system_prompt: &str,
    history: &[ChatTurn],
    user_text: &str,
    jpeg_base64: Option<&str>,
    mut on_live_bubble: F,
) -> Result<(SpatialReply, String, bool, bool), String>
where
    F: FnMut(&str),
{
    let url = format!("{}/chat/completions", cfg.base_url.trim_end_matches('/'));
    let mut messages: Vec<Value> = vec![json!({ "role": "system", "content": system_prompt })];
    for t in history.iter().rev().take(8).rev() {
        messages.push(json!({ "role": t.role, "content": t.content }));
    }

    let user_msg = if cfg.include_screen_image
        && let Some(b64) = jpeg_base64
    {
        json!({
            "role": "user",
            "content": [
                { "type": "text", "text": user_text },
                { "type": "image_url", "image_url": { "url": format!("data:image/jpeg;base64,{b64}") } }
            ]
        })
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
    // Local Strata / llama.cpp / vLLM servers: disable long CoT for low-latency replies!
    if cfg.base_url.contains("127.0.0.1") || cfg.base_url.contains("localhost") {
        body["reasoning_effort"] = json!("minimal");
        body["chat_template_kwargs"] = json!({ "enable_thinking": false });
    }

    let mut req = ureq::post(&url)
        .timeout(Duration::from_secs(45))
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

/// Calls `parse_spatial_reply_checked` and returns `(SpatialReply, parsed_as_json)`.
pub fn parse_spatial_reply_checked(raw: &str) -> (SpatialReply, bool) {
    // Strip optional <think>...</think> reasoning block if a reasoning model emits one
    let stripped = if let Some(end) = raw.rfind("</think>") {
        raw[end + "</think>".len()..].trim()
    } else {
        raw.trim()
    };

    // Extract JSON object if present
    if let Some(start) = stripped.find('{')
        && let Some(end) = stripped.rfind('}')
        && end > start
    {
        let slice = &stripped[start..=end];
        if let Ok(mut parsed) = serde_json::from_str::<SpatialReply>(slice) {
            parsed.bubbles.retain(|b| !b.trim().is_empty());
            parsed.pointers.retain(|p| p.rel_point.is_some() || p.rel_rect.is_some());
            if !parsed.bubbles.is_empty() || !parsed.pointers.is_empty() {
                return (parsed, true);
            }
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
}
