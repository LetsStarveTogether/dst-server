"""Read a room's journal across a cursor, a coverage change and malformed events."""

# The Lua runtime and bootstrap scenario are repository test dependencies.
# ruff: file-ignore[suspicious-subprocess-import, subprocess-without-shell-equals-true]

import asyncio
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from collections.abc import Generator
from dataclasses import replace
from datetime import UTC, datetime, timedelta
from functools import partial
from pathlib import Path
from unittest.mock import AsyncMock

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _check_helpers import assert_raises
from dst_server import DstError, LocalHost, Manager, RoomId
from dst_server.history import (
    CoverageBody,
    CoverageChange,
    EventFilter,
    HistoryCheckpoint,
    HistoryPage,
    HistoryRecord,
    HistorySelection,
    LogTrace,
    RoomStream,
    iter_history,
    merge_history,
    observation_from_journal,
    subscribe_history,
)
from dst_server.logs import JournalRecord, NetdataLogs

START = datetime(2026, 11, 20, tzinfo=UTC)
END = START + timedelta(days=1)
UNIT = "dst-007.service"
TRACE: LogTrace = {"trace_id": "a" * 32, "span_id": "b" * 16, "trace_flags": 1}
CHAT = {
    "userid": "KU_a",
    "name": "Survivor",
    "prefab": "wilson",
    "message": "public text",
    "emote": False,
}


COVERAGE_NAME = "dst.telemetry.coverage"


def capture_body() -> dict:
    runtime = shutil.which("luajit")
    assert runtime
    root = Path(__file__).resolve().parents[2]
    result = subprocess.run(
        [
            runtime,
            root / "tests/lua/bootstrap_spec.lua",
            root,
            root / "dst-scripts/scripts",
            "optional_failure",
        ],
        check=True,
        capture_output=True,
        timeout=30,
    )
    health = json.loads(result.stdout.splitlines()[0].removeprefix(b"DST_DRIVER|"))[
        "health"
    ]
    for field in ("generation", "control_ready", "events_emitted"):
        del health[field]
    return {
        **health,
        "shard_loss": dict.fromkeys(
            (
                "telemetry_gaps",
                "invalid_telemetry",
                "generation_rejected",
                "sequence_rejected",
                "reply_dropped",
                "relay_dropped",
            ),
            0,
        ),
        "room_loss": {"stdout_dropped": 0},
    }


def uid(number: int) -> str:
    return f"{number:026d}"


def entry(
    number: int,
    event: str,
    data: object,
    *,
    record_uid: str | None = None,
    nonce: str = "01ARZ3NDEKTSV4RRFFQ69G5FAV",
    sequence: int | None = 2,
    tick: int = 3,
    generation: int = 1,
    unit: str = UNIT,
    instance: str | None = None,
    trace: LogTrace | None = None,
) -> JournalRecord:
    attrs = {
        "log.record.uid": uid(number) if record_uid is None else record_uid,
        "dst.cluster.name": "cluster",
        "dst.shard.name": "forest",
        "dst.game.attempt.id": nonce,
        "dst.runtime.generation": generation,
    }
    if sequence is not None:
        attrs.update({
            "dst.event.sequence": sequence,
            "dst.tick": tick,
            "dst.monotonic_ms": tick * 100,
        })
    message = "DST_RECORD|" + json.dumps({
        "body": data,
        "event_name": event,
        "observed_timestamp_ns": 1_798_000_000_123_456_789,
        "resource": {
            "service.name": "dst-server",
            "service.namespace": "test",
            "service.instance.id": instance,
            "dst.cluster.name": "cluster",
        }
        if instance
        else {},
        "attributes": attrs,
        **(trace or {}),
    })
    return JournalRecord({"_SYSTEMD_UNIT": unit}, str(number), START, UNIT, message)


def coverage_rows(body: dict) -> tuple[JournalRecord, list[JournalRecord]]:
    capture = partial(entry, 2, COVERAGE_NAME, sequence=None, instance="agent-1")
    return capture(body), [
        capture({k: v for k, v in body.items() if k != "revision"}),
        capture(body | {"play_queue_dropped": -1}),
        capture(body | {"shard_loss": body["shard_loss"] | {"relay_dropped": -1}}),
        capture(body | {"room_loss": [0]}),
        capture(body | {"unexpected": "extra field"}),
        capture(body, record_uid="invalid"),
        capture(body, nonce="invalid"),
        capture(body, generation=2**53),
        capture(body, instance=None),
    ]


JOURNAL = """
import json, pathlib, re, sys
base = pathlib.Path(sys.argv[0])
args = dict(arg.split('=', 1) for arg in sys.argv[1:] if '=' in arg)
with base.with_suffix('.args').open('a') as file:
    print(json.dumps(args), file=file)
rows = json.loads(base.with_suffix('.json').read_text())
rows = [r for r in rows if re.search(args['--grep'], r['MESSAGE'])]
if '--cursor' in args:
    matching = (i for i,r in enumerate(rows) if r['__CURSOR'] == args['--cursor'])
    start = next(matching, len(rows))
    rows = rows[start:]
for row in rows:
    print(json.dumps(row))
if rows and rows[0]['__CURSOR'] != '1':
    print('warning', file=sys.stderr)
"""


def journal_host(
    directory: Path, rows: tuple | list, *, user: bool = False, node: str = "local"
) -> LocalHost:
    reader = directory / "journal"
    reader.write_text(f"#!{sys.executable}\n{JOURNAL}")
    reader.chmod(0o755)
    epoch = datetime(1970, 1, 1, tzinfo=UTC)
    reader.with_suffix(".json").write_text(
        json.dumps([
            row.fields
            | {
                "__CURSOR": str(i + 1),
                "MESSAGE": row.message,
                "__REALTIME_TIMESTAMP": str(
                    (row.timestamp - epoch) // timedelta(microseconds=1)
                ),
            }
            for i, row in enumerate(rows)
        ])
    )
    return LocalHost(directory, directory, node=node, journalctl=reader, user=user)


def history_rows(body: dict) -> tuple[tuple, tuple, int]:
    world_fields = [
        "season",
        "phase",
        "moonphase",
        "nightmarephase",
        "israining",
        "issnowing",
        "isacidraining",
        "islunarhailing",
        "lunar_rifts_enabled",
        "shadow_rifts_enabled",
    ]
    roster = entry(
        1,
        "dst.server.presence",
        {
            "clients": ["KU_a", "KU_lobby"],
            "players": [
                {"userid": "KU_a", "prefab": prefab, "is_ghost": False, "loaded": ready}
                for prefab, ready in [("wilson", True), ("willow", None)]
            ],
            "world": dict.fromkeys(world_fields),
            "reason": "startup",
        },
        trace=TRACE,
    )
    coverage, bad_coverage = coverage_rows(body)
    public = entry(3, "dst.player.public_chat", CHAT, tick=2, sequence=3)
    reloaded = entry(
        4,
        "dst.client.authenticated",
        {"userid": "KU_a"},
        generation=2,
        tick=1,
        sequence=1,
    )
    bad_events = (
        entry(5, "dst.player.unknown", CHAT),
        entry(10, "dst.client.authenticated", {}),
        entry(13, "dst.client.authenticated", ["KU_a"]),
        entry(14, "dst.player.shard_left", {"player": [1, "wilson", "KU_a"]}),
        entry(15, "dst.client.authenticated", {"userid": "KU_a"}, sequence=None),
    )
    # The nested key can match journalctl's text filter on an operational record.
    unrelated = (
        entry(8, "dst.control.reply", {"dst.event.sequence": 1}, sequence=None),
        entry(
            9,
            "dst.client.authenticated",
            {"userid": "KU_x"},
            unit="other.service",
        ),
    )
    initial = (*bad_coverage, coverage, roster)
    tail = (
        roster,
        coverage,
        *unrelated,
        *bad_events,
        replace(entry(11, "dst.player.public_chat", CHAT), fields={"UNIT": UNIT}),
        replace(
            entry(12, "dst.player.public_chat", CHAT),
            fields={"_SYSTEMD_USER_UNIT": UNIT},
        ),
        public,
        reloaded,
    )
    return initial, tail, len(bad_events)


def check_arguments(directory: Path, candidates: tuple, cursor: str | None) -> None:
    calls = [
        json.loads(line)
        for line in (directory / "journal.args").read_text().splitlines()
    ]
    before, after = calls[:2]
    assert all(re.search(before["--grep"], row.message) for row in candidates)
    assert before["--since"] == START.strftime("%Y-%m-%d %H:%M:%S.%f UTC")
    assert "--cursor" not in before
    assert "--since" not in after
    assert after["--cursor"] == cursor
    assert (
        after["--until"]
        == before["--until"]
        == (END - timedelta(microseconds=1)).strftime("%Y-%m-%d %H:%M:%S.%f UTC")
    )


async def check_filters(coverage: CoverageChange) -> None:
    source = RoomStream.from_journal(coverage, tenant="test")
    assert source == RoomStream(7, "dst-server", "test", "cluster", "agent-1", "test")
    host = AsyncMock(spec=LocalHost)
    logs = NetdataLogs()
    logs._reader = AsyncMock()
    for predicate in (False, True, {}, {"userid": "KU_a"}):
        with assert_raises(DstError, match="filter"):
            HistorySelection((7,), START, END, filter=predicate)  # ty: ignore[invalid-argument-type]
        with assert_raises(DstError, match="filter"):
            await logs.search(source, since=START, until=END, filter=predicate)  # ty: ignore[invalid-argument-type]
        with assert_raises(DstError, match="filter"):
            async with subscribe_history(host, 7, filter=predicate):  # ty: ignore[invalid-argument-type]
                pass
    logs._reader.search.assert_not_called()
    host.connect.assert_not_called()


def check_interrupted_merge(page: HistoryPage) -> None:
    def interrupted() -> Generator[tuple[str, HistoryPage]]:
        yield "local", page
        raise OSError

    with assert_raises(OSError):
        merge_history(interrupted(), since_ns=0, until_ns=2**63)
    retried = merge_history([("local", page)], since_ns=0, until_ns=2**63)
    assert retried.count_by(field="generation") == [(1, 1)]


async def check_page_decoding(host: LocalHost, first: HistoryPage) -> None:
    raw = await host._host.history_page({
        "selection": first.selection.to_native(),
        "page_size": first.candidates_read,
        "checkpoint": None,
    })
    decoded = HistoryPage.from_native(raw)
    assert HistoryPage.from_native(raw) == decoded == first
    data = json.loads(json.dumps(first.to_dict()))
    assert HistoryPage.from_dict(data) == first
    assert HistoryCheckpoint.from_dict(data["checkpoint"]) == first.checkpoint
    assert HistorySelection.from_dict(data["selection"]) == first.selection
    assert {r.reason for r in first.rejections} == {
        "invalid_identity",
        "invalid_coverage",
    }
    assert first.rejections[0].cursor == "1"
    assert first.rejections[0].receipt_time == START
    assert first.coverage[0].data.keys() == CoverageBody.__required_keys__


async def check_progress(first: HistoryPage) -> None:
    host = AsyncMock(spec=LocalHost)
    read = partial(iter_history, host, HistorySelection((7,), START, END))
    filtered = replace(first, observations=(), rejections=(), visible_units=())
    second = replace(filtered, checkpoint=replace(first.checkpoint, cursor="next"))
    host.read_history.side_effect = [filtered, second, filtered]
    pages = read()
    assert await anext(pages) is filtered
    assert await anext(pages) is second
    with assert_raises(DstError, match="cursor"):
        await anext(pages)

    host.read_history.side_effect = None
    empty = replace(filtered, candidates_read=0)
    for invalid in (
        empty,
        replace(first, checkpoint=replace(first.checkpoint, cursor=None)),
        replace(first, has_more=False),
    ):
        host.read_history.return_value = invalid
        with assert_raises(DstError, match="cursor"):
            await anext(read(checkpoint=first.checkpoint))
    host.read_history.return_value = replace(empty, has_more=False)
    with assert_raises(DstError, match="cursor"):
        await anext(read())
    last = await anext(read(checkpoint=first.checkpoint))
    assert last.checkpoint == first.checkpoint


def check_replay(pages: list[HistoryPage]) -> None:
    first = pages[0]
    last = pages[-1].records[-1]
    timeline = merge_history((("local", p) for p in pages), since_ns=0, until_ns=2**63)
    runs = timeline.replay_by_run()
    room_id = RoomId("local", 7)
    assert [record.uid for record in runs[room_id, first.coverage[0].run]] == [
        uid(3),
        uid(1),
    ]
    assert runs[room_id, last.run] == [last]
    assert timeline.count_by(
        event="dst.server.presence", field="data.players[].userid"
    ) == [("KU_a", 1)]
    assert timeline.count_by(field="data.players[].loaded") == [(True, 1), (None, 1)]


def check_capture(coverage: CoverageChange) -> None:
    # The optional_failure fixture leaves player hooks active while other hooks fail.
    assert coverage.capture_for("dst.player.ate").captured
    assert not coverage.capture_for("dst.player.dice_rolled").captured
    assert not coverage.capture_for("dst.player.action_performed").captured
    assert not coverage.capture_for("dst.world.state_changed").captured
    assert coverage.capture_for("dst.server.pause_changed").captured
    assert coverage.capture_for("dst.player.shard_left").captured
    hooks = coverage.data["capabilities"] | {"players": "failed"}
    missed = replace(coverage, data=coverage.data | {"capabilities": hooks})
    assert not missed.capture_for("dst.player.shard_left").captured
    failed = replace(coverage, data=coverage.data | {"telemetry_status": "failed"})
    assert not failed.capture_for("dst.player.ate").captured
    stats = replace(
        coverage,
        data=coverage.data | {"recording": {"statistics": True, "game_logs": False}},
    )
    assert stats.capture_for("dst.player.creature_murdered").captured
    assert not stats.capture_for("dst.player.ate").captured


async def check_history(body: dict, directory: Path) -> None:
    initial, tail, invalid_events = history_rows(body)
    coverage, bad_coverage = coverage_rows(body)
    public = entry(3, "dst.player.public_chat", CHAT, tick=2, sequence=3)
    host = journal_host(directory, [*initial, *tail])
    pages = [
        page
        async for page in iter_history(
            host, HistorySelection((7,), START, END), page_size=len(initial)
        )
    ]
    first, *remaining = pages
    check_arguments(directory, initial, first.checkpoint.cursor)
    await check_page_decoding(host, first)
    await check_progress(first)
    assert first.reader.effective_uid == os.geteuid()
    assert first.reader.effective_gid == os.getegid()
    assert first.reader.groups == tuple(sorted(set(os.getgroups())))
    assert first.reader.host_id
    assert first.reader.host_id_kind in {"machine_id", "boot_id"}
    assert first.reader.executable == str(directory / "journal")
    assert first.rejected == len(bad_coverage)
    assert first.coverage[0].data == body
    assert first.coverage[0].shard == "forest"
    await check_filters(first.coverage[0])
    (fact,) = first.records
    assert fact.unit == UNIT
    assert fact.trace == TRACE
    assert fact.observed_timestamp_ns == 1_798_000_000_123_456_789
    assert set(fact.participants()) == {
        ("clients[]", "KU_lobby"),
        ("clients[]", "KU_a"),
        ("players[].userid", "KU_a"),
    }
    tail_records = tuple(r for page in remaining for r in page.records)
    assert [record.uid for record in tail_records] == [uid(1), uid(3), uid(4)]
    assert [c.data for page in remaining for c in page.coverage] == [body]
    assert first.observations == (*first.coverage, *first.records)
    assert first.coverage[0].receipt_time == first.records[0].receipt_time == START
    check_capture(first.coverage[0])
    assert tail_records[1].event["data"]["message"] == "public text"
    check_replay(pages)
    assert sum(page.rejected for page in remaining) == invalid_events
    assert any(
        r.reason == "unsupported_schema" for page in remaining for r in page.rejections
    )
    assert remaining[-1].checkpoint.cursor == str(len(initial) + len(tail))
    assert remaining[-1].diagnostics == "warning"
    selected = [
        p
        async for p in iter_history(
            host,
            HistorySelection(
                (7,),
                START,
                END,
                filter=EventFilter(events=("dst.player.public_chat",), userid="KU_a"),
            ),
            page_size=1,
        )
    ]
    assert [r.uid for p in selected for r in p.records] == [uid(3)]
    assert [r.uid for p in selected for r in p.coverage] == [uid(2), uid(2)]
    assert sum(p.rejected for p in selected) == invalid_events + len(bad_coverage)
    assert any(not p.observations and p.has_more for p in selected)
    assert not remaining[-1].has_more
    check_interrupted_merge(first)
    await check_user_history(directory, body, coverage, public, bad_coverage)
    await check_resumed_counts(directory)
    await check_cross_page_conflict(directory)


async def check_cross_page_conflict(directory: Path) -> None:
    event = "dst.client.authenticated"
    original = entry(1, event, {"userid": "KU_a"})
    changed = entry(2, event, {"userid": "KU_b"}, record_uid=uid(1))
    host = journal_host(directory, [original, changed])
    host.history_page_size = 1
    selection = HistorySelection((7,), START, END)
    first = await host.read_history(selection)
    assert first.has_more
    last = await host.read_history(selection, checkpoint=first.checkpoint)
    assert not last.has_more
    for pages in ((first, last), (last, first)):
        result = merge_history(
            [(host.node, page) for page in pages], since_ns=0, until_ns=2**63
        )
        (conflict,) = result.entries
        assert result.incomplete
        assert conflict.conflict
        cursors = {
            item.row.cursor
            for item in conflict.occurrences
            if isinstance(item.row, HistoryRecord)
        }
        assert cursors == {"1", "2"}
        assert not result.count_by(field="data.userid")
        assert not result.replay_by_run()
    host.history_timeout = 0
    with assert_raises(DstError):
        await host.read_history(selection)
    async with Manager([host], history_page_size=2, history_timeout=5) as manager:
        single = await manager.read_history(host.node, selection)
        assert not single.has_more
        assert single.candidates_read == 2
        overridden = await manager.read_history(host.node, selection, page_size=1)
        assert overridden.has_more
        with assert_raises(DstError):
            await manager.read_history(host.node, selection, timeout=0)


async def check_resumed_counts(directory: Path) -> None:
    uids = [1, 2, 1, 3, 2]
    rows = tuple(
        entry(
            position,
            "dst.client.authenticated",
            {"userid": "KU_a" if number == 1 else "KU_b"},
            record_uid=uid(number),
        )
        for position, number in enumerate(uids, start=1)
    )

    empty = journal_host(directory, ())
    [prior] = [p async for p in iter_history(empty, HistorySelection((7,), START, END))]
    assert prior.visible_units == ()
    assert prior.checkpoint.cursor is None
    assert not prior.has_more
    host = journal_host(directory, rows)
    read = partial(iter_history, host, HistorySelection((7,), START, END))
    for size in (1, 2, len(rows)):
        pages = [page async for page in read(page_size=size)]
        assert [r.uid for p in pages for r in p.records] == list(map(uid, uids))
        if size == 1:
            clean = [(host.node, replace(p, diagnostics="")) for p in pages]
            merge = partial(merge_history, since_ns=0, until_ns=2**63)
            assert merge(clean[:1] + clean[2:]).incomplete
            assert not merge(reversed(clean)).incomplete
            assert not merge(clean[1:] * 2).incomplete
        first = pages[0]
        assert first.checkpoint.cursor == str(size)
        resumed = [("local", first)]
        for _ in range(2):
            resumed.extend([
                ("local", page)
                async for page in read(page_size=size, checkpoint=first.checkpoint)
            ])
        timeline = merge_history(resumed, since_ns=0, until_ns=2**63)
        assert dict(timeline.count_by(field="data.userid")) == {"KU_a": 1, "KU_b": 2}
        failure = None
        try:
            await anext(
                iter_history(
                    host,
                    HistorySelection((7, 200), START, END),
                    checkpoint=first.checkpoint,
                )
            )
        except DstError as error:
            failure = str(error)
        assert failure
        assert "different history selection" in failure


async def check_user_history(
    directory: Path,
    body: dict,
    coverage: JournalRecord,
    public: JournalRecord,
    invalid: list[JournalRecord],
) -> None:
    user_fields = {
        "_SYSTEMD_UNIT": "user@1000.service",
        "_SYSTEMD_USER_UNIT": UNIT,
        "_UID": str(os.geteuid()),
    }
    rows = (
        *(replace(row, fields=user_fields) for row in invalid),
        entry(13, COVERAGE_NAME, body, sequence=None, instance="system"),
        replace(
            entry(14, COVERAGE_NAME, body, sequence=None, instance="spoof"),
            fields={"UNIT": UNIT},
        ),
        replace(coverage, fields=user_fields),
        public,
    )
    host = journal_host(directory, rows, user=True)
    [prior] = [
        page
        async for page in iter_history(
            host, HistorySelection((7,), START, END, coverage_only=True)
        )
    ]
    pattern = json.loads((directory / "journal.args").read_text().splitlines()[-1])[
        "--grep"
    ]
    assert re.search(pattern, coverage.message)
    assert not re.search(pattern, public.message)
    assert [(row.uid, row.agent_instance_id) for row in prior.coverage] == [
        (uid(2), "agent-1")
    ]
    assert prior.rejected == len(invalid)
    assert prior.checkpoint.cursor == str(len(rows) - 1)
    assert prior.records == ()
    direct = observation_from_journal(
        replace(coverage, fields=user_fields | {"MESSAGE": coverage.message}),
        user=True,
    )
    assert isinstance(direct, CoverageChange)
    assert RoomStream.from_journal(direct) == RoomStream.from_journal(prior.coverage[0])
    user_gameplay = replace(public, fields=user_fields | {"MESSAGE": public.message})
    assert HistoryRecord.from_journal(user_gameplay) is None
    record = HistoryRecord.from_journal(user_gameplay, user=True)
    assert record is not None
    assert record.unit == UNIT
    assert record.uid == uid(3)
    for plain in (
        None,
        [255, 254],
        ["server started", "server stopped"],
        ["server started", list(b"x" * 70_000)],
    ):
        raw = replace(user_gameplay, fields=user_fields | {"MESSAGE": plain})
        assert HistoryRecord.from_journal(raw, user=True) is None
    for field in (
        list(public.message.encode().replace(b"KU_a", b"KU_\xff")),
        [public.message, public.message],
        ["server started", list(b"DST_RECORD|" + b"x" * 70_000)],
    ):
        bad = replace(user_gameplay, fields=user_fields | {"MESSAGE": field})
        failure = None
        try:
            HistoryRecord.from_journal(bad, user=True)
        except DstError as error:
            failure = str(error)
        assert failure
        assert "InvalidEnvelope" in failure


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as temp:
        asyncio.run(check_history(capture_body(), Path(temp)))
