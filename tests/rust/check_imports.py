"""The wheel must load both lazily and with eager imports."""

# The eager import policy is process-wide.
# ruff: file-ignore[suspicious-subprocess-import]
import subprocess
import sys
from typing import get_type_hints

import dst_server


def main() -> None:
    assert (
        get_type_hints(dst_server.Host.connect)["return"].__args__[0]
        is dst_server.Client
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
                "from dst_server import Client, Host, RemoteHost"
            ),
        ],
        check=True,
        timeout=10,
    )


if __name__ == "__main__":
    main()
