"""Run the same typed calls against the installed SDK and disposable RPC fixture."""

import asyncio
import struct
import zlib
from typing import Any, assert_type

from _check_helpers import assert_raises
from dst_server import (
    AgentClient,
    ClusterConfig,
    DstError,
    LocalHost,
    Manager,
    RoomId,
    RoomOutcome,
    assets,
    maps,
    saves,
)
from dst_server.client import Description, Entity, MethodDescription, Player, describe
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
    with assert_raises(TypeError):
        ClusterConfig(max_player=12)  # ty: ignore[unknown-argument]
    with assert_raises(DstError):
        ClusterConfig(max_players="12")  # ty: ignore[invalid-argument-type]
    with assert_raises(DstError):
        ClusterConfig(settings=ShardSettings())  # ty: ignore[invalid-argument-type]
    with assert_raises(DstError):
        ForestOverrides(season_start="bad")  # ty: ignore[invalid-argument-type]

    with assert_raises(DstError) as raised:
        validate_event({})
    error = raised.value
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
    targets = assert_type(view.points("wormhole"), maps.Region)
    field = assert_type(targets.walking(view.land()), maps.DistanceField)
    best = assert_type(view.land().best([field]), maps.LocationScore | None)
    assert best is not None
    assert best.total == 0
    png = await view.render("png", scale=2, layers=[], prefabs=["wormhole"])
    assert assert_type(png, bytes).startswith(b"\x89PNG\r\n\x1a\n")
    terrain = await view.render("png", scale=2, layers=layers, exclude=["wormholes"])
    assert png != terrain
    assert terrain == await view.render(scale=2, layers=[])
    palette = {1: "FOREST"}
    patch: maps.TilePatch = {
        "x": 0,
        "y": 0,
        "width": 1,
        "height": 1,
        "tiles": {"palette": palette, "indices": [1]},
    }
    svg = await view.render("svg", patch=patch, embed_map=True)
    assert await (await maps.decode(svg)).encode() == await view.encode()
    difference = await view.compare(view)
    assert_type(difference, maps.MapDifference)
    assert difference.terrain is not None
    assert difference.terrain.changed == 0
    region = await view.compare_terrain_region(
        view, {"left": [0, 0], "right": [1, 0], "size": [1, 1]}
    )
    assert assert_type(region, maps.CellDifference).changed == 1
    assert assert_type(await view.encode(), bytes)


def solid_png(width: int, height: int, rgba: tuple[int, int, int, int]) -> bytes:
    def _chunk(tag: bytes, data: bytes) -> bytes:
        crc = zlib.crc32(tag + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)

    row = b"\x00" + bytes(rgba) * width
    return (
        b"\x89PNG\r\n\x1a\n"
        + _chunk(b"IHDR", struct.pack(">IIBBBBB", width, height, 8, 6, 0, 0, 0))
        + _chunk(b"IDAT", zlib.compress(row * height))
        + _chunk(b"IEND", b"")
    )


def pcm_fsb() -> bytes:
    """One 20 ms PCM16 track at 44.1 kHz with a padded name."""
    samples = 882
    track = struct.pack("<Q", (8 << 1) | (samples << 34))
    names = struct.pack("<I", 4) + b"sfx_ping \0"
    pcm = bytes(samples * 2)
    return (
        struct.pack("<4s6I32x", b"FSB5", 1, 1, len(track), len(names), len(pcm), 2)
        + track
        + names
        + pcm
    )


async def _assets() -> None:
    png_1x1 = solid_png(1, 1, (255, 0, 0, 255))
    ktex = await assets.bitmap_to_ktex(png_1x1, format="rgba8", generate_mipmaps=False)
    assert assert_type(ktex, bytes).startswith(b"KTEX")
    header = assets.inspect_ktex(ktex)
    assert_type(header, assets.KtexHeader)
    assert header.pixel_format == "rgba8"
    assert assert_type(await assets.ktex_to_bitmap(ktex), bytes).startswith(
        b"\x89PNG\r\n\x1a\n"
    )

    webp = await assets.ktex_to_bitmap(ktex, format="webp")
    assert assert_type(webp, bytes)[8:12] == b"WEBP"
    packed = await assets.pack_atlas(
        {"icon.tex": webp}, "pack.tex", format="rgba8", generate_mipmaps=False
    )
    assert_type(packed, assets.PackedAtlas)
    parsed = assets.parse_atlas(packed.xml)
    assert_type(parsed, assets.Atlas)
    assert assets.render_atlas_xml(parsed).startswith("<?xml")
    sliced = await assets.slice_atlas(
        packed.xml, packed.image_bytes, element="icon.tex"
    )
    assert assert_type(sliced, bytes).startswith(b"\x89PNG\r\n\x1a\n")
    sliced_all = await assets.slice_atlas(packed.xml, packed.image_bytes)
    assert assert_type(sliced_all, dict[str, bytes])["icon.tex"].startswith(
        b"\x89PNG\r\n\x1a\n"
    )

    recipes = assets.parse_recipes(
        'Recipe2("spear", {Ingredient("flint", 1)}, TECH.ONE)'
    )
    tree = assets.parse_tech_tree(
        "TECH = { ONE = { SCIENCE = 1 } }",
        "PROTOTYPER_TREES = { LAB = TechTree.Create({ SCIENCE = 1 }) }",
    )
    assert assert_type(tree.stations_for(recipes["spear"].tech), list[str]) == ["LAB"]
    loot = assets.parse_loot_tables(
        'SetSharedLootTable("pig", {{"meat", 1}})',
        source_path="scripts/prefabs/pig.lua",
    )
    assert loot["pig"].source_path == "scripts/prefabs/pig.lua"
    assert assert_type(loot, dict[str, assets.LootTable])["pig"].pools[0].drops[0] == (
        assets.LootDrop("meat", 1.0, 1)
    )
    skins = assets.parse_skins(
        'CreatePrefabSkin("wendy_rose", { type = "base", base_prefab = "wendy" })',
        'BEEFALO_CLOTHING = { beefalo_body_beast = { type = "beef_body" } }',
    )
    assert assert_type(skins, dict[str, assets.Skin])["beefalo_body_beast"].kind == (
        "beef_body"
    )

    po = assets.PoCatalog.parse(
        'msgctxt "STRINGS.NAMES.WENDY"\nmsgid "Wendy"\nmsgstr "温蒂"\n'
    )
    assert_type(po, assets.PoCatalog)
    assert len(po) == 1
    assert po.translate("STRINGS.NAMES.WENDY") == "温蒂"
    assert assert_type(
        assets.parse_characters('DST_CHARACTERLIST={"wendy"}'), list[str]
    ) == ["wendy"]
    scrapbook = assets.parse_scrapbook(
        'return { abigail = { name="abigail", prefab="abigail", alpha=0.5 } }'
    )
    assert assert_type(scrapbook, dict[str, assets.ScrapbookEntry])[
        "abigail"
    ].mult_colour == (1.0, 1.0, 1.0, 0.5)
    screens = assets.parse_loading_screens(
        'MISC_ITEMS = { loading_cat = { type = "loading", skin_tags = {"LOADING"} } }'
    )
    assert (
        assert_type(screens, dict[str, assets.LoadingScreen])["loading_cat"].atlas_path
        == "images/bg_loading_loading_cat.xml"
    )


async def _audio() -> None:
    fsb = pcm_fsb()
    fsb_info = assets.inspect_fsb(fsb)
    assert_type(fsb_info, assets.FsbInfo)
    assert fsb_info.codec == "pcm16"
    assert fsb_info.subsounds[0].name == "sfx_ping "
    wav = await assets.transcode_fsb(fsb, "sfx_ping", format="wav")
    assert assert_type(wav, bytes).startswith(b"RIFF")
    opus = await assets.transcode_fsb(fsb, 0, format="opus", bitrate=64_000)
    assert assert_type(opus, bytes).startswith(b"OggS")


async def _saves() -> None:
    raw = b"return {known_api_version=10,enabled=true}"
    encoded = await saves.encode_klei(raw, encoding="klei_1d")
    assert assert_type(encoded, bytes).startswith(b"KLEI     1D")
    decoded = await saves.decode_klei(encoded)
    assert_type(decoded, saves.DecodedKlei)
    assert decoded.encoding == "klei_1d"
    assert decoded.payload == raw

    world_lua = (
        b'return {meta={build_version="768736",saveversion=5.23,'
        b'session_identifier="0123456789ABCDEF"},'
        b'map={prefab="forest",width=1,height=1,tiles="VlJTTgABAAAAAQA="},'
        b'world_network={persistdata={clock={cycles=2,phase="day"},'
        b'seasons={season="autumn"}}},'
        b"ents={sapling={{id=10,x=1.5,z=-2.5,data={}}}}}"
    )
    summary = await saves.parse_world(world_lua)
    assert_type(summary, saves.WorldSummary)
    assert summary.clock is not None
    assert summary.clock.day == 3
    assert summary.entity_total == 1
    entities = await saves.parse_world_entities(world_lua, prefabs=["sapling"])
    assert_type(entities, saves.EntityQueryResult)
    assert entities.total_matched == 1
    assert await saves.parse_world_entities(world_lua, prefabs=("sapling",)) == entities
    with assert_raises(TypeError):
        await saves.parse_world_entities(world_lua, prefabs="sapling")  # ty: ignore[invalid-argument-type]

    tombstone = await saves.parse_player(b"")
    assert_type(tombstone, saves.PlayerData)
    assert tombstone.state == "despawned"


async def _client(client: AgentClient) -> None:
    methods = assert_type(await client.describe(), Description)
    assert methods["room"] == assert_type(describe("room"), list[MethodDescription])
    assert methods["shard"] == describe("shard")
    detail = await client.get_player("KU_1", shard="Caves")
    assert_type(detail, Player | None)
    assert detail is not None
    assert (await client.get_player("KU_1")).player == detail
    assert detail.vitals
    assert detail.vitals.health
    assert detail.state
    assert assert_type(detail.vitals.health.current, float) == 71
    assert detail.vitals.hunger is None
    assert assert_type(detail.state.followers, list[Entity]) == [Entity("pigman", 42)]
    assert detail.state.activated_skills == []
    raw = await client.call("get_player", {"userid": "KU_1"}, shard="Caves")
    assert raw["state"]["mod_extra"]
    assert "mod_extra" not in detail.to_dict()["state"]


async def check_consumer(socket: str, host: LocalHost) -> None:
    _configuration()
    await _maps()
    await _assets()
    await _audio()
    await _saves()
    async with Manager([host]) as manager:
        status = await host.operate(room=1, operation=GetStatus(game=False))
        assert assert_type(status, HostStatus).number == 1
        rows = await manager.batch(
            rooms=[RoomId("local", 1)], operation=GetStatus(game=False)
        )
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
            assert assert_type(batch.records, list[dict[str, Any]]) == [echoed]
            assert batch.dropped == 0
            assert not batch.closed
            break
        else:
            msg = "subscription ended before the fixture event"
            raise AssertionError(msg)
        await _client(game)
