"""Read portal components from saved worlds and match the outgoing direction."""

import asyncio
import sys
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from _check_helpers import assert_raises
from dst_server import DstError, maps, saves


async def check_migrations() -> None:
    surface = b"""return {map={},ents={cave_entrance_open={{
        x=8,z=-4,data={worldmigrator={id=3,linkedWorld="42",receivedPortal=7}}
    }}}}"""
    cave = b"""return {map={},ents={cave_exit={{
        x=-22,z=18,data={worldmigrator={id=12,linkedWorld="1",receivedPortal=3}}
    }}}}"""
    source = (await saves.parse_world_entities(surface, include_data=True)).entities
    target = (await saves.parse_world_entities(cave, include_data=True)).entities
    assert maps.migrations("1", iter(source), "42", target) == [((8, -4), (-22, 18))]
    assert maps.migrations("42", target, "1", source) == []
    with assert_raises(DstError, match="unavailable"):
        stripped = (await saves.parse_world_entities(surface)).entities
        maps.migrations("1", stripped, "42", target)
    with assert_raises(DstError) as duplicate:
        maps.migrations("1", source, "42", target * 2)
    assert duplicate.value.code == "conflict"


if __name__ == "__main__":
    asyncio.run(check_migrations())
