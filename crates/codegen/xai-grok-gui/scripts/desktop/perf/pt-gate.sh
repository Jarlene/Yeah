#!/usr/bin/env bash
# PT-GATE: block when p95 latency regresses by more than 20% (TASK-063).
#
# Usage: crates/codegen/xai-grok-gui/scripts/desktop/perf/pt-gate.sh <baseline.json> <current.json>
set -euo pipefail

baseline="${1:?baseline json required}"
current="${2:?current json required}"
repo="$(cd "$(dirname "$0")/../../../../../.." && pwd)"
cd "$repo"

export CARGO_INCREMENTAL=0
cargo run -q -p xai-desktop-perf -- gate "$baseline" "$current"
