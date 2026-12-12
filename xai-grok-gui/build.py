#!/usr/bin/env python3
"""Build an installable Grok plugin from the imported Rust sources."""

import argparse
import json
import os
from pathlib import Path
import platform
import shutil
import subprocess
import tempfile


ROOT = Path(__file__).resolve().parent
UPSTREAM = ROOT / "third_party" / "agent-desktop"
PLUGIN = ROOT / "plugin"
SERVER = "xai-grok-gui"


def build_binaries(target_dir, profile):
    system = platform.system()
    helpers = {
        "Darwin": ("agent-desktop-macos", "agent-desktop-macos-helper"),
        "Linux": ("agent-desktop-linux", "agent-desktop-linux-clipboard-owner"),
        "Windows": None,
    }
    if system not in helpers:
        raise SystemExit(f"Unsupported desktop platform: {system}")

    command = [
        "cargo", "build", "--locked", "--profile", profile,
        "--target-dir", str(target_dir),
        "-p", "agent-desktop", "--bin", "agent-desktop",
    ]
    names = ["agent-desktop"]
    if helper := helpers[system]:
        package, executable = helper
        command.extend(["-p", package, "--bin", executable])
        names.append(executable)

    subprocess.run(command, cwd=UPSTREAM, check=True)
    suffix = ".exe" if system == "Windows" else ""
    profile_dir = "debug" if profile == "dev" else profile
    binaries = [target_dir / profile_dir / f"{name}{suffix}" for name in names]
    for binary in binaries:
        if not binary.is_file():
            raise SystemExit(f"Build artifact missing: {binary}")
    return binaries


def assemble_plugin(binaries, destination, headed):
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=destination.parent) as temp:
        staged = Path(temp) / SERVER
        shutil.copytree(PLUGIN, staged)
        (staged / "bin").mkdir()
        for binary in binaries:
            shutil.copy2(binary, staged / "bin" / binary.name)
        for document in ("LICENSE", "NOTICE", "SOURCE.md"):
            shutil.copy2(UPSTREAM / document, staged / document)

        config = {
            "mcpServers": {
                SERVER: {
                    "command": "${GROK_PLUGIN_ROOT}/bin/" + binaries[0].name,
                    "args": ["mcp", "--headed"] if headed else ["mcp"],
                }
            }
        }
        (staged / ".mcp.json").write_text(json.dumps(config, indent=2) + "\n", encoding="utf-8")
        if not destination.exists():
            staged.rename(destination)
            return

        # Local plugin installs link to this path. Replace files in place so
        # existing installs keep working on the next server start.
        for source in sorted(staged.rglob("*")):
            target = destination / source.relative_to(staged)
            if source.is_dir():
                target.mkdir(exist_ok=True)
            else:
                os.replace(source, target)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--profile", choices=("dev", "ci", "release"), default="release")
    parser.add_argument("--target-dir", type=Path, default=UPSTREAM / "target")
    parser.add_argument("--headed", action="store_true", help="Build a profile that permits physical desktop input.")
    args = parser.parse_args()
    variant = "headed" if args.headed else "desktop"
    destination = ROOT / "dist" / variant / SERVER
    binaries = build_binaries(args.target_dir.resolve(), args.profile)
    assemble_plugin(binaries, destination, args.headed)
    print(destination)


if __name__ == "__main__":
    main()
