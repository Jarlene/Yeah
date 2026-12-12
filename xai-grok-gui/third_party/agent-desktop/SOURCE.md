# agent-desktop v1.4.0 vendor baseline

- Upstream: `https://github.com/vercel-labs/agent-desktop`
- Tag: `v1.4.0`
- Commit: `43d839c169979447d3f2773193fc99e41ee7fcde`
- Archive: `agent-desktop-1.4.0.tar.gz` (GitHub tag archive, fetched through `gh-proxy.com`)
- Archive SHA-256: `72a7a29d44cb4f7786a1716acc4d6f81e9b2e038bb1ebeb9b797659c8508f8a9`
- Imported: 2026-12-03 (COS-1967)
- Files: 3,973 (2,929 Rust sources)
- Excluded: `assets/Videos/` (34 MB demo media), `target/`, `.git/`

This directory is the frozen migration baseline. It is a standalone Cargo
workspace (`edition = "2024"`, `rust-version = "1.89"`) and is intentionally
**not** a member of grok-build's workspace: grok-build links the migrated
`crates/codegen/xai-desktop-*` crates, while the vendor tree stays byte-pinned
so `scripts/desktop/vendor-sync.sh --check` can detect drift.

Refresh procedure: run `scripts/desktop/vendor-sync.sh <tag>`; it downloads the
tag archive, verifies the SHA-256 recorded here, replaces this directory and
re-runs the baseline checks. Never edit files under `third_party/agent-desktop`
by hand; carry patches in `patches/desktop/` instead.

Local verification (offline):

```sh
cd third_party/agent-desktop
CARGO_NET_OFFLINE=true cargo test -p agent-desktop-core --no-run
CARGO_NET_OFFLINE=true cargo build -p agent-desktop
```
