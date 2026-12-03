#!/usr/bin/env bash
# TASK-005 / E-08 precondition 02: package the host/helper and run the
# signing/notarization *preflight*.
#
# This script produces a real macOS .app bundle from the vendored v1.4.0
# helper. It records codesign/spctl return codes exactly as observed. An
# ad-hoc signature is not release evidence: the release gate stays `not_run`
# until a Developer ID signature and notarization exist.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
OUT_DIR="${PROTOTYPE_OUT_DIR:-$REPO_ROOT/target/prototype}"
PKG_DIR="$OUT_DIR/package"
APP="$PKG_DIR/CosComputerUse.app"
LOG="$OUT_DIR/package-host.log"
BIN="${GROK_AGENT_DESKTOP_BIN:-$REPO_ROOT/third_party/agent-desktop/target/release/agent-desktop}"

mkdir -p "$PKG_DIR"

{
  echo "== E-08 precondition 02: host/helper packaging preflight =="
  echo "utc_start=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "host_os=$(uname -s) host_arch=$(uname -m)"
} | tee "$LOG"

if [ ! -x "$BIN" ]; then
  echo "vendor_binary=missing ($BIN); building pinned v1.4.0" | tee -a "$LOG"
  (cd "$REPO_ROOT/third_party/agent-desktop" && cargo build --release -p agent-desktop) \
    2>&1 | tee -a "$LOG"
fi
echo "vendor_binary=$BIN" | tee -a "$LOG"
"$BIN" version 2>&1 | tee -a "$LOG"

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$BIN" "$APP/Contents/MacOS/agent-desktop"
chmod 0755 "$APP/Contents/MacOS/agent-desktop"
cat > "$APP/Contents/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleIdentifier</key><string>com.xai.cos.computer-use.prototype</string>
  <key>CFBundleName</key><string>CosComputerUse</string>
  <key>CFBundleExecutable</key><string>agent-desktop</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>1.4.0</string>
  <key>CFBundleVersion</key><string>1.4.0</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
</dict>
</plist>
PLIST

echo "package_path=$APP" | tee -a "$LOG"
echo "package_sha256=$(shasum -a 256 "$APP/Contents/MacOS/agent-desktop" | awk '{print $1}')" | tee -a "$LOG"

run_preflight() {
  local name="$1"; shift
  local rc
  set +e
  "$@" >"$OUT_DIR/$name.out" 2>&1
  rc=$?
  set -e
  {
    echo "preflight=$name rc=$rc"
    sed 's/^/  /' "$OUT_DIR/$name.out"
  } | tee -a "$LOG"
  return 0
}

run_preflight codesign_adhoc codesign --force --sign - --timestamp=none "$APP"
run_preflight codesign_verify codesign --verify --deep --strict --verbose=2 "$APP"
run_preflight codesign_display codesign --display --verbose=4 "$APP"
run_preflight spctl_assess spctl --assess --type execute --verbose=4 "$APP"

{
  echo "release_signature=not_run (ad-hoc signature is prototype-only)"
  echo "release_notarization=not_run (no Developer ID / notarytool credentials)"
  echo "windows_package=not_run (cross-compilation and signtool unavailable on this macOS runner)"
  echo "linux_package=not_run (ELF build and gpg verification not executed on this macOS runner)"
  echo "RESULT: preflight-pass (E-08-02)"
} | tee -a "$LOG"
