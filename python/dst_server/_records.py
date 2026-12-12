"""Typed projections of validated SDK replies."""

from collections.abc import Mapping
from dataclasses import dataclass
from datetime import datetime
from functools import cache
from types import UnionType
from typing import Any, Literal, Self, TypeVar, get_args, get_origin, get_type_hints

lazy from ._native import DstError


def error(code: str, message: str, details: Any = None) -> DstError:
    failure = DstError(message)
    failure.code = code
    failure.message = message
    failure.details = details
    return failure


def _plain(value: Any) -> Any:
    if isinstance(value, datetime):
        return value.isoformat()
    if hasattr(value, "to_dict"):
        return value.to_dict()
    if isinstance(value, Mapping):
        return {key: _plain(item) for key, item in value.items()}
    if isinstance(value, list | tuple):
        return [_plain(item) for item in value]
    return value


_annotations = cache(get_type_hints)


def _construct(cls: Any, data: Mapping[str, Any], bindings: dict[Any, Any]) -> Any:
    return cls(**{
        name: _decode(hint, data[name], bindings)
        for name, hint in _annotations(cls).items()
        if name in data
    })


def _variant(options: tuple[Any, ...], raw: Any) -> Any:
    choices = [option for option in options if option is not type(None)]
    if len(choices) == 1:
        return choices[0]
    if isinstance(raw, Mapping):
        for option in choices:
            if (
                hasattr(option, "from_dict")
                and raw.keys() <= _annotations(option).keys()
            ):
                return option
    return Any


def _decode(hint: Any, raw: Any, bindings: dict[Any, Any]) -> Any:
    if raw is None or hint is Any:
        return raw
    if hint is datetime and isinstance(raw, str):
        return datetime.fromisoformat(raw)
    if isinstance(hint, TypeVar):
        return _decode(bindings.get(hint, Any), raw, bindings)
    origin = get_origin(hint)
    args = get_args(hint)
    if origin is UnionType:
        return _decode(_variant(args, raw), raw, bindings)
    if origin is list:
        return [_decode(args[0], item, bindings) for item in raw]
    if origin is tuple:
        return tuple(
            _decode(args[0] if args[-1] is Ellipsis else args[index], item, bindings)
            for index, item in enumerate(raw)
        )
    if origin in {dict, Mapping}:
        key, value = args
        return {
            int(k) if key is int else k: _decode(value, item, bindings)
            for k, item in raw.items()
        }
    if isinstance(raw, Mapping) and hasattr(hint, "from_dict"):
        if origin is None:
            return hint.from_dict(raw)
        params = dict(zip(origin.__type_params__, args, strict=True))
        return _construct(origin, raw, bindings | params)
    return raw


def decode[T](cls: type[T], raw: Any) -> T:
    return _decode(cls, raw, {})


class Record:
    """Common dictionary conversion for immutable response records."""

    __slots__ = ()

    @classmethod
    def from_dict(cls, data: Mapping[str, Any]) -> Self:
        return _construct(cls, data, {})

    def to_dict(self) -> dict[str, Any]:
        return {name: _plain(getattr(self, name)) for name in _annotations(type(self))}


@dataclass(frozen=True, slots=True)
class Failure(Record):
    code: str
    message: str
    details: Any = None


@dataclass(frozen=True, slots=True)
class Outcome[T](Record):
    status: Literal["success", "failure"]
    value: T | None = None
    error: Failure | None = None
