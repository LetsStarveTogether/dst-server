"""Shared fixtures and assertion helpers for isolated SDK checks."""

# Local disposable HTTP servers and trusted CLI subprocesses belong to tests.
# ruff: file-ignore[suspicious-subprocess-import, subprocess-without-shell-equals-true]

import json
import subprocess
import sys
import threading
import time
from collections.abc import Callable, Generator
from contextlib import contextmanager
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

SAVED_WORLD = (
    b'return {meta={session_identifier="0123456789ABCDEF",saveversion=5.27},'
    b'ents={},map={prefab="forest",width=1,height=1,tiles="VlJTTgABAAAAAQA=",'
    b'topology={ids={},nodes={},edges={},colours={},overrides={},level_type="SURVIVAL"}}}'
)


def add_saved_world(
    room: Path, shard: str = "forest", session_id: str = "0123456789ABCDEF"
) -> None:
    save = room / shard / "save"
    session = save / "session" / session_id
    session.mkdir(parents=True)
    (save / "shardindex").write_text(
        f'KLEI     1 return {{session_id="{session_id}",version=5,server={{}}}}'
    )
    world = SAVED_WORLD.replace(b"0123456789ABCDEF", session_id.encode())
    (session / "0000000001").write_bytes(world.replace(b"forest", shard.encode()))


class Raised[E: BaseException]:
    value: E


@contextmanager
def assert_raises[E: BaseException](
    exc_type: type[E] | tuple[type[E], ...],
    *,
    match: str | None = None,
    message: str | None = None,
) -> Generator[Raised[E]]:
    raised: Raised[E] = Raised()
    try:
        yield raised
    except exc_type as error:
        if match is not None and match not in str(error):
            raise
        raised.value = error
    else:
        raise AssertionError(message or f"expected {exc_type} to be raised")


def write_executable(directory: Path, name: str, body: str) -> Path:
    path = directory / name
    path.write_text(f"#!{sys.executable}\n{body}", encoding="utf-8")
    path.chmod(0o755)
    return path


def log_executable(directory: Path, name: str, body: str) -> Path:
    preamble = (
        "import json, os, pathlib, sys, time\n"
        "path = pathlib.Path(sys.argv[0])\n"
        "path.with_suffix('.args').write_text(json.dumps(sys.argv[1:]))\n"
        "tmp = path.with_suffix(f'.{os.getpid()}.tmp')\n"
        "tmp.write_text(str(os.getpid()))\n"
        "tmp.replace(path.with_suffix('.pid'))\n"
    )
    return write_executable(directory, name, preamble + body)


def run_cli(
    command: list[str],
    *,
    check: bool = False,
    stdin: str | None = None,
    cwd: Path | None = None,
    timeout: float = 30,
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        command,
        cwd=cwd,
        input=stdin,
        capture_output=True,
        text=True,
        check=check,
        timeout=timeout,
    )


def cli_json(cli: str, *args: str | Path) -> object:
    return json.loads(run_cli([cli, "--json", *map(str, args)], check=True).stdout)


def wait_until(
    predicate: Callable[[], bool],
    *,
    timeout: float = 5.0,
    interval: float = 0.01,
    on_tick: Callable[[], None] | None = None,
) -> None:
    deadline = time.monotonic() + timeout
    while not predicate():
        if on_tick is not None:
            on_tick()
        assert time.monotonic() < deadline
        time.sleep(interval)


@dataclass
class FakeS3State:
    endpoint: str
    pause_at: str | None
    parts: list[bytes] = field(default_factory=list)
    requests: list[tuple[str, str, str, str]] = field(default_factory=list)
    receiving: threading.Event = field(default_factory=threading.Event)
    release: threading.Event = field(default_factory=threading.Event)
    aborted: threading.Event = field(default_factory=threading.Event)
    abort_status: int = 204

    def pause(self, stage: str) -> None:
        if self.pause_at == stage:
            self.receiving.set()
            self.release.wait(20)


@contextmanager
def fake_s3_server(*, pause_at: str | None = None) -> Generator[FakeS3State]:
    state = FakeS3State(endpoint="", pause_at=pause_at)

    class Handler(BaseHTTPRequestHandler):
        def log_message(self, format: str, *args: object) -> None:
            pass

        def respond(self, body: bytes = b"", status: int = 200) -> None:
            self.send_response(status)
            self.send_header("Content-Length", str(len(body)))
            self.send_header("ETag", '"fixture-etag"')
            self.end_headers()
            self.wfile.write(body)

        def do_POST(self) -> None:
            state.requests.append((
                self.path,
                self.headers.get("Authorization", ""),
                self.headers.get("x-amz-security-token", ""),
                self.headers.get("Content-Type", ""),
            ))
            if "uploads" in self.path:
                self.respond(
                    b"<InitiateMultipartUploadResult><Bucket>fixture</Bucket>"
                    b"<Key>room.7z</Key><UploadId>fixture-upload</UploadId>"
                    b"</InitiateMultipartUploadResult>"
                )
            else:
                self.rfile.read(int(self.headers["Content-Length"]))
                state.pause("complete")
                self.respond(
                    b"<CompleteMultipartUploadResult><Location>fixture</Location>"
                    b"<Bucket>fixture</Bucket><Key>room.7z</Key>"
                    b'<ETag>"fixture-etag"</ETag></CompleteMultipartUploadResult>'
                )

        def do_PUT(self) -> None:
            state.parts.append(self.rfile.read(int(self.headers["Content-Length"])))
            state.pause("part")
            self.respond()

        def do_DELETE(self) -> None:
            assert "uploadId=fixture-upload" in self.path
            state.aborted.set()
            self.respond(status=state.abort_status)

    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        state.endpoint = f"http://127.0.0.1:{server.server_port}"
        worker = threading.Thread(
            target=server.serve_forever, kwargs={"poll_interval": 0.01}, daemon=True
        )
        worker.start()
        try:
            yield state
        finally:
            state.release.set()
            server.shutdown()
            worker.join(timeout=5)
