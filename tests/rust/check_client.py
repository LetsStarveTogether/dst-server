"""Check typed Agent calls against both scopes of the installed RPC registry."""

import asyncio
import sys
from pathlib import Path
from unittest.mock import AsyncMock, Mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _check_helpers import assert_raises
from dst_server import AgentClient, ClusterConfig, DstError, RoomSpec
from dst_server.client import ConfigChanges, VoteStatus, describe
from dst_server.config import ClusterSettings, Policy, ShardSettings
from dst_server.events import Subscription, SubscriptionBatch


async def check_scopes(client: AgentClient) -> None:
    # Record each route while the closed transport still validates its arguments.
    native = Mock(wraps=client._client)
    closed = AgentClient(native, command_timeout=0)
    names = {
        "status": "get_status",
        "read_configuration": "get_config",
        "configure": "replace_config",
        "edit_configuration": "edit_fields",
        "health": "get_health",
        "presence": "get_presence",
        "mods": "list_mods",
        "inventory": "get_inventory",
        "blocklist": "get_blocklist",
        "read_permissions": "get_permissions",
        "room": "get_room",
        "world": "get_world",
        "runtime": "get_runtime",
        "connected_shards": "get_connected_shards",
    }
    values = {
        "configuration": ClusterConfig(),
        "policy": Policy(),
        "changes": [("/cluster/settings/pvp", False)],
        "source": "return 0",
        "message": "notice",
        "paused": False,
        "day": 2,
        "session_id": "SESSION",
        "snapshot_id": 1,
        "userid": "KU_1",
        "enabled": False,
        "health": 0.0,
        "shard_id": "2",
        "x": 0.0,
        "y": 0.0,
        "z": 0.0,
        "item": "twigs",
        "command": "rollback",
        "starter_userid": "KU_1",
    }
    with assert_raises(DstError) as invalid:
        await closed.save()
    assert invalid.value.code == "invalid"
    for scope in ("room", "shard"):
        for method in describe(scope):
            name, schema = method["name"], method["arguments_schema"]
            keys = list(schema["required"])
            if "anyOf" in schema:
                keys += schema["anyOf"][0]["required"]
            args = {key: values[key] for key in keys}
            if name == "configure":
                args["source"] = args.pop("configuration")
            if scope == "shard":
                args["shard"] = "Caves"
            with assert_raises(DstError) as raised:
                await getattr(closed, names.get(name, name))(**args, timeout=2)
            assert raised.value.code == "transport", (scope, name, raised.value)
            sent = native.call.call_args
            assert sent.args[0] == name
            assert sent.kwargs == {
                "shard": args.get("shard"),
                "timeout": 2,
                "typed": True,
            }
            assert all(sent.args[1][key] == values[key] for key in keys)
    closed.command_timeout = None
    closed.snapshot_limit = 0
    with assert_raises(DstError) as invalid:
        await closed.list_snapshots(shard="Caves")
    assert invalid.value.code == "invalid"
    with assert_raises(DstError) as valid:
        await closed.list_snapshots(shard="Caves", limit=1, before=0)
    assert valid.value.code == "transport"


async def check_rpc(client: AgentClient) -> None:
    [player] = (await client.list_players())["Caves"]
    assert player.position is not None
    assert player.position.z == 3
    assert player.state is player.vitals is None
    with assert_raises(DstError) as player_error:
        await client.list_players(shard="Caves")
    assert player_error.value.code == "protocol"
    assert (await client.call("get_vote"))["extension"] == 7
    with assert_raises(DstError) as read:
        await client.get_vote()
    assert read.value.code == "protocol"
    with assert_raises(DstError) as mutation:
        await client.start_vote("kick", starter_userid="KU_1", target_userid="KU_2")
    assert mutation.value.code == "unknown"
    assert await client.start_vote("rollback", starter_userid="KU_1") == VoteStatus(
        enabled=False, current=None
    )
    with assert_raises(DstError) as timeout:
        await client.get_vote(timeout=True)
    assert timeout.value.code == "invalid"
    async with client.subscribe("events") as stream:
        with assert_raises(DstError) as negative:
            await stream.next(-1)
        assert negative.value.code == "invalid"
        for wrong in (ShardSettings(cluster_key="test"), Policy()):
            with assert_raises(DstError) as model:
                await client.patch_config(wrong)  # ty: ignore[invalid-argument-type]
            assert model.value.code == "invalid"
        changes = await client.patch_config(
            ClusterSettings(cluster_name=None, pvp=False)
        )
        assert changes == ConfigChanges([], False)
        [request] = (await stream.next()).records
        assert request["method"] == "edit_configuration"
        assert not request["arguments"]["unset"]
        assert dict(request["arguments"]["changes"]) == {
            "/cluster/settings/cluster_name": None,
            "/cluster/settings/pvp": False,
        }


async def check_iteration() -> None:
    pending = asyncio.Future()
    await Subscription(pending).close()
    assert pending.cancelled()

    native = AsyncMock()
    native.next.return_value = {
        "records": [{"uid": "last"}],
        "dropped": 3,
        "closed": True,
    }
    async with Subscription(asyncio.sleep(0, result=native)) as stream:
        assert [batch async for batch in stream] == [
            SubscriptionBatch([{"uid": "last"}], dropped=3, closed=True)
        ]
    native.next.assert_awaited_once()
    native.close.assert_awaited_once()

    native = AsyncMock()

    async def wait(_count: int) -> None:
        await asyncio.Future()

    native.next.side_effect = wait
    for stream in (
        Subscription(asyncio.Future()),
        await Subscription(asyncio.sleep(0, result=native)),
    ):
        reader = asyncio.create_task(anext(stream), eager_start=True)
        reader.cancel()
        with assert_raises(asyncio.CancelledError):
            await reader
        await stream.close()
        assert await anext(stream, None) is None
    native.close.assert_awaited_once()


if __name__ == "__main__":
    settings = {"settings": {"cluster_password": "test"}}
    room = RoomSpec.from_dict({"cluster": settings}).to_room(7)
    assert room.public_info().password_required
    with assert_raises(DstError) as typo:
        RoomSpec.from_dict({"cluser": settings})
    assert typo.value.code == "invalid"
    assert "cluser" in typo.value.message
    asyncio.run(check_iteration())
