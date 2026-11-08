"""Run with the isolated wheel interpreter to verify native log ownership."""

import asyncio
import gc
import json
import os
import re
import sys
import tempfile
from dataclasses import replace
from datetime import UTC, datetime, timedelta, timezone
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _check_helpers import (
    assert_raises,
    write_executable,
)
from dst_server import DstError, _native
from dst_server.logs import (
    JournalCursorError,
    JournalLogs,
    JournalQuery,
    LogProcessError,
    NetdataLogQuery,
    NetdataLogs,
)


def executable(directory: Path, name: str, body: str) -> Path:
    preamble = (
        "import json, os, pathlib, sys, time\n"
        "path = pathlib.Path(sys.argv[0])\n"
        "path.with_suffix('.args').write_text(json.dumps(sys.argv[1:]))\n"
        "path.with_suffix('.pid.tmp').write_text(str(os.getpid()))\n"
        "path.with_suffix('.pid.tmp').replace(path.with_suffix('.pid'))\n"
    )
    return write_executable(directory, name, preamble + body)


async def reaped(pid: int) -> None:
    async with asyncio.timeout(5):
        while True:
            try:
                os.kill(pid, 0)
            except ProcessLookupError:
                break
            await asyncio.sleep(0.01)
    try:
        os.waitpid(pid, os.WNOHANG)  # ruff: ignore[wait-for-process-in-async-function]
    except ChildProcessError:
        return
    msg = "native reader left a child for Python to reap"
    raise AssertionError(msg)


JOURNAL = r"""
args = dict(arg.split('=', 1) for arg in sys.argv[1:] if '=' in arg)
if args.get('--grep') == 'failure':
    print('permission denied', file=sys.stderr)
    sys.exit(7)
records = [{
    '__CURSOR': str(i), '__REALTIME_TIMESTAMP': '1000001',
    'MESSAGE': [104,105,255], 'UNIT': 'dst-007-surface.service',
    'EXTRA': ['one', 'two'],
} for i in range(5)]
if '--follow' in sys.argv:
    print('reader warning', file=sys.stderr, flush=True)
    print(json.dumps(records[0]), flush=True)
    time.sleep(60)
if '--reverse' in sys.argv: records.reverse()
if '--cursor' in args:
    matching = (i for i, r in enumerate(records) if r['__CURSOR'] == args['--cursor'])
    index = next(matching, 0)
    records = records[index:]
if '--lines' in args: records = records[:int(args['--lines'])]
for record in records: print(json.dumps(record))
"""

PLUGIN = r"""
assert sys.argv[1] == 'logs'
args = dict(arg[2:].split('=', 1) for arg in sys.argv[2:])
since, until = int(args['since']), int(args['until'])
print(json.dumps({
    'timestamp_ns': 18446744073709551615,
    'fields': [['tag','a'], ['tag','b'], ['body','玩家']],
}))
print(f'matched=5 returned=1 window={since}..{until}', file=sys.stderr)
"""


async def check_journal(directory: Path) -> None:
    journal = executable(directory, "journal", JOURNAL)
    logs = JournalLogs(journal)
    request = JournalQuery(
        limit=2,
        direction="forward",
        since=datetime(2026, 9, 1, 8, tzinfo=timezone(timedelta(hours=8))),
        until="now",
        namespace="games",
        grep="--help",
    )
    units = ("dst-007-*.service",)
    assert logs.timeout == 120
    with assert_raises(DstError) as timeout:
        await logs.query(units, request, timeout=0)
    assert timeout.value.code == "invalid"
    page = await logs.query(units, request)
    assert page.to_dict()["records"][0]["cursor"] == "0"
    assert [record.cursor for record in page.records] == ["0", "1"]
    assert page.has_more
    assert page.next_cursor == "1"
    record = page.records[0]
    assert record.fields["MESSAGE"] == [104, 105, 255]
    assert record.fields["EXTRA"] == ["one", "two"]
    assert record.message == "hi�"
    assert record.timestamp == datetime(1970, 1, 1, 0, 0, 1, 1, UTC)
    arguments = json.loads(journal.with_suffix(".args").read_text())
    assert "--unit=dst-007-*.service" in arguments
    assert "--system" not in arguments
    assert "--since=2026-09-01 00:00:00.000000 UTC" in arguments
    assert "--grep=--help" in arguments
    resumed = await logs.query(
        units, replace(request, since=None, cursor=page.next_cursor)
    )
    assert [record.cursor for record in resumed.records] == ["2", "3"]
    await reaped(int(journal.with_suffix(".pid").read_text()))
    with assert_raises(JournalCursorError) as stale:
        await logs.query(units, JournalQuery(cursor="expired"))
    assert isinstance(stale.value, DstError)
    assert stale.value.code == "stale_reference"
    assert stale.value.details["cursor"] == stale.value.cursor == "expired"
    with assert_raises(
        DstError,
        message="a zero-sized journal page cannot advance its cursor",
    ) as raised:
        await logs.query(None, JournalQuery(limit=0))
    assert str(raised.value) == "journal query limit must be positive"
    with assert_raises(
        LogProcessError, message="reader error lost its status"
    ) as raised:
        await logs.query(None, JournalQuery(grep="failure"))
    assert isinstance(raised.value, DstError)
    assert raised.value.code == "internal"
    assert raised.value.details["returncode"] == raised.value.returncode == 7
    assert raised.value.message == str(raised.value)
    assert raised.value.diagnostics == "permission denied"
    assert not raised.value.diagnostics_truncated
    assert raised.value.command[0] == str(journal)


async def check_streams(directory: Path) -> None:
    journal = executable(directory, "follow", JOURNAL)
    logs = JournalLogs(journal, user=True)
    async with logs.follow(None, JournalQuery(grep="players")) as stream:
        assert (await anext(stream)).cursor == "0"
        args = json.loads(journal.with_suffix(".args").read_text())
        assert "--user" in args
        assert "--grep=players" in args
        assert "--lines=0" in args
        assert "--reverse" not in args
        pending = asyncio.create_task(anext(stream), eager_start=True)
        assert not pending.done()
        # A live snapshot must remain accessible while next() is pending.
        _ = stream.diagnostics
        await stream.close()
        assert stream.diagnostics == "reader warning"
        assert isinstance(
            (await asyncio.gather(pending, return_exceptions=True))[0],
            StopAsyncIteration,
        )
        await reaped(stream.pid)

    async with logs.follow(None) as stream:
        await anext(stream)
        pending = asyncio.create_task(anext(stream), eager_start=True)
        assert not pending.done()
        pending.cancel()
        assert isinstance(
            (await asyncio.gather(pending, return_exceptions=True))[0],
            asyncio.CancelledError,
        )
        await reaped(stream.pid)

    # Dropping the native handle also closes its Rust-owned process.
    stream = await _native.JournalLogs(journal, 4096, 65536).follow(
        None, {"direction": "forward", "limit": 0}
    )
    await stream.next()
    pid = stream.pid
    del stream
    gc.collect()
    await reaped(pid)

    cancelled = executable(directory, "cancel-query", "time.sleep(60)\n")
    query = asyncio.create_task(JournalLogs(cancelled).query(None))
    pid_file = cancelled.with_suffix(".pid")
    async with asyncio.timeout(5):
        # The native reader reports its PID through a file in the temporary directory.
        while not pid_file.exists():  # ruff: ignore[async-busy-wait]
            await asyncio.sleep(0.01)
    query.cancel()
    assert isinstance(
        (await asyncio.gather(query, return_exceptions=True))[0],
        asyncio.CancelledError,
    )
    await reaped(int(pid_file.read_text()))

    hanging = executable(directory, "hanging", "time.sleep(60)\n")
    with assert_raises(
        DstError, message="native query timeout was not exposed"
    ) as raised:
        await JournalLogs(hanging, timeout=0.2).query(None)
    assert raised.value.code == "timeout"
    if hanging.with_suffix(".pid").exists():
        await reaped(int(hanging.with_suffix(".pid").read_text()))


async def check_netdata(directory: Path) -> None:
    plugin = executable(directory, "otel-plugin", PLUGIN)
    reader = NetdataLogs(
        plugin, stock_config=directory / "stock.yaml", config=directory / "otel.yaml"
    )
    since = datetime(2026, 9, 1, 8, 0, 0, 123456, timezone(timedelta(hours=8)))
    result = await reader.query(
        NetdataLogQuery(
            since=since,
            until=since + timedelta(minutes=1),
            service_name="--service",
            service_namespace="",
            filters=(("event", "joined"), ("event", "left")),
            fields=("tag", "body"),
            query="玩家 | --limit 999",
            limit=2,
        )
    )
    assert result.records[0].timestamp_ns == (1 << 64) - 1
    assert result.records[0].values("tag") == ("a", "b")
    assert result.records[0].values("body") == ("玩家",)
    assert result.since == datetime(2026, 9, 1, tzinfo=UTC)
    assert result.until == result.since + timedelta(minutes=1, seconds=1)
    assert result.matched == 5
    assert result.truncated
    arguments = json.loads(plugin.with_suffix(".args").read_text())
    assert "--query=玩家 | --limit 999" in arguments
    assert "--namespace=" in arguments
    assert "--filter=event=joined,event=left" in arguments
    await reaped(int(plugin.with_suffix(".pid").read_text()))
    await reader.query(NetdataLogQuery(since=since, userid="KU_player"))
    arguments = json.loads(plugin.with_suffix(".args").read_text())
    query = next(
        value.removeprefix("--query=")
        for value in arguments
        if value.startswith("--query=")
    )
    assert re.fullmatch(query, "body.giver.userid=KU_player")
    assert re.fullmatch(query, "body.target_userid=KU_player")
    assert not re.fullmatch(query, "body.message=KU_player")
    await reaped(int(plugin.with_suffix(".pid").read_text()))

    short = await reader.query(
        NetdataLogQuery(since=since, until=since + timedelta(microseconds=1))
    )
    assert short.since == result.since
    assert short.until == result.since + timedelta(seconds=1)
    for end in (since, since - timedelta(microseconds=1)):
        with assert_raises(DstError, message="nonpositive subsecond window accepted"):
            NetdataLogQuery(since=since, until=end).to_native()


async def check_validation() -> None:
    reader = NetdataLogs()
    for invalid in (True, 0, -1, 1.5, "1"):
        with assert_raises(DstError, message="invalid byte limit accepted"):
            JournalLogs(max_record_bytes=invalid)  # ty: ignore[invalid-argument-type]
    for invalid in (True, 0, -1, float("inf"), float("nan"), "1"):
        with assert_raises(DstError, message="invalid query deadline accepted"):
            await reader.query(NetdataLogQuery(since=1, until=2), timeout=invalid)  # ty: ignore[invalid-argument-type]
    with assert_raises(DstError, message="naive datetime accepted"):
        await reader.query(
            NetdataLogQuery(since=datetime(2026, 9, 1, tzinfo=UTC).replace(tzinfo=None))
        )


def main() -> None:
    with tempfile.TemporaryDirectory(prefix="dst-python-logs-") as directory:
        asyncio.run(check_journal(Path(directory)))
        asyncio.run(check_streams(Path(directory)))
        asyncio.run(check_netdata(Path(directory)))
        asyncio.run(check_validation())
    print("Python native log records, cancellation and reaping passed")  # ruff: ignore[print]


if __name__ == "__main__":
    main()
