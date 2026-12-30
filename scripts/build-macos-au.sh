#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
AU_SRC="${REPO_ROOT}/macos/au/SilentRoomEQ.mm"
AU_NAME="SilentRoomEQ.component"
BUILD_AU_DIR="${REPO_ROOT}/target/au/${AU_NAME}"
INSTALL_DIR="${HOME}/Library/Audio/Plug-Ins/Components"

rm -rf "${BUILD_AU_DIR}"
mkdir -p "${BUILD_AU_DIR}/Contents/MacOS"

clang++ -std=c++17 -O3 -fPIC -bundle \
  -arch arm64 \
  -mmacosx-version-min=13.0 \
  -fvisibility=hidden \
  -framework AudioToolbox \
  -framework CoreFoundation \
  -o "${BUILD_AU_DIR}/Contents/MacOS/SilentRoomEQ" \
  "${AU_SRC}"

cat > "${BUILD_AU_DIR}/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>English</string>
  <key>CFBundleExecutable</key>
  <string>SilentRoomEQ</string>
  <key>CFBundleIdentifier</key>
  <string>com.silentdot.audiounit.SilentRoomEQ</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>Silent Room EQ</string>
  <key>CFBundlePackageType</key>
  <string>BNDL</string>
  <key>CFBundleShortVersionString</key>
  <string>1.0.0</string>
  <key>CFBundleVersion</key>
  <string>1</string>
  <key>AudioComponents</key>
  <array>
    <dict>
      <key>name</key>
      <string>Silent: Silent Room EQ</string>
      <key>description</key>
      <string>Zero-latency live Room EQ controlled by Silent Room EQ</string>
      <key>factoryFunction</key>
      <string>SilentRoomEQFactory</string>
      <key>manufacturer</key>
      <string>Slnt</string>
      <key>subtype</key>
      <string>sreq</string>
      <key>type</key>
      <string>aufx</string>
      <key>version</key>
      <integer>65536</integer>
      <key>sandboxSafe</key>
      <true/>
    </dict>
  </array>
</dict>
</plist>
PLIST

codesign --force --deep --sign - "${BUILD_AU_DIR}"

mkdir -p "${INSTALL_DIR}"
rm -rf "${INSTALL_DIR}/${AU_NAME}"
cp -R "${BUILD_AU_DIR}" "${INSTALL_DIR}/${AU_NAME}"
codesign --force --deep --sign - "${INSTALL_DIR}/${AU_NAME}"

# Refresh macOS AudioComponentRegistrar so SoundSource & auval immediately see it
killall -9 AudioComponentRegistrar 2>/dev/null || true

echo "Built & installed Audio Unit: ${INSTALL_DIR}/${AU_NAME}"
