//! Offline projections of Don't Starve Together world snapshots.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

mod codec;
mod decode;
mod diff;
mod landmarks;
mod layers;
mod render;
mod spatial;
pub mod vanilla;

pub use codec::{decode, grid_bytes};
pub use decode::{
    GeneratedWorld, GenerationDifference, MAX_SAVE_BYTES, RawEntity, RawEntityGroup, WorldKey,
    WorldSections, WorldTable, WorldValue, compare_generated, decode as decode_world,
    extract_table_fields, inspect_entity_group, parse_lua_json, parse_world_sections,
    validate_save,
};
pub use diff::{CellDifference, FieldDifference, MapDifference, TerrainRegion};
pub use landmarks::distance;
pub use layers::MapLayer;
pub use render::{
    ImageFormat, ImageOrigin, PatchTiles, RenderOptions, TilePatch, validate_render_options,
};
pub use spatial::{
    Component, DistanceField, Grid, Link, LocationScore, Point, Region, Room, Square, TILE_SCALE,
    Tile,
};

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct MapFields {
    /// Layers to retain for later rendering. Omit for all built-in layers, use an empty set for terrain.
    pub layers: Option<BTreeSet<MapLayer>>,
    pub roads: bool,
    pub grids: BTreeSet<GridLayer>,
    pub topology: bool,
    pub adjacency: bool,
    pub prefabs: BTreeSet<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum GridLayer {
    TileData,
    Nav,
    NodeIdTileMap,
}

impl GridLayer {
    const ALL: [Self; 3] = [Self::TileData, Self::Nav, Self::NodeIdTileMap];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::TileData => "tiledata",
            Self::Nav => "nav",
            Self::NodeIdTileMap => "nodeidtilemap",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(tag = "status", content = "value", rename_all = "snake_case")]
pub enum Layer<T> {
    #[default]
    NotRequested,
    Missing,
    Present(T),
}

impl<T> Layer<T> {
    fn map<U>(self, f: impl FnOnce(T) -> U) -> Layer<U> {
        match self {
            Self::NotRequested => Layer::NotRequested,
            Self::Missing => Layer::Missing,
            Self::Present(value) => Layer::Present(f(value)),
        }
    }

    fn map_ref<'a, U>(&'a self, f: impl FnOnce(&'a T) -> U) -> Layer<U> {
        match self {
            Self::NotRequested => Layer::NotRequested,
            Self::Missing => Layer::Missing,
            Self::Present(value) => Layer::Present(f(value)),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MapStage {
    #[default]
    Saved,
    AfterTileConversion,
    AfterIslandSeparation,
    AfterConnectivity,
    AfterGroundLayouts,
    AfterRoomPopulation,
    AfterOceanPopulation,
    AtGeneration,
    AfterStartup,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct MapOrigin {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub build_version: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "codec::json_option"
    )]
    pub seed: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shard: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snapshot_id: Option<u64>,
    pub stage: MapStage,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct Road {
    pub weight: f64,
    /// Control points in world (x, z) coordinates.
    pub points: Vec<[f64; 2]>,
}

/// A prefab instance at its saved world position.
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct MapEntity {
    pub x: f64,
    pub z: f64,
    pub id: Option<u64>,
    pub target: Option<u64>,
}

impl MapEntity {
    pub(crate) fn coordinate_key(&self) -> [u64; 2] {
        self.position()
            .map(|v| if v == 0. { 0 } else { v.to_bits() })
    }

    pub fn position(&self) -> Point {
        [self.x, self.z]
    }

    /// Straight-line distance in world units (four per tile).
    pub fn distance_to(&self, other: &Self) -> f64 {
        distance(self.position(), other.position())
    }

    pub fn paired_with(&self, other: &Self) -> bool {
        self.id.is_some()
            && other.id.is_some()
            && self.id != other.id
            && self.target == other.id
            && other.target == self.id
    }
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
pub struct MapView {
    /// Native terrain width in tiles.
    pub width: u32,
    /// Native terrain height in tiles.
    pub height: u32,
    #[serde(with = "codec::cells")]
    pub tiles: Vec<u16>,
    #[serde(deserialize_with = "codec::unique_map")]
    pub tile_names: BTreeMap<u16, String>,
    pub origin: MapOrigin,
    /// Original Hermit Island in world coordinates, independent of Pearl's current home.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hermit_island: Option<[f64; 2]>,
    #[serde(deserialize_with = "codec::roads")]
    pub roads: Layer<BTreeMap<u32, Road>>,
    #[serde(with = "codec::grids")]
    pub grids: BTreeMap<GridLayer, Layer<Vec<u16>>>,
    /// Native topology.ids in save order, retained for comparing node grids without the full topology.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "codec::json_option"
    )]
    pub grid_node_ids: Option<Value>,
    #[serde(with = "codec::json_layer")]
    pub topology: Layer<Value>,
    #[serde(with = "codec::json_layer")]
    pub adjacency: Layer<Value>,
    #[serde(deserialize_with = "codec::unique_map")]
    pub entities: BTreeMap<String, Layer<Vec<MapEntity>>>,
}

impl MapView {
    pub(crate) fn node_ids(&self) -> Option<&Value> {
        match &self.topology {
            Layer::Present(topology) => topology.get("ids"),
            _ => self.grid_node_ids.as_ref(),
        }
        .filter(|ids| ids.is_object() || ids.is_array())
    }

    fn validate_terrain(&self) -> Result<()> {
        ensure!(
            self.width > 0 && self.height > 0,
            "map dimensions must be positive"
        );
        ensure!(
            u64::from(self.width) * u64::from(self.height) == self.tiles.len() as u64,
            "terrain length does not match map dimensions"
        );
        Ok(())
    }
}
