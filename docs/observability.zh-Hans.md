# 可观测性与玩法历史

[English](observability.md) · 简体中文

Agent 在本地记录玩家活动，通过 Unix socket、systemd journal 和可选的 OTLP 发布玩法事件。
同一事件在三条通道上共用 `uid`（`log.record.uid`）。
Python 示例可在异步函数或 `python -m asyncio` 中运行。

## 玩家统计与采集开关

每个房间的 Agent 将统计写入房间根目录下的 Turso 本地数据库 `.dst.turso`。
本机 Host 查询使用只读连接，但进程需要读写数据库及其所在目录，供 Turso 管理 `-wal` 和 `-tshm` 文件。
一个 Klei 账号对应一个 Survivor，跨房间共用同一个 `survivor_id`，值取自原始游戏事件的 `userid`。
涉及两名玩家时，`related_survivor_id` 记录另一方。
例如复活记录的两个字段分别指向被救者和救援者。
令牌、聊天、玩家昵称、Steam 账号和 QQ 绑定均不写入统计库。
宿主机可以查询已停服的房间，无需启动游戏或访问 Netdata。

| 环境变量 | Agent 参数 | 默认值 | 作用 |
| --- | --- | --- | --- |
| `DST_SERVER_STATISTICS` | `--statistics` | `true` | 写入游玩区间、死亡、复活与生产记录 |
| `DST_SERVER_GAME_LOGS` | `--game-logs` | `true` | 向订阅、journal 和已配置的 OTLP 输出完整的结构化玩法事件 |

两个开关独立生效，修改后重启 Agent。
例如 `--game-logs=false` 只保留统计，控制、运维日志、存档和自动恢复照常运行。
记录从首次启用时开始，不回填旧日志。

```python
from datetime import UTC, datetime
from dst_server import LocalHost

host = LocalHost("/srv/dst")
report = await host.get_player_stats(
    survivor_id="KU_example", since=datetime(2026, 12, 19, tzinfo=UTC)
)
print(report.total.playtime, report.total.products, report.incomplete)

page = await host.read_activity(7, survivor_id="KU_example", kinds=["play", "death"])
next_page = await host.read_activity(
    7, survivor_id="KU_example", kinds=["play", "death"], after=page.next
)
```

```rust
use dst_server::{LocalHost, activity::{ActivityKind, ActivityOptions, StatsOptions}};

let host = LocalHost::new("/srv/dst");
let report = host.get_player_stats_with("KU_example", StatsOptions {
    rooms: Some(vec![7, 8]),
    ..Default::default()
}).await?;
let page = host.read_activity_with(7, ActivityOptions {
    survivor_id: Some("KU_example".into()),
    kinds: vec![ActivityKind::Play, ActivityKind::Death],
    ..Default::default()
}).await?;
```

### 解读报告

单机接口使用房号，`Manager` 使用 `RoomId(node, number)`。
`get_player_stats` 默认查询全部已授权的托管房间，从各房间首次记录时算到同一查询时刻。
统计查询直接读数据库，无需等待管理队列中的操作完成。
使用汇总结果前，先检查 `incomplete`、`failures` 和各房间的 `gaps`。
采集故障持续期间，受影响的查询会显示缺口，故障结束后才会在 `read_activity` 中出现对应记录。
显式指定的未授权房间会列入 `failures`，其他房间照常统计。
统计写入失败会记入 `telemetry.statistics_error`，游戏继续运行。

- 查询范围包含 `since`，不包含 `until`，两端都向上取整到毫秒。
  Python 时间要带时区，Rust 使用 `DateTime<Utc>`。
  超出当前时间的部分会标记为 `future`。
- 游玩时间从角色加载完成开始，幽灵和挂机计入，选人、迁移和模拟暂停期间不计。
  在线时长只算到最近一次确认，通常每 60 秒更新。
  指定 `until` 时，标记为 `awaiting_confirmation` 的时段可在下次确认后重查。
  总时长会合并跨房间的重叠区间，操作次数和物品产量则按房间相加。
  按角色查看 `by_character`，按分片查看 `report.rooms[room_id].by_shard`。
- `kills` 包含间接击杀和史诗生物击杀，主动宰杀背包生物按堆叠数量计入，疏忽导致的死亡不计。
  `revivals` 记录自己复活，`rescues` 记录成功救起别人。
  `actions` 统计操作次数，`products` 按物品 prefab 统计可确认的产量。
  取菜计给取菜人，食物产量计给已知厨师。
  直接烤制时，两者都计给烤制人。
  海鱼落回水中只计钓鱼动作。
  未知产量（`products=None`）会累计到 `incomplete_products`，空表表示确认没有产出。

### 分页与备份

`read_activity` 按插入顺序返回已结算记录，每页默认 500 条，最多 5,000 条。
可按 `survivor_id`（主要或关联玩家）、`kinds`、`shards`、`since` 和 `until` 筛选。
Python 的 `kinds` 和 `shards` 接受列表或元组。
每页处理成功后按房间和筛选条件保存 `page.next`，空页也要保存，因为游标会越过不匹配的记录。
完整同步时省略筛选条件。

用 `backup_activity(7, path)` 将运行中的房间备份到新文件。
单独复制 `.dst.turso` 可能遗漏仍在预写日志中的提交。
调用 `LocalHost.restore_activity(7, path)` 之前先停止 Agent。
恢复会替换数据库，并把在线玩家的区间结算到最后一次确认。
即使无人在线，备份到恢复的时段也会记为采集中断。
旧游标返回 `stale_reference` 时，用新游标重新同步该房间。
游戏存档导出、恢复和回档独立于统计库。
远程主机需分别授权 `player_stats`、`activity`、`backup_activity` 和对应房间。
备份包含该房间所有玩家的记录。

如果恢复时提示房间现有的统计库可能已损坏，原库会保留在原处。
先停止 Agent 和所有访问该库的进程，包括查询和备份任务。
将 `.dst.turso` 以及仍存在的 `.dst.turso-wal`、`.dst.turso-tshm` 一起移到房间外的私有目录，再重试恢复。
主库文件缺失时，残留的伴随文件会阻止新建和恢复。
如果备份校验失败、锁被占用或权限不足，请保留原文件并先解决相应问题。

## 实时订阅与历史查询

房间 socket 支持订阅 `events`、`lifecycle` 和 `logs`。
处理每一批记录，包括最后一批 `closed=True` 的数据，并检查 `batch.dropped`。
用 `subscribe_history(host, number)` 和 `live.backfill(since, until=end)` 回补重叠的 journal 窗口。

用 `host.read_history(selection)` 读取一页，或通过 `iter_history(host, selection)` 逐页遍历。
将 `page.checkpoint` 和统计状态一起保存，可续读同一 `HistorySelection`。
`manager.read_history(node, selection)` 优先使用单次调用的限制，其次依次是 Manager、Host 和原生默认值。
给 `iter_history` 和 `read_timeline` 传入具体主机，例如 `manager.nodes["east"]`。

以下示例按 UTC 统计昨天观察到的进食记录，允许 journal 在午夜之后收到延迟写入的记录。

```python
from datetime import UTC, datetime, timedelta

from dst_server import LocalHost
from dst_server.history import EventFilter, read_timeline

host = LocalHost("/srv/dst")
now = datetime.now(UTC)
until = now.replace(hour=0, minute=0, second=0, microsecond=0)
timeline = await read_timeline(
    host,
    host.node,
    [299],
    since=until - timedelta(days=1),
    until=until,
    receipt_until=now,
    filter=EventFilter(events=("dst.player.ate",)),
)
print(timeline.count_by(field="data.food"))
print(timeline.public_summary())
```

- journal 查询按接收时间过滤，`record.observed_timestamp_ns` 记录 Agent 观测时间。
  `timeline.replay_by_run()` 在每次分片运行内按游戏 tick、单调时钟和序号还原事件顺序。
- 按 `userid` 过滤会匹配所有参与者，包括进食者和喂食者。
  用 `record.participants()` 确认玩家角色。
- `merge_history` 按 `(RoomId(node, number), uid)` 去重。
  冲突副本会被移出统计，并设置 `timeline.incomplete`。
- 解读空结果前先检查 `timeline.incomplete`、`timeline.failures` 和 `page.rejections`。
  可先对前置窗口执行 `coverage_only=True` 查询，获得初始采集设置。
  只有游戏端开启采集且该事件所需的钩子均正常时，`coverage.capture_for(event_name).captured` 才为真。
  写入 journal 还需开启 `recording["game_logs"]`。
  对外展示用 `timeline.public_summary()` 隐藏原始 ID 和文本。

## OTLP 导出与 Netdata

`OTEL_EXPORTER_OTLP_ENDPOINT` 设置统一导出地址，单个信号可用 `OTEL_EXPORTER_OTLP_LOGS_ENDPOINT` 等变量覆盖。
内置房间默认关闭链路导出，可用 `OTEL_TRACES_EXPORTER=otlp` 启用。
将单个导出器设为 `none` 可关闭对应信号，用 `OTEL_SDK_DISABLED=true` 可关闭全部导出。
后端按 `dst.cluster.name` 筛选房间，本地导出故障记录在 `dst.telemetry.exporter_health`。
查询 Netdata 的 `otel-plugin` 时，用可信记录构造 `RoomStream.from_journal(room_record)` 并传给 `NetdataLogs.search`。
