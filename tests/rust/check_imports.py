"""The wheel must load both lazily and with eager imports."""

# The eager import policy is process-wide.
# ruff: file-ignore[suspicious-subprocess-import]
import subprocess
import sys
from pathlib import Path
from typing import get_type_hints

import dst_server


def main() -> None:
    assert Path(dst_server.__file__).with_name("py.typed").is_file()
    assert {
        "AgentClient",
        "ClusterConfig",
        "DstError",
        "KleiClient",
        "LocalHost",
        "Manager",
        "RemoteHost",
        "RoomId",
        "RoomSpec",
        "SteamClient",
        "archive",
        "client",
        "config",
        "events",
        "history",
        "klei",
        "logs",
        "management",
        "maps",
        "rooms",
        "saves",
        "steam",
        "tools",
    } <= set(dst_server.__all__)
    assert (
        get_type_hints(dst_server.LocalHost.connect)["return"] is dst_server.AgentClient
    )
    assert "dst_server._native" not in sys.modules
    for name in dst_server.__all__:
        assert getattr(dst_server, name) is not None, name

    subprocess.run(
        [
            sys.executable,
            "-I",
            "-c",
            (
                "import sys; sys.set_lazy_imports_filter(lambda *_: False); "
                "from dst_server import *"
            ),
        ],
        check=True,
        timeout=10,
    )


if __name__ == "__main__":
    main()
