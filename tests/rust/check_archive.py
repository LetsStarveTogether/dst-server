"""Exercise archive streams in memory, room exports and awaited S3 cleanup."""

# Addresses, programs and credentials below belong to disposable local fixtures.
# ruff: file-ignore[hardcoded-password-string, hardcoded-password-argument]

import asyncio
import os
import sys
import tempfile
from io import BytesIO
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _check_helpers import (
    SAVED_WORLD,
    assert_raises,
    fake_s3_server,
)
from dst_server import ClusterConfig, DstError, maps
from dst_server.archive import (
    ArchiveUploadResult,
    ClusterArchive,
    ImportedCluster,
    export,
    import_cluster,
    restore,
    upload,
)
from dst_server.config import LevelDataOverride
from dst_server.rooms import Catalog, Room, RoomStore
from dst_server.saves import Save, SnapshotRef

SHARD_INDEX = (
    b'KLEI     1 return {session_id="0123456789ABCDEF",server={},world={options={'
    b'id="SURVIVAL_TOGETHER",name="World",desc="",location="forest",overrides={task_set="default"}}}}'
)


async def check_export(directory: Path) -> None:
    root = directory / "rooms"
    rooms = RoomStore(root)
    rooms.save(
        Room(
            number=3,
            cluster=Catalog.lst().build_template(
                "pure_survival", number=3, token="archive-fixture-token"
            ),
        )
    )
    token = (root / "003/cluster_token.txt").read_bytes()
    replacement = ClusterConfig.from_dir(root / "003")
    assert not Save.from_files(replacement.to_files()).has_worlds()
    replacement.settings.cluster_name = "Share fixture"
    replacement.settings.cluster_password = "private-password"
    with await export(
        rooms, 3, archive_root="shared", configuration=replacement
    ) as archive:
        assert archive.filename.startswith("DST-shared-")
        assert archive.stream.seekable()
        contents = archive.stream.read()
        assert contents.startswith(b"7z\xbc\xaf\x27\x1c")
        output = directory / "saved.7z"
        await archive.save(output)
        assert output.read_bytes() == contents
        await check_import(directory, archive, output, len(contents))
        with assert_raises(DstError, message="existing archive was overwritten"):
            await archive.save(output)
    assert archive.stream.closed
    with (
        assert_raises(DstError, match="master session"),
        await export(rooms, 3, client_compatible=True),
    ):
        pass
    assert (root / "003/cluster_token.txt").read_bytes() == token


async def check_import(
    directory: Path, archive: ClusterArchive, output: Path, length: int
) -> None:
    restored = directory / "restored-memory"
    imported = await import_cluster(archive)
    config = imported.config()
    assert config.settings.cluster_name == "Share fixture"
    assert b"cluster_password" not in imported.read_file("cluster.ini")
    assert not restored.exists()
    assert "cluster.ini" in imported.files
    key = config.settings.cluster_key
    assert isinstance(key, str)
    assert key in imported.read_file("cluster.ini").decode()
    assert await imported.save(restored) is None
    assert isinstance(config, ClusterConfig)
    assert config.token == ""
    assert (restored / "cluster_token.txt").read_bytes() == b""
    assert (restored / "cluster.ini").is_file()
    assert archive.stream.tell() == length
    for source in (output, restored):
        parsed = await import_cluster(source)
        assert isinstance(parsed.config(), ClusterConfig)
        assert parsed.config().settings.cluster_key != key
    assert imported.read_file("cluster.ini") == (restored / "cluster.ini").read_bytes()
    # Both saves must be able to create the same missing parent.
    targets = [directory / "batch" / name for name in ("first", "second")]
    await asyncio.gather(*(imported.save(path) for path in targets))
    for path in targets:
        assert (path / "cluster.ini").read_bytes() == imported.read_file("cluster.ini")
    with assert_raises(DstError, message="read_file accepted a missing path"):
        imported.read_file("../cluster.ini")
    with assert_raises(
        DstError,
        match="already exists",
        message="existing import destination was replaced",
    ):
        await imported.save(restored)


async def check_open(directory: Path, index: str) -> None:
    root = directory / "client"
    session = "Master/save/session/0123456789ABCDEF"
    files = {
        "Master/save/shardindex": index.encode(),
        f"{session}/0000000001": SAVED_WORLD,
        f"{session}/0000000001.meta": b"original-meta",
        f"{session}/0000000002": b"return {",
        f"{session}/A7K1NP32JUC8/savelocation": b"location\x00\xff",
    }
    for name, value in files.items():
        path = root / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(value)
    for config in (
        ClusterConfig.from_dir(root, world_kinds={}),
        ClusterConfig.from_dir(root, level_kinds={"Master": "forest"}),
    ):
        assert config.settings.cluster_password == "client-password"
        assert config.shards["Master"].settings.encode_user_path is True
        level = config.shards["Master"].level
        assert isinstance(level, LevelDataOverride)
        assert level.location == "forest"
    for number, save in enumerate([await Save.open(root), Save.from_files(files)]):
        config = save.config()
        assert config.shards["Master"].settings.encode_user_path is True
        assert config.settings.cluster_password == "client-password"
        assert config.settings.steam_group_id == 123
        assert "client-password" not in repr(config)
        assert save.has_worlds()
        assert save.active_session("Master") == "0123456789ABCDEF"
        latest, complete = save.list_snapshots("Master")
        assert complete == SnapshotRef("Master", "0123456789ABCDEF", 1)
        assert latest.snapshot_id == 2
        assert (await save.read_map("Master")).origin.snapshot_id == 1
        assert (await maps.read(save, shard="Master")).origin.snapshot_id == 1
        with assert_raises(DstError, match="incomplete"):
            await save.read_map("Master", snapshot=2)
        assert (await save.read_snapshot(complete)).origin.session == complete.session
        target = directory / f"selected-{number}"
        await save.export_snapshots([complete], target)
        assert (target / session / "0000000001").read_bytes() == SAVED_WORLD
        assert (target / session / "0000000001.meta").read_bytes() == b"original-meta"
    assert (await maps.read(root, shard="Master")).origin.snapshot_id == 1
    assert all((root / name).read_bytes() == value for name, value in files.items())


async def check_client_import(directory: Path) -> None:
    from zipfile import ZipFile

    source = directory / "client.zip"
    index = (
        'KLEI     1 return {session_id="0123456789ABCDEF",version=5,'
        'server={name="Client fixture",server_language="zh",'
        'password="client-password",privacy_type=3,clan={id="123",only=true},'
        "encode_user_path=true,online_mode=false},"
        'world={options={id="SURVIVAL_TOGETHER",name="World",desc="",location="forest",overrides={task_set="default"}}},'
        'enabled_mods={["workshop-123"]={enabled=true}}}'
    )
    await check_open(directory, index)
    with ZipFile(source, "w") as archive:
        archive.writestr("Cluster_9/Master/save/shardindex", index)
        archive.writestr(
            "Cluster_9/Master/save/session/0123456789ABCDEF/0000000001",
            SAVED_WORLD,
        )
        archive.writestr(
            "Cluster_9/Master/save/session/0123456789ABCDEF/A7K1NP32JUC8/0000000001",
            b"player\x00\xff",
        )
        archive.writestr("Cluster_9/Master/save/server_temp/cache", b"discard")
    destination = directory / "client-import"
    imported = await import_cluster(source)
    config = imported.config()
    assert not destination.exists()
    await imported.save(destination)
    assert config.settings.cluster_name == "Client fixture"
    assert (
        "client-password" not in imported.read_file("Master/save/shardindex").decode()
    )
    assert config.settings.cluster_language == "zh"
    shard = config.shards["Master"]
    assert shard.settings.name == "Master"
    assert shard.settings.encode_user_path is False
    assert (
        destination / "Master/save/session/0123456789ABCDEF/0000000001"
    ).read_bytes() == SAVED_WORLD
    assert (
        destination / "Master/save/session/0123456789ABCDEF/KU_WRv6AVc8_/0000000001"
    ).read_bytes() == b"player\x00\xff"
    assert not (destination / "Master/save/server_temp").exists()
    assert "123" in (destination / "mods/dedicated_server_mods_setup.lua").read_text()
    (destination / "cluster.ini").write_text(
        "[NETWORK]\ncluster_language = en\ncluster_password = target-password\n"
        "[STEAM]\nsteam_group_id = 456\nsteam_group_only = true\n"
        "steam_group_admins = true\n"
    )
    restored = await import_cluster(destination)
    assert restored.config().settings.cluster_language == "en"
    await check_apply(imported, destination)


async def check_apply(imported: ImportedCluster, destination: Path) -> None:
    (destination / "cluster_token.txt").write_text("keep-token")
    overrides = destination / "Master/modoverrides.lua"
    overrides.write_text("return {}\n")
    applied = await imported.restore(destination, level="data")
    assert applied.settings.cluster_language == "en"
    assert overrides.read_text() == "return {}\n"
    applied = await imported.restore(destination)
    assert applied.settings.cluster_language == "en"
    assert overrides.read_bytes() == imported.read_file("Master/modoverrides.lua")
    applied = await restore(imported, destination, level="all")
    assert applied.settings.cluster_language == "zh"
    saved = ClusterConfig.from_dir(destination)
    for config in (applied, saved):
        assert config.settings.cluster_password == "target-password"
        assert config.settings.steam_group_id == 456
        assert config.settings.steam_group_only is True
        assert config.settings.steam_group_admins is True
    assert (destination / "cluster_token.txt").read_text() == "keep-token"
    with assert_raises(
        DstError,
        match="level must be",
        message="invalid import level was accepted",
    ):
        await imported.restore(destination, level="invalid")  # ty: ignore[invalid-argument-type]
    from zipfile import ZipFile

    partial_path = destination.parent / "partial.zip"
    with ZipFile(partial_path, "w") as archive:
        archive.writestr("Master/server.ini", "[SHARD]\nis_master = true\n")
        archive.writestr("Master/save/recipebook", b"recipe progress")
    partial = await import_cluster(partial_path)
    world = destination / "Master/save/session/0123456789ABCDEF/0000000001"
    before = world.read_bytes()
    with assert_raises(
        DstError,
        match="no game saves",
        message="standalone recipe progress replaced an existing world",
    ):
        await partial.restore(destination)
    assert world.read_bytes() == before
    await check_apply_acl(imported, destination.parent)


async def check_apply_acl(imported: ImportedCluster, directory: Path) -> None:
    import struct

    # Linux POSIX ACL entries: owner, owning group, optional mask, others.
    acls = {
        name: struct.pack("<I", 2)
        + b"".join(struct.pack("<HHI", tag, mode, 0xFFFFFFFF) for tag, mode in entries)
        for name, entries in [
            ("system.posix_acl_access", [(1, 7), (4, 0), (16, 5), (32, 0)]),
            ("system.posix_acl_default", [(1, 7), (4, 0), (32, 0)]),
        ]
    }
    target = directory / "acl-room"
    await imported.save(target)
    cache = target / "mods/cache"
    cache.mkdir()
    token = target / "cluster_token.txt"
    token.write_bytes(b"keep-acl-fixture-token")
    token.chmod(0o640)
    inode = token.stat().st_ino
    for path in [target, cache]:
        for name, value in acls.items():
            os.setxattr(path, name, value)
    await imported.restore(target, level="data")
    for path in [target, cache]:
        for name, value in acls.items():
            assert os.getxattr(path, name) == value
        created = path / "new-file"
        created.write_bytes(b"private fixture")
        assert created.stat().st_mode & 0o777 == 0o600
    assert token.stat().st_ino == inode
    assert token.read_bytes() == b"keep-acl-fixture-token"

    parent = directory / "acl-parent"
    parent.mkdir()
    os.setxattr(parent, "system.posix_acl_default", acls["system.posix_acl_access"])
    target = parent / "room"
    await imported.save(target)
    for name in acls:
        os.removexattr(target, name)
    mode = target.stat().st_mode
    await imported.restore(target, level="data")
    assert target.stat().st_mode == mode
    assert acls.keys().isdisjoint(os.listxattr(target))


async def check_formats(directory: Path) -> None:
    import bz2
    import gzip
    import lzma
    import tarfile
    from compression import zstd
    from zipfile import (
        ZIP_BZIP2,
        ZIP_DEFLATED,
        ZIP_LZMA,
        ZIP_STORED,
        ZIP_ZSTANDARD,
        ZipFile,
    )

    session = "Master/save/session/0123456789ABCDEF"
    entries = {
        "cluster.ini": b"[NETWORK]\ncluster_name = Format fixture\n",
        "Master/server.ini": b"[SHARD]\nis_master = true\n",
        "Master/save/shardindex": SHARD_INDEX,
        f"{session}/0000000001": SAVED_WORLD,
        f"{session}/世界.meta": b"metadata\x00\xff",
    }
    stream = BytesIO()
    methods = (ZIP_STORED, ZIP_BZIP2, ZIP_LZMA, ZIP_DEFLATED, ZIP_ZSTANDARD)
    with ZipFile(stream, "w") as writer:
        for (name, data), method in zip(entries.items(), methods, strict=True):
            writer.writestr(f"Room/{name}", data, compress_type=method)
        writer.writestr("Room/cache", b"cache", compress_type=ZIP_ZSTANDARD)
        crc = writer.getinfo("Room/cache").CRC.to_bytes(4, "little")
    zipped = stream.getvalue()

    stream = BytesIO()
    with tarfile.open(fileobj=stream, mode="w") as writer:
        for name, data in entries.items():
            info = tarfile.TarInfo(f"./Room/{name}")
            info.size = len(data)
            writer.addfile(info, BytesIO(data))
    tar = stream.getvalue()
    compressed = gzip.compress(tar)

    path = directory / "no_extension"
    for data in (
        zipped,
        tar,
        compressed,
        bz2.compress(tar),
        lzma.compress(tar),
        zstd.compress(tar),
        b"\x50\x2a\x4d\x18" + bytes(4) + zstd.compress(tar),  # Skippable Zstd frame.
    ):
        with ClusterArchive("unknown.bin", BytesIO(data)) as source:
            imported = await import_cluster(source)
        assert imported.read_file(f"{session}/世界.meta") == b"metadata\x00\xff"
        path.write_bytes(data)
        assert (await maps.read(path, shard="Master")).origin.snapshot_id == 1

    # Corrupt only the checksum of an unrelated entry, in both ZIP headers.
    assert zipped.count(crc) == 2
    path.write_bytes(zipped.replace(crc, bytes(4)))
    assert (await maps.read(path, shard="Master")).origin.snapshot_id == 1
    with assert_raises(DstError, match="CRC"):
        await import_cluster(path)

    stream = BytesIO()
    with tarfile.open(fileobj=stream, mode="w") as writer:
        link = tarfile.TarInfo(f"{session}/link")
        link.type = tarfile.SYMTYPE
        link.linkname = "/etc/passwd"
        writer.addfile(link)
    with (
        ClusterArchive("links.tar", stream) as source,
        assert_raises(DstError, match="links"),
    ):
        await import_cluster(source)

    corrupt = bytearray(compressed)
    corrupt[-8] ^= 1  # Damage the gzip CRC, leaving the TAR payload intact.
    for data in (compressed[:-1], bytes(corrupt)):
        with (
            ClusterArchive("damaged.tar.gz", BytesIO(data)) as source,
            assert_raises(DstError),
        ):
            await import_cluster(source)


class Secret:
    def __init__(self, value: str) -> None:
        self.value = value

    def get_secret_value(self) -> str:
        return self.value


async def check_upload() -> None:
    # The ZIP signature takes precedence over a misleading .7z filename.
    payload = b"PK\x03\x04" + b"binary archive\0\xff" * 1024
    with fake_s3_server() as s3:
        environment = {
            "AWS_ALLOW_HTTP": "true",
            "AWS_BUCKET_NAME": "environment-bucket",
            "AWS_ENDPOINT_URL_S3": s3.endpoint,
            "AWS_ACCESS_KEY_ID": "environment-key",
            "AWS_SECRET_ACCESS_KEY": "environment-secret",
            "AWS_SESSION_TOKEN": "environment-token",
            "AWS_REGION": "environment-region",
            "AWS_PROXY_EXCLUDES": "store.invalid",
            "NO_PROXY": "127.0.0.1",
            "no_proxy": "127.0.0.1",
        }
        with patch.dict(os.environ, environment), BytesIO(payload) as source:
            with ClusterArchive("room.7z", source) as archive:
                assert archive.stream.read(3) == payload[:3]
                result = await upload(
                    archive,
                    object_prefix="shared/",
                    url_prefix="https://assets.invalid/",
                )
                assert result == ArchiveUploadResult(
                    "shared/room.7z", "https://assets.invalid/room.7z"
                )
                assert s3.parts[-1] == payload
                assert archive.stream.tell() == 3
                path, authorization, token, content_type = s3.requests[-2]
                assert path.startswith("/environment-bucket/shared/room.7z?")
                assert "Credential=environment-key/" in authorization
                assert "/environment-region/s3/" in authorization
                assert token == "environment-token"
                assert content_type == "application/zip"

                await archive.upload(endpoint="http://store.invalid", proxy=s3.endpoint)
                assert s3.requests[-2][0].startswith(
                    "http://store.invalid/environment-bucket/"
                )

                with patch.dict(
                    os.environ,
                    {
                        "AWS_ENDPOINT_URL_S3": "http://127.0.0.1:1",
                        "AWS_PROXY_URL": "http://127.0.0.1:1",
                        "AWS_PROXY_CA_CERTIFICATE": (
                            "-----BEGIN CERTIFICATE-----\n!\n-----END CERTIFICATE-----"
                        ),
                    },
                ):
                    result = await archive.upload(
                        bucket="explicit-bucket",
                        endpoint=s3.endpoint,
                        proxy="direct",
                        region="explicit-region",
                        access_key_id=Secret("explicit-key"),
                        secret_access_key=Secret("explicit-secret"),
                        session_token=Secret("explicit-token"),
                    )
                assert result == ArchiveUploadResult("room.7z", None)
                path, authorization, token, _ = s3.requests[-2]
                assert path.startswith("/explicit-bucket/room.7z?")
                assert "Credential=explicit-key/" in authorization
                assert "/explicit-region/s3/" in authorization
                assert token == "explicit-token"
                assert s3.parts[-1] == payload

                for stage, status, error, message in (
                    ("complete", 204, asyncio.CancelledError, "first cancellation"),
                    ("part", 204, asyncio.CancelledError, "first cancellation"),
                    ("part", 403, DstError, "multipart abort failed"),
                ):
                    s3.pause_at = stage
                    s3.abort_status = status
                    s3.receiving.clear()
                    s3.release.clear()
                    s3.aborted.clear()
                    task = asyncio.create_task(
                        archive.upload(
                            object_prefix="shared/",
                            url_prefix="https://assets.invalid/",
                        )
                    )
                    assert await asyncio.to_thread(s3.receiving.wait, 10)
                    task.cancel("first cancellation")
                    await asyncio.sleep(0)
                    task.cancel("second cancellation")
                    await asyncio.sleep(0.05)
                    assert not task.done(), "cancellation returned before S3 replied"
                    s3.release.set()
                    with assert_raises(error, match=message) as raised:
                        await task
                    if stage == "complete":
                        assert not s3.aborted.is_set()
                        assert raised.value.__notes__ == [
                            "archive upload committed as 'shared/room.7z'"
                        ]
                    else:
                        assert s3.aborted.is_set()
            assert archive.stream.closed
            assert not source.closed


async def main() -> None:
    with tempfile.TemporaryDirectory() as temporary:
        await check_export(Path(temporary))
        await check_client_import(Path(temporary))
        await check_formats(Path(temporary))
    await check_upload()


if __name__ == "__main__":
    asyncio.run(main())
