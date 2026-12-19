"""Check result selection and callback lifetimes in the packaged SDK."""

import asyncio
import sys
import threading
from contextvars import ContextVar
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _check_helpers import assert_raises
from dst_server import DstError, maps
from dst_server.maps.seeds import LayoutSelection


async def check_selection() -> None:
    caller = threading.get_ident()
    state = ContextVar("state", default="outside")
    failure = LookupError("selector failed")
    selected: list[tuple[int, maps.GeneratedShard]] = []

    def prefilter(level: LayoutSelection) -> bool:
        assert state.get() == "captured"
        state.set("prefilter")
        return level.seed != 7

    def project(
        shard: maps.GeneratedShard,
    ) -> int | tuple[int, maps.GeneratedShard] | None:
        assert threading.get_ident() != caller
        assert state.get() == "captured"
        state.set("select")
        match shard.requested_seed:
            case 35:
                return None
            case 385:
                return 0
            case 129:
                return False
            case 9655:
                raise failure
        assert shard.requested_seed == 973
        result = (shard.map.count("walrus_camp"), shard)
        selected.append(result)
        return result

    with state.set("captured"):
        batch = maps.select(
            [7, 35, 385, 129, 9655, 973],
            project,
            seed_filter=maps.SeedFilter(accept=prefilter),
        )
    async with batch as hits:
        results = dict([item async for item in hits])
    assert state.get() == "outside"
    assert results.keys() == {2, 3, 4, 5}
    assert results[2] == 0
    assert results[2] is not False
    assert results[3] is False
    assert results[4] is failure
    (result,) = selected
    assert results[5] is result
    assert result[0] == 4
    assert result[1].attempts
    assert result[1].attempts.retries == 1
    assert result[1].swaps == maps.seeds.choose_tasks(973).prefab_swaps
    assert result[1].placements
    assert all(p.name != "tenticle_reeds" for p in result[1].placements)

    def interrupt(shard: maps.GeneratedShard) -> object:
        if shard.requested_seed == 35:
            raise asyncio.CancelledError
        return asyncio.sleep(0)

    async with maps.select([35, 385], interrupt, concurrency=1) as hits:
        with assert_raises(asyncio.CancelledError):
            await anext(hits)
        index, error = await anext(hits)
        assert index == 1
        assert isinstance(error, TypeError)


async def check_parallel_delivery() -> None:
    started = threading.Event()
    release = threading.Event()

    def accept(level: LayoutSelection) -> bool:
        if level.seed == 4:
            started.set()
            assert release.wait(timeout=10)
        else:
            assert started.wait(timeout=10)
        return True

    seeds = iter([4, 7, 35])
    async with maps.seeds.search(
        seeds, seed_filter=maps.SeedFilter(accept=accept), concurrency=2
    ) as hits:
        try:
            assert await anext(hits) == (1, 7)
        finally:
            release.set()
    assert list(seeds) == [35]


async def check_cancel() -> None:
    loop = asyncio.get_running_loop()
    started = asyncio.Event()
    release = threading.Event()
    finished = threading.Event()

    def accept(view: maps.MapView) -> bool:
        loop.call_soon_threadsafe(started.set)
        assert release.wait(timeout=10)
        finished.set()
        return view.count("walrus_camp") == 4

    seeds = iter([35, 385])
    async with maps.search(seeds, accept=accept, concurrency=1) as hits:
        pending = asyncio.create_task(anext(hits))
        try:
            await asyncio.wait_for(started.wait(), timeout=60)
            pending.cancel()
            with assert_raises(asyncio.CancelledError):
                await pending
        finally:
            release.set()
    assert finished.is_set()
    assert list(seeds) == [385]


async def check_locations() -> None:
    shard = await maps.generate_surface(
        694927, fields={"grids": ["nodeidtilemap"], "topology": True}
    )
    view = shard.map
    moon = view.room_region([
        room.id for room in view.rooms() if room.task.startswith("MoonIsland_")
    ])
    (start,) = view.sites("multiplayer_portal")
    assert view.tile_to_world(view.world_to_tile(start)) == start
    assert view.terrain([view.tile_names[view.tile_at(start)]]).contains(start)
    land = view.land()
    assert land.component(start).contains(start)
    assert (land & view.ocean()).area == 0
    assert view.count("moon_fissure", within=moon) == view.count("moon_fissure") > 0
    square = (land & moon).largest_square()
    assert square is not None
    assert square.side > 0
    assert view.road_region().area > 0
    pair = view.nearest("multiplayer_portal", "wormhole")
    assert pair is not None
    a, b = pair
    radius = maps.distance(a.position, b.position)
    assert view.count_within(a.position, "wormhole", radius) >= 1
    assert view.near("multiplayer_portal", "wormhole", a.distance_to(b))
    wormholes = view.passages("wormhole")
    assert len(wormholes) * 2 == len(view.links("wormhole"))
    target, exit_point = wormholes[0]
    field = view.points([target]).walking(land, links=wormholes)
    assert field.at(exit_point) == 0
    assert field.at(target) == 0
    assert view.points([]).distances().at(start) is None
    with assert_raises(DstError, match="weight"):
        land.best([field], weights=[])
    with assert_raises(DstError, match="outside"):
        field.at((float("nan"), 0))


async def check_ranking() -> None:
    def score(shard: maps.GeneratedShard) -> maps.LocationScore | None:
        view = shard.map
        land = view.land()
        spawn = view.points("multiplayer_portal").walking(land)
        pig = view.points("pigking").distances()
        candidates = land & spawn.within(100) & pig.within(2000)
        return candidates.best([spawn, pig], weights=[1, 2])

    batch = maps.select([129, 1086], score, concurrency=2)
    [(index, best)] = await batch.best(1, key=lambda hit: hit.total)
    assert index == 0
    walk, direct = best.distances
    assert walk <= 100
    assert best.total == walk + 2 * direct
    assert await maps.seeds.search([3, 2, 1, 2]).best(2, key=int) == [(2, 1), (1, 2)]

    def reject(_: LayoutSelection) -> bool:
        raise failure

    diagnostic = DstError("callback failed")
    diagnostic.details = {"exhaustion_by_shard": {}}
    for failure in (DstError("selector rejected"), diagnostic):
        rejecting = maps.seeds.search([3], seed_filter=maps.SeedFilter(accept=reject))
        with assert_raises(DstError) as raised:
            await rejecting.best(1, key=int)
        assert raised.value is failure
    with assert_raises(DstError, match="finite"):
        await maps.seeds.search([35]).best(1, key=lambda _: float("nan"))


async def main() -> None:
    await check_selection()
    await check_parallel_delivery()
    await check_cancel()
    await check_locations()
    await check_ranking()


if __name__ == "__main__":
    asyncio.run(main())
