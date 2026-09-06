-- Install as modmain.lua in a local server-only mod for an isolated room.
-- Only the first simulation after startup is sampled.
AddSimPostInit(function()
    local world = GLOBAL.TheWorld
    if not world or not world.ismastersim then return end

    local period = GLOBAL.GetTickTime()
    local walltime = GLOBAL.walltime -- seconds, also used by scripts/profiler.lua
    local warmup, count = 120, 900
    local intervals, missed = {}, 0
    local prev_time, prev_tick
    local task
    task = world:DoPeriodicTask(period, function()
        local now, tick = walltime(), GLOBAL.GetTick()
        if warmup > 0 then
            warmup = warmup - 1
            if warmup == 0 then
                print("WORLDGEN_TICK_BEGIN", tick, period * 1000)
            end
        else
            intervals[#intervals + 1] = string.format("%.3f", (now - prev_time) * 1000)
            missed = missed + math.max(0, tick - prev_tick - 1)
            if #intervals == count then
                task:Cancel()
                for first = 1, count, 75 do
                    print("WORLDGEN_TICK_MS", table.concat(intervals, ",", first, math.min(first + 74, count)))
                end
                print("WORLDGEN_TICK_END", tick, missed)
            end
        end
        prev_time, prev_tick = now, tick
    end, 0)
end)
