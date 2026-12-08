"""Read the same snapshot through the packaged SDK, archive importer and CLI."""

import asyncio
import json
import os
import sys
import tempfile
from collections import UserDict
from collections.abc import Generator, Iterator
from contextvars import ContextVar
from pathlib import Path
from struct import iter_unpack
from zipfile import ZipFile

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _check_helpers import assert_raises
from dst_server.archive import import_cluster
from dst_server.maps import (
    MapBatch,
    MapFields,
    MapView,
    NativeJob,
    choose_layouts,
    choose_tasks,
    compare_generated,
    export_map_snapshots,
    generate_many,
    generate_surface,
    generate_vanilla,
    read_image_origin,
    read_map,
    surface_stories,
    surface_story,
    surface_terrain,
    surface_terrains,
    surface_worlds,
    vanilla_rooms,
)
from dst_server.settings import (
    CaveOverrides,
    ClusterConfig,
    ForestOverrides,
    build_template,
    load_configuration,
)

SESSION = "0123456789ABCDEF"
WORLD = b"""return {map={width=2,height=1,tiles="VlJTTgABAAAAAQACAA==",
nodeidtilemap="VlJTTgABAAAAAQACAA==",topology={ids={"Clearing","Forest"}},
roads={[2]={3,{0,0},{4,-2}}},
world_tile_map={GRASS=1,FOREST=2}},ents={wormhole={{x=1,z=2}}}}"""


def preview_options(palette: dict[int | str, str]) -> dict[str, object]:
    return {
        "patch": {
            "x": 0,
            "y": 0,
            "width": 1,
            "height": 1,
            "tiles": {"palette": palette, "indices": [3]},
        }
    }


PREVIEW = preview_options({3: "FOREST"})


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
        json.dumps([disk.origin]),
        error=b"valid UTF-8",
    )
    assert not invalid.exists()
    await asyncio.to_thread(invalid.write_bytes, b"existing preview")
    await map_cli(
        "render", str(original), "--output", str(invalid), error=b"valid UTF-8"
    )
    assert await asyncio.to_thread(invalid.read_bytes) == b"existing preview"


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
        await check_receipt_paths(room, original, disk)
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
        await check_batch_resume()
        await check_generator_ownership()
        async with asyncio.timeout(5):
            await check_batch_delivery()
            await check_batch_shutdown()
        await check_generation(root)

    # All source data and extracted files have now been removed.
    assert memory.tiles == bytes([1, 0, 2, 0])
    assert (await disk.compare(memory))["terrain"]["changed"] == 0
    region = {"left": [0, 0], "right": [1, 0], "size": [1, 1]}
    assert (await disk.compare_terrain_region(memory, region))["changed"] == 1
    encoded = await disk.to_json()
    assert isinstance(encoded, bytes)
    assert json.loads(encoded)["entities"]["wormhole"]["value"][0]["x"] == 1
    await check_preview(memory, expected_png)


async def check_preview(memory: MapView, expected_png: bytes) -> None:
    palette: dict[int | str, str] = {3: "FOREST"}
    pending = memory.render("png", options=preview_options(palette))
    palette[3] = "GRASS"
    image = await pending
    assert isinstance(image, bytes)
    assert image == expected_png
    assert await read_image_origin(image) == {
        **memory.origin,
        "game": "Don't Starve Together",
        "preview_patch": True,
    }
    assert image.startswith(b"\x89PNG")
    for key in ("3", "03"):
        conflict = preview_options({3: "GRASS", key: "FOREST"})
        with assert_raises(ValueError, match="duplicate" if key == "3" else None):
            await memory.render("png", options=conflict)
        with assert_raises(ValueError):
            await memory.render("png", options=json.dumps(conflict).encode())


async def check_seed_inputs(root: Path) -> None:
    class Index:
        def __index__(self) -> int:
            return 2**32 - 1

    assert choose_tasks(0)["seed"] == 0
    assert choose_tasks(Index())["seed"] == 2**32 - 1
    NativeJob(root, root, seeds=UserDict({"Master": Index()}))
    with assert_raises(TypeError):
        choose_tasks(False)
    with assert_raises(OverflowError):
        choose_tasks(-1)
    with assert_raises(TypeError):
        NativeJob(root, root, seeds={"Master": True})
    with assert_raises(OverflowError):
        NativeJob(root, root, seeds=UserDict({"Master": 2**32}))
    async with surface_worlds([1, 2], source=root / "missing", jobs=2) as batch:
        errors = dict([item async for item in batch])
    assert all(isinstance(errors[i], FileNotFoundError) for i in (0, 1))


async def check_generation(root: Path) -> None:
    await check_seed_inputs(root)
    await check_surface_terrain(12_346, root / "surface.png")
    await check_complete_surface(root)
    await check_configured_batch(root)
    await check_vanilla_room(root)
    await check_menu_options(root)
    assert choose_layouts(7)["tasks"]
    story = await surface_story(12_346)
    assert story["mainland"]["graphs"]
    assert story["lunar"]["graphs"]
    async with surface_stories(iter([12_346, False, 12_346]), jobs=2) as stories:
        results = dict([item async for item in stories])
    assert isinstance(results[1], TypeError)
    assert results[0] == results[2] == story


async def check_portable_map(
    room: Path, view: MapView, fields: MapFields, root: Path
) -> None:
    data = await view.to_cbor()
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
    svg = await render_cli(
        path, root / "embedded.svg", "--embed-map", "--overlays", json.dumps(PREVIEW)
    )
    options = {**PREVIEW, "embed_map": True}
    assert svg == await view.render("svg", options=options)
    assert svg == await view.render("svg", options=json.dumps(options).encode())
    assert json.loads(
        await map_cli("image-origin", str(root / "embedded.svg"))
    ) == await read_image_origin(svg)
    for restored in await asyncio.gather(
        MapView.from_cbor(data), read_map(data), read_map(svg)
    ):
        assert await restored.to_cbor() == data
    with assert_raises(TypeError):
        await MapView.from_cbor(bytearray(data))  # ty: ignore[invalid-argument-type]
    with assert_raises(TypeError):
        await view.render("svg", options=bytearray(b"{}"))  # ty: ignore[invalid-argument-type]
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
    with assert_raises(ValueError, match="not requested"):
        view.grid("nodeidtilemap")
    assert await asyncio.to_thread(image.read_bytes) == await view.render("png")

    async with surface_terrains(
        iter([seed]), stage="separated", fields=fields
    ) as batch:
        index, separated = await anext(batch)
    assert index == 0
    assert isinstance(separated, MapView)
    assert separated.origin["stage"] == "after_island_separation"
    assert separated.grid("tiledata") is not None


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


async def check_menu_options(root: Path) -> None:
    source, playable = root / "menu", root / "from-menu"
    config = build_template("pure_survival", number=5, cluster_key="maps").dump()
    for name, model in (("forest", ForestOverrides), ("cave", CaveOverrides)):
        options = model(world_size="large", season_start="autumn").dump(defaults=True)
        config["shards"][name]["world"]["overrides"]["values"] = {
            k: v for k, v in options.items() if v is not None
        }
    await asyncio.to_thread(ClusterConfig(config).save, source)
    result = await generate_vanilla(
        source,
        seeds={"forest": 694_927, "cave": 4_827_569},
        fields={"topology": True},
        playable=playable,
    )
    reopened = (await asyncio.to_thread(load_configuration, playable)).dump()
    for name, shard in result["shards"].items():
        expected = config["shards"][name]["world"]["overrides"]["values"]
        assert reopened["shards"][name]["world"]["overrides"]["values"] == expected
        if name == "cave":
            expected = {**expected, "roads": "never"}
        assert shard["map"].topology["overrides"] == expected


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
        shard["map"].origin["build_version"] == "765779"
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
        source, [{"unknown": 1}, {"forest": False}, seeds], jobs=2, fields=fields
    ) as batch:
        worlds = dict([item async for item in batch])
    assert "unknown seed shard" in str(worlds[0])
    assert isinstance(worlds[1], TypeError)
    again = worlds[2]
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
            source, seeds={"forest": 12_346, "cave": 20_261_215}, snapshots=snapshots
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
    for maps, flag, destination, error in (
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
            str(source),
            "--engine",
            "rust",
            "--seeds",
            '{"Island":12346}',
            "--maps",
            str(maps),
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
    assert (root / "room-snapshots" / world.relative_to(playable)).is_file()
    assert await compare_generated(raw, world) == {"sections": [], "prefabs": []}
    assert (
        await asyncio.to_thread(raw.with_suffix(".meta").read_bytes)
        == b"return {clock={},seasons={}}\0"
    )
    assert origin["snapshot_id"] == 2
    assert view.origin["stage"] == "at_generation"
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
    assert "parse shard seeds" in second[1]["error"]
    assert await asyncio.to_thread(existing.read_bytes) == b"keep"
    assert third[0] == 2
    saved = await read_map(output / "2" / "Island.cbor")
    assert third[1]["shards"]["Island"]["map"]["origin"] == saved.origin
    assert saved.origin["seed"] == 81_731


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
        assert len(view.roads) == 12
        assert await asyncio.to_thread(image.read_bytes) == await view.render(
            "png", options={"roads": True}
        )
        await asyncio.to_thread(source.rename, root / "moved")
        index, second = await anext(batch)
        assert index == 1
        assert not isinstance(second, Exception)
        assert second["map"].roads == view.roads


async def check_batch_delivery() -> None:
    class Worker:
        delivered = False

        def __init__(self) -> None:
            self.ready = asyncio.get_running_loop().create_future()
            self.failure = RuntimeError("cleanup failed")

        def next(self) -> asyncio.Future[tuple[int, Exception]]:
            return self.ready

        def acknowledge(self) -> None:
            self.delivered = True

        async def close(self) -> None:
            if not self.delivered:
                raise self.failure

    for resume in (False, True):
        worker = Worker()
        batch = MapBatch[None](worker)  # ty: ignore[invalid-argument-type]
        read = asyncio.create_task(anext(batch), eager_start=True)
        read.cancel()
        with assert_raises(asyncio.CancelledError):
            await read
        worker.ready.set_result((7, worker.failure))
        if resume:
            assert await anext(batch) == (7, worker.failure)
            await batch.aclose()
        else:
            with assert_raises(RuntimeError, match="cleanup failed"):
                await batch.aclose()

    for ready in (False, True):
        worker = Worker()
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
        assert isinstance(story, dict)
        with assert_raises(asyncio.CancelledError, match="input cancelled"):
            await anext(stories)
    async with surface_stories(seeds(), jobs=2) as stories:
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
    async with surface_stories(stream) as batch:
        assert next(stream) == 12_346
        await anext(batch)
    assert source.get() == 1
    stream.close()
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
