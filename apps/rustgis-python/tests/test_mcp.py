"""The package's ``rustgis-mcp`` command: the MCP server ``rustgis-cli mcp`` runs."""

import json
import os
import shutil
import signal
import subprocess
import sys
import sysconfig

import pytest

import rustgis

INITIALIZE = {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
    "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}}}
INITIALIZED = {"jsonrpc": "2.0", "method": "notifications/initialized"}


def start(*args, cwd=None):
    """``rustgis-mcp`` as installed with the package, as an agent starts it."""
    command = shutil.which("rustgis-mcp", path=sysconfig.get_path("scripts")) or shutil.which("rustgis-mcp")
    assert command, "the package installs a rustgis-mcp command"
    return subprocess.Popen(
        [command, "--no-plugins", "--worldview", "default", *args],
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, cwd=cwd,
    )


def send(server, *messages):
    for message in messages:
        server.stdin.write(json.dumps(message) + "\n")
    server.stdin.flush()


def reply(server):
    return json.loads(server.stdout.readline())


def test_rustgis_mcp_serves_the_tools_on_standard_input_and_output():
    server = start("--sample")
    send(server, INITIALIZE, INITIALIZED, {"jsonrpc": "2.0", "id": 2, "method": "tools/list"})
    hello = reply(server)
    assert hello["id"] == 1 and hello["result"]["serverInfo"]["name"] == "rustgis", hello
    tools = reply(server)
    assert tools["id"] == 2, tools
    assert "run_command" in [t["name"] for t in tools["result"]["tools"]], tools
    out, err = server.communicate(timeout=60)
    assert server.returncode == 0, err
    assert out == ""
    assert "MCP server ready (" in err and "access: ask" in err, err


def test_rustgis_mcp_takes_the_command_lines_checks():
    server = start("--yes", "--access", "full")
    _, err = server.communicate(timeout=60)
    assert server.returncode != 0
    assert "choose either --yes or --access" in err, err


@pytest.mark.skipif(sys.platform == "win32", reason="Ctrl+C reaches a console, not a pipe; the Unix runners send SIGINT")
def test_rustgis_mcp_saves_on_ctrl_c_with_save(tmp_path):
    (tmp_path / "records.geojson").write_text(json.dumps({"type": "FeatureCollection", "features": [
        {"type": "Feature", "properties": {}, "geometry": {"type": "Point", "coordinates": [0, 0]}}]}))
    server = start("--data", "records.geojson", "--save", "out.rgis", cwd=tmp_path)
    rename = {"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "run_command", "arguments": {
        "command": "layer.rename", "params": {"layer": "records", "name": "Renamed records"}}}}
    send(server, INITIALIZE, INITIALIZED, rename)
    assert reply(server)["id"] == 1
    renamed = reply(server)
    assert renamed["id"] == 2 and not renamed["result"].get("isError"), renamed
    # Standard input stays open: the signal alone stops the server, which saves first. Python's
    # own Ctrl+C handler would leave the server running until its input closed.
    os.kill(server.pid, signal.SIGINT)
    _, err = server.communicate(timeout=60)
    assert server.returncode == 0, err
    assert "Saved out.rgis" in err, err
    assert [layer["name"] for layer in rustgis.Session(tmp_path / "out.rgis").layers()] == ["Renamed records"]
