# Native desktop computer use for Grok Build

Grok Build compiles Agent Desktop v1.4.0 from the Rust source under this crate. The `xai-grok-gui` library selects the macOS Accessibility, Windows UI Automation, or Linux AT-SPI backend at build time. The built-in `computer_use` tool uses Grok's local tool registry and desktop permission classification.

The source pin and license are recorded in [third_party/agent-desktop/SOURCE.md](third_party/agent-desktop/SOURCE.md). The design and verification boundaries are in [docs/migration.md](docs/migration.md).

## Build and run

From the repository root, build Grok and the platform helper beside it.

```sh
python3 crates/codegen/xai-grok-gui/build.py --profile dev
```

On Windows use `py -3` if Python is installed through the Windows launcher. The script prints the compiled Grok executable. Run it from this checkout for access to the project skill in [the Grok skills directory](../../../.grok/skills/desktop-computer-use/SKILL.md).

- Start a local Grok Build session and ask it to use `computer_use`. The call shape is `{"argv":["status"]}`. Observe an app using `{"argv":["snapshot","--app","APP","-i"]}`.
- From a terminal, pass `desktop status` to the compiled Grok executable. Other useful commands are `desktop --help` and `desktop skills get platform`. On macOS, `desktop permissions --guide` opens permission guidance.

Use the standalone workspace under `third_party/agent-desktop` for upstream compatibility tests and C ABI builds. Grok's workspace verifies the integrated tool and executable separately.

```sh
python3 crates/codegen/xai-grok-gui/tests/native_cli_smoke.py /path/to/compiled/grok
cargo test --locked --lib -p xai-grok-tools -p xai-grok-agent -p xai-grok-shell desktop
```
