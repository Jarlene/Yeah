<div align="center">

<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://media.x.ai/v1/website/spacexai-symbol-white-transparent-0c31957f.png">
    <source media="(prefers-color-scheme: light)" srcset="https://media.x.ai/v1/website/spacexai-symbol-black-transparent-6435cf42.png">
    <img alt="SpaceXAI logo" src="https://media.x.ai/v1/website/spacexai-symbol-black-transparent-6435cf42.png" width="96">
  </picture>
  <br>
  Grok Build (<code>grok</code>)
</h1>

**Grok Build** is SpaceXAI's terminal-based AI coding agent. It runs as a
full-screen TUI that understands your codebase, edits files, executes shell
commands, searches the web, and manages long-running tasks — interactively,
headlessly for scripting/CI, or embedded in editors via the Agent Client
Protocol (ACP).

[Installing the released binary](#installing-the-released-binary) ·
[Building from source](#building-from-source) ·
[Documentation](#documentation) ·
[Repository layout](#repository-layout) ·
[Development](#development) ·
[Contributing](#contributing) ·
[License](#license)

![Grok Build TUI](https://media.x.ai/v1/website/universe-tui-screenshot-6f7a0837.png)

**Learn more about Grok Build at [x.ai/cli](https://x.ai/cli)**

This repository contains the Rust source for the `grok` CLI/TUI and its agent
runtime. It is synced periodically from the SpaceXAI monorepo.

A small `SOURCE_REV` file at the root records the full monorepo commit SHA
for the version of the code present in this tree.

</div>

---

## Installing the released binary

Prebuilt binaries are published for macOS, Linux, and Windows:

```sh
curl -fsSL https://x.ai/cli/install.sh | bash   # macOS / Linux / Git Bash
irm https://x.ai/cli/install.ps1 | iex          # Windows PowerShell
grok --version
```

See the [changelog](https://x.ai/build/changelog) for the latest fixes,
features, and improvements in each release.

## Building from source

Requirements:

- **Rust** — the toolchain is pinned by [`rust-toolchain.toml`](rust-toolchain.toml);
  `rustup` installs it automatically on first build.
- **[DotSlash](https://dotslash-cli.com)** — required so hermetic tools under
  [`bin/`](bin/) (notably [`bin/protoc`](bin/protoc)) can download and run.
  Install it and ensure `dotslash` is on your `PATH` **before** building:

  ```sh
  cargo install dotslash
  # or: prebuilt packages — https://dotslash-cli.com/docs/installation/
  /usr/bin/env dotslash --help   # sanity check
  ```

- **protoc** — proto codegen resolves [`bin/protoc`](bin/protoc) via DotSlash,
  or falls back to a `protoc` on `PATH` / `$PROTOC`.
- macOS and Linux are supported build hosts; Windows builds are best-effort
  and not currently tested from this tree.

```sh
cargo run -p xai-grok-pager-bin              # build + launch the TUI
cargo build -p xai-grok-pager-bin --release  # release binary: target/release/xai-grok-pager
cargo check -p xai-grok-pager-bin            # fast validation
```

The binary artifact is named `xai-grok-pager`; official installs ship it as
`grok`. On first launch it opens your browser to authenticate — see the
[authentication guide](crates/codegen/xai-grok-pager/docs/user-guide/02-authentication.md).

If you build in a separate Cargo target directory, publish its debug binary with
`./scripts/publish-local-pager.sh /path/to/target/debug/xai-grok-pager`. The
script verifies the staged build and atomically updates `target/debug/xai-grok-pager`.
This avoids the cached code-signature failure that can occur when overwriting a
previously launched executable in place on macOS.

## Jaz coding console

Enter `/jaz` in a Grok Build session to open Jaz. Prompts ask the current Grok model
to write and run Python in an isolated CPython REPL (3.12+). The model sees each
cell's output before writing the next cell, and you can use the same variables
from `/jaz code`. The TUI shows the Python code as the model writes it, followed
by each cell's output or traceback and the final task result.
Jaz uses the active model's output limit. If generation reaches the limit, Jaz
asks for a shorter, complete cell within the current turn's budget. Only
completed cells are sent to the REPL.

Jaz discovers the interpreter from `JAZ_PYTHON` (absolute path), then
`python3.12`, `python3`, and well-known install locations. A non-empty
`JAZ_PYTHON` that is invalid fails instead of falling back. Jaz runs under
Seatbelt on macOS and requires Bubblewrap (`bwrap`) on Linux. Security keys
(`allowed_imports`, `allowed_read_paths`, `allowed_write_paths`,
`allowed_attributes`, `exec_timeout`, `allow_timeout_pragma`,
`exec_memory_limit`) are read from the `[jaz]` table of the effective config;
conflicting or invalid values refuse to start the worker.

```text
/jaz
/jaz code items = [2, 4, 6]
total: int <- Calculate the sum of items.
?total
/jaz steps
/jaz vars
/jaz exit
```

Use `/jaz <task>` to run a task from regular chat. In Jaz mode, enter `!` to
switch between prompts and raw Python. The latest prompt result is available as
`jaz_last` in Python and `?_` in the console. `/jaz clear` starts a fresh
conversation and preserves the Python namespace. `/jaz reset` clears both.

`/jaz load` lists saved Jaz sessions for the workspace. `/jaz load <session-id>`
shows the latest saved turn and binds a data snapshot as `prev`, `prev2`, and
so on. Add a turn number to select another turn. Grok saves these traces in its
session directory. Use `/jaz save off` to disable new Jaz trace records for the
current session. The Python namespace lives in the running worker process.

Jaz never offers host tools. Press `Ctrl+C` to cancel the current turn.
Cancelling during a Python cell restarts its REPL on the next evaluation.

The console follows the model and REPL design of
[Jaz 0.2.1](https://github.com/jaz-lang/jaz/tree/c603f5cc912458338f003c29929d5fdb5def1b04).
Model-facing prompts follow the Jaz templates
([`src/jaz/templates`](https://github.com/jaz-lang/jaz/tree/main/src/jaz/templates)),
adapted to the host's `finish`/`finish_json` result API and zero-tool surface.

## Documentation

Full online documentation is available at
[docs.x.ai/build/overview](https://docs.x.ai/build/overview).

The user guide ships with the pager crate:
[`crates/codegen/xai-grok-pager/docs/user-guide/`](crates/codegen/xai-grok-pager/docs/user-guide/)
— getting started, keyboard shortcuts, slash commands, configuration, theming,
MCP servers, skills, plugins, hooks, headless mode, sandboxing, and more.

## Repository layout

| Path | Contents |
|------|----------|
| `crates/codegen/xai-grok-pager-bin` | Composition-root package; builds the `xai-grok-pager` binary |
| `crates/codegen/xai-grok-pager` | The TUI: scrollback, prompt, modals, rendering |
| `crates/codegen/xai-grok-shell` | Agent runtime + leader/stdio/headless entry points |
| `crates/codegen/xai-grok-jaz` | Jaz model loop, isolated CPython worker, and budgets |
| `crates/codegen/xai-grok-tools` | Tool implementations (terminal, file edit, search, ...) |
| `crates/codegen/xai-grok-workspace` | Host filesystem, VCS, execution, checkpoints |
| `crates/codegen/...` | The rest of the CLI crate closure (config, MCP, markdown, sandbox, ...) |
| `crates/common/`, `crates/build/`, `prod/mc/` | Small shared leaf crates pulled in by the closure |
| `third_party/` | Vendored upstream source (Mermaid diagram stack) — see below |

> [!IMPORTANT]
> The root `Cargo.toml` (workspace members, dependency versions, lints,
> profiles) is **generated** — treat it as read-only. Prefer editing per-crate
> `Cargo.toml` files.

## Development

```sh
cargo check -p <crate>        # always target specific crates; full-workspace builds are slow
cargo test -p xai-grok-config # per-crate tests
cargo clippy -p <crate>       # lint config: clippy.toml at the repo root
cargo fmt --all               # rustfmt.toml at the repo root
```

## Contributing

> [!NOTE]
> External contributions are not accepted. See [`CONTRIBUTING.md`](CONTRIBUTING.md).

## License

First-party code in this repository is licensed under the **Apache License,
Version 2.0** — see [`LICENSE`](LICENSE).

Third-party and vendored code remains under its original licenses. See:

- [`THIRD-PARTY-NOTICES`](THIRD-PARTY-NOTICES) — crates.io / git dependencies,
  bundled UI themes, and **in-tree source ports** (including openai/codex and
  sst/opencode tool implementations)
- [`crates/codegen/xai-grok-tools/THIRD_PARTY_NOTICES.md`](crates/codegen/xai-grok-tools/THIRD_PARTY_NOTICES.md)
  — crate-local notice for the codex and opencode ports (license texts +
  Apache §4(b) change notice)
- [`third_party/NOTICE`](third_party/NOTICE) — vendored Mermaid-stack index
