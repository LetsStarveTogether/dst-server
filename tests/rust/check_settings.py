"""Run with the isolated native wheel interpreter."""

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
from dst_server import ClusterConfig, DstError, RoomSpec
from dst_server.config import (
    UNSET,
    CaveOverrides,
    ClusterSettings,
    CustomWorldOverrides,
    DailyWindow,
    DeploymentOptions,
    ForestOverrides,
    LevelDataOverride,
    ModOverride,
    ModOverrides,
    ModSettings,
    Policy,
    RoomPreset,
    ShardConfig,
    ShardSettings,
    WorkshopDownloads,
    WorldgenOverride,
)
from dst_server.rooms import Catalog, Room, RoomStore
from dst_server.tools import (
    build_bundle,
    inspect,
    parse_component,
    parse_lua_literal,
    render_lua_literal,
    verify_bundle,
)

DUMMY_TOKEN = "private-token"  # ruff: ignore[hardcoded-password-string]


def mappings() -> None:
    for mapping in (dict, frozendict, UserDict):
        source = mapping(max_players=12)
        assert ClusterSettings.from_dict(source).to_dict() == {"max_players": 12}
        assert source == {"max_players": 12}
        world = WorldgenOverride.from_dict(
            mapping(overrides=ForestOverrides.from_dict(mapping(day="onlynight")))
        )
        assert parse_lua_literal(world.render().removeprefix("return "))[
            "overrides"
        ] == {"day": "onlynight"}
        tagged = mapping(values=ForestOverrides(day="onlynight"), kind="forest")
        assert WorldgenOverride.from_dict({"overrides": tagged}) == world
        with assert_raises(DstError, match="CaveOverrides"):
            WorldgenOverride.from_dict({
                "overrides": mapping(values=ForestOverrides(), kind="cave")
            })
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
        with assert_raises(DstError, match="limit"):
            render_lua_literal(invalid)


def world_settings() -> None:
    for overrides in (
        ForestOverrides(
            walrus="mostly", walrus_setting="rare", buzzard_setting="often"
        ),
        CaveOverrides(rabbits_setting="rare", shadowthrall_centipede="never"),
    ):
        world = WorldgenOverride(enabled=True, overrides=overrides)
        assert WorldgenOverride.parse(world.render()) == world
    for frequency in ("rare", "uncommon"):
        with assert_raises(DstError):
            ForestOverrides.from_dict({"walrus": frequency})
        world = WorldgenOverride(
            overrides=CustomWorldOverrides(values={"walrus": frequency})
        )
        assert parse_lua_literal(world.render().removeprefix("return "))[
            "overrides"
        ] == {"walrus": frequency}
    with assert_raises(DstError):
        CaveOverrides.from_dict({"shadowthrall_centipede": "often"})


def configuration() -> ClusterConfig:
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
    assert cluster.to_dict()["token"] == "*" * 10
    assert cluster.token == DUMMY_TOKEN
    assert cluster.settings.cluster_key == "private-key"
    resolved = cluster.resolve()
    surface = resolved.shards["Surface"]
    assert surface.settings.encode_user_path is True
    assert isinstance(surface.world, WorldgenOverride)
    assert isinstance(surface.world.overrides, ForestOverrides)
    assert surface.world.overrides.to_dict() == {"day": "onlynight"}
    assert settings.cluster_name is UNSET
    assert "cluster_name" not in settings.to_dict()
    settings.cluster_name = None
    assert settings.to_dict()["cluster_name"] is None
    restricted = ClusterConfig(adminlist="KU_example\n")
    assert "KU_example" not in repr(restricted.to_dict())
    assert restricted.to_files()["adminlist.txt"] == b"KU_example\n"
    cave = WorldgenOverride(overrides=CaveOverrides(has_ocean=None))
    assert cave.resolve().to_dict()["overrides"]["values"] == {"has_ocean": None}
    for invalid in [False, 1.0, 2**80]:
        with assert_raises(DstError):
            ClusterSettings.from_dict({"max_players": invalid})
    huge = 2**64 - 1
    assert ClusterSettings(steam_group_id=huge).to_dict()["steam_group_id"] == huge
    assert WorkshopDownloads.parse(f'ServerModSetup("{huge}")').items == [huge]
    literal = {"text": "世界\x00", "float": 1.0, "list": [False, 3]}
    parsed = parse_lua_literal(render_lua_literal(literal))
    assert parsed == literal
    assert isinstance(parsed["float"], float)
    with assert_raises(DstError):
        ModOverride(configuration_options={"number": 2**53})
    return cluster


def sources(root: Path) -> None:
    base = ClusterSettings.parse(
        "[NETWORK]\nwhitelist_slots = 20\ncluster_name = old\n[GAMEPLAY]\npvp = true\n"
    )
    cluster = ClusterConfig(
        settings=base,
        cluster_name=None,
        max_players=16,
        pvp=False,
        idle_timeout=0,
        cluster_key="private-key",
    )
    with assert_raises(DstError, match="whitelist_slots"):
        cluster.validate()
    cluster.settings.max_players = 32
    cluster.validate()
    assert set(cluster.shards) == {"Master", "Caves"}
    master = cluster.shards["Master"].world
    assert isinstance(master, WorldgenOverride)
    assert isinstance(master.overrides, ForestOverrides)
    master.overrides.season_start = "winter"
    assert base.cluster_name == "old"
    assert base.pvp is True
    assert cluster.settings.cluster_name is None
    assert cluster.settings.pvp is False
    assert cluster.settings.idle_timeout == 0
    assert ClusterConfig.parse(cluster.render()) == cluster
    path = root / "cluster.json"
    path.write_text(cluster.render())
    assert ClusterConfig.from_file(path) == cluster
    directory = root / "source"
    cluster.save(directory)
    assert ClusterSettings.from_file(directory / "cluster.ini") == cluster.settings
    assert (
        ShardSettings.from_file(directory / "Master/server.ini")
        == cluster.shards["Master"].settings
    )
    assert (
        WorldgenOverride.from_file(directory / "Master/worldgenoverride.lua") == master
    )
    assert ClusterConfig.from_dir(directory).to_files() == cluster.to_files()
    assert ClusterConfig.from_files(cluster.to_files()).to_files() == cluster.to_files()
    with assert_raises(DstError):
        ClusterConfig.from_file(directory / "cluster.ini")
    with assert_raises(DstError):
        ClusterConfig.from_files(cluster.to_files() | {"../escape": b""})
    source = 'local p = "CUSTOM_FROST"\nreturn {preset=p}'
    with assert_raises(DstError) as dynamic:
        WorldgenOverride.parse(source)
    assert dynamic.value.code == "unsupported"
    (directory / "Master/worldgenoverride.lua").write_text(source)
    topology = inspect(directory)
    assert topology.shards[0].name == "Master"
    assert topology.shards[0].master is True
    assert "private" not in repr(topology)
    loaded = WorldgenOverride.parse(
        'return {override_enabled=true,preset="SURVIVAL_TOGETHER",'
        'overrides={islands="never",custom_mod_key=3}}'
    )
    assert isinstance(loaded.overrides, ForestOverrides)
    loaded.overrides.day = "onlynight"
    assert WorldgenOverride.parse(loaded.render()) == loaded


def directory_hints(root: Path) -> None:
    directory = root / "client"
    master = directory / "Master"
    (master / "save").mkdir(parents=True)
    (master / "save/shardindex").write_text(
        "return {server={max_players=32,encode_user_path=false}}"
    )
    level = (
        'return {id="SURVIVAL_TOGETHER",name="World",desc="",'
        'location="forest",overrides={task_set="default"}}'
    )
    (master / "leveldataoverride.lua").write_text(level)
    for dedicated in (False, True):
        if dedicated:
            (directory / "cluster.ini").write_text("[NETWORK]\nwhitelist_slots=20\n")
            (master / "server.ini").write_text("[SHARD]\nis_master=true\n")
        cluster = ClusterConfig.from_dir(directory)
        assert cluster.settings.max_players == 32
        assert cluster.shards["Master"].settings.encode_user_path is False
        assert ClusterConfig.from_dir(directory, world_kinds={}) == cluster
        cluster.shards["Master"].level = LevelDataOverride.parse(level, kind="forest")
        assert (
            ClusterConfig.from_dir(directory, level_kinds={"Master": "forest"})
            == cluster
        )


def optional_files(root: Path) -> None:
    target = root / "target"
    initial = ClusterConfig(
        token=DUMMY_TOKEN, mod_settings=ModSettings(debug_print=True)
    )
    for index, (token, mods) in enumerate([
        (None, None),
        ("", ModSettings()),
        ("other", ModSettings(mod_errors=True, debug_print=False, force_enabled=[])),
    ]):
        config = ClusterConfig(token=token, mod_settings=mods)
        files = config.to_files()
        assert ("cluster_token.txt" in files) == (token is not None)
        assert ("mods/modsettings.lua" in files) == (mods is not None)
        directory = root / f"source-{index}"
        config.save(directory)
        for draft in (
            config,
            ClusterConfig.from_files(files),
            ClusterConfig.from_dir(directory),
        ):
            assert draft.token == token
            assert draft.mod_settings == mods
            initial.save(target)
            draft.save(target)
            applied = ClusterConfig.from_dir(target)
            assert applied.token == (DUMMY_TOKEN if token is None else token)
            assert applied.mod_settings == (
                initial.mod_settings if mods is None else mods
            )
    override = WorldgenOverride(
        enabled=True, settings_preset=None, overrides=ForestOverrides(day="onlyday")
    )
    for world in (UNSET, None, override):
        cluster = ClusterConfig(shards={"Surface": ShardConfig(world=world)})
        restored = ClusterConfig.from_files(cluster.to_files())
        assert restored.shards["Surface"].world == world


def model_identity(cluster: ClusterConfig) -> None:
    window = DailyWindow(start="12:00", end="18:00")
    policy = Policy(schedule=[window])
    room = Room(number=7, cluster=cluster, policy=policy)
    assert room.without_field("/cluster/settings").cluster.settings == ClusterSettings()
    path = "/cluster/settings/cluster_name"
    cleared = room.with_field(path, None)
    assert cleared.to_dict()["cluster"]["settings"]["cluster_name"] is None
    assert (
        "cluster_name"
        not in cleared.without_field(path).to_dict()["cluster"]["settings"]
    )
    with assert_raises(TypeError):
        room.with_field(path)
    wrong = ClusterSettings()
    with assert_raises(DstError, match="Policy"):
        room.with_field("/policy", wrong)
    with assert_raises(DstError, match="Policy"):
        room.edit_fields([("/template", "late"), ("/policy", wrong)])
    assert room.get("/policy/schedule") == [window.to_dict()]
    for invalid in (
        partial(Room, number=7, cluster=cluster, policy=wrong),
        partial(Room, number=7, cluster=cluster, deployment=Policy()),
        partial(ClusterConfig, settings=ShardSettings()),
        partial(ClusterConfig.from_dict, {"shards": {"Surface": {"settings": wrong}}}),
        partial(RoomPreset, shards={"Surface": RoomPreset(settings=wrong)}),
        partial(ModOverrides, entries={"test": Policy()}),
        partial(room.with_field, "/cluster/shards/Surface/world", Policy()),
        partial(
            room.with_field, "/cluster", {"shards": {"Surface": {"settings": wrong}}}
        ),
        partial(
            room.with_field, "/cluster/shards/Surface/mods/entries", {"test": wrong}
        ),
        partial(room.with_field, "/deployment", wrong),
        partial(room.with_field, "/policy/schedule/0", wrong),
        partial(room.with_field, "/policy/schedule", [wrong]),
        partial(Catalog, {"policy": wrong}),
        partial(Catalog, {"parts": {"example": wrong}}),
        partial(Catalog, {"templates": [{"name": "a", "preset": cluster}]}),
        partial(Catalog().preset("FOREST_CAVES").build, settings=ShardSettings()),  # ty: ignore[invalid-argument-type]
        partial(Catalog.lst().build_template, "pure_survival", settings=Policy()),  # ty: ignore[invalid-argument-type]
    ):
        with assert_raises(DstError):
            invalid()
    with assert_raises(TypeError):
        ModOverride(configuration_options={"test": Policy()})

    updated = room.edit_fields(
        deque([
            ("/policy", policy),
            ("/policy/schedule/-", window),
            ("/deployment", DeploymentOptions()),
            ("/cluster/settings", ClusterSettings(max_players=4)),
            ("/cluster/shards/Surface/world/overrides", ForestOverrides(day="onlyday")),
            ("/cluster/shards/Surface/mods", {"entries": {"test": ModOverride()}}),
        ])
    )
    assert updated.get("/policy/schedule") == [window.to_dict()] * 2
    assert updated.get("/cluster/settings/max_players") == 4
    assert updated.get("/cluster/shards/Surface/world/overrides") == {
        "kind": "forest",
        "values": {"day": "onlyday"},
    }
    assert room.with_field("/policy", {}).get("/policy/schedule") == []
    with assert_raises(DstError, match="limit"):
        room.edit_fields([("/policy", policy)] * 20_000)
    nested = []
    for _ in range(61):
        nested = [nested]
    mod = ModOverride(configuration_options={"x": nested})
    with assert_raises(DstError, match="nesting"):
        updated.edit_fields([("/cluster/shards/Surface/mods/entries/test", mod)])


def presets() -> None:
    for invalid in ("[]", '{"deployment": ["example:stable"]}'):
        with assert_raises(DstError, match="object"):
            Catalog(json.loads(invalid))
    native = Catalog()
    assert native.template_names() == []
    assert native.room_numbers() == []
    preset = RoomPreset.compose([
        native.preset("FOREST_CAVES"),
        native.preset("ENDLESS"),
    ])
    assert preset.build().token is None
    built = preset.build(token=DUMMY_TOKEN)
    assert built.token == DUMMY_TOKEN
    assert built.to_dict()["shards"]["forest"]["world"]["settings_preset"] == "ENDLESS"
    catalog = Catalog({
        "policy": Policy(),
        "base": native.preset("FOREST_CAVES"),
        "templates": [{"name": "demo", "rooms": [[7, 7]], "preset": RoomPreset()}],
        "schedules": [
            {
                "rooms": [[7, 7]],
                "label": "evening",
                "window": DailyWindow(start="19:15", end="22:45"),
            }
        ],
    })
    assert catalog.fleet_room(7).get("/policy/schedule/0/start") == "19:15"
    scheduled = catalog.room_schedule(7)
    assert scheduled
    assert scheduled.to_dict() == {
        "label": "evening",
        "start": "19:15",
        "end": "22:45",
    }
    demo = catalog.build_template("demo", settings=ClusterSettings(max_players=7))
    assert demo.settings.max_players == 7
    assert demo.token is None
    assert catalog.build_template("demo", token="").token == ""
    assert catalog.fleet_room(7).cluster.token is None


def room_spec(cluster: ClusterConfig) -> Room:
    headers = "API_KEY"
    spec = RoomSpec(
        cluster=cluster,
        deployment=DeploymentOptions(environment={headers: "fixture-header"}),
    )
    room = spec.to_room(250)
    assert "number" not in spec.to_dict()
    assert "fixture-header" not in repr(spec)
    assert spec.deployment.resolve().environment == {headers: "fixture-header"}
    assert DUMMY_TOKEN not in json.dumps(spec.to_dict())
    assert "fixture-header" not in json.dumps(spec.to_dict())
    with assert_raises(DstError) as invalid:
        spec.cluster = {"token": DUMMY_TOKEN}  # ty: ignore[invalid-assignment]
    assert DUMMY_TOKEN not in str(invalid.value)
    copied = RoomSpec.from_room(room)
    assert copied.cluster.token == DUMMY_TOKEN
    assert copied.deployment.environment == {headers: "fixture-header"}
    assert copied.to_room(249).number == 249
    assert "fixture-header" not in repr(room)
    assert room.get(f"/deployment/environment/{headers}") == "*" * 10
    updated = room.edit_fields([
        ("/template", "custom"),
        ("/cluster/settings/max_players", 10),
    ])
    assert updated.get("/template") == "custom"
    assert updated.get("/cluster/settings/max_players") == 10
    assert room.to_dict()["deployment"]["environment"][headers] == "*" * 10
    named = RoomSpec(
        cluster=ClusterConfig.from_dict({
            "shards": {"environment": {"settings": {"server_port": 12345}}}
        })
    )
    assert (
        named.to_room(1).get("/cluster/shards/environment/settings/server_port")
        == 12345
    )
    return room


def rooms(cluster: ClusterConfig, root: Path) -> None:
    store = RoomStore(root)
    room = room_spec(cluster)
    with assert_raises(DstError, match="deployment options"):
        store.save(room)
    room = Room(number=250, cluster=cluster)
    assert store.save(room)
    assert store.numbers() == [250]
    with (store.path(250) / ".dst-room.lock").open("rb") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        assert store.load(250).cluster.token == DUMMY_TOKEN
        assert [room.number for room in store.list()] == [250]
        assert ClusterConfig.from_dir(store.path(250)).to_files() == cluster.to_files()
        for operation in (
            partial(store.save, room),
            partial(store.save_policy, room),
            partial(cluster.save, store.path(250)),
        ):
            with assert_raises(DstError, match="room is busy"):
                operation()
    permissions = store.path(250) / "blocklist.txt"
    permissions.write_bytes(b"KU_NEW\r\n")
    edited = store.load(250).with_field("/cluster/settings/max_players", 10)
    assert store.save(edited) == [store.path(250) / "cluster.ini"]
    assert permissions.read_bytes() == b"KU_NEW\r\n"
    assert "blocklist" not in store.load(250).to_dict()["cluster"]
    lst = Catalog.lst()
    instance = Room(number=7, template="afk", cluster=lst.build_template("afk"))
    store.save(instance)
    assert store.load(7).to_dict()["template"] == "afk"
    assert json.loads((store.path(7) / ".dst-server.json").read_text()) == {
        "template": "afk"
    }
    assert lst.fleet_room(219).number == 219
    with assert_raises(DstError):
        lst.fleet_room(True)
    state = store.path(250) / ".dst-server.json"
    assert not state.exists()
    store.save_policy(room.with_field("/policy/mod_auto_update", False))
    assert json.loads(state.read_text()) == {"policy": {"mod_auto_update": False}}
    assert store.load(250).get("/policy/mod_auto_update") is False
    store.save_policy(room)
    assert not state.exists()
    assert store.load(250).to_dict()["policy"] == room.to_dict()["policy"]


def tools(root: Path) -> None:
    archive = root / "source.zip"
    output = root / "managed.zip"
    with ZipFile(archive, "w") as bundle:
        bundle.writestr("scripts/main.lua", 'require("globalvariableoverrides")\n')
        bundle.writestr(
            "scripts/globalvariableoverrides.lua", "-- Intentionally blank\n"
        )
    bundle = build_bundle(archive, output)
    assert verify_bundle(output, source=archive).source_digest == bundle.source_digest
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
        with assert_raises(DstError):
            parse_component(nested, "widget", "Widget", "components")


def main() -> None:
    mappings()
    world_settings()
    cluster = configuration()
    model_identity(cluster)
    presets()
    with tempfile.TemporaryDirectory(prefix="dst-settings-") as temporary:
        root = Path(temporary)
        sources(root)
        directory_hints(root)
        optional_files(root)
        rooms(cluster, root)
        tools(root)
    sys.stdout.write(
        "Native Python configuration, presets, room storage and local tools passed\n"
    )


if __name__ == "__main__":
    main()
