local telemetry = require("dst_server.telemetry")
local values = require("dst_server.values")
local gameplay_events = {}

local function observe_method(component_name, method, stage, extract, publish)
    local component = require(component_name)
    local original = component[method]
    assert(type(original) == "function", method .. " is unavailable")
    local before = telemetry.guard(stage .. ".before", extract)
    local emit = telemetry.guard(stage .. ".emit", publish)
    local function completed(player, primary, detail, ...)
        if (...) == true then emit(player, primary, detail) end
        return ...
    end
    component[method] = function(...)
        local player, primary, detail = before(...)
        if not primary then return original(...) end
        return completed(player, primary, detail, original(...))
    end
end

local function harvest_extractor(snapshot)
    return function(self, player)
        -- The scythe passes TheWorld for each plant, then reports its total to the player.
        if player == nil or rawequal(player, TheWorld) or not player:HasTag("player") then return end
        local primary, detail = snapshot(self)
        return player, primary, detail
    end
end

function gameplay_events.install_picking()
    observe_method("components/pickable", "Pick", "harvest.pick", harvest_extractor(function(self)
        return self.inst.prefab
    end), function(player, source)
        telemetry.play("dst.player.picked", { player = values.entity_ref(player), source = source, count = 1 })
    end)
end

function gameplay_events.install_cooking()
    observe_method("components/stewer", "Harvest", "harvest.harvest", harvest_extractor(function(self)
        -- Harvest clears the product, including when a different player empties the pot.
        return self.product, values.userid(self.chef_id)
    end), function(player, product, chef_userid)
        telemetry.play("dst.player.dish_harvested", {
            player = values.entity_ref(player), product = product, chef_userid = chef_userid or json.null,
        })
    end)
end

function gameplay_events.install_deployment()
    observe_method("components/deployable", "Deploy", "deployment", function(self, point, player)
        -- Deploy can consume the item and already emits itemplanted for plants.
        if player and player:HasTag("player") and not self.inst:HasTag("deployedplant") then
            return player, self.inst.prefab, values.position(point)
        end
    end, function(player, item, position)
        telemetry.play("dst.player.item_deployed", {
            player = values.entity_ref(player), item = item, position = position,
        })
    end)
end

return gameplay_events
