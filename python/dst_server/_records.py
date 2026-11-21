"""Typed projections of validated SDK replies."""

from collections.abc import Mapping
from dataclasses import MISSING, dataclass, fields, is_dataclass
from datetime import UTC, datetime, timedelta
from functools import cache
from types import UnionType
from typing import (
    Any,
    Literal,
    Self,
    TypeAliasType,
    TypeVar,
    get_args,
    get_origin,
    get_type_hints,
)

lazy from ._native import DstError


def error(code: str, message: str, details: Any = None) -> DstError:
    failure = DstError(message)
    failure.code = code
    failure.message = message
    failure.details = details
    failure.submitted = None
    return failure


def _utc(value: datetime) -> datetime:
    if value.utcoffset() is None:
        message = "query datetimes must include a timezone"
        raise error(code="invalid", message=message)
    return value.astimezone(UTC)


def _plain(value: Any) -> Any:
    if isinstance(value, timedelta):
        return {
            "secs": value.days * 86400 + value.seconds,
            "nanos": value.microseconds * 1000,
        }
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


def _bind_params(
    type_params: tuple[Any, ...], args: tuple[Any, ...], bindings: dict[Any, Any]
) -> dict[Any, Any]:
    return {
        **bindings,
        **{
            param: bindings.get(arg, arg)
            for param, arg in zip(type_params, args, strict=True)
        },
    }


def _unwrap_alias(hint: Any, bindings: dict[Any, Any]) -> tuple[Any, dict[Any, Any]]:
    while True:
        if isinstance(hint, TypeVar) and hint in bindings:
            hint = bindings[hint]
            continue
        if isinstance(hint, TypeAliasType):
            hint = hint.__value__
            continue
        origin = get_origin(hint)
        if isinstance(origin, TypeAliasType):
            bindings = _bind_params(origin.__type_params__, get_args(hint), bindings)
            hint = origin.__value__
            continue
        return hint, bindings


def _has_default(cls: Any, field_name: str) -> bool:
    return is_dataclass(cls) and any(
        field.name == field_name
        and (field.default is not MISSING or field.default_factory is not MISSING)
        for field in fields(cls)
    )


def _literal_match(
    cls: Any, hints: Mapping[str, Any], raw: Mapping[str, Any], bindings: dict[Any, Any]
) -> bool | None:
    matched: bool | None = None
    for name, field_hint in hints.items():
        unwrapped, _ = _unwrap_alias(field_hint, bindings)
        if get_origin(unwrapped) is not Literal:
            continue
        if name not in raw:
            if not _has_default(cls, name):
                return False
            continue
        val = raw[name]
        if not any(
            type(val) is type(lit) and val == lit for lit in get_args(unwrapped)
        ):
            return False
        matched = True
    return matched


def _flatten_union(
    options: tuple[Any, ...], bindings: dict[Any, Any]
) -> list[tuple[Any, dict[Any, Any]]]:
    flattened: list[tuple[Any, dict[Any, Any]]] = []
    for option in options:
        if option is type(None):
            continue
        unwrapped, next_bindings = _unwrap_alias(option, bindings)
        if get_origin(unwrapped) is UnionType:
            flattened.extend(_flatten_union(get_args(unwrapped), next_bindings))
        else:
            flattened.append((unwrapped, next_bindings))
    return flattened


def _variant(
    options: tuple[Any, ...], raw: Any, bindings: dict[Any, Any]
) -> tuple[Any, dict[Any, Any]]:
    choices = _flatten_union(options, bindings)
    if len(choices) == 1:
        return choices[0]
    if isinstance(raw, str):
        types = [hint for hint, _ in choices]
        if datetime in types and str not in types:
            return datetime, bindings
    if isinstance(raw, Mapping):
        fallback: tuple[Any, dict[Any, Any]] | None = None
        for option, opt_bindings in choices:
            cls = get_origin(option) or option
            if not hasattr(cls, "from_dict"):
                continue
            hints = _annotations(cls)
            discrim = _literal_match(cls, hints, raw, opt_bindings)
            if discrim is True:
                return option, opt_bindings
            if discrim is None and fallback is None and raw.keys() <= hints.keys():
                fallback = (option, opt_bindings)
        if fallback is not None:
            return fallback
    return Any, bindings


def _decode(hint: Any, raw: Any, bindings: dict[Any, Any]) -> Any:
    if raw is None or hint is Any:
        return raw
    hint, bindings = _unwrap_alias(hint, bindings)
    if hint is timedelta and isinstance(raw, Mapping):
        return timedelta(seconds=raw["secs"], microseconds=raw["nanos"] // 1000)
    if hint is datetime and isinstance(raw, str):
        return datetime.fromisoformat(raw)
    if isinstance(hint, TypeVar):
        return _decode(bindings.get(hint, Any), raw, bindings)
    origin = get_origin(hint)
    args = get_args(hint)
    if origin is UnionType:
        chosen, next_bindings = _variant(args, raw, bindings)
        return _decode(chosen, raw, next_bindings)
    if origin in {list, tuple}:
        repeated = origin is list or args[-1] is Ellipsis
        return origin(
            _decode(args[0] if repeated else args[index], item, bindings)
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
        return _construct(
            origin, raw, _bind_params(origin.__type_params__, args, bindings)
        )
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
