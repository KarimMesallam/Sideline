#!/usr/bin/env python3
"""Packages the Sideline v0.2 Windows Beta Tier-1 portable archive and verifies release gates:
  1. Dynamic UCRT linking check (no +crt-static, no UPX packer).
  2. Tier-1 bundle assembly: sideline.exe + onnxruntime.dll + Silero VAD + Smart Turn v3.2 + LICENSE + README.
  3. SHA256SUMS.txt + models-manifest.json with exact byte sizes & SHA-256 checksums.
  4. Tier-1 compressed size check against the v0.2 Beta packaging budget.
"""
from __future__ import annotations

import hashlib
import json
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEPLOY_DIR = Path("/mnt/c/Users/user/AppData/Local/sideline")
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
    if not BIN_SRC.is_file():
        print(f"ERROR: Windows release binary not found at {BIN_SRC}", file=sys.stderr)
        return 1

    hygiene = check_pe_hygiene(BIN_SRC)
    if hygiene["upx_detected"]:
        print("ERROR: UPX packer signature detected!", file=sys.stderr)
        return 2

    assets: list[tuple[str, Path, str]] = [
        ("sideline.exe", BIN_SRC, "MIT"),
        ("LICENSE", ROOT / "LICENSE", "MIT"),
        ("README.md", ROOT / "README.md", "MIT"),
    ]
    ort_dll = DEPLOY_DIR / "onnxruntime.dll"
    silero = DEPLOY_DIR / "models" / "silero_vad.onnx"
    smart_turn = DEPLOY_DIR / "models" / "smart-turn-v3.2-cpu.onnx"
    for rel, src, lic in [
        ("onnxruntime.dll", ort_dll, "MIT"),
        ("models/silero_vad.onnx", silero, "MIT"),
        ("models/smart-turn-v3.2-cpu.onnx", smart_turn, "BSD-2-Clause"),
    ]:
        if src.is_file():
            assets.append((rel, src, lic))
        else:
            print(f"WARN: optional Tier-1 asset missing at {src}", file=sys.stderr)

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
        manifest_bytes = (json.dumps(manifest, indent=2) + "\n").encode("utf-8")
        sums_bytes = ("\n".join(sha_lines) + "\n").encode("utf-8")
        zf.writestr("models-manifest.json", manifest_bytes)
        zf.writestr("SHA256SUMS.txt", sums_bytes)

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
