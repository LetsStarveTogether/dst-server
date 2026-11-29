# 原生存档解析

[English](saves.md) · 简体中文

用 Rust 的 `dst_server::saves`、Python 的 `dst_server.saves` 或 `dst-server save` 离线查看存档，无需执行 Lua 或启动游戏。
备份与恢复见 [房间托管](hosting.zh-Hans.md#存档与归档)。

## 选择输入

| 输入 | Python | CLI |
| --- | --- | --- |
| 房间目录或归档 | `inspect(path)`、`list_players(path)` | `save inspect`、`save players` |
| 目录或归档中的单个分片 | `inspect_world(path, shard="Master")`、`query_entities(path, shard="Master")` | `save inspect --shard Master`、`save entities --shard Master` |
| 单个世界快照文件 | `inspect_world(path)`、`query_entities(path)` | `save inspect`、`save entities` |
| 单个玩家快照文件 | 将文件字节传给 `parse_player(data)` | `save players` |

接受路径的函数按内容识别 ZIP、7z、单卷 RAR 和 TAR，文件可以没有扩展名。
TAR 可以不压缩，也可以用 gzip、bzip2、XZ 或 Zstandard 压缩。
不支持加密或分卷归档。
需要反复查询时，用 `await saves.Save.open(path)` 打开目录，或用 `Save.from_files(files)` 读取已解包的文件。
分片名要与目录名完全一致。
用 `room.active_session("Master")` 读取当前会话 ID，分片索引未记录会话时返回 `None`。
读取世界时，默认在活跃会话中选择最新的完整快照，跳过尚未写完的快照。
`latest_snapshot_id` 是文件的最大编号，`world.snapshot_id` 是实际读取的快照编号。
指定 `snapshot=15` 或 `--snapshot 15` 时只读取该编号，快照缺失、未写完或校验失败都会报错。
读取单个文件时省略分片名和快照编号。

## 查询房间

```python
import asyncio
from dst_server import saves


async def main() -> None:
    room = await saves.Save.open("/srv/dst/299")
    for shard, summary in (await room.inspect()).shards.items():
        world = summary.world
        day = world.clock.day if world and world.clock else None
        print(shard, summary.session, day, summary.player_count)

    result = await room.query_entities("Master", prefabs=["sapling"], limit=0)
    print(result.counts_by_prefab)


asyncio.run(main())
```

`inspect` 返回世界时钟（第 1 天对应第 0 个周期）、季节、已启用的 Mod 和实体数量。
`query_entities` 可以按 `prefabs` 精确匹配实体名，也可以按 `prefix` 匹配前缀。
即使只查一种实体，`prefabs` 也需传字符串列表或元组，直接传 `prefabs="sapling"` 会报错。
`limit` 只限制返回的实体条数，计数仍涵盖全部匹配项。
只看数量用 `limit=0` 或 `--counts-only`，需要实体数据时用 `include_data=True`。

`room.list_players()` 读取所有分片的玩家最新快照，传入 `shard="Master"` 可限定分片。
用 `include_raw=True` 保留解析后的 Lua 表。
`age_days` 表示实际存活的游戏天数，只有界面显示的天数时返回 `None`。
零字节玩家文件表示 `despawned`，常见于换人或跨分片迁移。

`decode_klei` 和 `encode_klei` 支持 `plain`、`klei_1`、`klei_1d`（base64 + zlib）三种格式，并限制数据大小。
读取世界时会自动解包。

```sh
dst-server save inspect room-299.7z --shard Master --snapshot 15
dst-server save entities /srv/dst/299 --shard Master --prefab sapling --counts-only
dst-server save decode /srv/dst/299/Master/save/modindex
```
