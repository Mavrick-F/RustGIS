"""The package's ``rustgis-mcp`` command: the MCP server ``rustgis-cli mcp`` runs, so
``uvx --from rustgis rustgis-mcp --sample`` starts it with nothing else installed. It runs the
command line built into the package, with the same options, access policy and protections as
the program."""

from __future__ import annotations

import signal
import sys
import threading

from ._rustgis import _command_line


def mcp() -> None:
    """``rustgis-mcp``: the MCP server on standard input and output, as ``rustgis-cli mcp``.

    The arguments are the options after ``mcp`` (``rustgis-mcp --sample``)."""
    args = sys.argv[1:]
    for arg in args:
        # An argument that isn't valid Unicode is refused, as ``rustgis-cli`` refuses it.
        try:
            arg.encode("utf-8")
        except UnicodeEncodeError:
            print(f"rustgis-mcp: {arg!r}: an argument that isn't valid Unicode; rename the file or use a path without it", file=sys.stderr)
            sys.exit(2)
    # Ctrl+C stops the server as it stops ``rustgis-cli``: at once, or, with ``--save``, by its own
    # handler, which saves first. Python's handler would only raise KeyboardInterrupt once the
    # command line had returned. A SIGINT this process was started ignoring stays ignored.
    if threading.current_thread() is threading.main_thread() and signal.getsignal(signal.SIGINT) is signal.default_int_handler:
        signal.signal(signal.SIGINT, signal.SIG_DFL)
    sys.exit(_command_line(["mcp", *args]))
