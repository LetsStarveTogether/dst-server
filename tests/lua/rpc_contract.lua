local root, scripts = assert(arg[1]), assert(arg[2])
dofile(root .. "/tests/lua/setup.lua")(root, scripts)
local observed = { world_events = {} }
GetTimeReal = function() return 1000 end
local blacklist = {
    { userid = "KU_BLOCKED", netid = "Steam_BLOCKED" },
    { userid = "", netid = "Steam_ONLY" },
    { userid = "KU_KEEP", netid = "Steam_KEEP" },
}
local whitelist = { KU_TEST = true }

local function item(prefab, guid)
    return {
        prefab = prefab,
        GUID = guid,
        GetSkinName = function() return "classic" end,
        components = {
            stackable = { StackSize = function() return 3 end },
            inventoryitem = { GetMoisturePercent = function() return 0.1 end },
            finiteuses = { GetPercent = function() return 0.8 end },
            perishable = { GetPercent = function() return 0.7 end },
            fueled = { GetPercent = function() return 0.6 end },
            armor = { GetPercent = function() return 0.5 end },
            rechargeable = { GetPercent = function() return 0.4 end },
        },
    }
end

local inventory_item = item("twigs", 100)
local equipped_item = item("axe", 101)
equipped_item.components.armor = nil
local active_item = item("torch", 102)
local overflow_item = item("rocks", 103)
local inventory = {
    itemslots = { [1] = inventory_item },
    equipslots = { hands = equipped_item },
    activeitem = active_item,
    GetOverflowContainer = function()
        return {
            inst = { prefab = "backpack", GUID = 104 },
            slots = { [2] = overflow_item },
        }
    end,
    GiveItem = function(_, value) observed.given_prefab = value.prefab end,
    Has = function(_, prefab, count)
        observed.remove_query = { prefab, count }
        return true, count
    end,
    ConsumeByName = function(_, prefab, count)
        observed.removed = { prefab, count }
    end,
}

local player = {
    prefab = "wilson",
    GUID = 42,
    userid = "KU_TEST",
    Transform = {
        GetWorldPosition = function() return 1, 0, 2 end,
        SetPosition = function() end,
    },
    Physics = {
        Teleport = function(_, x, y, z) observed.teleported = { x, y, z } end,
    },
    components = {
        age = {
            GetAge = function() return 100 end,
            GetAgeInDays = function() return 2 end,
            GetDisplayAgeInDays = function() return 3 end,
        },
        combat = { target = nil, GetWeapon = function() return nil end },
        rider = { GetMount = function() return nil end },
        leader = { followers = {} },
        skilltreeupdater = {
            GetSkillXP = function() return 10 end,
            GetAvailableSkillPoints = function() return 2 end,
            GetActivatedSkills = function() return { wilson_torch_1 = true } end,
        },
        health = {
            currenthealth = 80,
            maxhealth = 100,
            GetPercent = function(self) return self.currenthealth / self.maxhealth end,
            IsDead = function(self) return self.currenthealth <= 0 end,
            IsInvincible = function() return false end,
            SetPercent = function(self, value)
                self.currenthealth = self.maxhealth * value
                observed.health = value
            end,
        },
        hunger = {
            current = 50,
            max = 100,
            GetPercent = function() return 0.5 end,
            SetPercent = function(_, value) observed.hunger = value end,
        },
        sanity = {
            current = 60,
            max = 100,
            GetPercent = function() return 0.6 end,
            SetPercent = function(_, value) observed.sanity = value end,
        },
        temperature = {
            GetCurrent = function() return 25 end,
            GetMax = function() return 70 end,
            SetTemperature = function(_, value) observed.temperature = value end,
        },
        moisture = {
            GetMoisture = function() return 10 end,
            GetMaxMoisture = function() return 100 end,
            GetMoisturePercent = function() return 0.1 end,
            SetPercent = function(_, value) observed.moisture = value end,
        },
        inventory = inventory,
    },
    HasTag = function(self, tag)
        return tag == "player" or (tag == "playerghost" and self.components.health:IsDead())
            or (tag == "corpse" and observed.corpse == true)
    end,
    GetDisplayName = function() return "Wilson" end,
    IsValid = function() return true end,
    PushEvent = function(_, name) observed.player_event = name end,
    DoTaskInTime = function(value, _, callback) callback(value) end,
}

IsEntityDeadOrGhost = function(inst)
    return inst:HasTag("playerghost") or inst.components.health:IsDead()
end

TheWorld = {
    ismastersim = true,
    ismastershard = true,
    meta = {
        session_identifier = "SESSION",
        build_version = "123456",
        saveversion = 5,
        generated_on_saveversion = 4,
        seed = 7,
        level_id = "SURVIVAL_TOGETHER",
    },
    state = {
        cycles = 10,
        time = 0.5,
        timeinphase = 0.25,
        phase = "day",
        isday = true,
        isdusk = false,
        isnight = false,
        moonphase = "full",
        iswaxingmoon = false,
        isfullmoon = true,
        isnewmoon = false,
        season = "autumn",
        isspring = false,
        issummer = false,
        isautumn = true,
        iswinter = false,
        elapseddaysinseason = 2,
        seasonprogress = 0.1,
        remainingdaysinseason = 18,
        springlength = 20,
        summerlength = 15,
        autumnlength = 20,
        winterlength = 15,
        temperature = 25,
        moisture = 10,
        moistureceil = 100,
        pop = 0.2,
        precipitationrate = 0,
        precipitation = "none",
        israining = false,
        issnowing = false,
        islunarhailing = false,
        isacidraining = false,
        issnowcovered = false,
        snowlevel = 0,
        lunarhaillevel = 0,
        lunarhailrate = 0,
        wetness = 10,
        iswet = false,
    },
    components = {
        worldstate = { GetWorldAge = function() return 1000 end },
    },
    HasTag = function() return false end,
    PushEvent = function(_, name, value) observed.world_events[name] = value end,
}
local snapshot = 26
TheNet = {
    GetCurrentSnapshot = function() return snapshot end,
    ListSnapshots = function(_, session_id, online, count)
        assert(session_id == "SESSION" and online == true and count >= 2)
        return {
            { snapshot_id = 25, world_file = "save/session/SESSION/0000000025" },
            { snapshot_id = 23, world_file = "save/session/SESSION/0000000023" },
        }, false
    end,
    TruncateSnapshots = function(_, session_id, offset)
        observed.truncated_snapshots = { session_id, offset }
    end,
    GetWorldSessionFile = function(_, session_id)
        assert(session_id == "SESSION" and observed.truncated_snapshots ~= nil)
        return "save/session/SESSION/0000000023"
    end,
    GetServerName = function() return "Test Room" end,
    GetServerDescription = function() return "Description" end,
    GetServerGameMode = function() return "survival" end,
    GetServerPlaystyle = function() return nil end,
    GetServerMaxPlayers = function() return 6 end,
    GetServerPVP = function() return false end,
    IsServerPaused = function() return observed.paused == true end,
    GetServerHasPassword = function() return true end,
    GetServerIsDedicated = function() return true end,
    IsOnlineMode = function() return true end,
    GetServerLANOnly = function() return false end,
    GetServerFriendsOnly = function() return false end,
    GetServerModsEnabled = function() return true end,
    GetServerClanID = function() return "123" end,
    GetServerClanOnly = function() return false end,
    Kick = function(_, userid) observed.kicked = userid end,
    Ban = function(_, userid) observed.banned = { userid } end,
    BanForTime = function(_, userid, seconds) observed.banned = { userid, seconds } end,
    GetBlacklist = function() return blacklist end,
    SetBlacklist = function(_, value)
        blacklist = value
        observed.blacklist = value
        observed.set_blacklist_calls = (observed.set_blacklist_calls or 0) + 1
    end,
    IsWhiteListed = function(_, userid) return whitelist[userid] == true end,
    AddToWhiteList = function(_, userid) whitelist[userid] = true end,
    RemoveFromWhiteList = function(_, userid) whitelist[userid] = nil end,
}
TheShard = { GetShardId = function() return 1 end }
AllPlayers = { player }
BRANCH = "release"
APP_VERSION = "1.0"
ModManager = { GetEnabledModNames = function() return { "workshop-1" } end }
KnownModIndex = {
    GetModInfo = function() return { name = "Test Mod", version = "1.2.3" } end,
}
GetPlayerClientTable = function()
    return {
        {
            userid = "KU_TEST",
            netid = "76561198000000001",
            name = "Wilson",
            prefab = "wilson",
            admin = true,
            moderator = false,
            netscore = 12,
        },
        {
            userid = "KU_LOADING",
            netid = "76561198000000002",
            name = "Loading",
            admin = false,
            moderator = false,
        },
    }
end
LookupPlayerInstByUserID = function(userid)
    return userid == "KU_TEST" and player or nil
end
Shard_GetConnectedShards = function()
    return { [2] = { shard_name = "Caves", ready = true, tags = "cave" } }
end
Shard_IsWorldAvailable = function() return true end
PrefabExists = function(prefab)
    observed.prefab_exists = prefab
    return true
end
SpawnPrefab = function(prefab)
    observed.spawned = (observed.spawned or 0) + 1
    return item(prefab, 200 + observed.spawned)
end
SetServerPaused = function(paused) observed.paused = paused end
c_announce = function(message) observed.announcement = message end
c_save = function() observed.saved = true; snapshot = snapshot + 1 end
c_reset = function() observed.reset = true end
c_regenerateworld = function() observed.regenerated = true end
c_regenerateshard = function(erase) observed.regenerated_shard = erase end
c_rollback = function(count) observed.rollback = count end
WorldRollbackFromSim = function(count) observed.snapshot_rollback = count end

local driver = require("dst_server")
local wire = require("dst_server.wire")
local function reply(method, args)
    return json.decode(wire.response(function()
        return driver.call(method, args)
    end))
end
Networking_ModOutOfDateAnnouncement = function() end
local options = { nonce = "01ARZ3NDEKTSV4RRFFQ69G5FAV", generation = 1, recording = { statistics = false, game_logs = false } }
driver.install(options)

local calls = {
    { "health", {} },
    { "presence", {} },
    { "room", {} },
    { "world", {} },
    { "runtime", {} },
    { "list_snapshots", { limit = 1 } },
    { "mods", {} },
    { "connected_shards", { current_name = "Master" } },
    { "list_players", {} },
    { "get_player", { userid = "KU_LOADING" } },
    { "inventory", { userid = "KU_TEST" } },
    { "announce", { message = "hello" } },
    { "save", {} },
    { "pause", { paused = true } },
    { "reset", {} },
    { "regenerate", {} },
    { "regenerate_shard", { preserve_settings = true } },
    { "rollback", { count = 1 } },
    { "rollback_to_snapshot", { session_id = "SESSION", snapshot_id = 23 } },
    { "kick", { userid = "KU_TEST" } },
    { "ban", { userid = "KU_TEST", seconds = 60 } },
    { "blocklist", {} },
    { "is_blocked", { userid = "Steam_BLOCKED" } },
    { "unban", { userid = "KU_BLOCKED" } },
    { "is_whitelisted", { userid = "KU_TEST" } },
    { "whitelist", { userid = "KU_FRIEND" } },
    { "unwhitelist", { userid = "KU_TEST" } },
    { "set_vitals", { userid = "KU_TEST", health = 0.5 } },
    { "kill_player", { userid = "KU_TEST" } },
    { "revive", { userid = "KU_TEST" } },
    { "despawn", { userid = "KU_TEST" } },
    { "migrate", { userid = "KU_TEST", shard_id = "2", portal_id = 1 } },
    { "teleport", { userid = "KU_TEST", x = 1, y = 0, z = 2 } },
    { "give", { userid = "KU_TEST", item = "Twigs", count = 1 } },
    { "remove", { userid = "KU_TEST", item = "Twigs", count = 1 } },
    { "execute_json", { source = "return {answer=42}" } },
    { "evaluate", { source = "1 + 2, '中文', nil" } },
}

for _, call in ipairs(calls) do
    local result = driver.call(call[1], call[2])
    if call[1] == "list_players" then
        assert(result[1].steam_id == "76561198000000001" and result[2].steam_id == "76561198000000002")
    elseif call[1] == "get_player" then
        assert(result.userid == "KU_LOADING" and result.steam_id == "76561198000000002")
    elseif call[1] == "inventory" then
        assert(result.items[1].item.uses_percent == 0.8)
        assert(result.equipment[1].item.armor_percent == json.null)
    elseif call[1] == "set_vitals" then
        assert(result and observed.health == 0.5)
    end
    wire.encode(result)
end

local original_players, original_lookup = AllPlayers, LookupPlayerInstByUserID
AllPlayers = { {userid = "", name = "Loading"}, player, {userid = player.userid, prefab = "wendy"} }
local lookups = 0
LookupPlayerInstByUserID = function(userid)
    lookups = lookups + 1
    return original_lookup(userid)
end
local listed = driver.call("list_players", {})
assert(lookups == 0, "listing must not rescan all avatars for each client")
assert(#listed == 2 and listed[1].userid == player.userid and listed[1].prefab == player.prefab)
assert(listed[2].userid == "KU_LOADING" and listed[2].is_ghost == json.null)
assert(listed[2].age == json.null and listed[2].position == json.null)
assert(listed[1].state == nil and listed[1].vitals == nil)
AllPlayers = original_players
assert(driver.call("locate_player", { userid = "KU_TEST", include_details = true }).player.steam_id == "76561198000000001")
assert(lookups == 1, "location and details must share the same avatar observation")
LookupPlayerInstByUserID = original_lookup
local native_clients = GetPlayerClientTable
GetPlayerClientTable = function() return {} end
assert(driver.call("get_player", { userid = "KU_TEST" }).steam_id == "76561198000000001")
assert(driver.call("get_player", { userid = "KU_LOADING" }) == json.null)
GetPlayerClientTable = native_clients

assert(observed.announcement == "hello")
assert(observed.saved == true and observed.reset == true and observed.regenerated == true)
assert(observed.truncated_snapshots[1] == "SESSION" and observed.truncated_snapshots[2] == -4)
assert(observed.snapshot_rollback == 0)
assert(observed.paused == true)
assert(observed.regenerated_shard == false)
local native_regenerate = c_regenerateworld
do
    local calls = 0
    c_regenerateworld = function() calls = calls + 1 end
    GetPlayerClientTable = function() return {} end
    assert(reply("regenerate", { require_empty = true }).error == "rejected" and calls == 0)
    AllPlayers = {}
    GetPlayerClientTable = native_clients
    assert(reply("regenerate", { require_empty = true }).error == "rejected" and calls == 0)
    GetPlayerClientTable = function() return {} end
    assert(reply("regenerate", { require_empty = true }).ok and calls == 1)
    AllPlayers, GetPlayerClientTable = original_players, native_clients
end
c_regenerateworld = function() error("lost result after regeneration began") end
local regeneration = reply("regenerate", {})
assert(not regeneration.ok and regeneration.error == "indeterminate")
c_regenerateworld = native_regenerate
assert(observed.rollback == 1)
assert(observed.kicked == "KU_TEST")
assert(observed.banned[1] == "KU_TEST" and observed.banned[2] == 60)
assert(#observed.blacklist == 2 and observed.blacklist[1].netid == "Steam_ONLY"
    and observed.blacklist[2].userid == "KU_KEEP")
assert(observed.set_blacklist_calls == 1)
assert(whitelist.KU_FRIEND == true and whitelist.KU_TEST == nil)
assert(driver.call("is_blocked", { userid = "KU_BLOCKED" }) == false)
assert(driver.call("unban", { userid = "KU_MISSING" }) == json.null)
assert(observed.set_blacklist_calls == 1)
local remaining = driver.call("blocklist", {})
assert(#remaining == 2 and remaining[1] == "KU_KEEP"
    and remaining[2] == "Steam_ONLY")
assert(driver.call("is_whitelisted", { userid = "KU_TEST" }) == false)
local keep = { userid = "KU_KEEP", timestamp = 123, name = "unchanged" }
local temporary = { KU_TIMED = 60 }
blacklist = { keep }
TheNet.Ban = function(_, userid)
    for _, entry in ipairs(blacklist) do if entry.userid == userid then return end end
    blacklist[#blacklist + 1] = { userid = userid, timestamp = 1000 }
end
assert(driver.call("ban", { userid = "KU_TIMED" }) == json.null)
local permanent = blacklist[2]
assert(#blacklist == 2 and blacklist[1] == keep and permanent.userid == "KU_TIMED")
assert(driver.call("ban", { userid = "KU_TIMED" }) == json.null and blacklist[2] == permanent)
TheNet.BanForTime = function(_, userid, seconds) temporary[userid] = seconds end
assert(driver.call("ban", { userid = "KU_TIMED", seconds = 90 }) == json.null)
assert(#blacklist == 1 and blacklist[1] == keep and temporary.KU_TIMED == 90)
assert(driver.call("ban", { userid = "KU_TIMED" }) == json.null)
local previous = blacklist
TheNet.BanForTime = function() error("native write failed") end
local failed = reply("ban", { userid = "KU_TIMED", seconds = 30 })
assert(not failed.ok and failed.error == "indeterminate" and blacklist == previous)
assert(driver.call("unban", { userid = "KU_TIMED" }) == json.null and #blacklist == 1 and blacklist[1] == keep)
assert(observed.health == 0 and player:HasTag("playerghost"))
assert(observed.player_event == "respawnfromghost")
-- Reset the simulated ghost before testing later vitals changes.
player.components.health:SetPercent(0.5)
observed.corpse = true
assert(not driver.call("set_vitals", { userid = player.userid, health = 1 }))
assert(not driver.call("kill_player", { userid = player.userid }))
assert(observed.health == 0.5)
observed.corpse = false
assert(observed.world_events.ms_playerdespawnanddelete == player)
local migration = observed.world_events.ms_playerdespawnandmigrate
assert(migration.player == player and migration.worldid == "2" and migration.portalid == 1)
assert(observed.teleported[1] == 1 and observed.teleported[2] == 0
    and observed.teleported[3] == 2)
assert(observed.given_prefab == "twigs")
assert(observed.remove_query[1] == "twigs" and observed.remove_query[2] == 1)
assert(observed.removed[1] == "twigs" and observed.removed[2] == 1)

for _, invalid in ipairs({
    { hunger = "bad" },
    { sanity = "bad" },
    { moisture = "bad" },
    { temperature = "bad" },
    { health = -0.1 },
    { moisture = 1.1 },
    { temperature = 0 / 0 },
}) do
    local args = {
        userid = "KU_TEST", health = 0, hunger = 1, sanity = 0.25,
        moisture = 0.5, temperature = -10,
    }
    for name, value in pairs(invalid) do args[name] = value end
    assert(not pcall(driver.call, "set_vitals", args))
    assert(observed.health == 0.5 and observed.hunger == nil and observed.sanity == nil
        and observed.moisture == nil and observed.temperature == nil)
end
assert(driver.call("set_vitals", {
    userid = "KU_TEST", health = 0, hunger = 1, sanity = 0.25,
    moisture = 0.5, temperature = -10,
}))
assert(observed.health == 0 and observed.hunger == 1 and observed.sanity == 0.25
    and observed.moisture == 0.5 and observed.temperature == -10)

for _, nonfinite in ipairs({ math.huge, -math.huge, 0 / 0 }) do
    assert(not pcall(driver.call, "rollback", { count = nonfinite }))
    assert(observed.rollback == 1)
    assert(not pcall(driver.call, "teleport", {
        userid = "KU_TEST", x = nonfinite, y = 0, z = 2,
    }))
    assert(observed.teleported[1] == 1 and observed.teleported[2] == 0
        and observed.teleported[3] == 2)
end

local spawned = observed.spawned
assert(driver.call("give", {
    userid = "KU_TEST",
    item = "twigs",
    count = 64,
}) == 64)
assert(observed.spawned == spawned + 64)
local accepted = pcall(driver.call, "give", {
    userid = "KU_TEST",
    item = "twigs",
    count = 65,
})
assert(not accepted and observed.spawned == spawned + 64)

local saves = 0
c_save = function()
    saves = saves + 1
    error("Mod callback after scheduling save")
end
assert(reply("save", {}).error == "rejected" and saves == 0)
observed.paused = false
assert(reply("save", {session_id = "previous", snapshot_id = snapshot}).error == "stale_reference" and saves == 0)
assert(reply("save", {}).error == "indeterminate" and saves == 1)

local items = #inventory.itemslots
function inventory:GiveItem(value)
    table.insert(self.itemslots, value)
    error("Mod callback after the inventory slot was filled")
end
assert(reply("give", {userid = "KU_TEST", item = "twigs", count = 0}).error == "lua_error")
assert(#inventory.itemslots == items)
assert(reply("give", {userid = "KU_TEST", item = "twigs", count = 2}).error == "indeterminate")
assert(#inventory.itemslots == items + 1)

require("class")
MAXUINT = 4294967295
local twigs = { prefab = "twigs", components = {}, Remove = function() end }
local stack = setmetatable({ inst = twigs, stacksize = 10 }, { __index = require("components/stackable") })
twigs.components.stackable = stack
local carried = setmetatable({
    maxslots = 1,
    itemslots = { twigs },
    GetOverflowContainer = function() return nil end,
    GetSpecializedContainers = function() error("Mod failed to list pouches") end,
    RemoveItem = function(self, used)
        self.itemslots[1] = nil
        return used
    end,
}, { __index = require("components/inventory") })
player.components.inventory = carried
local remove_twigs = { userid = "KU_TEST", item = "twigs", count = 2 }
carried.Has = function() error("Mod failed to count items") end
assert(reply("remove", remove_twigs).error == "lua_error" and stack:StackSize() == 10)
carried.Has = nil
function twigs:PushEvent(event)
    assert(event == "stacksizechange")
    error("Mod failed after the stack changed")
end
assert(reply("remove", remove_twigs).error == "indeterminate" and stack:StackSize() == 8)
twigs.PushEvent = function() end
assert(reply("remove", remove_twigs).data == 2 and stack:StackSize() == 6)

remove_twigs.count = 7
assert(reply("remove", remove_twigs).error == "indeterminate" and carried.itemslots[1] == nil)
assert(reply("remove", remove_twigs).error == "lua_error")

local capture = dofile(root .. "/tests/lua/capture_remote.lua")
local frames
capture(function(line) frames[#frames + 1] = capture.decode(line, "DST_RPC|") end)
ExecuteConsoleCommand = function() end
require("dst_server.rpc").install(options)
local function execute_json(source)
    local request = {
        nonce = options.nonce, generation = options.generation, id = "01ARZ3NDEKTSV4RRFFQ69G5FAW",
        method = "execute_json", arguments = { source = source },
    }
    frames = {}
    ExecuteConsoleCommand("DST_RPC|" .. wire.encode(request) .. "\n")
    assert(#frames == 2 and frames[1].accepted and frames[2].id == request.id)
    return frames[2].result
end

-- The complete reply includes two levels above the returned value (result.data).
for _, child in ipairs({ "{v}", "{next=v}" }) do
    local function nested(depth)
        return execute_json(("local v=json.null for i=1,%d do v=%s end return v"):format(depth, child))
    end
    local value = nested(62).data
    for _ = 1, 62 do value = value[1] or value.next end
    assert(value == json.null)
    for _, depth in ipairs({ 63, 129 }) do
        local result = nested(depth)
        assert(result.ok == false and result.error == "invalid_json_value")
    end
end
assert(execute_json("return nil").data == json.null)
