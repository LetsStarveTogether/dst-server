# 地图与世界生成

[English](maps.md) · 简体中文

用 `dst-server map` 或 `dst_server.maps` 读取、渲染、生成和搜索地图。
Python 片段可在异步函数或 `python -m asyncio` 中运行。

## 读图、图层与格式

读取房间目录或归档时，传入完整分片目录名，例如 `Master`。
默认跳过未写完的快照，选取最新的完整快照。
用 `--snapshot` 指定编号后只读该快照，失败时不会退回其他编号。
也可读取单个世界文件、`.cbor` 地图视图或内嵌地图数据的 SVG。
运行中的房间可用 `dst-server map refresh` 触发一次协同存档并读取全部分片。

```sh
dst-server map render room-299.7z --shard Master --output forest.webp \
    --layers default,bosses --exclude roads --prefabs reeds --scale 2
```

- CLI 按输出文件后缀（`.png`、`.webp` 或 `.svg`）选择图片格式。
  Python 中 `await view.render()` 默认输出 PNG。
  用 `await view.render("webp", scale=2)` 输出无损 WebP，或用 `await view.render("svg")` 输出 SVG。
  PNG 和 WebP 均支持 `scale`，相同设置下输出的像素完全一致。
  WebP 每边最多 16,384 像素。
- 用 `patch=` 或 `--patch @patch.json` 按地皮坐标预览局部替换。
  例如 `{"x":0,"y":0,"width":1,"height":1,"tiles":["GRASS"]}` 把预览图左下角的一格换成草地。
  原始地图和 SVG 中嵌入的数据保持不变。
- CLI 用 `map render` 渲染图片，用 `map read --output world.cbor` 导出地图数据。
  需要替换已有文件时加 `--overwrite`。
- 三种格式都将 `layers` 与显式 `prefabs` 取并集，再减去 `exclude`。
  省略 `layers` 使用 `default`，传 `[]`（CLI `--layers terrain`）仅绘地形。
  预设组为 `default`、`navigation` 和 `ocean`。
  Python 中即使只选一种实体，也要传列表或元组，例如 `prefabs=["reeds"]`。
- `MapView` 默认保留地形、道路和内置标记。
  读取或生成时用 `fields=` 选择网格、拓扑、邻接关系和自定义实体。
  世界坐标的 `+x` 向右，`+z` 向上。
  `scale=1` 时每世界单位绘制 1 像素，位图上限为 67,108,864 像素。
- 地图上没有虫洞时，`view.entities("wormhole")` 返回空列表。
  如果视图缺少所需数据，`entities` 和 `count` 都会报错。
- 可用 `.cbor` 保存视图，或用 `--embed-map` 或 `await view.render("svg", embed_map=True)` 将视图嵌入 SVG。
  使用 `maps.read` 或 `maps.decode` 可还原视图。
  所有输出图片均附带来源元数据，可用 `dst-server map image-origin` 或 `maps.read_image_origin` 读取。
  WebP 将来源信息写入 XMP 元数据，大小上限为 1 MiB。

## 生成引擎

内置 Rust 引擎以 PC 版 `768999` 为基准，默认生成 `Master` 和 `Caves` 两个分片，每个分片为 425×425 地皮。
运行时无需安装游戏或准备令牌。

```sh
dst-server map generate --seeds '{"Master":694927,"Caves":4827569}' --playable new-room
dst-server map generate-surface 694927 --output forest.png
```

```python
from dst_server import ClusterConfig, maps

world = await maps.generate(
    source=ClusterConfig(), seeds={"Master": 694927, "Caves": 4827569}
)
png = await world.shards["Master"].map.render()
```

- `seeds` 以分片目录名为键。
  `0` 是显式种子，省略种子时按游戏时钟规则生成。
- Rust 引擎支持原版生存世界的全部四档尺寸、单季和随机开局季节以及起始资源变体。
  地表道路支持 `default` 和 `never`。
  不支持的覆写、动态 Lua 和已启用的 Mod 会直接报错。
- 使用 Mod 或动态 Lua 时选 `--engine game`，需等待分片联通和 Mod 初始化时加 `--stage after-startup`。
  传入 `--install /install` 或 `maps.GameEngine(install="/install", stage="after_startup")`。
  安装目录需要包含 `bin64`、`data/databundles/scripts.zip` 和 `version.txt`。
  在配套镜像外运行时，宿主机还需提供 `libcurl-gnutls.so.4` 等专服运行库。
  只运行可信脚本和 Mod。
  离线运行还需预缓存创意工坊 Mod，并留出 `10998`–`11018` 本地回环端口。

### 在线重置

重置会删除目标分片的当前世界。
部署时用同一版 SDK 从原生 `scripts.zip` 重建脚本包，重启游戏加载一次。
之后可在运行中的房间调用以下任一操作。

```python
# 重置整个房间，只有所有分片都无人时才执行
await client.regenerate(seeds={"Master": 12346, "Caves": 12347}, require_empty=True)

# 只重置洞穴，默认保留原有设置
await client.regenerate_shard(shard="Caves", seed=12347)
```

种子范围为 `0` 到 `4294967295`，只对本次重置生效。
整房重置时，未指定种子的分片也会重置，由游戏选种。
可用 `(await client.get_runtime(shard="Master")).seeded_regeneration` 逐个确认目标分片是否支持指定种子。
Agent 会核对新会话和实际种子。
对同版本且 Rust 能解析的原版配置，Agent 会在删档前试生成，任何分片生成失败都会中止重置。
自定义脚本和 Mod 可能无法预检，重置前请单独验证种子并备份存档。
复现地图还需保持游戏版本、分片角色、世界设置和 Mod 一致。

### 输出目录约定

为 `--maps`（CBOR）、`--snapshots`（原生存档及元数据）或 `--playable` 指定互不嵌套的新目录。
可玩房间默认使用空令牌，仅允许离线局域网访问。
公网开服需补令牌并关闭 `offline_cluster` 和 `lan_only_cluster`。
也可以用 `dst-server archive restore ... --level runtime` 恢复到现有公网房间。
要关联洞穴出入口，在从分片 `server.ini` 的 `[SHARD]` 部分设置 `name = Caves`。
`map generate-many` 和 `maps.generate_many` 默认串行，可设置 `concurrency` 并发生成，按完成顺序返回原始索引和结果。

## 筛选种子与搜索地图

`maps.seeds.search`、`maps.search`、`maps.select` 和 CLI 的 `map seeds search` 默认按可用 CPU 并行度分配每批的并发数。
用 `concurrency`（CLI 中为 `--concurrency`）限制同时处理的种子数，设为 1 可按输入顺序串行搜索。
不同种子的回调可以同时执行，避免修改共享状态。

`maps.seeds.search` 在生成地形前筛选任务、起始资源变体和计划分配的奇遇（`assigned_layouts`）。
`maps.seeds.preview` 和 `preview_many` 只展示首次尝试。
`maps.search` 和 `maps.select` 都在最终成功的尝试中检查实际放置的地面奇遇（`placed_layouts`）。
两种奇遇条件中的重复名称都表示所需的最少数量。
用 `location="cave"` 搜地下，用 `source=` 继承分片配置。

- 需要原图时，给 `maps.search` 传入 `accept=lambda view: view.count("walrus_camp") >= 4`。
  用 `async with` 消费批次，可提前退出。
- 需要自定义结果时，用 `maps.select` 在生成线程里同步处理每个 `GeneratedShard`。
  返回 `None` 跳过，异常表示失败。
  Rust 生成结果的 `swaps` 记录资源变体，`placements` 记录奇遇名称、房间、预留区左下角地皮和布景中心世界坐标。
  原生服没有这两项记录。

下面选出两张图，每张图上都要求**同一格**到猪王和蜂后的步行距离各在 24 至 300 之间。
在符合条件的格子中，去猪王的距离按两倍计入总分。

```python
from dst_server import maps


def base(shard: maps.GeneratedShard) -> maps.LocationScore | None:
    view = shard.map
    land = view.land()
    links = view.passages("wormhole")
    pig = view.points("pigking").walking(land, links=links)
    hive = view.points("beequeenhive").walking(land, links=links)
    candidates = land & pig.within(300, minimum=24) & hive.within(300, minimum=24)
    return candidates.best([pig, hive], weights=[2, 1])


batch = maps.select([35, 129, 385, 973], base)
for index, hit in await batch.best(2, key=lambda hit: hit.total):
    print(index, hit.point, hit.distances, hit.total)
```

直接迭代按完成顺序返回输入索引和结果或异常。
`best` 消费整个批次，只保留分数最低的指定数量，同分按输入顺序排列。
它跳过原生生成重试耗尽的种子（`maps.GenerationExhaustedError`），遇到其他错误则停止并抛出异常。
把耗时的空间计算放进 `select`，让 `best` 的 `key` 只读取分数。

## 位置、区域与距离

- 位置是世界坐标 `(x, z)`，每格 4 单位。
  `maps.distance`、`nearest`、`near` 和 `count_within` 使用精确坐标的直线距离。
  `entities` 按原始 prefab 查询，`sites` 合并同一地标的不同状态。
  精简字段时，按图层选齐状态，例如 `{"layers": ["bosses"]}` 包含蜂巢的两种状态。
- `points` 把地标或坐标投到地皮上。
  `land`、`ocean`、`terrain` 和道路中心线 `road_region` 都返回 `Region`。
  同图区域可用 `&`、`|` 和 `-` 组合，也可以取边界、连通块和最大正方形。
  `region.area` 统计地皮，`view.count("reeds", within=region)` 则统计每株芦苇。
- 选择 `fields={"grids": ["nodeidtilemap"], "topology": True}` 后，可用 `rooms()` 按任务或标签筛房间，再传房间编号给 `room_region`。
  `room_at(point)` 查位置归属。
- `distances()` 计算到最近目标格心的直线距离。
  `walking(through)` 在指定区域内按四邻格计算，显式传入的双向连接不增加步行长度。
  `at(point)` 对不可达或空目标返回 `None`，`within` 包含上下界。
  地皮连通和空地尺寸未考虑实体碰撞或实际建造限制。
- `passages` 每对互相指向的端点只返回一次。
  跨分片请用 `maps.migrations`，传入原生分片 ID 和通过 `saves.query_entities` 读取的带组件数据的出入口（`include_data=True`）。
  初始地图可能已经有出入口但还没有绑定，此时查询会报错。
  已保存的有向绑定也无法证明入口当前开放。
