#!/usr/bin/env python3
"""Build Grok with native computer use and its desktop helper for this OS."""

import argparse
import json
import os
from pathlib import Path
import platform
import subprocess
import sys


WORKSPACE = Path(__file__).resolve().parents[3]
HELPERS = {
    "Darwin": ("agent-desktop-macos", "agent-desktop-macos-helper"),
    "Linux": ("agent-desktop-linux", "agent-desktop-linux-clipboard-owner"),
    "Windows": None,
}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--profile", choices=("dev", "release"), default="release")
    parser.add_argument("--target-dir", type=Path)
    args = parser.parse_args()
    system = platform.system()
    if system not in HELPERS:
        parser.error(f"Unsupported desktop platform: {system}")

    target_dir = args.target_dir or Path(os.environ.get("CARGO_TARGET_DIR", WORKSPACE / "target"))
    command = [
        "cargo", "build", "--locked", "--profile", args.profile,
        "--target-dir", str(target_dir.resolve()),
        "-p", "xai-grok-pager-bin", "--bin", "xai-grok-pager",
        "--message-format", "json-render-diagnostics",
    ]
    if helper := HELPERS[system]:
        package, binary = helper
        command.extend(["-p", package, "--bin", binary])

    # Cargo reports the executable path for the chosen profile.
    executables = {}
    with subprocess.Popen(command, cwd=WORKSPACE, stdout=subprocess.PIPE,
                          text=True, encoding="utf-8") as cargo:
        for line in cargo.stdout:
            message = json.loads(line)
            if message["reason"] == "compiler-message":
                sys.stderr.write(message["message"].get("rendered") or "")
            elif message["reason"] == "compiler-artifact" and message.get("executable"):
                executables[message["target"]["name"]] = Path(message["executable"])
        if status := cargo.wait():
            raise SystemExit(status)

    grok = executables.get("xai-grok-pager")
    if not grok or not grok.is_file():
        raise SystemExit("Cargo did not produce the Grok executable.")
    if helper:
        artifact = executables.get(helper[1])
        if not artifact or not artifact.is_file() or artifact.parent != grok.parent:
            raise SystemExit("Cargo did not place the desktop helper beside Grok.")
    print(grok)


if __name__ == "__main__":
    main()
