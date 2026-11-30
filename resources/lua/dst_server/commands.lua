local values = require("dst_server.values")
local wire = require("dst_server.wire")
local commands = {}
local MAX_GIVE_ITEMS = 64

-- Native writes can take effect before a Mod callback raises an error.
local function apply_change(change, ...)
    local ok, result = pcall(change, ...)
    if not ok then wire.indeterminate() end
    return result
end

function commands.announce(args)
    local message = values.required_string(args, "message")
    local count = args.count == nil and 1 or values.required_integer(args, "count", 1)
    if count > 9007199254740991 then error("count must be <= 9007199254740991") end
    local interval = values.optional_number(args, "interval") or 30
    if interval <= 0 then error("interval must be greater than zero") end
    if count == 1 then
        c_announce(message)
    else
        c_announce(message, interval)
        TheWorld.__announcementtask.limit = count
    end
    return true
end

function commands.save(args)
    if TheWorld == nil or not TheWorld.ismastershard
        or require("dst_server.state").sim_paused or TheNet:IsServerPaused() then
        wire.reject()
    end
    if args.session_id ~= nil and (TheWorld.meta.session_identifier ~= args.session_id
        or TheNet:GetCurrentSnapshot() ~= args.snapshot_id) then
        wire.stale_reference()
    end
    apply_change(c_save)
    return true
end

function commands.pause(args)
    local paused = values.required_boolean(args, "paused")
    SetServerPaused(paused)
    return TheNet:IsServerPaused(true) == paused
end

function commands.reset()
    c_reset()
    return true
end

function commands.regenerate(args)
    if args.expected_session_id ~= nil then
        local expected = values.required_string(args, "expected_session_id")
        if TheWorld == nil or TheWorld.meta == nil or TheWorld.meta.session_identifier ~= expected then
            wire.reject()
        end
    end
    if args.require_empty ~= nil and values.required_boolean(args, "require_empty") then
        local clients, players = require("dst_server.connections").occupancy()
        if clients > 0 or players > 0 then wire.reject() end
    end
    apply_change(c_regenerateworld)
    return true
end

function commands.regenerate_shard(args)
    local erase = not values.required_boolean(args, "preserve_settings")
    if not pcall(c_regenerateshard, erase) then wire.indeterminate() end
    return true
end

function commands.rollback(args)
    c_rollback(values.required_integer(args, "count", 0))
    return true
end

function commands.rollback_to_snapshot(args)
    local session_id = values.required_string(args, "session_id")
    local snapshot_id = values.required_integer(args, "snapshot_id", 1)
    if TheWorld == nil or not TheWorld.ismastershard or TheWorld.meta == nil
        or TheWorld.meta.session_identifier ~= session_id then
        wire.reject()
    end

    local target
    local fetch = 100
    while true do
        local snapshots, has_more = TheNet:ListSnapshots(session_id, TheNet:IsOnlineMode(), fetch)
        for _, snapshot in ipairs(snapshots) do
            if snapshot.snapshot_id == snapshot_id then
                target = values.required_string(snapshot, "world_file")
                break
            end
        end
        if target ~= nil then break end
        if not has_more then
            wire.reject()
        end
        if fetch >= 6400 then error("snapshot catalog exceeds 6400 entries") end
        fetch = math.min(6400, fetch * 2)
    end

    local current_snapshot = TheNet:GetCurrentSnapshot()
    if current_snapshot <= snapshot_id then
        wire.reject()
    end

    local ok = pcall(function()
        -- The live API resolves a negative argument relative to the current snapshot.
        TheNet:TruncateSnapshots(session_id, snapshot_id - current_snapshot)
        if not values.same_world_file(TheNet:GetWorldSessionFile(session_id), target) then
            error("snapshot truncation did not select the requested world file")
        end
        WorldRollbackFromSim(0)
    end)
    if not ok then wire.indeterminate() end
    return true
end

function commands.is_connected(args)
    local userid = values.required_string(args, "userid")
    for _, client in ipairs(GetPlayerClientTable()) do
        if client.userid == userid then
            return true
        end
    end
    return false
end

function commands.kick(args)
    if not commands.is_connected(args) then return false end
    TheNet:Kick(args.userid)
    return true
end

local function without_user(blacklist, userid)
    local result, changed = {}, false
    for _, entry in ipairs(blacklist) do
        if type(entry) == "table" and (entry.userid == userid or entry.netid == userid) then
            changed = true
        else
            result[#result + 1] = entry
        end
    end
    return result, changed
end

function commands.ban(args)
    local userid = values.required_string(args, "userid")
    local seconds = args.seconds ~= nil and values.required_integer(args, "seconds", 1) or nil
    local previous = TheNet:GetBlacklist() or {}
    local updated, changed = without_user(previous, userid)
    local replace = seconds ~= nil and changed
    local ok = pcall(function()
        -- Timed bans live outside the persistent blacklist.
        if replace then TheNet:SetBlacklist(updated) end
        if seconds == nil then
            if changed then commands.kick(args) else TheNet:Ban(userid) end
            if not commands.is_blocked(args) then wire.indeterminate() end
        else
            TheNet:BanForTime(userid, seconds)
        end
    end)
    if not ok then
        if replace then pcall(TheNet.SetBlacklist, TheNet, previous) end
        wire.indeterminate()
    end
    return json.null
end

function commands.blocklist()
    local result = {}
    for _, entry in ipairs(TheNet:GetBlacklist() or {}) do
        if type(entry) == "table" then
            local userid = type(entry.userid) == "string" and entry.userid or nil
            local netid = type(entry.netid) == "string" and entry.netid or nil
            local identifier = userid ~= "" and userid or netid
            if identifier ~= nil and identifier ~= "" then
                result[#result + 1] = identifier
            end
        end
    end
    table.sort(result)
    return result
end

function commands.is_blocked(args)
    local userid = values.required_string(args, "userid")
    for _, entry in ipairs(TheNet:GetBlacklist() or {}) do
        if type(entry) == "table"
            and (entry.userid == userid or entry.netid == userid) then
            return true
        end
    end
    return false
end

function commands.unban(args)
    local userid = values.required_string(args, "userid")
    local blacklist, changed = without_user(TheNet:GetBlacklist() or {}, userid)
    if changed then
        TheNet:SetBlacklist(blacklist)
    end
    return json.null
end

function commands.is_whitelisted(args)
    return TheNet:IsWhiteListed(values.required_string(args, "userid")) == true
end

function commands.whitelist(args)
    local userid = values.required_string(args, "userid")
    TheNet:AddToWhiteList(userid)
    if TheNet:IsWhiteListed(userid) ~= true then wire.indeterminate() end
    return json.null
end

function commands.unwhitelist(args)
    local userid = values.required_string(args, "userid")
    TheNet:RemoveFromWhiteList(userid)
    if TheNet:IsWhiteListed(userid) == true then wire.indeterminate() end
    return json.null
end

function commands.reload_permissions()
    TheNet:LoadPermissionLists()
    return true
end

local function living_player(args)
    local player = LookupPlayerInstByUserID(values.required_string(args, "userid"))
    if player and not IsEntityDeadOrGhost(player) and not player:HasTag("corpse") then
        return player
    end
end

function commands.set_vitals(args)
    local player = living_player(args)
    if player == nil then
        return false
    end
    local percentages = {}
    for _, name in ipairs({ "health", "hunger", "sanity", "moisture" }) do
        local value = values.optional_number(args, name)
        if value ~= nil and (value < 0 or value > 1) then
            error(name .. " must be between 0 and 1")
        end
        percentages[name] = value
    end
    local temperature = values.optional_number(args, "temperature")
    local changed = false
    for _, name in ipairs({ "health", "hunger", "sanity", "moisture" }) do
        local value = percentages[name]
        if value ~= nil and player.components[name] ~= nil then
            player.components[name]:SetPercent(value)
            changed = true
        end
    end
    if temperature ~= nil and player.components.temperature ~= nil then
        player.components.temperature:SetTemperature(temperature)
        changed = true
    end
    return changed
end

function commands.kill_player(args)
    local player = living_player(args)
    local health = player and player.components.health
    if health == nil then
        return false
    end
    health:SetPercent(0)
    local dead = health:IsDead()
    if dead and player.components.oldager ~= nil then
        -- A pending heal from Wanda's Ageless Watch can restore health on the next tick.
        player.components.oldager:StopDamageOverTime()
    end
    return dead
end

function commands.revive(args)
    local player = LookupPlayerInstByUserID(values.required_string(args, "userid"))
    if player == nil then
        return false
    end
    if player:HasTag("playerghost") then
        player:PushEvent("respawnfromghost")
        return true
    end
    if player:HasTag("corpse") then
        player:PushEvent("respawnfromcorpse")
        return true
    end
    return false
end

function commands.despawn(args)
    local player = LookupPlayerInstByUserID(values.required_string(args, "userid"))
    if player == nil or not player:IsValid() then
        return false
    end
    player:DoTaskInTime(0, function(value)
        TheWorld:PushEvent("ms_playerdespawnanddelete", value)
    end)
    return true
end

function commands.migrate(args)
    local player = LookupPlayerInstByUserID(values.required_string(args, "userid"))
    local world_id = values.required_string(args, "shard_id")
    local portal_id = values.required_integer(args, "portal_id", 1)
    if player == nil
        or not player:IsValid()
        or player._despawning
        or not Shard_IsWorldAvailable(world_id) then
        return false
    end
    TheWorld:PushEvent("ms_playerdespawnandmigrate", {
        player = player,
        portalid = portal_id,
        worldid = world_id,
    })
    return true
end

function commands.teleport(args)
    local player = LookupPlayerInstByUserID(values.required_string(args, "userid"))
    if player == nil then
        return false
    end
    local x = values.optional_number(args, "x")
    local y = values.optional_number(args, "y")
    local z = values.optional_number(args, "z")
    if x == nil or y == nil or z == nil then
        error("x, y, and z are required")
    end
    if player.Physics ~= nil then
        player.Physics:Teleport(x, y, z)
    else
        player.Transform:SetPosition(x, y, z)
    end
    return true
end

function commands.give(args)
    local userid = values.required_string(args, "userid")
    local prefab = string.lower(values.required_string(args, "item"))
    local count = values.required_integer(args, "count", 1)
    if count > MAX_GIVE_ITEMS then
        error("count must not exceed " .. tostring(MAX_GIVE_ITEMS))
    end
    local player = LookupPlayerInstByUserID(userid)
    if player == nil or player.components.inventory == nil then
        return 0
    end
    if not PrefabExists(prefab) then
        return 0
    end
    return apply_change(function()
        local created = 0
        for _ = 1, count do
            local item = SpawnPrefab(prefab)
            if item ~= nil and item.components.inventoryitem ~= nil then
                player.components.inventory:GiveItem(item)
                created = created + 1
            elseif item ~= nil then
                item:Remove()
            end
        end
        return created
    end)
end

local function visit_carried(inventory, consume)
    local overflow = inventory:GetOverflowContainer()
    local readonly = overflow and overflow.readonlycontainer
    if consume(inventory, readonly and overflow) then return end
    -- Native inventory consumption includes loose backpack contents. GiveItem also uses its pouches.
    local carried = { inventory, not readonly and overflow or nil }
    for _, storage in ipairs(carried) do
        for _, pouch in ipairs(storage:GetSpecializedContainers() or {}) do
            if not pouch.readonlycontainer then
                if consume(pouch) then return end
                carried[#carried + 1] = pouch
            end
        end
    end
end

function commands.remove(args)
    local player = LookupPlayerInstByUserID(values.required_string(args, "userid"))
    if player == nil or player.components.inventory == nil then
        return 0
    end
    local prefab = string.lower(values.required_string(args, "item"))
    local count = values.required_integer(args, "count", 1)
    local removed = 0
    local function consume(storage, readonly_overflow)
        local needed = count - removed
        local _, found = storage:Has(prefab, needed)
        if readonly_overflow then
            -- Inventory:Has counts read-only backpack slots that ConsumeByName skips.
            local _, locked = readonly_overflow:Has(prefab, needed)
            found = found - locked
        end
        local amount = math.min(found, needed)
        if amount > 0 then
            -- A Mod can raise after changing the stack inside ConsumeByName.
            removed = removed + amount
            storage:ConsumeByName(prefab, amount)
        end
        return removed == count
    end
    local ok, err = pcall(visit_carried, player.components.inventory, consume)
    if not ok then
        if removed > 0 then wire.indeterminate() end
        error(err, 0)
    end
    return removed
end

function commands.execute_json(args)
    local source = values.required_string(args, "source")
    local callback, message = loadstring(source, "@dst-server-sdk")
    if callback == nil then
        error(message)
    end
    local result = callback()
    return result == nil and json.null or result
end

return commands
