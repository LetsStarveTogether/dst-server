"""Addresses for managed rooms, independent of Klei accounts and lobby rows."""

from dataclasses import dataclass
from unicodedata import category

from ._records import Record, error
lazy from ._native import MAX_ROOM_SLOT

_MAX_NODE_LENGTH = 128


def validate_node(node: str) -> None:
    if (
        not isinstance(node, str)
        or not 1 <= len(node) <= _MAX_NODE_LENGTH
        or node.strip() != node
        or any(category(char) in {"Cc", "Cs"} for char in node)
    ):
        message = "expected 1 to 128 characters without controls or outer whitespace"
        raise error(code="invalid", message=message)


@dataclass(frozen=True, slots=True, order=True)
class RoomId(Record):
    """A stable node name and local room slot. Display padding is not part of the ID."""

    node: str
    number: int

    def __post_init__(self) -> None:
        validate_node(self.node)
        if type(self.number) is not int or not 0 <= self.number <= MAX_ROOM_SLOT:
            message = f"room number must be an integer from 0 through {MAX_ROOM_SLOT}"
            raise error(code="invalid", message=message)
