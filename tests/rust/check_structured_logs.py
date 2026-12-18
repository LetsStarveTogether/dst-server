"""Check Netdata projections and live batches with isolated readers."""

import asyncio
import json
import sys
import tempfile
from dataclasses import replace
from datetime import UTC, datetime, timedelta
from pathlib import Path
from unittest.mock import AsyncMock

sys.path.insert(0, str(Path(__file__).resolve().parent))
from check_history import capture_body, coverage_rows, journal_host
from dst_server import AgentClient, DstError, LocalHost
from dst_server._native import decode_room_message
from dst_server.history import (
    EventFilter,
    HistoryRecord,
    LiveHistory,
    LiveHistoryBatch,
    RoomStream,
    merge_history,
    read_timeline,
    subscribe_history,
)
from dst_server.logs import JournalRecord, NetdataLogs

START = datetime(2026, 11, 22, tzinfo=UTC)
UID = "01ARZ3NDEKTSV4RRFFQ69G5FAV"
PLUGIN = """
import json, sys
args = dict(a.split('=', 1) for a in sys.argv[2:])
is_coverage = 'event_name=dst.telemetry.coverage' in args['--filter']
assert args['--tenant'] == 'fixture'
assert 'Caves,East' not in args['--filter'] and 'room,1' not in args['--filter']
assert (('--query' in args) != is_coverage)
since, until = int(args['--since']), int(args['--until'])
name = 'dst.telemetry.coverage' if is_coverage else 'dst.player.ate'
if is_coverage and args['--name'] == 'broken':
    sys.exit(8)
fields = [
    ('event_name', name),
    ('attributes.log.record.uid', '01ARZ3NDEKTSV4RRFFQ69G5FAV'),
    ('attributes.dst.shard.name', 'Caves,East'),
    ('resource.attributes.dst.cluster.name', 'room,1'),
    ('resource.attributes.service.instance.id', 'agent-1'),
    ('body.feeder.userid', 'KU_a.b'), ('body.food','pie'),
]
rows = [fields] if is_coverage else [fields, fields] + [
    fields + [(key, 'other')] for key in (
        'attributes.dst.shard.name',
        'resource.attributes.service.name',
        'resource.attributes.service.namespace',
    )
]
for row in rows:
    print(json.dumps({'timestamp_ns': since*10**9+2000, 'fields': row}))
matched = len(rows) + int(not is_coverage)
print(f'matched={matched} returned={len(rows)} window={since}..{until}',
      file=sys.stderr)
"""


async def check_search(directory: Path) -> None:
    plugin = directory / "plugin"
    plugin.write_text(f"#!{sys.executable}\n{PLUGIN}")
    plugin.chmod(0o755)
    reader = NetdataLogs(plugin)
    host = journal_host(directory, [], node="north")
    predicate = EventFilter(
        events=("dst.player.ate",), shards=("Caves,East",), userid="KU_a.b"
    )
    for service in ("dst-server", "broken"):
        source = RoomStream(1, service, "", "room,1", "agent-1", tenant="fixture")
        result = await reader.search(
            source,
            since=START + timedelta(microseconds=1),
            until=START + timedelta(microseconds=3),
            filter=predicate,
            fields=("body.food",),
            limit=5,
        )
        page = result.gameplay
        assert [row.uid for row in page.hits] == [UID, UID]
        assert [row.fields for row in page.hits] == [(("body.food", "pie"),)] * 2
        assert page.distinct_uids == 1
        assert page.unverified == 3
        assert page.matched_candidates == 6
        assert page.truncated
        assert result.native_since == START
        assert result.native_until == START + timedelta(seconds=1)
        if service == "broken":
            assert result.coverage.error
            assert result.coverage.matched_candidates is None
        else:
            assert result.coverage.hits[0].event_name == "dst.telemetry.coverage"
            assert result.coverage.error is None
        timeline = await read_timeline(
            host,
            "north",
            [1],
            since=result.since,
            until=result.until,
            filter=predicate,
            netdata=reader,
            streams=[source],
            limit=5,
        )
        assert not timeline.failures
        assert timeline.incomplete
        (item,) = timeline.entries
        assert item.uid == UID
        assert len(item.occurrences) == 2 + len(result.coverage.hits)
        assert item.conflict == (service != "broken")


def event(player: str) -> dict:
    return {
        "event_name": "dst.client.authenticated",
        "body": {"userid": player},
        "observed_timestamp_ns": 100,
        "resource": {},
        "attributes": {
            "log.record.uid": UID,
            "dst.cluster.name": "one",
            "dst.shard.name": "Forest",
            "dst.game.attempt.id": UID,
            "dst.runtime.generation": 1,
            "dst.event.sequence": 1,
            "dst.tick": 1,
            "dst.monotonic_ms": 1,
        },
    }


def live_host(stream: AsyncMock, lifecycle: AsyncMock) -> AsyncMock:
    host = AsyncMock(spec=LocalHost)
    client = host.connect.return_value.__aenter__.return_value
    client.subscribe.side_effect = [stream, lifecycle]
    stream.__aenter__.return_value._subscription = stream
    lifecycle.__aenter__.return_value._subscription = lifecycle
    return host


EMPTY_BATCH = {
    "observations": [],
    "observation_indices": [],
    "auxiliary": [],
    "auxiliary_indices": [],
    "rejections": [],
    "dropped": 0,
    "closed": True,
}


async def check_live() -> None:
    stream, lifecycle = AsyncMock(), AsyncMock()
    host = live_host(stream, lifecycle)
    log = event("KU_a")
    log["attributes"]["custom"] = {"value": 42}
    log["resource"]["tenant"] = "test"
    observation = decode_room_message(
        "DST_RECORD|" + json.dumps(log), "dst-001.service", False, None
    )
    assert observation is not None
    stream.next_history.side_effect = [
        {**EMPTY_BATCH, "dropped": 7, "closed": False},
        {
            **EMPTY_BATCH,
            "observations": [observation],
            "observation_indices": [2],
            "rejections": [{"index": 1, "reason": "invalid_gameplay"}],
            "dropped": 3,
        },
    ]
    lifecycle.next_history.return_value = {
        **EMPTY_BATCH,
        "auxiliary": [{"event": "room_status", "status": {"active": True}}],
        "auxiliary_indices": [0],
        "dropped": 2,
    }
    async with subscribe_history(
        host, 1, filter=EventFilter(userid="KU_a"), buffer_batches=1
    ) as live:
        batches = [batch async for batch in live]
    game = [b for b in batches if b.stream == "events"]
    assert game[0].dropped == 7
    assert not game[0].observations
    last = game[1]
    assert last.closed
    assert last.dropped == 3
    assert last.observation_indices == (2,)
    assert last.rejections == ({"index": 1, "reason": "invalid_gameplay"},)
    (record,) = last.observations
    assert record.uid == UID
    assert record.attributes["custom"] == {"value": 42}
    assert record.resource["tenant"] == "test"
    assert observation["kind"] == "gameplay"
    [status] = [b for b in batches if b.stream == "lifecycle"]
    assert status.auxiliary[0]["event"] == "room_status"
    assert status.dropped == 2
    assert status.closed
    stream.__aexit__.assert_awaited_once()
    lifecycle.__aexit__.assert_awaited_once()
    await check_live_arguments()
    await check_live_disconnect()
    await check_live_cancellation()


async def check_live_arguments() -> None:
    host = AsyncMock(spec=LocalHost)
    for key, value in [
        ("filter", {}),
        ("filter", {"userid": "fixture"}),
        ("buffer_batches", float("nan")),
        ("buffer_batches", True),
        ("buffer_batches", 0),
        ("max_items", True),
        ("max_items", 1.5),
        ("max_items", 513),
    ]:
        try:
            async with subscribe_history(host, 1, **{key: value}):  # ty: ignore[invalid-argument-type]
                raise AssertionError(key)
        except DstError as exc:
            reason = str(exc)
        assert key in reason
    host.connect.assert_not_called()


async def check_live_socket(socket: str) -> None:
    journal, _ = coverage_rows(capture_body())
    coverage = json.loads(journal.message.removeprefix("DST_RECORD|"))
    status = {"event": "room_status", "status": {}}
    host = AsyncMock(spec=LocalHost)
    client = await AgentClient.connect(socket)
    host.connect.return_value = client
    async with (
        asyncio.timeout(5),
        subscribe_history(host, 1, filter=EventFilter(userid="KU_a")) as live,
    ):

        async def publish(**streams: list) -> None:
            await client.call(
                "edit_configuration", {"changes": [("/cluster/publish", streams)]}
            )

        await publish(events=[event("KU_b"), {}, event("KU_a")])
        batch = await anext(live)
        assert batch.stream == "events"
        assert batch.observation_indices == (2,)
        assert batch.rejections == ({"index": 1, "reason": "invalid_envelope"},)
        [record] = batch.observations
        assert isinstance(record, HistoryRecord)
        assert record.uid == UID
        assert record.event["data"]["userid"] == "KU_a"

        await publish(lifecycle=[coverage, status])
        first = await anext(live)
        await publish(lifecycle=[status, coverage])
        last = await anext(live)
        assert (first.observation_indices, first.auxiliary_indices) == ((0,), (1,))
        assert (last.observation_indices, last.auxiliary_indices) == ((1,), (0,))

        await check_delayed_receipts(host, live, batch, journal)


async def check_delayed_receipts(
    host: AsyncMock, live: LiveHistory, batch: LiveHistoryBatch, journal: JournalRecord
) -> None:
    registration = live.registered_at
    receipt = registration + timedelta(seconds=1)
    delayed_uid = "01ARZ3NDEKTSV4RRFFQ69G5FAW"

    # Both writes arrive after registration. Only one also reached RPC.
    receipts = []
    for uid in (UID, delayed_uid):
        row = event("KU_a")
        row["attributes"]["log.record.uid"] = uid
        receipts.append(
            replace(
                journal,
                fields={"_SYSTEMD_UNIT": "dst-001.service"},
                timestamp=receipt,
                message="DST_RECORD|" + json.dumps(row),
            )
        )
    with tempfile.TemporaryDirectory() as directory:
        host.read_history.side_effect = journal_host(
            Path(directory), receipts
        ).read_history
        async for page in live.backfill(
            registration - timedelta(days=1), until=registration
        ):
            assert not page.records
        [backfill] = [
            page
            async for page in live.backfill(
                registration, until=receipt + timedelta(seconds=1)
            )
        ]
    result = merge_history(
        [("local", batch), ("local", backfill)], since_ns=0, until_ns=101
    )
    assert [item.uid for item in result.entries] == [UID, delayed_uid]
    assert result.entries[0].sources == {"journal", "live"}
    assert result.count_by(field="data.userid") == [("KU_a", 2)]
    assert result.incomplete  # The malformed live record remains visible.


async def check_live_disconnect() -> None:
    events, lifecycle = AsyncMock(), AsyncMock()
    error = ConnectionError("fixture disconnected")
    events.next_history.side_effect = error
    lifecycle.next_history.return_value = {**EMPTY_BATCH, "dropped": 3}
    async with (
        asyncio.timeout(2),
        subscribe_history(live_host(events, lifecycle), 1) as live,
    ):
        batches = {batch.stream: batch async for batch in live}
        assert batches["events"].error is error
        data = json.loads(json.dumps(batches["events"].to_dict()))
        assert data["error"]["message"] == "fixture disconnected"
        assert batches["events"].dropped is None
        assert not batches["events"].closed
        assert batches["lifecycle"].closed
        assert batches["lifecycle"].dropped == 3
        assert batches["lifecycle"].error is None
        assert await anext(live, None) is None


async def check_live_cancellation() -> None:
    events, lifecycle = AsyncMock(), AsyncMock()
    started, cancelled = asyncio.Event(), asyncio.Event()

    async def pending(_: int, _where: dict) -> None:
        started.set()
        try:
            await asyncio.Event().wait()
        finally:
            cancelled.set()

    events.next_history.side_effect = lifecycle.next_history.side_effect = pending
    reader = None

    async def subscribe() -> None:
        nonlocal reader
        async with subscribe_history(live_host(events, lifecycle), 1) as live:
            reader = asyncio.create_task(anext(live, None))
            await asyncio.Event().wait()

    async with asyncio.timeout(2):
        owner = asyncio.create_task(subscribe())
        await started.wait()
        owner.cancel()
        await asyncio.gather(owner, return_exceptions=True)
        assert owner.cancelled()
        assert cancelled.is_set()
        assert reader is not None
        assert await reader is None
        events.__aexit__.assert_awaited_once()
        lifecycle.__aexit__.assert_awaited_once()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory() as temp:
        asyncio.run(check_search(Path(temp)))
        asyncio.run(check_live())
