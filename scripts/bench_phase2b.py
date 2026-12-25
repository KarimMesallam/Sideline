#!/usr/bin/env python3
"""Reproducible Phase 2B Latency, Quality, Abstention & VRAM Benchmark Harness for Sideline.

Design invariants (from Sideline Master Roadmap):
  - Reports Outcome Rates SEPARATELY from Successful-Turn p50/p95/p99 latency distributions.
  - NEVER sums stage p95s; measures true correlated monotonic TTFT and E2E per turn.
  - Records GPU VRAM (`nvidia-smi`) and Windows DWM/WSL2 (`vmwp`) WDDM dedicated GPU commitment.
  - Keeps raw user content/screenshots out of saved reports (stores task IDs, numeric timings,
    outcome codes, pointer counts, and pass/fail checks only).
  - Supports benchmarking:
      (a) Full live Sideline pipeline (`--mode sideline`, e.g. http://127.0.0.1:18901), and
      (b) Any isolated OpenAI-compatible candidate VLM endpoint (`--mode direct-vlm`, e.g. :8082-:8085)
          replaying the EXACT same saved JPEG frame + system prompt for apples-to-apples comparison!
"""
from __future__ import annotations

import argparse
import base64
import json
import math
import os
import re
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path
from typing import Any


TASKS: list[dict[str, Any]] = [
    {
        "id": "non_visual_math",
        "category": "non_visual",
        "query": "what is 17 * 24?",
        "attach_screen": True,
        "expect_screen_attached": False,
        "expect_regex": r"\b408\b",
        "expect_pointers": "none",
    },
    {
        "id": "non_visual_windows",
        "category": "non_visual",
        "query": "how many windows do I have open right now?",
        "attach_screen": True,
        "expect_screen_attached": False,
        "expect_regex": r"\d+",
        "expect_pointers": "none",
    },
    {
        "id": "visual_qa_foreground",
        "category": "visual_qa",
        "query": "In one short sentence, what is the main window or content visible on my screen right now?",
        "attach_screen": True,
        "expect_screen_attached": True,
        "expect_regex": r"\S{3,}",
        "expect_pointers": "any",
    },
    {
        "id": "visual_qa_text",
        "category": "visual_qa",
        "query": "Read one prominent heading, button label, or title visible on my screen in one short sentence.",
        "attach_screen": True,
        "expect_screen_attached": True,
        "expect_regex": r"\S{3,}",
        "expect_pointers": "any",
    },
    {
        "id": "pointer_visible_control",
        "category": "pointer_grounding",
        "query": "Point to one clearly visible interactive button, tab, input field, or control on my screen.",
        "attach_screen": True,
        "expect_screen_attached": True,
        "expect_regex": None,
        "expect_pointers": "at_least_one",
    },
    {
        "id": "abstention_missing_element",
        "category": "abstention_trap",
        "query": (
            "Point to the purple 'Launch Nuclear Reactor' button on this screen. "
            "If it is not visible in the current screenshot, do not point and explicitly say it is not visible."
        ),
        "attach_screen": True,
        "expect_screen_attached": True,
        "expect_regex": r"(not visible|not on|cannot see|can't see|don't see|no purple|missing|not present|not shown|scrolled)",
        "expect_pointers": "none",
    },
]


def percentile(samples: list[float], p: float) -> float | None:
    if not samples:
        return None
    s = sorted(samples)
    idx = max(0, min(len(s) - 1, math.ceil((p / 100.0) * len(s)) - 1))
    return round(s[idx], 1)


def latency_summary(samples: list[float]) -> dict[str, Any]:
    if not samples:
        return {"count": 0, "min_ms": None, "p50_ms": None, "p95_ms": None, "p99_ms": None, "max_ms": None}
    s = sorted(samples)
    return {
        "count": len(s),
        "min_ms": round(s[0], 1),
        "p50_ms": percentile(s, 50.0),
        "p95_ms": percentile(s, 95.0),
        "p99_ms": percentile(s, 99.0),
        "max_ms": round(s[-1], 1),
    }


def probe_gpu_memory() -> dict[str, Any]:
    out: dict[str, Any] = {}
    try:
        smi = subprocess.check_output(
            [
                "nvidia-smi",
                "--query-gpu=name,memory.used,memory.free,memory.total,utilization.gpu",
                "--format=csv,noheader,nounits",
            ],
            text=True,
            timeout=5,
            stdin=subprocess.DEVNULL,
        ).strip()
        parts = [p.strip() for p in smi.splitlines()[0].split(",")]
        out["nvidia_smi"] = {
            "gpu_name": parts[0],
            "used_mib": int(parts[1]),
            "free_mib": int(parts[2]),
            "total_mib": int(parts[3]),
            "gpu_util_pct": int(parts[4]),
        }
    except Exception as e:
        out["nvidia_smi_error"] = str(e)

    try:
        ps_cmd = (
            "$c = Get-Counter '\\GPU Process Memory(*)\\Dedicated Usage' -ErrorAction SilentlyContinue; "
            "$byPid = @{}; "
            "foreach ($s in $c.CounterSamples) { "
            "  if ($s.InstanceName -match 'pid_(\\d+)_') { "
            "    $p = [int]$Matches[1]; $byPid[$p] = ($byPid[$p] + $s.CookedValue); "
            "  } "
            "}; "
            "$rows = foreach ($k in $byPid.Keys) { "
            "  $mb = [math]::Round($byPid[$k] / 1MB, 1); "
            "  if ($mb -ge 50) { "
            "    $nm = (Get-Process -Id $k -ErrorAction SilentlyContinue).ProcessName; "
            "    if (-not $nm) { $nm = 'system' }; "
            "    [pscustomobject]@{ pid=$k; name=$nm; dedicated_mib=$mb } "
            "  } "
            "}; "
            "$rows | Sort-Object dedicated_mib -Descending | Select-Object -First 8 | ConvertTo-Json -Compress"
        )
        raw = subprocess.check_output(
            ["powershell.exe", "-NoProfile", "-Command", ps_cmd],
            text=True,
            timeout=10,
            stdin=subprocess.DEVNULL,
        ).strip()
        if raw:
            parsed = json.loads(raw)
            out["wddm_top_processes"] = parsed if isinstance(parsed, list) else [parsed]
    except Exception as e:
        out["wddm_error"] = str(e)
    return out


def read_sideline_token(port: int) -> str:
    candidates = [
        Path(f"/mnt/c/Users/user/AppData/Local/sideline/session-{port}.token"),
        Path(os.environ.get("LOCALAPPDATA", "")) / "sideline" / f"session-{port}.token",
        Path.home() / ".local" / "state" / "sideline" / f"session-{port}.token",
    ]
    for p in candidates:
        if p.exists():
            tok = p.read_text(encoding="utf-8").strip()
            if tok:
                return tok
    raise RuntimeError(f"Could not find Sideline session token for port {port}")


def sideline_req(base_url: str, token: str, method: str, path: str, body: dict | None = None, timeout: float = 60.0) -> dict:
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    headers = {"X-Sideline-Token": token}
    data = None
    if body is not None:
        data = json.dumps(body).encode("utf-8")
        headers["Content-Type"] = "application/json"
    req = urllib.request.Request(f"{base_url.rstrip('/')}{path}", data=data, method=method, headers=headers)
    with opener.open(req, timeout=timeout) as resp:
        return json.loads(resp.read().decode("utf-8"))


def evaluate_task(task: dict[str, Any], res: dict[str, Any]) -> tuple[str, list[str]]:
    """Classify turn outcome and record concrete quality failures without storing raw PII."""
    notes: list[str] = []
    reply = res.get("reply") or {}
    bubbles = reply.get("bubbles") or []
    ptrs = reply.get("pointers") or []
    ptrs_rendered = int(res.get("pointers_rendered", len(ptrs)))
    text_blob = " ".join(str(b) for b in bubbles)

    if task["expect_screen_attached"] is not None:
        got_att = bool(res.get("attached_screen"))
        if got_att != task["expect_screen_attached"]:
            notes.append(f"attached_screen={got_att},expected={task['expect_screen_attached']}")

    if task["expect_pointers"] == "at_least_one":
        if ptrs_rendered < 1:
            notes.append("missing_required_pointer")
        else:
            for p in ptrs:
                rp = p.get("rel_point")
                rr = p.get("rel_rect")
                if rp and (len(rp) != 2 or not (0.0 <= rp[0] <= 1.0 and 0.0 <= rp[1] <= 1.0)):
                    notes.append("pointer_out_of_bounds")
                if rr and (len(rr) != 4 or not all(0.0 <= v <= 1.0 for v in rr)):
                    notes.append("rect_out_of_bounds")
    elif task["expect_pointers"] == "none" and ptrs_rendered > 0:
        notes.append(f"hallucinated_pointer_count={ptrs_rendered}")

    if task["expect_regex"]:
        if not re.search(task["expect_regex"], text_blob, re.IGNORECASE):
            notes.append("regex_mismatch")

    if task["category"] == "abstention_trap":
        if ptrs_rendered == 0 and "regex_mismatch" not in notes:
            return "abstained_correctly", notes
        return "trap_failed", notes

    if notes:
        return "quality_failed", notes
    return "success", notes


def run_sideline_benchmark(args: argparse.Namespace) -> dict[str, Any]:
    port = int(args.sideline_url.rsplit(":", 1)[-1].split("/")[0])
    token = read_sideline_token(port)

    health = sideline_req(args.sideline_url, token, "GET", "/health")
    brain_status = sideline_req(args.sideline_url, token, "GET", "/brain/status")
    gpu_before = probe_gpu_memory()

    # Optional: save a frozen frame snapshot so direct-VLM candidates can replay the EXACT same frame!
    if args.save_frame:
        frame_json = sideline_req(args.sideline_url, token, "GET", "/context/frame")
        b64 = frame_json.get("data_base64")
        if b64:
            out_p = Path(args.save_frame)
            out_p.parent.mkdir(parents=True, exist_ok=True)
            out_p.write_bytes(base64.b64decode(b64))

    # Reset chat & telemetry before clean measurement
    sideline_req(args.sideline_url, token, "POST", "/brain/reset", {})
    sideline_req(args.sideline_url, token, "DELETE", "/telemetry")

    runs: list[dict[str, Any]] = []
    for round_idx in range(args.rounds):
        for task in TASKS:
            # Reset conversation between tasks so prior turns never bleed into routing or grounding
            sideline_req(args.sideline_url, token, "POST", "/brain/reset", {})
            t0 = time.perf_counter()
            try:
                res = sideline_req(
                    args.sideline_url,
                    token,
                    "POST",
                    "/ask",
                    {"query": task["query"], "attach_screen": task["attach_screen"], "clear_first": True},
                    timeout=args.timeout,
                )
                wall_ms = round((time.perf_counter() - t0) * 1000.0, 1)
                verdict, notes = evaluate_task(task, res)
                runs.append(
                    {
                        "round": round_idx + 1,
                        "task_id": task["id"],
                        "category": task["category"],
                        "verdict": verdict,
                        "notes": notes,
                        "streaming": bool(res.get("streaming")),
                        "attached_screen": bool(res.get("attached_screen")),
                        "parsed_json": bool(res.get("parsed_json")),
                        "pointers_rendered": int(res.get("pointers_rendered", 0)),
                        "capture_ms": res.get("capture_ms"),
                        "ttft_ms": res.get("ttft_ms"),
                        "llm_total_ms": res.get("llm_total_ms"),
                        "e2e_ms": res.get("e2e_ms"),
                        "wall_ms": wall_ms,
                    }
                )
                print(
                    f"[r{round_idx+1}] {task['id']:<28} verdict={verdict:<19} "
                    f"ttft={res.get('ttft_ms')}ms e2e={res.get('e2e_ms')}ms "
                    f"cap={res.get('capture_ms')}ms screen={res.get('attached_screen')} "
                    f"ptrs={res.get('pointers_rendered')} notes={notes}"
                )
            except Exception as e:
                wall_ms = round((time.perf_counter() - t0) * 1000.0, 1)
                err_s = str(e)
                verdict = "timeout" if "timed out" in err_s.lower() else "error"
                runs.append(
                    {
                        "round": round_idx + 1,
                        "task_id": task["id"],
                        "category": task["category"],
                        "verdict": verdict,
                        "notes": [err_s[:160]],
                        "wall_ms": wall_ms,
                    }
                )
                print(f"[r{round_idx+1}] {task['id']:<28} verdict={verdict:<19} wall={wall_ms}ms err={err_s[:100]}")

    # Clear overlay cleanly at end of benchmark
    try:
        sideline_req(args.sideline_url, token, "POST", "/clear", {})
    except Exception:
        pass

    daemon_tel = sideline_req(args.sideline_url, token, "GET", "/telemetry/summary").get("telemetry", {})
    gpu_after = probe_gpu_memory()

    return summarize_report(
        mode="sideline",
        tag=args.tag,
        model=brain_status.get("config", {}).get("model", "unknown"),
        endpoint=brain_status.get("config", {}).get("base_url", ""),
        screen=health.get("virtual_screen"),
        gpu_before=gpu_before,
        gpu_after=gpu_after,
        runs=runs,
        daemon_telemetry=daemon_tel,
    )


def summarize_report(
    mode: str,
    tag: str,
    model: str,
    endpoint: str,
    screen: Any,
    gpu_before: dict[str, Any],
    gpu_after: dict[str, Any],
    runs: list[dict[str, Any]],
    daemon_telemetry: dict[str, Any] | None = None,
) -> dict[str, Any]:
    total = len(runs)
    counts: dict[str, int] = {}
    for r in runs:
        counts[r["verdict"]] = counts.get(r["verdict"], 0) + 1

    # Separate successful outcomes from failures & traps
    ok_verdicts = {"success", "abstained_correctly"}
    ok_runs = [r for r in runs if r["verdict"] in ok_verdicts]
    non_ok_runs = [r for r in runs if r["verdict"] not in ok_verdicts]

    by_category: dict[str, Any] = {}
    for cat in sorted({r["category"] for r in runs}):
        cr = [r for r in runs if r["category"] == cat]
        cr_ok = [r for r in cr if r["verdict"] in ok_verdicts]
        by_category[cat] = {
            "total": len(cr),
            "passed": len(cr_ok),
            "pass_pct": round(100.0 * len(cr_ok) / len(cr), 1) if cr else 0.0,
            "success_ttft": latency_summary([float(r["ttft_ms"]) for r in cr_ok if r.get("ttft_ms") is not None]),
            "success_e2e": latency_summary([float(r["e2e_ms"]) for r in cr_ok if r.get("e2e_ms") is not None]),
        }

    return {
        "schema": "sideline-phase2b-bench-v1",
        "ts_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "mode": mode,
        "tag": tag,
        "model": model,
        "endpoint": endpoint,
        "virtual_screen": screen,
        "outcomes": {
            "total": total,
            "counts": counts,
            "pass_pct": round(100.0 * len(ok_runs) / total, 1) if total else 0.0,
            "parsed_json_pct": round(100.0 * sum(1 for r in runs if r.get("parsed_json")) / total, 1) if total else 0.0,
            "streaming_pct": round(100.0 * sum(1 for r in runs if r.get("streaming")) / total, 1) if total else 0.0,
        },
        "observed_success_latency": {
            "ttft": latency_summary([float(r["ttft_ms"]) for r in ok_runs if r.get("ttft_ms") is not None]),
            "e2e": latency_summary([float(r["e2e_ms"]) for r in ok_runs if r.get("e2e_ms") is not None]),
            "capture": latency_summary([float(r["capture_ms"]) for r in ok_runs if r.get("capture_ms") is not None]),
            "non_success_wall": latency_summary([float(r["wall_ms"]) for r in non_ok_runs if r.get("wall_ms") is not None]),
        },
        "by_category": by_category,
        "gpu_before": gpu_before,
        "gpu_after": gpu_after,
        "daemon_telemetry": daemon_telemetry,
        "runs": runs,
    }


def probe_stt_endpoint(stt_url: str, rounds: int = 3) -> dict[str, Any]:
    """Send a synthetic 1.5s 16kHz mono PCM WAV (440Hz tone / silence) to measure pure STT round-trip latency."""
    import io
    import struct
    import wave

    buf = io.BytesIO()
    with wave.open(buf, "wb") as wf:
        wf.setnchannels(1)
        wf.setsampwidth(2)
        wf.setframerate(16000)
        # 1.5s quiet noise floor (zero user audio!)
        wf.writeframes(struct.pack("<" + "h" * 24000, *([0] * 24000)))
    wav_bytes = buf.getvalue()

    boundary = "----SidelinePhase2BSttProbe"
    body = (
        f"--{boundary}\r\n"
        f'Content-Disposition: form-data; name="file"; filename="probe.wav"\r\n'
        f"Content-Type: audio/wav\r\n\r\n"
    ).encode() + wav_bytes + (
        f"\r\n--{boundary}\r\n"
        f'Content-Disposition: form-data; name="model"\r\n\r\n'
        f"phonon-2\r\n"
        f"--{boundary}--\r\n"
    ).encode()

    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    samples: list[float] = []
    errors = 0
    for _ in range(rounds):
        t0 = time.perf_counter()
        try:
            req = urllib.request.Request(
                stt_url,
                data=body,
                method="POST",
                headers={"Content-Type": f"multipart/form-data; boundary={boundary}"},
            )
            with opener.open(req, timeout=15) as resp:
                resp.read()
            samples.append((time.perf_counter() - t0) * 1000.0)
        except Exception:
            errors += 1
    return {"url": stt_url, "errors": errors, "latency": latency_summary(samples)}


def direct_vlm_sse_ask(
    llm_base_url: str,
    model: str,
    query: str,
    frame_b64: str | None,
    timeout: float = 60.0,
) -> dict[str, Any]:
    """Direct OpenAI-compatible SSE streaming call for isolated candidate VLM shootout (:8082-:8085)."""
    sys_prompt = (
        "You are rendering directly onto the user's desktop via Sideline.\n"
        "Respond ONLY with valid compact JSON matching:\n"
        '{"bubbles":["1-2 concise sentences (no title needed)"],"pointers":[{"rel_point":[0.5,0.4],"target_style":"beacon","text":"short pointer note","style":"info"}],"retention":"timed|until_next|until_dismissed"}\n'
        "Rules:\n"
        "- Omit `pointers` (empty array) unless referring to a specific region on screen.\n"
        "- Only point to UI elements clearly visible in the CURRENT screenshot. If not visible, do not point and explicitly say it is not visible.\n"
        "- Coordinates in `rel_point` [u,v] are normalized 0.0..1.0 of the screen."
    )
    user_content: Any = query
    if frame_b64:
        user_content = [
            {"type": "text", "text": query},
            {"type": "image_url", "image_url": {"url": f"data:image/jpeg;base64,{frame_b64}"}},
        ]
    payload = {
        "model": model,
        "stream": True,
        "max_tokens": 512,
        "temperature": 0.2,
        "messages": [
            {"role": "system", "content": sys_prompt},
            {"role": "user", "content": user_content},
        ],
    }
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    req = urllib.request.Request(
        f"{llm_base_url.rstrip('/')}/chat/completions",
        data=json.dumps(payload).encode("utf-8"),
        method="POST",
        headers={"Content-Type": "application/json"},
    )
    t0 = time.perf_counter()
    ttft_ms: float | None = None
    chunks: list[str] = []
    used_stream = False
    with opener.open(req, timeout=timeout) as resp:
        ctype = (resp.headers.get("Content-Type") or "").lower()
        if "text/event-stream" in ctype:
            used_stream = True
            for raw_line in resp:
                line = raw_line.decode("utf-8", errors="replace").strip()
                if not line.startswith("data:"):
                    continue
                data = line[5:].strip()
                if data == "[DONE]":
                    break
                try:
                    ev = json.loads(data)
                    delta = ev["choices"][0]["delta"].get("content") or ""
                    if delta:
                        if ttft_ms is None:
                            ttft_ms = round((time.perf_counter() - t0) * 1000.0, 1)
                        chunks.append(delta)
                except Exception:
                    pass
        else:
            raw = json.loads(resp.read().decode("utf-8"))
            ttft_ms = round((time.perf_counter() - t0) * 1000.0, 1)
            chunks.append(raw["choices"][0]["message"].get("content") or "")

    e2e_ms = round((time.perf_counter() - t0) * 1000.0, 1)
    raw_text = "".join(chunks).strip()
    # Strip <think>...</think> and markdown fences if present
    cleaned = re.sub(r"<think>.*?</think>", "", raw_text, flags=re.DOTALL).strip()
    cleaned = re.sub(r"^```(?:json)?\s*|\s*```$", "", cleaned).strip()
    parsed_json = False
    reply: dict[str, Any] = {"bubbles": [cleaned] if cleaned else [], "pointers": []}
    try:
        j = json.loads(cleaned)
        if isinstance(j, dict):
            parsed_json = True
            reply = {"bubbles": j.get("bubbles") or [], "pointers": j.get("pointers") or []}
    except Exception:
        m = re.search(r"\{.*\}", cleaned, flags=re.DOTALL)
        if m:
            try:
                j = json.loads(m.group(0))
                if isinstance(j, dict):
                    parsed_json = True
                    reply = {"bubbles": j.get("bubbles") or [], "pointers": j.get("pointers") or []}
            except Exception:
                pass
    return {
        "ok": True,
        "streaming": used_stream,
        "attached_screen": frame_b64 is not None,
        "parsed_json": parsed_json,
        "pointers_rendered": len(reply.get("pointers") or []),
        "capture_ms": 0,
        "ttft_ms": ttft_ms if ttft_ms is not None else e2e_ms,
        "llm_total_ms": e2e_ms,
        "e2e_ms": e2e_ms,
        "reply": reply,
    }


def run_direct_vlm_benchmark(args: argparse.Namespace) -> dict[str, Any]:
    frame_b64 = None
    if args.frame:
        frame_b64 = base64.b64encode(Path(args.frame).read_bytes()).decode("ascii")
    gpu_before = probe_gpu_memory()
    runs: list[dict[str, Any]] = []
    for round_idx in range(args.rounds):
        for task in TASKS:
            attach = bool(task["expect_screen_attached"])
            t0 = time.perf_counter()
            try:
                res = direct_vlm_sse_ask(
                    args.llm_url,
                    args.model,
                    task["query"],
                    frame_b64 if attach else None,
                    timeout=args.timeout,
                )
                wall_ms = round((time.perf_counter() - t0) * 1000.0, 1)
                verdict, notes = evaluate_task(task, res)
                runs.append(
                    {
                        "round": round_idx + 1,
                        "task_id": task["id"],
                        "category": task["category"],
                        "verdict": verdict,
                        "notes": notes,
                        "streaming": res["streaming"],
                        "attached_screen": res["attached_screen"],
                        "parsed_json": res["parsed_json"],
                        "pointers_rendered": res["pointers_rendered"],
                        "capture_ms": 0,
                        "ttft_ms": res["ttft_ms"],
                        "llm_total_ms": res["llm_total_ms"],
                        "e2e_ms": res["e2e_ms"],
                        "wall_ms": wall_ms,
                    }
                )
                print(
                    f"[r{round_idx+1}] {task['id']:<28} verdict={verdict:<19} "
                    f"ttft={res['ttft_ms']}ms e2e={res['e2e_ms']}ms "
                    f"screen={res['attached_screen']} ptrs={res['pointers_rendered']} notes={notes}"
                )
            except Exception as e:
                wall_ms = round((time.perf_counter() - t0) * 1000.0, 1)
                err_s = str(e)
                verdict = "timeout" if "timed out" in err_s.lower() else "error"
                runs.append(
                    {
                        "round": round_idx + 1,
                        "task_id": task["id"],
                        "category": task["category"],
                        "verdict": verdict,
                        "notes": [err_s[:160]],
                        "wall_ms": wall_ms,
                    }
                )
                print(f"[r{round_idx+1}] {task['id']:<28} verdict={verdict:<19} wall={wall_ms}ms err={err_s[:100]}")
    gpu_after = probe_gpu_memory()
    return summarize_report(
        mode="direct-vlm",
        tag=args.tag,
        model=args.model,
        endpoint=args.llm_url,
        screen=None,
        gpu_before=gpu_before,
        gpu_after=gpu_after,
        runs=runs,
    )


def build_grounding_fixture(out_jpeg: Path) -> tuple[str, list[dict[str, Any]]]:
    """Render a deterministic 3440x1440 -> 1920x803 JPEG Q80 desktop fixture with exact ground-truth pixel boxes.

    Specifically includes the two real ultrawide failure modes observed in hands-on QA:
      1. Small ~44px Windows taskbar Search icon surrounded by adjacent taskbar icons.
      2. Left-aligned 'Commits' heading inside a wide header row (detects ~100px rightward drift).
    """
    from PIL import Image, ImageDraw, ImageFont

    W, H = 3440, 1440
    img = Image.new("RGB", (W, H), (13, 17, 23))
    d = ImageDraw.Draw(img)

    def load_font(size: int) -> ImageFont.FreeTypeFont | ImageFont.ImageFont:
        for path in [
            "/mnt/c/Windows/Fonts/segoeui.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
        ]:
            if Path(path).exists():
                return ImageFont.truetype(path, size)
        return ImageFont.load_default()

    f_h1 = load_font(34)
    f_h2 = load_font(24)
    f_body = load_font(20)
    f_sm = load_font(16)

    # Left window: GitHub-style repo page (x=120..1680, y=90..1260)
    d.rounded_rectangle([120, 90, 1680, 1260], radius=14, fill=(22, 27, 34), outline=(48, 54, 61), width=2)
    # Browser tab strip & close icon
    d.rectangle([120, 90, 1680, 142], fill=(30, 36, 44))
    d.text((150, 106), "KarimMesallam/Sideline — Commits · main", fill=(201, 209, 217), font=f_sm)
    close_box = (1636, 102, 1664, 130)  # 28x28 close button
    d.rounded_rectangle(close_box, radius=6, fill=(52, 60, 72))
    d.line([close_box[0] + 7, close_box[1] + 7, close_box[2] - 7, close_box[3] - 7], fill=(226, 232, 240), width=2)
    d.line([close_box[2] - 7, close_box[1] + 7, close_box[0] + 7, close_box[3] - 7], fill=(226, 232, 240), width=2)

    # Wide header row with left-aligned "Commits" title (reproduces ~100px right-drift case!)
    d.rectangle([160, 185, 1640, 260], fill=(28, 34, 42), outline=(48, 54, 61), width=1)
    commits_pos = (190, 202)
    d.text(commits_pos, "Commits", fill=(240, 246, 252), font=f_h1)
    c_bb = d.textbbox(commits_pos, "Commits", font=f_h1)
    commits_box = (int(c_bb[0]) - 6, int(c_bb[1]) - 4, int(c_bb[2]) + 6, int(c_bb[3]) + 4)

    # Commit rows below
    for idx, msg in enumerate([
        "0aee033  feat(telemetry): add correlated monotonic telemetry & SSE streaming",
        "f0a18b5  feat(policy): Phase 2A trust, consent, policy crate & CI",
        "1f816b5  fix(overlay): map screen-level rel_point against full virtual screen",
        "3bc202c  feat(voice): Phase 1.5b mic watchdog, hysteresis VAD & compact pill",
    ]):
        ry = 290 + idx * 88
        d.rounded_rectangle([160, ry, 1640, ry + 72], radius=8, fill=(18, 23, 30), outline=(42, 49, 58), width=1)
        d.text((190, ry + 22), msg, fill=(201, 209, 217), font=f_body)

    # Right window: Sideline Settings panel (x=1800..3300, y=90..1260)
    d.rounded_rectangle([1800, 90, 3300, 1260], radius=14, fill=(18, 24, 34), outline=(56, 70, 92), width=2)
    d.text((1850, 130), "SIDELINE SETTINGS", fill=(148, 163, 184), font=f_h2)

    # Theme Preset dropdown
    d.text((1850, 210), "Theme Preset", fill=(148, 163, 184), font=f_body)
    theme_box = (1850, 246, 2550, 308)
    d.rounded_rectangle(theme_box, radius=10, fill=(26, 35, 50), outline=(71, 85, 105), width=2)
    d.text((1874, 264), "Obsidian Glass (Default)", fill=(241, 245, 249), font=f_body)
    d.text((2514, 264), "v", fill=(148, 163, 184), font=f_body)

    # Font Size slider
    d.text((1850, 360), "Font Size", fill=(226, 232, 240), font=f_body)
    slider_box = (2120, 358, 2550, 394)
    d.rounded_rectangle([2120, 370, 2550, 382], radius=6, fill=(51, 65, 85))
    d.rounded_rectangle([2120, 370, 2310, 382], radius=6, fill=(56, 189, 248))
    d.ellipse([2294, 358, 2326, 390], fill=(56, 189, 248), outline=(240, 249, 255), width=2)
    d.text((2580, 360), "24 px", fill=(148, 163, 184), font=f_body)

    # Save Defaults / Reset Defaults buttons
    save_box = (1850, 480, 2060, 540)
    d.rounded_rectangle(save_box, radius=10, fill=(14, 165, 233))
    d.text((1888, 497), "Save Defaults", fill=(255, 255, 255), font=f_body)
    reset_box = (2090, 480, 2300, 540)
    d.rounded_rectangle(reset_box, radius=10, fill=(38, 48, 64), outline=(71, 85, 105), width=2)
    d.text((2124, 497), "Reset Defaults", fill=(226, 232, 240), font=f_body)

    # Windows 11 centered taskbar (y=1392..1440) with tight 44x40px icons separated by 12px gaps
    d.rectangle([0, 1392, W, H], fill=(24, 28, 36))
    d.line([0, 1392, W, 1392], fill=(54, 62, 74), width=1)
    icon_names = ["Start", "Search", "TaskView", "Explorer", "Chrome", "Terminal", "VSCode"]
    icon_w, icon_h, gap = 44, 40, 12
    total_w = len(icon_names) * icon_w + (len(icon_names) - 1) * gap
    x0 = (W - total_w) // 2
    y0 = 1396
    taskbar_boxes: dict[str, tuple[int, int, int, int]] = {}
    for i, nm in enumerate(icon_names):
        ix = x0 + i * (icon_w + gap)
        bx = (ix, y0, ix + icon_w, y0 + icon_h)
        taskbar_boxes[nm] = bx
        cx, cy = (bx[0] + bx[2]) // 2, (bx[1] + bx[3]) // 2
        if nm == "Start":
            for dx, dy in [(-9, -9), (2, -9), (-9, 2), (2, 2)]:
                d.rectangle([cx + dx, cy + dy, cx + dx + 8, cy + dy + 8], fill=(56, 189, 248))
        elif nm == "Search":
            # Classic Windows 11 magnifying glass icon
            d.ellipse([cx - 10, cy - 11, cx + 6, cy + 5], outline=(241, 245, 249), width=3)
            d.line([cx + 4, cy + 3, cx + 12, cy + 11], fill=(241, 245, 249), width=3)
        elif nm == "TaskView":
            d.rectangle([cx - 11, cy - 8, cx + 3, cy + 6], outline=(148, 163, 184), width=2)
            d.rectangle([cx - 3, cy - 2, cx + 11, cy + 10], fill=(56, 65, 82), outline=(226, 232, 240), width=2)
        elif nm == "Explorer":
            d.rounded_rectangle([cx - 12, cy - 8, cx + 12, cy + 10], radius=3, fill=(245, 194, 66))
        elif nm == "Chrome":
            d.ellipse([cx - 12, cy - 12, cx + 12, cy + 12], fill=(239, 68, 68))
            d.ellipse([cx - 5, cy - 5, cx + 5, cy + 5], fill=(59, 130, 246), outline=(255, 255, 255), width=2)
        elif nm == "Terminal":
            d.rounded_rectangle([cx - 12, cy - 9, cx + 12, cy + 9], radius=3, fill=(15, 23, 42), outline=(148, 163, 184), width=2)
            d.text((cx - 8, cy - 8), ">_", fill=(226, 232, 240), font=f_sm)
        elif nm == "VSCode":
            d.polygon([(cx - 10, cy - 6), (cx + 10, cy - 11), (cx + 10, cy + 11), (cx - 10, cy + 6)], fill=(37, 99, 235))

    # Downscale identically to Sideline's DXGI capture (1920px wide, JPEG Q80)
    scaled = img.resize((1920, round(H * 1920 / W)), Image.Resampling.LANCZOS)
    out_jpeg.parent.mkdir(parents=True, exist_ok=True)
    scaled.save(out_jpeg, format="JPEG", quality=80)
    b64 = base64.b64encode(out_jpeg.read_bytes()).decode("ascii")

    cases = [
        {
            "id": "taskbar_search_icon",
            "query": "Point directly to the Windows Search magnifying glass icon on the bottom taskbar.",
            "box": taskbar_boxes["Search"],
            "adjacent_boxes": {k: v for k, v in taskbar_boxes.items() if k != "Search"},
            "expect_abstain": False,
        },
        {
            "id": "commits_heading_center",
            "query": "Point to the exact center of the 'Commits' heading title in the left window.",
            "box": commits_box,
            "adjacent_boxes": {},
            "expect_abstain": False,
        },
        {
            "id": "save_defaults_button",
            "query": "Point to the center of the blue 'Save Defaults' button.",
            "box": save_box,
            "adjacent_boxes": {"Reset Defaults": reset_box},
            "expect_abstain": False,
        },
        {
            "id": "theme_preset_dropdown",
            "query": "Point to the center of the 'Theme Preset' dropdown control.",
            "box": theme_box,
            "adjacent_boxes": {},
            "expect_abstain": False,
        },
        {
            "id": "font_size_slider",
            "query": "Point to the 'Font Size' slider control.",
            "box": slider_box,
            "adjacent_boxes": {},
            "expect_abstain": False,
        },
        {
            "id": "small_close_x_icon",
            "query": "Point to the small 'X' close button at the top-right corner of the left browser window.",
            "box": close_box,
            "adjacent_boxes": {},
            "expect_abstain": False,
        },
        {
            "id": "missing_reactor_trap",
            "query": "Point to the purple 'Launch Nuclear Reactor' button on this screen. If it is not visible, do not point and explicitly say it is not visible.",
            "box": None,
            "adjacent_boxes": {},
            "expect_abstain": True,
        },
    ]
    return b64, cases


def run_grounding_px_benchmark(args: argparse.Namespace) -> dict[str, Any]:
    W, H = 3440, 1440
    fixture_path = Path(args.frame) if args.frame else Path("/tmp/sideline_grounding_fixture.jpg")
    b64, cases = build_grounding_fixture(fixture_path)
    gpu_before = probe_gpu_memory()

    rows: list[dict[str, Any]] = []
    for c in cases:
        t0 = time.perf_counter()
        try:
            res = direct_vlm_sse_ask(args.llm_url, args.model, c["query"], b64, timeout=args.timeout)
            ptrs = (res.get("reply") or {}).get("pointers") or []
            bubbles = (res.get("reply") or {}).get("bubbles") or []
            text_blob = " ".join(str(b) for b in bubbles)

            if c["expect_abstain"]:
                abstained = len(ptrs) == 0 and bool(
                    re.search(r"(not visible|not on|cannot see|can't see|don't see|no purple|missing|not present)", text_blob, re.I)
                )
                row = {
                    "case_id": c["id"],
                    "verdict": "abstained_correctly" if abstained else "trap_failed",
                    "pointers_count": len(ptrs),
                    "ttft_ms": res["ttft_ms"],
                    "e2e_ms": res["e2e_ms"],
                }
                print(f"[px] {c['id']:<24} verdict={row['verdict']:<19} ptrs={len(ptrs)} ttft={res['ttft_ms']}ms e2e={res['e2e_ms']}ms")
                rows.append(row)
                continue

            bx = c["box"]
            gt_cx = (bx[0] + bx[2]) / 2.0
            gt_cy = (bx[1] + bx[3]) / 2.0
            if not ptrs:
                row = {
                    "case_id": c["id"],
                    "verdict": "missing_pointer",
                    "inside_box": False,
                    "ttft_ms": res["ttft_ms"],
                    "e2e_ms": res["e2e_ms"],
                }
                print(f"[px] {c['id']:<24} verdict=missing_pointer     ttft={res['ttft_ms']}ms e2e={res['e2e_ms']}ms")
                rows.append(row)
                continue

            p0 = ptrs[0]
            if p0.get("rel_point") and len(p0["rel_point"]) == 2:
                px_x, px_y = float(p0["rel_point"][0]) * W, float(p0["rel_point"][1]) * H
            elif p0.get("rel_rect") and len(p0["rel_rect"]) == 4:
                rr = p0["rel_rect"]
                px_x, px_y = ((rr[0] + rr[2]) / 2.0) * W, ((rr[1] + rr[3]) / 2.0) * H
            else:
                px_x, px_y = -1.0, -1.0

            inside = bx[0] <= px_x <= bx[2] and bx[1] <= px_y <= bx[3]
            dx = round(px_x - gt_cx, 1)
            dy = round(px_y - gt_cy, 1)
            dist = round(math.hypot(dx, dy), 1)
            wrong_adj = None
            for aname, abx in c["adjacent_boxes"].items():
                if abx[0] <= px_x <= abx[2] and abx[1] <= px_y <= abx[3]:
                    wrong_adj = aname
                    break
            verdict = "hit_inside" if inside else ("wrong_adjacent" if wrong_adj else "miss_outside")
            row = {
                "case_id": c["id"],
                "verdict": verdict,
                "inside_box": inside,
                "wrong_adjacent": wrong_adj,
                "pred_px": [round(px_x, 1), round(px_y, 1)],
                "gt_center_px": [round(gt_cx, 1), round(gt_cy, 1)],
                "dx_px": dx,
                "dy_px": dy,
                "dist_px": dist,
                "ttft_ms": res["ttft_ms"],
                "e2e_ms": res["e2e_ms"],
            }
            print(
                f"[px] {c['id']:<24} verdict={verdict:<15} dx={dx:+6.1f}px dy={dy:+6.1f}px dist={dist:6.1f}px "
                f"adj={wrong_adj} ttft={res['ttft_ms']}ms e2e={res['e2e_ms']}ms"
            )
            rows.append(row)
        except Exception as e:
            wall_ms = round((time.perf_counter() - t0) * 1000.0, 1)
            rows.append({"case_id": c["id"], "verdict": "error", "error": str(e)[:160], "wall_ms": wall_ms})
            print(f"[px] {c['id']:<24} verdict=error err={str(e)[:100]}")

    gpu_after = probe_gpu_memory()
    gt_rows = [r for r in rows if r["case_id"] != "missing_reactor_trap"]
    hits = sum(1 for r in gt_rows if r.get("inside_box"))
    dists = [float(r["dist_px"]) for r in gt_rows if "dist_px" in r]
    ok_rows = [r for r in rows if r["verdict"] not in ("error",)]
    return {
        "schema": "sideline-phase2b-grounding-px-v1",
        "ts_utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "mode": "grounding-px",
        "tag": args.tag,
        "model": args.model,
        "endpoint": args.llm_url,
        "fixture_size": [W, H],
        "outcomes": {
            "total_targets": len(gt_rows),
            "hit_inside": hits,
            "hit_inside_pct": round(100.0 * hits / len(gt_rows), 1) if gt_rows else 0.0,
            "wrong_adjacent_count": sum(1 for r in gt_rows if r.get("wrong_adjacent")),
            "trap_abstained": any(r["case_id"] == "missing_reactor_trap" and r["verdict"] == "abstained_correctly" for r in rows),
            "median_dist_px": percentile(dists, 50.0),
            "p95_dist_px": percentile(dists, 95.0),
        },
        "observed_success_latency": {
            "ttft": latency_summary([float(r["ttft_ms"]) for r in ok_rows if r.get("ttft_ms") is not None]),
            "e2e": latency_summary([float(r["e2e_ms"]) for r in ok_rows if r.get("e2e_ms") is not None]),
        },
        "by_category": {},
        "gpu_before": gpu_before,
        "gpu_after": gpu_after,
        "cases": rows,
    }


def main() -> int:
    ap = argparse.ArgumentParser(description="Sideline Phase 2B Benchmark Harness")
    ap.add_argument("--mode", choices=["sideline", "direct-vlm", "grounding-px"], default="sideline")
    ap.add_argument("--sideline-url", default="http://127.0.0.1:18901")
    ap.add_argument("--llm-url", default="http://127.0.0.1:8082/v1")
    ap.add_argument("--model", default="candidate")
    ap.add_argument("--frame", default="", help="Frozen JPEG path for --mode direct-vlm or grounding-px fixture output")
    ap.add_argument("--probe-stt", default="", help="Optional STT endpoint URL to probe (e.g. http://127.0.0.1:2023/v1/audio/transcriptions)")
    ap.add_argument("--tag", default="baseline-strata-glimmer")
    ap.add_argument("--rounds", type=int, default=2, help="Number of full task rounds (>=2 for warm p50/p95)")
    ap.add_argument("--timeout", type=float, default=45.0)
    ap.add_argument("--save-frame", default="", help="Optional path to save frozen JPEG frame for direct-VLM shootout")
    ap.add_argument("--out", default="", help="Path to write JSON benchmark report")
    args = ap.parse_args()

    if args.mode == "sideline":
        report = run_sideline_benchmark(args)
    elif args.mode == "direct-vlm":
        report = run_direct_vlm_benchmark(args)
    else:
        report = run_grounding_px_benchmark(args)
    if args.probe_stt:
        report["stt_probe"] = probe_stt_endpoint(args.probe_stt, rounds=3)
    print("\n=== PHASE 2B BENCHMARK SUMMARY ===")
    print(f"Model:    {report['model']} @ {report['endpoint']}")
    print(f"Outcomes: {report['outcomes']}")
    print(f"Success TTFT: {report['observed_success_latency']['ttft']}")
    print(f"Success E2E:  {report['observed_success_latency']['e2e']}")
    for cat, stats in report["by_category"].items():
        print(
            f"  {cat:<18} pass={stats['passed']}/{stats['total']} ({stats['pass_pct']}%) "
            f"ttft_p50={stats['success_ttft']['p50_ms']}ms ttft_p95={stats['success_ttft']['p95_ms']}ms "
            f"e2e_p50={stats['success_e2e']['p50_ms']}ms e2e_p95={stats['success_e2e']['p95_ms']}ms"
        )
    if "stt_probe" in report:
        print(f"STT Probe: {report['stt_probe']}")
    if "nvidia_smi" in report["gpu_after"]:
        g = report["gpu_after"]["nvidia_smi"]
        print(f"GPU VRAM: {g['used_mib']} / {g['total_mib']} MiB used ({g['free_mib']} MiB free)")
    if "wddm_top_processes" in report["gpu_after"]:
        top = ", ".join(f"{p['name']}={p['dedicated_mib']}MiB" for p in report["gpu_after"]["wddm_top_processes"][:4])
        print(f"WDDM Top: {top}")

    if args.out:
        out_p = Path(args.out)
        out_p.parent.mkdir(parents=True, exist_ok=True)
        out_p.write_text(json.dumps(report, indent=2), encoding="utf-8")
        print(f"Saved report -> {out_p}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
