"""Native topology inspection, Lua, annotations and managed script bundles."""

from dataclasses import dataclass
lazy from os import PathLike

from ._records import Record
lazy from . import _native
lazy from ._native import (
    generate_components,
    generate_modutil,
    parse_component,
    parse_lua_literal,
    parse_lua_return_table,
    parse_modutil,
    render_lua_literal,
)

__all__ = [
    "ClusterTopology",
    "ScriptBundle",
    "ShardTopology",
    "build_bundle",
    "generate_components",
    "generate_modutil",
    "inspect",
    "parse_component",
    "parse_lua_literal",
    "parse_lua_return_table",
    "parse_modutil",
    "render_lua_literal",
    "verify_bundle",
]


@dataclass(frozen=True, slots=True)
class ShardTopology(Record):
    name: str
    advertised_name: str | None
    master: bool
    id: int | None
    server_port: int
    master_server_port: int
    master_ip: str | None
    bind_ip: str


@dataclass(frozen=True, slots=True)
class ClusterTopology(Record):
    directory: str
    shards: list[ShardTopology]
    shard_enabled: bool
    master_port: int


def inspect(source: str | PathLike[str]) -> ClusterTopology:
    """Read INI topology without processing Lua, saves or tokens."""
    return ClusterTopology.from_dict(_native.inspect(source))


@dataclass(frozen=True, slots=True)
class ScriptBundle(Record):
    path: str
    sdk_version: str
    source_digest: str
    native_files: int
    sdk_files: int
    entrypoint: str


def build_bundle(
    source: str | PathLike[str], output: str | PathLike[str]
) -> ScriptBundle:
    return ScriptBundle.from_dict(_native.build_bundle(source, output))


def verify_bundle(
    path: str | PathLike[str], *, source: str | PathLike[str] | None = None
) -> ScriptBundle:
    return ScriptBundle.from_dict(_native.verify_bundle(path, source=source))
