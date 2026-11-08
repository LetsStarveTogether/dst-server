"""DST asset extraction, lookup, rendering, and bidirectional conversion."""

import builtins
from collections.abc import Mapping
from dataclasses import dataclass
from typing import Any, Literal, overload
lazy from os import PathLike

from ._records import Record, decode, error
lazy from . import _native
lazy from ._native import AssetStore as _NativeAssetStore
lazy from ._native import PoCatalog as _NativePoCatalog

type SourceKind = Literal[
    "install_root", "data_dir", "bundles_dir", "scripts_dir", "zip_file"
]
type PixelFormat = Literal["dxt1", "dxt3", "dxt5", "rgba8", "rgb8"]
type BitmapFormat = Literal["png", "webp"]
type RenderFormat = Literal["png", "webp", "gif"]
type AudioFormat = Literal["wav", "opus"]
type AudioCodec = Literal["pcm16", "mpeg", "vorbis"]
type AlphaMode = Literal["unpremultiply", "premultiplied"]
type CatalogKind = Literal["character", "scrapbook", "skin", "loading_screen"]
type RenderVariant = Literal["auto", "portrait", "icon", "anim", "loading"]
type Frame = int | Literal["all"]
type Canvas = Literal["native", "auto"] | tuple[int, int]
type Facing = Literal[
    "right",
    "up",
    "left",
    "down",
    "up_right",
    "up_left",
    "down_right",
    "down_left",
    "any",
]
type Rgb = tuple[int, int, int]

__all__ = [
    "AlphaMode",
    "AnimClipInfo",
    "AnimInfo",
    "AssetCatalog",
    "AssetEntry",
    "AssetOrigin",
    "AssetStore",
    "Atlas",
    "AtlasElement",
    "AtlasMatch",
    "AudioCodec",
    "AudioExtractReport",
    "AudioFormat",
    "BitmapFormat",
    "BundleOrigin",
    "Canvas",
    "CatalogEntry",
    "CatalogKind",
    "ExtractReport",
    "ExtractedScripts",
    "Facing",
    "Frame",
    "FsbInfo",
    "Ingredient",
    "KtexHeader",
    "LoadingScreen",
    "LooseOrigin",
    "LootDrop",
    "LootPool",
    "LootTable",
    "MipmapInfo",
    "PackedAtlas",
    "PixelFormat",
    "PoCatalog",
    "PoEntry",
    "Recipe",
    "RenderFormat",
    "RenderVariant",
    "Rgb",
    "ScrapbookEntry",
    "Skin",
    "SourceKind",
    "StoreInfo",
    "SubsoundInfo",
    "SymbolOverride",
    "TechTree",
    "bitmap_to_ktex",
    "extract_fsb",
    "extract_scripts",
    "inspect_anim",
    "inspect_fsb",
    "inspect_ktex",
    "ktex_to_bitmap",
    "pack_atlas",
    "parse_atlas",
    "parse_characters",
    "parse_loading_screens",
    "parse_loot_tables",
    "parse_recipes",
    "parse_scrapbook",
    "parse_skins",
    "parse_tech_tree",
    "render_anim",
    "render_atlas_xml",
    "slice_atlas",
    "transcode_fsb",
]


@dataclass(frozen=True, slots=True)
class MipmapInfo(Record):
    width: int
    height: int
    pitch: int
    data_size: int


@dataclass(frozen=True, slots=True)
class SubsoundInfo(Record):
    index: int
    name: str | None
    sample_rate: int
    channels: int
    samples: int
    duration_ms: int
    data_offset: int
    data_size: int
    loop_range: tuple[int, int] | None = None
    vorbis_crc32: int | None = None


@dataclass(frozen=True, slots=True)
class FsbInfo(Record):
    version: int
    codec: AudioCodec
    subsounds: list[SubsoundInfo]


@dataclass(frozen=True, slots=True)
class AudioExtractReport(Record):
    output: str
    format: AudioFormat
    tracks_written: int
    total_bytes: int


@dataclass(frozen=True, slots=True)
class KtexHeader(Record):
    platform: int
    pixel_format: PixelFormat
    texture_type: int
    flags: int
    mipmaps: list[MipmapInfo]


@dataclass(frozen=True, slots=True)
class AtlasElement(Record):
    name: str
    u1: float
    u2: float
    v1: float
    v2: float
    variant: str | None = None


@dataclass(frozen=True, slots=True)
class Atlas(Record):
    texture: str
    elements: list[AtlasElement]


@dataclass(frozen=True, slots=True)
class AtlasMatch(Record):
    xml_path: str
    tex_path: str
    element: AtlasElement


@dataclass(frozen=True, slots=True)
class PackedAtlas:
    atlas: Atlas
    xml: str
    image_bytes: bytes
    width: int
    height: int


@dataclass(frozen=True, slots=True)
class SymbolOverride(Record):
    target_symbol: str
    source_build: str
    source_symbol: str
    alpha: float | None = None


@dataclass(frozen=True, slots=True)
class AnimClipInfo(Record):
    name: str
    bank: str | None
    bank_hash: int
    facing_mask: int
    fps: float
    frame_count: int


@dataclass(frozen=True, slots=True)
class AnimInfo(Record):
    build_name: str | None
    atlases: list[str]
    symbols: list[str]
    clips: list[AnimClipInfo]


@dataclass(frozen=True, slots=True)
class PoEntry(Record):
    line: int
    msgctxt: str
    msgid: str
    msgstr: str


@dataclass(frozen=True, slots=True)
class ScrapbookEntry(Record):
    key: str
    name: str
    prefab: str
    tex: str | None
    kind: str | None
    subcat: str | None
    build: str | None
    bank: str | None
    anim: str | None
    facing: int | None
    scale: float | None
    override_builds: list[str]
    hide_layers: list[str]
    hide_symbols: list[str]
    symbol_overrides: list[SymbolOverride]
    mult_colour: tuple[float, float, float, float] | None
    symbol_colours: list[tuple[str, tuple[float, float, float, float]]]
    deps: list[str]
    raw: dict[str, Any]


@dataclass(frozen=True, slots=True)
class Ingredient(Record):
    item: str
    amount: int | str


@dataclass(frozen=True, slots=True)
class Recipe(Record):
    key: str
    product: str
    num_to_give: int
    variable_yield: bool
    ingredients: list[Ingredient]
    tech: str
    builder_tag: str | None
    builder_skill: str | None
    no_builder_tag: str | None
    no_builder_skill: str | None
    station_tag: str | None
    manufactured: bool
    no_unlock: bool
    unlocks_from_skin: bool


@dataclass(frozen=True, slots=True)
class TechTree(Record):
    requirements: dict[str, dict[str, int]]
    stations: dict[str, dict[str, int]]

    def stations_for(self, tech: str) -> list[str]:
        """Match numeric levels only. Free recipes need no station."""
        required = self.requirements.get(tech)
        if required is None:
            required = self.requirements.get(tech.strip().upper())
        if required is None:
            raise error(code="not_found", message=f"asset not found: tech {tech}")
        return [
            station
            for station, levels in self.stations.items()
            if required and all(levels.get(k, 0) >= n for k, n in required.items())
        ]


@dataclass(frozen=True, slots=True)
class LootDrop(Record):
    item: str
    chance: float
    rolls: int


@dataclass(frozen=True, slots=True)
class LootPool(Record):
    function: str | None
    drops: list[LootDrop]
    fallback_items: list[str]
    random_weights: dict[str, float]
    random_rolls: int | None
    random_chance: float | None


@dataclass(frozen=True, slots=True)
class LootTable(Record):
    key: str
    source_path: str
    pools: list[LootPool]


@dataclass(frozen=True, slots=True)
class Skin(Record):
    key: str
    kind: str
    base_prefab: str | None
    rarity: str | None
    rarity_modifier: str | None
    release_group: int | None
    skin_tags: list[str]
    build: str
    states: dict[str, str]
    portrait_path: str | None
    symbol_overrides: list[str]
    is_default: bool = False
    linked_beard: str | None = None


@dataclass(frozen=True, slots=True)
class LoadingScreen(Record):
    key: str
    skin_tags: list[str]
    rarity: str | None
    release_group: int | None
    atlas_path: str
    tex_path: str


@dataclass(frozen=True, slots=True)
class StoreInfo(Record):
    kind: SourceKind
    root: str
    data_dir: str | None
    build_version: str | None
    bundle_count: int
    file_count: int
    loose_file_count: int
    bundle_file_count: int


@dataclass(frozen=True, slots=True)
class LooseOrigin(Record):
    kind: Literal["loose"]
    path: str


@dataclass(frozen=True, slots=True)
class BundleOrigin(Record):
    kind: Literal["bundle"]
    bundle: str
    entry: str


type AssetOrigin = LooseOrigin | BundleOrigin


@dataclass(frozen=True, slots=True)
class AssetEntry(Record):
    logical_path: str
    size: int
    compressed_size: int | None
    origin: AssetOrigin


@dataclass(frozen=True, slots=True)
class ExtractReport(Record):
    files_written: int
    total_bytes: int
    tex_converted: int
    sprites_sliced: int


@dataclass(frozen=True, slots=True)
class ExtractedScripts(Record):
    source: str
    output: str
    build_version: str | None
    source_digest: str
    file_count: int
    total_bytes: int
    stripped_sdk_files: int


@dataclass(frozen=True, slots=True)
class CatalogEntry(Record):
    key: str
    kind: CatalogKind
    category: str | None
    subcategory: str | None
    name_en: str | None
    name_zh: str | None
    portrait_path: str | None
    icon_tex: str | None
    loading_path: str | None
    build: str | None
    bank: str | None
    anim: str | None


@dataclass(frozen=True, slots=True)
class AssetCatalog(Record):
    build_version: str | None
    entries: list[CatalogEntry]


class PoCatalog:
    """In-memory indexed GNU gettext (.po / .pot) catalog backed by Rust."""

    __slots__ = ("_native",)

    def __init__(self, native: _NativePoCatalog) -> None:
        self._native = native

    @classmethod
    def parse(cls, source: str) -> PoCatalog:
        return cls(_native.PoCatalog.parse(source))

    def __len__(self) -> int:
        return len(self._native)

    def get(self, msgctxt: str) -> PoEntry | None:
        raw = self._native.get(msgctxt)
        return None if raw is None else PoEntry.from_dict(raw)

    def translate(self, msgctxt: str) -> str | None:
        return self._native.translate(msgctxt)

    def search(
        self, query: str = "", *, prefix: str | None = None, limit: int = 50
    ) -> list[PoEntry]:
        return decode(
            list[PoEntry], self._native.search(query, prefix=prefix, limit=limit)
        )


class AssetStore:  # ruff: ignore[too-many-public-methods]
    """Unified handle over a DST install root, data, bundles, scripts, or zip."""

    __slots__ = ("_native",)

    def __init__(self, native: _NativeAssetStore) -> None:
        self._native = native

    @classmethod
    async def open(cls, source: str | PathLike[str]) -> AssetStore:
        return cls(await _native.AssetStore.open(source))

    @property
    def info(self) -> StoreInfo:
        return StoreInfo.from_dict(self._native.info)

    @property
    def build_version(self) -> str | None:
        return self._native.build_version

    def is_stale(self) -> bool:
        return self._native.is_stale()

    def __contains__(self, path: str) -> bool:
        return self._native.contains(path)

    def entry(self, path: str) -> AssetEntry | None:
        raw = self._native.entry(path)
        return None if raw is None else AssetEntry.from_dict(raw)

    def list(
        self,
        *,
        prefix: str | None = None,
        glob: str | None = None,
        extension: str | None = None,
        limit: int | None = None,
    ) -> builtins.list[AssetEntry]:
        raw = self._native.list(
            prefix=prefix, glob=glob, extension=extension, limit=limit
        )
        return decode(builtins.list[AssetEntry], raw)

    async def read(self, path: str) -> bytes:
        return await self._native.read(path)

    async def read_text(self, path: str) -> str:
        return await self._native.read_text(path)

    async def extract(
        self,
        destination: str | PathLike[str],
        *,
        prefix: str | None = None,
        glob: str | None = None,
        extension: str | None = None,
        limit: int | None = None,
        overwrite: bool = False,
        convert_tex: bool = False,
        slice_atlases: bool = False,
        format: BitmapFormat = "png",
    ) -> ExtractReport:
        return ExtractReport.from_dict(
            await self._native.extract(
                destination,
                prefix=prefix,
                glob=glob,
                extension=extension,
                limit=limit,
                overwrite=overwrite,
                convert_tex=convert_tex,
                slice_atlases=slice_atlases,
                format=format,
            )
        )

    async def find_atlas_element(self, element: str) -> AtlasMatch | None:
        raw = await self._native.find_atlas_element(element)
        return None if raw is None else AtlasMatch.from_dict(raw)

    async def read_po(self, locale: str = "chinese_s") -> PoCatalog:
        return PoCatalog(await self._native.read_po(locale))

    async def read_scrapbook(self) -> dict[str, ScrapbookEntry]:
        return decode(dict[str, ScrapbookEntry], await self._native.read_scrapbook())

    async def read_characters(self) -> builtins.list[str]:
        return await self._native.read_characters()

    async def read_loading_screens(self) -> dict[str, LoadingScreen]:
        return decode(
            dict[str, LoadingScreen], await self._native.read_loading_screens()
        )

    async def read_recipes(self) -> dict[str, Recipe]:
        return decode(dict[str, Recipe], await self._native.read_recipes())

    async def read_tech_tree(self) -> TechTree:
        return TechTree.from_dict(await self._native.read_tech_tree())

    async def read_loot_tables(self) -> dict[str, LootTable]:
        return decode(dict[str, LootTable], await self._native.read_loot_tables())

    async def read_skins(self) -> dict[str, Skin]:
        return decode(dict[str, Skin], await self._native.read_skins())

    async def catalog(self) -> AssetCatalog:
        return AssetCatalog.from_dict(await self._native.catalog())

    async def search(
        self,
        query: str,
        *,
        kind: CatalogKind | None = None,
        limit: int = 20,
    ) -> builtins.list[CatalogEntry]:
        raw = await self._native.search(query, kind=kind, limit=limit)
        return decode(builtins.list[CatalogEntry], raw)

    async def render(
        self,
        key: str,
        *,
        variant: RenderVariant = "auto",
        state: str | None = None,
        clip: str | None = None,
        frame: Frame = 0,
        canvas: Canvas = "native",
        format: RenderFormat = "png",
        backdrop: Rgb | None = None,
    ) -> bytes:
        return await self._native.render(
            key,
            variant=variant,
            state=state,
            clip=clip,
            frame=frame,
            canvas=canvas,
            format=format,
            backdrop=backdrop,
        )

    async def inspect_audio(self, bank: str) -> FsbInfo:
        return FsbInfo.from_dict(await self._native.inspect_audio(bank))

    async def transcode_audio(
        self,
        bank: str,
        subsound: int | str,
        *,
        format: AudioFormat = "wav",
        bitrate: int | None = None,
    ) -> bytes:
        return await self._native.transcode_audio(
            bank, subsound, format=format, bitrate=bitrate
        )

    async def extract_audio(
        self,
        bank: str,
        destination: str | PathLike[str],
        *,
        format: AudioFormat = "wav",
        bitrate: int | None = None,
        overwrite: bool = False,
    ) -> AudioExtractReport:
        return AudioExtractReport.from_dict(
            await self._native.extract_audio(
                bank,
                destination,
                format=format,
                bitrate=bitrate,
                overwrite=overwrite,
            )
        )


def inspect_ktex(data: bytes | bytearray) -> KtexHeader:
    return KtexHeader.from_dict(_native.inspect_ktex(data))


async def ktex_to_bitmap(
    data: bytes,
    *,
    format: BitmapFormat = "png",
    mipmap: int = 0,
    alpha: AlphaMode = "unpremultiply",
    backdrop: Rgb | None = None,
    flip_y: bool = True,
) -> bytes:
    return await _native.ktex_to_bitmap(
        data,
        format=format,
        mipmap=mipmap,
        alpha=alpha,
        backdrop=backdrop,
        flip_y=flip_y,
    )


async def bitmap_to_ktex(
    data: bytes,
    *,
    format: PixelFormat = "dxt5",
    generate_mipmaps: bool = True,
    premultiply_alpha: bool = True,
    flip_y: bool = True,
) -> bytes:
    return await _native.bitmap_to_ktex(
        data,
        format=format,
        generate_mipmaps=generate_mipmaps,
        premultiply_alpha=premultiply_alpha,
        flip_y=flip_y,
    )


def parse_atlas(xml: str) -> Atlas:
    return Atlas.from_dict(_native.parse_atlas(xml))


def render_atlas_xml(atlas: Atlas | Mapping[str, Any]) -> str:
    payload = atlas.to_dict() if isinstance(atlas, Atlas) else atlas
    return _native.render_atlas_xml(payload)


@overload
async def slice_atlas(
    xml: str,
    tex_bytes: bytes,
    *,
    element: str,
    format: BitmapFormat = "png",
    mipmap: int = 0,
    alpha: AlphaMode = "unpremultiply",
    backdrop: Rgb | None = None,
    flip_y: bool = True,
) -> bytes: ...


@overload
async def slice_atlas(
    xml: str,
    tex_bytes: bytes,
    *,
    element: None = None,
    format: BitmapFormat = "png",
    mipmap: int = 0,
    alpha: AlphaMode = "unpremultiply",
    backdrop: Rgb | None = None,
    flip_y: bool = True,
) -> dict[str, bytes]: ...


async def slice_atlas(
    xml: str,
    tex_bytes: bytes,
    *,
    element: str | None = None,
    format: BitmapFormat = "png",
    mipmap: int = 0,
    alpha: AlphaMode = "unpremultiply",
    backdrop: Rgb | None = None,
    flip_y: bool = True,
) -> bytes | dict[str, bytes]:
    return await _native.slice_atlas(
        xml,
        tex_bytes,
        element=element,
        format=format,
        mipmap=mipmap,
        alpha=alpha,
        backdrop=backdrop,
        flip_y=flip_y,
    )


async def pack_atlas(
    inputs: Mapping[str, bytes],
    texture_name: str,
    *,
    max_size: int = 4096,
    padding: int = 4,
    half_texel_inset: bool = True,
    format: PixelFormat = "dxt5",
    generate_mipmaps: bool = True,
    premultiply_alpha: bool = True,
    flip_y: bool = True,
) -> PackedAtlas:
    """Choose .tex, .png or .webp via texture_name. Only .tex uses format."""
    xml, image_bytes, meta = await _native.pack_atlas(
        inputs,
        texture_name,
        max_size=max_size,
        padding=padding,
        half_texel_inset=half_texel_inset,
        format=format,
        generate_mipmaps=generate_mipmaps,
        premultiply_alpha=premultiply_alpha,
        flip_y=flip_y,
    )
    return PackedAtlas(
        atlas=Atlas.from_dict(meta["atlas"]),
        xml=xml,
        image_bytes=image_bytes,
        width=meta["width"],
        height=meta["height"],
    )


async def inspect_anim(build_zip: bytes, *, anim_zip: bytes | None = None) -> AnimInfo:
    return AnimInfo.from_dict(await _native.inspect_anim(build_zip, anim_zip=anim_zip))


async def render_anim(
    build_zip: bytes,
    *,
    anim_zip: bytes | None = None,
    textures: bytes | None = None,
    clip: str | None = None,
    bank: str | None = None,
    frame: Frame = 0,
    facing: Facing = "down",
    scale: float = 1.0,
    padding: int = 16,
    canvas: Canvas = "native",
    format: RenderFormat = "png",
    backdrop: Rgb | None = None,
    hide_layers: list[str] | tuple[str, ...] | None = None,
    hide_symbols: list[str] | tuple[str, ...] | None = None,
) -> bytes:
    return await _native.render_anim(
        build_zip,
        anim_zip=anim_zip,
        textures=textures,
        clip=clip,
        bank=bank,
        frame=frame,
        facing=facing,
        scale=scale,
        padding=padding,
        canvas=canvas,
        format=format,
        backdrop=backdrop,
        hide_layers=hide_layers,
        hide_symbols=hide_symbols,
    )


def parse_recipes(source: str) -> dict[str, Recipe]:
    return decode(dict[str, Recipe], _native.parse_recipes(source))


def parse_tech_tree(constants: str, tuning: str) -> TechTree:
    return TechTree.from_dict(_native.parse_tech_tree(constants, tuning))


def parse_loot_tables(source: str, *, source_path: str) -> dict[str, LootTable]:
    return decode(dict[str, LootTable], _native.parse_loot_tables(source_path, source))


def parse_skins(prefabs: str, clothing: str = "") -> dict[str, Skin]:
    return decode(dict[str, Skin], _native.parse_skins(prefabs, clothing))


def parse_scrapbook(source: str) -> dict[str, ScrapbookEntry]:
    return decode(dict[str, ScrapbookEntry], _native.parse_scrapbook(source))


def parse_characters(source: str) -> list[str]:
    return _native.parse_characters(source)


def parse_loading_screens(source: str) -> dict[str, LoadingScreen]:
    return decode(dict[str, LoadingScreen], _native.parse_loading_screens(source))


async def extract_scripts(
    source: str | PathLike[str],
    output: str | PathLike[str],
    *,
    overwrite: bool = False,
    strip_sdk_bundle: bool = True,
    include_non_lua: bool = True,
) -> ExtractedScripts:
    return ExtractedScripts.from_dict(
        await _native.extract_scripts(
            source,
            output,
            overwrite=overwrite,
            strip_sdk_bundle=strip_sdk_bundle,
            include_non_lua=include_non_lua,
        )
    )


def inspect_fsb(data: bytes | bytearray) -> FsbInfo:
    return FsbInfo.from_dict(_native.inspect_fsb(data))


async def transcode_fsb(
    data: bytes,
    subsound: int | str,
    *,
    format: AudioFormat = "wav",
    bitrate: int | None = None,
) -> bytes:
    return await _native.transcode_fsb(data, subsound, format=format, bitrate=bitrate)


async def extract_fsb(
    source: bytes | str | PathLike[str],
    destination: str | PathLike[str],
    *,
    format: AudioFormat = "wav",
    bitrate: int | None = None,
    overwrite: bool = False,
) -> AudioExtractReport:
    return AudioExtractReport.from_dict(
        await _native.extract_fsb(
            source,
            destination,
            format=format,
            bitrate=bitrate,
            overwrite=overwrite,
        )
    )
