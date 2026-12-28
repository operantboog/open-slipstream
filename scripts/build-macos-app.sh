#!/usr/bin/env bash
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT_ROOT="${SLIPSTREAM_APPDATA_ROOT:-${REPO_ROOT}/dist}"
CARGO_TARGET="${CARGO_TARGET_DIR:-${REPO_ROOT}/target}"
APP_BUNDLE="${OUT_ROOT}/Slipstream.app"

mkdir -p "${CARGO_TARGET}" "${APP_BUNDLE}/Contents/MacOS" "${APP_BUNDLE}/Contents/Resources"

echo "[1/3] Building slipstream Rust engine (--release)..."
export MACOSX_DEPLOYMENT_TARGET=14.0
CARGO_TARGET_DIR="${CARGO_TARGET}" cargo build --release --manifest-path "${REPO_ROOT}/Cargo.toml" --bin slipstream

echo "[2/3] Compiling native macOS AppKit shell (SlipstreamApp.swift)..."
/usr/bin/swiftc -O \
  -framework AppKit \
  -framework WebKit \
  "${REPO_ROOT}/apps/slipstream-desktop/macos/SlipstreamApp.swift" \
  -o "${APP_BUNDLE}/Contents/MacOS/Slipstream"

cp -f "${CARGO_TARGET}/release/slipstream" "${APP_BUNDLE}/Contents/MacOS/slipstream-engine"

echo "[3/3] Packaging Slipstream.app bundle & icon..."
ICONSET_DIR="${OUT_ROOT}/Slipstream.iconset"
rm -rf "${ICONSET_DIR}"
mkdir -p "${ICONSET_DIR}"
SRC_ICON="${REPO_ROOT}/apps/slipstream-desktop/public/icon-512.png"

for sz in 16 32 128 256 512; do
  /usr/bin/sips -z "${sz}" "${sz}" "${SRC_ICON}" --out "${ICONSET_DIR}/icon_${sz}x${sz}.png" >/dev/null
done
cp "${ICONSET_DIR}/icon_32x32.png"   "${ICONSET_DIR}/icon_16x16@2x.png"
cp "${ICONSET_DIR}/icon_256x256.png" "${ICONSET_DIR}/icon_128x128@2x.png"
cp "${ICONSET_DIR}/icon_512x512.png" "${ICONSET_DIR}/icon_256x256@2x.png"
cp "${SRC_ICON}"                     "${ICONSET_DIR}/icon_512x512@2x.png"
/usr/bin/sips -z 64 64 "${SRC_ICON}" --out "${ICONSET_DIR}/icon_32x32@2x.png" >/dev/null

/usr/bin/iconutil -c icns "${ICONSET_DIR}" -o "${APP_BUNDLE}/Contents/Resources/AppIcon.icns"
rm -rf "${ICONSET_DIR}"

cat > "${APP_BUNDLE}/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDisplayName</key>
  <string>Slipstream</string>
  <key>CFBundleExecutable</key>
  <string>Slipstream</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundleIdentifier</key>
  <string>dev.slipstream.app</string>
  <key>CFBundleName</key>
  <string>Slipstream</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>0.3.0</string>
  <key>CFBundleVersion</key>
  <string>4</string>
  <key>LSMinimumSystemVersion</key>
  <string>14.0</string>
  <key>NSHighResolutionCapable</key>
  <true/>
  <key>NSMicrophoneUsageDescription</key>
  <string>Slipstream uses your microphone for push-to-talk and hands-free desktop voice commands.</string>
</dict>
</plist>
PLIST

SIGN_IDENTITY="${SLIPSTREAM_SIGN_IDENTITY:-}"
if [[ "${SLIPSTREAM_ADHOC_SIGN:-0}" == "1" || -z "${SIGN_IDENTITY}" ]]; then
  /usr/bin/codesign --force --sign - --identifier "dev.slipstream.engine" "${APP_BUNDLE}/Contents/MacOS/slipstream-engine" >/dev/null 2>&1 || true
  /usr/bin/codesign --force --sign - --identifier "dev.slipstream.app" "${APP_BUNDLE}" >/dev/null 2>&1 || true
  echo "Built ad-hoc signed macOS app: ${APP_BUNDLE}"
else
  "${REPO_ROOT}/scripts/sign-macos-app.sh" "${SIGN_IDENTITY}" "${APP_BUNDLE}"
  echo "Built signed macOS app: ${APP_BUNDLE}"
fi
