#!/usr/bin/env python3
"""Zero-overhead live mobile/desktop verbose debugger & visual turn inspector for Sideline.

Design goals:
  - Zero impact on Sideline hot path: reads compact RAM-only ring buffers lazily over loopback.
  - Lightweight 1 Hz `/api/state` polling (< 8 KB JSON, zero inline base64!).
  - Full-fledged Turn Inspector: every turn's screenshots (live + historical lookback keyframes)
    streamed as raw JPEG on demand with exact pointer pin overlays, click-to-zoom lightbox,
    timing waterfall, full User Prompt & Context (timeline/recall/OCR/transcript/windows),
    Raw LLM Output, Parsed Reply JSON, and System Prompt.
  - 1-tap Fullscreen mode + live RTX 4090 / Audio DSP / Sense Activity / DRM telemetry.
"""
from __future__ import annotations

import argparse
import http.server
import json
import os
import secrets
import socketserver
import subprocess
import time
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Any

DEPLOY_DIR = Path(os.environ.get("SIDELINE_DEPLOY_DIR", "/mnt/c/Users/user/AppData/Local/sideline"))
MONITOR_CSRF_TOKEN = secrets.token_hex(24)


_gpu_cache: tuple[float, dict[str, Any]] = (0.0, {})
_svc_cache: tuple[float, list[dict[str, Any]]] = (0.0, [])


def cached_gpu() -> dict[str, Any]:
    global _gpu_cache
    now = time.monotonic()
    if now - _gpu_cache[0] < 2.0 and _gpu_cache[1]:
        return _gpu_cache[1]
    try:
        out = subprocess.check_output(
            [
                "nvidia-smi",
                "--query-gpu=name,memory.used,memory.free,memory.total,utilization.gpu,temperature.gpu,power.draw",
                "--format=csv,noheader,nounits",
            ],
            text=True,
            timeout=2,
            stdin=subprocess.DEVNULL,
        ).strip()
        p = [x.strip() for x in out.splitlines()[0].split(",")]
        info = {
            "name": p[0],
            "used_mib": int(p[1]),
            "free_mib": int(p[2]),
            "total_mib": int(p[3]),
            "util_pct": int(p[4]),
            "temp_c": int(p[5]),
            "power_w": p[6] if len(p) > 6 else "",
        }
    except Exception as e:
        info = {"error": str(e)}
    _gpu_cache = (now, info)
    return info


def probe_openai_service(name: str, role: str, url: str, port: int) -> dict[str, Any]:
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    t0 = time.perf_counter()
    try:
        with opener.open(f"{url}/models", timeout=0.6) as r:
            j = json.loads(r.read().decode("utf-8"))
        models = [m.get("id", "") for m in j.get("data", [])]
        return {
            "name": name,
            "role": role,
            "port": port,
            "online": True,
            "models": models,
            "ping_ms": round((time.perf_counter() - t0) * 1000.0, 1),
        }
    except Exception:
        try:
            with opener.open(f"http://127.0.0.1:{port}/health", timeout=0.6) as r:
                txt = r.read().decode("utf-8", errors="replace")[:80]
            return {
                "name": name,
                "role": role,
                "port": port,
                "online": True,
                "models": [txt.strip() or "ok"],
                "ping_ms": round((time.perf_counter() - t0) * 1000.0, 1),
            }
        except Exception:
            return {"name": name, "role": role, "port": port, "online": False, "models": [], "ping_ms": None}


def cached_services() -> list[dict[str, Any]]:
    global _svc_cache
    now = time.monotonic()
    if now - _svc_cache[0] < 3.0 and _svc_cache[1]:
        return _svc_cache[1]
    svcs = [
        probe_openai_service("Primary VLM", "Chat + Vision + Abstention", "http://127.0.0.1:8082/v1", 8082),
        probe_openai_service("GUI Grounder", "Pixel Pointer Refiner", "http://127.0.0.1:8083/v1", 8083),
        probe_openai_service("Voice STT (Phonon-2)", "Audio via :2023 proxy", "http://127.0.0.1:12022/v1", 12022),
        probe_openai_service("STT Polish", "Qwen3.5-2B GPU Polish", "http://127.0.0.1:12024/v1", 12024),
    ]
    _svc_cache = (now, svcs)
    return svcs


def read_tail(path: Path, max_bytes: int = 32_000) -> str:
    if not path.exists():
        return ""
    try:
        sz = path.stat().st_size
        with path.open("rb") as f:
            if sz > max_bytes:
                f.seek(sz - max_bytes)
            raw = f.read().decode("utf-8", errors="replace")
        return "\n".join(raw.splitlines()[-180:])
    except Exception as e:
        return f"[read error: {e}]"


def sideline_fetch_raw(port: int, path: str, method: str = "GET", timeout: float = 1.8) -> tuple[bytes, str] | None:
    tok_p = DEPLOY_DIR / f"session-{port}.token"
    if not tok_p.exists():
        return None
    tok = tok_p.read_text(encoding="utf-8").strip()
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    req = urllib.request.Request(f"http://127.0.0.1:{port}{path}", method=method, headers={"X-Sideline-Token": tok})
    with opener.open(req, timeout=timeout) as resp:
        return resp.read(), resp.headers.get("Content-Type", "application/octet-stream")


def sideline_fetch(port: int, path: str, method: str = "GET") -> Any:
    res = sideline_fetch_raw(port, path, method=method)
    if res is None:
        return None
    return json.loads(res[0].decode("utf-8"))


def build_state(scratch_dir: Path, after_seq: int) -> dict[str, Any]:
    sl: dict[str, Any] = {"online": False}
    events: list[dict[str, Any]] = []
    try:
        bs = sideline_fetch(18901, "/brain/status")
        ts = sideline_fetch(18901, "/telemetry/summary")
        au = sideline_fetch(18901, "/audio/status")
        sn = sideline_fetch(18901, "/sense/status")
        ev = sideline_fetch(18901, f"/debug/events?after={after_seq}")
        if bs:
            cfg = bs.get("config") or {}
            audio = (au or {}).get("audio") or {}
            sense = (sn or {}).get("sense") or {}
            sl = {
                "online": True,
                "model": cfg.get("model"),
                "base_url": cfg.get("base_url"),
                "grounder_model": cfg.get("grounder_model"),
                "grounder_base_url": cfg.get("grounder_base_url"),
                "active_mode": (bs.get("active_mode") or {}).get("name"),
                "busy": bs.get("busy"),
                "voice_state": audio.get("voice_state"),
                "mic_active": audio.get("mic_active"),
                "mic_muted": audio.get("mic_muted"),
                "aec3_active": audio.get("aec3_active"),
                "silero_vad_active": audio.get("silero_vad_active"),
                "smart_turn_active": audio.get("smart_turn_active"),
                "sense": sense,
                "telemetry": (ts or {}).get("telemetry"),
            }
        if ev and isinstance(ev.get("events"), list):
            events = ev["events"]
    except Exception as e:
        sl = {"online": False, "error": str(e)}

    return {
        "ts": time.strftime("%H:%M:%S"),
        "gpu": cached_gpu(),
        "services": cached_services(),
        "sideline": sl,
        "events": events,
        "server_logs": {
            "8082": read_tail(scratch_dir / "live_llama_8082.log"),
            "8083": read_tail(scratch_dir / "live_llama_8083.log"),
        },
    }


HTML = """<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1,maximum-scale=1" />
<title>Sideline Live Debugger</title>
<style>
  :root{--bg:#090d13;--card:#111822;--line:#1f2c3d;--fg:#e6edf5;--muted:#8a9cb3;--accent:#38bdf8;--ok:#34d399;--warn:#fbbf24;--bad:#f87171;--purple:#c084fc;--cyan:#22d3ee}
  *{box-sizing:border-box}
  body{margin:0;padding:12px;background:var(--bg);color:var(--fg);font:13.5px/1.4 -apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,sans-serif}
  body.fs-mode{padding:0;overflow:hidden}
  body.fs-mode .top-section{display:none}
  body.fs-mode .log-card{position:fixed;inset:0;border-radius:0;border:0;display:flex;flex-direction:column;height:100dvh;margin:0;z-index:999}
  body.fs-mode #log_box,body.fs-mode #turns_box,body.fs-mode #screen_box{flex:1;max-height:none;height:auto}
  .hdr{display:flex;align-items:center;justify-content:space-between;gap:8px;flex-wrap:wrap;margin-bottom:10px}
  h1{margin:0;font-size:17px;display:flex;align-items:center;gap:8px}
  h2{margin:0 0 8px;font-size:11.5px;text-transform:uppercase;letter-spacing:.08em;color:var(--accent)}
  .pill{display:inline-flex;align-items:center;gap:4px;padding:2px 8px;border-radius:99px;font-size:11px;font-weight:600;background:#162231;border:1px solid var(--line)}
  .ok{color:var(--ok);border-color:rgba(52,211,153,.4)}
  .warn{color:var(--warn);border-color:rgba(251,191,36,.4)}
  .bad{color:var(--bad);border-color:rgba(248,113,113,.4)}
  .info{color:var(--accent);border-color:rgba(56,189,248,.4)}
  .purp{color:var(--purple);border-color:rgba(192,132,252,.4)}
  .off{color:var(--muted);opacity:.65}
  .grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(300px,1fr));gap:10px;margin-bottom:10px}
  .card{background:var(--card);border:1px solid var(--line);border-radius:12px;padding:11px}
  .kv{display:grid;grid-template-columns:repeat(4,1fr);gap:6px}
  @media(max-width:560px){.kv{grid-template-columns:repeat(2,1fr)}}
  .m{background:#0c121b;border:1px solid #1b2636;border-radius:8px;padding:7px 8px}
  .m .k{font-size:10.5px;color:var(--muted)}
  .m .v{font-size:15px;font-weight:700;margin-top:2px}
  .svc-list{display:grid;grid-template-columns:repeat(auto-fit,minmax(210px,1fr));gap:6px}
  .svc{background:#0c121b;border:1px solid #1b2636;border-radius:8px;padding:7px 9px;font-size:12px}
  .svc-top{display:flex;justify-content:space-between;align-items:center;gap:6px}
  .svc-sub{color:var(--muted);font-size:11px;margin-top:2px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}
  .bar-row{display:flex;gap:6px;flex-wrap:wrap;align-items:center;justify-content:space-between;margin-bottom:8px}
  .tabs{display:flex;gap:5px;flex-wrap:wrap}
  button{background:#162231;color:var(--fg);border:1px solid var(--line);border-radius:7px;padding:5px 9px;font-size:11.5px;cursor:pointer}
  button.active{background:#0284c7;border-color:#38bdf8;color:#fff}
  button.fs-btn{background:#1e293b;border-color:#38bdf8;color:#7dd3fc;font-weight:600}
  .pane{background:#06090e;border:1px solid #1a2534;border-radius:8px;padding:8px 10px;height:62dvh;overflow:auto}
  #log_box{font:12px/1.45 ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;white-space:pre-wrap;word-break:break-word}
  .ev{padding:2px 0;border-bottom:1px solid rgba(31,44,61,.35)}
  .ev-ts{color:#64748b;margin-right:6px}
  .tag{display:inline-block;min-width:70px;text-align:center;padding:0 5px;border-radius:4px;font-size:10.5px;font-weight:700;margin-right:6px}
  .st-VOICE,.st-WAKE{background:rgba(56,189,248,.16);color:#7dd3fc}
  .st-ROUTE{background:rgba(34,211,238,.2);color:#67e8f9}
  .st-BRAIN,.st-CAPTURE{background:rgba(192,132,252,.16);color:#d8b4fe}
  .st-STREAM{background:rgba(34,211,238,.16);color:#67e8f9}
  .st-GROUNDER{background:rgba(251,191,36,.18);color:#fde68a}
  .st-OVERLAY,.st-ACTION{background:rgba(52,211,153,.16);color:#6ee7b7}
  .st-BOOT{background:rgba(148,163,184,.16);color:#cbd5e1}
  .lvl-warn{color:var(--warn)}
  .lvl-error{color:var(--bad)}
  /* Turn inspector */
  .turn-card{background:#0d141f;border:1px solid #1f2e42;border-radius:10px;margin-bottom:10px;overflow:hidden}
  .turn-hdr{padding:9px 11px;display:flex;justify-content:space-between;align-items:flex-start;gap:8px;flex-wrap:wrap;cursor:pointer;background:#101927}
  .turn-hdr:hover{background:#142033}
  .turn-q{font-weight:700;font-size:13.5px;color:#f1f5f9}
  .turn-meta{display:flex;gap:5px;flex-wrap:wrap;margin-top:4px;font-size:11px;color:var(--muted)}
  .turn-body{padding:10px 11px;border-top:1px solid #1d2b3e;display:none}
  .turn-card.open .turn-body{display:block}
  .img-grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(260px,1fr));gap:10px;margin:8px 0 12px}
  .img-wrap{background:#070b11;border:1px solid #223247;border-radius:8px;overflow:hidden}
  .img-cap{padding:5px 8px;font-size:11px;color:#94a3b8;display:flex;justify-content:space-between;border-bottom:1px solid #1a2636}
  .img-stage{position:relative;cursor:zoom-in;line-height:0}
  .img-stage img{width:100%;height:auto;display:block}
  .img-stage svg{position:absolute;inset:0;width:100%;height:100%;pointer-events:none}
  .timing-bar{display:flex;gap:8px;flex-wrap:wrap;font:11.5px ui-monospace,monospace;background:#080d14;border:1px solid #1b2839;border-radius:7px;padding:6px 9px;margin-bottom:9px}
  details.code-sec{margin-top:6px;background:#080d14;border:1px solid #1b2839;border-radius:7px}
  details.code-sec summary{padding:6px 9px;cursor:pointer;font-size:12px;font-weight:600;color:#93c5fd;user-select:none}
  details.code-sec pre{margin:0;padding:8px 10px;border-top:1px solid #182334;font:11.5px/1.45 ui-monospace,monospace;white-space:pre-wrap;word-break:break-word;max-height:360px;overflow:auto;color:#dbeafe}
  .reply-box{background:#0a1929;border:1px solid rgba(56,189,248,.35);border-radius:8px;padding:8px 10px;margin-bottom:8px;font-size:13px}
  .ptr-chip{display:inline-block;margin:3px 4px 0 0;padding:2px 7px;border-radius:6px;background:rgba(251,191,36,.15);border:1px solid rgba(251,191,36,.35);color:#fde68a;font-size:11.5px}
  .lb{position:fixed;inset:0;background:rgba(3,6,11,.92);display:none;align-items:center;justify-content:center;z-index:2000;padding:16px;flex-direction:column;gap:8px}
  .lb.show{display:flex}
  .lb img{max-width:96vw;max-height:88vh;border:1px solid #334155;border-radius:8px}
  .lb-cap{color:#cbd5e1;font-size:12.5px}
</style>
</head>
<body>
<div class="top-section">
  <div class="hdr">
    <h1>Sideline Live Debugger <span id="live_pill" class="pill ok">LIVE · 1s</span></h1>
    <div style="display:flex;gap:6px;align-items:center">
      <span id="ts" style="font-size:11.5px;color:var(--muted)">—</span>
      <button id="btn_pause" onclick="togglePause()">Pause</button>
    </div>
  </div>

  <div class="grid">
    <div class="card">
      <h2>RTX 4090 &amp; Sideline Runtime</h2>
      <div class="kv" id="gpu_kv"></div>
      <div id="sl_meta" style="margin-top:8px;font-size:11.5px;color:var(--muted);line-height:1.7"></div>
    </div>

    <div class="card">
      <h2>Active Models Online</h2>
      <div class="svc-list" id="svc_list"></div>
    </div>
  </div>
</div>

<div class="card log-card">
  <div class="bar-row">
    <div class="tabs">
      <button id="tab_turns" class="active" onclick="setTab('turns')">Turns &amp; Screenshots</button>
      <button id="tab_events" onclick="setTab('events')">Live Events</button>
      <button id="tab_screen" onclick="setTab('screen')">RAM Lookback Gallery</button>
      <button id="tab_8082" onclick="setTab('8082')">:8082 VLM</button>
      <button id="tab_8083" onclick="setTab('8083')">:8083 Grounder</button>
      <button id="tab_tel" onclick="setTab('tel')">Telemetry</button>
    </div>
    <div class="tabs">
      <span id="ev_filters" style="display:none;gap:5px">
        <button id="f_all" class="active" onclick="setFilter('ALL')">All</button>
        <button id="f_voice" onclick="setFilter('VOICE')">Voice</button>
        <button id="f_brain" onclick="setFilter('BRAIN')">Brain/Route</button>
        <button id="f_grounder" onclick="setFilter('GROUNDER')">Grounder</button>
      </span>
      <button onclick="clearLog()">Clear</button>
      <button class="fs-btn" id="btn_fs" onclick="toggleFs()">⛶ Fullscreen</button>
    </div>
  </div>
  <div id="turns_box" class="pane">Loading turn history &amp; screenshots...</div>
  <div id="log_box" class="pane" style="display:none">Connecting to Sideline live stream...</div>
  <div id="screen_box" class="pane" style="display:none">
    <div style="display:flex;justify-content:space-between;align-items:center;gap:8px;flex-wrap:wrap;margin-bottom:10px">
      <span id="kf_summary" style="font-size:12px;color:var(--muted)">Loading RAM lookback gallery...</span>
      <div style="display:flex;gap:6px;align-items:center">
        <input id="kf_filter" type="search" placeholder="Filter app or OCR..." oninput="renderKeyframes()" style="background:#0d141f;color:var(--fg);border:1px solid var(--line);border-radius:6px;padding:4px 8px;font-size:12px;width:180px" />
        <button onclick="refreshKeyframes()">Refresh Gallery</button>
      </div>
    </div>
    <div id="kf_grid" class="img-grid"></div>
  </div>
</div>

<div id="lightbox" class="lb" onclick="this.classList.remove('show')">
  <img id="lb_img" src="" />
  <div id="lb_cap" class="lb-cap"></div>
</div>

<script>
let paused = false;
let tab = 'turns';
let filter = 'ALL';
let lastSeq = 0;
let allEvents = [];
let lastData = null;
let turnsData = [];
let keyframesData = [];
let openTurns = new Set();
let lastTurnSig = '';
const $ = id => document.getElementById(id);

function esc(s){return String(s??'').replace(/[&<>"']/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;','"':'&quot;',"'":'&#39;'}[c]));}
function fmtTs(ms){const d=new Date(ms);return d.toTimeString().slice(0,8)+'.'+String(d.getMilliseconds()).padStart(3,'0');}

function openLightbox(src, cap){
  $('lb_img').src = src;
  $('lb_cap').textContent = cap;
  $('lightbox').classList.add('show');
}
function togglePause(){
  paused = !paused;
  $('btn_pause').textContent = paused ? 'Resume' : 'Pause';
  $('live_pill').textContent = paused ? 'PAUSED' : 'LIVE · 1s';
  $('live_pill').className = 'pill ' + (paused ? 'warn' : 'ok');
}
function toggleFs(){
  const on = document.body.classList.toggle('fs-mode');
  $('btn_fs').textContent = on ? '✕ Exit Fullscreen' : '⛶ Fullscreen';
  if (on && document.documentElement.requestFullscreen) {
    document.documentElement.requestFullscreen().catch(()=>{});
  } else if (!on && document.fullscreenElement) {
    document.exitFullscreen().catch(()=>{});
  }
}
document.addEventListener('fullscreenchange', () => {
  if (!document.fullscreenElement && document.body.classList.contains('fs-mode')) {
    document.body.classList.remove('fs-mode');
    $('btn_fs').textContent = '⛶ Fullscreen';
  }
});
function setTab(t){
  tab = t;
  for (const k of ['turns','events','screen','8082','8083','tel']) $('tab_'+k).classList.toggle('active', k===t);
  $('turns_box').style.display = t==='turns' ? '' : 'none';
  $('log_box').style.display = (t==='events'||t==='8082'||t==='8083'||t==='tel') ? '' : 'none';
  $('screen_box').style.display = t==='screen' ? '' : 'none';
  $('ev_filters').style.display = t==='events' ? 'inline-flex' : 'none';
  if (t==='turns') pollTurns(true);
  else if (t==='screen') refreshKeyframes();
  else renderLog(true);
}
async function refreshKeyframes(){
  try {
    const d = await fetch('/api/keyframes?limit=80').then(r=>r.json());
    if (d.ok === false) {
      $('kf_summary').textContent = 'RAM keyframes error: ' + (d.error || 'unavailable');
      return;
    }
    keyframesData = d.keyframes || [];
    const mb = ((d.ram_bytes || 0) / 1048576).toFixed(2);
    $('kf_summary').textContent = `${d.total || keyframesData.length} lookback keyframes in RAM · ${mb} MB (tap any frame to zoom)`;
    renderKeyframes();
  } catch (e) {
    $('kf_summary').textContent = 'Failed to load RAM keyframes: ' + e;
  }
}
function renderKeyframes(){
  const grid = $('kf_grid');
  const q = ($('kf_filter').value || '').trim().toLowerCase();
  const list = q ? keyframesData.filter(k => (k.app_title||'').toLowerCase().includes(q) || (k.ocr_snippet||'').toLowerCase().includes(q)) : keyframesData;
  if (!list.length) {
    grid.innerHTML = '<div style="color:var(--muted);padding:14px">No RAM lookback keyframes yet. Switch tabs/apps with Always-On enabled and tap Refresh Gallery.</div>';
    return;
  }
  grid.innerHTML = list.map(k => {
    const fid = encodeURIComponent(k.frame_id);
    const src = '/api/keyframe_image?id=' + fid;
    const kb = Math.round((k.bytes || 0) / 1024);
    const ago = k.ago_s < 60 ? `${k.ago_s}s ago` : `${Math.floor(k.ago_s/60)}m ${k.ago_s%60}s ago`;
    const cap = `#${k.frame_id} · ${ago} · ${k.app_title} (${k.width}x${k.height}, ${kb} KB)`;
    const ocrHtml = k.ocr_snippet ? `<div style="padding:5px 8px;font-size:11px;color:#94a3b8;border-top:1px solid #1a2636;max-height:56px;overflow:hidden">${esc(k.ocr_snippet)}</div>` : '';
    return `<div class="img-wrap">
      <div class="img-cap"><span style="overflow:hidden;text-overflow:ellipsis;white-space:nowrap;max-width:72%" title="${esc(k.app_title)}"><b>#${esc(k.frame_id)}</b> ${esc(k.app_title)}</span><span>${esc(ago)} · ${kb} KB</span></div>
      <div class="img-stage" data-src="${src}" data-cap="${esc(cap)}" onclick="openLightbox(this.dataset.src,this.dataset.cap)">
        <img src="${src}" loading="lazy" alt="${esc(k.app_title)}" />
      </div>${ocrHtml}
    </div>`;
  }).join('');
}
function setFilter(f){
  filter = f;
  for (const [id,val] of [['f_all','ALL'],['f_voice','VOICE'],['f_brain','BRAIN'],['f_grounder','GROUNDER']]) {
    $(id).classList.toggle('active', filter===val);
  }
  renderLog(true);
}
async function clearLog(){
  allEvents = [];
  turnsData = [];
  openTurns.clear();
  lastTurnSig = '';
  await fetch('/api/clear', {method:'POST', headers:{'X-Monitor-Token': '__MONITOR_CSRF_TOKEN__'}}).catch(()=>{});
  renderLog(true);
  renderTurns();
}
function toggleTurn(id){
  if (openTurns.has(id)) openTurns.delete(id); else openTurns.add(id);
  const el = document.getElementById('turn_card_' + id);
  if (el) el.classList.toggle('open', openTurns.has(id));
}
function matchesFilter(ev){
  if (filter === 'ALL') return true;
  if (filter === 'VOICE') return ev.stage === 'VOICE' || ev.stage === 'WAKE';
  if (filter === 'BRAIN') return ['BRAIN','ROUTE','CAPTURE','STREAM','OVERLAY'].includes(ev.stage);
  if (filter === 'GROUNDER') return ev.stage === 'GROUNDER';
  return true;
}
function renderPointerSvg(turn, isLiveImg){
  if (!isLiveImg) return '';
  const ptrs = turn.reply?.pointers || [];
  if (!ptrs.length) return '';
  const vs = turn.vscreen_rect || [0,0,1,1];
  const cr = turn.capture_rect;
  const pins = ptrs.map((p, i) => {
    if (!Array.isArray(p.rel_point) || p.rel_point.length < 2) return '';
    let u = p.rel_point[0], v = p.rel_point[1];
    if (Array.isArray(cr) && cr.length === 4 && cr[2] > 0 && cr[3] > 0) {
      const sx = vs[0] + u * vs[2];
      const sy = vs[1] + v * vs[3];
      u = (sx - cr[0]) / cr[2];
      v = (sy - cr[1]) / cr[3];
    }
    if (u < 0 || u > 1 || v < 0 || v > 1) return '';
    const px = (u * 100).toFixed(2), py = (v * 100).toFixed(2);
    return `<g>
      <circle cx="${px}%" cy="${py}%" r="9" fill="rgba(56,189,248,0.28)" stroke="#38bdf8" stroke-width="2" />
      <circle cx="${px}%" cy="${py}%" r="3" fill="#fbbf24" />
      <text x="${px}%" y="${py}%" dx="11" dy="-6" fill="#fde68a" font-size="11" font-weight="700" stroke="#06090e" stroke-width="3" paint-order="stroke">#${i+1} ${esc((p.text||'').slice(0,26))}</text>
    </g>`;
  }).join('');
  return `<svg viewBox="0 0 100 100" preserveAspectRatio="none" style="overflow:visible">${pins}</svg>`;
}
function renderTurns(){
  const box = $('turns_box');
  if (!turnsData.length) {
    box.innerHTML = '<div style="color:#64748b;padding:12px">No turns recorded yet. Ask Sideline something by voice or Quick Ask — every screenshot, prompt, raw LLM output, pointer pin, and timing span will appear here!</div>';
    return;
  }
  // Auto-open the newest turn on first load
  if (openTurns.size === 0 && turnsData.length) openTurns.add(turnsData[0].turn_id);

  box.innerHTML = turnsData.map(t => {
    const isOpen = openTurns.has(t.turn_id);
    const bubbles = t.reply?.bubbles || [];
    const ptrs = t.reply?.pointers || [];
    const imgs = t.images || [];
    const routeCls = t.route === 'multi_frame_lookback' ? 'purp' : (t.route === 'recall_text' ? 'info' : 'ok');
    const imgsHtml = imgs.length ? `<div class="img-grid">${imgs.map((im) => {
      const src = `/api/turn_image?turn=${encodeURIComponent(t.turn_id)}&idx=${encodeURIComponent(im.idx)}`;
      const isLive = Boolean(im.is_live);
      const cap = `${im.label} · ${im.width}×${im.height} · ${(im.bytes/1024).toFixed(0)} KB`;
      return `<div class="img-wrap">
        <div class="img-cap"><span>${esc(im.label)}</span><span>${im.width}×${im.height} · ${(im.bytes/1024).toFixed(0)}KB</span></div>
        <div class="img-stage" data-lb-src="${esc(src)}" data-lb-cap="${esc(cap)}">
          <img loading="lazy" src="${esc(src)}" alt="${esc(im.label)}" />
          ${renderPointerSvg(t, isLive)}
        </div>
      </div>`;
    }).join('')}</div>` : '';

    return `<div id="turn_card_${t.turn_id}" class="turn-card ${isOpen?'open':''}">
      <div class="turn-hdr" onclick="toggleTurn(${t.turn_id})">
        <div>
          <div class="turn-q">#${t.turn_id} · ${esc(t.query)}</div>
          <div class="turn-meta">
            <span>${fmtTs(t.ts_epoch_ms)}</span>
            <span class="pill ${routeCls}">${esc(t.route)}</span>
            <span class="pill">${esc(t.source)}</span>
            <span class="pill">${esc(t.capture_path)}</span>
            <span class="pill">activity: ${esc(t.activity)}</span>
            ${t.drm_blackout ? '<span class="pill bad">DRM BLACKOUT</span>' : ''}
            ${t.recall_hits ? `<span class="pill info">recall: ${t.recall_hits}</span>` : ''}
            ${imgs.length ? `<span class="pill purp">🖼 ${imgs.length} img</span>` : ''}
            ${ptrs.length ? `<span class="pill warn">📍 ${ptrs.length} ptr</span>` : ''}
          </div>
        </div>
        <div style="text-align:right;font:12px ui-monospace,monospace">
          <div><b style="color:var(--cyan)">TTFT ${t.ttft_ms ?? '—'}ms</b> · <b style="color:var(--ok)">E2E ${t.e2e_ms}ms</b></div>
          <div style="color:var(--muted);font-size:11px">${esc(t.model)} · ${esc(t.retention)}</div>
        </div>
      </div>
      <div class="turn-body">
        <div class="timing-bar">
          <span>ctx: <b>${t.context_ms}ms</b></span>
          <span>capture: <b>${t.capture_ms}ms</b></span>
          <span>TTFT: <b style="color:var(--cyan)">${t.ttft_ms ?? '—'}ms</b></span>
          <span>LLM: <b>${t.llm_total_ms}ms</b></span>
          <span>grounder: <b>${t.grounder_ms}ms</b> (${t.grounder_refined} refined)</span>
          <span>render: <b>${t.render_ms}ms</b></span>
          <span>E2E: <b style="color:var(--ok)">${t.e2e_ms}ms</b></span>
        </div>
        ${(bubbles.length || ptrs.length) ? `<div class="reply-box">
          ${bubbles.map(b => `<div style="margin-bottom:4px">${esc(b)}</div>`).join('')}
          ${ptrs.map((p,i) => `<span class="ptr-chip">#${i+1} ${esc(p.text)} ${p.rel_point?`[${p.rel_point[0].toFixed(3)},${p.rel_point[1].toFixed(3)}]`:''}</span>`).join('')}
        </div>` : ''}
        ${imgsHtml}
        <details class="code-sec">
          <summary>Full User Prompt &amp; Context (${(t.user_payload||'').length} chars — timeline, recall, OCR, transcript, windows)</summary>
          <pre>${esc(t.user_payload)}</pre>
        </details>
        <details class="code-sec">
          <summary>Raw LLM Output (${(t.raw_llm_output||'').length} chars · json=${t.parsed_json})</summary>
          <pre>${esc(t.raw_llm_output)}</pre>
        </details>
        <details class="code-sec">
          <summary>Final Parsed Reply JSON</summary>
          <pre>${esc(JSON.stringify(t.reply, null, 2))}</pre>
        </details>
        <details class="code-sec">
          <summary>System Prompt (${(t.system_prompt||'').length} chars)</summary>
          <pre>${esc(t.system_prompt)}</pre>
        </details>
      </div>
    </div>`;
  }).join('');
}
function renderLog(forceScroll){
  const box = $('log_box');
  const atBottom = forceScroll || (box.scrollTop + box.clientHeight >= box.scrollHeight - 48);
  if (tab === 'events') {
    const shown = allEvents.filter(matchesFilter);
    if (!shown.length) {
      box.innerHTML = '<span style="color:#64748b">Listening for live Sideline events (talk, press Quick Ask, or trigger actions)...</span>';
    } else {
      box.innerHTML = shown.map(e =>
        `<div class="ev lvl-${esc(e.level)}"><span class="ev-ts">${fmtTs(e.ts_epoch_ms)}</span><span class="tag st-${esc(e.stage)}">${esc(e.stage)}</span>${esc(e.msg)}</div>`
      ).join('');
    }
  } else if (tab === '8082' || tab === '8083') {
    box.textContent = (lastData?.server_logs?.[tab]) || '(no llama-server log output yet)';
  } else {
    box.textContent = JSON.stringify(lastData?.sideline || {}, null, 2);
  }
  if (atBottom) box.scrollTop = box.scrollHeight;
}
async function pollTurns(force){
  try {
    const r = await fetch('/api/turns?limit=12', {cache:'no-store'});
    const d = await r.json();
    const list = d.turns || [];
    const sig = list.map(t => `${t.turn_id}:${t.e2e_ms}:${(t.images||[]).length}`).join(',');
    if (force || sig !== lastTurnSig) {
      const newestPrev = turnsData[0]?.turn_id;
      turnsData = list;
      lastTurnSig = sig;
      if (list.length && list[0].turn_id !== newestPrev) {
        openTurns.add(list[0].turn_id);
      }
      renderTurns();
    }
  } catch (_) {}
}
async function poll(){
  try {
    const r = await fetch('/api/state?after=' + lastSeq, {cache:'no-store'});
    const d = await r.json();
    lastData = d;
    $('ts').textContent = d.ts;
    const g = d.gpu || {};
    $('gpu_kv').innerHTML = g.error ? `<div class="m"><div class="k">GPU</div><div class="v">${esc(g.error)}</div></div>` : `
      <div class="m"><div class="k">VRAM Used</div><div class="v">${(g.used_mib/1024).toFixed(1)} / ${(g.total_mib/1024).toFixed(1)}G</div></div>
      <div class="m"><div class="k">VRAM Free</div><div class="v" style="color:${g.free_mib>4000?'var(--ok)':'var(--warn)'}">${(g.free_mib/1024).toFixed(1)} GiB</div></div>
      <div class="m"><div class="k">GPU Util</div><div class="v">${g.util_pct}%</div></div>
      <div class="m"><div class="k">Temp / Power</div><div class="v">${g.temp_c}°C${g.power_w?' · '+Math.round(Number(g.power_w))+'W':''}</div></div>
    `;
    const sl = d.sideline || {};
    const t = sl.telemetry;
    const sn = sl.sense || {};
    $('sl_meta').innerHTML = sl.online
      ? `<b>Sideline :18901</b> <span class="pill ok">ONLINE</span> `
        + `<span class="pill ${sl.mic_muted?'bad':(sl.mic_active?'ok':'off')}">Mic: ${sl.mic_muted?'MUTED':esc(sl.voice_state||'idle')}</span> `
        + `<span class="pill info">Sense: ${esc(sn.mode||'—')} · ${esc(sn.activity||'idle')} · ${sn.keyframes||0} kf (${((sn.ram_bytes||0)/1048576).toFixed(1)}MB)</span> `
        + (sn.drm_blackout ? '<span class="pill bad">DRM</span> ' : '')
        + `<span class="pill ${sl.aec3_active?'ok':'off'}">AEC3</span> `
        + `<span class="pill ${sl.silero_vad_active?'ok':'off'}">VAD</span> `
        + `<span class="pill ${sl.smart_turn_active?'ok':'off'}">SmartTurn</span><br>`
        + `Primary: <code>${esc(sl.model)}</code>`
        + (sl.grounder_model ? ` + Grounder: <code>${esc(sl.grounder_model)}</code>` : '')
        + (t?.outcomes?.total ? ` · Turns: ${t.outcomes.total} (${t.outcomes.success_pct.toFixed(0)}% ok) · TTFT p50: ${t.success_ttft.p50_ms}ms · E2E p50: ${t.success_e2e.p50_ms}ms` : '')
      : `<b>Sideline :18901</b> <span class="pill warn">OFFLINE</span>`;

    $('svc_list').innerHTML = (d.services || []).map(s => `
      <div class="svc">
        <div class="svc-top">
          <b>${esc(s.name)} <span style="color:var(--muted)">:${s.port}</span></b>
          <span class="pill ${s.online?'ok':'off'}">${s.online?(s.ping_ms+'ms'):'OFF'}</span>
        </div>
        <div class="svc-sub">${esc(s.online ? (s.models.join(', ') || s.role) : s.role)}</div>
      </div>
    `).join('');

    let gotNewOverlayDone = false;
    if (Array.isArray(d.events) && d.events.length) {
      for (const e of d.events) {
        if (e.seq > lastSeq) {
          allEvents.push(e);
          lastSeq = e.seq;
          if (e.stage === 'OVERLAY' || (e.msg && e.msg.includes('offline RAM fallback'))) gotNewOverlayDone = true;
        }
      }
      if (allEvents.length > 400) allEvents = allEvents.slice(-400);
    }
    if (tab === 'turns' && (gotNewOverlayDone || !turnsData.length)) {
      pollTurns(false);
    } else if (tab !== 'turns' && tab !== 'screen') {
      renderLog(false);
    }
  } catch (e) {
    $('ts').textContent = 'Err: ' + e;
  }
}
$('turns_box').addEventListener('click', (ev) => {
  const stage = ev.target.closest('.img-stage');
  if (stage && stage.dataset.lbSrc) {
    openLightbox(stage.dataset.lbSrc, stage.dataset.lbCap || '');
  }
});
poll();
pollTurns(true);
setInterval(() => { if (!paused) poll(); }, 1000);
</script>
</body>
</html>
"""


class ReusableTCPServer(socketserver.ThreadingMixIn, socketserver.TCPServer):
    allow_reuse_address = True
    daemon_threads = True


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=18915)
    ap.add_argument("--scratch-dir", required=True)
    args = ap.parse_args()
    scratch_dir = Path(args.scratch_dir)

    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, format: str, *a: Any) -> None:
            return

        def _send(self, code: int, ctype: str, body: bytes) -> None:
            self.send_response(code)
            self.send_header("Content-Type", ctype)
            self.send_header("Cache-Control", "no-store")
            self.send_header("X-Content-Type-Options", "nosniff")
            self.send_header("X-Frame-Options", "DENY")
            self.send_header("Content-Security-Policy", "frame-ancestors 'none'")
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def _validate_request(self, require_csrf: bool = False, is_api: bool = False) -> bool:
            host = (self.headers.get("Host") or "").strip().lower()
            host_only = host.split(":", 1)[0] if not host.startswith("[") else host.split("]", 1)[0] + "]"
            allowed_host = (
                host_only in ("127.0.0.1", "localhost", "[::1]")
                or host_only.endswith(".ts.net")
            )
            if host and not allowed_host:
                self._send(403, "application/json", b'{"error":"forbidden host"}')
                return False
            # Block cross-site API reads and all cross-site POST mutations, while allowing
            # normal top-level link clicks (`GET /` from Telegram/Desk/browser bookmarks)!
            sfs = (self.headers.get("Sec-Fetch-Site") or "").strip().lower()
            if (is_api or require_csrf) and sfs and sfs not in ("same-origin", "none"):
                self._send(403, "application/json", b'{"error":"cross-site request blocked"}')
                return False
            if require_csrf:
                tok = (self.headers.get("X-Monitor-Token") or "").strip()
                if not secrets.compare_digest(tok, MONITOR_CSRF_TOKEN):
                    self._send(401, "application/json", b'{"error":"missing or invalid X-Monitor-Token"}')
                    return False
            return True

        def do_POST(self) -> None:
            if not self._validate_request(require_csrf=True, is_api=True):
                return
            if self.path.startswith("/api/clear"):
                try:
                    sideline_fetch(18901, "/debug/events", method="DELETE")
                except Exception:
                    pass
                self._send(200, "application/json", b'{"ok":true}')
                return
            self._send(404, "application/json", b'{"error":"not found"}')

        def do_GET(self) -> None:
            parsed = urllib.parse.urlsplit(self.path)
            if not self._validate_request(require_csrf=False, is_api=parsed.path.startswith("/api/")):
                return
            qs = urllib.parse.parse_qs(parsed.query)
            if parsed.path == "/api/state":
                after_raw = (qs.get("after") or ["0"])[0]
                after = int(after_raw) if (after_raw.isascii() and after_raw.isdigit()) else 0
                body = json.dumps(build_state(scratch_dir, after)).encode("utf-8")
                self._send(200, "application/json", body)
            elif parsed.path == "/api/turns":
                lim_raw = (qs.get("limit") or ["12"])[0]
                lim = min(max(int(lim_raw), 1), 24) if (lim_raw.isascii() and lim_raw.isdigit()) else 12
                try:
                    res = sideline_fetch(18901, f"/debug/turns?limit={lim}")
                    self._send(200, "application/json", json.dumps(res or {"ok": True, "turns": []}).encode("utf-8"))
                except Exception as e:
                    self._send(200, "application/json", json.dumps({"ok": False, "turns": [], "error": str(e)}).encode("utf-8"))
            elif parsed.path == "/api/turn_image":
                turn_raw = (qs.get("turn") or ["0"])[0]
                idx_raw = (qs.get("idx") or ["0"])[0]
                if not (turn_raw.isascii() and turn_raw.isdigit() and idx_raw.isascii() and idx_raw.isdigit()):
                    self._send(400, "application/json", b'{"error":"invalid turn or idx"}')
                    return
                try:
                    res = sideline_fetch_raw(18901, f"/debug/turn_image?turn={int(turn_raw)}&idx={int(idx_raw)}")
                    if res:
                        self._send(200, res[1], res[0])
                        return
                except Exception:
                    pass
                self._send(404, "application/json", b'{"error":"image not found"}')
            elif parsed.path == "/api/keyframes":
                lim_raw = (qs.get("limit") or ["60"])[0]
                lim = min(max(int(lim_raw), 1), 120) if (lim_raw.isascii() and lim_raw.isdigit()) else 60
                try:
                    res = sideline_fetch(18901, f"/debug/keyframes?limit={lim}")
                    self._send(200, "application/json", json.dumps(res or {"ok": True, "keyframes": []}).encode("utf-8"))
                except Exception as e:
                    self._send(200, "application/json", json.dumps({"ok": False, "keyframes": [], "error": str(e)}).encode("utf-8"))
            elif parsed.path == "/api/keyframe_image":
                id_raw = (qs.get("id") or ["0"])[0]
                if not (id_raw.isascii() and id_raw.isdigit()):
                    self._send(400, "application/json", b'{"error":"invalid id"}')
                    return
                try:
                    res = sideline_fetch_raw(18901, f"/debug/keyframe_image?id={int(id_raw)}")
                    if res:
                        self._send(200, res[1], res[0])
                        return
                except Exception:
                    pass
                self._send(404, "application/json", b'{"error":"keyframe not found"}')
            elif parsed.path == "/api/live_frame.jpg":
                try:
                    res = sideline_fetch_raw(18901, "/debug/live_frame")
                    if res:
                        self._send(200, res[1], res[0])
                        return
                except Exception:
                    pass
                self._send(404, "application/json", b'{"error":"no frame"}')
            else:
                page = HTML.replace("__MONITOR_CSRF_TOKEN__", MONITOR_CSRF_TOKEN)
                self._send(200, "text/html; charset=utf-8", page.encode("utf-8"))

    with ReusableTCPServer(("127.0.0.1", args.port), Handler) as srv:
        print(f"[sideline-live-debugger] listening on http://127.0.0.1:{args.port}", flush=True)
        srv.serve_forever()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
