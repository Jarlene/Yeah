# JavaScript agent kernel

This crate implements the [Prime Agent REPL protocol](https://github.com/PrimeIntellect-ai/prime-agent/blob/main/prime-agent-runtime/src/rlm/repl.md)
with a persistent [JillClimb](../../../third_party/jillclimb/README.md) realm.
It runs without Python, Node.js or a separate JS service.

```sh
cargo run --locked -p xai-grok-code <<'EOF'
{"type":"execute","id":"a","code":"let x = 21; console.log('ready'); x * 2"}
{"type":"execute","id":"b","code":"_ + 1"}
{"type":"list_names","id":"names"}
{"type":"shutdown","id":"end"}
EOF
```

The two results are `42` and `43`. The handshake is
`{"event":"ready","protocol":3,"javascript":"JillClimb"}`.
Send one UTF-8 JSON object per line. Each cell produces zero or more
`stdout`, `stderr`, `display`, `host_request`, `result` or `error` events,
then one `done` event. A result carries a bounded JSON preview in `text`.
The actual JavaScript value remains available as `_`. A failed or interrupted
cell rolls back guest mutations. Already emitted events, file changes and
other host operations retain their effects.

## Host integration

Rust callers can pass an async buffered reader and writer to
`xai_grok_code::Runtime::default().serve(reader, writer).await`.
Each invocation creates a separate session. The protocol peer is trusted.
It controls snapshot paths even when guest file access is disabled.

A guest can call `host_request(data)` for a raw reply or
`rlm.host_request(type, payload)` for its unwrapped result.
A call pauses the interpreter while the transport keeps reading.
The host must authorize requests, including ones sent directly through
`__dispatch`. Respond with the exact request ID, independent of the cell ID.

```json
{"event":"host_request","id":"request-id","data":{"type":"rlm.list_subagents"}}
{"type":"host_reply","id":"request-id","data":{"status":"ok","result":{"subagents":[]}}}
```

For failures send `{"status":"error","error":"message"}` in `data`.
An `interrupt` targets the running or first queued cell, or a particular cell
when given its ID. Unknown and late replies are ignored. A single input line
is limited to 16 MiB, and each guest-to-host request to 256 Ki UTF-16 units.

| JavaScript surface | Execution |
| --- | --- |
| `console.log`, `console.error`, `emit({"text/plain":"hello"})` | Cell-tagged events |
| `rlm.spawn("inspect", {name:"reader"})`, `spawn_many`, `collect`, `list_subagents`, `delete_subagent`, `create_session`, `find_models`, `rename`, `progress_note`, `end_turn` | Host-owned sessions and child lifetimes. Batch launches issue requests sequentially. Children can run concurrently. |
| `rlm.session.messages`, `rlm.inbox.read`, `rlm.inbox.count`, `rlm.board` | Host transcript, inbox, posts, claims and votes |
| `mcp.list_tools`, `call_tool`, `status`, `reload`, `close`, inventory and search | The host owns MCP connections and implements the [mcp.* operations](src/prelude.js). Protocol `mcp_status` discovers servers concurrently with independent timeouts. |
| `bash("printf hello").wait()`, `bash.list()` | Host request of type `bash`, or local processes with `--allow-bash`. Local handles expose `poll`, `wait`, `tail`, `output` and `kill`. Protocol `bash_activity` addresses local handles only. |
| `files.read(path)`, `files.edit(path, old, replacement)`, `files.write(path, text)` | Host request of type `files`, or local UTF-8 files with `--allow-files`. Existing files require a read since the last external size or modification time change. |
| `rlm.harness` | Session-local prompt, memory, skill, subagent and factory records, search and refinement history |
| `rlm.factory` | Host validation, compilation, inputs and outputs. The kernel schedules single-entry subagent DAGs through `rlm.spawn` and `rlm.collect`. Poll `status` or `watch` to advance runs. |

Only enable local Bash or file access for trusted code. Both run with the
kernel's OS privileges. Bash can also write files directly. Shutdown terminates
local job groups. No shell state or process handles survive restart.

## State and compatibility

* Set `RLM_SESSION_DIR` or `Runtime::session_dir` to a directory dedicated
  to one session to persist harness records and factory runs between launches.
  Otherwise they live in memory. `factory_activity` supports graph, peek,
  library and node views alongside cells. Run, status, watch, stop and resume
  share the cell queue to serialize updates. Conditional transitions, loops,
  port bindings, foreach and autonomous background scheduling are outside
  the supported DAG subset.
* `snapshot` takes `path`, `manifest_path`, optional `max_bytes` and
  `max_variable_bytes`. `restore` takes `path` and loads data into a fresh
  realm. The portable format is a JSON object. It preserves ordinary JSON
  data with ASCII identifier names, restored as mutable bindings. Functions,
  accessors, cycles and oversized values are skipped. The manifest lists
  omissions. Oversized bindings stay live even when `prune_oversized` is set.
  Prototypes, aliases and Python pickle files are unsupported.
* JillClimb executes scripts and drains promise jobs. A standalone
  `await Promise.resolve(42)` works. Use an async function for multi-statement
  asynchronous code. The session uses JillClimb's bounded policy of 10 million
  fuel units and 64 MiB of metered live memory.

## Using the REPL without the agent

```rust
let mut js = xai_js_repl::Repl::new().await?;
js.eval("let n = 6").await?;
let checkpoint = js.snapshot().await?;
assert_eq!(js.eval("n *= 7").await?.value, 42);
js.restore(std::sync::Arc::new(checkpoint)).await?;
assert_eq!(js.eval("n").await?.value, 6);
```

Use `Repl::start(prelude)` and implement [Callback](../xai-js-repl/src/lib.rs)
for custom host functions. Native checkpoints preserve functions and object
identity within the trusted process. Use the same application and prelude
for the capture and restore. See [protocol tests](tests/protocol.rs) for
bidirectional examples and [factory tests](tests/factory.rs) for DAGs.

Run `cargo test --locked -p xai-grok-code -p xai-js-repl -p xai-grok-jaz`.
