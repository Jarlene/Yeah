# macOS backend

Upstream ids: `CT-001`, `CT-005`, `CT-006`, `IT-020`, `IT-021`, `IT-022`,
`IT-023`, `IT-024`, `IT-130`, `IT-133`.

## Permissions

Two TCC grants are required and are checked independently:

- **Accessibility** — required for snapshots and semantic actions.
- **Screen Recording** — required for screenshots and visual verification.

Both are fail-closed. When either is denied the host returns `PERM_DENIED`
with a recovery hint that opens
`x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility`
or `…?Privacy_ScreenCapture`. There is no prompt-loop and no automatic retry.

## Backends

- Accessibility API for the tree, refs and semantic `click`/`type`/`key`.
- CoreGraphics only for headed physical input after approval.
- `NSPasteboard` for clipboard reads/writes, approval-gated.
- `NSWorkspace` for launch/activate/quit.
- `UNUserNotificationCenter` for listing identifiers and dismissing one or all.

## Sandbox

Sandbox execution is available only on macOS (`aarch64`/`x86_64`) and never
falls back to the host shell on other platforms.

## Verification commands

```sh
cargo test -p xai-desktop-macos
GROK_DESKTOP_E2E=1 cargo test -p xai-desktop-platform --test e2e_desktop
```
