#!/usr/bin/env bash
set -euo pipefail
LLD="/home/karim/.rustup/toolchains/stable-x86_64-unknown-linux-gnu/lib/rustlib/x86_64-unknown-linux-gnu/bin/rust-lld"
MSVC="/mnt/c/Program Files (x86)/Microsoft Visual Studio/2022/BuildTools/VC/Tools/MSVC/14.44.35207/lib/x64"
SDK="/mnt/c/Program Files (x86)/Windows Kits/10/Lib/10.0.26100.0"
exec "$LLD" -flavor link \
  "/libpath:${MSVC}" \
  "/libpath:${SDK}/um/x64" \
  "/libpath:${SDK}/ucrt/x64" \
  "$@"
