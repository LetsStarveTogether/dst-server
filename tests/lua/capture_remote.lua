local capture = {}

function capture.strip(line, prefix)
    assert(line:sub(1, #prefix) == prefix, "expected prefix " .. prefix)
    return line:sub(#prefix + 1)
end

function capture.decode(line, prefix, limit)
    return require("dst_server.wire").decode(capture.strip(line, prefix), limit)
end

function capture.decode_json(line, prefix)
    return json.decode(capture.strip(line, prefix))
end

return setmetatable(capture, {
    __call = function(_, callback)
        TheSim = TheSim or {}
        TheSim.LuaPrintRemote = function(_, line)
            assert(line:sub(-1) == "\n", "SDK output must include its newline")
            callback(line:sub(1, -2))
        end
    end,
})
