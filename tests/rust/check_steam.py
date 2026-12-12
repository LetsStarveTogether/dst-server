"""Exercise the installed Workshop client against a local anonymous HTTP endpoint."""

import asyncio
import json
import sys
import threading
from collections import deque
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import assert_type
from urllib.parse import parse_qs

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _check_helpers import assert_raises
from dst_server import DstError, SteamClient
from dst_server.steam import (
    MAX_PUBLISHED_FILES,
    PublishedFile,
    PublishedFileDetails,
    ResultCode,
    Tag,
    Visibility,
)

FIXTURE = (
    Path(__file__).resolve().parents[2]
    / "crates/dst-server/tests/fixtures/steam/published_file_details.json"
)
MAX_ID = 2**64 - 1
REPLIES: deque[tuple[int, object]] = deque()
REQUESTS: list[dict[str, list[str]]] = []


class Handler(BaseHTTPRequestHandler):
    def log_message(self, format: str, *_: object) -> None:
        pass

    def do_POST(self) -> None:
        body = self.rfile.read(int(self.headers["Content-Length"]))
        REQUESTS.append(parse_qs(body.decode()))
        status, payload = REPLIES.popleft()
        data = json.dumps(payload).encode()
        self.send_response(status)
        if status == 429:
            self.send_header("Retry-After", "1")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def reply(*files: tuple[int, int | str]) -> None:
    rows = [{"publishedfileid": str(item), "result": code} for item, code in files]
    REPLIES.append((
        200,
        {
            "response": {
                "result": 1,
                "resultcount": len(rows),
                "publishedfiledetails": rows,
            }
        },
    ))


async def check_invalid_input(endpoint: str) -> None:
    for timeout in (0, -1, float("nan"), float("inf"), True):
        with assert_raises(DstError) as raised:
            SteamClient(endpoint=endpoint, timeout=timeout)
        assert raised.value.code == "invalid"
        assert raised.value.details["field"] == "timeout"
    with assert_raises(DstError) as raised:
        SteamClient(endpoint="https://user:private-value@example.test/")
    assert raised.value.code == "invalid"
    assert "private-value" not in str(raised.value)
    client = SteamClient(endpoint=endpoint)
    assert MAX_PUBLISHED_FILES == 100
    for ids in ([], [0], [True], [-1], [MAX_ID + 1], [1] * (MAX_PUBLISHED_FILES + 1)):
        with assert_raises(DstError) as raised:
            await client.get_published_file_details(ids)
        assert raised.value.code == "invalid"
        assert raised.value.message == str(raised.value)
        assert raised.value.details["field"] == "ids"
    with assert_raises(DstError) as raised:
        await client.get_published_file_details([1], request_timeout=0)
    assert raised.value.details["field"] == "request_timeout"
    assert not REQUESTS


async def check_metadata(client: SteamClient) -> None:
    ids = (MAX_ID, 2189004162, 1803285852)
    REPLIES.append((200, json.loads(FIXTURE.read_bytes())))
    files = await client.get_published_file_details(ids)
    assert_type(files, list[PublishedFile])
    assert REQUESTS[-1] == {
        "itemcount": ["3"],
        **{f"publishedfileids[{index}]": [str(item)] for index, item in enumerate(ids)},
    }
    assert [file.id for file in files] == list(ids)
    assert files[0].result_code == ResultCode.FILE_NOT_FOUND
    assert files[0].result.error is not None
    assert files[0].result.error.code == "not_found"
    assert files[1].result_code == ResultCode.OK
    details = assert_type(files[1].result.value, PublishedFileDetails | None)
    assert isinstance(details, PublishedFileDetails)
    assert details.creator == 76561198000000001
    assert details.content_handle == 3558921307329919114
    assert details.updated_at == 1793675412
    assert details.file_size == 33439940
    assert details.file_url is None
    assert details.preview_url == "https://example.test/preview.png"
    assert details.visibility == Visibility.PUBLIC
    assert details.tags[0] == Tag("all_clients_require_mod")
    assert "中文 🎮" in details.description
    for file in files:
        assert PublishedFile.from_dict(file.to_dict()) == file


async def check_failures(client: SteamClient) -> None:
    reply((42, 15), (MAX_ID, 9), (11, "1"), (MAX_ID, 9999))
    files = await client.get_published_file_details([11, MAX_ID, 42, MAX_ID])
    assert [file.result_code for file in files] == [None, 9, 15, 9999]
    assert files[0].result.error is not None
    assert files[0].result.error.code == "protocol"
    for file in files[1:]:
        assert file.result.status == "failure"
        assert file.result.value is None
        assert file.result.error is not None
        assert file.result.error.details["result_code"] == file.result_code
    mixed = json.loads(FIXTURE.read_bytes())
    del mixed["response"]["publishedfiledetails"][0]["title"]
    REPLIES.append((200, mixed))
    files = await client.get_published_file_details([1803285852, MAX_ID, 2189004162])
    assert files[0].result.value is not None
    assert files[1].result_code == ResultCode.FILE_NOT_FOUND
    assert files[2].result_code == ResultCode.OK
    assert files[2].result.error is not None
    assert files[2].result.error.code == "protocol"
    for rows in ([], [(42, 9), (42, 9)], [(43, 9)]):
        reply(*rows)
        with assert_raises(DstError) as raised:
            await client.get_published_file_details([42])
        assert raised.value.code == "protocol"
    REPLIES.append((200, {"response": {"result": 15, "error": "private text"}}))
    with assert_raises(DstError) as raised:
        await client.get_published_file_details([42])
    assert raised.value.details["result_code"] == ResultCode.ACCESS_DENIED
    assert "private text" not in raised.value.message


async def check_timeouts(endpoint: str) -> None:
    client = SteamClient(endpoint=endpoint, timeout=1)
    REPLIES.extend([(429, {}), (429, {})])
    reply((42, 9))
    with assert_raises(DstError) as raised:
        await client.get_published_file_details([42])
    assert raised.value.code == "transport"
    assert raised.value.details["status"] == 429
    files = await client.get_published_file_details([42], timeout=5)
    assert files[0].result_code == ResultCode.FILE_NOT_FOUND


async def main(endpoint: str) -> None:
    await check_invalid_input(endpoint)
    client = SteamClient(endpoint=endpoint)
    await check_metadata(client)
    await check_failures(client)
    await check_timeouts(endpoint)
    assert not REPLIES


if __name__ == "__main__":
    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        try:
            asyncio.run(main(f"http://127.0.0.1:{server.server_port}/"))
        finally:
            server.shutdown()
            thread.join(timeout=5)
