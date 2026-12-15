# Frozen golden files (TASK-016)

`core-tools.json` pins the 15 core tools (CTR-070) and `errors.json` pins the
18 upstream error codes plus the 7 Grok extensions (CTR-073).

These files are intentionally data-only. They may only change together with a
contract change note and review; editing them to make a test pass is
forbidden. `golden/mod.rs` asserts that the registry and error catalogue match
the files exactly, including count, membership and the frozen kind/namespace.
