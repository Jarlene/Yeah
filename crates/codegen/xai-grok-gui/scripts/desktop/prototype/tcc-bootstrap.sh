#!/usr/bin/env bash
# TASK-006 / E-08 precondition 03: report macOS TCC/accessibility state and the
# exact guidance the user needs. This script never claims a grant that the OS
# did not report.
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
GUI_ROOT="$(cd "$SCRIPT_DIR/../../.." && pwd)"
REPO_ROOT="$(cd "$GUI_ROOT/../../.." && pwd)"
OUT_DIR="${PROTOTYPE_OUT_DIR:-$REPO_ROOT/target/prototype}"
LOG="$OUT_DIR/tcc-bootstrap.log"
BIN="${GROK_AGENT_DESKTOP_BIN:-$GUI_ROOT/third_party/agent-desktop/target/release/agent-desktop}"

mkdir -p "$OUT_DIR"
{
  echo "== E-08 precondition 03: macOS TCC bootstrap =="
  echo "utc_start=$(date -u +%Y-%m-%dT%H:%M:%SZ)"
  echo "host_os=$(uname -s) host_arch=$(uname -m)"
} | tee "$LOG"

if [ ! -x "$BIN" ]; then
  echo "permissions=not_run (helper binary missing: $BIN)" | tee -a "$LOG"
  echo "RESULT: not_run (E-08-03)" | tee -a "$LOG"
  exit 0
fi
echo "vendor_binary=$BIN" | tee -a "$LOG"

set +e
"$BIN" permissions > "$OUT_DIR/tcc-permissions.json" 2>"$OUT_DIR/tcc-permissions.stderr"
perm_rc=$?
set -e
echo "permissions_command_rc=$perm_rc" | tee -a "$LOG"
cat "$OUT_DIR/tcc-permissions.json" | tee -a "$LOG"

python3 - "$OUT_DIR/tcc-permissions.json" <<'PY' | tee -a "$LOG"
import json, sys
path = sys.argv[1]
try:
    payload = json.load(open(path))
except Exception as exc:  # noqa: BLE001
    print(f"permission_report=unparsable ({exc})")
    raise SystemExit(0)
data = payload.get("data", {})
for name in ("accessibility", "screen_recording", "automation"):
    state = data.get(name, {}).get("state", "unknown")
    print(f"permission.{name}={state}")
accessibility = data.get("accessibility", {}).get("state")
screen = data.get("screen_recording", {}).get("state")
ready = accessibility == "granted" and screen == "granted"
print(f"observe_act_ready={'true' if ready else 'false'}")
suggestion = data.get("accessibility", {}).get("suggestion")
if suggestion:
    print("guidance=" + " ".join(suggestion.split()))
PY

# A real observation probe: this fails closed under denied TCC and is recorded
# as such, never retried into a fake success.
set +e
"$BIN" snapshot --app Finder > "$OUT_DIR/tcc-snapshot-probe.json" 2>&1
probe_rc=$?
set -e
echo "snapshot_probe_rc=$probe_rc" | tee -a "$LOG"
head -c 400 "$OUT_DIR/tcc-snapshot-probe.json" | sed 's/^/snapshot_probe=/' | tee -a "$LOG"

{
  echo "guide_command=$BIN permissions --guide  (opens System Settings; requires a human)"
  echo "fix_attempts=0 (TCC state is owned by the OS; no scripted fix is attempted)"
  echo "RESULT: report (E-08-03)"
} | tee -a "$LOG"
