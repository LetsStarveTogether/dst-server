use std::collections::HashMap;

use anyhow::Result;
use serde::Serialize;

use super::{CaveStory, ConnectedRegions, LuaTable, RoomGraph, RoomNode, terrain::Terrain};
use crate::vanilla::geometry::{
    SiteCell,
    frame::TileFrame,
    ownership::{measure_sites, measure_sites_cached},
    site_cells,
};

/// Story rooms and the tile ownership grid immediately before object placement.
#[derive(Debug, Clone, Serialize)]
pub struct EncodedTopology<'a> {
    pub side: u32,
    /// The order of `map.topology.ids` and `map.topology.nodes` at this stage.
    pub nodes: Vec<TopologyNode<'a>>,
    /// Room tile IDs in row order. Zero is unassigned.
    pub node_id_tiles: Vec<u16>,
}

/// The site measurements written by the game's Graph:SaveEncode on a small vanilla shard.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TopologyNode<'a> {
    pub id: &'a str,
    /// ID used by `node_id_tiles`. Synthetic loop connectors have no tile ID.
    pub tile_id: Option<u16>,
    /// Numeric `NODE_TYPE` from the room definition.
    pub kind: u8,
    /// Number of integer tile positions assigned to the site's geometric area, including void.
    pub area: u32,
    /// World coordinates centered on the map, in the same units as saved entities.
    pub position: [i32; 2],
    /// World coordinates rounded down to the hundredth, as stored by SaveEncode.
    pub centroid: [f64; 2],
    /// Ordered world-space vertices of the saved room, including repeated edge endpoints.
    pub polygon: Vec<[i32; 2]>,
}

impl EncodedTopology<'_> {
    pub(super) fn validate_areas(&self) -> Result<()> {
        if let Some(node) = self.nodes.iter().find(|node| !node.meets_minimum_area()) {
            return Err(super::attempts::AttemptRejected(format!(
                "site {} area < 8: {}",
                node.id, node.area
            ))
            .into());
        }
        Ok(())
    }
}

impl TopologyNode<'_> {
    /// Before object placement the game requires 8 tiles, except in loop connector nodes.
    pub fn meets_minimum_area(&self) -> bool {
        self.area >= 8 || self.tile_id.is_none()
    }
}

pub(super) fn graph_order<'a>(
    graphs: impl IntoIterator<Item = &'a RoomGraph>,
) -> Vec<&'a RoomGraph> {
    let mut children = LuaTable::new();
    for graph in graphs {
        children.insert_new(graph.task, graph);
    }
    children.entries().map(|(_, graph)| graph).collect()
}

fn ordered_nodes(graphs: Vec<&RoomGraph>) -> Vec<&RoomNode> {
    graphs
        .into_iter()
        .flat_map(|graph| {
            graph
                .table_order()
                .into_iter()
                .map(|index| &graph.nodes[index])
        })
        .collect()
}

impl ConnectedRegions<'_> {
    /// Rooms in save order, before ocean layouts append their own nodes.
    pub fn topology_nodes(&self) -> Vec<&RoomNode> {
        ordered_nodes(self.topology_graphs())
    }

    pub(in crate::vanilla) fn topology_graphs(&self) -> Vec<&RoomGraph> {
        graph_order(self.graphs())
    }

    /// Measure the story's sites in save order, including blank rooms and synthetic bridges.
    pub fn topology(&self) -> Result<EncodedTopology<'_>> {
        let frame = self.terrain_frame()?;
        let cells = site_cells(frame.side, &frame.sites)?;
        EncodedTopology::measure(self.topology_nodes(), &frame, &cells)
    }

    #[cfg(test)]
    pub(super) fn topology_from_cells(
        &self,
        frame: &TileFrame<'_>,
        cells: &[SiteCell<'_>],
    ) -> Result<EncodedTopology<'_>> {
        EncodedTopology::measure(self.topology_nodes(), frame, cells)
    }

    pub(super) fn topology_from_terrain(
        &self,
        frame: &TileFrame<'_>,
        terrain: &Terrain<'_>,
    ) -> Result<EncodedTopology<'_>> {
        EncodedTopology::measure_cached(self.topology_nodes(), frame, terrain)
    }
}

impl CaveStory {
    pub(in crate::vanilla) fn topology_graphs(&self) -> Vec<&RoomGraph> {
        graph_order(&self.region.graphs)
    }

    /// Measure the rooms and tile ownership written by SaveEncode on this cave attempt.
    pub fn topology(&self) -> Result<EncodedTopology<'_>> {
        let frame = self.terrain_frame()?;
        let cells = site_cells(frame.side, &frame.sites)?;
        EncodedTopology::measure(ordered_nodes(self.topology_graphs()), &frame, &cells)
    }

    #[cfg(test)]
    pub(super) fn topology_from_cells(
        &self,
        frame: &TileFrame<'_>,
        cells: &[SiteCell<'_>],
    ) -> Result<EncodedTopology<'_>> {
        EncodedTopology::measure(ordered_nodes(self.topology_graphs()), frame, cells)
    }

    pub(super) fn topology_from_terrain(
        &self,
        frame: &TileFrame<'_>,
        terrain: &Terrain<'_>,
    ) -> Result<EncodedTopology<'_>> {
        EncodedTopology::measure_cached(ordered_nodes(self.topology_graphs()), frame, terrain)
    }
}

impl<'a> EncodedTopology<'a> {
    fn measure(
        rooms: Vec<&'a RoomNode>,
        frame: &TileFrame<'_>,
        cells: &[SiteCell<'_>],
    ) -> Result<Self> {
        let indices: HashMap<_, _> = frame
            .sites
            .iter()
            .enumerate()
            .map(|(index, site)| (site.id, index))
            .collect();
        let order: Vec<_> = rooms.iter().map(|room| indices[room.id.as_str()]).collect();
        let (measurements, node_id_tiles) = measure_sites(frame.side, &frame.sites, cells, &order);
        Self::finish(rooms, frame, cells, order, measurements, node_id_tiles)
    }

    fn measure_cached(
        rooms: Vec<&'a RoomNode>,
        frame: &TileFrame<'_>,
        terrain: &Terrain<'_>,
    ) -> Result<Self> {
        let order: Vec<_> = rooms
            .iter()
            .map(|room| terrain.site_indices[room.id.as_str()])
            .collect();
        let (measurements, node_id_tiles) =
            measure_sites_cached(frame.side, &terrain.cells, terrain.site_tiles(), &order);
        Self::finish(
            rooms,
            frame,
            &terrain.cells,
            order,
            measurements,
            node_id_tiles,
        )
    }

    fn finish(
        rooms: Vec<&'a RoomNode>,
        frame: &TileFrame<'_>,
        cells: &[SiteCell<'_>],
        order: Vec<usize>,
        measurements: Vec<(u32, Option<u16>)>,
        node_id_tiles: Vec<u16>,
    ) -> Result<Self> {
        let world_position =
            |position: f32| (f64::from(position) - f64::from(frame.side) / 2.0) * 4.0;
        let world_tile = |position: f32| world_position(position).floor() as i32;
        let mut nodes = Vec::with_capacity(rooms.len());
        for ((room, index), (area, tile_id)) in rooms.into_iter().zip(order).zip(measurements) {
            let site = &frame.sites[index];
            nodes.push(TopologyNode {
                id: &room.id,
                tile_id,
                kind: room.site_data()?.kind,
                area,
                position: [site.x as f32, site.y as f32].map(world_tile),
                centroid: cells[index]
                    .centroid
                    .map(|v| (world_position(v) * 100.0).floor() / 100.0),
                polygon: cells[index]
                    .polygon
                    .iter()
                    .map(|p| p.map(world_tile))
                    .collect(),
            });
        }
        Ok(EncodedTopology {
            side: frame.side,
            nodes,
            node_id_tiles,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::surface_story;

    #[test]
    fn ordinary_blank_cove_can_reject_the_first_attempt() {
        // Build 763928 reported this zero-area cove, then retried the small roadless surface.
        let story = surface_story(678_731_173).unwrap();
        let connected = story.connect_regions().unwrap();
        let topology = connected.topology().unwrap();
        let (index, node) = topology
            .nodes
            .iter()
            .enumerate()
            .find(|(_, node)| !node.meets_minimum_area())
            .unwrap();
        assert_eq!(
            (index + 1, node.id, node.area),
            (136, "Magic meadow:COVE_0:Blank", 0)
        );
        assert!(node.tile_id.is_some());
    }
}
