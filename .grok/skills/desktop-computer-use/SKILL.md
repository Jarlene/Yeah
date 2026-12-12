---
name: desktop-computer-use
description: Use Grok's built-in computer_use tool to observe and operate native desktop apps.
---

# Desktop computer use

Start with `computer_use` and `{"argv":["status"]}` to check the platform and permissions. The embedded desktop and platform guides are available through `{"argv":["skills","get","desktop"]}` and `{"argv":["skills","get","platform"]}`.

1. Select the app or window and call `{"argv":["snapshot","--app","APP","-i"]}`. Use `list-windows` or `list-surfaces` to disambiguate.
2. Act on a snapshot-qualified ref. For example, pass `{"argv":["click","@SNAPSHOT:e1"]}`. Use `["COMMAND","--help"]` for the command's exact arguments.
3. Observe again and verify the resulting state. On `STALE_REF` or `AMBIGUOUS_TARGET`, read a new snapshot. Only retry delivery when the response reports that it is safe.

Use accessibility-driven actions first. Pass `--headed` when physical input is required. To keep text out of subprocess arguments, use a command's `--stdin` form and send the text in the tool's `stdin` field. Pass `--session` with the session ID on every call that belongs to a named desktop session. Avoid putting screenshots, clipboard contents, or accessibility snapshots in unrelated outputs.
