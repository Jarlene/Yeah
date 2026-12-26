# Jaz on JillClimb

This crate implements the core [Jaz agent loop](https://github.com/jaz-lang/jaz/tree/c603f5cc912458338f003c29929d5fdb5def1b04/src/jaz)
in Rust. The model writes JavaScript. [JillClimb](../../../third_party/jillclimb/README.md)
runs each cell in a persistent realm, and the model sees outputs and errors
before it writes the next one. A successful call returns a JSON value.

## Choose an entry point

| Entry | State | How the model finishes |
| --- | --- | --- |
| `/jaz` or `Session::prompt` | One realm per persistent console. Manual cells use `/jaz code` or `Session::eval`. | A final `finish(value)` call. The latest prompt result is available as `jaz_last`. |
| `/jaz invoke`, Rust `invoke` or `ainvoke` | A fresh realm for each invocation. Children also get fresh realms. | A final top-level `return value` statement. A final top-level `throw` reports failure. |

Try `/jaz invoke {"task":"sum the amounts","amounts":[3,4,5]}` in Yeah.
Plain text after `/jaz invoke` becomes the `task` input. Use `/jaz steps` to
inspect execution. The independent call leaves the console's variables and
last result unchanged.

The [Shell adapter](../xai-grok-shell/src/session/acp_session_impl/jaz.rs)
runs console prompts and independent requests through the same
[agent loop](../xai-grok-shell/src/session/acp_session_impl/turn.rs) as chat.
Each `Turn::step` requests one reply and executes at most one complete script.
Manual cells do not sample unless they request a child. Model traffic uses
the active session's provider, credentials, sampling gate and usage ledger.
The main chat transcript and generated JavaScript stay separate. A complete Markdown code block with a JS or JavaScript tag is unwrapped before parsing. Template literals are preserved. A truncated response never executes. The console can ask
for a smaller script within its budget. The independent SDK call fails on
truncation.

## Use session context and native agents

The root receives workspace information, project instructions, the skills
catalog and the body of an explicitly invoked skill. In Jaz mode, enter
`/skill-name arguments`. For a fresh realm, use `/jaz invoke /skill-name arguments`.
The active model's context budget limits the request history. Trimming history
leaves live JS variables intact. Children receive their inputs and shared SDK
scope without the root's skill prompt or chat history.

When the session exposes Task, use
`subagent({prompt: "Identify the test command", description: "Check tests"}).text`
in a root cell. The native coordinator applies the session's agent and tool
policies. The caller waits for the report and cancels the task on interruption.
A native task has its own context and cannot read JS variables. Only `prompt`
and optional `description` are accepted. The `subagent` name is reserved and
cannot be passed to child realms. Native tasks can perform external actions
that a JS rollback cannot undo.

## Run an offline model

The mock supplies the response. The real JavaScript engine evaluates it.

```rust
use serde_json::json;
use xai_grok_jaz::{
    Config, Invocation, ValueType, invoke,
    hooks::{IterationLimit, ReturnType}, llm::MockLLM,
};

let model = MockLLM::new(|_| "return numbers.reduce((a,b) => a + b, 0)");
let call = Invocation::new(json!({"numbers": [20, 22]}))
    .config(Config::new(model))
    .hook(IterationLimit::new(3))
    .hook(ReturnType::new(ValueType::Integer));
assert_eq!(invoke(call).unwrap(), 42);
```

Use `ainvoke(call).await` inside Tokio. The blocking `invoke` entry point
creates a current-thread runtime and rejects calls made inside Tokio.
For another model, implement `llm::BaseLLM::query`. A host with its own
model and tools can implement [Host](src/lib.rs) and call
`invoke_with_host(inputs, host, cancellation_token)`.

## Pass data, tools and child tasks

Give `Invocation::new` a JSON object. Choose valid ASCII JavaScript
identifiers for keys. Avoid reserved words, double-underscore prefixes and
built-in helper names. The runtime binds named inputs as constants. Object
properties remain mutable inside that realm. A prompt may show an abbreviated
input while the code operates on the complete bound value.

`configure` sets process defaults. `ConfigOverride::run` and `run_async`
establish a task-local configuration. A model supplied to `Invocation::config`
handles the root. Children use the enclosing model when present, otherwise
they reuse the root model. Pass selected data explicitly or use `scope` to
make named values available to descendants. An input that collides with a
scoped name fails before sampling.

```rust
use serde_json::json;
use xai_grok_jaz::{ConfigOverride, Invocation, invoke, llm::MockLLM, scope};

let children = ConfigOverride::new().llm(MockLLM::new(|_| "return n * factor"));
let parent = ConfigOverride::new().llm(MockLLM::new(|_| "return invoke({n: 6})"));
let answer = children.run(|| {
    scope(json!({"factor": 7}))?.run(|| invoke(Invocation::new(json!({})).config(parent)))
}).unwrap();
assert_eq!(answer, 42);
```

The following are **separate** example responses from an SDK model.

```js
return await ainvoke(jaz.hooks.IterationLimit(2), jaz.hooks.ReturnType("integer"), {n: 21})
```

```js
return await gather(ainvoke({n: 1}), ainvoke({n: 2}))
```

`gather` submits a batch to the Rust host. Up to four siblings run
concurrently and results keep input order. Console code can use
`invoke("task", inputs, toolNames)` or `invoke_parallel([{task, inputs}])`.
Children inherit the parent's tool grant or a subset. An empty list passes
no tools.

Bind an async Rust callback with `ToolSpec::bind` and register it with
`Invocation::tool`. JavaScript calls it as `tool(name, args)`. The callback
receives a JSON object and returns `Result<Value, String>`. The host must
validate arguments and enforce its own authorization before side effects.
The [bridge](src/bridge.rs) checks tool grants even for raw dispatch requests.
The guest has no Node.js globals, module loader, direct file API or network
client. Each realm runs on a Rust thread in the host process. Use an external
isolation boundary when process isolation is required.

For read-only context queries, `rlm(task, text)` starts a separate realm
with search, read and recursive subrange operations. [Citation validation](src/rlm.rs)
checks absolute chunk IDs against chunks read by the current query or cited
by its children. The returned evidence contains original text.

## Control execution

By default each invocation gets 12 iterations. The root and descendants
share 24 model requests, 24 tool calls and a one-hour deadline. The default
`Limits::depth` allows three nested levels below the root. Rust
`RecursionLimit::new(1)` counts the root as level one and disallows children.

- Set `Config::limits` or `ConfigOverride::limits` to bound a run. A nested
  override may only tighten an enclosing limit.
- Attach `ReturnType`, `IterationLimit` or a custom `Hook` with
  `Invocation::hook` for local checks. Implement `Hook::validate_return`
  for business rules and `Hook::on_event` for observation.
- Use `with_hooks(vec![...])` and its `run` or `run_async` method to apply
  hooks across the tree. Share an `Arc<BudgetPool>` across roots to cap
  combined model and tool calls. `BudgetPool::new(model_calls, tool_calls)`
  reserves a slot before dispatch. A model cannot recover spent calls by
  catching a JavaScript exception.
- Pass a cancellation token with `Invocation::cancel_token` to stop a run.

## Cell semantics and recovery

The [execution loop](src/runtime.rs) keeps successful declarations between
cells. `_` holds the previous non-undefined expression result. Read earlier
turns through `__history__` entries with `llm_response`, `repl_output` and
`repl_exception`. History and display previews are bounded.

The [cell parser](src/cell.rs) recognizes a final top-level completion
statement. Use a separate SDK cell to return after printing. Put
`await` on a final expression such as `return await ainvoke({...})`.
For conditional completion, compute the value first and return it at
the end of the script. Ordinary function bodies retain JavaScript's own
return semantics.

The engine rolls back a failed script's changes to its realm. A completed
script whose result fails a return check keeps its calculations, and the
model gets a validation error for the next iteration. Neither case reverses
completed host operations. Inspect the tool outcome before repeating writes.

For a live Rust `Session`, `snapshot().await` replaces that session's
in-memory checkpoint. `restore().await` restores its JavaScript state, history
and last result. Restoring cannot refund calls or undo host actions.
`/jaz load` reads data from a saved trace. It never resumes a live realm.

## Compatibility with Jaz

| Area | Status | Boundary |
| --- | --- | --- |
| Model, code, observation loop | Supported | Named data, callable tools, return validation, nested invocations and per-tree budgets. |
| Runtime and prompts | Different | JillClimb scripts and [JavaScript templates](templates/). Python syntax, imports and object identity do not transfer. |
| Values | Different | JSON across realms. Return up to 32 KiB. Return ordinary data objects and dense arrays. Encode integers outside the JavaScript safe range as strings. Unsupported values fail strict export. |
| Recovery | Different | Ordinary script failures roll back guest mutations. Errors available to the model are text. |
| Hooks and tracing | Partial | Observers, validators, resource limits and Yeah traces. The full upstream event/effect API, replay and tracing integrations are unsupported. |
| Providers and storage | Unsupported in this SDK | Supply a host or model implementation. No standalone provider catalog, credential store, pricing service or file-access hooks. |

## Verify

Run the [SDK integration tests](tests/sdk.rs) from the workspace root. They
script the model and exercise the real engine, including correction,
scope isolation, asynchronous tool calls and shared budgets.

```sh
cargo test --locked -p xai-js-repl -p xai-grok-jaz
cargo test --locked -p xai-grok-shell --lib jaz
```

The [sampler test](../xai-grok-shell/src/session/acp_session_impl/jaz.rs)
uses a loopback server. The [terminal tests](../xai-grok-pager-pty-harness/tests/pty_e2e/jaz_mode.rs)
need the pager and terminal harness. Both groups require explicit opt-in.

```sh
cargo test --locked -p xai-grok-shell --lib jaz_agent_loop -- --ignored
cargo test --locked -p xai-grok-pager-pty-harness --test pty_e2e_shell_tools jaz_mode:: -- --ignored --test-threads=1
```
