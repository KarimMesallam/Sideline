//! Zero-dependency HTTP/1.1 loopback server & client for `127.0.0.1:<port>`.
//! Handles REST endpoints + embedded `/settings` interactive web UI.

use crate::audio::{AudioConfigPatch, AudioService};
use crate::brain::modes::ModeProfile;
use crate::brain::{AskRequest, BrainConfigPatch, BrainService};
use crate::config::{ConfigPatch, VisualConfig};
use crate::mcp::DaemonTransport;
use crate::platform::Platform;
use crate::sense::{SenseModeRequest, SenseService, SenseWipeRequest};
use crate::state::{AckRequest, OverlayState, PatchRequest, PointRequest, SayRequest, StatusRequest};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const SETTINGS_HTML: &str = include_str!("settings.html");
const WELCOME_HTML: &str = include_str!("welcome.html");
const TOKEN_PLACEHOLDER: &str = "__SIDELINE_SESSION_TOKEN__";

pub fn token_file_path(port: u16) -> PathBuf {
    if let Ok(local) = std::env::var("LOCALAPPDATA")
        && !local.trim().is_empty()
    {
        return PathBuf::from(local).join("sideline").join(format!("session-{port}.token"));
    }
    let dir = VisualConfig::default_path()
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    dir.join(format!("session-{port}.token"))
}

pub fn generate_session_token() -> String {
    let mut bytes = [0u8; 32];
    #[cfg(windows)]
    {
        use windows::Win32::Security::Cryptography::{BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG};
        let status = unsafe { BCryptGenRandom(None, &mut bytes, BCRYPT_USE_SYSTEM_PREFERRED_RNG) };
        assert!(status.is_ok(), "OS CSPRNG BCryptGenRandom failed: {status:?}");
    }
    #[cfg(not(windows))]
    {
        let mut f = std::fs::File::open("/dev/urandom").expect("open /dev/urandom");
        f.read_exact(&mut bytes).expect("read /dev/urandom");
    }
    let mut out = String::with_capacity(64);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

pub fn write_session_token(port: u16, token: &str) -> std::io::Result<PathBuf> {
    let path = token_file_path(port);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)?;
        f.write_all(token.as_bytes())?;
    }
    #[cfg(not(unix))]
    {
        std::fs::write(&path, token.as_bytes())?;
    }
    Ok(path)
}

pub fn read_session_token(port: u16) -> Option<String> {
    std::fs::read_to_string(token_file_path(port))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

pub fn remove_session_token(port: u16) {
    let _ = std::fs::remove_file(token_file_path(port));
}

fn ct_eq(a: &str, b: &str) -> bool {
    let ab = a.as_bytes();
    let bb = b.as_bytes();
    if ab.len() != bb.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in ab.iter().zip(bb.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn is_allowed_host(host: &str, port: u16) -> bool {
    let h = host.trim().to_ascii_lowercase();
    h == format!("127.0.0.1:{port}")
        || h == format!("localhost:{port}")
        || h == format!("[::1]:{port}")
}

fn is_allowed_origin(origin: &str, port: u16) -> bool {
    let o = origin.trim().to_ascii_lowercase();
    o == format!("http://127.0.0.1:{port}")
        || o == format!("http://localhost:{port}")
        || o == format!("http://[::1]:{port}")
}

#[allow(clippy::too_many_arguments)]
fn validate_loopback_request(
    method: &str,
    path: &str,
    port: u16,
    host_hdr: Option<&str>,
    origin_hdr: Option<&str>,
    fetch_site_hdr: Option<&str>,
    token_hdr: Option<&str>,
    expected_token: &str,
) -> Result<(), (u16, &'static str)> {
    if let Some(h) = host_hdr
        && !is_allowed_host(h, port)
    {
        return Err((403, "forbidden host"));
    }
    if let Some(o) = origin_hdr
        && !is_allowed_origin(o, port)
    {
        return Err((403, "forbidden origin"));
    }
    if let Some(s) = fetch_site_hdr {
        let low = s.trim().to_ascii_lowercase();
        if low != "same-origin" && low != "none" {
            return Err((403, "cross-site request blocked"));
        }
    }
    if method == "OPTIONS" {
        return Ok(());
    }
    if method == "GET" && (path == "/" || path == "/settings" || path == "/welcome") {
        return Ok(());
    }
    let Some(tok) = token_hdr.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err((401, "missing X-Sideline-Token"));
    };
    if !ct_eq(tok, expected_token) {
        return Err((401, "invalid X-Sideline-Token"));
    }
    Ok(())
}

#[derive(Clone)]
pub struct ServerDeps {
    pub state: Arc<Mutex<OverlayState>>,
    pub plat: Arc<dyn Platform>,
    pub sense: Arc<SenseService>,
    pub audio: Arc<AudioService>,
    pub brain: Arc<BrainService>,
    pub on_dirty: Arc<dyn Fn() + Send + Sync>,
    pub on_shutdown: Arc<dyn Fn() + Send + Sync>,
}

pub struct LoopbackClient {
    pub host: String,
    pub port: u16,
    pub token: Option<String>,
}

impl LoopbackClient {
    pub fn new(port: u16) -> Self {
        Self {
            host: "127.0.0.1".into(),
            port,
            token: read_session_token(port),
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn with_token(port: u16, token: String) -> Self {
        Self {
            host: "127.0.0.1".into(),
            port,
            token: Some(token),
        }
    }
}

impl DaemonTransport for LoopbackClient {
    fn request(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, String> {
        let mut stream = TcpStream::connect((self.host.as_str(), self.port))
            .map_err(|e| format!("cannot connect to sideline daemon on {}:{} ({e})", self.host, self.port))?;
        let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(4)));
        let payload = body.map(|b| serde_json::to_vec(b).unwrap_or_default()).unwrap_or_default();
        let token = self.token.clone().or_else(|| read_session_token(self.port));
        let token_hdr = token
            .as_deref()
            .map(|t| format!("X-Sideline-Token: {t}\r\n"))
            .unwrap_or_default();
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}:{}\r\n{token_hdr}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            self.host,
            self.port,
            payload.len()
        );
        stream.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
        if !payload.is_empty() {
            stream.write_all(&payload).map_err(|e| e.to_string())?;
        }
        stream.flush().map_err(|e| e.to_string())?;

        let mut resp = Vec::new();
        stream.read_to_end(&mut resp).map_err(|e| e.to_string())?;
        let txt = String::from_utf8_lossy(&resp);
        let (head, body_str) = txt
            .split_once("\r\n\r\n")
            .ok_or_else(|| "malformed HTTP response".to_string())?;
        let status: u16 = head
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|s| s.parse().ok())
            .unwrap_or(500);
        let parsed: Value = serde_json::from_str(body_str.trim())
            .unwrap_or_else(|_| json!({ "raw": body_str.trim() }));
        if status >= 400 {
            let msg = parsed
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or(body_str.trim());
            return Err(format!("HTTP {status}: {msg}"));
        }
        Ok(parsed)
    }
}

pub fn spawn_http_server(host: &str, port: u16, deps: ServerDeps) -> std::io::Result<std::net::SocketAddr> {
    let token = generate_session_token();
    let addr = spawn_http_server_with_token(host, port, deps, token.clone())?;
    let _ = write_session_token(addr.port(), &token);
    Ok(addr)
}

pub(crate) fn spawn_http_server_with_token(
    host: &str,
    port: u16,
    deps: ServerDeps,
    token: String,
) -> std::io::Result<std::net::SocketAddr> {
    let listener = TcpListener::bind((host, port))?;
    let addr = listener.local_addr()?;
    let bound_port = addr.port();
    let tok = Arc::new(token);
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let d = deps.clone();
            let t = Arc::clone(&tok);
            std::thread::spawn(move || {
                let _ = handle_conn(stream, d, bound_port, &t);
            });
        }
    });
    Ok(addr)
}

fn handle_conn(
    mut stream: TcpStream,
    deps: ServerDeps,
    bound_port: u16,
    expected_token: &str,
) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line)? == 0 {
        return Ok(());
    }
    let parts: Vec<&str> = req_line.split_whitespace().collect();
    if parts.len() < 2 {
        return Ok(());
    }
    let method = parts[0];
    let raw_target = parts[1];
    let (path, query) = raw_target.split_once('?').unwrap_or((raw_target, ""));

    let mut content_len: usize = 0;
    let mut host_hdr: Option<String> = None;
    let mut origin_hdr: Option<String> = None;
    let mut fetch_site_hdr: Option<String> = None;
    let mut token_hdr: Option<String> = None;
    let mut header_line = String::new();
    loop {
        header_line.clear();
        let n = reader.read_line(&mut header_line)?;
        if n == 0 || header_line == "\r\n" || header_line == "\n" {
            break;
        }
        if let Some((k, v)) = header_line.split_once(':') {
            let val = v.trim();
            if k.eq_ignore_ascii_case("content-length") {
                content_len = val.parse().unwrap_or(0);
            } else if k.eq_ignore_ascii_case("host") {
                host_hdr = Some(val.to_string());
            } else if k.eq_ignore_ascii_case("origin") {
                origin_hdr = Some(val.to_string());
            } else if k.eq_ignore_ascii_case("sec-fetch-site") {
                fetch_site_hdr = Some(val.to_string());
            } else if k.eq_ignore_ascii_case("x-sideline-token") {
                token_hdr = Some(val.to_string());
            }
        }
    }

    // Authenticate & check Host/Origin/Sec-Fetch-Site BEFORE allocating or reading any request body!
    // Prevents unauthenticated/cross-origin 44 MB OOM DoS on POST /context/attachments.
    if let Err((code, msg)) = validate_loopback_request(
        method,
        path,
        bound_port,
        host_hdr.as_deref(),
        origin_hdr.as_deref(),
        fetch_site_hdr.as_deref(),
        token_hdr.as_deref(),
        expected_token,
    ) {
        let out = serde_json::to_vec(&json!({ "error": msg })).unwrap_or_else(|_| b"{}".to_vec());
        return write_resp(&mut stream, code, "application/json", &out);
    }

    if method == "OPTIONS" {
        return write_resp(&mut stream, 204, "text/plain", b"");
    }

    let max_body = if method == "POST" && path == "/context/attachments" {
        44 * 1024 * 1024 // allows full 32 MB binary attachment base64-encoded (~43 MB JSON)
    } else {
        1024 * 1024
    };
    if content_len > max_body {
        let out = serde_json::to_vec(&json!({ "error": "request body exceeds limit" }))
            .unwrap_or_else(|_| b"{}".to_vec());
        return write_resp(&mut stream, 413, "application/json", &out);
    }
    let mut body = vec![0u8; content_len];
    if !body.is_empty() {
        reader.read_exact(&mut body)?;
    }

    if method == "GET" && (path == "/" || path == "/settings") {
        let html = SETTINGS_HTML.replace(TOKEN_PLACEHOLDER, expected_token);
        return write_resp(&mut stream, 200, "text/html; charset=utf-8", html.as_bytes());
    }
    if method == "GET" && path == "/welcome" {
        let html = WELCOME_HTML.replace(TOKEN_PLACEHOLDER, expected_token);
        return write_resp(&mut stream, 200, "text/html; charset=utf-8", html.as_bytes());
    }

    if method == "GET" && path == "/debug/turn_image" {
        let mut turn_id = 0u64;
        let mut idx = 0usize;
        for kv in query.split('&') {
            if let Some(v) = kv.strip_prefix("turn=") {
                turn_id = v.parse().unwrap_or(0);
            } else if let Some(v) = kv.strip_prefix("idx=") {
                idx = v.parse().unwrap_or(0);
            }
        }
        return match deps.brain.debug_turn_image(turn_id, idx) {
            Some((bytes, mime)) => write_resp(&mut stream, 200, &mime, &bytes),
            None => write_resp(&mut stream, 404, "application/json", br#"{"error":"image not found"}"#),
        };
    }

    if method == "GET" && path == "/debug/live_frame" {
        return match deps.sense.latest_frame_jpeg_bytes() {
            Some(bytes) => write_resp(&mut stream, 200, "image/jpeg", &bytes),
            None => write_resp(&mut stream, 404, "application/json", br#"{"error":"no frame in RAM yet"}"#),
        };
    }

    if method == "GET" && path == "/debug/keyframe_image" {
        let frame_id = query
            .split('&')
            .find_map(|kv| kv.strip_prefix("id="))
            .and_then(|v| v.parse::<u64>().ok())
            .unwrap_or(0);
        return match deps.sense.keyframe_jpeg_bytes(frame_id) {
            Some(bytes) => write_resp(&mut stream, 200, "image/jpeg", &bytes),
            None => write_resp(&mut stream, 404, "application/json", br#"{"error":"keyframe not found"}"#),
        };
    }

    let (status, val) = route_api(method, path, query, &body, &deps);
    let out = serde_json::to_vec(&val).unwrap_or_else(|_| b"{}".to_vec());
    write_resp(&mut stream, status, "application/json", &out)
}

fn route_api(method: &str, path: &str, query: &str, body: &[u8], deps: &ServerDeps) -> (u16, Value) {
    let state = &deps.state;
    let plat = deps.plat.as_ref();
    let sense = &deps.sense;
    let audio = &deps.audio;
    let brain = &deps.brain;
    let on_dirty = &deps.on_dirty;
    let on_shutdown = &deps.on_shutdown;
    match (method, path) {
        ("GET", "/health") => {
            let st = state.lock().unwrap_or_else(|e| e.into_inner());
            let sm = sense.mem.lock().unwrap_or_else(|e| e.into_inner()).metrics();
            (
                200,
                json!({
                    "status": "ok",
                    "version": env!("CARGO_PKG_VERSION"),
                    "platform": std::env::consts::OS,
                    "virtual_screen": plat.virtual_screen_rect().to_arr(),
                    "annotations": st.annotations.len(),
                    "config": st.cfg,
                    "quick_ask_hotkey_status": st.quick_ask_hotkey_status,
                    "sense": sm,
                }),
            )
        }
        ("GET", "/sense/status") => (200, sense.status_json()),
        ("POST", "/sense/mode") => match serde_json::from_slice::<SenseModeRequest>(body) {
            Ok(req) => {
                let parsed_mode = req
                    .mode
                    .as_deref()
                    .map(crate::sense::memory::SenseMode::from_str_lossy);
                let wants_always_on = parsed_mode == Some(crate::sense::memory::SenseMode::AlwaysOn);
                {
                    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                    if req.consent == Some(true) {
                        st.cfg.consent.always_on_consented = true;
                        let _ = st.cfg.save_to(&st.cfg_path);
                    }
                    if wants_always_on && !st.cfg.consent.always_on_consented {
                        return (
                            403,
                            json!({ "error": "Explicit consent required before enabling Always-On RAM screen memory." }),
                        );
                    }
                    if let Some(m) = parsed_mode {
                        st.cfg.sense_mode = match m {
                            crate::sense::memory::SenseMode::AlwaysOn => "always_on",
                            crate::sense::memory::SenseMode::OnDemand => "on_demand",
                        }
                        .into();
                        st.cfg = st.cfg.clone().clamp();
                    }
                }
                (200, sense.set_mode(req))
            }
            Err(e) => (400, json!({ "error": format!("invalid json: {e}") })),
        },
        ("POST", "/panic_wipe") => (200, brain.panic_pause_and_wipe()),
        ("POST", "/sense/wipe") => {
            let req = serde_json::from_slice::<SenseWipeRequest>(body)
                .unwrap_or(SenseWipeRequest { last_seconds: None });
            let audio_wiped = audio.wipe_transcripts(req.last_seconds);
            let debug_wiped = brain.wipe_debug_turns(req.last_seconds);
            let mut v = sense.wipe(req);
            v["audio_wiped"] = json!(audio_wiped);
            v["debug_turns_wiped"] = json!(debug_wiped);
            (200, v)
        }
        ("GET", "/audio/status") => (200, json!({ "ok": true, "audio": audio.status() })),
        ("POST", "/audio/config") => match serde_json::from_slice::<AudioConfigPatch>(body) {
            Ok(patch) => {
                {
                    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                    let mut dirty_cfg = false;
                    if patch.mic_consent == Some(true) {
                        st.cfg.consent.mic_consented = true;
                        dirty_cfg = true;
                    }
                    if patch.loopback_consent == Some(true) {
                        st.cfg.consent.loopback_consented = true;
                        dirty_cfg = true;
                    }
                    if dirty_cfg {
                        let _ = st.cfg.save_to(&st.cfg_path);
                    }
                    if patch.enabled == Some(true) && !st.cfg.consent.mic_consented {
                        return (
                            403,
                            json!({ "error": "Explicit microphone consent required before enabling live mic listening." }),
                        );
                    }
                    if patch.loopback_enabled == Some(true) && !st.cfg.consent.loopback_consented {
                        return (
                            403,
                            json!({ "error": "Explicit recording consent required before enabling system loopback audio." }),
                        );
                    }
                    if let Some(ref url) = patch.stt_url
                        && !url.trim().is_empty()
                        && let Err(msg) = sideline_policy::check_egress_allowed(url, st.cfg.consent.hosted_cloud_opt_in)
                    {
                        return (403, json!({ "error": msg }));
                    }
                    if let Some(ref url) = patch.tts_url
                        && !url.trim().is_empty()
                        && let Err(msg) = sideline_policy::check_egress_allowed(url, st.cfg.consent.hosted_cloud_opt_in)
                    {
                        return (403, json!({ "error": msg }));
                    }
                }
                (200, audio.apply_config(patch))
            }
            Err(e) => (400, json!({ "error": format!("invalid json: {e}") })),
        },
        ("POST", "/audio/barge_in") => {
            audio.barge_in();
            brain.executor.abort();
            brain.log_event("ACTION", "info", "Barge-in / stop speaking & executor abort triggered");
            (200, json!({ "ok": true }))
        }
        ("GET", "/audio/transcript") => (
            200,
            json!({
                "ok": true,
                "transcript_text": audio.recent_transcript_prompt(6000),
                "count": audio.status().transcript_count,
            }),
        ),
        ("POST", "/audio/test_utterance") => {
            let v: Value = serde_json::from_slice(body).unwrap_or_else(|_| json!({}));
            let speaker = v.get("speaker").and_then(Value::as_str).unwrap_or("You");
            let text = v.get("text").and_then(Value::as_str).unwrap_or("");
            let matched = audio.handle_transcribed_text(speaker, text);
            (200, json!({ "ok": true, "matched_query": matched, "audio": audio.status() }))
        }
        ("GET", "/brain/status") | ("GET", "/modes") => (200, brain.status_json()),
        ("GET", "/brain/discover") => (200, brain.discover_json()),
        ("POST", "/brain/config") => match serde_json::from_slice::<BrainConfigPatch>(body) {
            Ok(patch) => (200, brain.update_config(patch)),
            Err(e) => (400, json!({ "error": format!("invalid json: {e}") })),
        },
        ("POST", "/brain/reset") => (200, brain.reset_history()),
        ("GET", "/telemetry/summary") => (200, brain.telemetry_summary_json()),
        ("DELETE", "/telemetry") => (200, brain.clear_telemetry()),
        ("GET", "/debug/events") => {
            let after = query
                .split('&')
                .find_map(|kv| kv.strip_prefix("after="))
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0);
            (200, brain.debug_events_json(after))
        }
        ("GET", "/debug/turns") => {
            let limit = query
                .split('&')
                .find_map(|kv| kv.strip_prefix("limit="))
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(12);
            (200, brain.debug_turns_json(limit))
        }
        ("GET", "/debug/keyframes") => {
            let limit = query
                .split('&')
                .find_map(|kv| kv.strip_prefix("limit="))
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(60);
            (200, sense.keyframes_list_json(limit))
        }
        ("DELETE", "/debug/events") => (200, brain.clear_debug_events()),
        ("POST", "/ask") => match serde_json::from_slice::<AskRequest>(body) {
            Ok(req) => match brain.ask(req) {
                Ok(v) => (200, v),
                Err(e) => (502, json!({ "ok": false, "error": e })),
            },
            Err(e) => (400, json!({ "error": format!("invalid json: {e}") })),
        },
        ("POST", "/modes/active") => {
            let v: Value = serde_json::from_slice(body).unwrap_or_else(|_| json!({}));
            if let Some(auto) = v.get("auto_switch").and_then(Value::as_bool) {
                let _ = brain.set_auto_switch(auto);
            }
            if let Some(id) = v.get("id").and_then(Value::as_str) {
                match brain.apply_mode(id) {
                    Ok(res) => {
                        brain.log_event("ACTION", "info", format!("Switched active mode -> {id}"));
                        (200, res)
                    }
                    Err(e) => (400, json!({ "error": e })),
                }
            } else {
                (200, brain.status_json())
            }
        }
        ("POST", "/modes") => match serde_json::from_slice::<ModeProfile>(body) {
            Ok(p) => (200, brain.upsert_mode(p)),
            Err(e) => (400, json!({ "error": format!("invalid json: {e}") })),
        },
        ("GET", "/context/recent") => (200, sense.recent_context_json(6000)),
        ("GET", "/context/search") => {
            let mut q = String::new();
            let mut limit = 6usize;
            for kv in query.split('&') {
                if let Some(raw) = kv.strip_prefix("q=") {
                    q = url_decode_query(raw);
                } else if let Some(lim) = kv.strip_prefix("limit=")
                    && let Ok(n) = lim.parse::<usize>()
                {
                    limit = n.clamp(1, 24);
                }
            }
            (200, sense.search_episodes_json(&q, limit))
        }
        ("GET", "/context/frame") => {
            let fresh = query.contains("fresh=1") || query.contains("fresh=true");
            (200, sense.latest_frame_json(fresh))
        }
        ("GET", "/context/attachments") => (200, sense.list_attachments_json()),
        ("POST", "/context/attachments") => {
            match serde_json::from_slice::<crate::sense::attachments::AttachmentRequest>(body) {
                Ok(req) => match sense.add_attachment(req) {
                    Ok(v) => (200, v),
                    Err(e) => (400, json!({ "error": e })),
                },
                Err(e) => (400, json!({ "error": format!("invalid json: {e}") })),
            }
        }
        ("DELETE", "/context/attachments") => {
            let id = query.split('&').find_map(|kv| kv.strip_prefix("id="));
            brain.strip_debug_attachment_images();
            (200, sense.clear_attachments(id))
        }
        ("GET", "/executor/status") => (200, brain.executor.status_json()),
        ("POST", "/executor/config") => {
            let v: Value = serde_json::from_slice(body).unwrap_or_else(|_| json!({}));
            if let Some(en) = v.get("enabled").and_then(Value::as_bool) {
                let consent = v
                    .get("desktop_actions_consent")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                if en && !consent {
                    return (
                        403,
                        json!({ "error": "Explicit desktop_actions_consent: true required before enabling live desktop input." }),
                    );
                }
                brain.executor.set_enabled(en);
                brain.log_event("ACTION", "info", format!("Desktop executor enabled={en}"));
            }
            (200, brain.executor.status_json())
        }
        ("POST", "/executor/action") => {
            match serde_json::from_slice::<crate::executor::ActionRequest>(body) {
                Ok(req) => match brain.executor.execute(req, plat) {
                    Ok(v) => (200, v),
                    Err(e) => (403, json!({ "ok": false, "error": e })),
                },
                Err(e) => (400, json!({ "error": format!("invalid json: {e}") })),
            }
        }
        ("POST", "/executor/confirm") => {
            let v: Value = serde_json::from_slice(body).unwrap_or_else(|_| json!({}));
            let tok = v.get("token").and_then(Value::as_str).unwrap_or("");
            let approve = v.get("approve").and_then(Value::as_bool).unwrap_or(false);
            match brain.executor.resolve_confirmation(tok, approve, plat) {
                Ok(r) => (200, r),
                Err(e) => (400, json!({ "ok": false, "error": e })),
            }
        }
        ("POST", "/executor/abort") => {
            brain.executor.abort();
            brain.log_event("ACTION", "warn", "Desktop executor aborted");
            (200, json!({ "ok": true }))
        }
        ("GET", "/executor/checkpoints") => (200, brain.executor.list_checkpoints_json()),
        ("POST", "/executor/checkpoints") => {
            match serde_json::from_slice::<crate::executor::checkpoint::RunCheckpoint>(body) {
                Ok(cp) => match brain.executor.save_checkpoint(cp) {
                    Ok(v) => (200, v),
                    Err(e) => (400, json!({ "ok": false, "error": e })),
                },
                Err(e) => (400, json!({ "error": format!("invalid json: {e}") })),
            }
        }
        ("DELETE", "/executor/checkpoints") => {
            let id = query.split('&').find_map(|kv| kv.strip_prefix("id="));
            (200, brain.executor.clear_checkpoints(id))
        }
        ("GET", "/windows") => {
            let self_hwnd = state.lock().unwrap_or_else(|e| e.into_inner()).self_hwnd;
            (
                200,
                json!({
                    "windows": plat.list_visible_windows(self_hwnd),
                    "inventory": plat.task_window_inventory(self_hwnd),
                }),
            )
        }
        ("GET", "/fonts") => (200, json!({ "fonts": plat.list_fonts() })),
        ("GET", "/status") => {
            let st = state.lock().unwrap_or_else(|e| e.into_inner());
            (200, json!({ "ok": true, "status": st.status }))
        }
        ("POST", "/status") => match serde_json::from_slice::<StatusRequest>(body) {
            Ok(req) => {
                let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                let pill = st.update_status(req);
                drop(st);
                on_dirty();
                (200, json!({ "ok": true, "status": pill }))
            }
            Err(e) => (400, json!({ "error": format!("invalid json: {e}") })),
        },
        ("GET", "/debug/scene") => {
            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
            (200, st.debug_scene(plat))
        }
        ("POST", "/annotations") | ("POST", "/point") => match serde_json::from_slice::<PointRequest>(body) {
            Ok(req) => {
                let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                match st.upsert(req, plat) {
                    Ok(v) => {
                        drop(st);
                        on_dirty();
                        (200, v)
                    }
                    Err(e) => (400, json!({ "error": e })),
                }
            }
            Err(e) => (400, json!({ "error": format!("invalid json: {e}") })),
        },
        ("POST", "/say") => match serde_json::from_slice::<SayRequest>(body) {
            Ok(req) => {
                let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                match st.say(req, plat) {
                    Ok(v) => {
                        drop(st);
                        on_dirty();
                        (200, v)
                    }
                    Err(e) => (400, json!({ "error": e })),
                }
            }
            Err(e) => (400, json!({ "error": format!("invalid json: {e}") })),
        },
        ("POST", "/config") => match serde_json::from_slice::<ConfigPatch>(body) {
            Ok(patch) => {
                let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                let before_gen = st.hotkey_gen;
                let want_hk = patch.quick_ask_hotkey.is_some();
                match st.update_config(&patch) {
                    Ok(cfg) => {
                        drop(st);
                        sync_config_revocations(&cfg, sense, audio);
                        on_dirty();
                        if want_hk {
                            for _ in 0..25 {
                                if state.lock().unwrap_or_else(|e| e.into_inner()).hotkey_gen > before_gen {
                                    break;
                                }
                                std::thread::sleep(std::time::Duration::from_millis(10));
                            }
                        }
                        let hk_status = state.lock().unwrap_or_else(|e| e.into_inner()).quick_ask_hotkey_status.clone();
                        (200, json!({ "ok": true, "config": cfg, "quick_ask_hotkey_status": hk_status }))
                    }
                    Err(e) => (400, json!({ "error": e })),
                }
            }
            Err(e) => (400, json!({ "error": format!("invalid json: {e}") })),
        },
        ("POST", "/config/reset") => {
            let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
            let before_gen = st.hotkey_gen;
            st.cfg = crate::config::VisualConfig::default();
            st.hotkey_dirty = true;
            let _ = st.cfg.save_to(&st.cfg_path);
            let cfg = st.cfg.clone();
            drop(st);
            sync_config_revocations(&cfg, sense, audio);
            on_dirty();
            for _ in 0..25 {
                if state.lock().unwrap_or_else(|e| e.into_inner()).hotkey_gen > before_gen {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let hk_status = state.lock().unwrap_or_else(|e| e.into_inner()).quick_ask_hotkey_status.clone();
            (200, json!({ "ok": true, "config": cfg, "quick_ask_hotkey_status": hk_status }))
        }
        ("DELETE", "/annotations") => {
            let v = state.lock().unwrap_or_else(|e| e.into_inner()).clear();
            on_dirty();
            (200, v)
        }
        ("POST", "/ack") => {
            let req = if body.is_empty() {
                AckRequest::default()
            } else {
                match serde_json::from_slice::<AckRequest>(body) {
                    Ok(r) => r,
                    Err(e) => return (400, json!({ "error": format!("invalid json: {e}") })),
                }
            };
            let v = state.lock().unwrap_or_else(|e| e.into_inner()).acknowledge(&req);
            on_dirty();
            (200, v)
        }
        ("POST", "/shutdown") => {
            on_shutdown();
            (200, json!({ "ok": true }))
        }
        _ if method == "PATCH" && path.starts_with("/annotations/") => {
            let id = &path["/annotations/".len()..];
            match serde_json::from_slice::<PatchRequest>(body) {
                Ok(req) => {
                    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                    match st.patch(id, req) {
                        Ok(v) => {
                            drop(st);
                            on_dirty();
                            (200, v)
                        }
                        Err(e) => (404, json!({ "error": e })),
                    }
                }
                Err(e) => (400, json!({ "error": format!("invalid json: {e}") })),
            }
        }
        _ if method == "DELETE" && path.starts_with("/annotations/") => {
            let id = &path["/annotations/".len()..];
            let v = state.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
            on_dirty();
            (200, v)
        }
        _ if method == "DELETE" && path.starts_with("/threads/") => {
            let th = &path["/threads/".len()..];
            let v = state.lock().unwrap_or_else(|e| e.into_inner()).remove_thread(th);
            on_dirty();
            (200, v)
        }
        _ => (404, json!({ "error": "not found" })),
    }
}

/// Immediately revokes live sensing exclusions, Always-On capture, mic/loopback capture,
/// and any non-loopback audio STT/TTS endpoints whenever consent is cleared via `/config`
/// or `/config/reset`.
fn sync_config_revocations(
    cfg: &crate::config::VisualConfig,
    sense: &SenseService,
    audio: &AudioService,
) {
    sense.set_user_exclusions(&cfg.privacy_exclusions);
    if !cfg.consent.always_on_consented {
        let mut mem = sense.mem.lock().unwrap_or_else(|e| e.into_inner());
        if mem.mode == crate::sense::memory::SenseMode::AlwaysOn {
            mem.mode = crate::sense::memory::SenseMode::OnDemand;
            mem.paused = true;
        }
    }
    if !cfg.consent.mic_consented || !cfg.consent.loopback_consented {
        let _ = audio.apply_config(AudioConfigPatch {
            enabled: (!cfg.consent.mic_consented).then_some(false),
            loopback_enabled: (!cfg.consent.loopback_consented).then_some(false),
            ..Default::default()
        });
    }
    if !cfg.consent.hosted_cloud_opt_in {
        let mut au = audio.inner.lock().unwrap_or_else(|e| e.into_inner());
        if sideline_policy::classify_endpoint(&au.stt.url)
            != sideline_policy::EndpointClass::LocalLoopback
        {
            au.stt.url = crate::audio::speech::SttConfig::default().url;
            au.stt.api_key.clear();
        }
        if sideline_policy::classify_endpoint(&au.tts.url)
            != sideline_policy::EndpointClass::LocalLoopback
        {
            au.tts.url = crate::audio::speech::TtsConfig::default().url;
        }
    }
}

fn write_resp(stream: &mut TcpStream, code: u16, content_type: &str, body: &[u8]) -> std::io::Result<()> {
    let reason = match code {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        413 => "Payload Too Large",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nX-Frame-Options: DENY\r\nContent-Security-Policy: frame-ancestors 'none'\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    if !body.is_empty() {
        stream.write_all(body)?;
    }
    stream.flush()
}

fn url_decode_query(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(bytes[i]);
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_validator_blocks_cross_origin_dns_rebind_and_missing_token() {
        let tok = "a1b2c3d4";
        // Missing token on API -> 401
        assert_eq!(
            validate_loopback_request("GET", "/context/frame", 18901, Some("127.0.0.1:18901"), None, None, None, tok),
            Err((401, "missing X-Sideline-Token"))
        );
        // Wrong token -> 401
        assert_eq!(
            validate_loopback_request("GET", "/context/frame", 18901, Some("127.0.0.1:18901"), None, None, Some("wrong"), tok),
            Err((401, "invalid X-Sideline-Token"))
        );
        // Foreign Origin -> 403
        assert_eq!(
            validate_loopback_request("GET", "/context/frame", 18901, Some("127.0.0.1:18901"), Some("https://evil.example"), None, Some(tok), tok),
            Err((403, "forbidden origin"))
        );
        // Cross-site Sec-Fetch-Site -> 403 (even on /settings!)
        assert_eq!(
            validate_loopback_request("GET", "/settings", 18901, Some("127.0.0.1:18901"), None, Some("cross-site"), None, tok),
            Err((403, "cross-site request blocked"))
        );
        // DNS rebinding Host -> 403
        assert_eq!(
            validate_loopback_request("GET", "/health", 18901, Some("rebind.attacker.com:18901"), None, None, Some(tok), tok),
            Err((403, "forbidden host"))
        );
        // Direct browser open to /settings (Sec-Fetch-Site: none, no Origin) -> OK
        assert_eq!(
            validate_loopback_request("GET", "/settings", 18901, Some("127.0.0.1:18901"), None, Some("none"), None, tok),
            Ok(())
        );
        // Same-origin /settings API call with valid token -> OK
        assert_eq!(
            validate_loopback_request("POST", "/ask", 18901, Some("127.0.0.1:18901"), Some("http://127.0.0.1:18901"), Some("same-origin"), Some(tok), tok),
            Ok(())
        );
    }

    #[test]
    fn generate_session_token_is_64_hex_and_unique() {
        let t1 = generate_session_token();
        let t2 = generate_session_token();
        assert_eq!(t1.len(), 64);
        assert!(t1.chars().all(|c| c.is_ascii_hexdigit()));
        assert_ne!(t1, t2);
    }

    #[test]
    fn live_loopback_server_enforces_token_origin_and_drops_wildcard_cors() {
        use crate::platform::mac::StubPlatform;
        use crate::sense::memory::SenseMode;
        let cfg_p = std::env::temp_dir().join(format!("so-http-sec-{}.json", std::process::id()));
        let _ = std::fs::remove_file(&cfg_p);
        let state = Arc::new(Mutex::new(OverlayState::new(cfg_p)));
        let plat: Arc<dyn Platform> = Arc::new(StubPlatform);
        let sense = SenseService::new(SenseMode::OnDemand);
        let audio = AudioService::new();
        let on_dirty: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
        let brain = BrainService::new(
            Arc::clone(&state),
            Arc::clone(&plat),
            Arc::clone(&sense),
            Arc::clone(&audio),
            Arc::clone(&on_dirty),
        );
        let tok = "deadbeef0123456789abcdef0123456789abcdef0123456789abcdef01234567".to_string();
        let addr = spawn_http_server_with_token(
            "127.0.0.1",
            0,
            ServerDeps {
                state,
                plat,
                sense,
                audio,
                brain,
                on_dirty,
                on_shutdown: Arc::new(|| {}),
            },
            tok.clone(),
        )
        .unwrap();

        let send_raw = |raw: &str| -> String {
            let mut s = TcpStream::connect(addr).unwrap();
            s.write_all(raw.as_bytes()).unwrap();
            let mut buf = Vec::new();
            s.read_to_end(&mut buf).unwrap();
            String::from_utf8_lossy(&buf).into_owned()
        };

        // 1. Unauthenticated /context/frame -> 401 and ZERO Access-Control-Allow-Origin
        let r1 = send_raw(&format!("GET /context/frame HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nConnection: close\r\n\r\n", addr.port()));
        assert!(r1.starts_with("HTTP/1.1 401"), "expected 401, got {r1}");
        assert!(!r1.to_ascii_lowercase().contains("access-control-allow-origin"));

        // 2. Cross-origin request even with token -> 403
        let r2 = send_raw(&format!(
            "GET /health HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nOrigin: https://evil.test\r\nX-Sideline-Token: {tok}\r\nConnection: close\r\n\r\n",
            addr.port()
        ));
        assert!(r2.starts_with("HTTP/1.1 403"), "expected 403, got {r2}");

        // 3. Direct /settings fetch -> 200 with injected token & frame-ancestors 'none'
        let r3 = send_raw(&format!(
            "GET /settings HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nSec-Fetch-Site: none\r\nConnection: close\r\n\r\n",
            addr.port()
        ));
        assert!(r3.starts_with("HTTP/1.1 200"), "expected 200, got {}", &r3[..80.min(r3.len())]);
        assert!(r3.contains(&tok));
        assert!(r3.contains("X-Frame-Options: DENY"));

        // 4. Authenticated LoopbackClient -> 200 OK
        let client = LoopbackClient::with_token(addr.port(), tok);
        let h = client.request("GET", "/health", None).unwrap();
        assert_eq!(h["status"], "ok");

        // 5. Unauthenticated 40 MB POST /context/attachments MUST return 401 BEFORE reading/allocating body!
        let r5 = send_raw(&format!(
            "POST /context/attachments HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: 40000000\r\nConnection: close\r\n\r\n",
            addr.port()
        ));
        assert!(r5.starts_with("HTTP/1.1 401"), "expected immediate 401 without body read, got {r5}");
    }
}
