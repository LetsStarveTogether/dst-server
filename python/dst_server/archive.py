# ruff: file-ignore[private-member-access]
"""Native room imports, exports in memory and cancellable S3 uploads."""

from dataclasses import dataclass
from typing import BinaryIO, Literal, Protocol, Self, TypedDict, Unpack, cast
lazy from asyncio import CancelledError
lazy from os import PathLike

from ._records import Record
lazy from ._cleanup import finish
lazy from ._native import ClusterArchive as _Archive
lazy from ._native import ImportedCluster as _ImportedCluster
lazy from ._native import export_archive as _export_archive
lazy from ._native import import_archive as _import_archive
lazy from .config import ClusterConfig
lazy from .rooms import RoomStore

type Path = str | PathLike[str]
type ImportLevel = Literal["data", "runtime", "all"]


class SecretValue(Protocol):
    def get_secret_value(self) -> str: ...


def _secret(value: str | SecretValue | None) -> str | None:
    if value is None or isinstance(value, str):
        return value
    return value.get_secret_value()


@dataclass(frozen=True, slots=True)
class ArchiveUploadResult(Record):
    key: str
    url: str | None


class ClusterArchive:
    """A native archive with an independent, seekable binary stream."""

    __slots__ = ("_archive",)

    def __init__(self, filename: str, stream: BinaryIO) -> None:
        self._archive = _Archive(filename, stream)

    @classmethod
    def _from_native(cls, archive: _Archive) -> Self:
        result = cls.__new__(cls)
        result._archive = archive
        return result

    @property
    def filename(self) -> str:
        return self._archive.filename

    @property
    def stream(self) -> BinaryIO:
        return cast("BinaryIO", self._archive.stream)

    async def save(self, path: str | PathLike[str]) -> None:
        """Write a new file without replacing an existing one."""
        await self._archive.save(path)

    async def upload(
        self,
        *,
        bucket: str | None = None,
        endpoint: str | None = None,
        proxy: str | None = None,
        region: str | None = None,
        access_key_id: str | SecretValue | None = None,
        secret_access_key: str | SecretValue | None = None,
        session_token: str | SecretValue | None = None,
        object_prefix: str = "",
        url_prefix: str | None = None,
    ) -> ArchiveUploadResult:
        """Await cleanup on cancellation. CancelledError notes any committed key."""
        upload = self._archive.start_upload(
            bucket=bucket,
            endpoint=endpoint,
            proxy=proxy,
            region=region,
            access_key_id=_secret(access_key_id),
            secret_access_key=_secret(secret_access_key),
            session_token=_secret(session_token),
            object_prefix=object_prefix,
            url_prefix=url_prefix,
        )
        try:
            return ArchiveUploadResult(**await upload.wait())
        except CancelledError as error:
            key = await finish(upload.cancel(), propagating=True)
            if key is not None:
                error.add_note(f"archive upload committed as {key!r}")
            raise

    def close(self) -> None:
        self._archive.close()

    def __enter__(self) -> Self:
        return self

    def __exit__(self, *_: object) -> None:
        self.close()


async def export(
    rooms: RoomStore,
    number: int,
    *,
    configuration: ClusterConfig | None = None,
    archive_root: str | None = None,
    client_compatible: bool = False,
    compression_level: int | None = None,
) -> ClusterArchive:
    """Export to memory. archive_root names the directory inside the archive."""
    return ClusterArchive._from_native(
        await _export_archive(
            rooms,
            number,
            options={
                "configuration": None
                if configuration is None
                else configuration._native,
                "archive_root": archive_root,
                "client_compatible": client_compatible,
            },
            compression_level=compression_level,
        )
    )


class ImportedCluster:
    """An explicitly normalized import, held in memory until saved or restored."""

    __slots__ = ("_native",)

    def __init__(self, imported: _ImportedCluster) -> None:
        self._native = imported

    def config(self) -> ClusterConfig:
        return ClusterConfig._from_native(self._native.config())

    @property
    def files(self) -> list[str]:
        return self._native.files

    def read_file(self, path: Path) -> bytes:
        return self._native.read_file(path)

    async def save(self, destination: Path) -> None:
        """Create a new room. An existing destination is never replaced."""
        await self._native.save(destination)

    async def restore(
        self, destination: Path, *, level: ImportLevel = "runtime"
    ) -> ClusterConfig:
        """Restore a stopped room while retaining its access restrictions."""
        return ClusterConfig._from_native(
            await self._native.restore(destination, level=level)
        )


async def import_cluster(
    source: Path | ClusterArchive,
) -> ImportedCluster:
    """Convert an archive or directory to a new server configuration in memory."""
    return ImportedCluster(
        await _import_archive(
            source._archive if isinstance(source, ClusterArchive) else source
        )
    )


async def restore(
    source: Path | ClusterArchive | ImportedCluster,
    destination: Path,
    *,
    level: ImportLevel = "runtime",
) -> ClusterConfig:
    """Restore progress and optional settings after stopping the Agent and games."""
    imported = (
        source if isinstance(source, ImportedCluster) else await import_cluster(source)
    )
    return await imported.restore(destination, level=level)


class UploadOptions(TypedDict, total=False):
    bucket: str | None
    endpoint: str | None
    proxy: str | None
    region: str | None
    access_key_id: str | SecretValue | None
    secret_access_key: str | SecretValue | None
    session_token: str | SecretValue | None
    object_prefix: str
    url_prefix: str | None


async def upload(
    archive: ClusterArchive, **options: Unpack[UploadOptions]
) -> ArchiveUploadResult:
    return await archive.upload(**options)


__all__ = [
    "ArchiveUploadResult",
    "ClusterArchive",
    "ImportLevel",
    "ImportedCluster",
    "SecretValue",
    "UploadOptions",
    "export",
    "import_cluster",
    "restore",
    "upload",
]
