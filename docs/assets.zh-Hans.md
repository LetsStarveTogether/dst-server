# 官方游戏资产与脚本

[English](assets.md) · 简体中文

用 Rust 的 `dst_server::assets`、Python 的 `dst_server.assets` 或 `dst-server assets` 处理本地游戏文件。
独立的 Rust crate `dst-assets` 负责读取、转换和渲染，无需执行游戏脚本。

```sh
dst-server assets search /opt/dst "温蒂"
dst-server assets render /opt/dst wendy_rose --state ghost_skin --frame all --canvas auto --output ghost.webp
dst-server assets extract /opt/dst ./out --prefix images/inventoryimages --convert-tex --slice-atlases --format webp
dst-server assets audio extract /opt/dst --bank wendy --index 0 --output talk.opus --bitrate 64000
dst-server scripts extract /opt/dst --output ./vanilla-scripts
```

## 选择数据源

`AssetStore::open` 和 `await assets.AssetStore.open(path)` 自动识别以下目录或文件。

| 数据源 | 可用内容 |
| --- | --- |
| 游戏安装目录或 `data/` | 散文件优先于 `databundles/*.zip` 中的同名文件，可读取外置 `.dyn` 贴图包 |
| `databundles/` 或单个 ZIP | 所选资产包内的文件 |
| 解包后的 `scripts/` | 目录检索、翻译文本和 Lua 声明 |

渲染时建议打开客户端安装目录或 `data/`，以便读取散放的贴图。
同一个资产库的查询共享目录、图集索引和已解析的元数据。
当 `store.is_stale()` 检测到版本、资产包、散文件目录或受监测的元数据文件发生变化时，重新打开资产库。
`extract_scripts` 默认去除 SDK 注入，返回本次导出文件的 SHA-256 摘要 `source_digest`。
纯净提取使用 `--overwrite` 时，如果目标 `scripts/` 下有多余文件或符号链接，会在写入前报错。

## 检索和游戏数据

`search` 搜索角色、图鉴、皮肤和加载图，优先返回精确匹配的键。
物品皮肤的搜索结果与图标渲染共用图集查找规则，`icon_tex` 优先指向可用图块。
完整目录和纯脚本数据源提供根据元数据推断的名称。
用 `read_po("zh")` 搜索目录以外的游戏文本。
结果中的 `line` 从 1 开始，指向对应的 `msgctxt` 行。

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

- `read_recipes()` 按配方键索引，配方键与产物名可以不同。
  `num_to_give` 是基础产量，`variable_yield` 表示回调可能调整产量，`manufactured` 表示由制作站决定产物。
  `stations_for(recipe.tech)` 只检查科技等级，技能、蓝图和世界活动仍可能影响实际可用性。
- `read_loot_tables()` 按共享掉落表或实体归类，`source_path` 指向原脚本。
  不同掉落池可能对应同一生物互斥的形态。
  `drops` 中每项掉落按基础概率 `chance` 独立判定 `rolls` 次。
  如果掉落组件及其共享表中所有基础概率小于 1 的判定都失败，就会掉落 `fallback_items` 中的全部物品。
  按权重抽取时，`random_weights` 和 `random_rolls` 分别给出权重与次数，若有 `random_chance` 则先按该概率判定一次。
  运行时计算和幸运值都可能改变结果。
- `read_skins()` 返回 `base_prefab`、关联胡须、默认服饰和 `ghost_skin` 等状态。
  指定 `state` 后必须使用动画渲染，并提供相应贴图。

## 贴图与图集

`ktex_to_bitmap` 和 `bitmap_to_ktex` 在 KTEX 与静态 PNG、WebP 之间转换。
KTEX 支持 DXT1、DXT3、DXT5、RGBA8 和 RGB8，默认的 DXT5 会损失细节。
打包图集时，贴图文件名的后缀决定输出格式，可用 `.tex`、`.png` 或 `.webp`。
用 CLI 打包时，将 XML 和贴图放在同一目录。
`AssetStore` 从资产根目录解析 `data/` 开头的引用。
其他引用先在 XML 所在目录查找，带子目录的路径找不到时再从资产根目录查找。
批量转码会同步更新 XML 中指向已转码贴图的引用。
批量切片会在写入任何文件前检查所引用的贴图是否缺失，以及输出路径是否冲突。

`AtlasElement.variant` 保留 XML 中的变体名。
图块重名时，默认图块保留原名，非空变体追加名称后缀。
例如 `tile.tex` 依次有一个默认图块和两个 `a` 变体，导出的 PNG 分别为 `tile.png`、`tile_a.png` 和 `tile_a_2.png`。
名称唯一的图块保留原名。

## 静图与动图

`store.render` 优先用角色立绘，缺图时尝试头像。
图鉴默认用动画，缺少资源或格式暂不支持时回退到图标。
资源损坏时会报错。
只取图标用 `variant="icon"`，要求动画用 `variant="anim"`。
指定动作、非零帧或整段动画时也必须提供动画数据。

| Python | Rust | 效果 |
| --- | --- | --- |
| `format="png"`、`"webp"` 或 `"gif"` | `RenderFormat::Png`、`WebP` 或 `Gif` | PNG 和 WebP 无损编码，256 色 GIF 仅用于动画 |
| `frame=0` 或其他帧号 | `Frame::Index(n)` | 返回单帧，帧号从 0 开始 |
| `frame="all"` | `Frame::All` | 按原帧率循环播放 APNG、动态 WebP 或 GIF |
| `canvas="native"` | `Canvas::Native` | 位图沿用原尺寸，骨骼动画在几何边界每侧留 16 像素 |
| `canvas="auto"` | `Canvas::Auto` | 选可容纳内容的最小正方形，边长为 512、1024 或 2048 像素 |
| `canvas=(512, 320)` | `Canvas::Fixed(512, 320)` | 固定宽高 |

默认用原生画布，将第 0 帧导出为 PNG。
整段动画共用所有帧的边界，以保留位移。
自动和固定画布只在放不下时等比缩小，边缘默认透明，可用 `backdrop` 指定底色。
画布像素数乘帧数上限为 2³⁰。

`inspect_anim` 无需贴图即可列出动作。
文件分离时，Python 的 `render_anim` 接受 `anim_zip=` 和 `textures=`，Rust 使用 `BuildArchive`。
`AssetStore` 自动配对 `anim/dynamic/<name>.zip` 与同名 `.dyn`，缺少配对时回退到 `anim/<name>.zip`。
CLI 可用 `--textures` 指定贴图包，ZIP 缺少贴图时会查找同目录下的同名 `.dyn`。
输出格式由后缀决定，`.apng` 和 `.gif` 自动启用 `--frame all`。

## FMOD 音频

`inspect_fsb` 无需解码音频即可列出音轨。
Rust 用 `FsbBank::parse(bytes)`、`FsbBank::open(path)` 或 `store.open_fsb("wendy")` 打开并复用音频包。
用 `bank.transcode("clip", AudioEncoding::OPUS)` 转码单条音轨，或用 `bank.extract_to(dir, AudioEncoding::WAV, false)` 导出全部音轨。

Python 用 `transcode_fsb` 或 `extract_fsb` 处理独立音频包。
已打开的资产库提供 `inspect_audio`、`transcode_audio` 和 `extract_audio`。

输入支持 PCM16、Vorbis 和 4 字节对齐的 MPEG/MP3。
Rust 在编译时用内置模板生成支持的 FMOD Vorbis 配置头。

WAV 保留原采样率并使用 16 位 PCM。
Ogg Opus 接受 1–192 kHz 的单声道或立体声输入，输出采样率为 48 kHz。
只有 Opus 接受 `bitrate`，范围为 6,000–510,000 bps，默认单声道 64 kbps、立体声 96 kbps。
