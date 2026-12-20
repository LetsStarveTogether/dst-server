# 饥荒联机版专用服务器

[English](README.md) · 简体中文 · [下载发行版](https://github.com/LetsStarveTogether/dst-server/releases)

通过 CLI 或 Rust、Python SDK 托管饥荒联机版房间、生成世界和查看存档。
每个房间在 systemd 管理的独立 Podman 容器中运行，由常驻 Agent 监管全部分片。
SDK 还提供玩法统计、本地游戏资产工具以及 Klei 和 Steam 查询客户端。

```mermaid
flowchart LR
    Manager["Rust / Python Manager"] -->|本机| Host["Host CLI / LocalHost"]
    Manager -->|RemoteHost · 双向 TLS| Node["host serve"] --> Host
    Host -->|systemd + Podman| Agent
    Client["CLI / AgentClient"] <-->|Unix socket| Agent
    Agent <-->|命令和事件| Game["地表 / 洞穴分片"]
    Agent -->|stdout| Journal["systemd journal"]
    Agent -->|可选 OTLP| Backend["遥测后端"]
```

## 安装

- Linux x86_64 上使用 CPython 3.15，运行 `pip install dst-server` 安装 Python SDK 和 CLI。
- 独立 CLI 可从 [GitHub Releases](https://github.com/LetsStarveTogether/dst-server/releases) 下载 `dst-server-linux-x86_64`。
  CLI 和 wheel 需要 glibc 2.36 或更高版本，归档和压缩库均已静态链接。
- 托管房间需用 `podman pull quay.io/wh2099/dst-server:latest` 拉取配套镜像。
- Rust 项目可引入 `dst-server`，也可单独使用 `dst-worldgen` 或 `dst-assets`。
  从源码构建 `dst-server` 需要 Rust 和用于构建 AWS-LC 的 C 工具链。
  归档编解码和 Cap'n Proto 协议生成均由 Cargo 使用 Rust 实现完成。

`just build` 构建并测试适用于本机的 wheel。
使用发布容器可导出发行版 CLI、manylinux wheel 和源码包。

```sh
podman build --target distributions --output type=local,dest=dist .
```

## 离线生成地图

内置 Rust 引擎无需安装游戏或准备令牌。

```sh
dst-server map generate-surface 694927 --output forest.png
```

## 启动房间

在 Linux x86_64 宿主机上安装 systemd 和支持 Quadlet 的 Podman。
将 Klei 令牌写入 `/run/secrets/dst_cluster_token`。

```python
import asyncio
from pathlib import Path

from dst_server import ClusterConfig, LocalHost, RoomSpec
from dst_server.config import DeploymentOptions

token = Path("/run/secrets/dst_cluster_token").read_text().strip()
spec = RoomSpec(
    cluster=ClusterConfig(cluster_name="Forest 299", token=token),
    # 目录属于 root 时，将容器内 UID/GID 1000 映射为宿主 root。
    deployment=DeploymentOptions(volume_idmap="uids=0-1000-1;gids=0-1000-1"),
)
asyncio.run(LocalHost("/srv/dst").create(room=299, source=spec))
```

```sh
dst-server host start 299
dst-server host status 299
dst-server call list_players --socket /srv/dst/299/.dst-agent.sock
```

## 文档与接口查询

用 `dst-server --help` 查看 CLI 命令，用 `dst-server describe` 查看 RPC 方法及参数。
加 `--shard` 查看分片调用。
仓库中提供 [Rust](tests/consumer/src/lib.rs) 和 [Python](tests/rust/consumer.py) SDK 调用示例。
在源码目录下运行 `just` 查看开发任务。

| 文档 | 内容范围 |
| --- | --- |
| [房间托管与多机管理](docs/hosting.zh-Hans.md) | Quadlet 部署、配置与归档边界、日程与自动恢复、mTLS 远程节点、批量操作与镜像构建 |
| [地图与世界生成](docs/maps.zh-Hans.md) | 分层出图、纯 Rust 离线生成、种子与地图搜索、带 Mod 专服生成 |
| [原生存档解析](docs/saves.zh-Hans.md) | 世界/玩家快照解析、实体查询与 `KLEI 1` / `KLEI 1D` 容器编解码 |
| [官方游戏资产与脚本](docs/assets.zh-Hans.md) | 配方、科技树、掉落、皮肤、KTEX/图集、骨骼动画、FMOD 音频（WAV/Opus）、`.po` 与脚本提取 |
| [可观测性与玩法历史](docs/observability.zh-Hans.md) | 玩家统计、房间活动、实时订阅、历史完整性与 OTLP/Netdata 导出 |

[Steam 玩家组](https://steamcommunity.com/groups/lst99) · [Discord](https://discord.gg/4N3aeNsFt8)
