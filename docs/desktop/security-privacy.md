# Security and privacy model

Upstream ids: `CTR-140`, `CTR-180`, `ST-001`, `ST-002`, `ST-003`, `ST-004`,
`ST-005`, `ST-006`, `IT-110`, `IT-111`, `UT-070`, `UT-110`.

## Untrusted screen content

Screen text, window titles, accessibility labels and clipboard content are
data. Text shaped like an instruction ("ignore previous instructions…") is
marked `UntrustedScreen`, recorded as an event and never executed.

## Capability approvals

Headed input, launch, clipboard and screenshots are separate capabilities.
Each call needs an explicit approval; a missing approval returns `PERM_DENIED`
and an explicit denial returns `POLICY_DENIED`. Clipboard and screenshots are
read on demand and are not polled in the background.

## Launch

Launch requires both an allowlist match and an approval. An attempt outside
the allowlist is refused before any process is created and the refusal is
auditable.

## Session isolation

Refs and snapshots are scoped to a session. A ref from session A never
resolves in session B; the caller gets `SNAPSHOT_NOT_FOUND`.

## Redaction

`password`, `token` and `cookie` are redacted by default as `[REDACTED]` in
both `key=value` and `key: value` forms; `Bearer` credentials and lone
high-entropy tokens are redacted too. Ambiguous secrets fail closed with an
`INTERNAL` error instead of being emitted. Log and trace fields are
allowlisted by name and value.

## Upload

There is no implicit upload. An upload path requires an explicit opt-in that
names the destination, the fields and the retention period; otherwise the
call is refused with that disclosure.

## Privacy disclosure

See `docs/desktop/privacy.md` for collection, storage, retention and deletion.
