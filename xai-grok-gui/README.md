# Grok Build desktop computer use

`xai-grok-gui` contains the imported Agent Desktop Rust source, the Grok desktop contract and adapters, and an installable Grok plugin. The plugin builds Agent Desktop v1.4.0 from the checked-in source and registers its stdio MCP tools with Grok. It uses the upstream macOS Accessibility, Windows UI Automation, and Linux AT-SPI backends.

The imported workspace includes the CLI, shared accessibility and session logic, platform helpers, C ABI, VM provider, and upstream tests. Its license and revision are recorded in [third_party/agent-desktop/SOURCE.md](third_party/agent-desktop/SOURCE.md).

## Build and use

Run this from the Grok Build checkout with Python 3.9+ and Rust available.

```sh
cd xai-grok-gui
python3 build.py
grok plugin install --trust ./dist/desktop/xai-grok-gui
grok mcp doctor --json xai-grok-gui
```

On Windows, use `py -3 build.py` if Python is installed through the Windows launcher. Build on the OS that will run the plugin. See the upstream [build prerequisites](third_party/agent-desktop/CONTRIBUTING.md#prerequisites).

Start a new Grok session and use the tools from the `xai-grok-gui` MCP server. Begin with `desktop_status`. Use `desktop_snapshot` to observe the accessibility tree, act on a snapshot-qualified ref with `desktop_click` or another action, then observe again to verify the result.

The default profile uses accessibility-based input. For physical pointer and keyboard input, build with `python3 build.py --headed` and install from `dist/headed/xai-grok-gui`. Both profiles use the same plugin name. Uninstall the current profile with `grok plugin uninstall xai-grok-gui` before switching.

Local installs reference the bundle at its current path. Close active desktop tool sessions before rebuilding, restart Grok afterward, and reinstall if the bundle moves. On macOS, the locally built `bin/agent-desktop permissions --guide` opens permission guidance.

## Verify

```sh
python3 build.py --profile dev
python3 tests/grok_plugin_smoke.py ./dist/desktop/xai-grok-gui
cargo run -p xtask -- all
cd third_party/agent-desktop
cargo fmt --all -- --check
bash scripts/cargo-test-isolated-home.sh test --locked \
  -p agent-desktop -p agent-desktop-core -p agent-desktop-macos -p agent-desktop-ffi
```

The smoke test loads the source-built plugin in an isolated Grok configuration and verifies catalog discovery and explicit desktop session lifecycle. The Cargo example targets macOS. On Windows or Linux, pass `agent-desktop-windows` or `agent-desktop-linux` in place of `agent-desktop-macos`. Native UI fixtures require a desktop session on the matching OS. The macOS fixture requires Accessibility permission.
