"""Prepare or summarize a native story graph observation."""

import argparse
import hashlib
import json
import sys
from pathlib import Path
from zipfile import ZipFile


def patch(bundle: Path, checkpoint: str) -> str:
    with ZipFile(bundle) as archive:
        source = archive.read("scripts/map/storygen.lua").decode()
    for name in ("setpiece_data.name", "setpiece_name"):
        anchor = (
            f"task.nodes[choice].data.terrain_contents.countstaticlayouts[{name}] = 1"
        )
        if source.count(anchor) != 1:
            message = f"Verify the graph layout observation point for {name}"
            raise ValueError(message)
        probe = f"self:ProbeLayout(task.id, task.nodes[choice].id, {name})"
        source = source.replace(anchor, f"{anchor}\n                {probe}")
    anchor = "return Story"
    observer = (
        Path(__file__)
        .with_suffix(".lua")
        .read_text(encoding="utf-8")
        .replace("__NEXT_DRAW_REGION__", checkpoint)
    )
    if not source.rstrip().endswith(anchor):
        message = "Verify the graph module's return statement"
        raise ValueError(message)
    return source.rstrip().removesuffix(anchor) + observer + "\n" + anchor + "\n"


def summary(log: Path) -> dict[str, str | float]:
    digests = {region: hashlib.sha256() for region in ("mainland", "lunar")}
    result = {}
    vertices = {}
    for line in log.read_text(encoding="utf-8").splitlines():
        _, marker, payload = line.partition("]: WORLDGEN_STORY")
        if not marker:
            continue
        fields = payload.removesuffix("\t").split("\t")
        kind, region, *row = fields
        if kind == "_EDGE" and "mainland_sha256" not in result:
            vertices.update(dict.fromkeys(row))
            continue
        if kind == "_RNG":
            result.setdefault(region + "_next_unit", float(row[0]))
            break
        if kind == "" and region + "_sha256" not in result:
            if row == ["END"]:
                result[region + "_sha256"] = digests[region].hexdigest()
                if region == "mainland":
                    assert vertices, "No native mainland edge observations"
                    data = ("\n".join(vertices) + "\n").encode()
                    result["initial_vertex_ids_sha256"] = hashlib.sha256(
                        data
                    ).hexdigest()
            else:
                digests[region].update(("\t".join(row) + "\n").encode())
    if not result:
        message = "No completed graph in log"
        raise ValueError(message)
    return result


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)
    generate = sub.add_parser(
        "patch", help="write the private map/storygen.lua to stdout"
    )
    generate.add_argument("bundle", type=Path)
    generate.add_argument(
        "--next-draw",
        choices=("mainland", "lunar"),
        default="none",
        help="sample one random value at the end of this region, then stop the run",
    )
    digest = sub.add_parser("hash", help="read the private shard's server_log.txt")
    digest.add_argument("log", type=Path)
    args = parser.parse_args()
    if args.command == "patch":
        sys.stdout.write(patch(args.bundle, args.next_draw))
    else:
        sys.stdout.write(json.dumps(summary(args.log), indent=2) + "\n")
