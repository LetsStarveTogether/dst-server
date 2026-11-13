# 饥荒联机版专用服务器

[English](README.md) · 简体中文 · [下载发行版](https://github.com/LetsStarveTogether/dst-server/releases)

用 Rust Agent 运行饥荒联机版房间，通过 CLI 或 Python 管理游戏、查看玩家活动。
每个房间使用一个容器，地表、洞穴等分片由同一个 Agent 管理。
按日程闭房期间，仍可通过本机 Unix socket 查询状态。

```mermaid
flowchart LR
    Manager["Rust / Python Manager"] -->|本机| Host
    Manager -->|RemoteHost · Cap'n Proto RPC + 双向 TLS| Node["host serve"]
    Node --> Host
    Host["Host 命令 / LocalHost"] -->|systemd + Podman| Agent
    Client["CLI / AgentClient"] <-->|Cap'n Proto RPC · Unix socket| Agent
    Agent <-->|命令和事件| Game["地表、洞穴等分片 · Lua"]
    Agent -->|标准输出| Journal["systemd journal"]
    Agent -->|可选 OTLP| Backend["遥测后端"]
```

## 离线生成地图

安装 CPython 3.15 版 wheel 即可使用 `dst-server` 命令。
默认的 Rust 引擎可以在未安装游戏、没有令牌的情况下生成生存世界。
用 `map generate` 同时生成两个分片，也可以 [按种子生成单张地图](docs/maps.md#vanilla-generation-in-rust)。

```sh
dst-server map generate-surface 694927 --output forest.png
```

## 开一个房间

宿主需要 Linux x86_64、systemd 和支持 Quadlet 的 Podman。
在 CPython 3.15 环境安装与游戏镜像同一发行版的 wheel。
本地编译 CLI 和配套镜像见 [源码构建说明](docs/deployment.md#build-from-source)。

示例在 `/srv/dst` 下创建 299 号房间，使用默认的地表（`Master`）和洞穴（`Caves`）分片，交给系统级服务运行。
用能管理系统 Quadlet 目录的账号执行，将 Klei 服务器令牌写入 `/run/secrets/dst_cluster_token`，首次开房前拉取镜像。

```sh
podman pull quay.io/wh2099/dst-server:latest
```

```python
import asyncio
from pathlib import Path

from dst_server import ClusterConfig, LocalHost, RoomSpec
from dst_server.config import DeploymentOptions

token = Path("/run/secrets/dst_cluster_token").read_text().strip()
room = RoomSpec(
    cluster=ClusterConfig(cluster_name="Forest 299", token=token),
    deployment=DeploymentOptions(volume_idmap="uids=0-1000-1;gids=0-1000-1"),
)
host = LocalHost("/srv/dst", "/etc/containers/systemd")
asyncio.run(host.create(299, room))
```

示例中的目录归 root 所有，卷映射允许容器内 UID/GID 为 1000 的游戏进程读写。
其他宿主请按目录实际归属调整映射。

```sh
dst-server host start 299
dst-server host status 299
dst-server call list_players --socket /srv/dst/299/.dst-agent.sock
```

## 日常操作

| 操作 | 命令 |
| --- | --- |
| 列出受管房间 | `dst-server host list` |
| 请求游戏存档 | `dst-server call save --socket /srv/dst/299/.dst-agent.sock` |
| 跟随房间日志 | `dst-server logs journal --unit dst-299.service --follow` |
| 导出游戏存档 | `dst-server archive export 299 --output room-299.7z` |
| 恢复前查看归档内容 | `dst-server archive import room-299.7z` |
| 查看游戏调用及参数 | `dst-server describe` 或 `dst-server describe --shard` |

如果需要 [完整恢复](docs/rooms.md#export-a-room)，请另行备份凭据、权限名单、本地 Mod 和服务状态。
离线改配置前先停服务。
通过 `host edit` 修改时，游戏原生配置和生成的 Quadlet 会一起更新。

```sh
dst-server host stop 299
dst-server host edit 299 --set '/cluster/settings/max_players=12'
dst-server host start 299
```

## 详细指南（英文）

- [SDK 接口索引](docs/sdk.md) 列出 Rust 和 Python 新旧入口的对应关系，并演示如何覆写默认值。
- [多机管理](docs/management.md) 介绍节点权限、房间部署、批量操作和存档下载。
- [地图操作与生成](docs/maps.md) 介绍离线出图、Rust 批量生成和带 Mod 的专服生成。
- [房间配置、SDK 和归档](docs/rooms.md) 涵盖模板、Mod、玩家管理和恢复存档。
- [玩法历史与遥测](docs/observability.md) 介绍如何选择采集事件、按玩家统计行为。
- [部署与维护](docs/deployment.md) 涵盖开闭房日程、自动恢复和现有房间的升级步骤。
- [开发与验证](docs/testing.md) 列出 Rust、Python、Lua 测试及隔离游戏服的演练方法。

[Steam 玩家组](https://steamcommunity.com/groups/lst99) · [Discord](https://discord.gg/4N3aeNsFt8)
