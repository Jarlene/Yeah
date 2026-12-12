# Host/helper packaging preflight (TASK-005)

Upstream IDs: `E-08 前提验证-02`, `PKG-001 预检`.

Run:

```bash
crates/codegen/xai-grok-gui/scripts/desktop/prototype/package-host.sh
```

The script:

1. builds or reuses the pinned vendored `agent-desktop` v1.4.0 helper;
2. creates a real `CosComputerUse.app` bundle with an `Info.plist`;
3. runs `codesign --force --sign -` (ad-hoc), then `codesign --verify`,
   `codesign --display` and `spctl --assess`, recording each return code;
4. downloads the published `agent-desktop@1.4.0` npm tarball, verifies its
   SHA-256, and verifies the Windows `.exe` and Linux ELF against the
   per-binary `.sha256` files shipped in that tarball;
5. packages a Windows layout (`CosComputerUse-win32-x64/CosComputerUse.exe`)
   and a Linux layout (`CosComputerUse-linux-x64/bin/agent-desktop`);
6. signs the Windows binary with a self-signed Authenticode certificate and
   verifies it with `osslsigncode`, then signs the Linux ELF with an ephemeral
   GPG key and verifies it with `gpg --verify`, recording each return code;
7. records the helper SHA-256 for every layout.

If `osslsigncode` or `gpg` is missing, the corresponding preflight rows are
recorded as `rc=127`; packaging still completes, but TASK-005 must not be
marked DONE without the verification rows.

## What the result means

| Row | Meaning |
|---|---|
| `codesign --verify` | proves the bundle is internally consistent |
| `codesign_display` authority `adhoc` | proves it is **not** Developer ID signed |
| `spctl --assess` | expected to reject an ad-hoc, non-notarized app |
| `osslsigncode_verify` | proves the Windows PE signature is present and intact |
| `signtool_verify` | `not_run rc=127` on this macOS runner (Windows-only tool) |
| `gpg_verify` | proves the Linux ELF detached signature is intact |
| `release_signature` / `release_notarization` | always `not_run` here |
| `windows_release_signature` / `linux_release_signature` | always `not_run` (prototype keys only) |

The preflight passes (E-08-02) because packaging and signature verification
were actually executed and their return codes captured. It is explicitly not
release-gate evidence.

## Windows/Linux provenance

The Windows and Linux binaries are the publisher's v1.4.0 npm artifacts, not a
from-source cross-build on this runner. The tarball hash
`32dd409726a6e7e2fa697e21cadd9f1801b097711161172a5674026820d3dc13` and the
per-binary hashes are printed in the log; a mismatch aborts the script.
