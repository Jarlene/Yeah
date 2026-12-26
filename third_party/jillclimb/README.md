# JillClimb for the shared JavaScript REPL

This is the native Rust JavaScript engine from
[openai/jillclimb at 0ebfe1cd](https://github.com/openai/jillclimb/tree/0ebfe1cd020ea3e119eb54b6032e7ad606cece77).
See [LICENSE](LICENSE), [NOTICE](NOTICE) and the accompanying `LICENSE-*` files.

[The Rust host](../../crates/codegen/xai-js-repl/src/native.rs) uses
`jillclimb::compile`, `Realm`, local storage and the snapshot codec directly.
Each REPL uses `Policy::bounded()` (10 million fuel units over the realm's
lifetime and 64 MiB of metered live memory). This is an in-process interpreter.
A snapshot restores guest state after a failed cell. Host operations run
synchronously from the guest's perspective and retain their effects.

## Source layout and updates

The upstream build uses Bazel. The 476 local Cargo packages under `crates/`
are the transitive dependencies and roots of `//jillclimb`,
`//host/lib/local_storage` and `//bin/snapshot_codec`. Their Rust entry
files are unchanged. Versions are local placeholders, pinned by the Git
revision above. Normal builds need neither Bazel nor a JavaScript runtime.

To update, check out the new upstream revision and follow its
[`build/cargo.bzl`](https://github.com/openai/jillclimb/blob/0ebfe1cd020ea3e119eb54b6032e7ad606cece77/build/cargo.bzl)
export layout. Include the two host libraries and the snapshot derive macro.
Copy each target's source and compile-time inputs, including tables produced
by upstream generator rules with the pinned Unicode, CLDR and IANA data.
Use relative path dependencies and standalone package metadata with
`publish = false`. Refresh the license files, revision and Cargo.lock.
Run `cargo test -p xai-js-repl -p xai-grok-jaz` and `cargo run -p xai-grok-jaz --example jaz_smoke`.
