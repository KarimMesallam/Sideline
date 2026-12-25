#!/usr/bin/env python3
"""Zero-overhead mobile-friendly live verbose monitor for Sideline Phase 2B.

Serves a read-only responsive dashboard on 127.0.0.1:<port> (exposable via Tailscale
with `share-link --expose`). Reads on-disk logs/JSON reports and caches `nvidia-smi`
for 2s so it adds zero measurable overhead to GPU inference or Sideline benchmarks.
"""
from __future__ import annotations

import argparse
import http.server
import json
import os
import socketserver
import subprocess
import time
import urllib.request
from pathlib import Path
from typing import Any


MODELS_DIR = Path("/mnt/e/Models/sideline-eval")
EXPECTED_FILES = [
    ("qwen3-vl-4b", "Qwen3VL-4B-Instruct-Q4_K_M.gguf", 2497281120),
    ("qwen3-vl-4b", "mmproj-Qwen3VL-4B-Instruct-Q8_0.gguf", 453953536),
    ("gemma-4-e4b", "gemma-4-E4B-it-Q4_0.gguf", 4596800000),
    ("gemma-4-e4b", "mmproj-gemma-4-E4B-it-Q8_0.gguf", 559000000),
    ("qwen3-vl-8b", "Qwen3VL-8B-Instruct-Q4_K_M.gguf", 5027784800),
    ("qwen3-vl-8b", "mmproj-Qwen3VL-8B-Instruct-F16.gguf", 1158500000),
    ("ui-venus-1.5-8b", "UI-Venus-1.5-8B.Q4_K_M.gguf", 5027784800),
    ("ui-venus-1.5-8b", "UI-Venus-1.5-8B.mmproj-f16.gguf", 1158500000),
]

_gpu_cache: tuple[float, dict[str, Any]] = (0.0, {})


def cached_gpu() -> dict[str, Any]:
    global _gpu_cache
    now = time.monotonic()
    if now - _gpu_cache[0] < 2.5 and _gpu_cache[1]:
        return _gpu_cache[1]
    try:
        out = subprocess.check_output(
            [
                "nvidia-smi",
                "--query-gpu=name,memory.used,memory.free,memory.total,utilization.gpu,temperature.gpu",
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
        }
    except Exception as e:
        info = {"error": str(e)}
    _gpu_cache = (now, info)
    return info


def read_tail(path: Path, max_bytes: int = 24_000) -> str:
    if not path.exists():
        return ""
    try:
        sz = path.stat().st_size
        with path.open("rb") as f:
            if sz > max_bytes:
                f.seek(sz - max_bytes)
            raw = f.read().decode("utf-8", errors="replace")
        # Clean carriage-return curl bars to keep only latest line per burst
        lines = []
        for ln in raw.splitlines():
            if "\r" in ln:
                parts = [p for p in ln.split("\r") if p.strip()]
                if parts:
                    lines.append(parts[-1])
            else:
                lines.append(ln)
        return "\n".join(lines[-140:])
    except Exception as e:
        return f"[read error: {e}]"


def load_json_safe(path: Path) -> Any:
    if not path.exists():
        return None
    try:
        return json.loads(path.read_text(encoding="utf-8"))
    except Exception:
        return None


def read_sideline_live_telemetry(port: int = 18901) -> dict[str, Any]:
    tok_p = Path(f"/mnt/c/Users/user/AppData/Local/sideline/session-{port}.token")
    if not tok_p.exists():
        return {"online": False}
    tok = tok_p.read_text(encoding="utf-8").strip()
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    try:
        r1 = urllib.request.Request(f"http://127.0.0.1:{port}/brain/status", headers={"X-Sideline-Token": tok})
        r2 = urllib.request.Request(f"http://127.0.0.1:{port}/telemetry/summary", headers={"X-Sideline-Token": tok})
        with opener.open(r1, timeout=1.5) as resp:
            bs = json.loads(resp.read().decode("utf-8"))
        with opener.open(r2, timeout=1.5) as resp:
            ts = json.loads(resp.read().decode("utf-8"))
        return {
            "online": True,
            "model": bs.get("config", {}).get("model"),
            "base_url": bs.get("config", {}).get("base_url"),
            "endpoint_class": bs.get("endpoint_class"),
            "active_mode": bs.get("active_mode", {}).get("name"),
            "telemetry": ts.get("telemetry"),
        }
    except Exception as e:
        return {"online": False, "error": str(e)}


def build_snapshot(scratch_dir: Path, dl_log: Path) -> dict[str, Any]:
    files = []
    total_got = 0
    total_exp = 0
    for sub, fname, exp_b in EXPECTED_FILES:
        p = MODELS_DIR / sub / fname
        got_b = p.stat().st_size if p.exists() else 0
        total_got += got_b
        total_exp += exp_b
        pct = min(100.0, round(100.0 * got_b / exp_b, 1)) if exp_b else 0.0
        files.append(
            {
                "model": sub,
                "file": fname,
                "got_gib": round(got_b / (1024**3), 2),
                "exp_gib": round(exp_b / (1024**3), 2),
                "pct": pct,
                "done": got_b >= exp_b * 0.96,
            }
        )

    baseline_vlm = load_json_safe(scratch_dir / "phase2b_baseline_strata_glimmer.json")
    baseline_px = load_json_safe(scratch_dir / "phase2b_grounding_glimmer.json")
    shootout_summary = load_json_safe(scratch_dir / "phase2b_shootout_summary.json")

    candidates_live = {}
    for cid in ["qwen3-vl-4b", "gemma-4-e4b", "qwen3-vl-8b", "ui-venus-1.5-8b"]:
        vlm = load_json_safe(scratch_dir / f"phase2b_vlm_{cid}.json")
        px = load_json_safe(scratch_dir / f"phase2b_px_{cid}.json")
        if vlm or px:
            candidates_live[cid] = {"vlm": vlm, "px": px}

    logs = {
        "shootout": read_tail(scratch_dir / "phase2b_shootout.log"),
        "download": read_tail(dl_log),
        "llama_active": "",
    }
    llama_logs = sorted(scratch_dir.glob("llama_*.log"), key=lambda p: p.stat().st_mtime, reverse=True)
    if llama_logs:
        logs["llama_active_name"] = llama_logs[0].name
        logs["llama_active"] = read_tail(llama_logs[0])

    return {
        "ts": time.strftime("%Y-%m-%d %H:%M:%S"),
        "gpu": cached_gpu(),
        "downloads": {
            "got_gib": round(total_got / (1024**3), 2),
            "exp_gib": round(total_exp / (1024**3), 2),
            "pct": min(100.0, round(100.0 * total_got / max(total_exp, 1), 1)),
            "files": files,
        },
        "baseline": {"vlm": baseline_vlm, "px": baseline_px},
        "shootout_summary": shootout_summary,
        "candidates_live": candidates_live,
        "sideline_live": read_sideline_live_telemetry(18901),
        "logs": logs,
    }


HTML = """<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8" />
<meta name="viewport" content="width=device-width,initial-scale=1" />
<title>Sideline Phase 2B — Live Debug Monitor</title>
<style>
  :root{--bg:#0b1017;--card:#121923;--line:#223042;--fg:#e6edf5;--muted:#8ea0b5;--accent:#38bdf8;--ok:#34d399;--warn:#fbbf24;--bad:#f87171}
  *{box-sizing:border-box}
  body{margin:0;padding:14px;background:var(--bg);color:var(--fg);font:14px/1.45 -apple-system,BlinkMacSystemFont,"Segoe UI",Roboto,sans-serif}
  h1{margin:0 0 4px;font-size:18px;display:flex;align-items:center;gap:8px;flex-wrap:wrap}
  h2{margin:0 0 10px;font-size:13px;text-transform:uppercase;letter-spacing:.08em;color:var(--accent)}
  .sub{color:var(--muted);font-size:12px;margin-bottom:12px;display:flex;gap:10px;flex-wrap:wrap;align-items:center}
  .pill{display:inline-block;padding:2px 8px;border-radius:99px;font-size:11px;font-weight:600;background:#1a2636;border:1px solid var(--line)}
  .ok{color:var(--ok);border-color:rgba(52,211,153,.4)}
  .warn{color:var(--warn);border-color:rgba(251,191,36,.4)}
  .bad{color:var(--bad);border-color:rgba(248,113,113,.4)}
  .grid{display:grid;grid-template-columns:repeat(auto-fit,minmax(320px,1fr));gap:12px;margin-bottom:12px}
  .card{background:var(--card);border:1px solid var(--line);border-radius:12px;padding:12px}
  .bar{height:8px;border-radius:99px;background:#1b2636;overflow:hidden;margin:6px 0}
  .bar>div{height:100%;background:linear-gradient(90deg,#0ea5e9,#34d399);transition:width .3s}
  table{width:100%;border-collapse:collapse;font-size:12px}
  th,td{padding:6px 6px;border-bottom:1px solid #1d2838;text-align:left;white-space:nowrap}
  th{color:var(--muted);font-weight:600}
  .wrap{overflow-x:auto}
  pre{margin:0;padding:10px;background:#070b10;border:1px solid #1b2636;border-radius:8px;font:11.5px/1.4 ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;color:#cbd5e1;max-height:360px;overflow:auto;white-space:pre-wrap;word-break:break-word}
  .tabs{display:flex;gap:6px;margin-bottom:8px;flex-wrap:wrap}
  button{background:#182332;color:var(--fg);border:1px solid var(--line);border-radius:8px;padding:5px 10px;font-size:12px;cursor:pointer}
  button.active{background:#0284c7;border-color:#38bdf8;color:#fff}
  details{margin-top:8px;border:1px solid #1d2838;border-radius:8px;padding:8px;background:#0e151f}
  summary{cursor:pointer;font-weight:600;font-size:12px;color:#cbd5e1}
  .kv{display:grid;grid-template-columns:repeat(auto-fit,minmax(130px,1fr));gap:8px}
  .metric{background:#0e151f;border:1px solid #1d2838;border-radius:8px;padding:8px}
  .metric .k{font-size:11px;color:var(--muted)}
  .metric .v{font-size:16px;font-weight:700;margin-top:2px}
</style>
</head>
<body>
<h1>Sideline Phase 2B — Live Debug Monitor <span id="live_pill" class="pill ok">LIVE · 2s</span></h1>
<div class="sub">
  <span id="ts">Loading...</span>
  <button id="btn_pause" onclick="togglePoll()">Pause Refresh</button>
  <button onclick="poll()">Refresh Now</button>
  <a href="/api/state" target="_blank" style="color:var(--accent);font-size:12px">Raw JSON</a>
</div>

<div class="grid">
  <div class="card">
    <h2>RTX 4090 &amp; Live Sideline (:18901)</h2>
    <div class="kv" id="gpu_kv"></div>
    <div id="sideline_box" style="margin-top:10px;font-size:12px;color:var(--muted)"></div>
  </div>

  <div class="card">
    <h2>Candidate Downloads (E:\Models\sideline-eval)</h2>
    <div style="display:flex;justify-content:space-between;font-size:12px">
      <span id="dl_text">0 / 0 GiB</span><span id="dl_pct">0%</span>
    </div>
    <div class="bar"><div id="dl_bar" style="width:0%"></div></div>
    <div class="wrap"><table id="dl_tbl"><thead><tr><th>Model</th><th>File</th><th>Size</th><th>Status</th></tr></thead><tbody></tbody></table></div>
  </div>
</div>

<div class="card" style="margin-bottom:12px">
  <h2>Scoreboard: Glimmer Baseline vs. Isolated RTX 4090 Candidates</h2>
  <div class="wrap">
    <table id="score_tbl">
      <thead>
        <tr>
          <th>Model</th><th>VRAM Δ</th><th>VLM Pass</th><th>JSON %</th>
          <th>Vis TTFT p50/p95</th><th>Vis E2E p50/p95</th>
          <th>3440px Hit</th><th>Med / p95 px</th><th>Adj Err</th><th>Trap</th>
        </tr>
      </thead>
      <tbody></tbody>
    </table>
  </div>
  <div id="case_details"></div>
</div>

<div class="card">
  <h2>Verbose Step-by-Step Logs (Zero-Overhead File Tail)</h2>
  <div class="tabs">
    <button id="t_shootout" class="active" onclick="setTab('shootout')">Shootout Runner</button>
    <button id="t_download" onclick="setTab('download')">Download Stream</button>
    <button id="t_llama_active" onclick="setTab('llama_active')">Active llama-server</button>
    <button id="t_sideline" onclick="setTab('sideline')">Live Sideline Telemetry</button>
  </div>
  <pre id="log_pre">Waiting for logs...</pre>
</div>

<script>
let paused = false;
let tab = 'shootout';
let lastData = null;
const $ = id => document.getElementById(id);

function togglePoll() {
  paused = !paused;
  $('btn_pause').textContent = paused ? 'Resume Refresh' : 'Pause Refresh';
  $('live_pill').textContent = paused ? 'PAUSED' : 'LIVE · 2s';
  $('live_pill').className = 'pill ' + (paused ? 'warn' : 'ok');
}
function setTab(t) {
  tab = t;
  for (const k of ['shootout','download','llama_active','sideline']) $('t_'+k).classList.toggle('active', k===t);
  renderLog();
}
function fmtPair(st) {
  if (!st || !st.count) return '—';
  return Math.round(st.p50_ms) + ' / ' + Math.round(st.p95_ms) + ' ms';
}
function esc(s) {
  return String(s ?? '').replace(/[&<>]/g, c => ({'&':'&amp;','<':'&lt;','>':'&gt;'}[c]));
}
function renderLog() {
  if (!lastData) return;
  const pre = $('log_pre');
  const atBottom = pre.scrollTop + pre.clientHeight >= pre.scrollHeight - 40;
  if (tab === 'sideline') {
    pre.textContent = JSON.stringify(lastData.sideline_live, null, 2);
  } else {
    const label = tab === 'llama_active' && lastData.logs.llama_active_name ? ('[' + lastData.logs.llama_active_name + ']\\n') : '';
    pre.textContent = label + (lastData.logs[tab] || '(no output yet for this stage)');
  }
  if (atBottom) pre.scrollTop = pre.scrollHeight;
}
function renderRow(name, vram, vlm, px) {
  const vqa = vlm?.by_category?.visual_qa;
  const po = px?.outcomes;
  const hitStr = po ? (po.hit_inside + '/' + po.total_targets + ' (' + po.hit_inside_pct + '%)') : '—';
  const distStr = po && po.median_dist_px != null ? (po.median_dist_px + ' / ' + po.p95_dist_px + ' px') : '—';
  const adjStr = po ? String(po.wrong_adjacent_count) : '—';
  const trapStr = po ? (po.trap_abstained ? '<span class="pill ok">PASS</span>' : '<span class="pill bad">FAIL</span>') : '—';
  return `<tr>
    <td><b>${esc(name)}</b></td>
    <td>${esc(vram)}</td>
    <td>${vlm ? vlm.outcomes.pass_pct + '%' : '—'}</td>
    <td>${vlm ? vlm.outcomes.parsed_json_pct + '%' : '—'}</td>
    <td>${fmtPair(vqa?.success_ttft)}</td>
    <td>${fmtPair(vqa?.success_e2e)}</td>
    <td>${esc(hitStr)}</td>
    <td>${esc(distStr)}</td>
    <td>${esc(adjStr)}</td>
    <td>${trapStr}</td>
  </tr>`;
}
function renderCaseDetails(name, px) {
  if (!px || !px.cases) return '';
  const rows = px.cases.map(c => `<tr>
    <td>${esc(c.case_id)}</td>
    <td><span class="pill ${c.verdict==='hit_inside'||c.verdict==='abstained_correctly'?'ok':(c.verdict==='wrong_adjacent'?'bad':'warn')}">${esc(c.verdict)}</span></td>
    <td>${c.dx_px!=null ? (c.dx_px + ', ' + c.dy_px) : '—'}</td>
    <td>${c.dist_px!=null ? (c.dist_px + ' px') : '—'}</td>
    <td>${esc(c.wrong_adjacent || '—')}</td>
    <td>${c.ttft_ms!=null ? Math.round(c.ttft_ms)+' / '+Math.round(c.e2e_ms)+' ms' : '—'}</td>
  </tr>`).join('');
  return `<details><summary>${esc(name)} — 3440×1440 Per-Target Pixel Breakdown</summary>
    <div class="wrap"><table><thead><tr><th>Target</th><th>Verdict</th><th>dx, dy</th><th>Dist</th><th>Wrong Adj</th><th>TTFT / E2E</th></tr></thead><tbody>${rows}</tbody></table></div>
  </details>`;
}
async function poll() {
  try {
    const r = await fetch('/api/state', {cache:'no-store'});
    const d = await r.json();
    lastData = d;
    $('ts').textContent = 'Updated: ' + d.ts;
    const g = d.gpu || {};
    $('gpu_kv').innerHTML = g.error ? `<div class="metric"><div class="k">GPU</div><div class="v">${esc(g.error)}</div></div>` : `
      <div class="metric"><div class="k">VRAM Used / Total</div><div class="v">${g.used_mib} / ${g.total_mib} MiB</div></div>
      <div class="metric"><div class="k">VRAM Free</div><div class="v" style="color:${g.free_mib>8000?'var(--ok)':'var(--warn)'}">${g.free_mib} MiB</div></div>
      <div class="metric"><div class="k">GPU Util / Temp</div><div class="v">${g.util_pct}% · ${g.temp_c}°C</div></div>
    `;
    const sl = d.sideline_live || {};
    const t = sl.telemetry;
    $('sideline_box').innerHTML = sl.online
      ? `<b>Sideline :18901</b> <span class="pill ok">ONLINE</span> · Model: <code>${esc(sl.model)}</code> @ <code>${esc(sl.base_url)}</code>`
        + (t?.outcomes?.total ? ` · Turns: ${t.outcomes.total} (${t.outcomes.success_pct.toFixed(0)}% ok) · TTFT p50: ${t.success_ttft.p50_ms}ms · E2E p50: ${t.success_e2e.p50_ms}ms` : '')
      : `<b>Sideline :18901</b> <span class="pill warn">OFFLINE</span>`;

    $('dl_text').textContent = `${d.downloads.got_gib} / ${d.downloads.exp_gib} GiB`;
    $('dl_pct').textContent = `${d.downloads.pct}%`;
    $('dl_bar').style.width = `${d.downloads.pct}%`;
    $('dl_tbl').querySelector('tbody').innerHTML = d.downloads.files.map(f => `<tr>
      <td>${esc(f.model)}</td><td>${esc(f.file)}</td><td>${f.got_gib}/${f.exp_gib}G</td>
      <td><span class="pill ${f.done?'ok':(f.got_gib>0?'warn':'')}">${f.done?'DONE':(f.got_gib>0?f.pct+'%':'QUEUED')}</span></td>
    </tr>`).join('');

    let sb = '';
    let det = '';
    if (d.baseline.vlm || d.baseline.px) {
      sb += renderRow('Baseline: Strata Glimmer 30B (mmproj-ram)', '~18.3 GiB', d.baseline.vlm, d.baseline.px);
      det += renderCaseDetails('Baseline: Strata Glimmer 30B', d.baseline.px);
    }
    const vramById = {};
    if (Array.isArray(d.shootout_summary)) {
      for (const s of d.shootout_summary) vramById[s.id] = s.vram_delta_mib != null ? ('+' + s.vram_delta_mib + ' MiB') : '—';
    }
    for (const [cid, obj] of Object.entries(d.candidates_live || {})) {
      sb += renderRow('Candidate: ' + cid, vramById[cid] || 'measured', obj.vlm, obj.px);
      det += renderCaseDetails('Candidate: ' + cid, obj.px);
    }
    $('score_tbl').querySelector('tbody').innerHTML = sb || '<tr><td colspan="10">Waiting for shootout results...</td></tr>';
    // Preserve open/closed state only if count changed
    if ($('case_details').dataset.key !== Object.keys(d.candidates_live || {}).join(',')) {
      $('case_details').innerHTML = det;
      $('case_details').dataset.key = Object.keys(d.candidates_live || {}).join(',');
    }
    renderLog();
  } catch (e) {
    $('ts').textContent = 'Poll error: ' + e;
  }
}
poll();
setInterval(() => { if (!paused) poll(); }, 2000);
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
    ap.add_argument("--dl-log", required=True)
    args = ap.parse_args()
    scratch_dir = Path(args.scratch_dir)
    dl_log = Path(args.dl_log)

    class Handler(http.server.BaseHTTPRequestHandler):
        def log_message(self, format: str, *a: Any) -> None:
            return

        def do_GET(self) -> None:
            if self.path.startswith("/api/state"):
                body = json.dumps(build_snapshot(scratch_dir, dl_log)).encode("utf-8")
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
        print(f"[phase2b-monitor] listening on http://127.0.0.1:{args.port}", flush=True)
        srv.serve_forever()
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
