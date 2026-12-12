#!/usr/bin/env bash
# TASK-001: import or verify the agent-desktop vendor baseline.
#
#   crates/codegen/xai-grok-gui/scripts/desktop/vendor-sync.sh            # verify the checked-in tree
#   crates/codegen/xai-grok-gui/scripts/desktop/vendor-sync.sh v1.4.0     # re-import that tag
#
# TASK-001 evidence IDs: PKG-020, PKG-023, CTR-092, CTR-194.
set -euo pipefail

GUI_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
VENDOR="$GUI_ROOT/third_party/agent-desktop"
PINNED_TAG="v1.4.0"
PINNED_COMMIT="43d839c169979447d3f2773193fc99e41ee7fcde"
PINNED_SHA="72a7a29d44cb4f7786a1716acc4d6f81e9b2e038bb1ebeb9b797659c8508f8a9"

die() { echo "vendor-sync: $*" >&2; exit 1; }

check() {
  [[ -f "$VENDOR/Cargo.toml" ]] || die "missing $VENDOR/Cargo.toml"
  grep -q 'version      = "1.4.0"' "$VENDOR/Cargo.toml" \
    || die "Cargo.toml is not version 1.4.0"
  grep -q 'rust-version = "1.89"' "$VENDOR/Cargo.toml" \
    || die "Cargo.toml rust-version drifted"
  grep -q "$PINNED_COMMIT" "$VENDOR/SOURCE.md" \
    || die "SOURCE.md does not record commit $PINNED_COMMIT"
  grep -q "$PINNED_SHA" "$VENDOR/SOURCE.md" \
    || die "SOURCE.md does not record archive SHA-256"
  [[ -f "$VENDOR/LICENSE" ]] || die "missing upstream LICENSE (CTR-194)"
  local rust_files
  rust_files="$(find "$VENDOR" -name '*.rs' -type f | wc -l | tr -d ' ')"
  [[ "$rust_files" -ge 2000 ]] || die "only $rust_files Rust files; tree looks truncated"
  echo "PKG-020 PASS vendor baseline tag=$PINNED_TAG commit=$PINNED_COMMIT"
  echo "PKG-023 PASS rust_sources=$rust_files archive_sha256=$PINNED_SHA"
  echo "CTR-092 PASS agent-desktop-core manifest = 1.4.0"
  echo "CTR-194 PASS upstream LICENSE present"
}

import_tag() {
  local tag="$1"
  local tmp
  tmp="$(mktemp -d)"
  trap 'rm -rf "$tmp"' EXIT
  local url="https://gh-proxy.com/https://github.com/vercel-labs/agent-desktop/archive/refs/tags/${tag}.tar.gz"
  echo "vendor-sync: downloading $url"
  curl -fsSL "$url" -o "$tmp/agent-desktop.tar.gz"
  echo "vendor-sync: archive sha256 $(shasum -a 256 "$tmp/agent-desktop.tar.gz" | cut -d' ' -f1)"
  tar -xzf "$tmp/agent-desktop.tar.gz" -C "$tmp"
  local src="$tmp/agent-desktop-${tag#v}"
  [[ -d "$src" ]] || die "archive did not contain $src"
  rm -rf "$VENDOR"
  mkdir -p "$VENDOR"
  rsync -a --exclude 'target/' --exclude '.git/' --exclude 'assets/Videos/' "$src/" "$VENDOR/"
  echo "vendor-sync: imported $tag; update SOURCE.md with the new commit + archive SHA-256"
}

case "${1:-}" in
  ""|--check|check) check ;;
  v*) import_tag "$1"; check ;;
  *) die "usage: $0 [vX.Y.Z|--check]" ;;
esac
