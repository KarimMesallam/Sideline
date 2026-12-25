//! `sideline`: Compact click-through spatial companion overlay daemon,
//! zero-dep MCP server, CLI, and embedded `/settings` lab.

mod audio;
mod brain;
mod config;
mod grounding;
mod http;
mod layout;
mod mcp;
mod platform;
mod render;
mod secrets;
mod sense;
mod state;
mod telemetry;

use crate::config::VisualConfig;
use crate::http::LoopbackClient;
use crate::mcp::DaemonTransport;
use serde_json::{json, Value};
use std::io;

fn resolve_command(args: &[String], default_serve_on_empty: bool) -> &str {
    match args.first().map(String::as_str) {
        Some(cmd) => cmd,
        None if default_serve_on_empty => "serve",
        None => "help",
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let no_args = args.is_empty();
    let cmd = resolve_command(&args, cfg!(windows));
    let tail: &[String] = if no_args { &[] } else { &args[1..] };

    let port = parse_u16_flag(&args, "--port")
        .unwrap_or_else(|| VisualConfig::load_from(&VisualConfig::default_path()).port);

    let res = match cmd {
        "serve" => {
            if no_args && cfg!(windows) {
                cmd_serve(port, &["--open".into()])
            } else {
                cmd_serve(port, tail)
            }
        }
        "mcp" => cmd_mcp(port),
        "say" => cmd_say(port, tail),
        "point" => cmd_point(port, tail),
        "status" => cmd_status(port, tail),
        "stream" => cmd_stream(port, tail),
        "clear" => cmd_clear(port, tail),
        "ack" => cmd_ack(port, tail),
        "fonts" => print_json(LoopbackClient::new(port).request("GET", "/fonts", None)),
        "sense" => cmd_sense(port, tail),
        "context" => print_json(LoopbackClient::new(port).request("GET", "/context/recent", None)),
        "ask" => cmd_ask(port, tail),
        "modes" => print_json(LoopbackClient::new(port).request("GET", "/modes", None)),
        "windows" => print_json(LoopbackClient::new(port).request("GET", "/windows", None)),
        "scene" => print_json(LoopbackClient::new(port).request("GET", "/debug/scene", None)),
        "health" => print_json(LoopbackClient::new(port).request("GET", "/health", None)),
        "shutdown" => print_json(LoopbackClient::new(port).request("POST", "/shutdown", Some(&json!({})))),
        "settings" => cmd_open_settings(port),
        #[cfg(windows)]
        "synth-wav" => (|| -> Result<(), String> {
            if tail.len() < 2 {
                return Err("usage: sideline synth-wav <out.wav> <text>".into());
            }
            let wav = crate::audio::speech::synthesize_winrt_wav(&tail[1], "")?;
            std::fs::write(&tail[0], &wav).map_err(|e| format!("write {}: {e}", tail[0]))?;
            println!("wrote {} bytes to {}", wav.len(), tail[0]);
            Ok(())
        })(),
        "help" | "--help" | "-h" => {
            print_help();
            Ok(())
        }
        _ => {
            print_help();
            Ok(())
        }
    };

    if let Err(e) = res {
        eprintln!("sideline error: {e}");
        std::process::exit(1);
    }
}

fn print_help() {
    println!(
        "sideline {}\n\nUsage:\n  sideline serve [--port 18901] [--open]      Run click-through overlay daemon + tray + /settings UI\n  sideline mcp [--port 18901]                 Run stdio JSON-RPC 2.0 MCP server for LLMs\n  sideline say --text <msg> [--thread ID] [--title T] [--position auto|top-right|...] [--style info|action|warn|danger]\n  sideline point --text <msg> [--title T] [--window active|name] [--focal x,y] [--rel u,v] [--rel-rect u1,v1,u2,v2] [--target-style auto|beacon|ring|underline|none]\n  sideline status --state idle|listening|thinking|speaking|paused [--mode ambient] [--text msg] [--level 0.6]\n  sideline stream --id <id> --append <chunk>\n  sideline clear [--id <id> | --thread <name>]\n  sideline ack [--id <id> | --thread <name> | --pinned]\n  sideline windows | fonts | scene | health | settings | shutdown",
        env!("CARGO_PKG_VERSION")
    );
}

fn parse_flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.windows(2).find(|w| w[0] == name).map(|w| w[1].as_str())
}

fn parse_u16_flag(args: &[String], name: &str) -> Option<u16> {
    parse_flag(args, name)?.parse().ok()
}

fn print_json(r: Result<Value, String>) -> Result<(), String> {
    let v = r?;
    println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
    Ok(())
}

fn cmd_mcp(port: u16) -> Result<(), String> {
    let transport = LoopbackClient::new(port);
    let stdin = io::stdin();
    let stdout = io::stdout();
    mcp::serve_stdio(stdin.lock(), stdout.lock(), &transport).map_err(|e| e.to_string())
}

fn cmd_say(port: u16, args: &[String]) -> Result<(), String> {
    // Support multiple `--text` flags for multi-bubble CLI usage!
    let mut messages: Vec<String> = Vec::new();
    for pair in args.windows(2) {
        if pair[0] == "--text" {
            messages.push(pair[1].clone());
        }
    }
    if messages.is_empty() {
        return Err("missing --text".into());
    }
    let mut obj = json!({
        "messages": messages,
        "thread": parse_flag(args, "--thread").unwrap_or("reply"),
        "title": parse_flag(args, "--title").unwrap_or(""),
        "style": parse_flag(args, "--style").unwrap_or("info"),
        "position": parse_flag(args, "--position").unwrap_or("auto"),
    });
    if let Some(p) = parse_flag(args, "--pause").and_then(|s| s.parse::<u64>().ok()) {
        obj["pause_ms"] = json!(p);
    }
    if let Some(w) = parse_flag(args, "--width").and_then(|s| s.parse::<i32>().ok()) {
        obj["width"] = json!(w);
    }
    if let Some(ttl) = parse_flag(args, "--ttl").and_then(|s| s.parse::<u64>().ok()) {
        obj["ttl_ms"] = json!(ttl);
    }
    if let Some(ret) = parse_flag(args, "--retention") {
        obj["retention"] = json!(ret);
    }
    print_json(LoopbackClient::new(port).request("POST", "/say", Some(&obj)))
}

fn cmd_point(port: u16, args: &[String]) -> Result<(), String> {
    let text = parse_flag(args, "--text").ok_or("missing --text")?;
    let mut obj = json!({
        "text": text,
        "title": parse_flag(args, "--title").unwrap_or(""),
        "kind": parse_flag(args, "--kind").unwrap_or("callout"),
        "style": parse_flag(args, "--style").unwrap_or("info"),
        "anchor": parse_flag(args, "--anchor").unwrap_or("center"),
        "target_style": parse_flag(args, "--target-style").unwrap_or("auto"),
    });
    if let Some(id) = parse_flag(args, "--id") {
        obj["id"] = json!(id);
    }
    if let Some(w) = parse_flag(args, "--window") {
        obj["window"] = json!(w);
    }
    if let Some(h) = parse_flag(args, "--hwnd").and_then(|s| s.parse::<i64>().ok()) {
        obj["hwnd"] = json!(h);
    }
    if let Some(fp) = parse_flag(args, "--focal") {
        let nums: Vec<i32> = fp.split(',').filter_map(|s| s.trim().parse().ok()).collect();
        if nums.len() == 2 {
            obj["focal_point"] = json!([nums[0], nums[1]]);
        }
    }
    if let Some(rp) = parse_flag(args, "--rel") {
        let nums: Vec<f32> = rp.split(',').filter_map(|s| s.trim().parse().ok()).collect();
        if nums.len() == 2 {
            obj["rel_point"] = json!([nums[0], nums[1]]);
        }
    }
    if let Some(rr) = parse_flag(args, "--rel-rect") {
        let nums: Vec<f32> = rr.split(',').filter_map(|s| s.trim().parse().ok()).collect();
        if nums.len() == 4 {
            obj["rel_rect"] = json!([nums[0], nums[1], nums[2], nums[3]]);
        }
    }
    if let Some(tr) = parse_flag(args, "--rect") {
        let nums: Vec<i32> = tr.split(',').filter_map(|s| s.trim().parse().ok()).collect();
        if nums.len() == 4 {
            obj["target_rect"] = json!([nums[0], nums[1], nums[2], nums[3]]);
        }
    }
    if let Some(ttl) = parse_flag(args, "--ttl").and_then(|s| s.parse::<u64>().ok()) {
        obj["ttl_ms"] = json!(ttl);
    }
    if let Some(ret) = parse_flag(args, "--retention") {
        obj["retention"] = json!(ret);
    }
    print_json(LoopbackClient::new(port).request("POST", "/point", Some(&obj)))
}

fn cmd_ask(port: u16, args: &[String]) -> Result<(), String> {
    let query = parse_flag(args, "--query")
        .map(String::from)
        .unwrap_or_else(|| args.join(" "));
    if query.trim().is_empty() {
        return Err("usage: sideline ask --query \"what is on my screen?\"".into());
    }
    let attach = !args.iter().any(|a| a == "--no-screen");
    let mut obj = json!({ "query": query, "attach_screen": attach });
    if let Some(ret) = parse_flag(args, "--retention") {
        obj["retention"] = json!(ret);
    }
    if let Some(ttl) = parse_flag(args, "--ttl").and_then(|s| s.parse::<u64>().ok()) {
        obj["ttl_ms"] = json!(ttl);
    }
    print_json(LoopbackClient::new(port).request("POST", "/ask", Some(&obj)))
}

fn cmd_sense(port: u16, args: &[String]) -> Result<(), String> {
    if args.iter().any(|a| a == "--wipe") {
        let secs = parse_flag(args, "--last-seconds").and_then(|s| s.parse::<u64>().ok());
        return print_json(LoopbackClient::new(port).request(
            "POST",
            "/sense/wipe",
            Some(&json!({ "last_seconds": secs })),
        ));
    }
    if let Some(m) = parse_flag(args, "--mode") {
        return print_json(LoopbackClient::new(port).request(
            "POST",
            "/sense/mode",
            Some(&json!({ "mode": m })),
        ));
    }
    print_json(LoopbackClient::new(port).request("GET", "/sense/status", None))
}

fn cmd_status(port: u16, args: &[String]) -> Result<(), String> {
    let mut obj = json!({});
    if let Some(s) = parse_flag(args, "--state") {
        obj["state"] = json!(s);
    }
    if let Some(m) = parse_flag(args, "--mode") {
        obj["mode"] = json!(m);
    }
    if let Some(t) = parse_flag(args, "--text") {
        obj["text"] = json!(t);
    }
    if let Some(lv) = parse_flag(args, "--level").and_then(|s| s.parse::<f32>().ok()) {
        obj["level"] = json!(lv);
    }
    print_json(LoopbackClient::new(port).request("POST", "/status", Some(&obj)))
}

fn cmd_stream(port: u16, args: &[String]) -> Result<(), String> {
    let id = parse_flag(args, "--id").ok_or("missing --id")?;
    let append = parse_flag(args, "--append").ok_or("missing --append")?;
    print_json(LoopbackClient::new(port).request(
        "PATCH",
        &format!("/annotations/{id}"),
        Some(&json!({ "append": append })),
    ))
}

fn cmd_clear(port: u16, args: &[String]) -> Result<(), String> {
    let path = if let Some(id) = parse_flag(args, "--id") {
        format!("/annotations/{id}")
    } else if let Some(th) = parse_flag(args, "--thread") {
        format!("/threads/{th}")
    } else {
        "/annotations".into()
    };
    print_json(LoopbackClient::new(port).request("DELETE", &path, None))
}

fn cmd_ack(port: u16, args: &[String]) -> Result<(), String> {
    let obj = json!({
        "id": parse_flag(args, "--id"),
        "thread": parse_flag(args, "--thread"),
        "pinned_only": args.iter().any(|a| a == "--pinned"),
    });
    print_json(LoopbackClient::new(port).request("POST", "/ack", Some(&obj)))
}

fn cmd_open_settings(port: u16) -> Result<(), String> {
    let url = format!("http://127.0.0.1:{port}/settings");
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("cmd").args(["/C", "start", "", &url]).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(&url).spawn();
    }
    #[cfg(target_os = "linux")]
    {
        println!("Open Sideline settings in browser: {url}");
    }
    Ok(())
}

#[cfg(windows)]
fn cmd_serve(port: u16, args: &[String]) -> Result<(), String> {
    let open = args.iter().any(|a| a == "--open");
    // Single-instance guard: if already running on this port, open /settings if requested and exit cleanly
    if LoopbackClient::new(port).request("GET", "/health", None).is_ok() {
        println!("[sideline] already running on http://127.0.0.1:{port}");
        if open {
            let _ = cmd_open_settings(port);
        }
        return Ok(());
    }
    render::d2d::run_windows_overlay(port, open)
}

#[cfg(not(windows))]
fn cmd_serve(port: u16, args: &[String]) -> Result<(), String> {
    if LoopbackClient::new(port).request("GET", "/health", None).is_ok() {
        println!("[sideline] already running on http://127.0.0.1:{port}");
        return Ok(());
    }
    let _ = args;
    use std::sync::{Arc, Mutex};
    let state = Arc::new(Mutex::new(state::OverlayState::new(VisualConfig::default_path())));
    let (init_mode, init_paused, init_excl) = {
        let st = state.lock().unwrap();
        let consented = st.cfg.consent.always_on_consented;
        let mode = if consented {
            sense::memory::SenseMode::from_str_lossy(&st.cfg.sense_mode)
        } else {
            sense::memory::SenseMode::OnDemand
        };
        (mode, !consented, st.cfg.privacy_exclusions.clone())
    };
    let sense_svc = sense::SenseService::new_with_paused(init_mode, init_paused);
    sense_svc.set_user_exclusions(&init_excl);
    let audio_svc = audio::AudioService::new();
    let plat: Arc<dyn platform::Platform> = Arc::new(platform::mac::StubPlatform);
    let on_dirty: Arc<dyn Fn() + Send + Sync> = Arc::new(|| {});
    let brain_svc = brain::BrainService::new(
        Arc::clone(&state),
        Arc::clone(&plat),
        Arc::clone(&sense_svc),
        Arc::clone(&audio_svc),
        Arc::clone(&on_dirty),
    );
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let tx_shut = Arc::new(Mutex::new(Some(tx)));
    let addr = http::spawn_http_server(
        "127.0.0.1",
        port,
        http::ServerDeps {
            state: Arc::clone(&state),
            plat: Arc::clone(&plat),
            sense: Arc::clone(&sense_svc),
            audio: Arc::clone(&audio_svc),
            brain: Arc::clone(&brain_svc),
            on_dirty,
            on_shutdown: Arc::new(move || {
                if let Some(t) = tx_shut.lock().unwrap().take() {
                    let _ = t.send(());
                }
            }),
        },
    )
    .map_err(|e| e.to_string())?;
    println!("[sideline] headless stub listening on http://{addr} (settings: http://{addr}/settings)");
    let _ = rx.recv();
    http::remove_session_token(addr.port());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::resolve_command;

    #[test]
    fn no_args_launches_serve_on_windows_and_help_on_non_windows() {
        let empty: Vec<String> = Vec::new();
        assert_eq!(resolve_command(&empty, true), "serve");
        assert_eq!(resolve_command(&empty, false), "help");
        assert_eq!(resolve_command(&["--help".into()], true), "--help");
        assert_eq!(resolve_command(&["health".into()], true), "health");
    }
}
