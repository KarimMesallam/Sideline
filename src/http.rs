//! Zero-dependency HTTP/1.1 loopback server & client for `127.0.0.1:<port>`.
//! Handles REST endpoints + embedded `/settings` interactive web UI.

use crate::audio::{AudioConfigPatch, AudioService};
use crate::brain::modes::ModeProfile;
use crate::brain::{AskRequest, BrainConfigPatch, BrainService};
use crate::config::ConfigPatch;
use crate::mcp::DaemonTransport;
use crate::platform::Platform;
use crate::sense::{SenseModeRequest, SenseService, SenseWipeRequest};
use crate::state::{AckRequest, OverlayState, PatchRequest, PointRequest, SayRequest, StatusRequest};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex};

const SETTINGS_HTML: &str = include_str!("settings.html");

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
}

impl LoopbackClient {
    pub fn new(port: u16) -> Self {
        Self { host: "127.0.0.1".into(), port }
    }
}

impl DaemonTransport for LoopbackClient {
    fn request(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value, String> {
        let mut stream = TcpStream::connect((self.host.as_str(), self.port))
            .map_err(|e| format!("cannot connect to sideline daemon on {}:{} ({e})", self.host, self.port))?;
        let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(4)));
        let payload = body.map(|b| serde_json::to_vec(b).unwrap_or_default()).unwrap_or_default();
        let req = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}:{}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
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
    let listener = TcpListener::bind((host, port))?;
    let addr = listener.local_addr()?;
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let d = deps.clone();
            std::thread::spawn(move || {
                let _ = handle_conn(stream, d);
            });
        }
    });
    Ok(addr)
}

fn handle_conn(mut stream: TcpStream, deps: ServerDeps) -> std::io::Result<()> {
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
    let mut header_line = String::new();
    loop {
        header_line.clear();
        let n = reader.read_line(&mut header_line)?;
        if n == 0 || header_line == "\r\n" || header_line == "\n" {
            break;
        }
        if let Some((k, v)) = header_line.split_once(':')
            && k.eq_ignore_ascii_case("content-length") {
                content_len = v.trim().parse().unwrap_or(0);
            }
    }

    let mut body = vec![0u8; content_len.min(1024 * 1024)];
    if !body.is_empty() {
        reader.read_exact(&mut body)?;
    }

    if method == "OPTIONS" {
        return write_resp(&mut stream, 204, "text/plain", b"");
    }

    if method == "GET" && (path == "/" || path == "/settings") {
        return write_resp(&mut stream, 200, "text/html; charset=utf-8", SETTINGS_HTML.as_bytes());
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
            let st = state.lock().unwrap();
            let sm = sense.mem.lock().unwrap().metrics();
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
                if let Some(ref m) = req.mode {
                    let mut st = state.lock().unwrap();
                    st.cfg.sense_mode = m.clone();
                    st.cfg = st.cfg.clone().clamp();
                }
                (200, sense.set_mode(req))
            }
            Err(e) => (400, json!({ "error": format!("invalid json: {e}") })),
        },
        ("POST", "/sense/wipe") => {
            let req = serde_json::from_slice::<SenseWipeRequest>(body)
                .unwrap_or(SenseWipeRequest { last_seconds: None });
            let audio_wiped = audio.wipe_transcripts(req.last_seconds);
            let mut v = sense.wipe(req);
            v["audio_wiped"] = json!(audio_wiped);
            (200, v)
        }
        ("GET", "/audio/status") => (200, json!({ "ok": true, "audio": audio.status() })),
        ("POST", "/audio/config") => match serde_json::from_slice::<AudioConfigPatch>(body) {
            Ok(patch) => (200, audio.apply_config(patch)),
            Err(e) => (400, json!({ "error": format!("invalid json: {e}") })),
        },
        ("POST", "/audio/barge_in") => {
            audio.barge_in();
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
                    Ok(res) => (200, res),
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
        ("GET", "/context/frame") => {
            let fresh = query.contains("fresh=1") || query.contains("fresh=true");
            (200, sense.latest_frame_json(fresh))
        }
        ("GET", "/windows") => {
            let self_hwnd = state.lock().unwrap().self_hwnd;
            (200, json!({ "windows": plat.list_visible_windows(self_hwnd) }))
        }
        ("GET", "/fonts") => (200, json!({ "fonts": plat.list_fonts() })),
        ("GET", "/status") => {
            let st = state.lock().unwrap();
            (200, json!({ "ok": true, "status": st.status }))
        }
        ("POST", "/status") => match serde_json::from_slice::<StatusRequest>(body) {
            Ok(req) => {
                let mut st = state.lock().unwrap();
                let pill = st.update_status(req);
                drop(st);
                on_dirty();
                (200, json!({ "ok": true, "status": pill }))
            }
            Err(e) => (400, json!({ "error": format!("invalid json: {e}") })),
        },
        ("GET", "/debug/scene") => {
            let mut st = state.lock().unwrap();
            (200, st.debug_scene(plat))
        }
        ("POST", "/annotations") | ("POST", "/point") => match serde_json::from_slice::<PointRequest>(body) {
            Ok(req) => {
                let mut st = state.lock().unwrap();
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
                let mut st = state.lock().unwrap();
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
                let mut st = state.lock().unwrap();
                let before_gen = st.hotkey_gen;
                let want_hk = patch.quick_ask_hotkey.is_some();
                match st.update_config(&patch) {
                    Ok(cfg) => {
                        drop(st);
                        on_dirty();
                        if want_hk {
                            for _ in 0..25 {
                                if state.lock().unwrap().hotkey_gen > before_gen {
                                    break;
                                }
                                std::thread::sleep(std::time::Duration::from_millis(10));
                            }
                        }
                        let hk_status = state.lock().unwrap().quick_ask_hotkey_status.clone();
                        (200, json!({ "ok": true, "config": cfg, "quick_ask_hotkey_status": hk_status }))
                    }
                    Err(e) => (400, json!({ "error": e })),
                }
            }
            Err(e) => (400, json!({ "error": format!("invalid json: {e}") })),
        },
        ("POST", "/config/reset") => {
            let mut st = state.lock().unwrap();
            let before_gen = st.hotkey_gen;
            st.cfg = crate::config::VisualConfig::default();
            st.hotkey_dirty = true;
            let _ = st.cfg.save_to(&st.cfg_path);
            let cfg = st.cfg.clone();
            drop(st);
            on_dirty();
            for _ in 0..25 {
                if state.lock().unwrap().hotkey_gen > before_gen {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let hk_status = state.lock().unwrap().quick_ask_hotkey_status.clone();
            (200, json!({ "ok": true, "config": cfg, "quick_ask_hotkey_status": hk_status }))
        }
        ("DELETE", "/annotations") => {
            let v = state.lock().unwrap().clear();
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
            let v = state.lock().unwrap().acknowledge(&req);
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
                    let mut st = state.lock().unwrap();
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
            let v = state.lock().unwrap().remove(id);
            on_dirty();
            (200, v)
        }
        _ if method == "DELETE" && path.starts_with("/threads/") => {
            let th = &path["/threads/".len()..];
            let v = state.lock().unwrap().remove_thread(th);
            on_dirty();
            (200, v)
        }
        _ => (404, json!({ "error": "not found" })),
    }
}

fn write_resp(stream: &mut TcpStream, code: u16, content_type: &str, body: &[u8]) -> std::io::Result<()> {
    let reason = match code {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        404 => "Not Found",
        _ => "Error",
    };
    let head = format!(
        "HTTP/1.1 {code} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nAccess-Control-Allow-Origin: *\r\nAccess-Control-Allow-Methods: GET, POST, PATCH, DELETE, OPTIONS\r\nAccess-Control-Allow-Headers: Content-Type\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    if !body.is_empty() {
        stream.write_all(body)?;
    }
    stream.flush()
}
