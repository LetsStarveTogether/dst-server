"""Shared bundle patching and log parsing helpers for worldgen reference probes.

To capture native fixtures, prepare an offline single-shard room with
`tests/rust/prepare_probe.py`, patch a private copy of stock `scripts.zip`
(`reference_probe.py` in `seed` mode plus the target stage probe), and mount it
at `/install/data/databundles/scripts.zip`. Sample intermediate terrain via
`GetTile` directly: `WorldSim:GetEncodedMap` repairs isolated tiles in place,
so take encoded flag snapshots in a separate run stopped at that stage.
"""

from collections.abc import Iterator
from pathlib import Path
from zipfile import ZipFile


def read_script(bundle: Path, member: str, *, normalize_newlines: bool = False) -> str:
    with ZipFile(bundle) as archive:
        text = archive.read(member).decode()
    return text.replace("\r\n", "\n") if normalize_newlines else text


def replace_once(
    text: str, anchor: str, replacement: str, *, message: str | None = None
) -> str:
    if text.count(anchor) != 1:
        raise ValueError(
            message or f"Verify the stock game observation point at {anchor!r}"
        )
    return text.replace(anchor, replacement)


def tagged_lines(log: Path, marker: str) -> Iterator[str]:
    with log.open(encoding="utf-8") as stream:
        for line in stream:
            _, found, payload = line.partition(marker)
            if found:
                yield payload


def lua_rle_loop(cell_expr: str, print_prefix: str, *, indent: str = "    ") -> str:
    return (
        f"{indent}for y = 0, height - 1 do\n"
        f"{indent}    local runs = {{}}\n"
        f"{indent}    local x = 0\n"
        f"{indent}    local tile, count = {cell_expr}, 1\n"
        f"{indent}    for next_x = 1, width - 1 do\n"
        f"{indent}        x = next_x\n"
        f"{indent}        local next_tile = {cell_expr}\n"
        f"{indent}        if next_tile == tile then\n"
        f"{indent}            count = count + 1\n"
        f"{indent}        else\n"
        f'{indent}            runs[#runs + 1] = tile .. ":" .. count\n'
        f"{indent}            tile, count = next_tile, 1\n"
        f"{indent}        end\n"
        f"{indent}    end\n"
        f'{indent}    runs[#runs + 1] = tile .. ":" .. count\n'
        f'{indent}    print({print_prefix}, y, table.concat(runs, ","))\n'
        f"{indent}end\n"
    )
