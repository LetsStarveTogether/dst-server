# Official Game Assets & Scripts

English · [简体中文](assets.zh-Hans.md)

Use `dst_server::assets`, Python's `dst_server.assets` or `dst-server assets` to work with local game files.
The standalone Rust crate `dst-assets` reads, converts and renders assets without running game scripts.

```sh
dst-server assets search /opt/dst "温蒂"
dst-server assets render /opt/dst wendy_rose --state ghost_skin --frame all --canvas auto --output ghost.webp
dst-server assets extract /opt/dst ./out --prefix images/inventoryimages --convert-tex --slice-atlases --format webp
dst-server assets audio extract /opt/dst --bank wendy --index 0 --output talk.opus --bitrate 64000
dst-server scripts extract /opt/dst --output ./vanilla-scripts
```

## Choosing a Source

`AssetStore::open` and `await assets.AssetStore.open(path)` detect the source layout.

| Source | Available data |
| --- | --- |
| Game installation or `data/` | Loose files override `databundles/*.zip` entries, including external `.dyn` textures |
| `databundles/` or a single ZIP | Files in the selected bundles |
| Extracted `scripts/` | Catalog, search, localization and Lua declarations |

For rendering, open the client installation or `data/` to include loose textures.
Queries on the same store share the catalog, atlas index and parsed metadata.
Reopen the store if `store.is_stale()` detects changes to the version, bundles, loose directories or watched metadata.
`extract_scripts` removes SDK injections by default and returns a SHA-256 `source_digest` of the exported files.
Clean extraction with `--overwrite` rejects extra files and symbolic links under `scripts/` before writing.

## Catalog & Game Data

`search` matches characters, scrapbook entries, skins and loading screens, preferring exact keys.
For item skins, `search` resolves `icon_tex` against available atlases using the same rules as icon rendering.
The metadata catalog and scripts-only sources provide suggested names.
Use `read_po("zh")` to search game text outside the catalog.
The one-based `line` points to the entry's `msgctxt`.

```python
import asyncio
from dst_server import assets


async def main() -> None:
    store = await assets.AssetStore.open("/opt/dst")
    hits = await store.search("温蒂", limit=1)
    if hits:
        png = await store.render(hits[0].key, variant="icon")
        print(hits[0].key, len(png))

    spear = (await store.read_recipes())["spear"]
    tech = await store.read_tech_tree()
    print(spear.ingredients, tech.stations_for(spear.tech))
    print((await store.read_loot_tables())["deerclops"].pools)
    print((await store.read_skins())["wendy_rose"].states)


asyncio.run(main())
```

- `read_recipes()` indexes recipes by key, which can differ from the product.
  `num_to_give` is the base yield, `variable_yield` flags a callback and `manufactured` means a station decides the output.
  `stations_for(recipe.tech)` checks tech levels only, so skills, blueprints and world events can affect availability.
- `read_loot_tables()` groups declarations by shared table or prefab and retains the script in `source_path`.
  Pools can describe mutually exclusive forms of a creature.
  Each entry in `drops` has `rolls` trials at base probability `chance`.
  The loot dropper gives all `fallback_items` if every direct and shared roll with a base chance below 1 fails.
  Weighted draws use `random_weights`, `random_rolls` and an optional initial `random_chance` check.
  Runtime calculations and luck can change the result.
- `read_skins()` exposes `base_prefab`, linked beards, default clothing and states such as `ghost_skin`.
  A specific `state` requires animation rendering and the corresponding textures.

## Textures & Atlases

`ktex_to_bitmap` and `bitmap_to_ktex` convert between KTEX and static PNG or WebP.
KTEX supports DXT1, DXT3, DXT5, RGBA8 and RGB8, with lossy DXT5 as the default.
When packing an atlas, the sheet filename selects `.tex`, `.png` or `.webp`.
The CLI packs the XML and sheet into the same directory.
`AssetStore` resolves `data/` references from the asset root.
For other paths it checks the XML directory first, then the asset root for paths containing a slash.
Batch conversion updates XML references to converted sheets.
Before writing files, batch slicing checks for missing referenced textures and conflicting output paths.

`AtlasElement.variant` retains the XML variant.
When names repeat, the default sprite keeps its name and a nonempty variant adds a suffix.
For example, `tile.tex` with the default variant followed by two `a` variants yields `tile.png`, `tile_a.png` and `tile_a_2.png`.
Unique names stay unchanged.

## Stills & Animations

`store.render` prefers character portraits, falling back to avatars.
Scrapbook animations fall back to icons when assets are missing or unsupported.
Corrupt resources raise errors.
Use `variant="icon"` for icons or `variant="anim"` to require an animation.
A specific clip, nonzero frame or whole clip also requires animation data.

| Python | Rust | Result |
| --- | --- | --- |
| `format="png"`, `"webp"` or `"gif"` | `RenderFormat::Png`, `WebP` or `Gif` | Lossless PNG/WebP, or 256-color GIF for animations only |
| `frame=0` or another index | `Frame::Index(n)` | One frame, indexed from zero |
| `frame="all"` | `Frame::All` | Loop as APNG, animated WebP or GIF at the original frame rate |
| `canvas="native"` | `Canvas::Native` | Source bitmap size or pose bounds with 16 pixels of padding per side |
| `canvas="auto"` | `Canvas::Auto` | Smallest fitting square from 512, 1024 and 2048 pixels |
| `canvas=(512, 320)` | `Canvas::Fixed(512, 320)` | Fixed width and height |

The defaults are PNG, frame 0 and a native canvas.
The renderer uses common bounds across frames to preserve motion.
Auto and fixed canvases scale down only when needed, with transparent margins unless you set `backdrop`.
Canvas area times frame count cannot exceed 2³⁰ pixels.

`inspect_anim` lists actions without textures.
For separate files, pass `anim_zip=` and `textures=` to Python's `render_anim` or use `BuildArchive` in Rust.
`AssetStore` pairs `anim/dynamic/<name>.zip` with its `.dyn` pack and falls back to `anim/<name>.zip`.
The CLI accepts `--textures` or looks for a sibling `.dyn` when the ZIP lacks textures.
The output extension selects the format, with `.apng` and `.gif` implying `--frame all`.

## FMOD Audio

`inspect_fsb` lists tracks without decoding audio.
In Rust, use `FsbBank::parse(bytes)`, `FsbBank::open(path)` or `store.open_fsb("wendy")` to reuse a parsed bank.
Use `bank.transcode("clip", AudioEncoding::OPUS)` for one track.
Use `bank.extract_to(dir, AudioEncoding::WAV, false)` for all tracks.

In Python, use `transcode_fsb` or `extract_fsb` for standalone banks.
An open store provides `inspect_audio`, `transcode_audio` and `extract_audio`.

Supported inputs are PCM16, Vorbis and 4-byte-aligned MPEG/MP3.
Rust builds the supported FMOD Vorbis setup packets from embedded templates at compile time.

WAV keeps the original sample rate as 16-bit PCM.
Ogg Opus accepts mono or stereo input at 1–192 kHz and outputs 48 kHz.
Only Opus accepts `bitrate` (6,000–510,000 bps, default 64 kbps mono or 96 kbps stereo).
