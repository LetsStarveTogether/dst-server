"""Anonymous Steam Workshop queries."""

from collections.abc import Sequence
from dataclasses import dataclass
from enum import IntEnum
from typing import Any

from ._records import Outcome, Record
lazy from ._native import MAX_PUBLISHED_FILES
lazy from ._native import SteamClient as _SteamClient

__all__ = [
    "MAX_PUBLISHED_FILES",
    "PublishedFile",
    "PublishedFileDetails",
    "ResultCode",
    "SteamClient",
    "Tag",
    "Visibility",
]


class ResultCode(IntEnum):
    OK = 1
    FILE_NOT_FOUND = 9
    ACCESS_DENIED = 15


class Visibility(IntEnum):
    PUBLIC = 0
    FRIENDS_ONLY = 1
    PRIVATE = 2
    UNLISTED = 3


@dataclass(frozen=True, slots=True)
class Tag(Record):
    tag: str


@dataclass(frozen=True, slots=True)
class PublishedFileDetails(Record):
    """Workshop metadata with Unix timestamps in seconds and raw visibility codes."""

    creator: int
    creator_app_id: int
    consumer_app_id: int
    filename: str
    file_size: int
    file_url: str | None
    content_handle: int
    preview_url: str | None
    preview_handle: int
    title: str
    description: str
    created_at: int
    updated_at: int
    visibility: int
    banned: bool
    ban_reason: str
    subscriptions: int
    favorited: int
    lifetime_subscriptions: int
    lifetime_favorited: int
    views: int
    tags: list[Tag]


@dataclass(frozen=True, slots=True)
class PublishedFile(Record):
    """One requested file. A missing or invalid Steam result code is None."""

    id: int
    result_code: int | None
    result: Outcome[PublishedFileDetails]


def _file(row: dict[str, Any]) -> PublishedFile:
    # Steam's wire format uses decimal strings for 64-bit values and empty URLs.
    row["id"] = int(row["id"])
    if (details := row["result"].get("value")) is not None:
        details["creator"] = int(details["creator"])
        details["file_size"] = int(details["file_size"])
        details["content_handle"] = int(details.pop("hcontent_file"))
        details["preview_handle"] = int(details.pop("hcontent_preview"))
        details["created_at"] = details.pop("time_created")
        details["updated_at"] = details.pop("time_updated")
        details["file_url"] = details["file_url"] or None
        details["preview_url"] = details["preview_url"] or None
    return PublishedFile.from_dict(row)


class SteamClient:
    """Reuse the connection pool and time budgets across Workshop queries."""

    def __init__(
        self,
        *,
        endpoint: str | None = None,
        proxy: str | None = None,
        timeout: float | None = None,
        request_timeout: float | None = None,
        connect_timeout: float | None = None,
    ) -> None:
        self._client = _SteamClient(
            endpoint=endpoint,
            proxy=proxy,
            timeout=timeout,
            request_timeout=request_timeout,
            connect_timeout=connect_timeout,
        )

    async def get_published_file_details(
        self,
        ids: Sequence[int],
        *,
        timeout: float | None = None,  # ruff: ignore[async-function-with-timeout]
        request_timeout: float | None = None,
    ) -> list[PublishedFile]:
        """Query 1 to 100 IDs in input order, preserving duplicates and item errors."""
        rows = await self._client.get_published_file_details(
            ids, timeout=timeout, request_timeout=request_timeout
        )
        return [_file(row) for row in rows]
