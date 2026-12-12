"""Exercise the installed native Klei binding against a local HTTP service."""

import asyncio
import json
import sys
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import assert_type

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _check_helpers import assert_raises
from dst_server import DstError, KleiClient
from dst_server.klei import (
    KleiEndpoints,
    Lobby,
    LobbyFilter,
    LobbyQuery,
    LobbyRows,
    Player,
    Region,
    Room,
    RoomFilter,
    RoomQuery,
    SearchSummary,
    Secondary,
    Version,
    parse_room_data,
    parse_room_progress,
)

TOKEN = "local-binding-test-credential"  # ruff: ignore[hardcoded-password-string] - loopback fixture credential
STARTED = threading.Event()
DISCONNECTED = threading.Event()
GET_REQUESTS: list[str] = []
DETAIL_REQUESTS: list[str] = []
CANDIDATES = ["example", "changed", "empty", "older", "unknown", "missing", "failed"]


def lobby_row() -> dict:
    return {
        "__rowId": "example",
        "row_id": "extension",
        "__addr": "127.0.0.1",
        "name": "DST cluster",
        "port": 10999,
        "host": "KU_HOST",
        "connected": 3,
        "maxconnections": 6,
        "v": 736959,
        "allownewplayers": True,
        "clanonly": False,
        "clienthosted": False,
        "dedicated": True,
        "fo": False,
        "lanonly": False,
        "mods": True,
        "password": False,
        "pvp": False,
        "serverpaused": False,
        "platform": 1,
        "session": "session-id",
        "guid": "guid",
        "intent": "social",
        "tags": "friends, DST",
        "season": "mod_winter",
        "steamroom": "steam-room",
        "secondaries": {"2": {"id": "2", "__addr": "127.0.0.2", "extra": 42}},
        "future_field": {
            "exact": 9_007_199_254_740_993,
            "nested": [None, False, 0, "", 0.25],
        },
    }


class Handler(BaseHTTPRequestHandler):
    def log_message(self, format: str, *_: object) -> None:
        pass

    def respond(self, value: object, status: int = 200) -> None:
        data = value.encode() if isinstance(value, str) else json.dumps(value).encode()
        self.send_response(status)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self) -> None:
        GET_REQUESTS.append(self.path)
        if self.path == "/builds":
            self.respond({
                "release": [736950, "unknown", "736959"],
                "updatebeta": ["unknown"],
            })
        elif self.path == "/regions":
            self.respond({"LobbyRegions": [{"Region": "us-east-1"}]})
        elif self.path == "/versions":
            self.respond(
                '<li class="cCmsRecord_row" data-rowID="2754">'
                '<a href="https://example.test/736959" '
                'class="cRelease" data-currentRelease>'
                '<h3 class="ipsType_sectionHead">736959 '
                '<span class="ipsBadge">Release</span></h3>'
                '<div class="ipsDataItem_meta">Released 06/11/26...</div></a></li>'
                '<li class="cCmsRecord_row"><a href="/736999" class="cRelease">'
                '<h3 class="ipsType_sectionHead">736999 '
                '<span class="ipsBadge">Test</span></h3>'
                '<div class="ipsDataItem_meta">Released 06/10/26</div></a></li>'
            )
        elif self.path == "/lobby/us-east-1-Steam":
            self.respond({
                "GET": [
                    lobby_row() | {"v": -1},
                    lobby_row(),
                    lobby_row() | {"port": "bad"},
                ]
            })
        elif self.path.startswith("/search/"):
            self.search()
        elif self.path.startswith("/fail/") or self.path == "/lobby/eu-central-1-Steam":
            self.respond(TOKEN, 503)
        elif self.path.startswith("/lobby/"):
            self.respond({"GET": []})
        elif self.path == "/slow":
            STARTED.set()
            if not self.rfile.read(1):
                DISCONNECTED.set()
        else:
            self.respond({}, 404)

    def search(self) -> None:
        if self.path == "/search/us-east-1-Steam":
            rows = [lobby_row() | {"__rowId": row_id} for row_id in CANDIDATES]
            self.respond({
                "GET": [
                    *rows,
                    lobby_row() | {"connected": 1},
                    lobby_row() | {"__rowId": "private", "password": True},
                    lobby_row() | {"port": "bad"},
                ]
            })
        elif self.path == "/search/ap-east-1-Rail":
            other = lobby_row() | {"host": "KU_OTHER"}
            del other["fo"]
            self.respond({
                "GET": [
                    lobby_row(),
                    other,
                    lobby_row() | {"host": "KU_OTHER", "__rowId": ""},
                ]
            })
        elif self.path == "/search/ap-southeast-1-Rail":
            self.respond({"GET": [{"host": None}, {}]})
        elif self.path == "/search/eu-central-1-Steam":
            self.respond(TOKEN, 503)
        else:
            self.respond({}, 404)

    def do_POST(self) -> None:
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        assert request["__token"] == TOKEN
        row_id = request["query"]["__rowId"]
        DETAIL_REQUESTS.append(row_id)
        if row_id == "missing":
            self.respond({"GET": []})
            return
        if row_id == "failed":
            self.respond(TOKEN, 503)
            return
        row = lobby_row() | {
            "__rowId": row_id,
            "password": row_id == "changed",
            "tick": 12345,
            "clientmodsoff": False,
            "nat": 1,
            "data": (
                "-- lobby\nreturn {day=9,dayselapsedinseason=0,"
                "daysleftinseason=10000,custom='kept'}"
            ),
            "players": (
                "return {{name='Hero',netid='76561198000000002',"
                "prefab='mod_character',colour='F02D0EFF',eventlevel=1,skin='custom'}}"
            ),
        }
        if row_id == "empty":
            row["players"] = []
        if row_id == "older":
            row["data"] = "day=10"
        if row_id == "unknown":
            row["data"] = "day=compute()"
        self.respond({"GET": [row]})


async def check_versions(client: KleiClient) -> None:
    versions = await client.get_versions()
    assert isinstance(assert_type(versions[0], Version), Version)
    assert [row.type for row in versions] == ["Release", "Test"]
    assert versions[0].date == "2026-06-11"
    summary = await client.get_version_summary()
    assert summary.branch == "release"
    assert summary.build.status == "success"
    assert summary.build.value == 736959
    assert summary.announcements.status == "success"
    announcements = summary.announcements.value
    assert announcements is not None
    assert announcements.max_release == 736959
    assert announcements.max_test == 736999
    assert announcements.marked_current == [versions[0]]
    partial = await client.get_version_summary(branch="updatebeta")
    assert partial.build.status == "failure"
    assert partial.build.error is not None
    assert partial.build.error.code == "protocol"
    assert partial.announcements == summary.announcements


async def check_search(base: str) -> None:
    endpoints: KleiEndpoints = {
        "lobby": base + "/search/{region}-{platform}",
        "room": base + "/room/{region}",
    }
    public = KleiClient(endpoints=endpoints)
    criteria = LobbyFilter(
        name_contains="dst",
        tags=["DST", "friends"],
        min_free_slots=3,
        password=False,
        build=736959,
    )
    regions: list[Region] = ["us-east-1", "eu-central-1"]
    DETAIL_REQUESTS.clear()
    lobbies = await public.search_lobbies(
        filter=criteria, regions=regions, platforms=["Steam"]
    )
    with assert_raises(DstError) as missing_token:
        await public.search_rooms(regions=regions, platforms=["Steam"])
    assert missing_token.value.details == {"field": "access_token"}
    assert not DETAIL_REQUESTS
    assert [item.row_id for item in lobbies.lobbies] == CANDIDATES
    (failure,) = lobbies.lobby_errors
    assert failure.query == LobbyQuery(region="eu-central-1", platform="Steam")
    assert failure.error.details == {"status": 503}
    client = KleiClient(
        TOKEN, endpoints=endpoints, regions=regions, platforms=["Steam"]
    )
    result = await client.search_rooms(
        filter=RoomFilter(
            lobby=criteria, min_day=9, max_day=9, player_name_contains="hero"
        ),
        concurrency=2,
    )
    assert sorted(DETAIL_REQUESTS) == sorted(CANDIDATES)
    (room,) = result.rooms
    assert room.row_id == "example"
    assert assert_type(result.summary, SearchSummary).matched == 1
    assert result.summary.to_dict() == {
        "matched": 1,
        "active": 1,
        "players": 3,
        "capacity": 6,
        "invalid_lobbies": 1,
        "incomplete": True,
    }
    assert result.lobby_errors == lobbies.lobby_errors
    (room_failure,) = result.room_errors
    assert room_failure.query == RoomQuery(row_id="failed", region="us-east-1")
    assert room_failure.error.code == "transport"
    assert result.missing == [RoomQuery(row_id="missing", region="us-east-1")]
    assert result.unknown_day == [RoomQuery(row_id="unknown", region="us-east-1")]
    assert result.unknown_players == [RoomQuery(row_id="empty", region="us-east-1")]
    assert [query.row_id for query in result.unmatched] == ["changed", "older"]
    assert result.to_dict()["rooms"][0]["players"][0]["prefab"] == "mod_character"
    assert TOKEN not in repr(result)
    assert room.data is not None
    assert parse_room_data(room.data)["custom"] == "kept"
    assert parse_room_progress(room.data, room.season).to_dict() == {
        "status": "parsed",
        "season": "mod_winter",
        "day": 9,
        "dayselapsedinseason": 0,
        "daysleftinseason": 10000,
        "constant_season": True,
    }
    assert parse_room_progress(None).status == "missing"
    assert parse_room_progress("day=compute()").status == "invalid"
    with assert_raises(DstError) as raised:
        parse_room_data("day=compute()")
    assert raised.value.code == "protocol"


async def check_completeness(base: str) -> None:
    client = KleiClient(
        TOKEN,
        endpoints={
            "lobby": base + "/search/{region}-{platform}",
            "room": base + "/room/{region}",
            "builds": base + "/builds",
            "versions": base + "/versions",
        },
        branch="updatebeta",
        platforms=["Rail"],
        regions=["ap-east-1"],
    )
    summary = await client.get_version_summary()
    assert summary.branch == "updatebeta"
    assert summary.build.status == "failure"
    assert await client.get_latest_build(branch="release") == 736959
    assert not await client.get_lobbies(regions=[])
    assert (await client.search_rooms(platforms=[])).summary.matched == 0
    raw = await client.get_lobby("ap-east-1")
    assert len(raw.rows) == 1
    assert raw.invalid == 2
    criteria = RoomFilter(lobby=LobbyFilter(host="KU_HOST"))
    result = await client.search_rooms(filter=criteria)
    assert result.summary.matched == 1
    assert not result.summary.incomplete
    unknown = await client.search_rooms(filter=criteria, regions=["ap-southeast-1"])
    assert unknown.summary.invalid_lobbies == 2
    assert unknown.summary.incomplete

    failed = KleiClient(
        TOKEN,
        endpoints={"lobby": base + "/fail/{region}", "builds": base + "/fail/builds"},
        platforms=["Steam"],
    )
    empty = await failed.search_rooms()
    assert empty.summary.matched == 0
    assert empty.summary.incomplete
    assert len(empty.lobby_errors) == 4
    assert all(item.error.details == {"status": 503} for item in empty.lobby_errors)
    assert TOKEN not in json.dumps(empty.to_dict())
    for count in (0, -1, True):
        with assert_raises(DstError) as invalid:
            await failed.search_rooms(concurrency=count)
        assert invalid.value.code == "invalid"
    for timeout in (0, -1, True, float("inf")):
        with assert_raises(DstError) as invalid:
            await failed.search_lobbies(timeout=timeout)
        assert invalid.value.code == "invalid"
    with assert_raises(DstError) as invalid:
        await failed.get_latest_build(branch="")
    assert invalid.value.details == {"field": "branch"}


async def check_invalid_queries(client: KleiClient) -> None:
    GET_REQUESTS.clear()
    DETAIL_REQUESTS.clear()
    with assert_raises(DstError) as raised:
        await client.get_lobby("us-east-1")
    assert raised.value.details == {"field": "platform"}
    for condition in ({"unknown": True}, {"host": None}):
        with assert_raises(DstError):
            await client.search_lobbies(filter=condition)  # ty: ignore[invalid-argument-type]
    for condition in ({"lobby": []}, {"lobby": {"host": None}}, {"min_day": None}):
        with assert_raises(DstError) as raised:
            await client.search_rooms(filter=condition)  # ty: ignore[invalid-argument-type]
        assert raised.value.details == {"field": "filter"}
    valid = RoomQuery(row_id="example", region="us-east-1")
    for invalid in (
        ["example", "us-east-1"],
        {"region": "us-east-1"},
        {"row_id": 42, "region": "us-east-1"},
        {"row_id": "example", "region": "unknown"},
        {"row_id": "example", "region": {"us-east-1": None}},
        {"row_id": "example", "region": "us-east-1", "extra": True},
        RoomQuery(row_id="", region="us-east-1"),
    ):
        with assert_raises(DstError):
            await client.get_rooms([valid, invalid])  # ty: ignore[invalid-argument-type]
    assert not GET_REQUESTS
    assert not DETAIL_REQUESTS


async def check_batches(client: KleiClient, lobby: LobbyRows, room: Room) -> None:
    lobbies = await client.get_lobbies(
        regions=["us-east-1", "eu-central-1"], platforms=["Steam"]
    )
    assert lobbies[0].result.status == "success"
    assert lobbies[0].result.value == lobby
    failure = lobbies[1].result
    assert failure.status == "failure"
    assert failure.error is not None
    assert failure.error.details == {"status": 503}
    queries = [
        RoomQuery(row_id="example", region="us-east-1"),
        RoomQuery(row_id="missing", region="us-east-1"),
        RoomQuery(row_id="failed", region="us-east-1"),
    ]
    rooms = await client.get_rooms(queries)
    assert [item.query for item in rooms] == queries
    assert rooms[0].result.status == "success"
    assert rooms[0].result.value == room
    assert rooms[1].result.status == "success"
    assert rooms[1].result.value is None
    assert rooms[2].result.status == "failure"
    assert rooms[2].result.error is not None
    assert rooms[2].result.error.code == "transport"
    assert TOKEN not in repr(rooms)
    discovered = await client.discover_rooms()
    assert len(discovered.lobbies) == 20
    assert all(item in discovered.lobbies for item in lobbies)
    assert discovered.rooms == [rooms[0]]


async def check(client: KleiClient, base: str) -> None:
    assert await client.get_regions() == ["us-east-1"]
    await check_versions(client)
    await check_search(base)
    await check_completeness(base)
    raw = await client.get_lobby("us-east-1", "Steam")
    assert raw.invalid == 2
    (lobby,) = raw.rows
    assert isinstance(assert_type(lobby, Lobby), Lobby)
    assert lobby.row_id == "example"
    assert lobby.extra["row_id"] == "extension"
    assert lobby.addr == "127.0.0.1"
    assert lobby.secondaries is not None
    secondary = lobby.secondaries["2"]
    assert isinstance(secondary, Secondary)
    assert secondary.addr == "127.0.0.2"
    assert secondary.extra["extra"] == 42
    assert lobby.extra["future_field"] == {
        "exact": 9_007_199_254_740_993,
        "nested": [None, False, 0, "", 0.25],
    }
    assert lobby.allownewplayers is True
    room = await client.get_room("example", "us-east-1")
    assert isinstance(room, Room)
    assert room.extra == lobby.extra
    assert Room.from_dict(room.to_dict()) == room
    player = room.players[0]
    assert isinstance(assert_type(player, Player), Player)
    assert player.prefab == "mod_character"
    assert player.eventlevel == 1
    assert player.extra["skin"] == "custom"
    assert await client.get_room("missing", "us-east-1") is None
    await check_batches(client, raw, room)
    await check_invalid_queries(client)
    with assert_raises(DstError) as raised:
        await client.get_room("failed", "us-east-1")
    assert raised.value.code == "transport"
    assert raised.value.details == {"status": 503}
    assert TOKEN not in str(raised.value)
    slow = KleiClient(endpoints={"builds": base + "/slow"})
    operation = asyncio.create_task(slow.get_latest_build())
    async with asyncio.timeout(3):
        assert await asyncio.to_thread(STARTED.wait, 3)
        operation.cancel()
        result = await asyncio.gather(operation, return_exceptions=True)
        assert isinstance(result[0], asyncio.CancelledError)
        assert await asyncio.to_thread(DISCONNECTED.wait, 3)


def main() -> None:
    server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    base = f"http://127.0.0.1:{server.server_port}"
    try:
        client = KleiClient(
            TOKEN,
            endpoints={
                "builds": base + "/builds",
                "versions": base + "/versions",
                "regions": base + "/regions",
                "lobby": base + "/lobby/{region}-{platform}",
                "room": base + "/room/{region}",
            },
        )
        assert TOKEN not in repr(client)
        assert asyncio.run(client.get_latest_build()) == 736959
        assert asyncio.run(client.get_latest_build()) == 736959
        asyncio.run(check(client, base))
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=3)
    print("Python native Klei types, batches, cancellation and loop replacement passed")  # ruff: ignore[print]


if __name__ == "__main__":
    main()
