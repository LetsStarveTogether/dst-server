"""Capture or hash the original server's first monkey island dock generation."""

import argparse
import hashlib
import json
import re
import struct
import sys
from collections import defaultdict
from collections.abc import Iterator
from itertools import islice
from pathlib import Path
from zipfile import ZipFile

U32_MAX = (1 << 32) - 1


def patch(bundle: Path) -> str:
    with ZipFile(bundle) as archive:
        source = archive.read("scripts/map/monkeyisland_worldgen.lua").decode()
    source, edits = re.subn(
        r"table\.insert\(ENTITIES\[([^\]]+)\],",
        r"dock_insert(\1, ENTITIES[\1],",
        source,
    )
    args = "(world, entities, map_width, map_height, MONKEYISLAND_PREFABSDATA)"
    assert edits == 5, "Verify the entity writes in the dock generator"
    assert source.count("GenerateDocks" + args) == 1, "Verify the dock entry point"
    observer = Path(__file__).with_suffix(".lua").read_text(encoding="utf-8")
    return (
        observer + "\n" + source.replace("GenerateDocks" + args, "observe_docks" + args)
    )


def records(log: Path) -> dict[str, list[list[str]]]:
    groups = defaultdict(list)
    sequence = 0
    with log.open(encoding="utf-8") as stream:
        for line in stream:
            _, marker, payload = line.partition("WG_DOCK\t")
            if not marker:
                continue
            index, tag, *fields = payload.rstrip("\t\r\n").split("\t")
            sequence += 1
            assert int(index) == sequence, "Missing dock observations"
            if tag == "END":
                return groups
            groups[tag].append(fields)
    message = "No complete dock generation in log"
    raise ValueError(message)


def words(seed: int) -> Iterator[int]:
    multiplier, increment = 0x5851_F42D_4C95_7F2D, 0xB47C_7397_2972_B7B7
    mask = (1 << 64) - 1
    state = ((seed + increment) * multiplier + increment) & mask
    while True:
        bits = (((state >> 18) ^ state) >> 27) & U32_MAX
        shift = state >> 59
        yield ((bits >> shift) | (bits << (-shift % 32))) & U32_MAX
        state = (state * multiplier + increment) & mask


def matches(draw: list[str], word: int) -> bool:
    count, a, b, result = draw
    unit = word / U32_MAX
    if count == "0":
        return unit.hex() == float(result).hex()
    low, high = (1, int(float(a))) if count == "1" else (int(float(a)), int(float(b)))
    return low + int(unit * (high - low + 1)) == int(result)


def random_position(seed: int, draws: list[list[str]]) -> tuple[int, int]:
    # Argument-free native calls expose a full PCG word, even after integer calls.
    first = next((i for i, row in enumerate(draws) if row[0] == "0"), None)
    assert first is not None, "The native stage made no unit draws"
    wanted = round(float(draws[first][3]) * U32_MAX)
    for index, word in enumerate(islice(words(seed), 5_000_000)):
        if word == wanted and index >= first:
            offset = index - first
            stream = islice(words(seed), offset, None)
            if all(matches(draw, next(stream)) for draw in draws):
                return offset, next(stream)
    message = (
        "Could not locate these draws in the first five million words for this seed"
    )
    raise ValueError(message)


def terrain(rows: dict[str, list[list[str]]], side: int) -> tuple[list, str]:
    tiles = bytearray(b"\xff\xff" * (side * side))
    sparse = []
    for x, z, value, first, *_ in rows["R"]:
        if first == "1":
            cell = int(z) * side + int(x)
            sparse.append([cell, int(value)])
            struct.pack_into("<H", tiles, 2 * cell, int(value))
    for row in rows["W"]:
        x, z, old, new = map(int, row)
        at = 2 * (z * side + x)
        assert struct.unpack_from("<H", tiles, at)[0] == old
        struct.pack_into("<H", tiles, at, new)
    return sparse, hashlib.sha256(tiles).hexdigest()


def summary(log: Path, seed: int) -> dict:
    rows = records(log)
    side, height = map(int, rows["BEGIN"][0][:2])
    assert side == height
    markers = defaultdict(list)
    assert rows["IN"] == rows["OUT"], "Dock generation changed its markers"
    for prefab, _, row in rows["IN"]:
        markers[prefab].append(json.loads(row))
    sparse, tiles_sha = terrain(rows, side)
    entities = hashlib.sha256()
    for prefab, _, raw in rows["A"]:
        saved = json.loads(raw)
        position = struct.pack("<dd", saved.pop("x"), saved.pop("z"))
        properties = json.dumps(saved, sort_keys=True, separators=(",", ":")).encode()
        entities.update(prefab.encode() + b"\0" + position + properties + b"\n")
    offset, next_word = random_position(seed, rows["U"])
    return {
        "seed": seed,
        "side": side,
        "markers": markers,
        "offset": offset,
        "next": next_word,
        "tiles": sparse,
        "tiles_sha": tiles_sha,
        "entities": len(rows["A"]),
        "entities_sha": entities.hexdigest(),
    }


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    sub.add_parser("patch").add_argument("bundle", type=Path)
    digest = sub.add_parser("hash")
    digest.add_argument("log", type=Path)
    digest.add_argument("seed", type=int)
    args = parser.parse_args()
    if args.command == "patch":
        sys.stdout.write(patch(args.bundle))
    else:
        sys.stdout.write(
            json.dumps(summary(args.log, args.seed), separators=(",", ":")) + "\n"
        )
