local json = require("json")
local telemetry = require("dst_server.telemetry")
local values = require("dst_server.values")
local wire = require("dst_server.wire")
local bootstrap = {}
local options
local component
local started = false
local announced = false
local recovery_requested = false

local function publish(record)
    record.nonce = options ~= nil and options.nonce or json.null
    local ok, line = pcall(wire.encode_line, "DST_DRIVER|", wire.encode, record)
    return ok and telemetry.write(line)
end

function bootstrap.report(category)
    publish({ error = category, generation = options ~= nil and options.generation or json.null })
end

local function send_control(record)
    record.nonce = options ~= nil and options.nonce or json.null
    record.generation = options ~= nil and options.generation or json.null
    TheSim:LuaPrintRemote(wire.encode_line("DST_CONTROL|", wire.encode, record) .. "\n")
end

function bootstrap.shutdown_activity(presence)
    send_control({ event = "shutdown_activity", presence = presence })
end

local function control(record)
    local ok = pcall(send_control, record)
    if not ok then bootstrap.report("publication_failed") end
    return ok
end

local function configure(encoded)
    local document = wire.decode(encoded)
    assert(wire.is_object(document))
    local value = document.driver
    assert(wire.is_object(value))
    recovery_requested = wire.is_object(value.control) and value.control.recovery ~= nil
    assert(values.is_ulid(value.nonce))
    assert(wire.is_object(value.recording) and type(value.recording.statistics) == "boolean"
        and type(value.recording.game_logs) == "boolean")
    for key in pairs(value) do
        assert(key == "nonce" or key == "recording" or key == "control")
    end
    local generation = TheSim:GetNumLaunches()
    assert(values.is_safe_integer(generation))
    if value.control ~= nil then
        assert(wire.is_object(value.control))
        for key in pairs(value.control) do
            assert(key == "recovery" or key == "regenerate" or (key == "capture_generation" and value.control[key] == true))
        end
        local next_world = value.control.regenerate
        if next_world ~= nil then
            assert(wire.is_object(next_world) and values.is_safe_integer(next_world.generation))
            values.required_integer(next_world, "seed", 0, 4294967295)
        end
        if value.control.recovery ~= nil then
            assert(wire.is_object(value.control.recovery))
            require("dst_server.recovery").validate(value.control.recovery)
        end
    end
    return {
        nonce = value.nonce,
        recording = value.recording,
        generation = generation,
        control = value.control,
    }
end

-- Keep the original JSON byte-for-byte after the worldgen VM consumes the seed.
function bootstrap.encode_worldgen(data)
    local encoded = json.encode(data)
    local control = options and options.control
    local next_world = control and control.regenerate
    if next_world and next_world.generation == options.generation then
        assert(encoded:sub(1, 1) == "{")
        control.regenerate = nil
        return '{"_dst_seed":' .. tostring(next_world.seed) .. ',' .. encoded:sub(2)
    end
    return encoded
end

local function announce()
    if options == nil or announced then return end
    announced = true
    if not publish({ generation = options.generation }) then
        bootstrap.report("publication_failed")
    end
end

local function hook_world_spawn()
    local original = SpawnPrefabFromSim
    if type(original) ~= "function" then
        bootstrap.report("installation_failed")
        return false
    end
    local watch_spawn
    local function after_spawn(...)
        local guid = ...
        local inst = watch_spawn and Ents[guid]
        if inst ~= nil and inst == TheWorld and inst.ismastersim then
            if SpawnPrefabFromSim == watch_spawn then SpawnPrefabFromSim = original end
            watch_spawn = nil
            announce()
            if not pcall(inst.AddComponent, inst, "dst_server_runtime") then
                bootstrap.report("installation_failed")
            end
        end
        return ...
    end
    watch_spawn = function(...)
        -- A mod installed after us may still call this wrapper after the world has spawned.
        if watch_spawn == nil then return original(...) end
        return after_spawn(original(...))
    end
    SpawnPrefabFromSim = watch_spawn
    return true
end

local function hook_world_generation()
    local generate = ShardIndex and ShardIndex.OnGenerateNewWorld
    if type(generate) ~= "function" then return end
    ShardIndex.OnGenerateNewWorld = function(self, data, metadata, session, callback)
        if type(callback) ~= "function" then return generate(self, data, metadata, session, callback) end
        return generate(self, data, metadata, session, function(...)
            pcall(function()
                control({
                    event = "generated_world",
                    session_id = session,
                    world_file = TheNet:GetWorldSessionFile(session) or json.null,
                })
            end)
            return callback(...)
        end)
    end
end

function bootstrap.install()
    if options == nil then return nil end
    announce()
    local ok = pcall(function() require("dst_server").install(options) end)
    if not ok then bootstrap.report("installation_failed") end
    return ok
end

function bootstrap.attach(runtime)
    component = runtime
    component:Initialize()
end

function bootstrap.ready()
    local ok, sent = pcall(function()
        return publish({ health = require("dst_server").health() })
    end)
    if not ok or not sent then bootstrap.report("publication_failed") end
end

function bootstrap.start()
    if started then return end
    started = true
    -- Register before reading asynchronous configuration: native index loading may finish first.
    local gate_ok, resolve_recovery = pcall(function() return require("dst_server.recovery").gate(control) end)
    if not gate_ok then
        resolve_recovery = nil
        telemetry.report("recovery_gate.install", "installation_failed")
    end
    if not hook_world_spawn() then return end

    local received = false
    local function abandon_configuration()
        if resolve_recovery then
            resolve_recovery(recovery_requested and { mode = "invalid" } or nil)
        elseif recovery_requested then
            control({ event = "recovery_failed", error = "invalid_configuration" })
            Shutdown()
        end
    end
    local function configured(success, encoded)
        if received then return end
        received = true
        local ok, value = pcall(function()
            assert(success)
            return configure(encoded)
        end)
        if not ok then
            bootstrap.report("configuration_failed")
            abandon_configuration()
            return
        end
        options = value
        if options.control and options.control.capture_generation then
            hook_world_generation()
        end
        local recovery = options.control and options.control.recovery
        local observed = telemetry.install("load_observer", function()
            assert(require("dst_server.load_observer").install(control))
        end)
        if recovery and (resolve_recovery == nil or not observed) then
            bootstrap.report("installation_failed")
            control({ event = "recovery_failed", error = "installation_failed" })
            Shutdown()
            return
        end
        if not pcall(function() require("dst_server.rpc").install(options) end) then
            bootstrap.report("installation_failed")
            abandon_configuration()
            options = nil
            return
        end
        if resolve_recovery ~= nil then
            resolve_recovery(recovery)
        end
        if component ~= nil and not pcall(component.Initialize, component) then
            bootstrap.report("installation_failed")
        end
    end
    if not pcall(TheSim.GetPersistentString, TheSim, "../dst_server_driver.json", configured) then
        configured(false)
    end
end

return bootstrap
