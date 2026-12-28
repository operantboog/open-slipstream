#!/usr/bin/env bash
set -euo pipefail

if [[ $# -lt 2 ]]; then
  echo "Usage: sign-macos-app.sh <signing-identity> <app-bundle-path>" >&2
  exit 2
fi

SIGN_IDENTITY="$1"
APP_BUNDLE="$2"
ENGINE_BIN="${APP_BUNDLE}/Contents/MacOS/slipstream-engine"

if [[ ! -f "${ENGINE_BIN}" ]]; then
  echo "Missing engine binary: ${ENGINE_BIN}" >&2
  exit 1
fi

/usr/bin/codesign --force --sign "${SIGN_IDENTITY}" --options runtime --timestamp=none \
  --identifier "dev.slipstream.engine" \
  "${ENGINE_BIN}"

/usr/bin/codesign --force --sign "${SIGN_IDENTITY}" --options runtime --timestamp=none \
  --identifier "dev.slipstream.app" \
  "${APP_BUNDLE}"

/usr/bin/codesign --verify --strict --verbose=1 "${ENGINE_BIN}"
/usr/bin/codesign --verify --strict --verbose=1 "${APP_BUNDLE}"
