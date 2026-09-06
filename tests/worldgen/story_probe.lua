-- Included just before "return Story" in the isolated server's map/storygen.lua.
local region, graphs, order, external, layouts
local function row(kind, ...)
    return table.concat({kind, ...}, "\t")
end

local generate = Story.GenerateNodesForRegion
function Story:GenerateNodesForRegion(tasks, ...)
    region = tasks == self.region_tasksets.mainland and "mainland" or "lunar"
    graphs, order, external, layouts = {}, {}, {}, {}
    return generate(self, tasks, ...)
end

local add_child = Graph.AddChild
function Graph:AddChild(child)
    if region and self.id == "GAME_root" then
        graphs[child.id] = { nodes = {}, edges = {} }
        table.insert(order, child.id)
    end
    return add_child(self, child)
end

local add_node = Graph.AddNodeByNode
function Graph:AddNodeByNode(node)
    if region then
        local d = node.data
        table.insert(graphs[self.id].nodes, row("N", node.id, d.name or "",
            d.entrance and "1" or "0", d.random_node_entrance_weight or 1, d.random_node_exit_weight or 1))
    end
    return add_node(self, node)
end

local function record_edge(target, kind, left, right)
    table.insert(target, row(kind, left.id, right.id))
    if region == "mainland" then print("WORLDGEN_STORY_EDGE", region, right.id, left.id) end
end

local add_edge = Graph.AddEdgeByNode
function Graph:AddEdgeByNode(id, left, right, ...)
    if region then record_edge(graphs[self.id].edges, "E", left, right) end
    return add_edge(self, id, left, right, ...)
end

local lock = Graph.LockGraph
function Graph:LockGraph(id, left, right, ...)
    if region then record_edge(external, "X", left, right) end
    return lock(self, id, left, right, ...)
end

function Story:ProbeLayout(task, node, name)
    if region then table.insert(layouts, row("L", task, node, name)) end
end

local insert_pieces = Story.InsertAdditionalSetPieces
function Story:InsertAdditionalSetPieces(...)
    insert_pieces(self, ...)
    local function emit(line) print("WORLDGEN_STORY", region, line) end
    for _, id in ipairs(order) do
        emit(row("T", id))
        for _, n in ipairs(graphs[id].nodes) do emit(n) end
        for _, e in ipairs(graphs[id].edges) do emit(e) end
    end
    for _, e in ipairs(external) do emit(e) end
    for _, l in ipairs(layouts) do emit(l) end
    emit("END")
    if region == "__NEXT_DRAW_REGION__" then
        print("WORLDGEN_STORY_RNG", region, string.format("%.17g", math.random()))
    end
    region = nil
end
