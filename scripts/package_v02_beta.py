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
import struct
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_DEPLOY_DIR = Path(os.environ.get("SIDELINE_DEPLOY_DIR", "/mnt/c/Users/user/AppData/Local/sideline"))
BIN_SRC = ROOT / "target/x86_64-pc-windows-msvc/release/sideline.exe"
DIST_DIR = ROOT / "dist"
VERSION = "0.2.0-beta.2"


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def parse_pe_headers(raw: bytes) -> tuple[list[str], list[str]]:
    """Parses real PE32/PE32+ section names and IMAGE_IMPORT_DESCRIPTOR DLL names."""
    if len(raw) < 64 or raw[:2] != b"MZ":
        return [], []
    pe_off = struct.unpack_from("<I", raw, 0x3C)[0]
    if pe_off + 24 > len(raw) or raw[pe_off : pe_off + 4] != b"PE\x00\x00":
        return [], []
    num_sections = struct.unpack_from("<H", raw, pe_off + 6)[0]
    opt_size = struct.unpack_from("<H", raw, pe_off + 20)[0]
    opt_off = pe_off + 24
    if opt_off + 2 > len(raw):
        return [], []
    magic = struct.unpack_from("<H", raw, opt_off)[0]
    imp_dir_off = opt_off + (120 if magic == 0x20B else 104)
    if imp_dir_off + 8 > len(raw):
        return [], []
    imp_rva, _imp_sz = struct.unpack_from("<II", raw, imp_dir_off)

    sec_off = opt_off + opt_size
    sec_names: list[str] = []
    sections: list[tuple[int, int, int]] = []
    for i in range(num_sections):
        s = sec_off + i * 40
        if s + 40 > len(raw):
            break
        sname = raw[s : s + 8].split(b"\x00", 1)[0].decode("ascii", errors="replace").upper()
        sec_names.append(sname)
        _vsize, vaddr, raw_sz, raw_ptr = struct.unpack_from("<IIII", raw, s + 8)
        sections.append((vaddr, raw_sz, raw_ptr))

    if imp_rva == 0:
        return sec_names, []

    def rva_to_off(rva: int) -> int | None:
        for vaddr, raw_sz, raw_ptr in sections:
            if vaddr <= rva < vaddr + raw_sz:
                off = raw_ptr + (rva - vaddr)
                return off if off < len(raw) else None
        return None

    desc_off = rva_to_off(imp_rva)
    if desc_off is None:
        return sec_names, []
    dlls: list[str] = []
    while desc_off + 20 <= len(raw):
        oft, _ts, _fc, name_rva, ft = struct.unpack_from("<IIIII", raw, desc_off)
        if oft == 0 and name_rva == 0 and ft == 0:
            break
        name_off = rva_to_off(name_rva)
        if name_off is not None:
            end = raw.find(b"\x00", name_off, min(len(raw), name_off + 256))
            if end > name_off:
                dlls.append(raw[name_off:end].decode("ascii", errors="replace").lower())
        desc_off += 20
    return sec_names, dlls


def check_pe_hygiene(exe_path: Path) -> dict[str, object]:
    raw = exe_path.read_bytes()
    sec_names, imported = parse_pe_headers(raw)
    has_upx = any(n.startswith("UPX") for n in sec_names)
    uses_dynamic_ucrt = any(
        d.startswith("api-ms-win-crt-") or d in ("ucrtbase.dll", "vcruntime140.dll", "vcruntime140_1.dll")
        for d in imported
    )
    return {
        "exe_bytes": len(raw),
        "upx_detected": has_upx,
        "dynamic_ucrt_detected": uses_dynamic_ucrt,
        "imported_dll_count": len(imported),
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
