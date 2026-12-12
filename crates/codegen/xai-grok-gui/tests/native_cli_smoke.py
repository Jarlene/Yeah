#!/usr/bin/env python3
"""Verify the Agent Desktop entry point in a built Grok executable."""

import argparse
import json
import os
from pathlib import Path
import platform
import subprocess
import tempfile


def smoke(binary):
    with tempfile.TemporaryDirectory(prefix="grok-native-desktop-") as directory:
        scratch = Path(directory).resolve()
        env = {
            key: value for key, value in os.environ.items()
            if not key.startswith("AGENT_DESKTOP_")
        }
        env.update(GROK_HOME=str(scratch / "grok"), AGENT_DESKTOP_HOME=str(scratch / "desktop"))

        def run(*argv, expected=0):
            result = subprocess.run(
                [str(binary), "desktop", *argv], cwd=scratch, env=env,
                stdin=subprocess.DEVNULL, capture_output=True, timeout=30,
                encoding="utf-8",
            )
            if result.returncode != expected:
                raise RuntimeError(f"{argv}: exit {result.returncode}\n{result.stdout}\n{result.stderr}")
            return result.stdout

        def data(*argv):
            envelope = json.loads(run(*argv))
            if not envelope["ok"]:
                raise RuntimeError(f"{argv}: {envelope}")
            return envelope["data"]

        helper = {
            "Darwin": "agent-desktop-macos-helper",
            "Linux": "agent-desktop-linux-clipboard-owner",
        }.get(platform.system())
        if helper and not binary.with_name(helper).is_file():
            raise RuntimeError(f"Missing helper beside Grok: {helper}")

        assert "snapshot" in run("--help")
        assert data("version")["version"] == "1.4.0"
        assert data("status")["platform"]
        for guide in ("desktop", "platform"):
            assert data("skills", "get", guide)["content"].strip()
        assert not json.loads(run("click", expected=2))["ok"]
        assert not json.loads(run("mcp", expected=2))["ok"]
        session = data("session", "start", "--no-trace")["session_id"]
        assert data("status", "--session", session)["session_id"] == session
        assert data("session", "end", session)["ended_at"]

    print("Grok native desktop version, status, skills, errors, and sessions verified")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("grok", type=Path)
    smoke(parser.parse_args().grok.resolve(strict=True))
