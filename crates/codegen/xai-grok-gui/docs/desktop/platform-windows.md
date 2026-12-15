# Windows backend

Upstream ids: `CT-002`, `IT-030`, `IT-031`, `IT-032`.

## Status

The Windows backend is specified but not executable on the current P0 macOS
host. Its native test ids (`CT-002`, `IT-030`..`IT-032`) remain `not_run`
until a Windows runner is available.

## Backends

- UI Automation for the tree, refs and semantic actions.
- Win32 `SendInput` for headed physical input after approval.
- Clipboard through the Win32 clipboard API, approval-gated.
- Launch through `ShellExecute`, allowlist- and approval-gated.

## Sandbox

Sandbox execution is **not supported**; the gate returns
`PLATFORM_NOT_SUPPORTED` and never falls back to `cmd`/PowerShell.

## Privacy

The Windows privacy surfaces are exposed through `ms-settings:` deep links
(`easeofaccess`, `privacy-screenshots`, `privacy-broadfilesystemaccess`,
`notifications`).
