"""Manage rooms on a remote node over mutually authenticated TLS."""

lazy from os import PathLike
lazy from typing import Unpack

from .host import _HostDefaults, _HostOperations
lazy from ._native import RemoteHost as _RemoteHost
lazy from .rooms import RoomInfo


class RemoteHost(_HostOperations["_RemoteHost"]):
    """Connect to one named host using a client certificate and private key."""

    def __init__(
        self,
        node: str,
        host: str,
        port: int,
        *,
        ca: str | PathLike[str],
        cert: str | PathLike[str],
        key: str | PathLike[str],
        server_name: str | None = None,
        connect_timeout: float | None = None,
        command_timeout: float | None = None,
        **defaults: Unpack[_HostDefaults],
    ) -> None:
        remote = _RemoteHost(
            node,
            host,
            port,
            ca=ca,
            cert=cert,
            key=key,
            server_name=server_name,
            connect_timeout=connect_timeout,
            command_timeout=command_timeout,
        )
        super().__init__(remote, remote.node, **defaults)

    async def deploy(self, number: int) -> RoomInfo:
        """Deploy the preset and credentials already configured on this node."""
        return RoomInfo.from_dict(await self._host.deploy(number))
