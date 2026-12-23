"""Verify Python SDK and CLI parity for dst_server.assets."""

import asyncio
import io
import json
import os
import struct
import sys
import tempfile
import zipfile
from functools import partial
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _check_helpers import assert_raises, cli_json, run_cli
from consumer import pcm_fsb, solid_png
from dst_server import DstError, assets
from dst_server.tools import build_bundle, verify_bundle


def _smallhash(name: str) -> int:
    h = 0
    for byte in name.lower().encode():
        h = (h * 0x1003F + byte) & 0xFFFFFFFF
    return h


def _encode_dyn(data: bytes) -> bytes:
    out = bytearray(data)
    full = max(0, len(data) - 1) // 8 * 8
    for off in range(0, full, 8):
        p0, p1, p2, p3, p4, p5, p6, p7 = data[off : off + 8]
        out[off : off + 8] = bytes((
            p6 ^ 0x93,
            p7 ^ 0x94,
            p5 ^ 0x92,
            p1 ^ 0x8E,
            p4 ^ 0x91,
            p0 ^ 0x8D,
            p2 ^ 0x8F,
            p3 ^ 0x90,
        ))
    return bytes(out)


def _pstr(text: str) -> bytes:
    raw = text.encode()
    return struct.pack("<I", len(raw)) + raw


async def _make_synthetic_anim(bank: str) -> tuple[bytes, bytes, bytes]:
    tex = await assets.bitmap_to_ktex(
        solid_png(8, 8, (40, 200, 120, 255)),
        format="rgba8",
        generate_mipmaps=False,
    )
    quad = [
        (0.0, 0.0, 0.0, 0.0, 0.0, 0.0),
        (16.0, 0.0, 0.0, 1.0, 0.0, 0.0),
        (16.0, 16.0, 0.0, 1.0, 1.0, 0.0),
        (0.0, 0.0, 0.0, 0.0, 0.0, 0.0),
        (16.0, 16.0, 0.0, 1.0, 1.0, 0.0),
        (0.0, 16.0, 0.0, 0.0, 1.0, 0.0),
    ]
    build = (
        b"BILD"
        + struct.pack("<iII", 6, 1, 1)
        + _pstr("ghost_build")
        + struct.pack("<I", 1)
        + _pstr("atlas-0.tex")
        + struct.pack("<IIII4fII", _smallhash("body"), 1, 0, 1, 0, 0, 16, 16, 0, 6)
        + struct.pack("<I", 6)
        + b"".join(struct.pack("<6f", *v) for v in quad)
        + struct.pack("<II", 1, _smallhash("body"))
        + _pstr("body")
    )
    anim = (
        b"ANIM"
        + struct.pack("<iIIII", 4, 1, 1, 0, 1)
        + _pstr("idle")
        + struct.pack("<BIfI", 1 << 3, _smallhash(bank), 30.0, 1)
        + struct.pack("<4fII", 0.0, 0.0, 16.0, 16.0, 0, 1)
        + struct.pack(
            "<III7f", _smallhash("body"), 0, _smallhash("torso"), 1, 0, 0, 1, 0, 0, 0
        )
        + struct.pack("<II", 1, _smallhash(bank))
        + _pstr(bank)
    )
    return build, anim, tex


async def _build_synthetic_install(root: Path) -> str:
    bundles = root / "data" / "databundles"
    bundles.mkdir(parents=True)
    (root / "version.txt").write_text("768513\n", encoding="utf-8")

    portrait = await assets.pack_atlas(
        {"wendy.tex": solid_png(16, 16, (180, 40, 200, 255))},
        "wendy.tex",
        format="rgba8",
        generate_mipmaps=False,
    )
    icons = await assets.pack_atlas(
        {
            "abigail.tex": solid_png(16, 16, (80, 220, 255, 255)),
            "fencegate_rose_item.tex": solid_png(8, 8, (120, 90, 0, 255)),
        },
        "tex/inventoryimages1.tex",
        format="rgba8",
        generate_mipmaps=False,
    )

    scrapbook_lua = (
        'return { abigail = { name="abigail", tex="abigail.tex", '
        'type="creature", prefab="abigail", alpha=0.5 } }\n'
    )
    source = root / "original.zip"
    with zipfile.ZipFile(source, "w") as zf:
        zf.mkdir("scripts/screens/")
        for name, source_code in {
            "main.lua": 'require("globalvariableoverrides")\n',
            "globalvariableoverrides.lua": "-- Intentionally blank\n",
            "worldgen_main.lua": "function SetWorldGenSeed(seed) return seed end\n",
            "screens/worldgenscreen.lua": "param = json.encode(world_gen_data)\n",
        }.items():
            zf.writestr(f"scripts/{name}", source_code)
        zf.writestr(
            "scripts/constants.lua",
            'DST_CHARACTERLIST = { "wendy" }\nTECH = { SCIENCE_ONE = { SCIENCE = 1 } }',
        )
        zf.writestr(
            "scripts/tuning.lua",
            "PROTOTYPER_TREES = { LAB = TechTree.Create({ SCIENCE = 2 }) }",
        )
        zf.writestr(
            "scripts/recipes.lua",
            'Recipe2("bundle", { Ingredient("cutgrass", 3) }, TECH.SCIENCE_ONE, '
            '{ product="rope", numtogive=2, builder_skill="fast", manufactured=true })',
        )
        zf.writestr(
            "scripts/prefabs/slurtle.lua",
            """
            SetSharedLootTable("snurtle", {
                {"slurtleslime", 1}, {"slurtleslime", 1}, {"armorsnurtleshell", .75}
            })
            local function makesnurtle(inst)
                inst.components.lootdropper:SetChanceLootTable("snurtle")
                inst.components.lootdropper:AddIfNotChanceLoot("slurtle_shellpieces")
            end
            """,
        )
        zf.writestr(
            "scripts/prefabs/skinprefabs.lua",
            'CreatePrefabSkin("wendy_test", { base_prefab = "wendy", type = "base", '
            'share_bigportrait_name = "wendy", '
            'skins = { normal_skin = "other", ghost_skin = "ghost_wendy_build" } })\n'
            'CreatePrefabSkin("fence_gate_rose", { type="item", '
            'base_prefab="fence_gate" })\n'
            'CreatePrefabSkin("fencegate_rose_item", { type="item", '
            'base_prefab="fence_gate_item", build_name_override="fence_gate_rose" })',
        )
        zf.writestr("scripts/screens/redux/scrapbookdata.lua", scrapbook_lua)
        zf.writestr("scripts/misc_items.lua", "MISC_ITEMS = {}\n")
        zf.writestr(
            "scripts/languages/chinese_s.po",
            'msgctxt "STRINGS.CHARACTER_NAMES.wendy"\nmsgid "Wendy"\nmsgstr "温蒂"\n\n'
            'msgctxt "STRINGS.NAMES.ABIGAIL"\nmsgid "Abigail"\nmsgstr "阿比盖尔"\n',
        )

    managed = bundles / "scripts.zip"
    build_bundle(source, managed)
    avatars = await assets.pack_atlas(
        {"avatar_wendy.png": solid_png(8, 8, (220, 22, 90, 255))},
        "avatars.png",
    )
    with zipfile.ZipFile(bundles / "images.zip", "w") as zf:
        zf.writestr("images/bg_loading_loading_catcoon.xml", avatars.xml)
        zf.writestr("images/avatars.xml", avatars.xml)
        zf.writestr("images/avatars.png", avatars.image_bytes)
        zf.writestr("images/inventoryimages1.xml", icons.xml)
        zf.writestr("images/tex/inventoryimages1.tex", icons.image_bytes)

    with zipfile.ZipFile(bundles / "bigportraits.zip", "w") as zf:
        zf.writestr("bigportraits/wendy.xml", portrait.xml)
        zf.writestr("bigportraits/wendy.tex", portrait.image_bytes)

    build, anim, tex = await _make_synthetic_anim("ghost")
    anim_dir = root / "data" / "anim"
    (anim_dir / "dynamic").mkdir(parents=True)
    with zipfile.ZipFile(root / "ghost.zip", "w") as zf:
        zf.writestr("build.bin", build)
        zf.writestr("anim.bin", anim)
        zf.writestr("atlas-0.tex", tex)
    with zipfile.ZipFile(anim_dir / "player_ghost_withhat.zip", "w") as zf:
        zf.writestr("anim.bin", anim)
    metadata = io.BytesIO()
    with zipfile.ZipFile(metadata, "w") as zf:
        zf.writestr("build.bin", build)
    with zipfile.ZipFile(bundles / "anim_dynamic.zip", "w") as zf:
        zf.writestr("anim/dynamic/ghost_wendy_build.zip", metadata.getvalue())
    dyn_buf = io.BytesIO()
    with zipfile.ZipFile(dyn_buf, "w", zipfile.ZIP_DEFLATED) as zf:
        zf.writestr("atlas-0.tex", tex)
    obfuscated_dyn = _encode_dyn(dyn_buf.getvalue())
    for path, content in (
        (anim_dir / "dynamic/ghost_wendy_build.dyn", obfuscated_dyn),
        (root / "ghost_meta.zip", metadata.getvalue()),
        (root / "ghost_meta.dyn", obfuscated_dyn),
    ):
        path.write_bytes(content)
    return verify_bundle(managed, source=source).source_digest


async def _check_game_data(store: assets.AssetStore, wendy_png: bytes) -> None:
    recipe = (await store.read_recipes())["bundle"]
    assert (recipe.product, recipe.num_to_give, recipe.builder_skill) == (
        "rope",
        2,
        "fast",
    )
    assert recipe.manufactured
    assert recipe.ingredients == [assets.Ingredient("cutgrass", 3)]
    tech = await store.read_tech_tree()
    assert tech.stations_for(recipe.tech) == ["LAB"]
    assert tech.stations_for("science_one") == ["LAB"]
    with assert_raises(DstError) as missing:
        tech.stations_for("UNKNOWN")
    assert missing.value.code == "not_found"
    assert missing.value.submitted is None
    with assert_raises(DstError) as bad_state:
        await store.render("wendy_test", variant="portrait", state="ghost_skin")
    assert bad_state.value.code == "invalid"
    loot = (await store.read_loot_tables())["snurtle"]
    assert loot.pools[0].drops == [
        assets.LootDrop("slurtleslime", 1, 2),
        assets.LootDrop("armorsnurtleshell", 0.75, 1),
    ]
    assert loot.pools[1].fallback_items == ["slurtle_shellpieces"]
    assert loot.pools[1].drops == []
    skin = (await store.read_skins())["wendy_test"]
    assert skin.states["ghost_skin"] == "ghost_wendy_build"
    assert skin.portrait_path == "bigportraits/wendy.xml"
    assert (await store.search("wendy", kind="skin"))[0].key == skin.key
    assert await store.render(skin.key) == wendy_png
    fence = (await store.search("fence_gate_rose", kind="skin"))[0]
    assert fence.icon_tex == "fencegate_rose_item.tex"
    assert await store.render(fence.key, variant="icon") == await store.render(
        "fencegate_rose_item", variant="icon"
    )
    with assert_raises(DstError) as unknown:
        await store.render(skin.key, state="young_skin")
    assert unknown.value.code == "not_found"
    found = await store.find_atlas_element("abigail")
    assert found is not None
    assert found.xml_path == "images/inventoryimages1.xml"
    assert found.tex_path == "images/tex/inventoryimages1.tex"


def _reject(cli: str, *args: str | Path) -> dict[str, str]:
    response = run_cli([cli, "--json", "assets", *map(str, args)])
    assert response.returncode == 1
    return json.loads(response.stderr)["error"]


async def _check_anim(
    cli: str, store: assets.AssetStore, install: Path, base: Path
) -> None:
    def render(name: str, *args: str | Path) -> bytes:
        output = base / name
        cli_json(cli, "assets", *args, "--output", output)
        return output.read_bytes()

    ghost = install / "ghost.zip"
    ghost_zip = ghost.read_bytes()
    anim_info = await assets.inspect_anim(ghost_zip)
    assert anim_info.build_name == "ghost_build"
    assert anim_info.clips[0].bank == "ghost"
    assert cli_json(cli, "assets", "anim", "inspect", ghost) == anim_info.to_dict()
    anim_png = await assets.render_anim(ghost_zip, clip="idle", bank="ghost")
    assert anim_png.startswith(b"\x89PNG\r\n\x1a\n")
    assert b"acTL" not in anim_png
    assert await store.render("wendy_test", state="ghost_skin") == anim_png
    skin = ("render", install, "wendy_test", "--state", "ghost_skin")
    assert render("skin.png", *skin) == anim_png
    anim = ("anim", "render")
    meta = install / "ghost_meta.zip"
    standalone = base / "standalone.zip"
    standalone.write_bytes(meta.read_bytes())
    clips = ("--anim-zip", install / "data/anim/player_ghost_withhat.zip")
    for name, args in (
        ("embedded", (ghost,)),
        ("sibling", (meta, *clips)),
        ("external", (standalone, *clips, "--textures", install / "ghost_meta.dyn")),
    ):
        assert render(f"{name}.png", *anim, *args) == anim_png

    metadata = await store.read("anim/dynamic/ghost_wendy_build.zip")
    dyn_pack = await store.read("anim/dynamic/ghost_wendy_build.dyn")
    actions = await store.read("anim/player_ghost_withhat.zip")
    assert await assets.inspect_anim(metadata, anim_zip=actions) == anim_info
    assert (await assets.inspect_anim(actions)).clips == anim_info.clips
    assert (
        await assets.render_anim(
            metadata, anim_zip=actions, textures=dyn_pack, clip="idle", bank="ghost"
        )
        == anim_png
    )
    apng = await assets.render_anim(ghost_zip, frame="all", canvas="auto")
    assert b"acTL" in apng
    assert struct.unpack(">II", apng[16:24]) == (512, 512)
    assert render("animation.apng", *anim, ghost, "--canvas", "auto") == apng
    for fmt, marker in (("webp", b"ANMF"), ("gif", b"NETSCAPE2.0")):
        image = await store.render(
            "wendy_test",
            state="ghost_skin",
            clip="idle",
            frame="all",
            canvas=(64, 72),
            format=fmt,
        )
        assert marker in image
        assert (
            render(
                f"skin.{fmt}",
                *skin,
                "--frame",
                "all",
                "--clip",
                "idle",
                "--canvas",
                "64x72",
            )
            == image
        )
    gif = render("animation.gif", *anim, ghost)
    assert gif.startswith(b"GIF89a")
    assert gif == await assets.render_anim(ghost_zip, frame="all", format="gif")
    _reject(cli, *anim, ghost, "--frame", "0", "--output", base / "still.gif")
    with assert_raises(DstError):
        await store.render("wendy_test", state="ghost_skin", format="gif")
    with assert_raises(DstError):
        await store.render("wendy", variant="portrait", frame="all")
    with assert_raises(DstError):
        await assets.bitmap_to_ktex(apng)
    with assert_raises(DstError):
        await assets.render_anim(ghost_zip, canvas=(0, 128))
    assert await assets.render_anim(
        ghost_zip, hide_layers=["snow"]
    ) == await assets.render_anim(ghost_zip, hide_layers=("snow",))
    with assert_raises(TypeError):
        await assets.render_anim(ghost_zip, hide_layers="snow")  # ty: ignore[invalid-argument-type]


async def _check_python_sdk(cli: str, install: Path, base: Path) -> tuple[bytes, str]:
    store = await assets.AssetStore.open(install)
    assert store.info.kind == "install_root"
    assert store.build_version == "768513"
    assert not store.is_stale()
    assert "scripts/main.lua" in store
    assert store.list(limit=0) == []
    assert (
        await store.extract(base / "py-extracted", prefix="images/", limit=1)
    ).files_written == 1
    entry = store.entry("scripts/main.lua")
    assert isinstance(entry, assets.AssetEntry)
    assert isinstance(entry.origin, assets.BundleOrigin)

    hits = await store.search("温蒂", kind="character")
    assert len(hits) == 1
    assert hits[0].key == "wendy"
    assert hits[0].name_en == "Wendy"
    assert hits[0].icon_tex == "avatar_wendy.tex"
    assert hits[0].anim == "idle_loop"
    avatar_png = await store.render("wendy", variant="icon")
    assert struct.unpack(">II", avatar_png[16:24]) == (8, 8)
    images = await assets.AssetStore.open(install / "data/databundles/images.zip")
    assert await images.render("wendy") == avatar_png
    assert await images.render("loading_catcoon") == avatar_png
    with assert_raises(DstError) as wrong_atlas:
        await images.render("avatars")
    assert wrong_atlas.value.code == "not_found"
    with assert_raises(DstError):
        await store.render("abigail", frame=1)

    wendy_png = await store.render("wendy", variant="portrait")
    assert wendy_png.startswith(b"\x89PNG\r\n\x1a\n")
    await _check_game_data(store, wendy_png)
    abigail_png = await store.render("abigail", variant="icon")
    assert abigail_png.startswith(b"\x89PNG\r\n\x1a\n")

    po = await store.read_po("zh")
    assert po.translate("STRINGS.NAMES.ABIGAIL") == "阿比盖尔"
    assert po.search("阿比盖尔", prefix="STRINGS.NAMES.")[0].line == 5

    with assert_raises(DstError) as raised:
        await store.read("no/such/file.tex")
    assert raised.value.code == "not_found"

    # Strict validation rejects bools with DstError(code="invalid").
    with assert_raises(DstError) as bad_bg:
        await store.render("wendy", backdrop=(True, False, True))
    assert bad_bg.value.code == "invalid"

    ktex = await assets.bitmap_to_ktex(
        wendy_png, format="rgba8", generate_mipmaps=False
    )
    assert assets.inspect_ktex(bytearray(ktex)).pixel_format == "rgba8"
    await _check_anim(cli, store, install, base)

    py_scripts = base / "py-scripts"
    extracted = await assets.extract_scripts(install, py_scripts)
    assert extracted.build_version == "768513"
    assert extracted.stripped_sdk_files > 0
    assert not (py_scripts / "scripts/dst_server.lua").exists()
    assert (py_scripts / "scripts/globalvariableoverrides.lua").read_text(
        encoding="utf-8"
    ) == "-- Intentionally blank\n"
    return wendy_png, extracted.source_digest


async def _check_loose_override(install: Path) -> None:
    override = install / "data/scripts/screens/redux/ScrapbookData.lua"
    override.parent.mkdir(parents=True)
    os.utime(override.parent, (1, 1))
    store = await assets.AssetStore.open(install)
    assert "abigail" in await store.read_scrapbook()
    assert not store.is_stale()
    override.write_text("return {}", encoding="utf-8")
    assert store.is_stale()
    reopened = await assets.AssetStore.open(install)
    assert await reopened.read_scrapbook() == {}


async def _check_audio(cli: str, install: Path, base: Path) -> None:
    audio = partial(cli_json, cli, "assets", "audio")
    data = pcm_fsb()
    bank = install / "data/sound/ping.fsb"
    bank.parent.mkdir()
    bank.write_bytes(data)
    store = await assets.AssetStore.open(install)
    info = assets.inspect_fsb(data)
    assert await store.inspect_audio("ping") == info
    assert audio("inspect", bank) == info.to_dict()
    assert audio("inspect", install, "--bank", "ping") == info.to_dict()

    for fmt, option, track, bitrate, source in (
        ("wav", "--index", 0, None, bank),
        ("opus", "--name", "sfx_ping", 64_000, data),
    ):
        flags = ("--bitrate", str(bitrate)) if bitrate else ()
        output = base / f"ping.{fmt}"
        audio("extract", bank, option, str(track), "--output", output, *flags)
        encoded = await assets.transcode_fsb(data, track, format=fmt, bitrate=bitrate)
        assert output.read_bytes() == encoded
        assert (
            await store.transcode_audio("ping", track, format=fmt, bitrate=bitrate)
            == encoded
        )

        py_dir, cli_dir = base / f"py-{fmt}", base / f"cli-{fmt}"
        report = await assets.extract_fsb(source, py_dir, format=fmt, bitrate=bitrate)
        assert report.tracks_written == 1
        assert audio(
            "extract", bank, "--format", fmt, "--output", cli_dir, *flags
        ) == report.to_dict() | {"output": str(cli_dir)}
        for directory in (py_dir, cli_dir):
            assert (directory / f"sfx_ping.{fmt}").read_bytes() == encoded

    with assert_raises(DstError) as bad:
        await assets.transcode_fsb(data, 0, format="wav", bitrate=64_000)
    assert bad.value.code == "invalid"

    # Two silent Vorbis packets produce half a block after overlap.
    for rate_index, channels, crc, mode, frames in (
        (1, 1, 0x39E4F39A, 0, 128),  # 8 kHz, short blocks only
        (8, 1, 0xC55EFA16, 1, 1024),  # 44.1 kHz, long blocks
        (8, 2, 0x6D1CDF90, 1, 1024),  # stereo, distinct short and long residue ends
    ):
        header = struct.pack("<4s6I32x", b"FSB5", 1, 1, 16, 0, 6, 15)
        flags = ((channels - 1) << 5) | (rate_index << 1) | 1
        track = struct.pack("<QII", flags, (11 << 25) | 8, crc)
        packets = bytes((1, 0, mode << 1)) * 2
        wav = await assets.transcode_fsb(header + track + packets, 0, format="wav")
        assert wav[44:] == bytes(frames * channels * 2)


def _check_cli(
    cli: str, install: Path, base: Path, wendy_png: bytes, digest: str
) -> None:
    asset = partial(cli_json, cli, "assets")
    reject = partial(_reject, cli)
    info = asset("info", install)
    assert isinstance(info, dict)
    assert info["kind"] == "install_root"
    for command in ("recipes", "tech-tree", "loot", "skins"):
        assert reject(command, install, "UNKNOWN")["code"] == "not_found"

    recipe = asset("recipes", install, "BUNDLE")
    assert isinstance(recipe, dict)
    assert recipe["product"] == "rope"
    assert asset("tech-tree", install, "science_one") == ["LAB"]
    loot = asset("loot", install, "SNURTLE")
    assert isinstance(loot, dict)
    assert loot["pools"][0]["drops"][0]["rolls"] == 2
    assert loot["pools"][1]["fallback_items"] == ["slurtle_shellpieces"]
    skin = asset("skins", install, "WENDY_TEST")
    assert isinstance(skin, dict)
    assert skin["states"]["ghost_skin"] == "ghost_wendy_build"
    catalog = asset("catalog", install, "--kind", "loading_screen")
    assert isinstance(catalog, dict)
    assert catalog["entries"] == []
    hits = asset("search", install, "阿比盖尔")
    assert isinstance(hits, list)
    assert hits[0]["key"] == "abigail"
    entry = asset("strings", install, "--key", "STRINGS.NAMES.ABIGAIL")
    assert isinstance(entry, dict)
    assert entry["msgstr"] == "阿比盖尔"
    missing = reject("strings", install, "--key", "STRINGS.NAMES.NO_SUCH_KEY")
    assert missing["code"] == "not_found"

    # A six-byte non-ASCII color must fail cleanly without truncating an existing file.
    for name, flags in (
        ("wendy_test", ("--variant", "portrait", "--state", "ghost_skin")),
        ("wendy", ("--backdrop", "#温蒂")),
    ):
        result = reject("render", install, name, "--output", base / "bad.png", *flags)
        assert result["code"] == "invalid"
    wrong = base / "keep.svg"
    wrong.write_bytes(b"existing")
    error = reject("render", install, "wendy", "--output", wrong, "--overwrite")
    assert all(ext in error["message"] for ext in (".png", ".apng", ".gif"))
    assert wrong.read_bytes() == b"existing"
    rendered_path = base / "wendy.PNG"
    asset("render", install, "wendy", "--output", rendered_path)
    assert rendered_path.read_bytes() == wendy_png

    cli_ext = cli_json(
        cli, "scripts", "extract", install, "--output", base / "cli-scripts"
    )
    assert isinstance(cli_ext, dict)
    assert cli_ext["source_digest"] == digest

    _check_cli_codecs(cli, base, rendered_path)
    _check_atlas_extract(cli, install, base)


def _check_cli_codecs(cli: str, base: Path, sample_png: Path) -> None:
    asset = partial(cli_json, cli, "assets")
    tex = partial(asset, "tex")
    tex_out, png_out = base / "test.tex", base / "test.png"
    tex("encode", sample_png, "--output", tex_out, "--format", "dxt5")
    tex_info = tex("info", tex_out)
    assert isinstance(tex_info, dict)
    assert tex_info["pixel_format"] == "dxt5"
    tex("decode", tex_out, "--output", png_out)
    assert png_out.read_bytes().startswith(b"\x89PNG\r\n\x1a\n")

    pack_xml, pack_tex = base / "packed.xml", base / "packed.tex"
    pack = ("atlas", "pack", sample_png, "--output-tex", pack_tex, "--output-xml")
    asset(*pack, pack_xml, "--format", "rgba8")
    atlas_info = asset("atlas", "info", pack_xml)
    assert isinstance(atlas_info, dict)
    assert atlas_info["texture"] == "packed.tex"
    other = base / "packed-other.xml"
    assert _reject(cli, *pack, other)["code"] == "conflict"
    assert not other.exists()


def _check_atlas_extract(cli: str, install: Path, base: Path) -> None:
    asset = partial(cli_json, cli, "assets")
    ext_dir = base / "data"
    flags = ("--convert-tex", "--slice-atlases", "--format", "webp")
    report = asset("extract", install, ext_dir, "--prefix", "images/", *flags)
    assert isinstance(report, dict)
    assert (report["tex_converted"], report["sprites_sliced"]) == (1, 4)
    sprite = ext_dir / "images/inventoryimages1/abigail.webp"
    xml = ext_dir / "images/inventoryimages1.xml"
    assert sprite.read_bytes()[8:12] == b"WEBP"
    # A same-named sibling must not shadow the texture in the subdirectory.
    sheet = "tex/inventoryimages1.webp"
    original = xml.read_text(encoding="utf-8")
    assert sheet in original
    (xml.parent / "inventoryimages1.webp").write_bytes(b"wrong sheet")
    (ext_dir / "inventoryimages1.webp").write_bytes((xml.parent / sheet).read_bytes())
    command = [str(Path(cli).absolute()), "assets", "atlas", "slice", xml.name]
    paths = (
        sheet,
        f"images/{sheet}",
        f"data/images/{sheet}",
        "data/inventoryimages1.webp",
    )
    for i, path in enumerate(paths):
        xml.write_text(original.replace(sheet, path), encoding="utf-8")
        result = base / f"abigail-{i}.webp"
        run_cli(
            [*command, "--element", "abigail", "--output", str(result)],
            cwd=xml.parent,
            check=True,
        )
        assert result.read_bytes() == sprite.read_bytes()


async def _run(cli: str) -> None:
    tile = assets.AtlasElement("tile.tex", 0, 1, 0, 1, variant="a")
    atlas = assets.Atlas("sheet.tex", [tile] * 16_384)
    assert assets.parse_atlas(assets.render_atlas_xml(atlas)) == atlas
    plain = tile.to_dict()
    del plain["variant"]
    with assert_raises(DstError, match="atlas elements"):
        assets.render_atlas_xml({
            "texture": atlas.texture,
            "elements": [plain] * 16_385,
        })

    with tempfile.TemporaryDirectory() as tmp:
        base = Path(tmp)
        install = base / "dst"
        expected_digest = await _build_synthetic_install(install)
        wendy_png, digest = await _check_python_sdk(cli, install, base)
        assert digest == expected_digest
        _check_cli(cli, install, base, wendy_png, digest)
        await _check_audio(cli, install, base)
        await _check_loose_override(install)
        with assert_raises(DstError):
            await assets.pack_atlas({"温蒂": wendy_png}, "sheet.webp", format="rgb8")
        packed = await assets.pack_atlas({"温蒂": wendy_png}, "sheet.png")
        assert await assets.slice_atlas(packed.xml, packed.image_bytes) == {
            "温蒂": wendy_png
        }
        incomplete = base / "unpacked.zip"
        with zipfile.ZipFile(incomplete, "w") as archive:
            archive.writestr("images/sheet.xml", packed.xml)
        store = await assets.AssetStore.open(incomplete)
        with assert_raises(DstError) as missing:
            await store.extract(base / "sliced", slice_atlases=True)
        assert missing.value.code == "not_found"
        xml = base / "sheet.xml"
        xml.write_text(packed.xml, encoding="utf-8")
        (base / "sheet.png").write_bytes(packed.image_bytes)
        cli_json(cli, "assets", "atlas", "slice", xml, "--output", base / "sprites")
        assert (base / "sprites/温蒂.png").read_bytes() == wendy_png


if __name__ == "__main__":
    asyncio.run(_run(sys.argv[1]))
