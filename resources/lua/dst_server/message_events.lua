local telemetry = require("dst_server.telemetry")
local values = require("dst_server.values")
local message_events = {}

local function wrap_after(global_name, stage, capture, skip)
    local original = _G[global_name]
    assert(type(original) == "function", global_name .. " is unavailable")
    local guarded = telemetry.guard(stage, capture)
    _G[global_name] = function(...)
        if skip and skip(...) then return original(...) end
        local results = telemetry.pack(original(...))
        guarded(...)
        return unpack(results, 1, results.n)
    end
end

function message_events.install_public_chat()
    wrap_after("Networking_Say", "player.public_chat", function(guid, userid, name, prefab, message, _, _, emote)
        if type(message) ~= "string" or #message > MAX_CHAT_INPUT_LENGTH and message:utf8len() > MAX_CHAT_INPUT_LENGTH then
            return
        end
        local sender = values.userid(userid)
        if sender == nil then
            local player = Ents[guid]
            if player ~= nil and player:IsValid() and player:HasTag("player") then
                sender = values.entity_userid(player)
            end
        end
        telemetry.emit("dst.player.public_chat", {
            userid = sender or json.null,
            name = name or json.null,
            prefab = prefab ~= "" and prefab or json.null,
            message = message,
            emote = not not emote,
        })
    end, function(...) return select(7, ...) end)
end

function message_events.install_dice()
    wrap_after("Networking_RollAnnouncement", "player.dice_rolled", function(userid, name, prefab, _, rolls, maximum)
        telemetry.emit("dst.player.dice_rolled", {
            userid = values.userid(userid) or json.null,
            name = name or json.null,
            prefab = prefab ~= "" and prefab or json.null,
            rolls = rolls,
            max = maximum,
        })
    end)
end

return message_events
