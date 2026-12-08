"""Summarize adjacent simulation tick intervals from the isolated tick sampler."""

import argparse
import json
import math
import re
import sys
from pathlib import Path


def sample(path: Path) -> tuple[float, list[float], int]:
    text = path.read_text(encoding="utf-8")
    begin = re.findall(r"WORLDGEN_TICK_BEGIN\s+(\d+)\s+([\d.]+)", text)
    end = re.findall(r"WORLDGEN_TICK_END\s+(\d+)\s+(\d+)", text)
    assert len(begin) == len(end) == 1, f"{path} needs one complete sampling window"
    intervals = [
        float(value)
        for row in re.findall(r"WORLDGEN_TICK_MS\s+([^\s]+)", text)
        for value in row.split(",")
    ]
    first_tick, period = begin[0]
    last_tick, missed = map(int, end[0])
    assert len(intervals) == 900, f"{path} has incomplete tick data"
    assert last_tick - int(first_tick) == len(intervals) + missed
    assert all(math.isfinite(value) and value >= 0 for value in intervals)
    return float(period), intervals, missed


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "logs", type=Path, nargs="+", help="game logs with the same job count"
    )
    samples = [sample(log) for log in parser.parse_args().logs]
    periods = {period for period, _, _ in samples}
    if len(periods) != 1:
        parser.error("all rooms must use the same nominal tick period")
    [period] = periods
    intervals = sorted(value for _, values, _ in samples for value in values)
    count = len(intervals)
    late = sum(value > period * 1.5 for value in intervals)
    report = {
        "intervals": count,
        "nominal_ms": round(period, 3),
        "elapsed_s": round(sum(intervals) / 1000, 3),
        "p50_ms": intervals[math.ceil(0.50 * count) - 1],
        "p95_ms": intervals[math.ceil(0.95 * count) - 1],
        "p99_ms": intervals[math.ceil(0.99 * count) - 1],
        "over_1_5_periods": late,
        "over_1_5_periods_percent": round(late * 100 / count, 3),
        "missed_ticks": sum(missed for _, _, missed in samples),
    }
    sys.stdout.write(json.dumps(report, indent=2) + "\n")


if __name__ == "__main__":
    main()
