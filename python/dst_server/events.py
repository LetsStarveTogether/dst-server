"""Game observations and batches delivered by an Agent subscription."""

from typing import Any, TypedDict

lazy from ._native import event_names, validate_coverage, validate_event

__all__ = [
    "GameEvent",
    "SubscriptionBatch",
    "event_names",
    "validate_coverage",
    "validate_event",
]


class SubscriptionBatch(TypedDict, closed=True):
    """The final batch can contain records and report a closed stream."""

    records: list[Any]
    dropped: int
    closed: bool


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
