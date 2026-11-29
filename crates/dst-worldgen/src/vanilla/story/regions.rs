use anyhow::{Context, Result, ensure};
use serde::Serialize;

use super::{RegionLinks, RoomGraph, RoomNode};
use crate::vanilla::{WorldRng, table::LuaTable};

/// Shuffled indices of the mainland's 3 by 3 grid, numbered from zero as x * 3 + y.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct BucketOrder([usize; 9]);

impl BucketOrder {
    pub(super) fn shuffle(rng: &mut WorldRng) -> Result<Self> {
        let mut order = std::array::from_fn(|i| i);
        ensure!(
            rng.shuffle(&mut order).len() == order.len(),
            "cannot sort mainland buckets with a nil entry"
        );
        Ok(Self(order))
    }
}

struct Site<'a> {
    id: &'a str,
    task: &'a str,
    pos: [f64; 2],
    blank: bool,
}

/// Select the two mainland nodes used to connect the lunar island.
/// `site_position` supplies GetSite coordinates after the initial 100 Voronoi passes.
pub fn mainland_endpoints(
    graphs: &[RoomGraph],
    order: BucketOrder,
    mut site_position: impl FnMut(&str) -> Option<[f64; 2]>,
) -> Result<[&str; 2]> {
    let mut terrain = LuaTable::new();
    for graph in graphs {
        // Story.TERRAIN contains generated tasks. The synthetic loop is only in root.children.
        if !graph.task.starts_with("LOOP_BLANK") {
            terrain.insert_new(graph.task, graph);
        }
    }
    let mut sites = LuaTable::new();
    let mut lo = [f64::INFINITY; 2];
    let mut hi = [f64::NEG_INFINITY; 2];
    for (task, graph) in terrain.entries() {
        for index in graph.table_order() {
            let node = &graph.nodes[index];
            if node.id == "START" {
                continue; // The independent player start has no node.data.task.
            }
            let id = node.id.as_str();
            let pos =
                site_position(id).with_context(|| format!("missing site position for {id}"))?;
            ensure!(
                pos.iter().all(|v| v.is_finite()),
                "invalid site position for {id}"
            );
            for axis in 0..2 {
                lo[axis] = lo[axis].min(pos[axis]);
                hi[axis] = hi[axis].max(pos[axis]);
            }
            sites.insert_new(
                id,
                Site {
                    id,
                    task,
                    pos,
                    blank: node.site_data()?.kind == 1,
                },
            );
        }
    }
    let mut sites: Vec<_> = sites.entries().map(|(_, site)| site).collect();
    let lo = lo.map(|v| (v - 5.0).floor());
    let hi = hi.map(|v| (v + 5.0).ceil());
    let size = [hi[0] - lo[0], hi[1] - lo[1]];
    let width = size[0].max(size[1]);
    ensure!(
        width.is_finite() && width > 0.0,
        "invalid mainland site bounds"
    );
    let offset: [f64; 2] = std::array::from_fn(|k| -lo[k] + (width - size[k]) * 0.5);
    let mut counts = [0usize; 9];
    for site in &mut sites {
        site.pos[0] += offset[0];
        site.pos[1] += offset[1];
        let [x, y] = site.pos.map(|v| (v / width * 3.0) as usize);
        ensure!(x < 3 && y < 3, "site {} outside the mainland grid", site.id);
        counts[x * 3 + y] += 1;
    }

    let mut buckets = order.0;
    sort_buckets(&mut buckets, &counts);
    let bucket = if buckets[0] == 4 {
        buckets[1]
    } else {
        buckets[0]
    };
    let x = bucket / 3;
    let y = bucket % 3;
    // Pairs of points on the outer boundary, in thirds of the box width.
    const EDGE: [[[[u8; 2]; 2]; 3]; 3] = [
        [[[0, 1], [1, 0]], [[1, 0], [2, 0]], [[2, 0], [3, 1]]],
        [[[0, 1], [0, 2]], [[0, 0], [0, 0]], [[3, 1], [3, 2]]],
        [[[0, 2], [1, 3]], [[1, 3], [2, 3]], [[2, 3], [3, 2]]],
    ];
    let [a, mut b] = EDGE[y][x].map(|point| point.map(|v| f64::from(v) * width / 3.0));
    let empty = counts[bucket] == 0;
    let outer = [x as f64 * width / 2.0, y as f64 * width / 2.0];
    let first = nearest(&sites, if empty { outer } else { a }, None)?;
    if empty && distance(first.pos, a) >= distance(first.pos, b) {
        b = a;
    }
    let second = nearest(&sites, b, Some(first.task))?;
    Ok([first.id, second.id])
}

fn distance(a: [f64; 2], b: [f64; 2]) -> f64 {
    let x = a[0] - b[0];
    let y = a[1] - b[1];
    x * x + y * y
}

fn nearest<'s, 'id>(
    sites: &'s [Site<'id>],
    point: [f64; 2],
    exclude: Option<&str>,
) -> Result<&'s Site<'id>> {
    sites
        .iter()
        .filter(|s| !s.blank && Some(s.task) != exclude)
        .min_by(|a, b| distance(a.pos, point).total_cmp(&distance(b.pos, point)))
        .context("missing mainland endpoint in a distinct task")
}

/// Lua 5.1 table.sort permutes equal counts. The first two entries decide the target.
fn sort_buckets(data: &mut [usize], counts: &[usize; 9]) {
    if data.len() < 2 {
        return;
    }
    let hi = data.len() - 1;
    let mid = hi / 2;
    if counts[data[hi]] < counts[data[0]] {
        data.swap(0, hi);
    }
    if hi == 1 {
        return;
    }
    if counts[data[mid]] < counts[data[0]] {
        data.swap(mid, 0);
    } else if counts[data[hi]] < counts[data[mid]] {
        data.swap(mid, hi);
    }
    if hi == 2 {
        return;
    }
    let pivot = counts[data[mid]];
    data.swap(mid, hi - 1);
    let (mut left, mut right) = (0, hi - 1);
    loop {
        left += 1;
        right -= 1;
        while counts[data[left]] < pivot {
            left += 1;
        }
        while counts[data[right]] > pivot {
            right -= 1;
        }
        if right < left {
            break;
        }
        data.swap(left, right);
    }
    data.swap(left, hi - 1);
    let (low, high) = data.split_at_mut(left);
    sort_buckets(low, counts);
    sort_buckets(&mut high[1..], counts);
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegionBridge {
    pub graph: RoomGraph,
    pub external_edges: [[String; 2]; 2],
}

/// Build the two four-site ocean connections from the selected mainland and lunar endpoints.
/// LinkRegions registers each group once and again before inserting each site into the engine.
pub fn lunar_bridges(endpoints: [&str; 2], lunar: &RegionLinks) -> [RegionBridge; 2] {
    let lunar_nodes = [&lunar.entrance_node, &lunar.final_node];
    std::array::from_fn(|i| {
        let task = ["REGION_LINK_1", "REGION_LINK_2"][i];
        let nodes: Vec<_> = (1..=4)
            .map(|n| RoomNode {
                id: format!("{task}:REGION_LINK_SUB_{n}"),
                name: "REGION_LINK_SUB",
                template: "REGION_LINK_SUB",
                entrance: false,
                entrance_weight: 1,
                exit_weight: 1,
            })
            .collect();
        let external_edges = [
            [endpoints[i].to_owned(), nodes[0].id.clone()],
            [nodes[2].id.clone(), lunar_nodes[i].clone()],
        ];
        let graph = RoomGraph {
            task,
            nodes,
            edges: vec![[0, 1], [1, 2], [2, 3], [0, 3]],
        };
        RegionBridge {
            graph,
            external_edges,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_grid_selects_distinct_tasks_in_lua_tie_order() {
        // Evaluated with build 763928's FindMainlandNodesForNewRegion on these eight sites.
        // Stable sorting changes the first endpoint. Allowing blank sites changes the second.
        let coords = [
            [159, 181],
            [193, 47],
            [163, 81],
            [198, 13],
            [32, 91],
            [169, 71],
            [176, 35],
            [64, 115],
        ];
        let graphs = [("A", 1..4), ("B", 4..6), ("C", 6..9)].map(|(task, ids)| {
            let nodes = ids
                .map(|id| {
                    let template = if id == 8 { "blocker_blank" } else { "Clearing" };
                    RoomNode {
                        id: format!("N{id}"),
                        name: template,
                        template,
                        entrance: false,
                        entrance_weight: 1,
                        exit_weight: 1,
                    }
                })
                .collect();
            RoomGraph {
                task,
                nodes,
                edges: vec![],
            }
        });
        let order = BucketOrder([7, 3, 4, 0, 5, 1, 2, 6, 8]);
        let selected = mainland_endpoints(&graphs, order, |name| {
            let id: usize = name.strip_prefix('N')?.parse().ok()?;
            Some(coords[id - 1].map(f64::from))
        })
        .unwrap();
        assert_eq!(selected, ["N1", "N5"]);
    }
}
