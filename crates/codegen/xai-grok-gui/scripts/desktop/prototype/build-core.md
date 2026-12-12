# Vendor-native build prototype (TASK-003)

Upstream IDs: `E-08 前提验证-01`, `PKG-001 预检`.

## What was built

`cargo build -p xai-desktop-core --features prototype --locked` on the pinned
vendor baseline (`crates/codegen/xai-grok-gui/third_party/agent-desktop` v1.4.0). The `prototype` feature
adds no runtime behaviour; it exists so the build can prove the crate compiles
with the minimal feature surface the prototype needs.

Run:

```bash
crates/codegen/xai-grok-gui/scripts/desktop/prototype/build-core.sh
```

The script records:

- `cargo --version`, `rustc --version` and `rustc -vV` (host + target triple);
- start/end UTC timestamps and elapsed milliseconds;
- the complete compiler output, including stderr on failure.

## Result policy

- `RESULT: pass (E-08-01)` only when the build exits 0.
- A failed build keeps the full log and exits non-zero. T-010 must not start on
  a failed prototype build.
- This prototype is not release evidence: it does not build the Windows or
  Linux helper and it does not sign anything. Those remain `not_run` in the
  packaged prototype report.

## Observed environment

macOS 26.5.2 aarch64, Apple Silicon, SIP enabled, no sudo. Rust toolchain is
recorded per run rather than hard-coded so the evidence stays reproducible.
