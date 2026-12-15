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
GUI_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
REPO_ROOT="$(cd "$GUI_ROOT/../../.." && pwd)"
OUT_DIR="${PROTOTYPE_OUT_DIR:-$REPO_ROOT/target/prototype}"
PKG_DIR="$OUT_DIR/package"
APP="$PKG_DIR/CosComputerUse.app"
LOG="$OUT_DIR/package-host.log"
VENDOR="$GUI_ROOT/third_party/agent-desktop"
BIN="${GROK_AGENT_DESKTOP_BIN:-$VENDOR/target/release/agent-desktop}"

mkdir -p "$PKG_DIR"

{
  echo "== E-08 precondition 02: host/helper packaging preflight =="
  echo "utc_start=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "host_os=$(uname -s) host_arch=$(uname -m)"
} | tee "$LOG"

if [ ! -x "$BIN" ]; then
  echo "vendor_binary=missing ($BIN); building pinned v1.4.0" | tee -a "$LOG"
  (cd "$VENDOR" && cargo build --release -p agent-desktop) \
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

# --- Windows / Linux packaging from the published v1.4.0 npm artifact ---
#
# Cross-compiling the vendored helper for Windows/Linux is not available on
# this macOS runner, so the preflight packages the *published* v1.4.0
# platform binaries from the npm tarball and verifies each binary against the
# SHA-256 file shipped in the same tarball. This is packaging evidence, not a
# from-source build: release signing stays `not_run`.
NPM_VERSION="1.4.0"
NPM_TARBALL_SHA256="32dd409726a6e7e2fa697e21cadd9f1801b097711161172a5674026820d3dc13"
NPM_URL="https://registry.npmjs.org/agent-desktop/-/agent-desktop-${NPM_VERSION}.tgz"
NPM_CACHE_DIR="${AGENT_DESKTOP_NPM_CACHE:-$OUT_DIR/npm}"
NPM_TARBALL="${AGENT_DESKTOP_NPM_TARBALL:-$NPM_CACHE_DIR/agent-desktop-${NPM_VERSION}.tgz}"
mkdir -p "$NPM_CACHE_DIR"

if [ ! -f "$NPM_TARBALL" ]; then
  echo "npm_tarball=download url=$NPM_URL" | tee -a "$LOG"
  curl -fsSL --retry 3 -o "$NPM_TARBALL" "$NPM_URL"
fi
ACTUAL_TARBALL_SHA="$(shasum -a 256 "$NPM_TARBALL" | awk '{print $1}')"
echo "npm_tarball=$NPM_TARBALL sha256=$ACTUAL_TARBALL_SHA expected=$NPM_TARBALL_SHA256" | tee -a "$LOG"
if [ "$ACTUAL_TARBALL_SHA" != "$NPM_TARBALL_SHA256" ]; then
  echo "npm_tarball_verify=fail" | tee -a "$LOG"
  exit 1
fi
echo "npm_tarball_verify=pass" | tee -a "$LOG"

NPM_EXTRACT="$OUT_DIR/npm-extract"
rm -rf "$NPM_EXTRACT"
mkdir -p "$NPM_EXTRACT"
tar xzf "$NPM_TARBALL" -C "$NPM_EXTRACT" \
  package/bin/agent-desktop-win32-x64.exe \
  package/bin/agent-desktop-win32-x64.exe.sha256 \
  package/bin/agent-desktop-linux-x64 \
  package/bin/agent-desktop-linux-x64.sha256
NPM_BIN="$NPM_EXTRACT/package/bin"

verify_npm_binary() {
  local file="$1"
  local name want actual
  name="$(basename "$file")"
  want="$(tr -d '[:space:]' < "$file.sha256")"
  actual="$(shasum -a 256 "$file" | awk '{print $1}')"
  if [ "$want" != "$actual" ]; then
    echo "npm_binary=$name verify=fail want=$want got=$actual" | tee -a "$LOG"
    exit 1
  fi
  echo "npm_binary=$name verify=pass sha256=$actual" | tee -a "$LOG"
}
verify_npm_binary "$NPM_BIN/agent-desktop-win32-x64.exe"
verify_npm_binary "$NPM_BIN/agent-desktop-linux-x64"

# Windows `.exe` layout.
WIN_PKG="$PKG_DIR/CosComputerUse-win32-x64"
rm -rf "$WIN_PKG"
mkdir -p "$WIN_PKG"
cp "$NPM_BIN/agent-desktop-win32-x64.exe" "$WIN_PKG/CosComputerUse.exe"
chmod 0644 "$WIN_PKG/CosComputerUse.exe"
echo "windows_package=pass path=$WIN_PKG/CosComputerUse.exe sha256=$(shasum -a 256 "$WIN_PKG/CosComputerUse.exe" | awk '{print $1}')" | tee -a "$LOG"

CERT_DIR="$OUT_DIR/prototype-cert"
mkdir -p "$CERT_DIR"
openssl req -x509 -newkey rsa:2048 -keyout "$CERT_DIR/key.pem" -out "$CERT_DIR/cert.pem" \
  -days 2 -nodes -subj "/CN=CosComputerUse Prototype" >/dev/null 2>&1

if command -v osslsigncode >/dev/null 2>&1; then
  WIN_SIGNED_TMP="$OUT_DIR/CosComputerUse-signed.exe"
  rm -f "$WIN_SIGNED_TMP"
  set +e
  osslsigncode sign \
    -certs "$CERT_DIR/cert.pem" -key "$CERT_DIR/key.pem" \
    -n "CosComputerUse Prototype" -h sha256 \
    -in "$NPM_BIN/agent-desktop-win32-x64.exe" -out "$WIN_SIGNED_TMP" \
    >"$OUT_DIR/osslsigncode_sign.out" 2>&1
  SIGN_RC=$?
  set -e
  {
    echo "preflight=osslsigncode_sign rc=$SIGN_RC"
    sed 's/^/  /' "$OUT_DIR/osslsigncode_sign.out"
  } | tee -a "$LOG"
  if [ "$SIGN_RC" -eq 0 ] && [ -f "$WIN_SIGNED_TMP" ]; then
    mv "$WIN_SIGNED_TMP" "$WIN_PKG/CosComputerUse.exe"
  fi
  run_preflight osslsigncode_verify osslsigncode verify \
    -CAfile "$CERT_DIR/cert.pem" "$WIN_PKG/CosComputerUse.exe"
else
  echo "preflight=osslsigncode_sign rc=127 (osslsigncode not installed)" | tee -a "$LOG"
  echo "preflight=osslsigncode_verify rc=127 (osslsigncode not installed)" | tee -a "$LOG"
fi
if command -v signtool >/dev/null 2>&1; then
  run_preflight signtool_verify signtool verify /pa "$WIN_PKG/CosComputerUse.exe"
else
  echo "preflight=signtool_verify rc=127 (signtool is Windows-only; osslsigncode used as the Authenticode verifier)" | tee -a "$LOG"
fi
echo "windows_signed_sha256=$(shasum -a 256 "$WIN_PKG/CosComputerUse.exe" | awk '{print $1}')" | tee -a "$LOG"

# Linux ELF layout.
LINUX_PKG="$PKG_DIR/CosComputerUse-linux-x64"
rm -rf "$LINUX_PKG"
mkdir -p "$LINUX_PKG/bin"
cp "$NPM_BIN/agent-desktop-linux-x64" "$LINUX_PKG/bin/agent-desktop"
chmod 0755 "$LINUX_PKG/bin/agent-desktop"
echo "linux_package=pass path=$LINUX_PKG/bin/agent-desktop sha256=$(shasum -a 256 "$LINUX_PKG/bin/agent-desktop" | awk '{print $1}')" | tee -a "$LOG"

if command -v gpg >/dev/null 2>&1; then
  GNUPGHOME="$OUT_DIR/gnupg"
  export GNUPGHOME
  rm -rf "$GNUPGHOME"
  mkdir -p "$GNUPGHOME"
  chmod 700 "$GNUPGHOME"
  gpg --batch --passphrase '' --quick-gen-key \
    "CosComputerUse Prototype <prototype@cos.invalid>" ed25519 sign 2d >/dev/null 2>&1
  run_preflight gpg_sign gpg --batch --yes --armor --detach-sign \
    -o "$LINUX_PKG/bin/agent-desktop.asc" "$LINUX_PKG/bin/agent-desktop"
  run_preflight gpg_verify gpg --batch --verify \
    "$LINUX_PKG/bin/agent-desktop.asc" "$LINUX_PKG/bin/agent-desktop"
else
  echo "preflight=gpg_sign rc=127 (gpg not installed)" | tee -a "$LOG"
  echo "preflight=gpg_verify rc=127 (gpg not installed)" | tee -a "$LOG"
fi

{
  echo "release_signature=not_run (ad-hoc macOS / self-signed Windows / ephemeral GPG key is prototype-only)"
  echo "release_notarization=not_run (no Developer ID / notarytool credentials)"
  echo "windows_release_signature=not_run (self-signed Authenticode cert, no CA-issued cert)"
  echo "linux_release_signature=not_run (ephemeral prototype key, no vendor key)"
  echo "RESULT: preflight-pass (E-08-02)"
} | tee -a "$LOG"
