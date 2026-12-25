//! `sideline`: Compact click-through spatial companion overlay daemon,
//! zero-dep MCP server, CLI, and embedded `/settings` lab.

mod audio;
mod brain;
mod config;
mod executor;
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

    // Read-only config load in main(): CLI commands like `doctor` and dry-run `uninstall` NEVER mutate disk!
    let port = parse_u16_flag(&args, "--port")
        .unwrap_or_else(|| VisualConfig::load_readonly(&VisualConfig::default_path()).port);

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
        "doctor" => cmd_doctor(port),
        "uninstall" => cmd_uninstall(port, tail),
        "shutdown" => print_json(LoopbackClient::new(port).request("POST", "/shutdown", Some(&json!({})))),
        "settings" => cmd_open_settings(port),
        "welcome" => cmd_open_url(&format!("http://127.0.0.1:{port}/welcome")),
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
        "sideline {}\n\nUsage:\n  sideline serve [--port 18901] [--open]      Run click-through overlay daemon + tray + /settings UI\n  sideline mcp [--port 18901]                 Run stdio JSON-RPC 2.0 MCP server for LLMs\n  sideline say --text <msg> [--thread ID] [--title T] [--position auto|top-right|...] [--style info|action|warn|danger]\n  sideline point --text <msg> [--title T] [--window active|name] [--focal x,y] [--rel u,v] [--rel-rect u1,v1,u2,v2] [--target-style auto|beacon|ring|underline|none]\n  sideline status --state idle|listening|thinking|speaking|paused [--mode ambient] [--text msg] [--level 0.6]\n  sideline stream --id <id> --append <chunk>\n  sideline clear [--id <id> | --thread <name>]\n  sideline ack [--id <id> | --thread <name> | --pinned]\n  sideline doctor [--port 18901]              Print redacted zero-PII diagnostic JSON report\n  sideline uninstall [--purge-models] [--yes] Cleanly remove config, tokens, secrets & optional models\n  sideline windows | fonts | scene | health | welcome | settings | shutdown",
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
    cmd_open_url(&format!("http://127.0.0.1:{port}/settings"))
}

fn cmd_open_url(url: &str) -> Result<(), String> {
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("cmd").args(["/C", "start", "", url]).spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(url).spawn();
    }
    #[cfg(target_os = "linux")]
    {
        println!("Open Sideline in browser: {url}");
    }
    Ok(())
}

/// Builds a strictly redacted, zero-PII diagnostic report (`sideline doctor`).
/// NEVER includes raw transcripts, OCR text, screenshots, window titles, queries, or secrets.
fn build_doctor_report(port: u16, cfg_path: &std::path::Path) -> Value {
    let cfg_exists = cfg_path.exists();
    // Strictly read-only load: `sideline doctor` NEVER writes `.bak` or modifies `config.json`!
    let cfg = VisualConfig::load_readonly(cfg_path);
    let exe_meta = std::env::current_exe()
        .ok()
        .and_then(|p| std::fs::metadata(&p).ok().map(|m| (p, m.len())));
    let model_dir = crate::audio::onnx_turn::default_models_dir();
    let check_asset = |p: std::path::PathBuf| -> Value {
        match std::fs::metadata(&p) {
            Ok(m) => json!({ "present": true, "bytes": m.len() }),
            Err(_) => json!({ "present": false, "bytes": 0 }),
        }
    };
    let exe_dir = exe_meta
        .as_ref()
        .and_then(|(p, _)| p.parent().map(std::path::PathBuf::from))
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let ort_dll_candidates = [
        exe_dir.join("onnxruntime.dll"),
        exe_dir.join("models").join("onnxruntime.dll"),
        model_dir.join("onnxruntime.dll"),
        model_dir
            .parent()
            .map(|p| p.join("onnxruntime.dll"))
            .unwrap_or_else(|| exe_dir.join("onnxruntime.dll")),
    ];
    let ort_dll_asset = ort_dll_candidates
        .iter()
        .find_map(|p| std::fs::metadata(p).ok().map(|m| json!({ "present": true, "bytes": m.len() })))
        .unwrap_or_else(|| json!({ "present": false, "bytes": 0 }));

    let client = LoopbackClient::new(port);
    let health = client.request("GET", "/health", None).ok();
    let audio = client.request("GET", "/audio/status", None).ok();
    let brain = client.request("GET", "/brain/status", None).ok();

    let daemon_online = health.is_some();
    let sense_redacted = health.as_ref().and_then(|h| h.get("sense")).map(|s| {
        json!({
            "mode": s.get("mode"),
            "paused": s.get("paused"),
            "privacy_blocked": s.get("privacy_blocked"),
            "drm_blackout": s.get("drm_blackout"),
            "activity": s.get("activity"),
            "sessions": s.get("sessions"),
            "keyframes": s.get("keyframes"),
            "ram_bytes": s.get("ram_bytes"),
            "max_ram_bytes": s.get("max_ram_bytes"),
        })
    });
    let audio_redacted = audio.as_ref().and_then(|a| a.get("audio")).map(|a| {
        json!({
            "enabled": a.get("enabled"),
            "mic_active": a.get("mic_active"),
            "mic_muted": a.get("mic_muted"),
            "loopback_enabled": a.get("loopback_enabled"),
            "voice_state": a.get("voice_state"),
            "aec3_active": a.get("aec3_active"),
            "silero_vad_active": a.get("silero_vad_active"),
            "smart_turn_active": a.get("smart_turn_active"),
        })
    });
    let brain_redacted = brain.as_ref().map(|b| {
        json!({
            "endpoint_class": b.get("endpoint_class"),
            "hosted_cloud_opt_in": b.get("hosted_cloud_opt_in"),
            "has_api_key": b.get("has_api_key"),
            "secret_backend": b.get("secret_backend"),
            "model": b.get("config").and_then(|c| c.get("model")),
            "grounder_model": b.get("config").and_then(|c| c.get("grounder_model")),
            "history_turns": b.get("history_turns"),
        })
    });

    json!({
        "ok": true,
        "redacted": true,
        "version": env!("CARGO_PKG_VERSION"),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "exe_bytes": exe_meta.as_ref().map(|(_, sz)| *sz).unwrap_or(0),
        "config": {
            "exists": cfg_exists,
            "schema_version": cfg.schema_version,
            "onboarding_completed": cfg.onboarding_completed,
            "sense_mode": cfg.sense_mode,
            "exclude_from_capture": cfg.exclude_from_capture,
            "quick_ask_hotkey": cfg.quick_ask_hotkey,
            "privacy_exclusions_count": cfg.privacy_exclusions.len(),
            "consent": cfg.consent,
        },
        "onnx_assets": {
            "onnxruntime_dll": ort_dll_asset,
            "silero_vad_onnx": check_asset(model_dir.join("silero_vad.onnx")),
            "smart_turn_onnx": check_asset(model_dir.join("smart-turn-v3.2-cpu.onnx")),
        },
        "daemon_online": daemon_online,
        "daemon_annotations": health.as_ref().and_then(|h| h.get("annotations")),
        "sense": sense_redacted,
        "audio": audio_redacted,
        "brain": brain_redacted,
    })
}

fn cmd_doctor(port: u16) -> Result<(), String> {
    let report = build_doctor_report(port, &VisualConfig::default_path());
    println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
    Ok(())
}

const KNOWN_SIDELINE_MODEL_FILES: &[&str] = &[
    "silero_vad.onnx",
    "smart-turn-v3.2-cpu.onnx",
    "sideline.onnx",
    "onnxruntime.dll",
];

fn execute_clean_uninstall(
    cfg_dir: &std::path::Path,
    local_dir: &std::path::Path,
    models_dir: &std::path::Path,
    purge_models: bool,
    apply: bool,
) -> Value {
    let models_inside_cfg = models_dir.starts_with(cfg_dir);
    let mut targets: Vec<std::path::PathBuf> = Vec::new();

    // 1. All session-*.token files & DPAPI runs/ checkpoints under local_dir (0 orphans!)
    if let Ok(entries) = std::fs::read_dir(local_dir) {
        for ent in entries.flatten() {
            let p = ent.path();
            if let Some(name) = p.file_name().and_then(|s| s.to_str())
                && name.starts_with("session-")
                && name.ends_with(".token")
            {
                targets.push(p);
            }
        }
    }
    let runs_dir = local_dir.join("runs");
    if runs_dir.exists() {
        targets.push(runs_dir);
    }

    // 2. Models purge: ONLY delete Sideline's known owned ONNX/runtime files (NEVER remove_dir_all
    //    on an arbitrary shared or user-overridden SIDELINE_MODELS_DIR!). Remove empty dir afterward.
    let mut try_rmdir_models = false;
    if purge_models && models_dir.is_dir() {
        for fname in KNOWN_SIDELINE_MODEL_FILES {
            let p = models_dir.join(fname);
            if p.is_file() {
                targets.push(p);
            }
        }
        try_rmdir_models = true;
    }

    // 3. Config files: delete Sideline-owned config files explicitly; remove cfg_dir only if empty
    //    (protects arbitrarily nested models_dir or shared user directories!).
    let mut try_rmdir_cfg = false;
    if cfg_dir.is_dir() {
        if let Ok(entries) = std::fs::read_dir(cfg_dir) {
            for ent in entries.flatten() {
                let p = ent.path();
                if !p.is_file() {
                    continue;
                }
                if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
                    let is_owned_cfg = matches!(
                        name,
                        "config.json" | "brain.json" | "modes.json"
                    ) || name.starts_with("config.json.") && name.ends_with(".bak");
                    if is_owned_cfg {
                        targets.push(p);
                    }
                }
            }
        }
        if !models_inside_cfg || purge_models {
            try_rmdir_cfg = true;
        }
    }

    let mut dedup: Vec<std::path::PathBuf> = Vec::new();
    for t in targets {
        if !dedup.contains(&t) {
            dedup.push(t);
        }
    }

    let mut removed = Vec::new();
    let mut errors = Vec::new();
    if apply {
        for p in &dedup {
            if !p.exists() {
                continue;
            }
            let res = if p.is_dir() {
                std::fs::remove_dir_all(p)
            } else {
                std::fs::remove_file(p)
            };
            match res {
                Ok(()) => removed.push(p.display().to_string()),
                Err(e) => errors.push(format!("{}: {e}", p.display())),
            }
        }
        // Only remove models_dir / cfg_dir when genuinely empty (0 risk to unrelated user files!)
        if try_rmdir_models && models_dir.is_dir() && std::fs::remove_dir(models_dir).is_ok() {
            removed.push(models_dir.display().to_string());
        }
        if try_rmdir_cfg && cfg_dir.is_dir() && std::fs::remove_dir(cfg_dir).is_ok() {
            removed.push(cfg_dir.display().to_string());
        }
    }
    json!({
        "ok": errors.is_empty(),
        "dry_run": !apply,
        "purge_models": purge_models,
        "planned_paths": dedup.iter().map(|p| p.display().to_string()).collect::<Vec<_>>(),
        "removed_paths": removed,
        "errors": errors,
    })
}

fn cmd_uninstall(port: u16, args: &[String]) -> Result<(), String> {
    let purge_models = args.iter().any(|a| a == "--purge-models");
    let apply = args.iter().any(|a| a == "--yes");
    if apply {
        let client = LoopbackClient::new(port);
        if client.request("POST", "/shutdown", Some(&json!({}))).is_ok() {
            // Wait up to 600ms for daemon to exit & flush shutdown cleanup before deleting files
            for _ in 0..12 {
                std::thread::sleep(std::time::Duration::from_millis(50));
                if client.request("GET", "/health", None).is_err() {
                    break;
                }
            }
        }
        let _ = crate::secrets::delete_secret(crate::secrets::BRAIN_API_KEY_TARGET);
    }
    let cfg_path = VisualConfig::default_path();
    let cfg_dir = cfg_path
        .parent()
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let tok_path = crate::http::token_file_path(port);
    let local_dir = tok_path
        .parent()
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| cfg_dir.clone());
    let models_dir = crate::audio::onnx_turn::default_models_dir();
    let res = execute_clean_uninstall(&cfg_dir, &local_dir, &models_dir, purge_models, apply);
    println!("{}", serde_json::to_string_pretty(&res).unwrap_or_default());
    if !apply {
        eprintln!("Dry run only. Re-run with `--yes` (and optionally `--purge-models`) to remove.");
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
    use super::{build_doctor_report, execute_clean_uninstall, resolve_command};
    use crate::config::VisualConfig;

    #[test]
    fn no_args_launches_serve_on_windows_and_help_on_non_windows() {
        let empty: Vec<String> = Vec::new();
        assert_eq!(resolve_command(&empty, true), "serve");
        assert_eq!(resolve_command(&empty, false), "help");
        assert_eq!(resolve_command(&["--help".into()], true), "--help");
        assert_eq!(resolve_command(&["health".into()], true), "health");
    }

    #[test]
    fn doctor_report_contains_zero_pii_or_secrets() {
        let dir = std::env::temp_dir().join(format!("so-doc-test-{}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        let cfg_path = dir.join("config.json");
        let cfg = VisualConfig {
            privacy_exclusions: vec!["super-secret-bank-portal".into()],
            ..Default::default()
        };
        cfg.save_to(&cfg_path).unwrap();

        // Use an unbound high port so daemon_online is false & offline diagnostics work
        let rep = build_doctor_report(65199, &cfg_path);
        let raw = serde_json::to_string(&rep).unwrap();
        assert_eq!(rep["ok"], true);
        assert_eq!(rep["redacted"], true);
        assert_eq!(rep["config"]["privacy_exclusions_count"], 1);
        assert!(!raw.contains("super-secret-bank-portal"), "doctor leaked exclusion string!");
        assert!(!raw.contains("api_key"), "doctor leaked api_key field!");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn uninstall_plan_and_clean_execution_leaves_zero_orphans() {
        let root = std::env::temp_dir().join(format!("so-uninst-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);

        // Case A: Nested Unix layout (`models/` inside `cfg_dir`)
        let unix_cfg = root.join("unix_cfg");
        let unix_models = unix_cfg.join("models");
        let _ = std::fs::create_dir_all(&unix_models);
        std::fs::write(unix_cfg.join("config.json"), "{}").unwrap();
        std::fs::write(unix_cfg.join("session-18901.token"), "tok").unwrap();
        std::fs::write(unix_models.join("silero_vad.onnx"), b"fake").unwrap();

        // Dry run deletes nothing
        let dry = execute_clean_uninstall(&unix_cfg, &unix_cfg, &unix_models, true, false);
        assert_eq!(dry["dry_run"], true);
        assert!(unix_cfg.join("config.json").exists() && unix_models.exists());

        // Uninstall WITHOUT --purge-models preserves nested models/!
        let keep_m = execute_clean_uninstall(&unix_cfg, &unix_cfg, &unix_models, false, true);
        assert_eq!(keep_m["ok"], true);
        assert!(!unix_cfg.join("config.json").exists());
        assert!(unix_models.join("silero_vad.onnx").exists());

        // Re-create config + uninstall WITH --purge-models removes everything cleanly with 0 errors!
        std::fs::write(unix_cfg.join("config.json"), "{}").unwrap();
        let purge_u = execute_clean_uninstall(&unix_cfg, &unix_cfg, &unix_models, true, true);
        assert_eq!(purge_u["ok"], true);
        assert!(!unix_cfg.exists() && !unix_models.exists());

        // Case B: Split Windows Roaming (cfg_dir) + Local (local_dir with runs/*.dpapi + multiple tokens)
        let win_roaming = root.join("roaming");
        let win_local = root.join("local");
        let win_models = win_local.join("models");
        let win_runs = win_local.join("runs");
        let _ = std::fs::create_dir_all(&win_roaming);
        let _ = std::fs::create_dir_all(&win_models);
        let _ = std::fs::create_dir_all(&win_runs);
        std::fs::write(win_roaming.join("config.json"), "{}").unwrap();
        std::fs::write(win_local.join("session-18901.token"), "t1").unwrap();
        std::fs::write(win_local.join("session-18902.token"), "t2").unwrap();
        std::fs::write(win_runs.join("task-1.dpapi"), b"enc").unwrap();
        std::fs::write(win_models.join("silero_vad.onnx"), b"fake").unwrap();

        let done_w = execute_clean_uninstall(&win_roaming, &win_local, &win_models, true, true);
        assert_eq!(done_w["ok"], true);
        assert!(!win_roaming.exists());
        assert!(!win_runs.exists());
        assert!(!win_models.exists());
        assert!(!win_local.join("session-18901.token").exists());
        // Case C: Shared models/ directory with unrelated user file MUST preserve unrelated file!
        let shared_models = root.join("shared_models");
        let _ = std::fs::create_dir_all(&shared_models);
        std::fs::write(shared_models.join("silero_vad.onnx"), b"sideline").unwrap();
        std::fs::write(shared_models.join("user_custom_weights.bin"), b"keepme").unwrap();
        let shared_res = execute_clean_uninstall(&root.join("none"), &root.join("none"), &shared_models, true, true);
        assert_eq!(shared_res["ok"], true);
        assert!(!shared_models.join("silero_vad.onnx").exists());
        assert!(shared_models.join("user_custom_weights.bin").exists());
        let _ = std::fs::remove_dir_all(&root);
    }
}
