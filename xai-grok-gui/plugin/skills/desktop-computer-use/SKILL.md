---
name: desktop-computer-use
description: Use the xai-grok-gui MCP tools when a task requires observing or operating a native desktop application.
---

# Desktop computer use

Call `desktop_status` through the `xai-grok-gui` server first to discover the current platform and permission state. Use `desktop_skills_get` for the `desktop` and `platform` guides. The tool schemas in the session show the accepted arguments.

1. Select an application or window and use `desktop_snapshot` to read its accessibility tree. Use `desktop_list_surfaces` when an application exposes several windows or overlays.
2. Use the snapshot-qualified ref from that tree to act on the element. When the server returns `STALE_REF` or `AMBIGUOUS_TARGET`, observe again and resolve the target.
3. Take a fresh snapshot or check the expected state after acting. Only retry a failed action when its JSON result reports that retry is safe.

Prefer accessibility-based actions. Screen-coordinate actions require the headed plugin profile. Keep desktop snapshots, clipboard contents, and screenshots out of shared logs and unrelated outputs.
