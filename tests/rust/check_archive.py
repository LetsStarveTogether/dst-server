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
from dst_server.archive import (
    ArchiveUploadResult,
    ClusterArchive,
    ImportedCluster,
    export_cluster,
    import_cluster,
)
from dst_server.settings import Room, RoomStore, build_template

SHARD_INDEX = (
    b'KLEI     1 return {session_id="0123456789ABCDEF",server={},world={options={'
    b'id="SURVIVAL_TOGETHER",name="World",desc="",location="forest",overrides={task_set="default"}}}}'
)


async def check_export(directory: Path) -> None:
    root = directory / "rooms"
    rooms = RoomStore(root)
    rooms.save(
        Room({
            "number": 3,
            "cluster": build_template(
                "pure_survival", number=3, token="archive-fixture-token"
            ).dump(secrets=True),
        })
    )
    token = (root / "003/cluster_token.txt").read_bytes()
    async with export_cluster(rooms, 3, room_id="shared") as archive:
        assert archive.filename.startswith("DST-shared-")
        assert archive.stream.seekable()
        contents = archive.stream.read()
        assert contents.startswith(b"7z\xbc\xaf\x27\x1c")
        output = directory / "saved.7z"
        await archive.save(output)
        assert output.read_bytes() == contents
        await check_import(directory, archive, output, len(contents))
        with assert_raises(FileExistsError, message="existing archive was overwritten"):
            await archive.save(output)
    assert archive.stream.closed
    with assert_raises(ValueError, match="master session"):
        async with export_cluster(rooms, 3, client_compatible=True):
            pass
    assert (root / "003/cluster_token.txt").read_bytes() == token


async def check_import(
    directory: Path, archive: ClusterArchive, output: Path, length: int
) -> None:
    restored = directory / "restored-memory"
    imported = await import_cluster(archive)
    config = imported.configuration
    assert not restored.exists()
    assert "cluster.ini" in imported.files
    key = config.dump(defaults=True, secrets=True)["settings"]["cluster_key"]
    assert key in imported.read_file("cluster.ini").decode()
    assert await imported.save(restored) is None
    assert config.model == "ClusterConfig"
    assert config.dump(defaults=True, secrets=True)["token"] == ""
    assert (restored / "cluster_token.txt").read_bytes() == b""
    assert (restored / "cluster.ini").is_file()
    assert archive.stream.tell() == length
    for source in (output, restored):
        parsed = await import_cluster(source)
        assert parsed.configuration.model == "ClusterConfig"
        assert (
            parsed.configuration.dump(defaults=True, secrets=True)["settings"][
                "cluster_key"
            ]
            != key
        )
    assert imported.read_file("cluster.ini") == (restored / "cluster.ini").read_bytes()
    # Both saves must be able to create the same missing parent.
    targets = [directory / "batch" / name for name in ("first", "second")]
    await asyncio.gather(*(imported.save(path) for path in targets))
    for path in targets:
        assert (path / "cluster.ini").read_bytes() == imported.read_file("cluster.ini")
    with assert_raises(KeyError, message="read_file accepted a missing path"):
        imported.read_file("../cluster.ini")
    with assert_raises(
        ValueError,
        match="already exists",
        message="existing import destination was replaced",
    ):
        await imported.save(restored)


async def check_client_import(directory: Path) -> None:
    from zipfile import ZipFile

    source = directory / "client.zip"
    index = (
        'KLEI     1 return {session_id="0123456789ABCDEF",version=5,'
        'server={name="Client fixture",server_language="zh",'
        "encode_user_path=true,online_mode=false},"
        'world={options={id="SURVIVAL_TOGETHER",name="World",desc="",location="forest",overrides={task_set="default"}}},'
        'enabled_mods={["workshop-123"]={enabled=true}}}'
    )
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
    config = imported.configuration
    assert not destination.exists()
    await imported.save(destination)
    assert config.dump(defaults=True)["settings"]["cluster_name"] == "Client fixture"
    assert config.dump(defaults=True)["settings"]["cluster_language"] == "zh"
    shard = config.dump(defaults=True)["shards"]["Master"]
    assert shard["settings"]["name"] == "Master"
    assert shard["settings"]["encode_user_path"] is False
    assert (
        destination / "Master/save/session/0123456789ABCDEF/0000000001"
    ).read_bytes() == SAVED_WORLD
    assert (
        destination / "Master/save/session/0123456789ABCDEF/KU_WRv6AVc8_/0000000001"
    ).read_bytes() == b"player\x00\xff"
    assert not (destination / "Master/save/server_temp").exists()
    assert "123" in (destination / "mods/dedicated_server_mods_setup.lua").read_text()
    (destination / "cluster.ini").write_text("[NETWORK]\ncluster_language = en\n")
    restored = await import_cluster(destination)
    assert (
        restored.configuration.dump(defaults=True)["settings"]["cluster_language"]
        == "en"
    )
    await check_apply(imported, destination)


async def check_apply(imported: ImportedCluster, destination: Path) -> None:
    (destination / "cluster_token.txt").write_text("keep-token")
    overrides = destination / "Master/modoverrides.lua"
    overrides.write_text("return {}\n")
    applied = await imported.apply(destination, level="data")
    assert applied.dump(defaults=True)["settings"]["cluster_language"] == "en"
    assert overrides.read_text() == "return {}\n"
    applied = await imported.apply(destination)
    assert applied.dump(defaults=True)["settings"]["cluster_language"] == "en"
    assert overrides.read_bytes() == imported.read_file("Master/modoverrides.lua")
    applied = await imported.apply(destination, level="all")
    assert applied.dump(defaults=True)["settings"]["cluster_language"] == "zh"
    assert (destination / "cluster_token.txt").read_text() == "keep-token"
    with assert_raises(
        ValueError,
        match="level must be",
        message="invalid import level was accepted",
    ):
        await imported.apply(destination, level="invalid")
    from zipfile import ZipFile

    partial_path = destination.parent / "partial.zip"
    with ZipFile(partial_path, "w") as archive:
        archive.writestr("Master/server.ini", "[SHARD]\nis_master = true\n")
        archive.writestr("Master/save/recipebook", b"recipe progress")
    partial = await import_cluster(partial_path)
    world = destination / "Master/save/session/0123456789ABCDEF/0000000001"
    before = world.read_bytes()
    with assert_raises(
        ValueError,
        match="no game saves",
        message="standalone recipe progress replaced an existing world",
    ):
        await partial.apply(destination)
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
    await imported.apply(target, level="data")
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
    await imported.apply(target, level="data")
    assert target.stat().st_mode == mode
    assert acls.keys().isdisjoint(os.listxattr(target))


async def check_formats() -> None:
    import gzip
    import tarfile
    from zipfile import ZIP_DEFLATED, ZipFile

    session = "Master/save/session/0123456789ABCDEF"
    entries = {
        "cluster.ini": b"[NETWORK]\ncluster_name = Format fixture\n",
        "Master/server.ini": b"[SHARD]\nis_master = true\n",
        "Master/save/shardindex": SHARD_INDEX,
        f"{session}/0000000001": SAVED_WORLD,
        f"{session}/世界.meta": b"metadata\x00\xff",
    }
    stream = BytesIO()
    with ZipFile(stream, "w", compression=ZIP_DEFLATED) as writer:
        for name, data in entries.items():
            writer.writestr(f"Room/{name}", data)
    zipped = stream.getvalue()

    stream = BytesIO()
    with tarfile.open(fileobj=stream, mode="w") as writer:
        for name, data in entries.items():
            info = tarfile.TarInfo(f"./Room/{name}")
            info.size = len(data)
            writer.addfile(info, BytesIO(data))
    compressed = gzip.compress(stream.getvalue())

    for data in (zipped, compressed):
        with ClusterArchive("unknown.bin", BytesIO(data)) as source:
            imported = await import_cluster(source)
        assert imported.read_file(f"{session}/世界.meta") == b"metadata\x00\xff"

    stream = BytesIO()
    with tarfile.open(fileobj=stream, mode="w") as writer:
        link = tarfile.TarInfo(f"{session}/link")
        link.type = tarfile.SYMTYPE
        link.linkname = "/etc/passwd"
        writer.addfile(link)
    with (
        ClusterArchive("links.tar", stream) as source,
        assert_raises(ValueError, match="links"),
    ):
        await import_cluster(source)

    corrupt = bytearray(compressed)
    corrupt[-8] ^= 1  # Damage the gzip CRC, leaving the TAR payload intact.
    for data in (compressed[:-1], bytes(corrupt)):
        with (
            ClusterArchive("damaged.tar.gz", BytesIO(data)) as source,
            assert_raises((ValueError, OSError)),
        ):
            await import_cluster(source)


class Secret:
    def __init__(self, value: str) -> None:
        self.value = value

    def get_secret_value(self) -> str:
        return self.value


async def check_upload() -> None:
    payload = b"binary archive\0\xff" * 1024
    with fake_s3_server() as s3:
        environment = {
            "AWS_ALLOW_HTTP": "true",
            "AWS_BUCKET_NAME": "environment-bucket",
            "AWS_ENDPOINT_URL_S3": s3.endpoint,
            "AWS_ACCESS_KEY_ID": "environment-key",
            "AWS_SECRET_ACCESS_KEY": "environment-secret",
            "AWS_SESSION_TOKEN": "environment-token",
            "AWS_REGION": "environment-region",
            "NO_PROXY": "127.0.0.1",
            "no_proxy": "127.0.0.1",
        }
        with patch.dict(os.environ, environment), BytesIO(payload) as source:
            with ClusterArchive("room.7z", source) as archive:
                assert archive.stream.read(3) == payload[:3]
                result = await archive.upload(
                    object_prefix="shared/", url_prefix="https://assets.invalid/"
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
                assert content_type == "application/x-7z-compressed"

                with patch.dict(
                    os.environ, {"AWS_ENDPOINT_URL_S3": "http://127.0.0.1:1"}
                ):
                    result = await archive.upload(
                        bucket="explicit-bucket",
                        endpoint=s3.endpoint,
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
                    ("part", 403, ValueError, "multipart abort failed"),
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
    await check_formats()
    await check_upload()


if __name__ == "__main__":
    asyncio.run(main())
