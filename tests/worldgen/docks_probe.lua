local sequence

local function record(tag, ...)
    sequence = sequence + 1
    print("WG_DOCK", sequence, tag, ...)
end

local function saved(row)
    -- The stock JSON encoder rounds coordinates through Lua's tostring.
    local fields = {string.format('"x":%.17g,"z":%.17g', row.x, row.z)}
    for key, value in pairs(row) do
        if key ~= "x" and key ~= "z" then
            fields[#fields + 1] = json.encode(key)..":"..json.encode(value)
        end
    end
    return "{"..table.concat(fields, ",").."}"
end

local function dock_insert(prefab, list, row)
    table.insert(list, row)
    if sequence then record("A", prefab, #list, saved(row)) end
end

local function observe_docks(world, entities, width, height, config)
    sequence = 0
    record("BEGIN", width, height)
    local function markers(phase)
        for _, prefab in ipairs({config.center_prefab, config.direction_prefab, config.safety_prefab}) do
            for index, row in ipairs(entities[prefab] or {}) do
                record(phase, prefab, index, saved(row))
            end
        end
    end
    markers("IN")

    local tiles, observed = {}, {}
    function observed:GetTile(x, z)
        local value = world:GetTile(x, z)
        local index = z * width + x
        if tiles[index] == nil then
            record("R", x, z, value, 1)
            tiles[index] = value
        end
        return value
    end
    function observed:SetTile(x, z, value)
        local index = z * width + x
        record("W", x, z, assert(tiles[index]), value)
        tiles[index] = value
        return world:SetTile(x, z, value)
    end

    local random = math.random
    local function number(value)
        return value ~= nil and string.format("%.17g", value) or "-"
    end
    math.random = function(...)
        local low, high = ...
        local value = random(...)
        record("U", select("#", ...), number(low), number(high), number(value))
        return value
    end
    local ok, err = pcall(GenerateDocks, observed, entities, width, height, config)
    math.random = random
    if ok then
        markers("OUT")
        record("END")
    end
    sequence = nil
    if not ok then error(err, 0) end
end
