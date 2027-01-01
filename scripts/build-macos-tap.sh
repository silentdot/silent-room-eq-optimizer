#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SRC_DIR="${REPO_ROOT}/macos/tap"
SRC="${SRC_DIR}/ProcessTapEngine.mm"
HDR="${SRC_DIR}/ProcessTapEngine.h"
OUT_DIR="${REPO_ROOT}/target/tap"
OUT_LIB="${OUT_DIR}/libprocesstap.a"
OBJ="${OUT_DIR}/ProcessTapEngine.o"

mkdir -p "${OUT_DIR}"

NEEDS_BUILD=0
if [[ "${1:-}" == "--rebuild" ]]; then
  NEEDS_BUILD=1
elif [[ ! -f "${OUT_LIB}" ]]; then
  NEEDS_BUILD=1
elif [[ "${SRC}" -nt "${OUT_LIB}" || "${HDR}" -nt "${OUT_LIB}" ]]; then
  NEEDS_BUILD=1
fi

if [[ "${NEEDS_BUILD}" -eq 0 ]]; then
  echo "Process Tap engine up to date: ${OUT_LIB}"
  exit 0
fi

echo "Building native Process Tap engine..."
xcrun clang++ -std=c++17 -O2 -fPIC -fobjc-arc -mmacosx-version-min=13.0 \
  -c "${SRC}" -o "${OBJ}"
xcrun ar rcs "${OUT_LIB}" "${OBJ}"
echo "Built ${OUT_LIB}"
