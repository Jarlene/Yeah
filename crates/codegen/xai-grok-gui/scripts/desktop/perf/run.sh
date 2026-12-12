#!/usr/bin/env bash
# Run the desktop performance harness and append raw JSON lines (TASK-063).
#
# Usage: crates/codegen/xai-grok-gui/scripts/desktop/perf/run.sh [records] [output]
set -euo pipefail

records="${1:-200}"
output="${2:-}"
repo="$(cd "$(dirname "$0")/../../../../../.." && pwd)"
cd "$repo"

export CARGO_INCREMENTAL=0
args=(run --records "$records")
if [[ -n "$output" ]]; then
  mkdir -p "$(dirname "$output")"
  cargo run -q -p xai-desktop-perf -- "${args[@]}" | tee "$output"
else
  cargo run -q -p xai-desktop-perf -- "${args[@]}"
fi
