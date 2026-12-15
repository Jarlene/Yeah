# agent-desktop v1.4.0 vendor baseline

- Upstream: `https://github.com/vercel-labs/agent-desktop`
- Tag: `v1.4.0`
- Commit: `43d839c169979447d3f2773193fc99e41ee7fcde`
- Archive: `agent-desktop-1.4.0.tar.gz` (GitHub tag archive, fetched through `gh-proxy.com`)
- Archive SHA-256: `72a7a29d44cb4f7786a1716acc4d6f81e9b2e038bb1ebeb9b797659c8508f8a9`
- Imported: 2026-12-03 (COS-1967)
- Files: 3,973 (2,929 Rust sources)
- Excluded: `assets/Videos/` (34 MB demo media), `target/`, `.git/`

This standalone Cargo workspace uses Rust edition 2024 and remains available
for upstream tests. Grok builds the CLI source through `xai-grok-gui` and
selects the platform dependency for the target. Local integration changes
provide a shared CLI entry point and establish the Grok executable's identity
for the desktop cursor helper.

Run `../../scripts/desktop/vendor-sync.sh --check` to validate the source pin.
Carry the local entry point and cursor helper changes forward when updating it.

Local verification (offline):

```sh
cd third_party/agent-desktop
CARGO_NET_OFFLINE=true cargo test -p agent-desktop-core --no-run
CARGO_NET_OFFLINE=true cargo build -p agent-desktop
```
