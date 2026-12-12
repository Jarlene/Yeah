# Privacy disclosure

Upstream ids: `CTR-180`, `PKG-011`, `PKG-012`, `IT-170`, `IT-171`, `CT-006`.

This disclosure has four mandatory parts: what is **collected**, where it is
**stored**, how long it is **retained**, and how it is **deleted**. Storage is
local by default.

## Collection

Screenshots, accessibility trees, clipboard content, and action results are
collected only while a desktop tool call is in flight. No background capture
and no background polling of the clipboard or the screen take place.

## Storage

Data stays on the local machine under the state root: session snapshots, the
audit log and the structured trace log. Nothing is uploaded by default.

## Retention

Snapshots are pruned to the newest 96 per session (128 while the session is
open). Audit and trace logs rotate and are kept for 14 days unless the
operator configures otherwise.

## Deletion

`desktop state reset` removes the state root. Deleting the state root
directory removes every artifact, including snapshots, audit and trace.

## Localization and time

Messages are English-first with `zh` and `ja` translations; error codes are
never translated. Timestamps are emitted as ISO-8601 UTC (`…Z`). Non-ASCII
paths round-trip as UTF-8 without lossy replacement. See
`crates/codegen/xai-grok-gui/crates/xai-desktop-core/src/i18n.rs`.

## Overseas baseline self-check

| Id | Requirement | Owner | Tracking | Met |
|---|---|---|---|---|
| OB-1 | No upload without explicit opt-in | desktop-privacy | this document | yes |
| OB-2 | Local-only default storage | desktop-privacy | this document | yes |
| OB-3 | Signed and notarized macOS artifact | desktop-release | TASK-064 | no (not run) |
| OB-4 | SBOM attached to the release | desktop-release | TASK-066 | no (not run) |

Unmet items remain tracked; they do not silently pass the release gate.
