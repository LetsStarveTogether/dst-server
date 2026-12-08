"""Follow an inventory item through the default cave portals across two native boots."""

import time
from pathlib import Path

from native_agent import call

PORTALS = """
local item
for _, ent in pairs(Ents) do
    if ent.prefab == "goldenaxe" and ent.components.finiteuses:GetUses() == 37 then
        assert(not item, "duplicate test axe")
        item = ent
    end
end
local portals = {}
local near = false
for _, ent in ipairs(ShardPortals) do
    local kind = ent.prefab
    if kind == "cave_exit" or kind == "cave_entrance"
        or kind == "cave_entrance_open" then
        local m = ent.components.worldmigrator
        local migration = {worldid = m.linkedWorld, portalid = m.id}
        assert(m:IsBound() and GetMigrationPortalFromMigrationData(migration) == ent,
               "unresolved " .. kind .. " " .. tostring(m.id))
        assert(m:IsActive() == (kind ~= "cave_entrance"), "unexpected portal status")
        if item and item:GetDistanceSqToInst(ent) <= 16 then near = m.id end
        portals[#portals + 1] = {id = m.id, world = m.linkedWorld,
                                guid = ent.GUID, kind = kind}
    end
end
return {shard = TheShard:GetShardId(), session = TheWorld.meta.session_identifier,
        portals = portals, item = item and item.GUID or false, near = near}
"""


def check_portals(
    binary: Path,
    fixture: Path,
    report: dict,
    saved: dict | None,
    *,
    surface: str = "surface",
    cave: str = "world-2",
) -> dict:
    """Send the axe up on the first boot and back down after loading the saved room."""

    def lua(shard: str, source: str) -> dict | bool:
        return call(
            binary, fixture, report, "execute_json", {"source": source}, shard=shard
        )

    def observe() -> dict:
        states = {name: lua(name, PORTALS) for name in (surface, cave)}
        assert states[surface]["shard"] != states[cave]["shard"], states
        for name, peer in ((surface, cave), (cave, surface)):
            state = states[name]
            remote = states[peer]["shard"]
            rows = state["portals"]
            kinds = (
                {"cave_entrance", "cave_entrance_open"}
                if name == surface
                else {"cave_exit"}
            )
            assert rows, state
            assert all(
                row["world"] == remote and row["kind"] in kinds for row in rows
            ), state
            state["portals"] = {row["id"]: row for row in rows}
            assert len(state["portals"]) == len(rows), rows
        return states

    assert (
        call(binary, fixture, report, "pause", {"paused": False}, shard=surface) is True
    )
    before = observe()
    sessions = {name: state["session"] for name, state in before.items()}
    ids = sorted(before[surface]["portals"])
    assert ids == sorted(before[cave]["portals"]), before
    selected = ids[0]
    if saved is None:
        source, destination = cave, surface
        assert all(not state["item"] for state in before.values()), before
        assert before[surface]["portals"][selected]["kind"] == "cave_entrance", before
        make_item = (
            "local item = SpawnPrefab('goldenaxe'); "
            "item.components.finiteuses:SetUses(37)"
        )
    else:
        source, destination = surface, cave
        assert sessions == saved["sessions"], before
        assert ids == saved["ids"], before
        assert before[source]["near"] == selected, before
        assert not before[destination]["item"], before
        assert before[source]["portals"][selected]["kind"] == "cave_entrance_open", (
            before
        )
        make_item = f"local item = Ents[{before[source]['item']}]"
    guid = before[source]["portals"][selected]["guid"]
    assert lua(
        source,
        f"{make_item}; return Ents[{guid}].components.worldmigrator:Activate(item)",
    )
    deadline = time.monotonic() + 30
    while True:
        after = observe()
        if not after[source]["item"] and after[destination]["near"] == selected:
            assert all(sorted(state["portals"]) == ids for state in after.values()), (
                after
            )
            assert (
                after[surface]["portals"][selected]["kind"] == "cave_entrance_open"
            ), after
            return {
                "shards": {name: state["shard"] for name, state in before.items()},
                "sessions": sessions,
                "ids": ids,
                "portal": selected,
                "arrived": destination,
            }
        assert time.monotonic() < deadline, after
        time.sleep(0.2)
