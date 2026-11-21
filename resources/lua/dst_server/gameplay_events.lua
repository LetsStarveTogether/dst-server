local telemetry = require("dst_server.telemetry")
local values = require("dst_server.values")
local wire = require("dst_server.wire")
local gameplay_events = {}

-- Observe successful calls without changing the native result tuple.
local function observe(component_name, method, extract, publish, component)
    component = component or require("components/" .. component_name)
    local original = assert(component[method])
    local before = telemetry.guard(component_name .. ".before", extract)
    local after = telemetry.guard(component_name .. ".after", function(data, cleanup, ok, ...)
        if cleanup then cleanup() end
        if ok and data then publish(data, ...) end
    end, true)
    local function completed(data, cleanup, ok, ...)
        after(data, cleanup, ok, ...)
        if not ok then error((...), 0) end
        return ...
    end
    component[method] = function(...)
        local data, cleanup = before(...)
        if not data and not cleanup then return original(...) end
        return completed(data, cleanup, pcall(original, ...))
    end
end

local function tally(products, prefab, stack)
    products[prefab] = (products[prefab] or 0) + (stack and stack:StackSize() or 1)
end

local function add(products, loot)
    if loot and loot.prefab then tally(products, loot.prefab, loot.components and loot.components.stackable) end
end

local function collect(inst, event, products, record)
    record = record or add
    local capture = telemetry.guard("production." .. event, function(_, data)
        local loot = data.loot
        if loot.prefab then record(products, loot)
        else for _, item in ipairs(loot) do record(products, item) end end
    end)
    inst:ListenForEvent(event, capture)
    return function() inst:RemoveEventCallback(event, capture) end
end

-- Only a scoped scythe call can attribute Pick(TheWorld) to a specific player.
local area
function gameplay_events.install_picking()
    if ACTIONS and ACTIONS.SCYTHE then
        observe("scythe", "fn", function(act)
            area = { player = act.doer, count = 0, products = {} }
            return nil, function() area = nil end
        end, nil, ACTIONS.SCYTHE)
    end
    observe("pickable", "Pick", function(self, player)
        local batch = player == TheWorld and area or nil
        if not batch and not values.is_player(player) then return end
        local products = {}
        local stop
        if self.droppicked then
            stop = collect(self.inst, "loot_prefab_spawned", products)
        elseif not batch then
            -- Inventory insertion may merge the stack and remove the original entity.
            stop = collect(player, "picksomething", products)
        end
        -- Both cacti spawn the flower separately in onpickedfn, then clear has_flower.
        local flower = self.product == "cactus_meat" and self.inst.has_flower or nil
        return { player = not batch and values.entity_ref(player) or nil, source = self.inst.prefab, flower = flower,
            count = 1, products = products, batch = batch }, stop
    end, function(data, success, loot)
        if not success then return end
        if not next(data.products) then
            for _, item in ipairs(loot or {}) do add(data.products, item) end
        end
        if data.flower then data.products.cactus_flower, data.flower = 1, nil end
        local batch = data.batch
        if batch then
            if next(data.products) then batch.count = batch.count + 1 end
            for item, count in pairs(data.products) do
                batch.products[item] = (batch.products[item] or 0) + count
            end
        else
            if not next(data.products) then data.products = nil end
            telemetry.play("dst.player.picked", data)
        end
    end)
    observe("harvestable", "Harvest", function(self, player)
        if values.is_player(player) then
            return { player = values.entity_ref(player), source = values.entity_ref(self.inst),
                products = self.product and self.produce > 0 and { [self.product] = self.produce } or nil }
        end
    end, function(data, success)
        if success then telemetry.play("dst.player.harvested", data) end
    end)
end

local working = {}
-- Work callbacks can resize the stack after SpawnLootPrefab, then remove the entity.
local function remember_drop(drops, loot)
    drops[#drops + 1] = { prefab = loot.prefab, stack = loot.components and loot.components.stackable }
end

local function work_products(drops)
    if not drops[1] then return end
    local products = {}
    for _, drop in ipairs(drops) do tally(products, drop.prefab, drop.stack) end
    return products
end

function gameplay_events.install_work()
    -- Ice and salt can drop before, or instead of, finishedwork.
    observe("workable", "WorkedBy_Internal", function(self, worker)
        if not values.is_player(worker) then return end
        local data = { player = values.entity_ref(worker), target = values.entity_ref(self.inst),
            drops = {}, action_id = self.action and self.action.id or json.null }
        local stop = collect(self.inst, "loot_prefab_spawned", data.drops, remember_drop)
        working[worker] = data
        return data, function()
            working[worker] = nil
            stop()
        end
    end, function(data)
        if not data.finished and data.drops[1] then
            data.products, data.drops = work_products(data.drops), nil
            telemetry.play("dst.player.work_yield", data)
        end
    end)
end

function gameplay_events.install_cooking()
    observe("cooker", "CookItem", function(_, _, chef)
        if values.is_player(chef) then return { player = values.entity_ref(chef) } end
    end, function(data, item)
        if not item then return end
        data.chef_userid, data.product, data.products = data.player.userid, item.prefab, {}
        add(data.products, item)
        telemetry.play("dst.player.dish_harvested", data)
    end)
    observe("stewer", "Harvest", function(self, player)
        if not values.is_player(player) or not self.product then return end
        local recipe = require("cooking").GetRecipe(self.inst.prefab, self.product)
        return { player = values.entity_ref(player), product = self.product,
            chef_userid = values.userid(self.chef_id) or json.null, products = { [self.product] = recipe and recipe.stacksize or 1 } }
    end, function(data, success)
        if success then telemetry.play("dst.player.dish_harvested", data) end
    end)
end

-- Ocean fish are still in flight at fishcaught. Only a landed item inherits their weight.
local catches
function gameplay_events.install_fishing()
    local function land(source, item)
        local data = catches[source]
        if data then
            catches[source] = nil
            data.products = wire.object({})
            add(data.products, item)
        end
        return data
    end
    local function publish(data) telemetry.play("dst.player.fished", data) end
    observe("weighable", "CopyWeighable", function(self, source)
        return land(source, self.inst)
    end, publish)
    observe("weighable", "SetPlayerAsOwner", function(self, owner)
        if not owner then return land(self) end
    end, publish)
    catches = setmetatable({}, { __mode = "k" })
end

function gameplay_events.install_deployment()
    local planting = {}
    local function before(self, point, player)
        if not values.is_player(player) then return end
        if self.inst:HasTag("deployedplant") or self.plant then
            planting[player] = self.inst.prefab
            return nil, function() planting[player] = nil end
        end
        return { player = values.entity_ref(player), item = self.inst.prefab, position = values.position(point) }
    end
    local function after(data, success)
        if success then telemetry.play("dst.player.item_deployed", data) end
    end
    observe("deployable", "Deploy", before, after)
    observe("farmplantable", "Plant", before, after)
    TheWorld:ListenForEvent("itemplanted", telemetry.guard("world.itemplanted", function(_, data)
        if values.is_player(data.doer) then
            telemetry.play("dst.player.planted", {
                player = values.entity_ref(data.doer), item = planting[data.doer], position = values.position(data.pos),
            })
        end
    end))
end

function gameplay_events.attach(player, result)
    local function listen(event, fn)
        player:ListenForEvent(event, telemetry.guard("player." .. event, fn))
    end
    local function crafted(kind, data)
        local recipe, item = data.recipe, data.item.prefab
        local function publish(count)
            result("dst.player.crafted", { kind = kind, item = item, recipe = recipe.name,
                products = { [item] = count or recipe.numtogive or 1 } })
        end
        local override = recipe.override_numtogive_fn
        if kind == "structure" then publish(1)
        elseif not override then publish()
        else
            -- Builder calls this just after builditem. Observe its single (possibly random) roll.
            local capture = telemetry.guard("player.craft_quantity", publish)
            recipe.override_numtogive_fn = function(...)
                recipe.override_numtogive_fn = override
                local count = override(...)
                capture(count)
                return count
            end
        end
    end
    listen("builditem", function(_, data) crafted("item", data) end)
    listen("buildstructure", function(_, data) crafted("structure", data) end)
    listen("fishingcollect", function(_, data)
        local fish = data.fish.prefab
        result("dst.player.fished", { method = "inland", fish = fish, products = { [fish] = 1 } })
    end)
    listen("fishcaught", function(_, data)
        local fish = data.fish
        local weight = fish.components.weighable
        local catch = { method = "ocean", fish = fish.prefab, player = values.entity_ref(player) }
        if catches and weight and fish.fish_def then catches[weight] = catch
        else telemetry.play("dst.player.fished", catch) end
    end)
    listen("picksomethingfromaoe", function(_, data)
        local count = data.harvestedcount
        local batch = area
        if count > 0 then
            local known = batch and batch.player == player and batch.count == count
            result("dst.player.picked", { source = json.null, count = count, products = known and batch.products or nil })
        end
    end)
    listen("finishedwork", function(_, data)
        local work = working[player]
        if work then work.finished = true end
        result("dst.player.finished_work", {
            target = work and work.target or values.entity_ref(data.target),
            action_id = data.action and data.action.id or json.null,
            products = work and work_products(work.drops) or nil,
        })
    end)
end

return gameplay_events
