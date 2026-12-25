#!/usr/bin/env python3
"""Packages the Sideline v0.2 Windows Beta Tier-1 portable archive and enforces release gates:
  1. Dynamic UCRT linking gate (fails if +crt-static or UPX detected).
  2. Complete Tier-1 bundle: sideline.exe + onnxruntime.dll + Silero VAD + Smart Turn v3.2 + LICENSE + README.
  3. SHA256SUMS.txt + models-manifest.json with exact byte sizes & SHA-256 checksums.
  4. Tier-1 compressed size gate against the 27.0 MB v0.2 Beta packaging budget.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_DEPLOY_DIR = Path(os.environ.get("SIDELINE_DEPLOY_DIR", "/mnt/c/Users/user/AppData/Local/sideline"))
BIN_SRC = ROOT / "target/x86_64-pc-windows-msvc/release/sideline.exe"
DIST_DIR = ROOT / "dist"
VERSION = "0.2.0-beta.1"


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def check_pe_hygiene(exe_path: Path) -> dict[str, object]:
    raw = exe_path.read_bytes()
    has_upx = b"UPX0" in raw or b"UPX1" in raw or b"UPX!" in raw
    uses_dynamic_ucrt = b"api-ms-win-crt-" in raw or b"VCRUNTIME140.dll" in raw or b"ucrtbase.dll" in raw
    return {
        "exe_bytes": len(raw),
        "upx_detected": has_upx,
        "dynamic_ucrt_detected": uses_dynamic_ucrt,
    }


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--deploy-dir", type=Path, default=DEFAULT_DEPLOY_DIR)
    ap.add_argument("--allow-missing-onnx", action="store_true")
    args = ap.parse_args()

    if not BIN_SRC.is_file():
        print(f"ERROR: Windows release binary not found at {BIN_SRC}", file=sys.stderr)
        return 1

    hygiene = check_pe_hygiene(BIN_SRC)
    if hygiene["upx_detected"]:
        print("ERROR: UPX packer signature detected!", file=sys.stderr)
        return 2
    if not hygiene["dynamic_ucrt_detected"]:
        print("ERROR: Dynamic UCRT linkage not detected (static CRT violates Defender/EDR hygiene gate)!", file=sys.stderr)
        return 2

    assets: list[tuple[str, Path, str]] = [
        ("sideline.exe", BIN_SRC, "MIT"),
        ("LICENSE", ROOT / "LICENSE", "MIT"),
        ("README.md", ROOT / "README.md", "MIT"),
    ]
    deploy_dir: Path = args.deploy_dir
    required_onnx = [
        ("onnxruntime.dll", deploy_dir / "onnxruntime.dll", "MIT"),
        ("models/silero_vad.onnx", deploy_dir / "models" / "silero_vad.onnx", "MIT"),
        ("models/smart-turn-v3.2-cpu.onnx", deploy_dir / "models" / "smart-turn-v3.2-cpu.onnx", "BSD-2-Clause"),
    ]
    missing: list[str] = []
    for rel, src, lic in required_onnx:
        if src.is_file():
            assets.append((rel, src, lic))
        else:
            missing.append(str(src))

    if missing and not args.allow_missing_onnx:
        print(f"ERROR: Missing required Tier-1 ONNX assets: {', '.join(missing)}", file=sys.stderr)
        return 4

    DIST_DIR.mkdir(parents=True, exist_ok=True)
    zip_path = DIST_DIR / f"sideline-{VERSION}-win-x64-portable.zip"
    manifest_entries = []
    sha_lines = []

    with zipfile.ZipFile(zip_path, "w", compression=zipfile.ZIP_DEFLATED, compresslevel=9) as zf:
        for rel, src, lic in assets:
            digest = sha256_file(src)
            sz = src.stat().st_size
            zf.write(src, arcname=rel)
            sha_lines.append(f"{digest}  {rel}")
            manifest_entries.append({
                "path": rel,
                "bytes": sz,
                "sha256": digest,
                "license": lic,
            })

        manifest = {
            "product": "Sideline",
            "version": VERSION,
            "sku": "portable-uiAccess-false",
            "pe_hygiene": hygiene,
            "files": manifest_entries,
            "signing_note": "Unsigned developer beta archive; public release signs all PE/DLLs via SignPath Foundation / OV cert.",
        }
        zf.writestr("models-manifest.json", (json.dumps(manifest, indent=2) + "\n").encode("utf-8"))
        zf.writestr("SHA256SUMS.txt", ("\n".join(sha_lines) + "\n").encode("utf-8"))

    zip_bytes = zip_path.stat().st_size
    zip_sha = sha256_file(zip_path)
    report = {
        "ok": True,
        "archive": str(zip_path),
        "compressed_mb": round(zip_bytes / (1024 * 1024), 2),
        "budget_mb": 27.0,
        "within_budget": zip_bytes <= int(27.0 * 1024 * 1024),
        "archive_sha256": zip_sha,
        "pe_hygiene": hygiene,
        "file_count": len(assets) + 2,
    }
    print(json.dumps(report, indent=2))
    return 0 if report["within_budget"] else 3


if __name__ == "__main__":
    raise SystemExit(main())
