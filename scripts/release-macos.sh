#!/usr/bin/env bash
set -euo pipefail

TAG="${1:-v0.1.0}"
REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
APP_DIR="${REPO_ROOT}/target/Silent Room EQ.app"
ZIP_OUT="${REPO_ROOT}/target/Silent-Room-EQ-macos.zip"

"${REPO_ROOT}/scripts/build-macos-app.sh" --rebuild

rm -f "${ZIP_OUT}"
(cd "${REPO_ROOT}/target" && ditto -c -k --sequesterRsrc --keepParent "Silent Room EQ.app" "${ZIP_OUT}")
echo "Packaged macOS release archive: ${ZIP_OUT}"

gh release upload "${TAG}" "${ZIP_OUT}" --clobber
echo "Uploaded ${ZIP_OUT} to GitHub Release ${TAG}"
