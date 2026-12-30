#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN_NAME="silent-room-eq-optimizer"
APP_NAME="Silent Room EQ.app"
APP_DIR="${REPO_ROOT}/target/${APP_NAME}"
CONTENTS_DIR="${APP_DIR}/Contents"
MACOS_DIR="${CONTENTS_DIR}/MacOS"
RESOURCES_DIR="${CONTENTS_DIR}/Resources"
BIN_SRC="${REPO_ROOT}/target/release/${BIN_NAME}"

# Build & install native SilentRoomEQ.component AU for instant zero-dropout A/B in SoundSource
"${REPO_ROOT}/scripts/build-macos-au.sh"

if [[ ! -f "${BIN_SRC}" || "${1:-}" == "--rebuild" ]]; then
  echo "Building release binary..."
  cargo build --release --manifest-path "${REPO_ROOT}/Cargo.toml"
fi

rm -rf "${APP_DIR}"
mkdir -p "${MACOS_DIR}" "${RESOURCES_DIR}"
cp "${BIN_SRC}" "${MACOS_DIR}/${BIN_NAME}"
chmod +x "${MACOS_DIR}/${BIN_NAME}"

# Bundle the Audio Unit inside Resources so the app can auto-install/update it on launch
cp -R "${REPO_ROOT}/target/au/SilentRoomEQ.component" "${RESOURCES_DIR}/SilentRoomEQ.component"

cat > "${CONTENTS_DIR}/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleName</key>
  <string>Silent Room EQ</string>
  <key>CFBundleDisplayName</key>
  <string>Silent Room EQ</string>
  <key>CFBundleIdentifier</key>
  <string>com.silentdot.silent-room-eq-optimizer</string>
  <key>CFBundleExecutable</key>
  <string>silent-room-eq-optimizer</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>0.1.0</string>
  <key>CFBundleVersion</key>
  <string>1</string>
  <key>LSMinimumSystemVersion</key>
  <string>13.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSMicrophoneUsageDescription</key>
  <string>Silent Room EQ needs microphone access to measure room acoustics (e.g., with a miniDSP UMIK-1).</string>
</dict>
</plist>
PLIST

codesign --force --deep --sign - "${APP_DIR}"
echo "Built macOS app bundle: ${APP_DIR}"
echo "Launch with: open \"${APP_DIR}\""
