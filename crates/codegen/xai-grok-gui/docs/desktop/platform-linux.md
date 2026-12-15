# Linux backend

Upstream ids: `CT-003`, `CT-004`, `IT-033`, `IT-034`.

## Status

The Linux backend is specified but not executable on the current P0 macOS
host. `CT-003` (X11) and `CT-004` (Wayland) remain `not_run` until a Linux
runner is available.

## X11

- AT-SPI for the accessibility tree, refs and semantic actions.
- XTest for headed physical input after approval.
- Clipboard through the X11 selections API, approval-gated.

## Wayland

Wayland is **observe-only**. Snapshots, screenshots and status work; physical
input, launch and action dispatch return `ACTION_NOT_SUPPORTED`. There is no
silent fallback to X11 or to an XWayland surface.

## Sandbox

Sandbox execution is not supported; the gate returns
`PLATFORM_NOT_SUPPORTED`.
