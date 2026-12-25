#!/usr/bin/env python3
"""Zero-overhead live mobile-friendly verbose debug console for Sideline.

Shows ONLY what matters during live testing:
  1. Active Models & Services (:8082 Primary VLM, :8083 Grounder, :2023 STT, :18901 Sideline)
  2. Live RTX 4090 VRAM / GPU Util % / Temp (cached 2s, zero GPU impact)
  3. Always-on verbose step-by-step event stream (VOICE/WAKE/BRAIN/CAPTURE/STREAM/GROUNDER/OVERLAY/ACTION)
     plus live llama-server logs with 1-tap Fullscreen mode!
"""
from __future__ import annotations

import argparse
import http.server
import json
import socketserver
import subprocess
import time
import urllib.request
from pathlib import Path
from typing import Any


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
        # Fallback: /health for STT or non-/models servers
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


def sideline_fetch(port: int, path: str, method: str = "GET") -> Any:
    tok_p = Path(f"/mnt/c/Users/user/AppData/Local/sideline/session-{port}.token")
    if not tok_p.exists():
        return None
    tok = tok_p.read_text(encoding="utf-8").strip()
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    req = urllib.request.Request(f"http://127.0.0.1:{port}{path}", method=method, headers={"X-Sideline-Token": tok})
    with opener.open(req, timeout=1.5) as resp:
        return json.loads(resp.read().decode("utf-8"))


def build_state(scratch_dir: Path, after_seq: int) -> dict[str, Any]:
    sl: dict[str, Any] = {"online": False}
    events: list[dict[str, Any]] = []
    try:
        bs = sideline_fetch(18901, "/brain/status")
        ts = sideline_fetch(18901, "/telemetry/summary")
        au = sideline_fetch(18901, "/audio/status")
        ev = sideline_fetch(18901, f"/debug/events?after={after_seq}")
        if bs:
            cfg = bs.get("config") or {}
            sl = {
                "online": True,
                "model": cfg.get("model"),
                "base_url": cfg.get("base_url"),
                "grounder_model": cfg.get("grounder_model"),
                "grounder_base_url": cfg.get("grounder_base_url"),
                "active_mode": (bs.get("active_mode") or {}).get("name"),
                "busy": bs.get("busy"),
                "voice_state": (au or {}).get("audio", {}).get("voice_state"),
                "mic_active": (au or {}).get("audio", {}).get("mic_active"),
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
  body.fs-mode #log_box{flex:1;max-height:none;height:auto}
  .hdr{display:flex;align-items:center;justify-content:space-between;gap:8px;flex-wrap:wrap;margin-bottom:10px}
  h1{margin:0;font-size:17px;display:flex;align-items:center;gap:8px}
  h2{margin:0 0 8px;font-size:11.5px;text-transform:uppercase;letter-spacing:.08em;color:var(--accent)}
  .pill{display:inline-flex;align-items:center;gap:4px;padding:2px 8px;border-radius:99px;font-size:11px;font-weight:600;background:#162231;border:1px solid var(--line)}
  .ok{color:var(--ok);border-color:rgba(52,211,153,.4)}
  .warn{color:var(--warn);border-color:rgba(251,191,36,.4)}
  .bad{color:var(--bad);border-color:rgba(248,113,113,.4)}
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
  #log_box{background:#06090e;border:1px solid #1a2534;border-radius:8px;padding:8px 10px;font:12px/1.45 ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;height:58dvh;overflow:auto;white-space:pre-wrap;word-break:break-word}
  .ev{padding:2px 0;border-bottom:1px solid rgba(31,44,61,.35)}
  .ev-ts{color:#64748b;margin-right:6px}
  .tag{display:inline-block;min-width:70px;text-align:center;padding:0 5px;border-radius:4px;font-size:10.5px;font-weight:700;margin-right:6px}
  .st-VOICE,.st-WAKE{background:rgba(56,189,248,.16);color:#7dd3fc}
  .st-BRAIN,.st-CAPTURE{background:rgba(192,132,252,.16);color:#d8b4fe}
  .st-STREAM{background:rgba(34,211,238,.16);color:#67e8f9}
  .st-GROUNDER{background:rgba(251,191,36,.18);color:#fde68a}
  .st-OVERLAY,.st-ACTION{background:rgba(52,211,153,.16);color:#6ee7b7}
  .st-BOOT{background:rgba(148,163,184,.16);color:#cbd5e1}
  .lvl-warn{color:var(--warn)}
  .lvl-error{color:var(--bad)}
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
      <div id="sl_meta" style="margin-top:8px;font-size:11.5px;color:var(--muted)"></div>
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
      <button id="tab_events" class="active" onclick="setTab('events')">Live Events</button>
      <button id="tab_8082" onclick="setTab('8082')">:8082 VLM Log</button>
      <button id="tab_8083" onclick="setTab('8083')">:8083 Grounder Log</button>
      <button id="tab_tel" onclick="setTab('tel')">Telemetry JSON</button>
    </div>
    <div class="tabs">
      <button id="f_all" class="active" onclick="setFilter('ALL')">All</button>
      <button id="f_voice" onclick="setFilter('VOICE')">Voice</button>
      <button id="f_brain" onclick="setFilter('BRAIN')">Brain</button>
      <button id="f_grounder" onclick="setFilter('GROUNDER')">Grounder</button>
      <button onclick="clearLog()">Clear</button>
      <button class="fs-btn" id="btn_fs" onclick="toggleFs()">⛶ Fullscreen</button>
    </div>
  </div>
  <div id="log_box">Connecting to Sideline live stream...</div>
</div>

<script>
let paused = false;
let tab = 'events';
let filter = 'ALL';
let lastSeq = 0;
let allEvents = [];
let lastData = null;
const $ = id => document.getElementById(id);

function esc(s){return String(s??'').replace(/[&<>]/g,c=>({'&':'&amp;','<':'&lt;','>':'&gt;'}[c]));}
function fmtTs(ms){const d=new Date(ms);return d.toTimeString().slice(0,8)+'.'+String(d.getMilliseconds()).padStart(3,'0');}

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
  for (const k of ['events','8082','8083','tel']) $('tab_'+k).classList.toggle('active', k===t);
  renderLog(true);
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
  await fetch('/api/clear', {method:'POST'}).catch(()=>{});
  renderLog(true);
}
function matchesFilter(ev){
  if (filter === 'ALL') return true;
  if (filter === 'VOICE') return ev.stage === 'VOICE' || ev.stage === 'WAKE';
  if (filter === 'BRAIN') return ev.stage === 'BRAIN' || ev.stage === 'CAPTURE' || ev.stage === 'STREAM' || ev.stage === 'OVERLAY';
  if (filter === 'GROUNDER') return ev.stage === 'GROUNDER';
  return true;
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
    $('sl_meta').innerHTML = sl.online
      ? `<b>Sideline :18901</b> <span class="pill ok">ONLINE</span> · Voice: <b>${esc(sl.voice_state||'idle')}</b> · Primary: <code>${esc(sl.model)}</code>`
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

    if (Array.isArray(d.events) && d.events.length) {
      for (const e of d.events) {
        if (e.seq > lastSeq) {
          allEvents.push(e);
          lastSeq = e.seq;
        }
      }
      if (allEvents.length > 400) allEvents = allEvents.slice(-400);
    }
    renderLog(false);
  } catch (e) {
    $('ts').textContent = 'Err: ' + e;
  }
}
poll();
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

        def do_POST(self) -> None:
            if self.path.startswith("/api/clear"):
                try:
                    sideline_fetch(18901, "/debug/events", method="DELETE")
                except Exception:
                    pass
                body = b'{"ok":true}'
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
                return
            self.send_response(404)
            self.end_headers()

        def do_GET(self) -> None:
            if self.path.startswith("/api/state"):
                after = 0
                if "after=" in self.path:
                    try:
                        after = int(self.path.split("after=", 1)[1].split("&", 1)[0])
                    except ValueError:
                        after = 0
                body = json.dumps(build_state(scratch_dir, after)).encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "application/json")
                self.send_header("Cache-Control", "no-store")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)
            else:
                body = HTML.encode("utf-8")
                self.send_response(200)
                self.send_header("Content-Type", "text/html; charset=utf-8")
                self.send_header("Cache-Control", "no-store")
                self.send_header("Content-Length", str(len(body)))
                self.end_headers()
                self.wfile.write(body)

    with ReusableTCPServer(("127.0.0.1", args.port), Handler) as srv:
        print(f"[sideline-live-debugger] listening on http://127.0.0.1:{args.port}", flush=True)
        srv.serve_forever()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
