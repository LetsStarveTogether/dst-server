"""Verify save snapshots, player identities and entity filters in the SDK and CLI."""

import asyncio
import sys
import tempfile
from functools import partial
from pathlib import Path
from zipfile import ZIP_DEFLATED, ZipFile

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _check_helpers import SAVED_WORLD, assert_raises, cli_json, run_cli
from dst_server import DstError, saves

SESSION = "Master/save/session/0123456789ABCDEF"
PLAYER = f"{SESSION}/A7H8MC6JHT1V/0000000002"


def _world(cycles: int, prefab: str) -> bytes:
    progress = (
        f'world_network={{persistdata={{clock={{cycles={cycles},phase="dusk"}},'
        'seasons={season="winter"}}},'
        f"ents={{{prefab}="
        "{{id=101,x=2.5,z=-3.5,data={}}}}"
    )
    return SAVED_WORLD.replace(b"ents={}", progress.encode()).replace(
        b"meta={", b'meta={seed=42,mod=loadstring("opaque"),'
    )


def _fixture(room: Path, archive: Path) -> None:
    lua = b'return {prefab="wendy",data={is_ghost=true,health={health=150}}}'
    size = len(lua)
    assert size < 256
    files = {
        "cluster.ini": b"[NETWORK]\ncluster_name = Test\n",
        "Master/server.ini": b"[SHARD]\nis_master = true\n",
        "Master/save/shardindex": (
            b'KLEI     1 return {server={},session_id="0123456789ABCDEF"}'
        ),
        "Caves/server.ini": b"[SHARD]\nis_master = false\n",
        "Caves/save/shardindex": b'return {server={},session_id="CAVES"}',
        "Caves/save/session/CAVES/KU_caves001_/0000000002": b"",
        f"{SESSION}/0000000001": _world(2, "berrybush"),
        f"{SESSION}/0000000002": _world(7, "sapling"),
        PLAYER: bytes((3, size >> 1, (size & 1) << 7)) + lua + b"\x01",
        f"{SESSION}/KU_despawn1_/0000000002": b"",
        f"{SESSION}/KU_player01_/savelocation": b"location",
        f"{SESSION}/cache/junk": b"ignored",
    }
    with ZipFile(archive, "w", ZIP_DEFLATED) as zipped:
        for name, data in files.items():
            path = room / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(data)
            zipped.writestr(f"Cluster_9/{name}", data)


async def _check_room(cli: str, source: Path) -> None:
    save = partial(cli_json, cli, "save")
    inspection = await saves.inspect(source)
    assert save("inspect", source) == inspection.to_dict()
    shard = inspection.shards["Master"]
    assert shard.player_count == 2
    assert shard.world is not None
    assert shard.world.clock is not None
    assert shard.world.clock.day == 8
    assert (shard.world.seed, shard.world.entity_total) == (42, 1)
    assert shard.world.season
    assert shard.world.season.season == "winter"
    selected = ("--shard", "Master", "--snapshot", "1")
    first = await saves.inspect_world(source, shard="Master", snapshot=1)
    assert first.clock is not None
    assert first.clock.day == 3
    previous = save("inspect", source, *selected)
    assert isinstance(previous, dict)
    assert previous["shards"]["Master"] == shard.to_dict() | {"world": first.to_dict()}

    players = await saves.list_players(source, shard="Master")
    assert save("players", source, "--shard", "Master") == [
        p.to_dict() for p in players
    ]
    by_id = {p.userid: p for p in players}
    assert by_id.keys() == {"KU_despawn1", "KU_ABCDEFG_"}
    assert by_id["KU_despawn1"].state == "despawned"
    wendy = by_id["KU_ABCDEFG_"]
    assert (wendy.directory, wendy.character) == ("A7H8MC6JHT1V", "wendy")
    assert wendy.is_ghost
    assert wendy.latest_snapshot_id == 2
    assert save("players", source, "--userid", wendy.userid) == [wendy.to_dict()]

    entities = await saves.query_entities(
        source, shard="Master", prefabs=["sapling"], include_data=True
    )
    assert entities.counts_by_prefab == {"sapling": 1}
    assert entities.entities[0].id == 101
    assert entities.entities[0].data is not None
    assert (
        save("entities", source, "--shard", "Master", "--prefab", "sapling", "--data")
        == entities.to_dict()
    )
    counts = await saves.query_entities(source, shard="Master", snapshot=1, limit=0)
    assert counts.counts_by_prefab == {"berrybush": 1}
    assert counts.total_matched == 1
    assert counts.truncated
    assert not counts.entities
    assert save("entities", source, *selected, "--counts-only") == counts.to_dict()


async def _check_files(cli: str, room: Path) -> None:
    save = partial(cli_json, cli, "save")
    world = room / SESSION / "0000000001"
    first = await saves.inspect_world(world)
    assert first.clock is not None
    assert first.clock.day == 3
    assert save("inspect", world) == first.to_dict()
    entities = await saves.query_entities(world, prefabs=("berrybush",))
    assert save("entities", world, "--prefab", "berrybush") == entities.to_dict()
    player = await saves.parse_player((room / PLAYER).read_bytes(), include_raw=True)
    assert save("players", room / PLAYER, "--raw") == player.to_dict()

    opened = await saves.Save.open(room)
    players = await opened.list_players(include_raw=True)
    assert {p.shard for p in players} == {"Caves", "Master"}
    assert players == await saves.list_players(room, include_raw=True)
    assert [p for p in players if p.shard == "Master"] == await saves.list_players(
        opened, shard="Master", include_raw=True
    )
    assert (
        await opened.query_entities("Master", snapshot=1, prefabs=("berrybush",))
        == entities
    )
    # A damaged player must not prevent reading a different player.
    (room / SESSION / "KU_player01_/0000000003").write_bytes(b"corrupt")
    assert save("players", room, "--userid", "KU_ABCDEFG_")
    with assert_raises(DstError) as damaged:
        await opened.list_players()
    assert "KU_player01_" in str(damaged.value)
    for source in (room, opened):
        with assert_raises(TypeError):
            await saves.query_entities(source, shard="Master", prefabs="sapling")  # ty: ignore[invalid-argument-type]
    for read in (saves.inspect_world, saves.query_entities):
        with assert_raises(DstError) as no_shard:
            await read(opened)
        assert no_shard.value.details == {"field": "shard"}
        with assert_raises(DstError) as invalid:
            await read(world, snapshot=1)
        assert invalid.value.code == "invalid"
        with assert_raises(DstError) as missing:
            await read(room / "missing")
        assert missing.value.code == "not_found"


async def main(cli: str) -> None:
    with tempfile.TemporaryDirectory() as tmp:
        room, archive = Path(tmp) / "room", Path(tmp) / "room.zip"
        _fixture(room, archive)
        for source in (room, archive):
            await _check_room(cli, source)
        await _check_files(cli, room)
        modindex = room / "Master/save/modindex"
        raw = b"return {known_api_version=10}"
        modindex.write_bytes(await saves.encode_klei(raw))
        assert await saves.decode_klei(modindex.read_bytes()) == saves.DecodedKlei(
            "klei_1d", raw
        )
        proc = run_cli([cli, "save", "decode", str(modindex)], check=True)
        assert proc.stdout.encode() == raw


if __name__ == "__main__":
    asyncio.run(main(sys.argv[1]))
