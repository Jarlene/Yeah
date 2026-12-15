# P2 Computer Hub contract (TASK-010)

Status: **defined, disabled in P0**. The Hub is a P2 transport for sharing a
Computer Host with a local or remote orchestrator. `enabledInP0` is always
`false`; no P0 tool, test or release gate may depend on a running Hub.

Upstream test IDs: `CTR-150`, `CTR-151`, `CTR-152`, `CTR-153`.

## Registration (CTR-150)

A registration carries exactly eight fields. Unknown fields are rejected by
the P2 schema rather than silently ignored.

| Field | Type | Rule |
|---|---|---|
| `server_id` | string | non-empty, stable server identity |
| `display_name` | string | non-empty, human readable |
| `transport` | `local` \| `remote_tls` | `remote_tls` requires a tenant |
| `tools` | string[] | non-empty, unique, must be registered desktop tools |
| `principal` | string | non-empty authenticated principal |
| `session` | string | non-empty desktop session id |
| `scopes` | string[] | non-empty, subset of the granted desktop scopes |
| `tenant` | string? | required for `remote_tls`, absent for local |

Isolation key: `(tenant.unwrap_or("local"), session)`. Two registrations with
different keys never share refs, snapshots or approvals.

## Remote session semantics (CTR-151)

`remote_tls` is only valid when all four semantics are declared:

| Concern | Contract |
|---|---|
| Authentication | mutual TLS; the principal is bound to the client certificate |
| Reconnect | at most 3 attempts, 500 ms backoff, resumable session |
| Isolation | `tenant`, `session`, `ref`, `snapshot` (cannot be relaxed) |
| Cancellation | propagate within 1000 ms, release within 3000 ms |

A remote registration without a tenant is rejected during validation, not at
first use.

## Local masking and multi-tenancy (CTR-152)

- Local registrations are masked under the literal tenant `local`.
- Tenant ids are never merged or aliased; `tenant-a` and `tenant-b` produce
  different isolation keys even when the session id matches.
- A remote registration that omits `tenant` fails closed with a
  `tenant: remote_tls requires a tenant` violation.
- Masking is applied before tool discovery, so one tenant cannot enumerate
  another tenant's tools.

## Metrics and trace (CTR-153)

The P2 metric names are frozen:

`registrations_total`, `active_sessions`, `rejected_registrations_total`,
`cancellations_total`.

P0 emits none of them and has no startup dependency on the Hub. Enabling the
Hub requires a contract change plus review, not a runtime flag flip.

## Implementation

`crates/codegen/xai-grok-gui/crates/xai-desktop-core/src/hub.rs` owns the registration type,
validation, isolation key and the frozen constants. The tests in that module
carry the upstream IDs and are run by `cargo test -p xai-desktop-core hub`.
