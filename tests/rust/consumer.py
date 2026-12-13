"""Run the same typed calls against the installed SDK and disposable RPC fixture."""

import asyncio
from typing import Any, assert_type
from unittest import TestCase

from dst_server import (
    AgentClient,
    ClusterConfig,
    DstError,
    LocalHost,
    Manager,
    RoomId,
    RoomOutcome,
    maps,
)
from dst_server.config import (
    ClusterSettings,
    ForestOverrides,
    ShardConfig,
    ShardSettings,
    WorldgenOverride,
)
from dst_server.events import SubscriptionBatch, validate_event
from dst_server.management import GetStatus, HostStatus


def _configuration() -> None:
    config = ClusterConfig(max_players=12, pvp=False)
    assert_type(config.settings, ClusterSettings)
    assert assert_type(config.settings.max_players, int | None) == 12
    assert config.settings.pvp is False
    assert_type(config.shards["Master"], ShardConfig)

    world = WorldgenOverride(overrides=ForestOverrides(season_start="winter"))
    nested = ClusterConfig(
        settings=ClusterSettings(pvp=False),
        shards={"Surface": ShardConfig(settings=ShardSettings(), world=world)},
    )
    loaded = nested.shards["Surface"].world
    assert isinstance(loaded, WorldgenOverride)
    assert isinstance(loaded.overrides, ForestOverrides)
    assert loaded.overrides.season_start == "winter"
    assert nested.settings.pvp is False

    # ty reports an unused ignore if the wheel ever accepts one of these calls.
    raises = TestCase().assertRaises
    with raises(TypeError):
        ClusterConfig(max_player=12)  # ty: ignore[unknown-argument]
    with raises(DstError):
        ClusterConfig(max_players="12")  # ty: ignore[invalid-argument-type]
    with raises(DstError):
        ClusterConfig(settings=ShardSettings())  # ty: ignore[invalid-argument-type]
    with raises(DstError):
        ForestOverrides(season_start="bad")  # ty: ignore[invalid-argument-type]

    with raises(DstError) as raised:
        validate_event({})
    error = raised.exception
    assert assert_type(error.code, str) == "invalid"
    assert assert_type(error.message, str) == str(error)
    assert error.message
    assert assert_type(error.details, Any)["reason"] == "schema"


async def _maps() -> None:
    world = b"""return {map={width=2,height=1,tiles="VlJTTgABAAAAAQACAA==",
               world_tile_map={GRASS=1,FOREST=2}},ents={wormhole={{x=-2,z=-2}}}}"""
    layers: list[maps.MapLayer] = ["wormholes"]
    view = await maps.decode(world, fields={"layers": layers})
    assert_type(view, maps.MapView)
    png = await view.render("png", scale=2, layers=[], prefabs=["wormhole"])
    assert assert_type(png, bytes).startswith(b"\x89PNG\r\n\x1a\n")
    terrain = await view.render("png", scale=2, layers=layers, exclude=["wormholes"])
    assert png != terrain
    assert terrain == await view.render(
        "png",
        layers=[],
        prefabs=[],
        options=b'{"scale":2,"layers":["wormholes"],"prefabs":["wormhole"]}',
    )
    difference = await view.compare(view)
    assert_type(difference, maps.MapDifference)
    assert difference.terrain is not None
    assert difference.terrain.changed == 0
    region = await view.compare_terrain_region(
        view, {"left": [0, 0], "right": [1, 0], "size": [1, 1]}
    )
    assert assert_type(region, maps.CellDifference).changed == 1
    assert assert_type(await view.encode(), bytes)


async def check_consumer(socket: str, host: LocalHost) -> None:
    _configuration()
    await _maps()
    async with Manager([host]) as manager:
        rows = await manager.batch([RoomId("local", 1)], GetStatus(game=False))
        assert_type(rows, list[RoomOutcome[HostStatus]])
        (row,) = rows
        assert row.state == "done"
        assert row.value is not None
        assert_type(row.value, HostStatus)
        assert row.value.number == 1
        assert row.value.active == "inactive"

    async with (
        asyncio.timeout(5),
        await AgentClient.connect(socket) as game,
        game.subscribe("events") as stream,
    ):
        echoed = await game.call("runtime", shard="Surface")
        async for batch in stream:
            assert_type(batch, SubscriptionBatch)
            assert assert_type(batch.events, list[dict[str, Any]]) == [echoed]
            assert batch.dropped == 0
            assert not batch.closed
            break
        else:
            msg = "subscription ended before the fixture event"
            raise AssertionError(msg)
