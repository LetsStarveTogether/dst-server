"""Reconcile a delayed journal, projected rows and live retries across nodes."""

import asyncio
import sys
import tempfile
from dataclasses import replace
from datetime import UTC, datetime, timedelta
from functools import partial
from pathlib import Path
from unittest.mock import AsyncMock

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _check_helpers import assert_raises
from check_history import CHAT, entry, journal_host, uid
from dst_server import (
    EventFilter,
    HistoryPage,
    LiveHistoryBatch,
    NetdataLogs,
    RemoteHost,
    RoomId,
    RoomStream,
    TelemetryHistory,
    merge_history,
    read_timeline,
)
from dst_server.history import HistoryRejection, HistorySource
from dst_server.telemetry_history import TelemetryHit, TelemetryPage

NS = 1_798_000_000_123_456_789
START = datetime.fromtimestamp(NS // 10**9, UTC).replace(microsecond=123456)
END = START + timedelta(microseconds=1)
RECEIVED = END + timedelta(seconds=1)
CHAT_EVENT = "dst.player.public_chat"
MEAL = "dst.player.ate"
WHERE = EventFilter(events=(MEAL, CHAT_EVENT), userid="KU_a")
NORTH = RoomId("north", 7)


async def journal(directory: Path) -> HistoryPage:
    player = {"userid": "KU_a", "prefab": "wilson", "guid": 1}
    meal = {"player": player, "feeder": player, "food": "pie"}
    chat = entry(2, CHAT_EVENT, CHAT, instance="agent")
    rows = [
        entry(1, "dst.client.authenticated", {"userid": "KU_a"}),
        chat,
        chat,
        entry(3, MEAL, meal, instance="agent"),
    ]
    host = journal_host(directory, [replace(row, timestamp=RECEIVED) for row in rows])
    read = partial(
        read_timeline, host, "north", [7], since=START, until=END, where=WHERE
    )
    early = await read()
    assert early.entries == ()
    read = partial(read, receipt_until=RECEIVED + timedelta(seconds=1))
    budget = await read(page_size=1, max_pages=1)
    assert budget.incomplete
    assert len(budget.pages) == 1
    assert not budget.entries
    result = await read()
    assert result.since_ns == NS - 789
    assert result.until_ns == NS + 211
    assert not result.incomplete
    assert result.counts("room", "shard", "session_id", "generation", "event") == {
        (NORTH, "forest", None, 1, CHAT_EVENT): 1,
        (NORTH, "forest", None, 1, MEAL): 1,
    }
    (player_activity,) = result.player_activity().values()
    assert player_activity.events == {CHAT_EVENT: 1, MEAL: 1}
    assert player_activity.roles == {
        (CHAT_EVENT, "userid"): 1,
        (MEAL, "player.userid"): 1,
        (MEAL, "feeder.userid"): 1,
    }
    [(node, page)] = result.pages
    assert node == NORTH.node
    assert isinstance(page, HistoryPage)
    assert page.records[0].receipt_time == RECEIVED
    warned = await read(page_size=2)
    last = warned.pages[-1][1]
    assert isinstance(last, HistoryPage)
    assert last.diagnostics == "warning"
    assert warned.incomplete
    assert warned.counts() == result.counts()
    return page


def projections(source: RoomStream) -> TelemetryHistory:
    chat = TelemetryHit(NS, (("body.userid", "KU_a"),), uid(2), CHAT_EVENT, "forest")
    marker = replace(chat, fields=(), event_name="dst.telemetry.coverage", uid=uid(5))
    only = replace(chat, uid=uid(4), timestamp_ns=NS + 1)
    gameplay = TelemetryPage(
        (chat, chat, only), 3, 3, 2, 0, False, None, "observed", "", False
    )
    coverage = replace(
        gameplay,
        hits=(marker,),
        matched_candidates=1,
        returned_candidates=1,
        distinct_uids=1,
    )
    return TelemetryHistory(
        source,
        WHERE,
        START,
        END,
        START.replace(microsecond=0),
        START.replace(microsecond=0) + timedelta(seconds=1),
        (),
        5,
        gameplay,
        coverage,
    )


def check_merge(page: HistoryPage, history: TelemetryHistory) -> None:
    chat = replace(page.records[0], cursor=None, receipt_time=None)
    live = LiveHistoryBatch(7, "events", (chat,), (), (), 0, False)
    pages = [("north", page), ("north", history), ("north", live), ("south", page)]
    result = merge_history(pages, since_ns=NS, until_ns=NS + 2)
    first, meal, marker, _, _, only = result.entries
    assert first.sources == {"netdata", "journal", "live"}
    assert len(first.occurrences) == 5
    live_first = merge_history(reversed(pages), since_ns=NS, until_ns=NS + 2)
    assert live_first.entries[0].record == page.records[0]
    assert meal.sources == {"journal"}
    assert marker.record is None
    assert marker.uid == uid(5)
    assert only.sources == {"netdata"}
    assert only.record is None
    assert result.counts() == {(CHAT_EVENT,): 2, (MEAL,): 2}
    assert sorted(result.counts("run").values()) == [2, 2]
    assert set(result.player_activity()) == {
        (NORTH, "KU_a"),
        (RoomId("south", 7), "KU_a"),
    }
    assert result.public_summary() == {
        "gameplay": 4,
        "coverage": 0,
        "projected_only": 2,
        "conflicts": 0,
        "incomplete": False,
    }
    tail = merge_history(pages, since_ns=NS + 1, until_ns=NS + 2)
    assert tail.entries == (only,)
    assert not merge_history(pages, since_ns=NS - 1, until_ns=NS).entries
    assert merge_history(
        [("north", replace(live, dropped=1))], since_ns=NS, until_ns=NS + 1
    ).incomplete
    for truncated in (True, None):
        limited = replace(
            history, coverage=replace(history.coverage, truncated=truncated)
        )
        assert merge_history(
            [("north", limited)], since_ns=NS, until_ns=NS + 2
        ).incomplete
    hit = history.gameplay.hits[0]
    for other in (
        replace(hit, fields=(("body.userid", "KU_b"),)),
        replace(hit, fields=(("body.emote", "true"),)),
        replace(hit, event_name=MEAL),
        replace(hit, timestamp_ns=NS + 1),
    ):
        changed = replace(history, gameplay=replace(history.gameplay, hits=(other,)))
        merged = merge_history(
            [("north", page), ("north", changed)], since_ns=NS, until_ns=NS + 2
        )
        assert merged.entries[0].conflict
        assert merged.entries[0].record is None
        assert merged.counts() == {(MEAL,): 1}
        assert merged.incomplete


def check_full_copies(page: HistoryPage) -> None:
    chat = page.records[0]
    for left, right, conflict in (
        (False, 0, True),
        ([{"flag": True}], [{"flag": 1}], True),
        (1, 1.0, True),
        ({"key": None}, {}, True),
        ([0, None], [0], True),
        ({"a": [True, None], "b": 1.0}, {"b": 1.0, "a": [True, None]}, False),
    ):
        copies = tuple(
            replace(chat, attributes=chat.attributes | {"extra": value})
            for value in (left, right)
        )
        result = merge_history(
            [("north", replace(page, observations=copies))],
            since_ns=NS,
            until_ns=NS + 1,
        )
        (item,) = result.entries
        assert item.conflict is conflict, (left, right)
        assert result.counts() == ({} if conflict else {(CHAT_EVENT,): 1})


def check_projected_fields(page: HistoryPage, history: TelemetryHistory) -> None:
    chat = page.records[0]
    event = chat.event.copy()
    event["data"] = CHAT | {"userid": None}
    chat = replace(chat, event=event)
    event = event.copy()
    event["event"] = "dst.server.presence"
    event["data"] = {"players": [{"loaded": None}, {"loaded": True}]}
    roster = replace(chat, event=event)
    meal = page.records[-1]
    attributes = meal.attributes | {"ratio": 1.0, "counter": 2**53 + 1, "extra": None}
    meal = replace(meal, attributes=attributes)
    for row, key, value, conflict in (
        (chat, "body.userid", "KU_b", True),
        (chat, "body.emote", "false", False),
        (roster, "body.players[].loaded", "true", False),
        (roster, "body.players[].loaded", "false", True),
        (meal, "body.player.guid", "1", False),
        (meal, "body.player.guid", "2", True),
        (meal, "attributes.ratio", "1", False),
        (meal, "attributes.ratio", "1.5", True),
        (meal, "attributes.counter", str(2**53 + 1), False),
        (meal, "attributes.counter", str(2**53), True),
        (meal, "attributes.extra", "supplement", True),
        (meal, "attributes.unknown", "supplement", False),
        (meal, "body.unknown", "supplement", False),
    ):
        journal_page = replace(page, observations=(row,))
        hit = TelemetryHit(NS, ((key, value),), row.uid, row.event["event"], row.shard)
        projected = replace(history, gameplay=replace(history.gameplay, hits=(hit,)))
        result = merge_history(
            [("north", projected), ("north", journal_page)],
            since_ns=NS,
            until_ns=NS + 1,
        )
        assert result.entries[0].conflict is conflict, (key, value)
        assert result.counts() == ({} if conflict else {(row.event["event"],): 1})


async def check_streams(page: HistoryPage, history: TelemetryHistory) -> None:
    class Alias(EventFilter):
        pass

    source = history.source
    other = replace(source, tenant="other")
    streams = [source, other, source]

    def change_streams(*_: object, **__: object) -> HistoryPage:
        streams.append(replace(source, room=8))
        return page

    host = AsyncMock(spec=HistorySource)
    host.history_page.side_effect = change_streams
    netdata = AsyncMock(spec=NetdataLogs)
    netdata.search.side_effect = [history, replace(history, source=other)]
    result = await read_timeline(
        host,
        "north",
        [7],
        since=START,
        until=END,
        receipt_until=page.selection.until,
        where=Alias(WHERE.events, WHERE.shards, WHERE.userid),
        netdata=netdata,
        streams=streams,
        limit=5,
    )
    assert [call.args[0] for call in netdata.search.await_args_list] == [source, other]
    assert not result.failures
    assert len(result.entries[0].occurrences) == 6


async def check_scope(page: HistoryPage, history: TelemetryHistory) -> None:
    host = AsyncMock(spec=HistorySource)
    host.history_page.return_value = page
    read = partial(
        read_timeline,
        host,
        "north",
        since=START,
        until=END,
        receipt_until=page.selection.until,
        where=WHERE,
    )
    wrong = await read([8])
    assert wrong.incomplete
    assert not wrong.entries
    assert not wrong.pages
    assert len(wrong.failures) == 1
    for rejected in (
        await read([7], where=EventFilter(userid="KU_b")),
        await read([7], receipt_until=END),
        await read([7], namespace="other"),
    ):
        assert rejected.failures
        assert not rejected.pages
    both = replace(page, selection=replace(page.selection, rooms=(8, 7)))
    host.history_page.return_value = both
    equivalent = await read([7, 8, 7])
    assert equivalent.counts() == {(CHAT_EVENT,): 1, (MEAL,): 1}
    assert not equivalent.failures

    rejection = HistoryRejection("dst-008.service", "1", RECEIVED, "invalid_envelope")
    for invalid in (
        replace(both, visible_units=()),
        replace(both, rejections=(rejection,)),
        replace(both, visible_units=both.visible_units * 2),
        replace(
            both,
            observations=(),
            visible_units=(*both.visible_units, rejection.unit),
            candidates_read=1,
        ),
    ):
        host.history_page.return_value = invalid
        rejected = await read([7, 8])
        assert rejected.failures
        assert not rejected.pages

    chat = page.records[0]
    other = chat.event.copy()
    other["data"] = CHAT | {"userid": "KU_b"}
    for invalid in (
        replace(chat, unit="dst-008.service"),
        replace(chat, receipt_time=page.selection.until),
        replace(chat, event=other),
    ):
        host.history_page.return_value = replace(page, observations=(chat, invalid))
        rejected = await read([7])
        assert not rejected.pages
        assert rejected.incomplete

    host.history_page.return_value = page
    netdata = AsyncMock(spec=NetdataLogs)
    chat_hit = history.gameplay.hits[0]
    different = replace(
        chat_hit,
        fields=(*chat_hit.fields, ("resource.attributes.service.instance.id", "other")),
    )
    ambiguous = replace(chat_hit, fields=(*chat_hit.fields, ("body.userid", "KU_b")))
    invalid_hits = (
        different,
        ambiguous,
        replace(chat_hit, uid=[]),
        replace(chat_hit, timestamp_ns=float(NS)),
    )
    for bad in (
        replace(history, source=replace(history.source, room=9)),
        replace(history, source=replace(history.source, instance_id="other")),
        replace(history, where=EventFilter()),
        replace(history, since=START - timedelta(hours=1)),
        *(
            replace(history, gameplay=replace(history.gameplay, hits=(chat_hit, hit)))
            for hit in invalid_hits
        ),
    ):
        netdata.search.return_value = bad
        result = await read([7], netdata=netdata, streams=[history.source], limit=5)
        assert result.pages == (("north", page),)
        assert result.incomplete
        assert len(result.failures) == 1


async def check_failures(page: HistoryPage, history: TelemetryHistory) -> None:
    host = AsyncMock(spec=RemoteHost, node="north")
    with assert_raises(ValueError, match="node"):
        await read_timeline(host, "south", [7], since=START, until=END)
    host.history_page.assert_not_called()
    where = EventFilter()
    page = replace(page, selection=replace(page.selection, where=where))
    first = replace(
        page, has_more=True, checkpoint=replace(page.checkpoint, cursor="prior")
    )
    host.history_page.side_effect = [first, OSError("private path")]
    netdata = AsyncMock(spec=NetdataLogs)
    failed = replace(
        history.coverage, hits=(), error="private diagnostics", truncated=None
    )
    netdata.search.return_value = replace(history, coverage=failed, where=where)
    source = history.source
    read = partial(
        read_timeline,
        host,
        "north",
        [7],
        since=START,
        until=END,
        receipt_until=page.selection.until,
        where=where,
        netdata=netdata,
        streams=[source],
        limit=5,
    )
    result = await read()
    netdata.search.assert_awaited_once_with(
        source, since=START, until=END, where=where, limit=5
    )
    (failure,) = result.failures
    assert isinstance(failure.error, OSError)
    assert result.incomplete
    assert result.entries[-1].uid == uid(4)
    assert result.pages[-1][1] is netdata.search.return_value
    assert all(isinstance(v, int) for v in result.public_summary().values())
    for field, value in (
        ("uid", []),
        ("uid", 2),
        ("observed_timestamp_ns", str(NS)),
        ("observed_timestamp_ns", True),
        ("attributes", []),
        ("event", {"event": CHAT_EVENT}),
    ):
        bad = replace(page.records[0], **{field: value})
        host.history_page.side_effect = [first, replace(page, observations=(bad,))]
        rejected = await read()
        (failure,) = rejected.failures
        assert failure.source == page.selection
        assert isinstance(failure.error, ValueError)
        assert rejected.pages == result.pages
        assert rejected.entries == result.entries
    with assert_raises(ValueError, match="rooms"):
        await read_timeline(
            host,
            "north",
            [8],
            since=START,
            until=END,
            netdata=netdata,
            streams=[source],
        )
    with assert_raises(ValueError, match="positive"):
        await read_timeline(host, "north", [7], since=START, until=END, max_pages=0)


async def main(directory: Path) -> None:
    page = await journal(directory)
    history = projections(RoomStream.from_journal(page.records[0]))
    await check_scope(page, history)
    check_merge(page, history)
    check_full_copies(page)
    check_projected_fields(page, history)
    await check_streams(page, history)
    await check_failures(page, history)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as temp:
        asyncio.run(main(Path(temp)))
