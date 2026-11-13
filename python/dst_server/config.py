"""Editable DST configuration.

Omitted options inherit. Nullable fields use UNSET for omission and None to
clear. For optional files use None to inherit and an empty value to clear.
Use to_dict() for display. render(), to_files() and dataclasses.asdict()
include credentials.
"""

# ruff: file-ignore[private-member-access]

from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass, field, fields
from os import PathLike
from pathlib import Path
from typing import Any, ClassVar, Literal, Self
lazy from asyncio import to_thread

lazy import dst_server

lazy from . import _native as _sdk
lazy from ._records import error

__all__ = [
    "UNSET",
    "CaveOverrides",
    "ClusterConfig",
    "ClusterSettings",
    "ConfigSource",
    "CustomWorldOverrides",
    "DailyWindow",
    "DeploymentOptions",
    "ForestOverrides",
    "LavaArenaOverrides",
    "LevelDataOverride",
    "ModOverride",
    "ModOverrides",
    "ModSettings",
    "Policy",
    "PortMapping",
    "QuagmireOverrides",
    "RoomPreset",
    "ShardConfig",
    "ShardSettings",
    "WorkshopDownloads",
    "WorldOverrides",
    "WorldValues",
    "WorldgenOverride",
]

UNSET = sentinel("UNSET")


@dataclass(slots=True, repr=False)
class _Config:
    _children: ClassVar[frozendict[str, Callable[[Any], object]]] = frozendict()

    def __post_init__(self) -> None:
        self._load(self._native.dump(secrets=True))

    def _values(self) -> dict[str, Any]:
        values = {
            item.name: value
            for item in fields(self)
            if (value := getattr(self, item.name)) is not item.default
        }
        if isinstance(self, _LoadedForestOverrides | _LoadedCaveOverrides):
            custom = values.pop("custom")
            return {**custom, **values}
        return values

    @property
    def _native(self) -> _sdk.Configuration:
        # Snapshot current edits, including nested changes, at the call boundary.
        return _sdk.Configuration(type(self).__name__, self._values())

    def _load(self, values: dict[str, Any]) -> None:
        if isinstance(self, _LoadedForestOverrides | _LoadedCaveOverrides):
            # A native save may contain custom options alongside standard controls.
            known = {item.name for item in fields(self)} - {"custom"}
            values["custom"] = {key: v for key, v in values.items() if key not in known}
        for item in fields(self):
            value = values.get(item.name, item.default)
            convert = self._children.get(item.name)
            if convert and value is not None and value is not UNSET:
                value = convert(value)
            setattr(self, item.name, value)

    @classmethod
    def _decode(cls, values: dict[str, Any]) -> Self:
        instance = cls.__new__(cls)
        instance._load(values)
        return instance

    @classmethod
    def _from_native(cls, snapshot: _sdk.Configuration) -> Self:
        return cls._decode(snapshot.dump(secrets=True))

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> Self:
        return cls._from_native(_sdk.Configuration(cls.__name__, data))

    def to_dict(self) -> dict[str, Any]:
        """Return explicit fields with credentials masked."""
        return self._native.dump()

    def validate(self) -> None:
        """Check the edited fields and their relationships."""
        self._native.validate()

    def resolve(self) -> Self:
        """Check the configuration and return a copy with defaults applied."""
        return self._decode(self._native.dump(defaults=True, secrets=True))

    def __repr__(self) -> str:
        try:
            return repr(self._native)
        except _sdk.DstError, ValueError, TypeError:
            return f"{type(self).__name__}(<invalid>)"


class _File(_Config):
    __slots__ = ()

    @classmethod
    def from_file(cls, source: str | PathLike[str]) -> Self:
        return cls._from_native(_sdk.Configuration.from_file(cls.__name__, source))

    @classmethod
    def parse(cls, source: str) -> Self:
        return cls._from_native(_sdk.Configuration.parse(cls.__name__, source))

    def render(self) -> str:
        """Render trusted file contents, including any credentials."""
        return self._native.render()


class _Ini(_File):
    __slots__ = ()

    def render(self, *, multi_shard: bool | None = None) -> str:
        return self._native.render(multi_shard=multi_shard)


type _ClusterLanguage = Literal[
    "en",
    "fr",
    "es",
    "mex",
    "tr",
    "de",
    "it",
    "pt",
    "pl",
    "ru",
    "ko",
    "zh",
    "zht",
    "zhr",
]
type _Frequency = Literal["never", "rare", "default", "often", "always"]
type _WorldgenFrequency = Literal[
    "never", "rare", "uncommon", "default", "often", "mostly", "always", "insane"
]
type _WalrusCampFrequency = Literal[
    "never", "default", "often", "mostly", "always", "insane"
]
type _SeasonLength = Literal[
    "noseason",
    "veryshortseason",
    "shortseason",
    "default",
    "longseason",
    "verylongseason",
    "random",
]
type _YesNo = Literal["never", "default"]
type _EnabledDisabled = Literal["none", "always"]
type _Branching = Literal["never", "least", "default", "most", "random"]
type _RegrowthSpeed = Literal[
    "never", "veryslow", "slow", "default", "fast", "veryfast"
]
type _EventSetting = Literal["default", "enabled"]
type _DamageSetting = Literal["nonlethal", "default"]
type _Day = Literal[
    "default",
    "longday",
    "longdusk",
    "longnight",
    "noday",
    "nodusk",
    "nonight",
    "onlyday",
    "onlydusk",
    "onlynight",
]
type _DropEverything = Literal["default", "always"]
type _ExtraStartingItems = Literal["0", "5", "default", "15", "20", "none"]
type _LayoutMode = Literal["LinkNodesByKeys", "RestrictNodesByKey"]
type _DamageTaken = Literal["always", "none", "more"]
type _AutoDetect = Literal["never", "default", "always"]
type _OceanWorldgenFrequency = Literal[
    "ocean_never",
    "ocean_rare",
    "ocean_uncommon",
    "ocean_default",
    "ocean_often",
    "ocean_mostly",
    "ocean_always",
    "ocean_insane",
]
type _Petrification = Literal["none", "few", "default", "many", "max"]
type _StartingSwaps = Literal["classic", "default", "highly random"]
type _ResetTime = Literal["none", "slow", "default", "fast", "always"]
type _SeasonStart = Literal[
    "default",
    "autumn",
    "winter",
    "spring",
    "summer",
    "autumn|spring",
    "winter|summer",
    "autumn|winter|spring|summer",
]
type _SpawnMode = Literal["fixed", "scatter"]
type _SpecialEvent = Literal["none", "default"]
type _ForestStartLocation = Literal["default", "plus", "darkness"]
type _ForestTaskSet = Literal["default", "classic"]
type _WorldSize = Literal["small", "medium", "default", "large", "huge"]
type _LoadedForestIslands = Literal["always", "never", "default", "sometimes", "often"]
type _AtriumSpeed = Literal["veryslow", "slow", "default", "fast", "veryfast"]
type _CaveStartLocation = Literal["caves"]
type _CaveTaskSet = Literal["cave_default"]
type _LoadedCaveRoads = Literal["never"]
type _DiseaseDelay = Literal["none", "random", "long", "default", "short"]
type _QuagmireStartLocation = Literal["quagmire_startlocation"]
type _QuagmireTaskSet = Literal["quagmire_taskset"]
type _LavaArenaStartLocation = Literal["lavaarena"]
type _LavaArenaTaskSet = Literal["lavaarena_taskset"]


@dataclass(kw_only=True, slots=True, repr=False)
class ClusterSettings(_Ini):
    max_snapshots: int | None = None
    console_enabled: bool | None = None
    use_alternate_gc: bool | None = None
    mods_enabled: bool | None = None
    shard_enabled: bool | None = None
    bind_ip: str | None = None
    master_ip: str | UNSET | None = UNSET
    master_port: int | None = None
    cluster_key: str | UNSET | None = UNSET
    steam_group_only: bool | None = None
    steam_group_id: int | None = None
    steam_group_admins: bool | None = None
    cluster_name: str | UNSET | None = UNSET
    cluster_password: str | UNSET | None = UNSET
    cluster_description: str | None = None
    tick_rate: int | None = None
    offline_cluster: bool | None = None
    lan_only_cluster: bool | None = None
    autosaver_enabled: bool | None = None
    whitelist_slots: int | None = None
    cluster_language: _ClusterLanguage | None = None
    connection_timeout: int | None = None
    internet_broadcasting_enabled: bool | None = None
    idle_timeout: int | None = None
    override_dns: str | UNSET | None = UNSET
    max_players: int | None = None
    pvp: bool | None = None
    game_mode: str | None = None
    pause_when_empty: bool | None = None
    vote_enabled: bool | None = None


@dataclass(kw_only=True, slots=True, repr=False)
class ShardSettings(_Ini):
    is_master: bool | None = None
    name: str | UNSET | None = UNSET
    id: int | UNSET | None = UNSET
    bind_ip: str | UNSET | None = UNSET
    master_ip: str | UNSET | None = UNSET
    master_port: int | UNSET | None = UNSET
    cluster_key: str | UNSET | None = UNSET
    master_server_port: int | None = None
    server_port: int | None = None
    encode_user_path: bool | None = None


@dataclass(kw_only=True, slots=True, repr=False)
class _CommonOverrides(_Config):
    autumn: _SeasonLength | None = None
    basicresource_regrowth: _EnabledDisabled | None = None
    beefaloheat: _Frequency | None = None
    brightmarecreatures: _Frequency | None = None
    crow_carnival: _EventSetting | None = None
    darkness: _DamageSetting | None = None
    day: _Day | None = None
    dropeverythingondespawn: _DropEverything | None = None
    extrastartingitems: _ExtraStartingItems | None = None
    ghostenabled: _EnabledDisabled | None = None
    ghostsanitydrain: _EnabledDisabled | None = None
    hallowed_nights: _EventSetting | None = None
    healthpenalty: _EnabledDisabled | None = None
    hunger: _DamageSetting | None = None
    krampus: _Frequency | None = None
    lessdamagetaken: _DamageTaken | None = None
    portalresurection: _EnabledDisabled | None = None
    resettime: _ResetTime | None = None
    season_start: _SeasonStart | None = None
    seasonalstartingitems: _YesNo | None = None
    shadowcreatures: _Frequency | None = None
    spawnmode: _SpawnMode | None = None
    spawnprotection: _AutoDetect | None = None
    specialevent: _SpecialEvent | None = None
    spring: _SeasonLength | None = None
    summer: _SeasonLength | None = None
    temperaturedamage: _DamageSetting | None = None
    winter: _SeasonLength | None = None
    winters_feast: _EventSetting | None = None
    year_of_the_beefalo: _EventSetting | None = None
    year_of_the_bunnyman: _EventSetting | None = None
    year_of_the_carrat: _EventSetting | None = None
    year_of_the_catcoon: _EventSetting | None = None
    year_of_the_dragonfly: _EventSetting | None = None
    year_of_the_gobbler: _EventSetting | None = None
    year_of_the_knight: _EventSetting | None = None
    year_of_the_pig: _EventSetting | None = None
    year_of_the_snake: _EventSetting | None = None
    year_of_the_varg: _EventSetting | None = None


@dataclass(kw_only=True, slots=True, repr=False)
class _SurvivalOverrides(_CommonOverrides):
    bats_setting: _Frequency | None = None
    berrybush: _WorldgenFrequency | None = None
    boons: _WorldgenFrequency | None = None
    branching: _Branching | None = None
    bunnymen_setting: _Frequency | None = None
    chess: _WorldgenFrequency | None = None
    evergreen_regrowth: _RegrowthSpeed | None = None
    flint: _WorldgenFrequency | None = None
    fruitfly: _Frequency | None = None
    ghosts: _Frequency | None = None
    grass: _WorldgenFrequency | None = None
    grassgekkos: _Frequency | None = None
    liefs: _Frequency | None = None
    loop: _AutoDetect | None = None
    marshbush: _WorldgenFrequency | None = None
    merms: _Frequency | None = None
    moles_setting: _Frequency | None = None
    moon_spider: _Frequency | None = None
    mushroom: _WorldgenFrequency | None = None
    mutated_birds: _YesNo | None = None
    mutated_merm: _YesNo | None = None
    mutated_spiderqueen: _YesNo | None = None
    pigs_setting: _Frequency | None = None
    prefabswaps_start: _StartingSwaps | None = None
    rabbits_setting: _Frequency | None = None
    reeds: _WorldgenFrequency | None = None
    reeds_regrowth: _RegrowthSpeed | None = None
    regrowth: _RegrowthSpeed | None = None
    rock: _WorldgenFrequency | None = None
    sapling: _WorldgenFrequency | None = None
    spider_warriors: _YesNo | None = None
    spiderqueen: _Frequency | None = None
    spiders: _WorldgenFrequency | None = None
    spiders_setting: _Frequency | None = None
    tallbirds_setting: _Frequency | None = None
    tentacles: _WorldgenFrequency | None = None
    touchstone: _WorldgenFrequency | None = None
    trees: _WorldgenFrequency | None = None
    twiggytrees_regrowth: _RegrowthSpeed | None = None
    weather: _Frequency | None = None
    world_size: _WorldSize | None = None


@dataclass(kw_only=True, slots=True, repr=False)
class ForestOverrides(_SurvivalOverrides):
    alternatehunt: _Frequency | None = None
    angrybees: _WorldgenFrequency | None = None
    antliontribute: _Frequency | None = None
    balatro: _YesNo | None = None
    bananabush_portalrate: _Frequency | None = None
    bearger: _Frequency | None = None
    beefalo: _WorldgenFrequency | None = None
    beequeen: _Frequency | None = None
    bees: _WorldgenFrequency | None = None
    bees_setting: _Frequency | None = None
    birds: _Frequency | None = None
    butterfly: _Frequency | None = None
    buzzard: _WorldgenFrequency | None = None
    buzzard_setting: _Frequency | None = None
    cactus: _WorldgenFrequency | None = None
    cactus_regrowth: _RegrowthSpeed | None = None
    carrot: _WorldgenFrequency | None = None
    carrots_regrowth: _RegrowthSpeed | None = None
    catcoon: _WorldgenFrequency | None = None
    catcoons: _Frequency | None = None
    cookiecutters: _Frequency | None = None
    crabking: _Frequency | None = None
    daywalker2: _Frequency | None = None
    deciduousmonster: _Frequency | None = None
    deciduoustree_regrowth: _RegrowthSpeed | None = None
    deerclops: _Frequency | None = None
    dragonfly: _Frequency | None = None
    eyeofterror: _Frequency | None = None
    fishschools: _Frequency | None = None
    flowers: _WorldgenFrequency | None = None
    flowers_regrowth: _RegrowthSpeed | None = None
    frograin: _Frequency | None = None
    frogs: _Frequency | None = None
    gnarwail: _Frequency | None = None
    goosemoose: _Frequency | None = None
    has_ocean: bool | None = None
    hound_mounds: _Frequency | None = None
    houndmound: _WorldgenFrequency | None = None
    hounds: _Frequency | None = None
    hunt: _Frequency | None = None
    junkyard: _YesNo | None = None
    keep_disconnected_tiles: bool | None = None
    klaus: _Frequency | None = None
    layout_mode: _LayoutMode | None = None
    lightcrab_portalrate: _Frequency | None = None
    lightning: _Frequency | None = None
    lightninggoat: _WorldgenFrequency | None = None
    lightninggoat_setting: _Frequency | None = None
    lunarhail_frequency: _Frequency | None = None
    lunarthrall_plants: _Frequency | None = None
    lureplants: _Frequency | None = None
    malbatross: _Frequency | None = None
    merm: _WorldgenFrequency | None = None
    meteorshowers: _Frequency | None = None
    meteorspawner: _WorldgenFrequency | None = None
    moles: _WorldgenFrequency | None = None
    monkeytail_portalrate: _Frequency | None = None
    moon_berrybush: _WorldgenFrequency | None = None
    moon_bullkelp: _WorldgenFrequency | None = None
    moon_carrot: _WorldgenFrequency | None = None
    moon_fissure: _WorldgenFrequency | None = None
    moon_fruitdragon: _WorldgenFrequency | None = None
    moon_hotspring: _WorldgenFrequency | None = None
    moon_rock: _WorldgenFrequency | None = None
    moon_sapling: _WorldgenFrequency | None = None
    moon_spiders: _WorldgenFrequency | None = None
    moon_starfish: _WorldgenFrequency | None = None
    moon_tree: _WorldgenFrequency | None = None
    moon_tree_regrowth: _RegrowthSpeed | None = None
    mosquitos: _Frequency | None = None
    mutated_bearger: _YesNo | None = None
    mutated_bird_gestalt: _YesNo | None = None
    mutated_buzzard_gestalt: _YesNo | None = None
    mutated_deerclops: _YesNo | None = None
    mutated_hounds: _YesNo | None = None
    mutated_warg: _YesNo | None = None
    no_joining_islands: bool | None = None
    no_wormholes_to_disconnected_tiles: bool | None = None
    ocean_bullkelp: _WorldgenFrequency | None = None
    ocean_otterdens: _WorldgenFrequency | None = None
    ocean_seastack: _OceanWorldgenFrequency | None = None
    ocean_shoal: _WorldgenFrequency | None = None
    ocean_waterplant: _OceanWorldgenFrequency | None = None
    ocean_wobsterden: _WorldgenFrequency | None = None
    otters_setting: _Frequency | None = None
    palmcone_seed_portalrate: _Frequency | None = None
    palmconetree: _WorldgenFrequency | None = None
    palmconetree_regrowth: _RegrowthSpeed | None = None
    penguins: _Frequency | None = None
    penguins_moon: _YesNo | None = None
    perd: _Frequency | None = None
    petrification: _Petrification | None = None
    pigs: _WorldgenFrequency | None = None
    pirateraids: _Frequency | None = None
    ponds: _WorldgenFrequency | None = None
    portal_spawnrate: _Frequency | None = None
    powder_monkey_portalrate: _Frequency | None = None
    rabbits: _WorldgenFrequency | None = None
    rifts_enabled: _AutoDetect | None = None
    rifts_frequency: _Frequency | None = None
    roads: _YesNo | None = None
    rock_ice: _WorldgenFrequency | None = None
    saltstack_regrowth: _RegrowthSpeed | None = None
    sharkboi: _Frequency | None = None
    sharks: _Frequency | None = None
    squid: _Frequency | None = None
    stageplays: _YesNo | None = None
    start_location: _ForestStartLocation | None = None
    summerhounds: _YesNo | None = None
    tallbirds: _WorldgenFrequency | None = None
    task_set: _ForestTaskSet | None = None
    terrariumchest: _YesNo | None = None
    tumbleweed: _WorldgenFrequency | None = None
    walrus: _WalrusCampFrequency | None = None
    walrus_setting: _Frequency | None = None
    wanderingtrader_enabled: _EnabledDisabled | None = None
    wasps: _Frequency | None = None
    wildfires: _Frequency | None = None
    winterhounds: _YesNo | None = None
    wobsters: _Frequency | None = None
    wormhole_prefab: str | None = None


@dataclass(kw_only=True, slots=True, repr=False)
class CaveOverrides(_SurvivalOverrides):
    acidrain_enabled: _EnabledDisabled | None = None
    atriumgate: _AtriumSpeed | None = None
    banana: _WorldgenFrequency | None = None
    bat_boss: _Frequency | None = None
    bats: _WorldgenFrequency | None = None
    bunnymen: _WorldgenFrequency | None = None
    cave_ponds: _WorldgenFrequency | None = None
    cave_spiders: _WorldgenFrequency | None = None
    cave_vent_mite: _Frequency | None = None
    cavelight: _RegrowthSpeed | None = None
    chest_mimics: _Frequency | None = None
    daywalker: _Frequency | None = None
    dustmoths: _Frequency | None = None
    earthquakes: _Frequency | None = None
    fern: _WorldgenFrequency | None = None
    fissure: _WorldgenFrequency | None = None
    flower_cave: _WorldgenFrequency | None = None
    flower_cave_regrowth: _RegrowthSpeed | None = None
    gelblobs: _Frequency | None = None
    has_ocean: bool | UNSET | None = UNSET
    ink_blights: _Frequency | None = None
    itemmimics: _Frequency | None = None
    keep_disconnected_tiles: bool | UNSET | None = UNSET
    layout_mode: _LayoutMode | None = None
    lichen: _WorldgenFrequency | None = None
    lightflier_flower_regrowth: _RegrowthSpeed | None = None
    lightfliers: _Frequency | None = None
    molebats: _Frequency | None = None
    monkey: _WorldgenFrequency | None = None
    monkey_setting: _Frequency | None = None
    mushgnome: _Frequency | None = None
    mushtree: _WorldgenFrequency | None = None
    mushtree_moon_regrowth: _RegrowthSpeed | None = None
    mushtree_regrowth: _RegrowthSpeed | None = None
    nightmarecreatures: _Frequency | None = None
    no_joining_islands: bool | UNSET | None = UNSET
    no_wormholes_to_disconnected_tiles: bool | UNSET | None = UNSET
    rifts_enabled_cave: _AutoDetect | None = None
    rifts_frequency_cave: _Frequency | None = None
    rocky: _WorldgenFrequency | None = None
    rocky_boss: _Frequency | None = None
    rocky_setting: _Frequency | None = None
    shadowthrall_centipede: _YesNo | None = None
    shadowthrall_parasites: _Frequency | None = None
    slurper: _WorldgenFrequency | None = None
    slurtles: _WorldgenFrequency | None = None
    slurtles_setting: _Frequency | None = None
    snurtles: _Frequency | None = None
    spider_dropper: _Frequency | None = None
    spider_hider: _Frequency | None = None
    spider_spitter: _Frequency | None = None
    start_location: _CaveStartLocation | None = None
    task_set: _CaveTaskSet | None = None
    toadstool: _Frequency | None = None
    tree_rock: _WorldgenFrequency | None = None
    tree_rock_regrowth: _RegrowthSpeed | None = None
    wormattacks: _Frequency | None = None
    wormattacks_boss: _Frequency | None = None
    wormhole_prefab: str | None = None
    wormlights: _WorldgenFrequency | None = None
    worms: _WorldgenFrequency | None = None


@dataclass(kw_only=True, slots=True, repr=False)
class _EventOverrides(_CommonOverrides):
    boons: _WorldgenFrequency | None = None
    layout_mode: _LayoutMode | None = None
    no_joining_islands: bool | None = None
    no_wormholes_to_disconnected_tiles: bool | None = None
    poi: _WorldgenFrequency | None = None
    protected: _WorldgenFrequency | None = None
    roads: _YesNo | None = None
    touchstone: _WorldgenFrequency | None = None
    traps: _WorldgenFrequency | None = None
    world_size: _WorldSize | None = None


@dataclass(kw_only=True, slots=True, repr=False)
class QuagmireOverrides(_EventOverrides):
    branching: _Branching | None = None
    disease_delay: _DiseaseDelay | None = None
    keep_disconnected_tiles: bool | None = None
    loop_percent: float | None = None
    petrification: _Petrification | None = None
    prefabswaps_start: _StartingSwaps | None = None
    start_location: _QuagmireStartLocation | None = None
    task_set: _QuagmireTaskSet | None = None
    wildfires: _Frequency | None = None


@dataclass(kw_only=True, slots=True, repr=False)
class LavaArenaOverrides(_EventOverrides):
    keep_disconnected_tiles: bool | None = None
    start_location: _LavaArenaStartLocation | None = None
    task_set: _LavaArenaTaskSet | None = None


@dataclass(kw_only=True, slots=True, repr=False)
class WorldOverrides(_Config):
    """Empty overrides for a world with no specified location."""


type _Scalar = str | int | float | bool


@dataclass(kw_only=True, slots=True, repr=False)
class CustomWorldOverrides(_Config):
    values: dict[str, _Scalar] = field(default_factory=dict)

    def _load(self, values: dict[str, Any]) -> None:
        self.values = values

    def _values(self) -> dict[str, Any]:
        return self.values


@dataclass(kw_only=True, slots=True, repr=False)
class _LoadedForestOverrides(ForestOverrides):
    islands: _LoadedForestIslands | UNSET | None = UNSET
    custom: dict[str, _Scalar] = field(default_factory=dict)


@dataclass(kw_only=True, slots=True, repr=False)
class _LoadedCaveOverrides(CaveOverrides):
    roads: _LoadedCaveRoads | UNSET | None = UNSET
    custom: dict[str, _Scalar] = field(default_factory=dict)


type WorldValues = (
    WorldOverrides
    | ForestOverrides
    | CaveOverrides
    | QuagmireOverrides
    | LavaArenaOverrides
    | CustomWorldOverrides
)
_WORLD_TYPES: dict[str, type[WorldValues]] = {
    "world": WorldOverrides,
    "forest": ForestOverrides,
    "cave": CaveOverrides,
    "quagmire": QuagmireOverrides,
    "lavaarena": LavaArenaOverrides,
    "custom": CustomWorldOverrides,
    "loaded_forest": _LoadedForestOverrides,
    "loaded_cave": _LoadedCaveOverrides,
}


class _WorldFile(_File):
    __slots__ = ()
    _children = frozendict(
        overrides=lambda data: _WORLD_TYPES[data["kind"]]._decode(data["values"])
    )

    @classmethod
    def parse(cls, source: str, *, kind: str | None = None) -> Self:
        return cls._from_native(
            _sdk.Configuration.parse(cls.__name__, source, kind=kind)
        )


@dataclass(kw_only=True, slots=True, repr=False)
class WorldgenOverride(_WorldFile):
    enabled: bool | None = None
    overrides: WorldValues | None = None
    settings_preset: str | UNSET | None = UNSET
    worldgen_preset: str | UNSET | None = UNSET


@dataclass(kw_only=True, slots=True, repr=False)
class LevelDataOverride(_WorldFile):
    id: str
    name: str
    desc: str
    location: str
    overrides: WorldValues
    override_triggers: dict[str, Any] | UNSET | None = UNSET
    substitutes: dict[str, Any] | UNSET | None = UNSET
    background_node_range: list[int] | UNSET | None = UNSET
    baseid: str | UNSET | None = UNSET
    blocker_blank_room_name: str | UNSET | None = UNSET
    custom_settings_desc: str | UNSET | None = UNSET
    custom_settings_id: str | UNSET | None = UNSET
    custom_settings_name: str | UNSET | None = UNSET
    custom_worldgen_desc: str | UNSET | None = UNSET
    custom_worldgen_id: str | UNSET | None = UNSET
    custom_worldgen_name: str | UNSET | None = UNSET
    hideinfrontend: bool | UNSET | None = UNSET
    hideminimap: bool | UNSET | None = UNSET
    max_playlist_position: int | UNSET | None = UNSET
    min_playlist_position: int | UNSET | None = UNSET
    numrandom_set_pieces: int | UNSET | None = UNSET
    ordered_story_setpieces: list[str] | UNSET | None = UNSET
    override_level_string: bool | UNSET | None = UNSET
    playstyle: str | UNSET | None = UNSET
    random_set_pieces: list[str] | UNSET | None = UNSET
    required_prefabs: list[str] | UNSET | None = UNSET
    required_setpieces: list[str] | UNSET | None = UNSET
    settings_baseid: str | UNSET | None = UNSET
    settings_desc: str | UNSET | None = UNSET
    settings_id: str | UNSET | None = UNSET
    settings_name: str | UNSET | None = UNSET
    version: int | UNSET | None = UNSET
    worldgen_baseid: str | UNSET | None = UNSET
    worldgen_desc: str | UNSET | None = UNSET
    worldgen_id: str | UNSET | None = UNSET
    worldgen_name: str | UNSET | None = UNSET


@dataclass(kw_only=True, slots=True, repr=False)
class ModOverride(_Config):
    configuration_options: dict[str, Any] | UNSET | None = UNSET
    enabled: bool | UNSET | None = UNSET


@dataclass(kw_only=True, slots=True, repr=False)
class ModOverrides(_File):
    client_mods_disabled: bool | UNSET | None = UNSET
    entries: dict[str, ModOverride] | None = None
    _children = frozendict(
        entries=lambda data: {k: ModOverride._decode(v) for k, v in data.items()}
    )


@dataclass(kw_only=True, slots=True, repr=False)
class ModSettings(_File):
    debug_print: bool | None = None
    disable_local_mod_warning: bool | None = None
    disable_mod_disabling: bool | None = None
    force_enabled: list[str] | None = None
    mod_errors: bool | None = None


@dataclass(kw_only=True, slots=True, repr=False)
class WorkshopDownloads(_File):
    collections: list[int] | None = None
    items: list[int] | None = None


@dataclass(kw_only=True, slots=True, repr=False)
class ShardConfig(_Config):
    settings: ShardSettings = field(default_factory=ShardSettings)
    level: LevelDataOverride | UNSET | None = UNSET
    mods: ModOverrides | None = None
    world: WorldgenOverride | UNSET | None = UNSET
    _children = frozendict(
        settings=ShardSettings._decode,
        level=LevelDataOverride._decode,
        mods=ModOverrides._decode,
        world=WorldgenOverride._decode,
    )


def _shards(data: dict[str, Any]) -> dict[str, ShardConfig]:
    return {name: ShardConfig._decode(value) for name, value in data.items()}


@dataclass(init=False, slots=True, repr=False)
class ClusterConfig(_File):
    """Editable game configuration, defaulting to Master and Caves.

    Explicit setting keywords take precedence over the supplied settings.
    """

    settings: ClusterSettings
    shards: dict[str, ShardConfig]
    token: str | None = None
    mod_settings: ModSettings | None = None
    downloads: WorkshopDownloads | None = None
    adminlist: str | None = None
    blocklist: str | None = None
    whitelist: str | None = None
    _children = frozendict(
        settings=ClusterSettings._decode,
        shards=_shards,
        mod_settings=ModSettings._decode,
        downloads=WorkshopDownloads._decode,
    )

    def __init__(
        self,
        *,
        settings: ClusterSettings | None = None,
        shards: dict[str, ShardConfig] | None = None,
        token: str | None = None,
        mod_settings: ModSettings | None = None,
        downloads: WorkshopDownloads | None = None,
        adminlist: str | None = None,
        blocklist: str | None = None,
        whitelist: str | None = None,
        max_snapshots: int | None = None,
        console_enabled: bool | None = None,
        use_alternate_gc: bool | None = None,
        mods_enabled: bool | None = None,
        shard_enabled: bool | None = None,
        bind_ip: str | None = None,
        master_ip: str | UNSET | None = UNSET,
        master_port: int | None = None,
        cluster_key: str | UNSET | None = UNSET,
        steam_group_only: bool | None = None,
        steam_group_id: int | None = None,
        steam_group_admins: bool | None = None,
        cluster_name: str | UNSET | None = UNSET,
        cluster_password: str | UNSET | None = UNSET,
        cluster_description: str | None = None,
        tick_rate: int | None = None,
        offline_cluster: bool | None = None,
        lan_only_cluster: bool | None = None,
        autosaver_enabled: bool | None = None,
        whitelist_slots: int | None = None,
        cluster_language: _ClusterLanguage | None = None,
        connection_timeout: int | None = None,
        internet_broadcasting_enabled: bool | None = None,
        idle_timeout: int | None = None,
        override_dns: str | UNSET | None = UNSET,
        max_players: int | None = None,
        pvp: bool | None = None,
        game_mode: str | None = None,
        pause_when_empty: bool | None = None,
        vote_enabled: bool | None = None,
    ) -> None:
        if settings is not None and not isinstance(settings, ClusterSettings):
            raise error(
                code="invalid",
                message=f"expected ClusterSettings, got {type(settings).__name__}",
                details={"field": "configuration"},
            )
        arguments = locals()
        values = {
            item.name: value
            for item in fields(self)
            if (value := arguments[item.name]) is not None
        }
        base = {} if settings is None else settings._values()
        values["settings"] = base | {
            item.name: value
            for item in fields(ClusterSettings)
            if (value := arguments[item.name]) is not item.default
        }
        self._load(_sdk.Configuration("ClusterConfig", values).dump(secrets=True))

    @classmethod
    def from_source(cls, source: str | PathLike[str]) -> Self:
        return cls.from_dir(source) if Path(source).is_dir() else cls.from_file(source)

    @classmethod
    def from_dir(
        cls,
        source: str | PathLike[str],
        *,
        world_kinds: dict[str, str] | None = None,
        level_kinds: dict[str, str] | None = None,
    ) -> Self:
        return cls._from_native(
            _sdk.Configuration.from_dir(
                source,
                world_kinds=world_kinds,
                level_kinds=level_kinds,
            )
        )

    @classmethod
    def from_files(cls, source: Mapping[str, bytes]) -> Self:
        return cls._from_native(_sdk.Configuration.from_files(dict(source)))

    def to_files(self) -> dict[str, bytes]:
        """Return trusted native files, including any credentials."""
        return self._native.to_files()

    def save(
        self, directory: str | PathLike[str], *, replace_permissions: bool = False
    ) -> list[Path]:
        """Apply to a stopped room while holding its directory lock."""
        return self._native.save(directory, replace_permissions=replace_permissions)


type ConfigSource = ClusterConfig | dst_server.saves.Save | str | PathLike[str]


async def _cluster(source: ConfigSource) -> ClusterConfig:
    if isinstance(source, ClusterConfig):
        return source
    if isinstance(source, dst_server.saves.Save):
        return await to_thread(source.config)
    return await to_thread(ClusterConfig.from_source, source)


@dataclass(kw_only=True, slots=True, repr=False)
class RoomPreset(_Config):
    settings: ClusterSettings | None = None
    shards: dict[str, ShardConfig] | None = None
    mods: ModOverrides | None = None
    _children = frozendict(
        settings=ClusterSettings._decode, shards=_shards, mods=ModOverrides._decode
    )

    @classmethod
    def compose(cls, parts: Sequence[RoomPreset]) -> Self:
        return cls._from_native(
            _sdk.Configuration.compose([part._native for part in parts])
        )

    def build(
        self,
        *,
        token: str | None = None,
        cluster_key: str | None = None,
        settings: ClusterSettings | None = None,
    ) -> ClusterConfig:
        return ClusterConfig._from_native(
            self._native.build(token=token, cluster_key=cluster_key, settings=settings)
        )


@dataclass(kw_only=True, slots=True, repr=False)
class DailyWindow(_Config):
    start: str
    end: str


@dataclass(kw_only=True, slots=True, repr=False)
class Policy(_Config):
    timezone: str | None = None
    schedule: list[DailyWindow] | None = None
    mod_auto_update: bool | None = None
    idle_regeneration: bool | None = None
    _children = frozendict(schedule=lambda data: [DailyWindow._decode(i) for i in data])


@dataclass(kw_only=True, slots=True, repr=False)
class PortMapping(_Config):
    host: int
    container: int


@dataclass(kw_only=True, slots=True, repr=False)
class DeploymentOptions(_Config):
    image: str | None = None
    environment: dict[str, str] | None = None
    volume_idmap: str | UNSET | None = UNSET
    userns: str | UNSET | None = UNSET
    start_on_boot: bool | None = None
    ports: list[PortMapping] | None = None
    _children = frozendict(ports=lambda data: [PortMapping._decode(i) for i in data])
