"""Game observations and batches delivered by an Agent subscription."""

from dataclasses import dataclass
from typing import Any, Literal, TypedDict
lazy from asyncio import CancelledError, Future, ensure_future
lazy from collections.abc import Awaitable, Generator
lazy from typing import Self

from ._records import Record
lazy from ._cleanup import finish
lazy from ._native import Subscription as _Subscription
lazy from ._native import event_names, validate_coverage, validate_event

__all__ = [
    "Capability",
    "Fault",
    "GameEvent",
    "Recording",
    "Subscription",
    "SubscriptionBatch",
    "TelemetryStatus",
    "event_names",
    "validate_coverage",
    "validate_event",
]


type TelemetryStatus = Literal["disabled", "active", "degraded", "failed"]
type Capability = Literal["disabled", "active", "unsupported", "failed"]
type Fault = Literal[
    "callback_failed",
    "encoding_failed",
    "event_too_large",
    "installation_failed",
    "queue_full",
    "schedule_failed",
    "write_failed",
]


class Recording(TypedDict, closed=True):
    statistics: bool
    game_logs: bool


class _WireBatch(TypedDict, closed=True):
    records: list[dict[str, Any]]
    dropped: int
    closed: bool


@dataclass(frozen=True, slots=True)
class SubscriptionBatch(Record):
    """The final batch can still contain records and report dropped records."""

    records: list[dict[str, Any]]
    dropped: int
    closed: bool


class Subscription:
    """Await registration before triggering an event, or iterate directly."""

    __slots__ = ("_registration", "_subscription")

    def __init__(self, opening: Awaitable[_Subscription]) -> None:
        self._registration: Future[_Subscription] | None = ensure_future(opening)
        self._subscription: _Subscription

    async def __aenter__(self) -> Self:
        if self._registration is None:
            raise StopAsyncIteration
        try:
            self._subscription = await self._registration
        except BaseException:
            await self.close()
            raise
        return self

    def __await__(self) -> Generator[Any, None, Self]:
        return self.__aenter__().__await__()

    def __aiter__(self) -> Self:
        return self

    async def __anext__(self) -> SubscriptionBatch:
        return await self.next()

    async def next(self, max_items: int = 512) -> SubscriptionBatch:
        await self
        try:
            batch: _WireBatch = await self._subscription.next(max_items)
        except CancelledError:
            await self.close()
            raise
        if batch["closed"]:
            await self.close()
        return SubscriptionBatch(**batch)

    async def close(self) -> None:
        registration, self._registration = self._registration, None
        if registration is None:
            return
        if not registration.done():
            registration.cancel()
        elif not registration.cancelled() and registration.exception() is None:
            await finish(registration.result().close())

    async def __aexit__(self, *_: object) -> None:
        await self.close()


class GameEvent(TypedDict, closed=True):
    """Gameplay observation emitted by a shard and validated by the SDK."""

    nonce: str
    generation: int
    session_id: str | None
    seq: int
    event: str
    tick: int
    monotonic_ms: int
    cycle: int | None
    data: dict[str, Any]
