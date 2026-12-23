"""Read the same snapshot through the packaged SDK, archive importer and CLI."""

import asyncio
import json
import os
import sys
import tempfile
from collections import UserDict, UserList
from collections.abc import Generator, Iterator
from contextvars import ContextVar
from pathlib import Path
from struct import iter_unpack, unpack_from
from typing import Literal
from zipfile import ZipFile

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _check_helpers import assert_raises
from dst_server import ClusterConfig, DstError, maps
from dst_server.archive import import_cluster
from dst_server.config import CaveOverrides, ForestOverrides, WorldgenOverride
from dst_server.maps import (
    GenerateOptions,
    MapBatch,
    MapFields,
    MapView,
    SeedFilter,
    compare_generated,
    generate,
    generate_many,
    generate_surface,
    read,
    read_image_origin,
)
from dst_server.maps.seeds import (
    LayoutSelection,
    SurfaceStory,
    choose_layouts,
    choose_tasks,
    preview,
    preview_many,
    search,
    surface_stories,
    surface_story,
)
from dst_server.saves import Save, SnapshotRef, encode_klei, export_snapshots

SESSION = "0123456789ABCDEF"
WORLD = b"""return {map={width=2,height=1,tiles="VlJTTgABAAAAAQACAA==",
nodeidtilemap="VlJTTgABAAAAAQACAA==",topology={ids={"Clearing","Forest"}},
roads={[2]={3,{0,0},{4,-2}}},
world_tile_map={GRASS=1,FOREST=2}},ents={wormhole={{x=1,z=2}}}}"""


def preview_patch(palette: dict[int | str, str]) -> maps.TilePatch:
    return {
        "x": 0,
        "y": 0,
        "width": 1,
        "height": 1,
        "tiles": {"palette": palette, "indices": [3]},
    }


PATCH = preview_patch({3: "FOREST"})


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


async def map_cli(*args: str, error: bytes | None = None) -> bytes:
    program = sys.argv[1:] or [sys.executable, "-I", "-m", "dst_server"]
    cli = await asyncio.create_subprocess_exec(
        *program,
        "map",
        *args,
        stdout=asyncio.subprocess.PIPE,
        stderr=asyncio.subprocess.PIPE,
    )
    output, stderr = await cli.communicate()
    assert cli.returncode == (0 if error is None else 1), stderr
    if error is not None:
        assert error in stderr, stderr
    return output


async def render_cli(source: Path, output: Path, *args: str) -> bytes:
    await map_cli("render", str(source), "--output", str(output), *args)
    return await asyncio.to_thread(output.read_bytes)


async def check_receipt_paths(room: Path, original: Path, disk: MapView) -> None:
    invalid = room.parent / os.fsdecode(b"map-\xff.png")
    await map_cli(
        "export",
        str(room),
        str(invalid),
        json.dumps([disk.origin.to_dict()]),
        error=b"valid UTF-8",
    )
    assert not invalid.exists()
    await asyncio.to_thread(invalid.write_bytes, b"existing preview")
    await map_cli(
        "render", str(original), "--output", str(invalid), error=b"valid UTF-8"
    )
    assert await asyncio.to_thread(invalid.read_bytes) == b"existing preview"


async def check_world_containers(root: Path) -> None:
    plain = await maps.decode(WORLD)
    index = f'return {{server={{}},session_id="{SESSION}"}}'.encode()
    for encoding in ("plain", "klei_1", "klei_1d"):
        wrapped = await encode_klei(WORLD, encoding=encoding)
        path = root / encoding
        await asyncio.to_thread(path.write_bytes, wrapped)
        assert (await maps.decode(wrapped)).to_dict() == plain.to_dict()
        assert json.loads(await map_cli("read", str(path)))["width"] == plain.width
        assert (await compare_generated(path, WORLD)).to_dict() == {
            "sections": [],
            "prefabs": [],
        }
        save = Save.from_files({
            "Master/server.ini": b"",
            "Master/save/shardindex": await encode_klei(index, encoding=encoding),
            f"Master/save/session/{SESSION}/0000000001": wrapped,
        })
        assert (await save.read_map("Master")).tiles == plain.tiles


async def check() -> None:
    with tempfile.TemporaryDirectory() as temporary:
        root = Path(temporary)
        await check_world_containers(root)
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
            read(room, shard="Master", snapshot=1, fields=fields),
            read(imported, shard="Master", fields={"grids": ["nodeidtilemap"]}),
            read(archive, shard="Master"),
        )
        assert archived.origin.snapshot_id == memory.origin.snapshot_id == 2
        assert disk.origin.session == memory.origin.session == SESSION
        assert disk.adjacency is None
        assert disk.roads == {2: maps.MapRoad(weight=3, points=[[0, 0], [4, -2]])}
        assert disk.entities("wormhole") == [
            maps.MapEntity(x=1, z=2, id=None, target=None)
        ]
        await check_portable_map(room, disk, fields, root)
        destination = root / "selected"
        save = await Save.open(room)
        assert (await read(save, shard="Master", snapshot=1)).tiles == disk.tiles
        await export_snapshots(room, [SnapshotRef("Master", SESSION, 1)], destination)
        original = destination / "Master/save/session" / SESSION / "0000000001"
        assert await asyncio.to_thread(original.read_bytes) == WORLD
        await check_node_grid(original, disk, memory)
        await check_receipt_paths(room, original, disk)
        assert (await compare_generated(original, WORLD)).to_dict() == {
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
            "--patch",
            json.dumps(PATCH),
        )

        await check_batch_inputs(GenerateOptions(source=root / "missing"))
        await check_batch_resume()
        await check_generator_ownership()
        async with asyncio.timeout(5):
            await check_batch_delivery()
            await check_batch_shutdown()
        await check_generation(root)

    # All source data and extracted files have now been removed.
    assert memory.tiles == bytes([1, 0, 2, 0])
    terrain = (await disk.compare(memory)).terrain
    assert terrain is not None
    assert terrain.changed == 0
    region: maps.TerrainRegion = {
        "left": UserList([0, 0]),
        "right": range(1, -1, -1),
        "size": (1, 1),
    }
    assert (await disk.compare_terrain_region(memory, region)).changed == 1
    encoded = await disk.encode("json")
    assert isinstance(encoded, bytes)
    assert json.loads(encoded)["entities"]["wormhole"]["value"][0]["x"] == 1
    await check_preview(memory, expected_png)


async def check_preview(memory: MapView, expected_png: bytes) -> None:
    palette: dict[int | str, str] = {3: "FOREST"}
    pending = memory.render(patch=preview_patch(palette))
    palette[3] = "GRASS"
    image = await pending
    assert isinstance(image, bytes)
    assert image == expected_png
    assert (await read_image_origin(image)).to_dict() == {
        **memory.origin.to_dict(),
        "game": "Don't Starve Together",
        "preview_patch": True,
    }
    assert image == await memory.render(scale=1, patch=PATCH)
    assert unpack_from(">II", image, 16) == (8, 4)
    scaled = await memory.render(scale=3, patch=PATCH)
    assert unpack_from(">II", scaled, 16) == (24, 12)
    assert scaled == await memory.render(scale=3, patch={**PATCH, "tiles": ["FOREST"]})
    assert await read_image_origin(scaled) == await read_image_origin(image)
    for scale in (0, -1, True, 0.5, 1.5):
        with assert_raises(DstError, match="scale"):
            await memory.render("png", scale=scale)  # ty: ignore[invalid-argument-type]
    for key in ("3", "03"):
        conflict = preview_patch({3: "GRASS", key: "FOREST"})
        with assert_raises(DstError, match="duplicate" if key == "3" else None):
            await memory.render(patch=conflict)


async def check_seed_inputs(root: Path) -> None:
    class Index:
        def __index__(self) -> int:
            return 2**32 - 1

    assert choose_tasks(0).seed == 0
    assert choose_tasks(Index()).seed == 2**32 - 1
    maps.Generator(seeds=UserDict({"Master": Index()}))
    for value in (False, -1, 2**32):
        with assert_raises(DstError, match="seed") as rejected:
            choose_tasks(value)
        assert rejected.value.code == "invalid"
        with assert_raises(DstError, match="seed"):
            maps.Generator(seeds=UserDict({"Master": value}))
    with assert_raises(DstError, match="seed"):
        await maps.Generator(seed=0).generate()  # ty: ignore[unknown-argument]
    game = maps.GameEngine(root)
    assert game.stage == "at_generation"
    assert game.timeout == 900
    for value in (True, -1, 0):
        with assert_raises(DstError):
            maps.GameEngine(root, timeout=value)
        with assert_raises(DstError, match="concurrency"):
            generate_many([], concurrency=value)
        with assert_raises(DstError, match="snapshot"):
            await read(root, shard="Master", snapshot=value)
    with assert_raises(DstError) as timeout:
        await maps.refresh(root, timeout=True)
    assert timeout.value.details["field"] == "timeout"
    await map_cli("generate", "--install", str(root), error=b"requires --engine game")
    await map_cli("generate", "--engine", "game", error=b"provide --install")


async def check_default_world(root: Path) -> None:
    seeds = {"Master": 0, "Caves": 4_827_569}
    defaults = UserDict(seeds)
    generator = maps.Generator(seeds=defaults)
    defaults.clear()
    result = await generator.generate()
    assert set(result.shards) == seeds.keys()
    assert result.shards["Master"].requested_seed == 0
    assert result.shards["Master"].map.origin.seed == 0
    assert result.shards["Caves"].map.origin.seed == 4_827_569
    assert all(
        s.map.width >= 425 and s.map.height >= 425 for s in result.shards.values()
    )
    assert result.to_dict()["shards"]["Master"]["map"]["origin"]["seed"] == 0
    config_json = root / "default.json"
    await asyncio.to_thread(config_json.write_text, ClusterConfig().render())
    generator = maps.Generator(source=config_json, seeds={"unknown": 1})
    with assert_raises(DstError) as failure:
        await generator.generate()
    assert failure.value.code == "invalid"
    cave = await generator.generate_cave(seeds["Caves"])
    assert cave.requested_seed == seeds["Caves"]
    assert cave.map.tiles == result.shards["Caves"].map.tiles
    cli = json.loads(await map_cli("generate-cave", str(seeds["Caves"])))
    assert cli["requested_seed"] == cave.requested_seed
    assert cli["map"]["width"] == cave.map.width
    svg = await cave.map.render("svg")
    assert b'data-prefab="atrium_gate"' in svg
    assert b'data-prefab="tentacle_pillar_atrium"' in svg
    assert b'data-prefab="cave_exit"' in svg
    assert b'id="connections"' not in svg
    paths = await cave.map.render("svg", layers=["connections"])
    assert paths.count(b"<polyline") == 5
    assert b"data-prefab" not in paths
    assert await cave.map.render(
        "svg", layers=[], prefabs=["pigking"]
    ) == await cave.map.render("svg", layers=[])
    surface = result.shards["Master"].map
    default = await surface.render("svg")
    for site in (
        "moonbase",
        "dragonfly_spawner",
        "antlion_spawner",
        "hermit_island",
        "monkeyisland_portal",
        "crabking_spawner",
    ):
        assert f'data-prefab="{site}"'.encode() in default
    for hidden in (
        "lava_pond",
        "pighouse",
        "moose_nesting_ground",
        "deerspawningground",
    ):
        assert f'data-prefab="{hidden}"'.encode() not in default
    bosses = await surface.render("svg", layers=["bosses"])
    assert b'data-prefab="moose_nesting_ground"' in bosses
    assert b'id="portals"' not in bosses


async def check_generation(root: Path) -> None:
    await check_seed_inputs(root)
    await check_default_world(root)
    await check_surface_terrain(12_346, root / "surface.png")
    await check_complete_surface(root)
    await check_configured_batch(root)
    await check_vanilla_room(root)
    await check_menu_options(root)
    await check_seed_search(root)
    await check_map_search(root)
    assert choose_layouts(7).tasks
    story = await surface_story(12_346)
    assert story.mainland.graphs
    assert story.lunar.graphs
    async with surface_stories(iter([12_346, False, 12_346]), concurrency=2) as stories:
        results = dict([item async for item in stories])
    assert isinstance(results[1], DstError)
    assert results[1].code == "invalid"
    assert results[0] == results[2] == story


async def check_portable_map(
    room: Path, view: MapView, fields: MapFields, root: Path
) -> None:
    data = await view.encode()
    assert isinstance(data, bytes)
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
    with assert_raises(TypeError):
        await maps.decode(path)  # ty: ignore[invalid-argument-type]
    assert await (await maps.read(path)).encode() == data
    embedded = root / "embedded.svg"
    svg = await render_cli(path, embedded, "--embed-map", "--patch", json.dumps(PATCH))
    assert svg == await view.render("svg", patch=PATCH, embed_map=True)
    preview = root / "preview.WEBP"
    webp = await render_cli(path, preview, "--scale", "2", "--patch", json.dumps(PATCH))
    assert webp == await view.render("webp", scale=2, patch=PATCH)
    origin = await read_image_origin(svg)
    assert await read_image_origin(webp) == origin
    for output in (embedded, preview):
        assert json.loads(await map_cli("image-origin", str(output))) == {
            key: value for key, value in origin.to_dict().items() if value is not None
        }
    for restored in await asyncio.gather(maps.decode(data), maps.decode(svg)):
        assert await restored.encode() == data
    with assert_raises(TypeError):
        await maps.decode(bytearray(data))  # ty: ignore[invalid-argument-type]
    with assert_raises(TypeError):
        await view.render("svg", patch=bytearray(b"{}"))  # ty: ignore[invalid-argument-type]
    await map_cli(
        "render", str(embedded), "--output", str(embedded), error=b"already exists"
    )
    assert await asyncio.to_thread(embedded.read_bytes) == svg
    original = await render_cli(embedded, root / "original.png")
    assert original == await view.render()
    scaled = await render_cli(
        path, root / "original.png", "--overwrite", "--scale", "2"
    )
    assert scaled == await view.render(scale=2)
    assert scaled != original
    selected = await render_cli(
        path,
        root / "selected.svg",
        "--layers",
        "default,structures",
        "--exclude",
        "roads",
        "--prefabs",
        "wormhole",
    )
    assert selected == await view.render(
        "svg", layers=("default", "structures"), exclude=["roads"], prefabs=["wormhole"]
    )
    assert b'id="wormholes"' in selected
    assert b'id="roads"' not in selected
    assert await render_cli(
        path, root / "terrain.png", "--layers", "terrain"
    ) == await view.render(layers=[])
    with assert_raises(DstError, match="unknown variant"):
        await view.render("png", layers=["bogus"])  # ty: ignore[invalid-argument-type]
    await map_cli(
        "render",
        str(path),
        "--output",
        str(root / "scaled.cbor"),
        error=b"unknown map image format",
    )


async def check_node_grid(original: Path, left: MapView, right: MapView) -> None:
    fields: MapFields = {"grids": ["nodeidtilemap"]}
    cli = await map_cli(
        "compare", str(original), str(original), "--fields", json.dumps(fields)
    )
    difference = (await left.compare(right, fields=fields)).fields["nodeidtilemap"]
    assert difference == maps.FieldDifference.from_dict(
        json.loads(cli)["fields"]["nodeidtilemap"]
    )
    assert (difference.status, difference.changed) == ("cells", 0)


async def check_surface_terrain(seed: int, image: Path) -> None:
    fields: MapFields = {"grids": ["tiledata", "nav"]}
    view, cli = await asyncio.gather(
        preview(seed, fields=fields),
        map_cli(
            "seeds",
            "preview",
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
    assert (view.width, view.height) == (data["width"], data["height"]) == (438, 438)
    assert data["origin"]["stage"] == view.origin.stage == "after_connectivity"
    assert data["tiles"] == [tile for (tile,) in iter_unpack("<H", view.tiles)]
    tiledata = view.grid("tiledata")
    assert tiledata is not None
    assert len(tiledata) == view.width * view.height * 2
    assert [v for (v,) in iter_unpack("<H", tiledata)] == data["grids"]["tiledata"][
        "value"
    ]
    assert view.grid("nav") is None
    with assert_raises(DstError, match="unavailable"):
        view.entities("wormhole")
    with assert_raises(DstError, match="not requested"):
        view.grid("nodeidtilemap")
    assert await asyncio.to_thread(image.read_bytes) == await view.render("png")

    async with preview_many(iter([seed]), stage="separated", fields=fields) as batch:
        index, separated = await anext(batch)
    assert index == 0
    assert isinstance(separated, MapView)
    assert separated.origin.stage == "after_island_separation"
    assert separated.grid("tiledata") is not None

    cave = await preview(seed, location="cave")
    async with preview_many([seed], location="cave") as batch:
        _, other = await anext(batch)
    assert isinstance(other, MapView)
    assert cave.tiles == other.tiles != view.tiles
    with assert_raises(DstError, match="ocean"):
        await preview(seed, location="cave", stage="ocean")


async def check_seed_search(root: Path) -> None:
    source = root / "seeds.jsonl"
    values = range(3, 32)
    await asyncio.to_thread(source.write_text, "".join(f"{i}\n" for i in values))
    task, layout = "Frogs and bugs", "Maxwell6"
    expected = {1: 4, 4: 7}
    async with search(
        values,
        seed_filter=SeedFilter(tasks=[task], assigned_layouts=[layout]),
        concurrency=2,
    ) as matches:
        assert dict([entry async for entry in matches]) == expected
    output = await map_cli(
        "seeds",
        "search",
        str(source),
        "--require-task",
        task,
        "--require-layout",
        layout,
        "--concurrency",
        "2",
    )
    assert dict(map(json.loads, output.splitlines())) == expected
    assert (
        json.loads(await map_cli("seeds", "choose-layouts", "7"))
        == choose_layouts(7).to_dict()
    )

    required = ContextVar("required", default="")

    def same_task(level: LayoutSelection) -> bool:
        assert required.get() == task
        required.set("changed")
        return any(t.id == task and t.has_layout(layout) for t in level.tasks)

    with required.set(task):
        matches = search(
            [4, 7], seed_filter=SeedFilter(accept=same_task), concurrency=2
        )
    async with matches as hits:
        assert [entry async for entry in hits] == [(1, 7)]
    assert required.get() == ""

    def skip_first(level: LayoutSelection) -> bool:
        if level.seed == 4:
            raise asyncio.CancelledError
        return True

    async with search(
        [4, 7], seed_filter=SeedFilter(accept=skip_first), concurrency=1
    ) as hits:
        with assert_raises(asyncio.CancelledError):
            await anext(hits)
        assert await anext(hits) == (1, 7)

    with assert_raises(DstError, match="twigs"):
        search(values, seed_filter=SeedFilter(twigs="twiggy tree"))  # ty: ignore[invalid-argument-type]

    await asyncio.to_thread(source.write_text, "973\n")
    flags = ("seeds", "search", str(source), "--twigs", "twiggy trees")
    assert json.loads(await map_cli(*flags)) == [0, 973]
    assert not await map_cli(*flags, "--starting-variety", "classic")


async def check_map_search(root: Path) -> None:
    config = ClusterConfig()
    surface = config.shards["Master"].world
    assert isinstance(surface, WorldgenOverride)
    surface.overrides = ForestOverrides(prefabswaps_start="classic")
    selection = SeedFilter(tasks=["The hunters"], twigs="twiggy trees")
    async with maps.search([973], source=config, seed_filter=selection) as hits:
        assert await anext(hits, None) is None

    async with maps.search(
        [973, 129, 973],
        seed_filter=selection,
        accept=lambda m: m.near("multiplayer_portal", "moonbase", 250),
        concurrency=2,
    ) as hits:
        results = dict([entry async for entry in hits])
    assert results.keys() == {0, 2}
    for result in results.values():
        assert isinstance(result, maps.GeneratedShard)
        assert result.requested_seed == 973
        assert result.attempts
        assert result.attempts.retries == 1
        assert result.map.count("walrus_camp") == 4

    async with maps.search(
        [4_827_569], location="cave", source=root / "default.json"
    ) as hits:
        _, cave = await anext(hits)
    assert isinstance(cave, maps.GeneratedShard)
    view = cave.map
    assert view.origin.shard == "Caves"
    assert len(view.links("tentacle_pillar")) == 8
    assert len(view.passages("tentacle_pillar")) == 5
    a, b = view.links("tentacle_pillar_atrium")[0]
    assert view.count_within(a, "tentacle_pillar_atrium", a.distance_to(b)) == 2
    assert view.count("wormhole") == 0
    assert view.entities("wormhole") == []
    # Reuse the measured distance as an inclusive search radius.
    (altar,) = view.entities("ancient_altar_spawner")
    (switch,) = view.entities("archive_switch_base")
    radius = altar.distance_to(switch)
    assert view.near("ancient_altar_spawner", "archive_switch_base", radius)
    assert view.count_within(altar, "archive_switch_base", radius) == 1

    def select(level: LayoutSelection) -> bool:
        if level.seed == 7:
            raise LookupError(level.seed)
        return level.has_task("The hunters") and level.has_layout("tenticle_reeds")

    async with maps.search(
        [7, 120, 35, -1],
        seed_filter=SeedFilter(accept=select),
        placed_layouts=["tenticle_reeds"],
        fields={"layers": []},
        accept=lambda m: m.count("walrus_camp") == 4,
    ) as hits:
        errors = dict([entry async for entry in hits])
    assert errors.keys() == {0, 2, 3}
    assert isinstance(errors[0], LookupError)
    assert isinstance(errors[2], DstError)
    assert isinstance(errors[3], DstError)


def write_room(
    source: Path,
    roads: Literal["never", "default"] = "never",
    *,
    with_cave: bool = False,
) -> None:
    config = ClusterConfig(cluster_key="maps")
    forest = config.shards["Master"]
    assert isinstance(forest.world, WorldgenOverride)
    forest.world.overrides = ForestOverrides(world_size="small", roads=roads)
    if with_cave:
        cave = config.shards["Caves"]
        assert isinstance(cave.world, WorldgenOverride)
        cave.world.overrides = CaveOverrides(world_size="small")
        config.shards = {"forest": forest, "cave": cave}
    else:
        config.shards = {"Island": forest}
        config.settings.shard_enabled = False
    config.save(source)


async def check_menu_options(root: Path) -> None:
    playable = root / "from-menu"
    config = ClusterConfig(max_players=12)
    surface = config.shards["Master"].world
    assert isinstance(surface, WorldgenOverride)
    surface.overrides = ForestOverrides(season_start="winter")
    result = await generate(
        source=config,
        seeds={"Master": 694_927, "Caves": 4_827_569},
        fields={"topology": True},
        playable=playable,
    )
    reopened = await asyncio.to_thread(ClusterConfig.from_dir, playable)
    for name, season, count in (("Master", "winter", 201), ("Caves", "autumn", 134)):
        shard = result.shards[name]
        selected = shard.playable_snapshot
        assert selected is not None
        world = (
            playable
            / name
            / "save/session"
            / selected.session
            / f"{selected.snapshot_id:010}"
        )
        details = json.loads(
            await map_cli("compare-generated", str(world), str(world), "--details")
        )["left"]
        assert details["season"] == season
        assert details["companion"] == {"clock": {}, "seasons": {}}
        assert details["meta"]["seed"] == shard.map.origin.seed
        assert details["overrides"] == shard.map.topology["overrides"]
        assert len(details["overrides"]) == count
        reopened_world = reopened.shards[name].world
        assert isinstance(reopened_world, WorldgenOverride)
        assert reopened_world.overrides is not None
        assert reopened_world.overrides.to_dict() == details["overrides"]


async def check_vanilla_room(root: Path) -> None:
    source, playable = root / "two-shards", root / "new-room"
    await asyncio.to_thread(write_room, source, with_cave=True)
    seeds = UserDict({"forest": 12_346, "cave": 318_735})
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
    started = asyncio.Event()

    class Seed:
        def __index__(self) -> int:
            started.set()
            return 947_801

    for request in (
        generate_surface(Seed(), snapshots=abandoned / "snapshots"),
        generate(
            source=source,
            seeds={"forest": Seed(), "cave": 12_346},
            playable=abandoned / "room",
        ),
    ):
        started.clear()
        job = asyncio.create_task(request)
        async with asyncio.timeout(5):
            await started.wait()
        assert job.cancel()
        with assert_raises(asyncio.CancelledError):
            await job
    assert not abandoned.exists(), "cancelled generation published its output"
    result = await generate(
        source=source, seeds=seeds, fields=fields, playable=playable
    )
    assert all(
        shard.map.origin.build_version == "768999" for shard in result.shards.values()
    )
    assert result.shards.keys() == seeds.keys()
    sessions = set()
    for name, seed in seeds.items():
        view = result.shards[name].map
        assert view.origin.build_version == view.to_dict()["origin"]["build_version"]
        restored = await read(playable, shard=name, fields=fields)
        assert (restored.origin.session, restored.origin.snapshot_id) == (
            view.origin.session,
            2,
        )
        assert restored.origin.seed == seed
        assert restored.tiles == view.tiles
        sessions.add(view.origin.session)
        portals = view.entities("cave_exit" if name == "cave" else "cave_entrance")
        assert len(portals) == 10
    assert len(sessions) == 2
    async with maps.Generator(source=source, fields=fields).generate_many(
        [
            GenerateOptions(seeds=values)
            for values in ({"unknown": 1}, {"forest": False}, seeds)
        ],
        concurrency=2,
    ) as batch:
        worlds = dict([item async for item in batch])
    assert "unknown seed shard" in str(worlds[0])
    assert isinstance(worlds[1], DstError)
    assert worlds[1].code == "invalid"
    again = worlds[2]
    assert not isinstance(again, Exception)
    for name, shard in again.shards.items():
        assert shard.attempts == result.shards[name].attempts
        published = result.shards[name].map
        assert shard.map.origin.session is None
        assert shard.map.tiles == published.tiles
        for prefab in fields["prefabs"]:
            assert shard.map.entities(prefab) == published.entities(prefab)
    await check_rejected_pair(source, root / "rejected-pair")


async def check_rejected_pair(source: Path, snapshots: Path) -> None:
    (error,) = await asyncio.gather(
        generate(
            source=source,
            seeds={"forest": 12_346, "cave": 20_261_215},
            snapshots=snapshots,
        ),
        return_exceptions=True,
    )
    assert isinstance(error, Exception)
    assert 'generate shard "cave" with seed 20261215' in str(error)
    assert not await asyncio.to_thread(snapshots.exists), (
        "the forest was published after its cave failed"
    )


async def check_output_conflicts(source: Path, root: Path) -> None:
    output = root / "rejected-output"
    link, dangling = root / "link", root / "dangling"
    await asyncio.to_thread(link.symlink_to, root)
    await asyncio.to_thread(dangling.symlink_to, output)
    for map_dir, flag, destination, error in (
        (output, "--snapshots", output, b"separate directories"),
        (output / "inside", "--playable", output, b"separate directories"),
        (output, "--snapshots", output / "inside", b"separate directories"),
        (source, "--playable", output, b"output already exists"),
        (link / "inside", "--playable", output, b"symlink"),
        (dangling, "--snapshots", output, b"output already exists"),
        (output / ".." / "maps", "--snapshots", output, b"parent traversal"),
    ):
        await map_cli(
            "generate",
            "--source",
            str(source),
            "--engine",
            "rust",
            "--seeds",
            '{"Island":12346}',
            "--maps",
            str(map_dir),
            flag,
            str(destination),
            error=error,
        )
        assert not output.exists(), "conflicting outputs left a partial result"


async def check_complete_surface(root: Path) -> None:
    source, snapshots, playable = root / "config", root / "initial", root / "playable"
    await asyncio.to_thread(write_room, source)
    await check_output_conflicts(source, root)
    await check_batch_outputs(source, root)
    room, result = await asyncio.gather(
        map_cli(
            "generate",
            "--source",
            str(source),
            "--engine",
            "rust",
            "--seeds",
            '{"Island":12346}',
            "--playable",
            str(playable),
            "--snapshots",
            str(root / "room-snapshots"),
            "--maps",
            str(root / "map-files"),
        ),
        generate_surface(
            12_346, source=source, fields={"prefabs": ["wormhole"]}, snapshots=snapshots
        ),
    )
    record = json.loads(room)["shards"]["Island"]
    assert result.attempts is not None
    assert record["attempts"] == result.attempts.to_dict()
    assert record["requested_seed"] == result.requested_seed == 12_346
    origin = record["map"]["origin"]
    view = result.map
    assert (view.origin.shard, view.origin.snapshot_id) == ("Island", 2)
    assert view.origin.session is not None
    raw = snapshots / "Island" / "save" / "session" / view.origin.session / "0000000002"
    saved = await read(playable, shard="Island", fields={"prefabs": ["wormhole"]})
    portable = await read(root / "map-files" / "Island.cbor")
    assert portable.tiles == saved.tiles
    assert portable.origin.session == saved.origin.session
    assert (
        saved.origin.session,
        saved.origin.snapshot_id,
        saved.origin.seed,
    ) == (origin["session"], 2, 12_346)
    world = playable / "Island" / "save" / "session" / origin["session"] / "0000000002"
    assert (root / "room-snapshots" / world.relative_to(playable)).is_file()
    assert (await compare_generated(raw, world)).to_dict() == {
        "sections": [],
        "prefabs": [],
    }
    assert (
        await asyncio.to_thread(raw.with_suffix(".meta").read_bytes)
        == b"return {clock={},seasons={}}\0"
    )
    assert origin["snapshot_id"] == 2
    assert view.origin.stage == "at_generation"
    assert view.entities("wormhole") == saved.entities("wormhole")
    assert view.tiles == saved.tiles


async def check_batch_outputs(source: Path, root: Path) -> None:
    seeds = root / "jobs.jsonl"
    output = root / "batch"
    existing = output / "0" / "Island.cbor"
    await asyncio.to_thread(existing.parent.mkdir, parents=True)
    await asyncio.to_thread(existing.write_bytes, b"keep")
    await asyncio.to_thread(
        seeds.write_text, '{"Island":12346}\ninvalid\n{"Island":81731}\n'
    )
    lines = await map_cli(
        "generate-many",
        "--source",
        str(source),
        str(seeds),
        "--engine",
        "rust",
        "--maps",
        str(output),
        "--json",
        error=b"partial_failure",
    )
    first, second, third = map(json.loads, lines.splitlines())
    assert first[0] == 0
    assert "error" in first[1]
    assert second[0] == 1
    assert "parse seed row" in second[1]["error"]
    assert await asyncio.to_thread(existing.read_bytes) == b"keep"
    assert third[0] == 2
    saved = await read(output / "2" / "Island.cbor")
    assert (
        third[1]["shards"]["Island"]["map"]["origin"]
        == json.loads(await saved.encode("json"))["origin"]
    )
    assert saved.origin.seed == 81_731
    config = await Save.open(source)
    regenerated = await maps.generate_with(
        GenerateOptions(source=config, seeds={"Island": 81_731})
    )
    assert regenerated.shards["Island"].map.tiles == saved.tiles


async def check_configured_batch(root: Path) -> None:
    source = root / "roads"
    image = root / "roads.png"
    await asyncio.to_thread(write_room, source, "default")
    output = root / "generated-maps"
    await asyncio.to_thread(image.write_bytes, b"existing")
    for name, scale, error in (
        (image.name, "1", b"output already exists"),
        ("invalid.svg", "2", b"scale requires PNG or WebP output"),
        ("invalid.png", "4096", b"image scale is too large"),
        ("invalid.webp", "4096", b"image scale is too large"),
    ):
        await map_cli(
            "generate-surface",
            "694927",
            "--maps",
            str(output),
            "--output",
            str(root / name),
            "--scale",
            scale,
            error=error,
        )
        assert not output.exists()
    await map_cli(
        "generate-surface",
        "12346",
        "--source",
        str(source),
        "--output",
        str(image),
        "--overwrite",
        "--layers",
        "roads",
        "--scale",
        "2",
    )
    generator = maps.Generator(source=source, fields={"roads": True})
    async with generator.generate_many([GenerateOptions.surface(12_346)] * 2) as batch:
        index, first = await anext(batch)
        assert index == 0
        assert not isinstance(first, Exception)
        view = first.shards["Island"].map
        assert view.roads is not None
        assert len(view.roads) == 12
        assert await asyncio.to_thread(image.read_bytes) == await view.render(
            "png", scale=2, layers=["roads"]
        )
        await asyncio.to_thread(source.rename, root / "moved")
        index, second = await anext(batch)
        assert index == 1
        assert not isinstance(second, Exception)
        assert second.shards["Island"].map.roads == view.roads


class _Delivery:
    delivered = False

    def __init__(self) -> None:
        self.ready = asyncio.get_running_loop().create_future()
        self.failure = RuntimeError("cleanup failed")

    def claim_input(self) -> bool:
        return True

    def next(self) -> asyncio.Future[tuple[int, Exception]]:
        assert not self.ready.done(), "resuming should return the pending item"
        return self.ready

    def acknowledge(self) -> None:
        self.delivered = True

    async def close(self) -> None:
        if not self.delivered:
            raise self.failure


async def check_batch_delivery() -> None:
    for resume in (False, True):
        worker = _Delivery()
        batch = MapBatch[None](worker)  # ty: ignore[invalid-argument-type]
        read = asyncio.create_task(anext(batch), eager_start=True)
        worker.ready.set_result((7, worker.failure))
        asyncio.get_running_loop().call_soon(read.cancel)
        with assert_raises(asyncio.CancelledError):
            await read
        if resume:
            assert await anext(batch) == (7, worker.failure)
            await batch.aclose()
        else:
            with assert_raises(RuntimeError, match="cleanup failed"):
                await batch.aclose()

    for ready in (False, True):
        worker = _Delivery()
        batch = MapBatch[None](worker)  # ty: ignore[invalid-argument-type]
        read = asyncio.create_task(anext(batch), eager_start=True)
        if ready:
            worker.ready.set_result((7, worker.failure))
        closing = asyncio.create_task(batch.aclose(), eager_start=True)
        errors = await asyncio.gather(closing, batch.aclose(), return_exceptions=True)
        assert errors == [worker.failure, worker.failure]
        with assert_raises(StopAsyncIteration if ready else asyncio.CancelledError):
            await read


async def check_batch_shutdown() -> None:
    started, closing, release = asyncio.Event(), asyncio.Event(), asyncio.Event()

    class Worker:
        failed = False

        async def close(self) -> None:
            closing.set()
            await release.wait()
            if self.failed:
                message = "cleanup failed"
                raise RuntimeError(message)

    async def run(batch: MapBatch[None]) -> None:
        async with batch:
            started.set()
            await release.wait()

    for direct, failed in ((False, False), (True, False), (True, True)):
        closing.clear()
        release.clear()
        Worker.failed = failed
        batch = MapBatch[None](Worker())  # ty: ignore[invalid-argument-type]
        task = asyncio.create_task(batch.aclose() if direct else run(batch))
        await (closing if direct else started).wait()
        task.cancel("first cancellation")
        await closing.wait()
        await asyncio.sleep(0)
        task.cancel("second cancellation")
        await asyncio.sleep(0)
        assert not task.done()
        release.set()
        with assert_raises(
            RuntimeError if failed else asyncio.CancelledError,
            match="cleanup failed" if failed else "first cancellation",
        ):
            await task


async def check_batch_inputs(job: GenerateOptions) -> None:
    started = []

    def inputs() -> Iterator[GenerateOptions]:
        started.append(True)
        yield job
        message = "invalid seed input"
        raise ValueError(message)

    async with generate_many(inputs(), concurrency=2) as results:
        assert not started
        failures = dict([item async for item in results])
    assert isinstance(failures[0], DstError)
    assert failures[0].code == "not_found"
    assert isinstance(failures[1], ValueError)
    assert str(failures[1]) == "invalid seed input"

    owner = ContextVar("owner")
    owner.set(asyncio.get_running_loop())

    def seeds() -> Iterator[int]:
        assert owner.get() is asyncio.get_running_loop()
        yield 12_346
        message = "input cancelled"
        raise asyncio.CancelledError(message)

    async with surface_stories(seeds()) as stories:
        index, story = await anext(stories)
        assert index == 0
        assert isinstance(story, SurfaceStory)
        with assert_raises(asyncio.CancelledError, match="input cancelled"):
            await anext(stories)
    async with surface_stories(seeds(), concurrency=2) as stories:
        with assert_raises(asyncio.CancelledError, match="input cancelled"):
            await anext(stories)


async def check_batch_resume() -> None:
    async with surface_stories([False, False]) as batch:
        read = asyncio.create_task(anext(batch), eager_start=True)
        read.cancel()
        with assert_raises(asyncio.CancelledError):
            await read
        assert [index async for index, _ in batch] == [0, 1]


async def check_generator_ownership() -> None:
    source = ContextVar("source", default=0)
    released = []

    def seeds() -> Generator[int]:
        token = source.set(1)
        try:
            yield 12_346
            yield 12_346
        finally:
            source.reset(token)
            released.append(asyncio.get_running_loop())

    stream = seeds()
    async with surface_stories(stream) as batch:
        await asyncio.create_task(anext(batch))
        await anext(batch)
    assert source.get() == 0
    assert released == [asyncio.get_running_loop()]
    stream.close()

    stream = seeds()
    await surface_stories(stream).aclose()
    assert next(stream) == 12_346
    async with surface_stories(stream) as batch:
        await anext(batch)
    assert source.get() == 1
    stream.close()
    assert source.get() == 0

    stream = seeds()
    async with search(stream, concurrency=2) as batch:
        assert next(stream) == 12_346
        assert [item async for item in batch] == [(0, 12_346)]
    assert source.get() == 0

    class InterruptedSeed:
        def __index__(self) -> int:
            message = "seed interrupted"
            raise asyncio.CancelledError(message)

    def failing() -> Iterator[InterruptedSeed]:
        try:
            yield InterruptedSeed()
        finally:
            message = "input cleanup failed"
            raise RuntimeError(message)

    inputs = failing()
    with assert_raises(RuntimeError, match="input cleanup failed"):
        async with surface_stories(inputs) as batch:
            with assert_raises(asyncio.CancelledError, match="seed interrupted"):
                await anext(batch)


if __name__ == "__main__":
    asyncio.run(check())
