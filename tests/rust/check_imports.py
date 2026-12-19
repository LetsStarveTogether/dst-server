"""The wheel must load both lazily and with eager imports."""

# The eager import policy is process-wide.
# ruff: file-ignore[suspicious-subprocess-import]
import inspect
import subprocess
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Literal, get_type_hints

import dst_server
from dst_server._records import Record, decode


def _check_records_decode() -> None:
    assert isinstance(
        decode(
            dst_server.assets.AssetOrigin, {"kind": "loose", "path": "/a", "extra": 1}
        ),
        dst_server.assets.LooseOrigin,
    )
    assert decode(dst_server.assets.Rgb, [1, 2, 3]) == (1, 2, 3)

    type KindA = Literal["a"]
    type KindB = Literal["b"]

    @dataclass(frozen=True, slots=True)
    class TaggedA(Record):
        kind: KindA
        x: int

    @dataclass(frozen=True, slots=True)
    class TaggedB(Record):
        kind: KindB
        x: int

    @dataclass(frozen=True, slots=True)
    class Plain(Record):
        x: int

    @dataclass(frozen=True, slots=True)
    class BoolLit(Record):
        flag: Literal[False]

    @dataclass(frozen=True, slots=True)
    class IntLit(Record):
        flag: Literal[0]

    @dataclass(frozen=True, slots=True)
    class Node[T](Record):
        val: T
        child: Node[T] | None = None

    type TaggedAB = TaggedA | TaggedB
    assert isinstance(decode(TaggedAB | Plain, {"kind": "b", "x": 7}), TaggedB)
    assert isinstance(decode(TaggedA | Plain, {"x": 3}), Plain)
    assert isinstance(decode(BoolLit | IntLit, {"flag": 0}), IntLit)
    node = decode(Node[int], {"val": 1, "child": {"val": 2}})
    assert node.child is not None
    assert node.child.val == 2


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
        "activity",
        "archive",
        "assets",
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
    # PEP 649 signature inspection must not collide with __slots__ = ("_native",).
    assert (
        "native" in inspect.signature(dst_server.assets.AssetStore.__init__).parameters
    )
    assert (
        "native" in inspect.signature(dst_server.assets.PoCatalog.__init__).parameters
    )
    for cls in (
        dst_server.saves.Save,
        dst_server.maps.MapView,
        dst_server.maps.MapBatch,
    ):
        get_type_hints(cls.__init__)
    _check_records_decode()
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
