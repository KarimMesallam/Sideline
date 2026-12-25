#!/usr/bin/env python3
"""Isolated RTX 4090 Phase 2B Candidate Model Shootout Runner (port :8082).

Runs each downloaded Apache-2.0 GGUF candidate from E:\\Models\\sideline-eval one at a time
under `/home/karim/local-llm/bin/llama-server` with GPU mmproj offload (`-ngl 99 -fa on
-ctk q8_0 -ctv q8_0 -c 8192`), evaluating BOTH:
  1. Visual Q&A + Non-Visual + Abstention (`--mode direct-vlm`, 2 rounds) on the frozen desktop frame,
  2. Exact 3440x1440 pixel-error grounding (`--mode grounding-px`) on the taskbar + heading fixture.

Safely pauses `strata-server.service` inside a `try ... finally` block ONLY when `--pause-strata`
is passed explicitly, and guarantees `strata-server.service` is restarted on exit.
"""
from __future__ import annotations

import argparse
import json
import subprocess
import sys
import time
import urllib.request
from pathlib import Path
from typing import Any


LLAMA_SERVER = Path("/home/karim/local-llm/bin/llama-server")
MODELS_DIR = Path("/mnt/e/Models/sideline-eval")
BENCH_SCRIPT = Path("/home/karim/sideline/scripts/bench_phase2b.py")

CANDIDATES: list[dict[str, Any]] = [
    {
        "id": "qwen3-vl-4b",
        "label": "Qwen3-VL-4B-Instruct (Q4_K_M + mmproj-Q8_0)",
        "model": MODELS_DIR / "qwen3-vl-4b" / "Qwen3VL-4B-Instruct-Q4_K_M.gguf",
        "mmproj": MODELS_DIR / "qwen3-vl-4b" / "mmproj-Qwen3VL-4B-Instruct-Q8_0.gguf",
        "extra_args": [],
    },
    {
        "id": "gemma-4-e4b",
        "label": "Gemma-4-E4B-it (Q4_0 + mmproj-Q8_0, max_tok=1120)",
        "model": MODELS_DIR / "gemma-4-e4b" / "gemma-4-E4B-it-Q4_0.gguf",
        "mmproj": MODELS_DIR / "gemma-4-e4b" / "mmproj-gemma-4-E4B-it-Q8_0.gguf",
        "extra_args": ["--image-min-tokens", "280", "--image-max-tokens", "1120"],
    },
    {
        "id": "qwen3-vl-8b",
        "label": "Qwen3-VL-8B-Instruct (Q4_K_M + mmproj-F16)",
        "model": MODELS_DIR / "qwen3-vl-8b" / "Qwen3VL-8B-Instruct-Q4_K_M.gguf",
        "mmproj": MODELS_DIR / "qwen3-vl-8b" / "mmproj-Qwen3VL-8B-Instruct-F16.gguf",
        "extra_args": [],
    },
    {
        "id": "ui-venus-1.5-8b",
        "label": "UI-Venus-1.5-8B (Q4_K_M + mmproj-f16)",
        "model": MODELS_DIR / "ui-venus-1.5-8b" / "UI-Venus-1.5-8B.Q4_K_M.gguf",
        "mmproj": MODELS_DIR / "ui-venus-1.5-8b" / "UI-Venus-1.5-8B.mmproj-f16.gguf",
        "extra_args": [],
    },
]


def nvidia_used_mib() -> int:
    out = subprocess.check_output(
        ["nvidia-smi", "--query-gpu=memory.used", "--format=csv,noheader,nounits"],
        text=True,
        timeout=5,
        stdin=subprocess.DEVNULL,
    ).strip()
    return int(out.splitlines()[0].strip())


def wait_server_healthy(port: int, proc: subprocess.Popen, timeout_s: float = 90.0) -> bool:
    opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
    deadline = time.monotonic() + timeout_s
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            return False
        try:
            with opener.open(f"http://127.0.0.1:{port}/health", timeout=2) as r:
                j = json.loads(r.read().decode("utf-8"))
                if j.get("status") == "ok":
                    return True
        except Exception:
            pass
        time.sleep(0.5)
    return False


def run_candidate(cand: dict[str, Any], port: int, frozen_frame: Path, px_frame: Path, out_dir: Path) -> dict[str, Any]:
    cid = cand["id"]
    print(f"\n==================== {cand['label']} ====================", flush=True)
    for p in (cand["model"], cand["mmproj"]):
        if not p.exists() or p.stat().st_size < 50_000_000:
            raise FileNotFoundError(f"Missing or incomplete GGUF: {p}")

    vram_idle = nvidia_used_mib()
    log_path = out_dir / f"llama_{cid}.log"
    cmd = [
        str(LLAMA_SERVER),
        "--host", "127.0.0.1",
        "--port", str(port),
        "-m", str(cand["model"]),
        "--mmproj", str(cand["mmproj"]),
        "--mmproj-offload",
        "-ngl", "99",
        "-fa", "on",
        "-ctk", "q8_0",
        "-ctv", "q8_0",
        "-c", "8192",
        "--reasoning", "off",
        *cand["extra_args"],
    ]
    t_load = time.perf_counter()
    with log_path.open("w", encoding="utf-8") as lf:
        proc = subprocess.Popen(cmd, stdout=lf, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)
        try:
            if not wait_server_healthy(port, proc, timeout_s=90.0):
                tail = log_path.read_text(encoding="utf-8", errors="replace")[-1200:]
                raise RuntimeError(f"llama-server failed to start for {cid}:\n{tail}")
            load_s = round(time.perf_counter() - t_load, 2)
            time.sleep(1.0)
            vram_loaded = nvidia_used_mib()
            vram_delta = max(0, vram_loaded - vram_idle)
            print(f"[{cid}] READY in {load_s}s | VRAM: idle={vram_idle} MiB -> loaded={vram_loaded} MiB (delta=+{vram_delta} MiB)", flush=True)

            vlm_out = out_dir / f"phase2b_vlm_{cid}.json"
            px_out = out_dir / f"phase2b_px_{cid}.json"

            subprocess.run(
                [
                    sys.executable,
                    str(BENCH_SCRIPT),
                    "--mode", "direct-vlm",
                    "--llm-url", f"http://127.0.0.1:{port}/v1",
                    "--model", cid,
                    "--frame", str(frozen_frame),
                    "--rounds", "2",
                    "--tag", f"shootout-{cid}",
                    "--out", str(vlm_out),
                ],
                check=True,
                stdin=subprocess.DEVNULL,
            )
            subprocess.run(
                [
                    sys.executable,
                    str(BENCH_SCRIPT),
                    "--mode", "grounding-px",
                    "--llm-url", f"http://127.0.0.1:{port}/v1",
                    "--model", cid,
                    "--frame", str(px_frame),
                    "--tag", f"shootout-px-{cid}",
                    "--out", str(px_out),
                ],
                check=True,
                stdin=subprocess.DEVNULL,
            )
            return {
                "id": cid,
                "label": cand["label"],
                "load_s": load_s,
                "vram_idle_mib": vram_idle,
                "vram_loaded_mib": vram_loaded,
                "vram_delta_mib": vram_delta,
                "vlm": json.loads(vlm_out.read_text(encoding="utf-8")),
                "grounding_px": json.loads(px_out.read_text(encoding="utf-8")),
            }
        finally:
            proc.terminate()
            try:
                proc.wait(timeout=10)
            except subprocess.TimeoutExpired:
                proc.kill()
                proc.wait(timeout=5)
            time.sleep(2.0)


def main() -> int:
    ap = argparse.ArgumentParser(description="Run isolated RTX 4090 Phase 2B candidate shootout")
    ap.add_argument("--port", type=int, default=8082)
    ap.add_argument("--pause-strata", action="store_true", help="Pause strata-server.service during shootout")
    ap.add_argument("--keep-strata-stopped", action="store_true", help="Do not restart strata-server.service on exit (keep GPU free for winning stack)")
    ap.add_argument("--frozen-frame", required=True)
    ap.add_argument("--px-frame", required=True)
    ap.add_argument("--out-dir", required=True)
    ap.add_argument("--only", default="", help="Comma-separated subset of candidate IDs")
    args = ap.parse_args()

    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    only_set = {x.strip() for x in args.only.split(",") if x.strip()} if args.only else None
    selected = [c for c in CANDIDATES if not only_set or c["id"] in only_set]

    strata_was_active = False
    if args.pause_strata:
        st = subprocess.run(["systemctl", "--user", "is-active", "--quiet", "strata-server.service"])
        strata_was_active = st.returncode == 0
        if strata_was_active:
            print(">>> Pausing strata-server.service for clean isolated RTX 4090 shootout...", flush=True)
            subprocess.run(["systemctl", "--user", "stop", "strata-server.service"], check=True)
            time.sleep(3.0)
            print(f">>> Post-stop GPU VRAM used: {nvidia_used_mib()} MiB", flush=True)

    results: list[dict[str, Any]] = []
    try:
        for cand in selected:
            try:
                results.append(run_candidate(cand, args.port, Path(args.frozen_frame), Path(args.px_frame), out_dir))
            except Exception as e:
                print(f"ERROR on {cand['id']}: {e}", flush=True)
                results.append({"id": cand["id"], "label": cand["label"], "error": str(e)})
    finally:
        if strata_was_active and not args.keep_strata_stopped:
            print("\n>>> Restoring strata-server.service...", flush=True)
            subprocess.run(["systemctl", "--user", "start", "strata-server.service"], check=False)

    summary_path = out_dir / "phase2b_shootout_summary.json"
    summary_path.write_text(json.dumps(results, indent=2), encoding="utf-8")

    print("\n================ PHASE 2B RTX 4090 SHOOTOUT SUMMARY ================")
    print(f"{'Candidate':<20} {'VRAM Δ':>9} {'VLM Pass':>9} {'Vis TTFT p50':>13} {'Vis E2E p50':>12} {'Px Hit':>8} {'Med Px':>8} {'Adj Err':>8} {'Trap':>6}")
    for r in results:
        if "error" in r:
            print(f"{r['id']:<20} ERROR: {r['error'][:70]}")
            continue
        v = r["vlm"]
        px = r["grounding_px"]
        vqa = v.get("by_category", {}).get("visual_qa", {})
        ttft = vqa.get("success_ttft", {}).get("p50_ms")
        e2e = vqa.get("success_e2e", {}).get("p50_ms")
        po = px["outcomes"]
        print(
            f"{r['id']:<20} {r['vram_delta_mib']:>7}MiB "
            f"{v['outcomes']['pass_pct']:>8.1f}% "
            f"{(str(ttft)+'ms') if ttft is not None else '—':>13} "
            f"{(str(e2e)+'ms') if e2e is not None else '—':>12} "
            f"{po['hit_inside']}/{po['total_targets']:>5} "
            f"{(str(po['median_dist_px'])+'px') if po['median_dist_px'] is not None else '—':>8} "
            f"{po['wrong_adjacent_count']:>8} "
            f"{'OK' if po['trap_abstained'] else 'FAIL':>6}"
        )
    print(f"Saved combined summary -> {summary_path}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
