#!/usr/bin/env python3
"""Exercise a locally built xai-grok-gui bundle and Grok's plugin loader."""

import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
from queue import Empty, Queue
import shutil
import subprocess
import tempfile
from threading import Thread


SERVER_NAME = "xai-grok-gui"
TIMEOUT = 30


def require(condition, message):
    if not condition:
        raise RuntimeError(message)


def run(args, cwd, env):
    result = subprocess.run(
        args, cwd=cwd, env=env, stdin=subprocess.DEVNULL, capture_output=True,
        text=True, encoding="utf-8", timeout=TIMEOUT,
    )
    require(result.returncode == 0,
            f"{args} exited with {result.returncode}\n{result.stdout}\n{result.stderr}")
    return result.stdout


class McpClient:
    def __init__(self, process):
        self.process = process
        self.next_id = 1
        self.lines = Queue()
        Thread(target=self.read_lines, daemon=True).start()

    def read_lines(self):
        try:
            for line in self.process.stdout:
                self.lines.put(line)
        finally:
            self.lines.put(None)

    def send(self, message):
        self.process.stdin.write(json.dumps({"jsonrpc": "2.0", **message}) + "\n")
        self.process.stdin.flush()

    def request(self, method, params=None):
        request_id = self.next_id
        self.next_id += 1
        message = {"id": request_id, "method": method}
        if params is not None:
            message["params"] = params
        self.send(message)
        try:
            line = self.lines.get(timeout=TIMEOUT)
        except Empty as exc:
            raise RuntimeError(f"MCP timed out replying to {method}") from exc
        require(line is not None, f"MCP closed stdout while replying to {method}")
        response = json.loads(line)
        require(response.get("jsonrpc") == "2.0" and response.get("id") == request_id,
                f"Unexpected response to {method}: {response}")
        return response

    def initialize(self):
        response = self.request("initialize", {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "grok-plugin-smoke", "version": "1"},
        })
        result = response.get("result", {})
        require(result.get("protocolVersion") == "2025-11-25"
                and "tools" in result.get("capabilities", {}),
                f"MCP tool negotiation failed: {response}")
        self.send({"method": "notifications/initialized"})

    def catalog(self):
        tools = self.request("tools/list")["result"]["tools"]
        schemas = {tool["name"]: tool["inputSchema"] for tool in tools}
        require(len(schemas) == len(tools), "MCP advertised duplicate tool names")
        return schemas

    def call(self, name, arguments=None):
        return self.request("tools/call", {"name": name, "arguments": arguments or {}})

    def data(self, name, arguments=None):
        response = self.call(name, arguments)
        result = response.get("result", {})
        envelope = result.get("structuredContent", {})
        require(result.get("isError") is False and envelope.get("ok") is True,
                f"{name} failed: {response}")
        return envelope["data"]


@contextmanager
def mcp_client(command, cwd, env):
    with tempfile.TemporaryFile() as errors, subprocess.Popen(
        command, cwd=cwd, env=env, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
        stderr=errors, text=True, encoding="utf-8",
    ) as process:
        try:
            client = McpClient(process)
            client.initialize()
            yield client
            process.stdin.close()
            require(process.wait(timeout=TIMEOUT) == 0,
                    f"MCP exited with {process.returncode}")
        except Exception as exc:
            if process.poll() is None:
                process.kill()
                process.wait(timeout=TIMEOUT)
            errors.seek(0)
            stderr = errors.read().decode("utf-8", errors="replace").strip()
            if stderr:
                raise RuntimeError(f"{exc}\nMCP stderr: {stderr}") from exc
            raise


def check_catalog(catalog):
    expected = {
        "desktop_batch", "desktop_click", "desktop_clipboard_set", "desktop_drag",
        "desktop_sandbox_exec", "desktop_screenshot", "desktop_session_end",
        "desktop_session_start", "desktop_skills_get", "desktop_snapshot", "desktop_status",
        "desktop_type", "desktop_version",
    }
    require(len(catalog) == 75 and expected <= catalog.keys(),
            f"Incomplete full MCP catalog: {len(catalog)} tools, missing {expected - catalog.keys()}")


def check_session(client, command, args, cwd, env):
    require(client.data("desktop_status")["platform"], "Missing platform information")
    session = client.data("desktop_session_start", {"no_trace": True})["session_id"]
    require(session, "No desktop session was created")
    with mcp_client([command, *args, "--session", session], cwd, env) as scoped:
        require(scoped.data("desktop_status")["session_id"] == session,
                "MCP did not enter the explicitly selected session")
        scoped.data("desktop_session_end")
    sessions = client.data("desktop_session_list")["sessions"]
    require(any(entry["session_id"] == session and entry["ended_at"] for entry in sessions),
            "MCP did not record the session as ended")


def check_grok(grok, bundle, cwd, env, catalog):
    run([grok, "plugin", "validate", str(bundle)], cwd, env)
    run([grok, "plugin", "install", "--trust", str(bundle)], cwd, env)
    report = json.loads(run([grok, "mcp", "doctor", "--json", SERVER_NAME], cwd, env))
    servers = report["servers"]
    require(len(servers) == 1, f"Expected one desktop server, found {servers}")
    server = servers[0]
    require(server["name"] == SERVER_NAME and server["source"] == f"plugin: {SERVER_NAME}"
            and server["transport"] == "stdio" and server["healthy"],
            f"Grok did not connect to the installed plugin over stdio: {server}")
    passed = {check["label"] for check in server["checks"] if check["passed"]}
    require({"handshake OK", f"{len(catalog)} tools discovered"} <= passed,
            f"Grok did not admit the full configured catalog: {server['checks']}")


def smoke(grok, bundle):
    config = json.loads((bundle / ".mcp.json").read_text(encoding="utf-8"))
    server = config["mcpServers"][SERVER_NAME]
    command = server["command"].replace("${GROK_PLUGIN_ROOT}", str(bundle))
    args = server["args"]
    executable = Path(command)
    require(executable.is_file() and bundle in executable.resolve().parents,
            f"The MCP executable must be packaged inside the bundle: {executable}")
    require(args in (["mcp"], ["mcp", "--headed"]), f"Unknown desktop profile: {args}")

    with tempfile.TemporaryDirectory(prefix="grok gui smoke ") as scratch:
        cwd = Path(scratch).resolve()
        env = {key: value for key, value in os.environ.items() if not key.startswith("AGENT_DESKTOP_")}
        env["GROK_HOME"] = str(cwd / "grok")
        env["AGENT_DESKTOP_HOME"] = str(cwd / "desktop")
        with mcp_client([command, *args], cwd, env) as client:
            catalog = client.catalog()
            check_catalog(catalog)
            require(client.data("desktop_version")["version"], "Missing desktop implementation version")
            for skill in ("desktop", "platform"):
                require(client.data("desktop_skills_get", {"name": skill})["content"].strip(),
                        f"Missing embedded {skill} skill")
            require(client.call("desktop_tool_does_not_exist").get("error", {}).get("code") == -32602,
                    "Malformed tool call did not receive a JSON-RPC error")
            check_session(client, command, args, cwd, env)

        check_grok(grok, bundle, cwd, env, catalog)

    print(f"Verified Grok plugin startup and all {len(catalog)} configured MCP tools")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bundle", type=Path, help="Path to the built plugin directory")
    parser.add_argument("--grok", default=shutil.which("grok"), help="Path to the Grok Build executable")
    args = parser.parse_args()
    if not args.grok:
        parser.error("Grok Build is required. Pass --grok /path/to/grok.")
    smoke(str(Path(args.grok).resolve()), args.bundle.resolve())


if __name__ == "__main__":
    main()
