# Desktop prototype report (TASK-006)

Upstream IDs: `E-08 前提验证-03`, `PKG-001 安装 smoke 预检`.

This report is produced by
`crates/codegen/xai-grok-gui/scripts/desktop/prototype/tcc-bootstrap.sh` and records the observed state of
the pinned vendor helper. It is a report, not a claim that TCC was granted.

## Environment

| Item | Observed |
|---|---|
| OS | macOS 26.5.2 aarch64 |
| SIP | enabled |
| sudo | unavailable in this runner |
| Vendor helper | `crates/codegen/xai-grok-gui/third_party/agent-desktop` v1.4.0, release build |

## Permission state

`agent-desktop permissions` / `agent-desktop status` report:

| Surface | State | Consequence |
|---|---|---|
| Accessibility | `denied` | `observe`, `click`, `type`, window enumeration fail closed |
| Screen Recording | `denied` | `screenshot` fails closed; no empty image is produced |
| Automation | `denied` | `System Events` scripting is unavailable |

Guidance (verbatim from the helper): *"Open System Settings → Privacy &
Security → Accessibility … add the app that launches agent-desktop, such as
Terminal, iTerm, or Codex."*

## Build / package / TCC matrix

| Step | Status | Evidence |
|---|---|---|
| Core prototype build (`--features prototype`) | pass | `build-core.log` (E-08-01) |
| macOS `.app` packaging | pass | `package-host.log` (E-08-02) |
| `codesign --verify` (ad-hoc) | pass | `codesign_verify rc=0` |
| Developer ID signing | **not_run** | no certificate in this runner |
| Notarization | **not_run** | no `notarytool` credentials |
| Windows `.exe` + `signtool verify` | **not_run** | not a Windows runner |
| Linux ELF + `gpg --verify` | **not_run** | not a Linux runner |
| Accessibility grant | **denied** | OS report, not scriptable without a human |
| Screen Recording grant | **denied** | OS report, not scriptable without a human |
| Real `TC-020a` TextEdit round-trip | **blocked** | see TASK-058 escalation |

## Design decision gate

Zero scripted fixes were attempted because TCC is an OS-owned grant: a script
cannot flip it without disabling SIP or an interactive approval. Under the
three-fix rule this does not silently switch to "方案 C"; it raises the blocker
for a platform decision instead. `not_run` rows above are not counted as pass.
