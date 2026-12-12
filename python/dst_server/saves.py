# ruff: file-ignore[private-member-access]
"""Read existing saves without importing or rewriting their files."""

from dataclasses import dataclass
from typing import Self
lazy from collections.abc import Mapping, Sequence
lazy from os import PathLike

from ._records import Record
lazy from . import _native, maps
lazy from .config import ClusterConfig

type Path = str | PathLike[str]


@dataclass(frozen=True, slots=True)
class SnapshotRef(Record):
    shard: str
    session: str
    snapshot_id: int


class Save:
    """A directory handle or an in-memory collection of native files."""

    __slots__ = ("_native",)

    def __init__(self, source: _native.Save) -> None:
        self._native = source

    @classmethod
    async def open(cls, source: Path) -> Self:
        """Open one dedicated room or client slot without reading its snapshots."""
        return cls(await _native.Save.open(source))

    @classmethod
    def from_files(cls, files: Mapping[str, bytes]) -> Self:
        """Open unpacked files keyed by their paths relative to the save root."""
        return cls(_native.Save.from_files(dict(files)))

    def config(self) -> ClusterConfig:
        return ClusterConfig._from_native(self._native.config())

    def has_worlds(self) -> bool:
        return self._native.has_worlds()

    def get_session(self, shard: str) -> str | None:
        return self._native.get_session(shard)

    def list_snapshots(self, shard: str) -> list[SnapshotRef]:
        """List numbered world files newest first. The head may still be in progress."""
        return [SnapshotRef(**item) for item in self._native.list_snapshots(shard)]

    async def read_map(
        self,
        shard: str,
        *,
        snapshot: int | None = None,
        fields: maps.MapFields | None = None,
    ) -> maps.MapView:
        """Read the latest complete map, or require the exact requested number."""
        return maps.MapView(
            await self._native.read_map(shard, snapshot=snapshot, fields=fields)
        )

    async def read_snapshot(
        self, selected: SnapshotRef, *, fields: maps.MapFields | None = None
    ) -> maps.MapView:
        return maps.MapView(
            await self._native.read_snapshot(selected.to_dict(), fields=fields)
        )

    async def export_snapshots(
        self, selected: Sequence[SnapshotRef], destination: Path
    ) -> None:
        await export_snapshots(self, selected, destination)


async def export_snapshots(
    source: Path | Save, selected: Sequence[SnapshotRef], destination: Path
) -> None:
    """Publish exact worlds and metadata. Cancellation waits for staging cleanup."""
    room = source._native if isinstance(source, Save) else source
    await maps._single(
        _native.start_export(room, [item.to_dict() for item in selected], destination)
    )


__all__ = ["Save", "SnapshotRef", "export_snapshots"]
