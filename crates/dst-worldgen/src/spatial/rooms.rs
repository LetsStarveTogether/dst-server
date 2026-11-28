use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use serde_json::Value;

use super::{Point, Region};
use crate::{GridLayer, Layer, MapView};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Room {
    /// Nonzero nodeidtilemap value in this view.
    pub id: u16,
    pub name: String,
    pub task: String,
    /// Absent when the view lacks node metadata or contains an unknown tag encoding.
    pub tags: Option<Vec<String>>,
}

impl MapView {
    /// Named rooms in topology order, excluding synthetic loop connectors.
    pub fn rooms(&self) -> Result<Vec<Room>> {
        Ok(self.room_nodes()?.map(|node| self.room(node)).collect())
    }

    /// Return None for a tile with no owner.
    pub fn room_at(&self, point: Point) -> Result<Option<Room>> {
        let index = self.grid_shape()?.index(point)?;
        let id = self.room_grid()?[index];
        if id == 0 {
            return Ok(None);
        }
        let node = self
            .room_nodes()?
            .find(|&(owner, ..)| owner == id)
            .with_context(|| format!("nodeidtilemap ID {id} has no room in topology.ids"))?;
        Ok(Some(self.room(node)))
    }

    /// Select tiles owned by any of the given rooms. Zero is never a room.
    pub fn room_region(&self, ids: &[u16]) -> Result<Region> {
        let grid = self.grid_shape()?;
        let cells = self.room_grid()?;
        let mut selected = vec![false; usize::from(u16::MAX) + 1];
        for &id in ids {
            selected[usize::from(id)] = id != 0;
        }
        let mask = cells.iter().map(|&id| selected[usize::from(id)]);
        Ok(Region::from_iter(grid, mask))
    }

    fn room_grid(&self) -> Result<&[u16]> {
        let Some(Layer::Present(cells)) = self.grids.get(&GridLayer::NodeIdTileMap) else {
            bail!("room queries require the nodeidtilemap grid");
        };
        ensure!(
            cells.len() == self.tiles.len(),
            "nodeidtilemap length does not match map dimensions"
        );
        Ok(cells)
    }

    fn room_nodes(&self) -> Result<impl Iterator<Item = (u16, u16, &str)>> {
        let ids = self.node_ids().context("room names require topology.ids")?;
        let dense = ids.as_array().map(Vec::as_slice).unwrap_or_default();
        let mut sparse = Vec::new();
        if let Some(entries) = ids.as_object() {
            for (key, value) in entries {
                if let Ok(index @ 1..) = key.parse::<u16>()
                    && index.to_string() == *key
                {
                    sparse.push((index, value));
                }
            }
            sparse.sort_unstable_by_key(|&(index, _)| index);
        }

        let mut skipped = 0;
        Ok((1..=u16::MAX)
            .zip(dense)
            .chain(sparse)
            .filter_map(move |(index, value)| {
                let name = value.as_str()?;
                // CreateNodeIdTileMap skips loop nodes. AddSquareTopology later uses the full index.
                if name.contains("LOOP_BLANK_SUB") {
                    skipped += 1;
                    return None;
                }
                let id = if name.starts_with("StaticLayoutIsland:") {
                    index
                } else {
                    index - skipped
                };
                Some((id, index, name))
            }))
    }

    fn room(&self, (id, index, name): (u16, u16, &str)) -> Room {
        let tags = match &self.topology {
            Layer::Present(topology) => {
                let nodes = &topology["nodes"];
                let node = if nodes.is_array() {
                    nodes.get(usize::from(index - 1))
                } else {
                    nodes.get(index.to_string())
                };
                node.and_then(|node| match &node["tags"] {
                    Value::Object(tags) if tags.is_empty() => Some(Vec::new()),
                    // Klei's maptags.lua encodes Town numerically even in mixed arrays.
                    Value::Array(tags) => tags
                        .iter()
                        .map(|tag| match tag {
                            Value::Number(n) if n.as_u64() == Some(1) => Some("Town".into()),
                            value => value.as_str().map(str::to_owned),
                        })
                        .collect(),
                    _ => None,
                })
            }
            _ => None,
        };
        Room {
            id,
            name: name.into(),
            task: name.split_once(':').map_or(name, |(task, _)| task).into(),
            tags,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MapFields, vanilla::surface_world};
    use serde_json::json;

    #[test]
    fn lunar_rooms_and_ocean_islands_use_their_own_tile_ids() -> Result<()> {
        // Two loop connectors precede some lunar rooms in this forest.
        let (_, world) = surface_world(694_927, "0123456789ABCDEF", &Default::default())?;
        let map = world.into_map(&MapFields {
            grids: [GridLayer::NodeIdTileMap].into(),
            topology: true,
            prefabs: ["moon_fissure".into()].into(),
            ..MapFields::terrain()
        })?;
        let rooms = map.rooms()?;
        let ids: Vec<_> = rooms
            .iter()
            .filter(|room| room.task.starts_with("MoonIsland_"))
            .map(|room| room.id)
            .collect();
        let moon = map.room_region(&ids)?;
        assert_eq!(moon.area(), 9056);
        let Layer::Present(fissures) = &map.entities["moon_fissure"] else {
            panic!("missing fissures")
        };
        assert!(!fissures.is_empty());
        for fissure in fissures {
            assert!(moon.contains([fissure.x, fissure.z])?);
        }
        let island = map.room_at(map.hermit_island.unwrap())?.unwrap();
        assert_eq!(island.name, crate::decode::HERMIT_ISLAND);
        Ok(())
    }

    #[test]
    fn sparse_nodes_keep_their_original_tags_and_grid_only_views_keep_names() -> Result<()> {
        let mut map = MapView {
            width: 2,
            height: 1,
            tiles: vec![1; 2],
            topology: Layer::Present(json!({
                "ids": {"1": "LOOP_BLANK_SUB 1", "3": "MoonIsland_Mine:0:Mine", "10": "START"},
                "nodes": {"3": {"tags": ["lunacyarea"]}, "10": {"tags": [1, "Mist"]}}
            })),
            ..Default::default()
        };
        let rooms = map.rooms()?;
        assert_eq!((rooms[0].id, rooms[1].id), (2, 9));
        assert_eq!(rooms[0].tags, Some(vec!["lunacyarea".into()]));
        assert_eq!(rooms[1].tags, Some(vec!["Town".into(), "Mist".into()]));
        assert_eq!(rooms[1].task, "START");
        assert!(map.room_region(&[2]).is_err());
        map.topology = Layer::NotRequested;
        map.grid_node_ids = Some(json!(["START"]));
        map.grids
            .insert(GridLayer::NodeIdTileMap, Layer::Present(vec![0, 1]));
        assert_eq!(map.room_at([-4., -2.])?, None);
        assert_eq!(map.room_region(&[0])?.area(), 0);
        let start = map.room_at([0., -2.])?.unwrap();
        assert_eq!(start.name, "START");
        assert_eq!(start.tags, None);
        Ok(())
    }
}
