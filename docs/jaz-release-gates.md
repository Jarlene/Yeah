# Jaz Python-only release gates (TASK-019)

This table records the release gate for the Python-only Jaz cutover on this
branch. A gate is only `PASS` when the row was executed on the stated platform
with the stated commit; anything not run is `BLOCKED-NOT-PASS` and blocks
sign-off.

Commit under test: `costrict/task-1af7d05b` (see `git log -1`).

| Gate | Requirement | Evidence (command) | Result |
|---|---|---|---|
| G-01 | Baseline fixtures locked, zero tools | `cargo test -p xai-grok-jaz --offline` (51 lib + 16 integration) | PASS |
| G-02 | Policy AST rejects ST-010 reflection/format/dynamic path | `cargo test -p xai-grok-jaz --offline python_policy` (16) | PASS |
| G-03 | `python_runtime` discovery, JAZ_PYTHON, shared probe | `cargo test -p xai-grok-jaz --offline python_runtime` (10) | PASS |
| G-04 | CPython worker frame protocol, per-cell timeout → TimedOut, worker survives | `cargo test -p xai-grok-jaz --offline eval::timeout_tests` (1) | PASS |
| G-05 | Worker policy: glob import guard, sandbox read root, session policy | `cargo test -p xai-grok-jaz --offline eval::policy_wiring_tests eval::session_policy_tests` | PASS |
| G-06 | Config adjudication (TOML, conflict refusal) | `cargo test -p xai-grok-shell --offline --lib session::acp_session::jaz::policy` | PASS |
| G-07 | `/jaz` command matrix, activation boundary, `grokJazActive` | `cargo test -p xai-grok-shell --offline --lib session::acp_session::jaz` (49) | PASS |
| G-08 | Persistence v2: lock, version conflict, quota rotation, atomic snapshot | `cargo test -p xai-grok-shell --offline --lib session::acp_session::jaz::persist_v2` (4) | PASS |
| G-09 | Real host `/jaz code` → CPython worker, `/jaz vars` live types | `cargo test -p xai-grok-shell --offline --lib session::acp_session::jaz_host_tests` (2) | PASS |
| G-10 | Slash command regression | `cargo test -p xai-grok-shell --offline --lib slash_commands` (105) | PASS |
| G-11 | ST-014 dual-arch (x86_64 + arm64) 2C/4GiB RSS ≤ 200 MiB @3 samples | not executed (only arm64 macOS host available) | BLOCKED-NOT-PASS |
| G-12 | PTY e2e `pty_e2e_*` rewritten for Python and run | `cargo test -p xai-grok-pager-pty-harness --offline --test pty_e2e -- --ignored` not executed in this environment | BLOCKED-NOT-PASS |
| G-13 | Linux bwrap sandbox | not executed (macOS host) | BLOCKED-NOT-PASS |
| G-14 | CT-007 v2 rollback drill | not executed | BLOCKED-NOT-PASS |
| G-15 | TASK-015~017 full real-host recursion/cancel/diagnostics/command-matrix | not executed | BLOCKED-NOT-PASS |

## Conclusion

The Python-only Jaz slice is **not releasable** on this branch: gates G-11~G-15
are `BLOCKED-NOT-PASS` because the required platforms and environments were not
available, and TASK-015~TASK-017 host integration is not complete. Do not sign
off the release from this table.
