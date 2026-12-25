#!/usr/bin/env python3
"""Automated upstream LICENSE allowlist checker for Sideline CI.

Inspects every direct and transitive package in `cargo metadata --format-version 1`
and fails non-zero if any dependency cannot be satisfied solely by permissive OSS
licenses (blocks GPL, AGPL, LGPL-only, CC-BY-NC, proprietary, or missing licenses).
"""
from __future__ import annotations

import json
import re
import subprocess
import sys

ALLOWED = {
    "MIT",
    "Apache-2.0",
    "Apache-2.0 WITH LLVM-exception",
    "BSD-2-Clause",
    "BSD-3-Clause",
    "0BSD",
    "ISC",
    "Zlib",
    "Unlicense",
    "CC0-1.0",
    "Unicode-3.0",
    "Unicode-DFS-2016",
    "CDLA-Permissive-2.0",
    "BSL-1.0",
    "IJG",
}

DISALLOWED_TOKENS = ("GPL", "AGPL", "SSPL", "NC-", "-NC", "NONCOMMERCIAL", "PROPRIETARY")


def expr_is_permissive(raw: str) -> bool:
    if not raw or not raw.strip():
        return False
    # Normalize legacy `/` separators to SPDX ` OR `
    norm = re.sub(r"\s*/\s*", " OR ", raw.strip())
    # Split top-level AND clauses (each clause must be satisfied by at least one allowed OR option)
    and_parts = re.split(r"\s+AND\s+", norm)
    for part in and_parts:
        clean_part = part.strip().lstrip("(").rstrip(")")
        or_opts = [opt.strip().lstrip("(").rstrip(")") for opt in re.split(r"\s+OR\s+", clean_part)]
        if not any(opt in ALLOWED for opt in or_opts):
            return False
    return True


def main() -> int:
    proc = subprocess.run(
        ["cargo", "metadata", "--format-version", "1"],
        check=True,
        capture_output=True,
        text=True,
    )
    meta = json.loads(proc.stdout)
    violations: list[str] = []
    checked = 0
    for pkg in meta.get("packages", []):
        checked += 1
        name = f"{pkg['name']}@{pkg['version']}"
        lic = (pkg.get("license") or "").strip()
        if not expr_is_permissive(lic):
            violations.append(f"  - {name}: license={lic!r}")

    if violations:
        print("LICENSE AUDIT FAILED — disallowed or unverified crate licenses:", file=sys.stderr)
        for v in violations:
            print(v, file=sys.stderr)
        return 1

    print(f"LICENSE AUDIT PASSED: {checked} packages verified against permissive SPDX allowlist.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
