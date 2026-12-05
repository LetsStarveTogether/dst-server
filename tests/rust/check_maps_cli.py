"""Read the same snapshot through the packaged SDK, archive importer and CLI."""

import asyncio
import hashlib
import json
import sys
import tempfile
from collections.abc import Iterator
from pathlib import Path
from struct import iter_unpack
from zipfile import ZipFile

from dst_server.archive import import_cluster
from dst_server.maps import (
    MapFields,
    MapView,
    NativeJob,
    cave_story,
    cave_terrain,
    choose_layouts,
    compare_generated,
    export_map_snapshots,
    generate_many,
    generate_surface,
    generate_vanilla,
    read_image_origin,
    read_map,
    surface_roads,
    surface_sites,
    surface_stories,
    surface_story,
    surface_terrain,
    surface_terrains,
    surface_worlds,
    vanilla_rooms,
)
from dst_server.settings import ClusterConfig, build_template

SESSION = "0123456789ABCDEF"
WORLD = b"""return {map={width=2,height=1,tiles="VlJTTgABAAAAAQACAA==",
nodeidtilemap="VlJTTgABAAAAAQACAA==",topology={ids={"Clearing","Forest"}},
roads={[2]={3,{0,0},{4,-2}}},
world_tile_map={GRASS=1,FOREST=2}},ents={wormhole={{x=1,z=2}}}}"""
PREVIEW = {
    "patch": {
        "x": 0,
        "y": 0,
        "width": 1,
        "height": 1,
        "tiles": {"palette": {3: "FOREST"}, "indices": [3]},
    }
}


def make_archive(path: Path) -> None:
    index = (
        f'KLEI     1 return {{session_id="{SESSION}",server={{}},world={{options={{'
        'id="SURVIVAL_TOGETHER",name="World",desc="",location="forest",'
        'overrides={task_set="default"}}}}'
    )
    with ZipFile(path, "w") as archive:
        base = "Cluster_9/Master/save"
        archive.writestr(f"{base}/shardindex", index)
        archive.writestr(f"{base}/session/{SESSION}/0000000001", WORLD)
        archive.writestr(f"{base}/session/{SESSION}/0000000001.meta", "clock")
        archive.writestr(f"{base}/session/{SESSION}/0000000002", WORLD)
        archive.writestr(f"{base}/session/{SESSION}/0000000003", WORLD[:-1])


async def map_cli(*args: str) -> bytes:
    program = sys.argv[1:] or [sys.executable, "-I", "-m", "dst_server"]
    cli = await asyncio.create_subprocess_exec(
        *program,
        "map",
        *args,
        stdout=asyncio.subprocess.PIPE,
    )
    output, _ = await cli.communicate()
    assert cli.returncode == 0
    return output


async def render_cli(source: Path, output: Path, *args: str) -> bytes:
    await map_cli("render", str(source), "--output", str(output), *args)
    return await asyncio.to_thread(output.read_bytes)


async def check() -> None:
    with tempfile.TemporaryDirectory() as temporary:
        root = Path(temporary)
        archive = root / "world.zip"
        await asyncio.to_thread(make_archive, archive)
        imported = await import_cluster(archive)
        room = root / "room"
        await imported.save(room)
        fields: MapFields = {
            "prefabs": ["wormhole"],
            "grids": ["nodeidtilemap"],
            "roads": True,
            "adjacency": True,
        }
        disk, memory, archived = await asyncio.gather(
            read_map(room, shard="Master", snapshot=1, fields=fields),
            read_map(imported, shard="Master", fields={"grids": ["nodeidtilemap"]}),
            read_map(archive, shard="Master"),
        )
        assert archived.origin["snapshot_id"] == memory.origin["snapshot_id"] == 2
        assert disk.origin["session"] == memory.origin["session"] == SESSION
        assert disk.adjacency is None
        assert disk.roads == {2: {"weight": 3, "points": [[0, 0], [4, -2]]}}
        await check_portable_map(room, disk, fields, root)
        destination = root / "selected"
        await export_map_snapshots(room, [disk.origin], destination)
        original = destination / "Master/save/session" / SESSION / "0000000001"
        assert await asyncio.to_thread(original.read_bytes) == WORLD
        await check_node_grid(original, disk, memory)
        assert await compare_generated(original, WORLD) == {
            "sections": [],
            "prefabs": [],
        }
        assert (
            await asyncio.to_thread(original.with_suffix(".meta").read_bytes)
            == b"clock"
        )
        assert await render_cli(
            room, root / "map.svg", "--shard", "Master"
        ) == await memory.render("svg")
        expected_png = await render_cli(
            room,
            root / "preview.png",
            "--shard",
            "Master",
            "--overlays",
            json.dumps(PREVIEW),
        )

        await check_batch_inputs(NativeJob(room, root / "no-install"))
        await check_surface_terrain(12_346, root / "surface.png")
        await check_ground_layouts(root / "ground.svg")
        await check_populated_rooms()
        await check_complete_surface(root)
        await check_configured_batch(root)
        await check_vanilla_room(root)

    # All source data and extracted files have now been removed.
    assert memory.tiles == bytes([1, 0, 2, 0])
    assert (await disk.compare(memory))["terrain"]["changed"] == 0
    region = {"left": [0, 0], "right": [1, 0], "size": [1, 1]}
    assert (await disk.compare_terrain_region(memory, region))["changed"] == 1
    data = json.loads(await disk.to_json())
    assert data["entities"]["wormhole"]["value"][0]["x"] == 1
    image = await memory.render("png", options=PREVIEW)
    assert image == expected_png
    assert await read_image_origin(image) == {
        **memory.origin,
        "game": "Don't Starve Together",
        "preview_patch": True,
    }
    assert image.startswith(b"\x89PNG")
    assert choose_layouts(7)["tasks"]
    story = await surface_story(12_346)
    assert story["mainland"]["graphs"]
    assert story["lunar"]["graphs"]
    async with surface_stories(iter([12_346, 12_346]), jobs=2) as stories:
        assert dict([item async for item in stories]) == {0: story, 1: story}
    await check_surface_sites(12_346)


async def check_portable_map(
    room: Path, view: MapView, fields: MapFields, root: Path
) -> None:
    data = await view.to_cbor()
    path = root / "map.cbor"
    await map_cli(
        "read",
        str(room),
        "--shard",
        "Master",
        "--snapshot",
        "1",
        "--fields",
        json.dumps(fields),
        "--output",
        str(path),
    )
    assert await asyncio.to_thread(path.read_bytes) == data
    svg = await render_cli(
        path, root / "embedded.svg", "--embed-map", "--overlays", json.dumps(PREVIEW)
    )
    assert svg == await view.render("svg", options={**PREVIEW, "embed_map": True})
    assert json.loads(
        await map_cli("image-origin", str(root / "embedded.svg"))
    ) == await read_image_origin(svg)
    for restored in await asyncio.gather(
        MapView.from_cbor(data), read_map(data), read_map(svg)
    ):
        assert await restored.to_cbor() == data
    assert await render_cli(
        root / "embedded.svg", root / "original.png"
    ) == await view.render("png")


async def check_node_grid(original: Path, left: MapView, right: MapView) -> None:
    fields: MapFields = {"grids": ["nodeidtilemap"]}
    cli = await map_cli(
        "compare", str(original), str(original), "--fields", json.dumps(fields)
    )
    difference = (await left.compare(right, fields=fields))["fields"]["nodeidtilemap"]
    assert difference == json.loads(cli)["fields"]["nodeidtilemap"]
    assert (difference["status"], difference["changed"]) == ("cells", 0)


async def check_surface_sites(seed: int) -> None:
    python, cli = await asyncio.gather(
        surface_sites(seed), map_cli("surface-sites", str(seed))
    )
    assert json.loads(cli) == python
    assert python["seed"] == seed
    assert len(python["bridges"]) == 2
    assert python["sites"]


async def check_surface_terrain(seed: int, image: Path) -> None:
    fields: MapFields = {"grids": ["tiledata", "nav"]}
    view, cli = await asyncio.gather(
        surface_terrain(seed, fields=fields),
        map_cli(
            "surface-terrain",
            str(seed),
            "--stage",
            "connected",
            "--fields",
            json.dumps(fields),
            "--full",
            "--output",
            str(image),
            "--json",
        ),
    )
    data = json.loads(cli)
    assert (view.width, view.height) == (data["width"], data["height"]) == (441, 441)
    assert data["origin"]["stage"] == view.origin["stage"] == "after_connectivity"
    assert data["tiles"] == [tile for (tile,) in iter_unpack("<H", view.tiles)]
    tiledata = view.grid("tiledata")
    assert tiledata is not None
    assert len(tiledata) == view.width * view.height * 2
    assert [v for (v,) in iter_unpack("<H", tiledata)] == data["grids"]["tiledata"][
        "value"
    ]
    assert view.grid("nav") is None
    unrequested = ""
    try:
        view.grid("nodeidtilemap")
    except ValueError as error:
        unrequested = str(error)
    assert "not requested" in unrequested
    assert await asyncio.to_thread(image.read_bytes) == await view.render("png")

    async with surface_terrains(
        iter([seed]), stage="separated", fields=fields
    ) as batch:
        index, separated = await anext(batch)
    assert index == 0
    assert isinstance(separated, MapView)
    assert separated.origin["stage"] == "after_island_separation"
    assert separated.grid("tiledata") is not None


async def check_ground_layouts(image: Path) -> None:
    markers = ["cave_entrance"]
    fields: MapFields = {
        "prefabs": [*markers, "absent_prefab"],
        "grids": ["nodeidtilemap"],
    }
    view, _ = await asyncio.gather(
        surface_terrain(81_731, stage="ground", fields=fields),
        map_cli(
            "surface-terrain",
            "81731",
            "--stage",
            "ground",
            "--output",
            str(image),
            "--overlays",
            json.dumps({"prefabs": markers}),
        ),
    )
    assert view.origin["stage"] == "after_ground_layouts"
    assert view.entities("absent_prefab") == []
    entrances = view.entities("cave_entrance")
    assert entrances
    entrance = entrances[0]
    assert (entrance["x"], entrance["z"]) == (-49.5, -114.32)
    node_ids = view.grid("nodeidtilemap")
    assert node_ids is not None
    assert (
        hashlib.sha256(node_ids).hexdigest()
        == "9a4342487c12b2fb9dccd8cbf71d0e768c260fa0a41eee7714a3456b41eb8375"
    )
    assert await asyncio.to_thread(image.read_bytes) == await view.render(
        "svg", options={"prefabs": markers}
    )


async def check_populated_rooms() -> None:
    populated = await surface_terrain(
        12_346,
        stage="populated",
        fields={"prefabs": ["rabbithole"], "topology": True},
    )
    assert populated.origin["stage"] == "after_room_population"
    rabbits = populated.entities("rabbithole")
    assert rabbits is not None
    assert len(rabbits) == 105
    assert (rabbits[0]["x"], rabbits[0]["z"]) == (-157.71, -218.82)
    topology = populated.topology
    assert (len(topology["ids"]), len(topology["edges"])) == (272, 295)
    ocean = await surface_terrain(
        12_346, stage="ocean", fields={"prefabs": ["boat_cannon"], "topology": True}
    )
    assert ocean.origin["stage"] == "after_ocean_population"
    cannons = ocean.entities("boat_cannon")
    assert cannons is not None
    assert len(cannons) == 4
    assert (cannons[0]["x"], cannons[0]["z"]) == (-34.0, 522.0)
    assert len(ocean.topology["ids"]) == len(topology["ids"]) + 3


def write_room(source: Path, roads: str = "never", *, with_cave: bool = False) -> None:
    config = build_template("pure_survival", number=5, cluster_key="maps").dump(
        defaults=True
    )
    forest = config["shards"]["forest"]
    forest["world"]["overrides"]["values"] = {"world_size": "small", "roads": roads}
    if with_cave:
        config["shards"]["cave"]["world"]["overrides"]["values"]["world_size"] = "small"
    else:
        config["shards"] = {"Island": forest}
    ClusterConfig(config).save(source)


async def check_vanilla_room(root: Path) -> None:
    source, playable = root / "two-shards", root / "new-room"
    await asyncio.to_thread(write_room, source, with_cave=True)
    seeds = {"forest": 12_346, "cave": 318_735}
    fields: MapFields = {
        "prefabs": [
            "cave_exit",
            "cave_entrance",
            "wormhole",
            "tentacle_pillar",
            "unknown",
        ]
    }
    abandoned = root / "cancelled-outputs"
    cancelled = [
        asyncio.ensure_future(
            generate_surface(947_801, snapshots=abandoned / "snapshots")
        ),
        asyncio.ensure_future(
            generate_vanilla(
                source,
                seeds={"forest": 947_801, "cave": 12_346},
                playable=abandoned / "room",
            )
        ),
    ]
    await asyncio.sleep(0)
    for job in cancelled:
        assert job.cancel()
    outcomes = await asyncio.gather(*cancelled, return_exceptions=True)
    assert all(isinstance(outcome, asyncio.CancelledError) for outcome in outcomes)
    result = await generate_vanilla(
        source, seeds=seeds, fields=fields, playable=playable
    )
    assert all(
        shard["map"].origin["build_version"] == "763928"
        for shard in result["shards"].values()
    )
    assert result["shards"].keys() == seeds.keys()
    sessions = set()
    for name, seed in seeds.items():
        view = result["shards"][name]["map"]
        restored = await read_map(playable, shard=name, fields=fields)
        assert (restored.origin["session"], restored.origin["snapshot_id"]) == (
            view.origin["session"],
            2,
        )
        assert restored.origin["seed"] == seed
        assert restored.tiles == view.tiles
        sessions.add(view.origin["session"])
        portals = view.entities("cave_exit" if name == "cave" else "cave_entrance")
        assert portals is not None
        assert len(portals) == 10
    assert len(sessions) == 2
    async with vanilla_rooms(
        source, [{"unknown": 1}, seeds], jobs=2, fields=fields
    ) as batch:
        worlds = dict([item async for item in batch])
    assert "unknown seed shard" in str(worlds[0])
    again = worlds[1]
    assert not isinstance(again, Exception)
    for name, shard in again["shards"].items():
        assert shard["attempt"] == result["shards"][name]["attempt"]
        published = result["shards"][name]["map"]
        assert "session" not in shard["map"].origin
        assert shard["map"].tiles == published.tiles
        for prefab in fields["prefabs"]:
            assert shard["map"].entities(prefab) == published.entities(prefab)
    assert not abandoned.exists(), "cancelled generation published its output"
    await check_rejected_pair(source, root / "rejected-pair")


async def check_rejected_pair(source: Path, snapshots: Path) -> None:
    (error,) = await asyncio.gather(
        generate_vanilla(
            source, seeds={"forest": 20_016, "cave": 318_735}, snapshots=snapshots
        ),
        return_exceptions=True,
    )
    assert isinstance(error, Exception)
    assert 'generate shard "forest" with seed 20016' in str(error)
    assert not await asyncio.to_thread(snapshots.exists), (
        "the cave was published after its forest failed"
    )


async def check_complete_surface(root: Path) -> None:
    source, snapshots, playable = root / "config", root / "initial", root / "playable"
    await asyncio.to_thread(write_room, source)
    room, result = await asyncio.gather(
        map_cli(
            "generate",
            str(source),
            "--engine",
            "rust",
            "--seeds",
            '{"Island":12346}',
            "--playable",
            str(playable),
            "--maps",
            str(root / "map-files"),
        ),
        generate_surface(12_346, fields={"prefabs": ["wormhole"]}, snapshots=snapshots),
    )
    record = json.loads(room)["shards"]["Island"]
    assert record["attempt"] == result["attempt"] == 1
    origin = record["map"]["origin"]
    view = result["map"]
    assert (view.origin["shard"], view.origin["snapshot_id"]) == ("Master", 2)
    raw = (
        snapshots
        / "Master"
        / "save"
        / "session"
        / view.origin["session"]
        / "0000000002"
    )
    saved = await read_map(playable, shard="Island", fields={"prefabs": ["wormhole"]})
    portable = await read_map(root / "map-files" / "Island.cbor")
    assert portable.tiles == saved.tiles
    assert portable.origin["session"] == saved.origin["session"]
    assert (
        saved.origin["session"],
        saved.origin["snapshot_id"],
        saved.origin["seed"],
    ) == (origin["session"], 2, 12_346)
    world = playable / "Island" / "save" / "session" / origin["session"] / "0000000002"
    assert await compare_generated(raw, world) == {"sections": [], "prefabs": []}
    assert (
        await asyncio.to_thread(raw.with_suffix(".meta").read_bytes)
        == b"return {clock={},seasons={}}\0"
    )
    assert origin["snapshot_id"] == 2
    assert view.origin["stage"] == "at_generation"
    assert view.entities("wormhole") == saved.entities("wormhole")
    assert view.tiles == saved.tiles
    assert hashlib.sha256(view.tiles).hexdigest() == (
        "be9e30c5d365323d33f26b4f348438c56c07c2c23608724f55e3ff5e884ffb36"
    )
    cave, terrain, roads = await asyncio.gather(
        cave_story(318_735), cave_terrain(693_851), surface_roads(580_927)
    )
    assert sum(len(g["nodes"]) for g in cave["region"]["graphs"]) == 337
    assert hashlib.sha256(terrain.tiles).hexdigest() == (
        "a2dd750b3d7cd2e1dba3ac7a1e122542c71c8d936bab866134c5e7b50286ab59"
    )
    assert len(roads["paths"]) == 111


async def check_configured_batch(root: Path) -> None:
    source = root / "roads"
    image = root / "roads.png"
    await asyncio.to_thread(write_room, source, "default")
    await map_cli(
        "surface-world",
        "12346",
        "--source",
        str(source),
        "--output",
        str(image),
        "--overlays",
        '{"roads":true}',
    )
    async with surface_worlds(
        [12_346, 12_346], source=source, fields={"roads": True}
    ) as batch:
        index, first = await anext(batch)
        assert index == 0
        assert not isinstance(first, Exception)
        view = first["map"]
        assert view.roads is not None
        assert len(view.roads) == 18
        assert await asyncio.to_thread(image.read_bytes) == await view.render(
            "png", options={"roads": True}
        )
        await asyncio.to_thread(source.rename, root / "moved")
        index, second = await anext(batch)
        assert index == 1
        assert not isinstance(second, Exception)
        assert second["map"].roads == view.roads


async def check_batch_inputs(job: NativeJob) -> None:
    started = []

    def inputs() -> Iterator[NativeJob]:
        started.append(True)
        yield job
        message = "invalid seed input"
        raise ValueError(message)

    async with generate_many(inputs(), jobs=2) as results:
        assert not started
        failures = dict([item async for item in results])
    assert set(failures) == {0, 1}
    assert all(isinstance(value, Exception) for value in failures.values())
    assert "invalid seed input" in str(failures[1])


if __name__ == "__main__":
    asyncio.run(check())
