"""Manage rooms on a remote node over mutually authenticated TLS."""

lazy from os import PathLike

from .host import _HostOperations
lazy from ._native import RemoteHost as _RemoteHost
lazy from .identity import validate_node
lazy from .settings import RoomInfo


class RemoteHost(_HostOperations["_RemoteHost"]):
    """Connect to one named host using a client certificate and private key."""

    __slots__ = ()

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
        timeout: float = 1300.0,
    ) -> None:
        validate_node(node)
        self._host = _RemoteHost(
            node,
            host,
            port,
            ca=ca,
            cert=cert,
            key=key,
            server_name=server_name,
            timeout=timeout,
        )

    @property
    def node(self) -> str:
        return self._host.node

    async def deploy(self, number: int) -> RoomInfo:
        return await self._host.deploy(number)
