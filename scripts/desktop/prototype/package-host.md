# Host/helper packaging preflight (TASK-005)

Upstream IDs: `E-08 前提验证-02`, `PKG-001 预检`.

Run:

```bash
scripts/desktop/prototype/package-host.sh
```

The script:

1. builds or reuses the pinned vendored `agent-desktop` v1.4.0 helper;
2. creates a real `CosComputerUse.app` bundle with an `Info.plist`;
3. runs `codesign --force --sign -` (ad-hoc), then `codesign --verify`,
   `codesign --display` and `spctl --assess`, recording each return code;
4. records the helper SHA-256.

## What the result means

| Row | Meaning |
|---|---|
| `codesign --verify` | proves the bundle is internally consistent |
| `codesign_display` authority `adhoc` | proves it is **not** Developer ID signed |
| `spctl --assess` | expected to reject an ad-hoc, non-notarized app |
| `release_signature` / `release_notarization` | always `not_run` here |
| Windows `.exe` + `signtool verify` | `not_run` on this macOS runner |
| Linux ELF + `gpg --verify` | `not_run` on this macOS runner |

The preflight passes (E-08-02) because packaging and signature verification
were actually executed and their return codes captured. It is explicitly not
release-gate evidence.
