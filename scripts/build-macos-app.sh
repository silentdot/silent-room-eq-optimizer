#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
BIN_NAME="silent-room-eq-optimizer"
APP_NAME="Silent Room EQ.app"
APP_DIR="${REPO_ROOT}/target/${APP_NAME}"
CONTENTS_DIR="${APP_DIR}/Contents"
MACOS_DIR="${CONTENTS_DIR}/MacOS"
RESOURCES_DIR="${CONTENTS_DIR}/Resources"
BIN_SRC="${REPO_ROOT}/${BIN_NAME}"

# Build the native Core Audio Process Tap engine archive first.
"${REPO_ROOT}/scripts/build-macos-tap.sh"

echo "Building release binary..."
(cd "${REPO_ROOT}" && blood build --release --opt 3 -o "${BIN_NAME}")

rm -rf "${APP_DIR}"
mkdir -p "${MACOS_DIR}" "${RESOURCES_DIR}"
cp "${BIN_SRC}" "${MACOS_DIR}/${BIN_NAME}"
chmod +x "${MACOS_DIR}/${BIN_NAME}"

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
  <string>0.2.0</string>
  <key>CFBundleVersion</key>
  <string>1</string>
  <key>LSMinimumSystemVersion</key>
  <string>14.2</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSMicrophoneUsageDescription</key>
  <string>Silent Room EQ needs microphone access to measure room acoustics (e.g., with a miniDSP UMIK-1).</string>
  <key>NSAudioCaptureUsageDescription</key>
  <string>Silent Room EQ uses Core Audio Process Tap to capture and apply room EQ to system audio.</string>
</dict>
</plist>
PLIST

codesign --force --deep --sign - "${APP_DIR}"
echo "Built macOS app bundle: ${APP_DIR}"
echo "Launch with: open \"${APP_DIR}\""
