//! Universal OpenAI-compatible Multimodal LLM client + 60-second local provider
//! auto-discovery (Strata, Ollama, LM Studio, llama.cpp) + resilient spatial JSON parser.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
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

/// Calls any OpenAI-compatible `/chat/completions` endpoint (local Strata/Ollama OR cloud BYOK),
/// attaching the clean screen JPEG when `jpeg_base64` is provided.
pub fn query_brain(
    cfg: &BrainConfig,
    system_prompt: &str,
    history: &[ChatTurn],
    user_text: &str,
    jpeg_base64: Option<&str>,
) -> Result<(SpatialReply, String, bool), String> {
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
        "stream": false
    });
    // Local Strata / llama.cpp / vLLM servers: disable long CoT for Skydive-speed replies!
    if cfg.base_url.contains("127.0.0.1") || cfg.base_url.contains("localhost") {
        body["reasoning_effort"] = json!("minimal");
        body["chat_template_kwargs"] = json!({ "enable_thinking": false });
    }

    let mut req = ureq::post(&url)
        .timeout(Duration::from_secs(45))
        .set("Content-Type", "application/json");
    if !cfg.api_key.trim().is_empty() {
        req = req.set("Authorization", &format!("Bearer {}", cfg.api_key.trim()));
    }

    let resp = req
        .send_json(body)
        .map_err(|e| format!("LLM request to {url} failed: {e}"))?;
    let v: Value = resp
        .into_json()
        .map_err(|e| format!("LLM JSON parse failed: {e}"))?;
    let raw = v["choices"][0]["message"]["content"]
        .as_str()
        .unwrap_or("")
        .trim()
        .to_string();

    let (parsed, parsed_json) = parse_spatial_reply_checked(&raw);
    Ok((parsed, raw, parsed_json))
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
}
