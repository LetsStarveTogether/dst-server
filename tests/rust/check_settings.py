"""Run with the isolated native wheel interpreter."""

import errno
import fcntl
import json
import sys
import tempfile
from collections import UserDict, deque
from functools import partial
from pathlib import Path
from zipfile import ZipFile

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _check_helpers import assert_raises
from dst_server.settings import (
    Catalog,
    ClusterConfig,
    ClusterSettings,
    Configuration,
    DailyWindow,
    DeploymentOptions,
    ForestOverrides,
    ModOverride,
    ModOverrides,
    Policy,
    Room,
    RoomPreset,
    RoomStore,
    ShardConfig,
    ShardSettings,
    WorldgenOverride,
    build_bundle,
    build_template,
    compose,
    fleet_room,
    load_configuration,
    parse_component,
    parse_configuration,
    parse_lua_literal,
    preset,
    render_lua_literal,
    verify_bundle,
)

DUMMY_TOKEN = "private-token"  # ruff: ignore[hardcoded-password-string]


def mappings() -> None:
    for mapping in (dict, frozendict, UserDict):
        source = mapping(max_players=12)
        assert ClusterSettings(source).dump() == {"max_players": 12}
        assert source == {"max_players": 12}
        world = WorldgenOverride(
            mapping(overrides=ForestOverrides(mapping(day="onlynight")))
        )
        assert parse_lua_literal(world.render().removeprefix("return "))[
            "overrides"
        ] == {"day": "onlynight"}
        tagged = mapping(values=ForestOverrides(day="onlynight"), kind="forest")
        assert WorldgenOverride(overrides=tagged).dump() == world.dump()
        with assert_raises(ValueError, match="CaveOverrides"):
            WorldgenOverride(overrides=mapping(values=ForestOverrides(), kind="cave"))
        literal = mapping(nested=(mapping(value="世界"),))
        assert parse_lua_literal(render_lua_literal(literal)) == {
            "nested": [{"value": "世界"}]
        }
        with assert_raises(TypeError):
            render_lua_literal(mapping({1: "invalid key"}))

    nested = frozendict(value=1)
    for _ in range(65):
        nested = frozendict(nested=nested)
    for invalid in (nested, frozendict((str(i), i) for i in range(65_537))):
        with assert_raises(ValueError, match="limit"):
            render_lua_literal(invalid)


def configuration() -> Configuration:
    settings = ClusterSettings(cluster_key="private-key", max_players=12)
    world = WorldgenOverride(
        worldgen_preset="SURVIVAL_TOGETHER",
        overrides=ForestOverrides(day="onlynight"),
    )
    cluster = ClusterConfig(
        settings=settings,
        token=DUMMY_TOKEN,
        shards={"Surface": ShardConfig(settings=ShardSettings(), world=world)},
    )
    assert "private" not in repr(cluster)
    assert cluster.dump()["token"] == "*" * 10
    assert cluster.dump(secrets=True)["token"] == DUMMY_TOKEN
    assert (
        cluster.dump(defaults=True)["shards"]["Surface"]["settings"]["encode_user_path"]
        is False
    )
    assert settings.replace(cluster_name=None).dump()["cluster_name"] is None
    assert "cluster_name" not in settings.dump()
    resolved = cluster.dump(defaults=True, secrets=True)
    assert resolved["shards"]["Surface"]["world"]["overrides"]["values"] == {
        "day": "onlynight"
    }
    cave = WorldgenOverride(overrides={"kind": "cave", "values": {"has_ocean": None}})
    assert cave.dump(defaults=True)["overrides"]["values"] == {"has_ocean": None}
    for invalid in [False, 1.0, 2**80]:
        with assert_raises(ValueError):
            ClusterSettings(max_players=invalid)
    huge = 2**64 - 1
    assert ClusterSettings(steam_group_id=huge).dump()["steam_group_id"] == huge
    assert parse_configuration("WorkshopDownloads", f'ServerModSetup("{huge}")').dump()[
        "items"
    ] == [huge]
    literal = {"text": "世界\x00", "float": 1.0, "list": [False, 3]}
    parsed = parse_lua_literal(render_lua_literal(literal))
    assert parsed == literal
    assert isinstance(parsed["float"], float)
    with assert_raises(ValueError):
        ModOverrides(entries={"local": {"configuration_options": {"number": 2**53}}})
    return cluster


def model_identity(cluster: Configuration) -> None:
    window = DailyWindow(start="12:00", end="18:00")
    policy = Policy(schedule=[window])
    room = Room(number=7, cluster=cluster, policy=policy)
    wrong = ClusterSettings()
    with assert_raises(ValueError, match="Policy"):
        room.edit("/policy", wrong)
    with assert_raises(ValueError, match="Policy"):
        room.edit_many([("/template", "late"), ("/policy", wrong)])
    assert room.get("/policy/schedule") == [window.dump()]
    for invalid in (
        partial(Room, number=7, cluster=cluster, policy=wrong),
        partial(Room, {"number": 7, "cluster": cluster, "deployment": Policy()}),
        partial(Policy, wrong),
        partial(cluster.replace, settings=ShardSettings()),
        partial(ClusterConfig, shards={"Surface": {"settings": wrong}}),
        partial(RoomPreset, shards={"Surface": RoomPreset(settings=wrong)}),
        partial(ModOverrides, entries={"test": Policy()}),
        partial(ModOverride, configuration_options={"test": Policy()}),
        partial(room.edit, "/cluster/shards/Surface/world", Policy()),
        partial(room.edit, "/cluster", {"shards": {"Surface": {"settings": wrong}}}),
        partial(room.edit, "/cluster/shards/Surface/mods/entries", {"test": wrong}),
        partial(room.edit, "/deployment", wrong),
        partial(room.edit, "/policy/schedule/0", wrong),
        partial(room.edit, "/policy/schedule", [wrong]),
        partial(Catalog, {"policy": wrong}),
        partial(Catalog, {"parts": {"example": wrong}}),
        partial(Catalog, {"templates": [{"name": "a", "preset": cluster}]}),
        partial(preset("FOREST_CAVES").build, settings=ShardSettings()),
        partial(build_template, "pure_survival", settings=Policy()),
    ):
        with assert_raises(ValueError):
            invalid()

    updated = room.edit_many(
        deque([
            ("/policy", Policy(policy)),
            ("/policy/schedule/-", window),
            ("/deployment", DeploymentOptions()),
            ("/cluster/settings", ClusterSettings(max_players=4)),
            ("/cluster/shards/Surface/world/overrides", ForestOverrides(day="onlyday")),
            ("/cluster/shards/Surface/mods", {"entries": {"test": ModOverride()}}),
        ])
    )
    assert updated.get("/policy/schedule") == [window.dump()] * 2
    assert updated.get("/cluster/settings/max_players") == 4
    assert updated.get("/cluster/shards/Surface/world/overrides") == {
        "kind": "forest",
        "values": {"day": "onlyday"},
    }
    assert room.edit("/policy", {}).get("/policy/schedule") == []
    with assert_raises(ValueError, match="limit"):
        room.edit_many([("/policy", policy)] * 20_000)
    nested = []
    for _ in range(61):
        nested = [nested]
    mod = ModOverride(configuration_options={"x": nested})
    with assert_raises(ValueError, match="nesting"):
        updated.edit_many([("/cluster/shards/Surface/mods/entries/test", mod)])


def presets() -> None:
    for invalid in ("[]", '{"deployment": ["example:stable"]}'):
        with assert_raises(ValueError, match="object"):
            Catalog(json.loads(invalid))
    built = compose([preset("FOREST_CAVES"), preset("ENDLESS")]).build(
        token=DUMMY_TOKEN
    )
    assert built.dump()["shards"]["forest"]["world"]["settings_preset"] == "ENDLESS"
    catalog = Catalog({
        "policy": Policy(),
        "base": preset("FOREST_CAVES"),
        "templates": [{"name": "demo", "rooms": [[7, 7]], "preset": RoomPreset()}],
        "schedules": [
            {
                "rooms": [[7, 7]],
                "label": "evening",
                "window": DailyWindow(start="19:00", end="22:00"),
            }
        ],
    })
    assert catalog.fleet_room(7).get("/policy/schedule/0/start") == "19:00"
    demo = catalog.build_template("demo", settings=ClusterSettings(max_players=7))
    assert demo.dump()["settings"]["max_players"] == 7


def rooms(cluster: Configuration, root: Path) -> None:
    headers = "OTEL_EXPORTER_OTLP_HEADERS"
    room = Room(
        number=250,
        cluster=cluster,
        deployment={"environment": {headers: "fixture-header"}},
    )
    assert "fixture-header" not in repr(room)
    assert room.get(f"/deployment/environment/{headers}") == "*" * 10
    updated = room.edit_many([
        ("/template", "custom"),
        ("/cluster/settings/max_players", 10),
    ])
    assert updated.get("/template") == "custom"
    assert updated.get("/cluster/settings/max_players") == 10
    assert room.dump()["deployment"]["environment"][headers] == "*" * 10
    assert (
        room.dump(secrets=True)["deployment"]["environment"][headers]
        == "fixture-header"
    )
    store = RoomStore(root)
    with assert_raises(ValueError, match="deployment options"):
        store.save(room)
    room = Room(number=250, cluster=cluster)
    assert store.save(room)
    assert store.numbers() == [250]
    with (store.path(250) / ".dst-room.lock").open("rb") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        assert store.load(250).cluster.dump(secrets=True)["token"] == DUMMY_TOKEN
        assert [room.number for room in store.list()] == [250]
        assert load_configuration(store.path(250)).files() == cluster.files()
        for operation in (
            partial(store.save, room),
            partial(store.save_policy, room),
            partial(cluster.save, store.path(250)),
        ):
            with assert_raises(BlockingIOError) as raised:
                operation()
            assert raised.value.errno == errno.EWOULDBLOCK
    permissions = store.path(250) / "blocklist.txt"
    permissions.write_bytes(b"KU_NEW\r\n")
    edited = store.load(250).edit("/cluster/settings/max_players", 10)
    assert store.save(edited) == [store.path(250) / "cluster.ini"]
    assert permissions.read_bytes() == b"KU_NEW\r\n"
    assert "blocklist" not in store.load(250).dump()["cluster"]
    instance = Room(number=7, template="afk", cluster=build_template("afk"))
    store.save(instance)
    assert store.load(7).dump()["template"] == "afk"
    assert json.loads((store.path(7) / ".dst-server.json").read_text()) == {
        "template": "afk"
    }
    assert fleet_room(219).number == 219
    with assert_raises(ValueError):
        fleet_room(True)
    state = store.path(250) / ".dst-server.json"
    assert not state.exists()
    store.save_policy(room.edit("/policy/mod_auto_update", False))
    assert json.loads(state.read_text()) == {"policy": {"mod_auto_update": False}}
    assert store.load(250).get("/policy/mod_auto_update") is False
    store.save_policy(room)
    assert not state.exists()
    assert store.load(250).dump()["policy"] == room.dump()["policy"]


def tools(root: Path) -> None:
    archive = root / "source.zip"
    output = root / "managed.zip"
    with ZipFile(archive, "w") as bundle:
        bundle.writestr("scripts/main.lua", 'require("globalvariableoverrides")\n')
        bundle.writestr(
            "scripts/globalvariableoverrides.lua", "-- Intentionally blank\n"
        )
    bundle = build_bundle(archive, output)
    assert (
        verify_bundle(output, source=archive)["source_digest"]
        == bundle["source_digest"]
    )
    fields, methods = parse_component(
        "self.value = 1\nfunction Widget:Hello() return 'hello' end",
        "widget",
        "Widget",
        "components",
    )
    assert fields == ["---@field value number"]
    assert "---@return string" in methods[0]
    for opening, closing, depth in [
        ("(", ")", 1000),
        ("f(", ")", 56),
        ("f{", "}", 44),
    ]:
        nested = "local value = " + opening * depth + "1" + closing * depth
        with assert_raises(ValueError):
            parse_component(nested, "widget", "Widget", "components")


def main() -> None:
    mappings()
    cluster = configuration()
    model_identity(cluster)
    presets()
    with tempfile.TemporaryDirectory(prefix="dst-settings-") as temporary:
        root = Path(temporary)
        rooms(cluster, root)
        tools(root)
    sys.stdout.write(
        "Native Python configuration, presets, room storage and local tools passed\n"
    )


if __name__ == "__main__":
    main()
