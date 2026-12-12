"""Measure SDK throughput and Linux process memory for vanilla surface generation."""

import argparse
import asyncio
import hashlib
import json
import resource
import sys
from collections import Counter
from time import monotonic_ns, perf_counter
from typing import Literal

from dst_server import maps


async def measure(
    first: int,
    count: int,
    jobs: int,
    stage: maps.TerrainStage | Literal["complete"],
    *,
    completion_times: bool = False,
) -> dict:
    seeds = range(first, first + count)
    hashes = [b""] * count
    errors = {}
    attempts: Counter[int] = Counter()
    finished = []
    start = perf_counter()
    batch = (
        maps.generate_many(
            (maps.GenerateOptions.surface(seed) for seed in seeds), concurrency=jobs
        )
        if stage == "complete"
        else maps.seeds.preview_many(seeds, concurrency=jobs, stage=stage)
    )
    async with batch:
        async for index, result in batch:
            if isinstance(result, Exception):
                errors[seeds[index]] = str(result)
            else:
                if isinstance(result, maps.Generation):
                    shard = result.shards["Master"]
                    assert shard.attempts is not None
                    attempts[shard.attempts.finished_attempts] += 1
                    view = shard.map
                else:
                    view = result
                tiles = view.tiles
                if completion_times:
                    finished.append(monotonic_ns())
                hashes[index] = hashlib.sha256(tiles).digest()
    seconds = perf_counter() - start
    report = {
        "stage": stage,
        "first_seed": first,
        "seeds": count,
        "jobs": jobs,
        "successes": count - len(errors),
        "errors": errors,
        "seconds": seconds,
        "maps_per_second": (count - len(errors)) / seconds,
        "peak_process_bytes": resource.getrusage(resource.RUSAGE_SELF).ru_maxrss * 1024,
        "ordered_tile_digest": hashlib.sha256(b"".join(hashes)).hexdigest(),
    }
    if stage == "complete":
        report["successes_by_attempt"] = dict(sorted(attempts.items()))
    if completion_times:
        report["success_monotonic_ns"] = finished
    return report


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--first", type=int, default=20000)
    parser.add_argument("--count", type=int, default=16)
    parser.add_argument("--jobs", type=int, default=1)
    parser.add_argument(
        "--completion-times",
        action="store_true",
        help="include the monotonic clock time of each successful grid, in nanoseconds",
    )
    parser.add_argument(
        "--stage",
        choices=(
            "converted",
            "separated",
            "connected",
            "ground",
            "populated",
            "ocean",
            "complete",
        ),
        default="connected",
    )
    args = parser.parse_args()
    if (
        args.count < 1
        or args.jobs < 1
        or not 0 <= args.first < args.first + args.count <= 2**32
    ):
        parser.error("use a nonempty range of u32 seeds and at least one worker")
    report = asyncio.run(
        measure(
            args.first,
            args.count,
            args.jobs,
            args.stage,
            completion_times=args.completion_times,
        )
    )
    json.dump(report, sys.stdout)
    sys.stdout.write("\n")


if __name__ == "__main__":
    main()
