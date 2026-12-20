# 房间托管与多机管理

[English](hosting.md) · 简体中文

## 宿主机与镜像

CLI 或 Python wheel、容器镜像和 `host serve` 节点应使用同一发行版。
生成的 Quadlet 使用 `Pull=never`，需手动拉取镜像或启用 `podman-auto-update.timer`。
容器内游戏进程的 UID 和 GID 均为 1000。
目录属主为 root 时，使用 `DeploymentOptions(volume_idmap="uids=0-1000-1;gids=0-1000-1")`。
其他属主按实际情况调整映射。
用户级 systemd 服务使用 `--user` 或 `LocalHost(..., user=True)`。

从当前源码构建配套镜像可运行以下命令。

```sh
game_version=$(python3 tools/image_versions.py)
podman build --target game --build-arg GAME_VERSION="${game_version:?}" -t localhost/dst-server:rust .
```

要使用本地镜像，在 [README 示例](../README.zh-Hans.md) 的 `DeploymentOptions` 中加上 `image="localhost/dst-server:rust"`。

## 房间配置

`create` 和 `replace_config` 可以从 `ClusterConfig`、`Save`、JSON 文件或原生目录读取配置。
这两个操作不会复制世界进度，也不会执行 Lua。
建房时可向 `create` 传入 `RoomSpec`，同时指定部署选项和策略。
向 `replace_config` 传入 `spec.cluster` 时保留现有部署和策略。
原生预设用 `Catalog()`，内置 LST 房间用 `Catalog.lst()`，自定义房间用 `Catalog(definition)`。
房号范围为 0 到 299。

| 修改内容 | 所需房间状态 |
| --- | --- |
| 策略 | 可在线修改 |
| 集群配置 | 停止游戏 |
| 部署、发布端口、分片名或模板 | 停止整个服务 |

`dst-server host edit` 会同时更新原生文件和 Quadlet。
启用自定义预设前，先将对应的 `.wsp` 或 `.wgp` 文件放到目标分片的 `save/world_presets/` 目录。
分片名不能使用保留名 `trash`、`Agreements` 或 `banned_mods.txt`。
用 `room.with_field` 和 `room.without_field` 获得编辑后的副本，用 `edit_fields` 一并校验多项修改。
省略 `token`、`mod_settings` 或 `downloads` 会保留现有值。
清空这些字段时分别传入 `""`、`ModSettings()` 或 `WorkshopDownloads()`。
`AgentClient.patch_config` 仅发送显式设置的字段，返回变更文件列表 `changed` 和策略变更标志 `policy_changed`。
空补丁不会发送请求。

玩家加载后，可从 `(await client.get_player(userid)).player` 读取 `vitals.health` 等体征和 `state.followers` 等状态。
用 `client.call()` 读取 Mod 添加的原始字段。

公开展示房间信息时用 `get_public_info`。
Python 的 `to_dict()` 和 Rust 的 `serde_json::to_value(&room)` 隐藏凭据和部署环境变量值。
请勿公开 `to_files()`、`render()`、Rust 的 `room.to_value()` 和 `dst-server config files` 的输出。

## 日程与自动恢复

- 超出 `Policy.schedule` 开放时段后，Agent 会保存并停止分片，容器与 Unix socket 仍然可用。
  `host start` 和 `restart` 在开放时段等待分片就绪，在闭房时段等待 Agent 就绪且分片停止。
  `host stop` 停止容器并暂停日程。
- 配置错误时 Agent 以状态码 78 退出，避免反复重启。
  修复后运行 `dst-server host restart N`。
- 同一世界文件连续两次在启动时解码失败后，Agent 会离线检查各分片的快照。
  自动回滚选择各分片最新的公共可用快照，最多回退 3 个快照号。
  如果离线进程在退出时收到 `SIGSEGV`，只有完整且通过校验的快照目录或回滚回执才会被接受。
  下次自动回滚前需连续健康运行 30 分钟。
- `policy.mod_auto_update` 默认每 5 分钟检查创意工坊版本。
  `host.get_mod_check(7)` 返回最近一次检查的结果。
- 备份 `.dst-server.json` 可保留策略、待执行维护和恢复状态。
  原生进程在退出时崩溃会被记为停服失败，需重启容器。

## HTTP 代理

Klei、Steam 和 S3 上传默认读取 `HTTP_PROXY`、`HTTPS_PROXY`、`ALL_PROXY` 和 `NO_PROXY`。
单个客户端或上传的设置优先于 `set_default_proxy`，后者只影响后续创建的客户端和上传。
指定代理 URL 后，HTTP 和 HTTPS 均走该代理，忽略 `NO_PROXY` 和 `AWS_PROXY_EXCLUDES`。
选择 `env` 恢复环境配置，S3 还会读取 AWS 的代理设置。

| 路由 | Rust 的 `proxy` 字段 | Python 的 `proxy=` 或 `archive upload --proxy` |
| --- | --- | --- |
| SDK 默认值 | `None` | 省略 |
| 环境变量 | `Some(Proxy::Environment)` | `"env"` |
| 直连 | `Some(Proxy::Direct)` | `"direct"` |
| HTTP(S) 代理 | `Some(Proxy::Url(url))` | 代理 URL |

Rust 用 `dst_server::set_default_proxy(Proxy::Url(url))?` 设置 SDK 默认代理。
Python 用 `dst_server.set_default_proxy(url)` 设置，用 `dst_server.set_default_proxy()` 恢复环境配置。
例如 `KleiClient(proxy="direct")` 可让 Klei 单独直连。
游戏原生的创意工坊下载器单独使用 `DST_SERVER_MOD_PROXY`。

## 存档与归档

导出格式为 7z，导入支持的格式与 [存档检查](saves.zh-Hans.md) 相同。
用 `archive_root`（`--archive-root`）指定专用服务器归档内的顶层目录名。
导出前先停游戏，让各分片完成最终存档。
分享归档会排除凭据、权限名单、本地已安装的 Mod、`trash/`、`.dst-server.json` 和 `.dst.turso`。
[玩家活动](observability.zh-Hans.md#玩家统计与采集开关) 需单独备份。

```sh
dst-server archive export 299 --output room-299.7z          # 加 --client-compatible 转为客户端存档槽
dst-server archive upload 299 --bucket my-saves             # 通过 AWS_* 环境变量或参数分片上传 S3/R2
dst-server archive import room-299.7z                       # 恢复前先检查内容
dst-server archive restore room-299.7z /srv/dst/299 --level runtime
```

| 恢复级别 | 目标房间中被替换的内容（需先停服） |
| --- | --- |
| `data` | 世界/玩家存档、快照、分片索引与游戏进度 |
| `runtime` *（默认）* | `data` + Mod 配置、下载列表、世界覆写与被引用的自定义预设 |
| `all` | `runtime` + `cluster.ini` 与各分片 `server.ini`（重启前核对 Quadlet 端口） |

所有恢复级别均保留目标的令牌、密码、Steam 群组限制、权限名单和活动数据库。
恢复时会清除 `.dst-server.json` 中的运行时恢复与待执行维护状态。
单个归档最多包含 100,000 个条目，压缩后和解包后的大小上限均为 2 GiB。

## 多机管理

在远端主机上运行 `host serve`，指定双向 TLS 客户端专用 CA、房间范围（`--room` 或 `--all`）和权限白名单。

```sh
dst-server host --root /srv/dst serve \
    --bind 192.0.2.7:9443 --node east --room 7-8 \
    --ca /run/secrets/operators-ca.pem \
    --cert /run/secrets/east.pem --key /run/secrets/east.key \
    --allow list,public_info,status,deploy,start,stop,gentleman_shutdown,call.save,history,export \
    --catalog /etc/dst/rooms.json --token-file /run/secrets/cluster_token
```

令牌和房间目录配置留在节点本地。
客户端只能选择房间和白名单内的操作，不能下发任意配置或 Lua。
用 IP 连接持有 DNS 证书的节点时传 `server_name=`。
在 Python 异步环境中用 `RoomId(node, number)` 指定不同主机上的房间。

```python
from dst_server import LocalHost, Manager, RemoteHost, RoomId
from dst_server.management import GentlemanShutdown

east = RemoteHost(
    "east",
    "east.example.org",
    9443,
    ca="/run/secrets/hosts-ca.pem",
    cert="/run/secrets/operator.pem",
    key="/run/secrets/operator.key",
)
notice = GentlemanShutdown(
    message="将在 {remaining} 秒后关服维护。", interval=10, delay=120
)
async with Manager([LocalHost("/srv/dst"), east]) as manager:
    results = await manager.batch(
        rooms=[RoomId("local", 7), RoomId("east", 7)],
        operation=notice,
        concurrency=2,
        stop_on_error=False,
    )
```

- 同一 Host 或 Manager 上的房间操作按房间排队。
  取消已提交的写操作后，用 `await host.wait()` 或 `await manager.wait()` 等待执行结束。
- 批量操作最多接受 1,024 个不重复的房间，按输入顺序返回结果，同一房间的操作按顺序执行。
  读取默认使用 `concurrency=8, stop_on_error=False`，写入默认使用 `concurrency=1, stop_on_error=True`。
  重试前先检查 `RoomOutcome.state` 和 `submitted`。
  SDK 不会自动重试结果为 `unknown` 的写操作。
  取消 Python 批量操作会抛出 `BatchCancelled`，最新结果在 `exc.results` 中。
- `GentlemanShutdown` 对空房立即保存停服，对有玩家的房间先公告倒计时。
  如果无法确认人数或首次公告失败，房间会保持开放。
- `LocalHost(command_timeout=...)` 只设置 systemctl 超时。
  单次游戏调用可用 `timeout` 覆盖默认超时。
- `manager.export(room_id, require_stopped=True)` 确认服务已停止并加锁读取。
  建议由调用端上传归档，避免将 S3/R2 凭据放在游戏节点。
  远程等待默认 900 秒，上限为 1,200 秒。
  每个服务最多接受 32 路并发连接，同时只允许一路导出，单次下载上限为 2 GiB。
