"""The package's commands: ``rustgis`` is the RustGIS command line (``rustgis-cli``), and
``rustgis-mcp`` its MCP server (``rustgis-cli mcp``), so ``uvx --from rustgis rustgis-mcp --sample``
starts the server with nothing else installed. Both run the command line built into the
package, with the same options, access policy and protections as the program."""

from __future__ import annotations

import signal
import sys

from ._rustgis import _command_line


def _run(args: list[str]) -> None:
    # Ctrl+C stops the server as it stops ``rustgis-cli``: at once, or, with ``--save``, by its own
    # handler, which saves first. Python's handler would only raise KeyboardInterrupt once the
    # command line had returned. A SIGINT this process was started ignoring stays ignored.
    if signal.getsignal(signal.SIGINT) is signal.default_int_handler:
        signal.signal(signal.SIGINT, signal.SIG_DFL)
    sys.exit(_command_line(args))


def main() -> None:
    """``rustgis``: the RustGIS command line, as ``rustgis-cli``."""
    _run(sys.argv[1:])


def mcp() -> None:
    """``rustgis-mcp``: the MCP server on standard input and output, as ``rustgis-cli mcp``."""
    _run(["mcp", *sys.argv[1:]])
