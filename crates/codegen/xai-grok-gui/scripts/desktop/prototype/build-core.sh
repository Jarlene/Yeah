#!/usr/bin/env bash
# TASK-003 / E-08 precondition 01: build xai-desktop-core with the minimal
# `prototype` feature on the pinned vendor baseline.
#
# The script records rustc/cargo versions, the target triple and wall time, and
# keeps the complete stderr on failure. It never converts a failed build into a
# pass.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../../../../../.." && pwd)"
OUT_DIR="${PROTOTYPE_OUT_DIR:-$REPO_ROOT/target/prototype}"
cd "$REPO_ROOT"
mkdir -p "$OUT_DIR"
LOG="$OUT_DIR/build-core.log"

{
  echo "== E-08 precondition 01: xai-desktop-core prototype build =="
  echo "utc_start=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "repo_root=$REPO_ROOT"
  echo "cargo=$(cargo --version)"
  echo "rustc=$(rustc --version)"
  rustc -vV | sed 's/^/rustc_field=/'
  echo "command=cargo build -p xai-desktop-core --features prototype --locked"
  echo
} | tee "$LOG"

start_ms=$(($(date +%s) * 1000))
set +e
cargo build -p xai-desktop-core --features prototype --locked 2>&1 | tee -a "$LOG"
status=${PIPESTATUS[0]}
set -e
end_ms=$(($(date +%s) * 1000))
elapsed_ms=$((end_ms - start_ms))

{
  echo
  echo "elapsed_ms=$elapsed_ms"
  echo "utc_end=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  if [ "$status" -eq 0 ]; then
    echo "RESULT: pass (E-08-01)"
  else
    echo "RESULT: fail (E-08-01) exit=$status"
    echo "See the complete stderr above and in $LOG"
  fi
} | tee -a "$LOG"

exit "$status"
