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

Use `/jaz` to work with the model in a persistent JavaScript session. For an
independent task, use `/jaz invoke` with plain text or named JSON inputs.
Both run through Yeah's agent loop with the active model and tool approvals.
In Jaz mode, enter `/skill-name arguments` to run an available skill.
Use `invoke()` for isolated JavaScript calculations. If the session enables
Task, `/jaz code subagent({prompt: "Summarize the project layout"}).text`
waits for a native subagent's report.
The [Rust SDK](crates/codegen/xai-grok-jaz/README.md) also runs offline with
a scripted model.

```text
/jaz
/jaz code let items = [2, 4, 6];
total: int <- Calculate the sum of items.
?total
/jaz invoke {"task":"sum the amounts","amounts":[3,4,5]}
?_
/jaz steps
/jaz vars
/jaz exit
```

The first task captures the integer 12 as `total` and `jaz_last`. The
independent call gets a fresh JavaScript realm. It returns its own result
without changing those bindings, so `?_` still shows 12.

| Command | What it does |
| --- | --- |
| `/jaz <task>` | Send a prompt from regular chat using the persistent realm. |
| `/jaz js` and `/jaz prompt` | Choose JavaScript or prompt input. Enter `!` alone to toggle. |
| `/jaz code <script>` | Run a cell directly. A script can ask the model for help by calling a child. |
| `/jaz vars`, `?name`, `/jaz steps` | Inspect bindings, a variable or recent execution steps. |
| `/jaz clear` | Clear the Jaz conversation and cell history, keeping live variables. |
| `/jaz reset` | Discard the realm, variables, captures and history. |
| `/jaz exit` | Leave Jaz mode. |

`/jaz load` lists saved sessions for the workspace. Use
`/jaz load <session-id> [turn]` to inspect a saved turn and bind a data
snapshot as `prev`, `prev2`, and so on. Loading does not execute saved code.
Use `/jaz save off` to stop saving new Jaz traces for this session.

### JavaScript helpers

The model and manual cells share the console's variables. Declare a
top-level `let` or `const` once. Assign to an existing mutable binding on
later turns. The console uses a final `finish(value)` call. Independent
SDK tasks use a final top-level `return value` statement.

```js
let answer = invoke("Double seed", {seed: 21});
let check = invoke("Calculate 6 * 7", {}, []);
let results = invoke_parallel([
    {task: "Compute 2 + 2", inputs: {}},
    {task: "Compute 3 + 3", inputs: {}}
]);
```

Each child has its own realm. It can use the parent's granted tools or a
subset supplied as the third argument to `invoke`. An empty list grants
none. Call a listed tool with `tool(name, args)` and a JSON object. A batch
runs up to four siblings concurrently and returns results in input order.
Return JSON up to 32 KiB. Use decimal strings for large integers.

### Recursive context queries (RLM)

```text
/jaz code let report = rlm("Which endpoint failed?", "GET /health 200\nGET /cart 503");
/jaz code console.log(JSON.stringify(report.evidence))
```

The query runs in a separate realm with read-only access to the supplied
text. The [context reader](crates/codegen/xai-grok-jaz/src/rlm.rs) splits it
into UTF-8 chunks of up to 2 KiB. The model can search for matching IDs,
read a chunk or delegate a subrange with `tool("recurse", {task, start, end})`.
Chunk IDs are absolute and the end index is exclusive. For a result such
as `finish({answer: "GET /cart", citations: [0]})`, the host checks that the
realm read chunk 0 or a child cited it. The host attaches the original text
as `evidence`. Check the answer against that evidence.

### Execution and recovery

Jaz and the [agent kernel](crates/codegen/xai-grok-code/README.md) share the
[JavaScript REPL](crates/codegen/xai-js-repl/src/lib.rs). Cargo builds
[JillClimb](third_party/jillclimb/README.md) from vendored Rust sources.
Each realm runs on a thread in the application process. No Python or Node.js
runtime is required. Guest scripts have no direct filesystem or network API.
The host checks every tool request.

Press `Ctrl+C` to cancel the current turn. Interrupting a running cell
invalidates its realm. Ordinary JavaScript errors roll back that cell's
changes to JavaScript state. Completed tool operations, such as file edits,
survive rollback. Check their status before repeating a write. Truncated
model responses never execute.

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
| `crates/codegen/xai-js-repl` | Shared JillClimb JavaScript REPL |
| `crates/codegen/xai-grok-code` | Prime Agent protocol v3 kernel for JavaScript |
| `crates/codegen/xai-grok-jaz` | Jaz and recursive context queries |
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
