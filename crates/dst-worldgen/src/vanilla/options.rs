//! Effective generation overrides of stock survival worlds.

use std::sync::LazyLock;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{StartingVariety, TaskSet};

// The client also writes unchanged menu options. Even "default" can change
// generation on other keys (e.g. islands), so match both the key and value.
static MENU: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("menu-768513.json")).expect("stock menu defaults")
});

pub(super) static DEFAULT_SURFACE: LazyLock<SurfaceOptions> = LazyLock::new(|| {
    SurfaceOptions::from_overrides(&default_surface_overrides()).expect("stock forest settings")
});
pub(super) static DEFAULT_CAVE: LazyLock<CaveOptions> = LazyLock::new(|| {
    CaveOptions::from_overrides(&default_cave_overrides(false)).expect("stock cave settings")
});

// On Linux the Large menu entry writes "default". The engine also accepts "large".
fn minimum_side(overrides: &Value) -> Result<u32> {
    Ok(match overrides["world_size"].as_str() {
        Some("small") => 50,
        Some("medium") => 400,
        Some("default" | "large") => 425,
        Some("huge") => 450,
        _ => bail!(
            "unsupported overrides.world_size = {}",
            overrides["world_size"]
        ),
    })
}

fn validate(overrides: &Value, tasks: TaskSet) -> Result<(u32, StartingVariety)> {
    let values = overrides
        .as_object()
        .context("level.overrides must be a table")?;
    let (stock, menu) = if tasks == TaskSet::Cave {
        (cave_overrides("default"), &MENU["cave"])
    } else {
        (surface_overrides("default", "default"), &MENU["forest"])
    };
    let expected = stock.as_object().unwrap();
    let side = minimum_side(overrides)?;
    let mut variety = StartingVariety::default();
    for (key, value) in values {
        match key.as_str() {
            "world_size" => {}
            "roads" if tasks == TaskSet::Forest => {}
            "prefabswaps_start" => {
                variety = StartingVariety::deserialize(value)
                    .with_context(|| format!("unsupported overrides.{key} = {value}"))?;
            }
            "season_start" => ensure!(
                matches!(
                    value.as_str(),
                    Some(
                        "default"
                            | "autumn"
                            | "winter"
                            | "spring"
                            | "summer"
                            | "autumn|spring"
                            | "winter|summer"
                            | "autumn|winter|spring|summer"
                    )
                ),
                "unsupported overrides.{key} = {value}"
            ),
            _ => ensure!(
                expected.get(key).or_else(|| menu.get(key)) == Some(value),
                "unsupported overrides.{key} = {value}"
            ),
        }
    }
    for (key, value) in expected {
        ensure!(
            key == "season_start"
                || tasks == TaskSet::Forest && matches!(key.as_str(), "roads" | "start_location")
                || values.contains_key(key),
            "overrides.{key} must be {value}"
        );
    }
    Ok((side, variety))
}

/// Resolved generation overrides for a stock cave.
#[derive(Debug, Clone)]
pub struct CaveOptions {
    pub(super) minimum_side: u32,
    pub(super) starting_variety: StartingVariety,
    pub(super) overrides: Value,
}

impl Default for CaveOptions {
    fn default() -> Self {
        DEFAULT_CAVE.clone()
    }
}

impl CaveOptions {
    pub fn from_overrides(overrides: &Value) -> Result<Self> {
        let (minimum_side, starting_variety) = validate(overrides, TaskSet::Cave)?;
        Ok(Self {
            minimum_side,
            starting_variety,
            overrides: overrides.clone(),
        })
    }
}

/// Whether the forest location draws its original roads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SurfaceRoadSetting {
    #[default]
    Default,
    Never,
}

/// Validated generation inputs, after the room's level and preset overrides have been merged.
#[derive(Debug, Clone)]
pub struct SurfaceOptions {
    pub(super) minimum_side: u32,
    pub(super) starting_variety: StartingVariety,
    pub(super) roads: SurfaceRoadSetting,
    pub(super) overrides: Value,
}

impl Default for SurfaceOptions {
    fn default() -> Self {
        DEFAULT_SURFACE.clone()
    }
}

impl SurfaceOptions {
    /// Read the exact fields the game passes to forest_map.Generate.
    pub fn from_overrides(overrides: &Value) -> Result<Self> {
        let (minimum_side, starting_variety) = validate(overrides, TaskSet::Forest)?;
        let roads = overrides
            .get("roads")
            .map(|value| {
                SurfaceRoadSetting::deserialize(value)
                    .with_context(|| format!("unsupported overrides.roads = {value}"))
            })
            .transpose()?
            .unwrap_or_default();
        // The original fills only start_location in its working copy. An absent road setting
        // draws roads and an absent season starts in autumn, without writing either key.
        let mut overrides = overrides.clone();
        if overrides.get("start_location").is_none() {
            overrides["start_location"] = "default".into();
        }
        Ok(Self {
            minimum_side,
            starting_variety,
            roads,
            overrides,
        })
    }
}

pub(super) fn surface_overrides(world_size: &str, roads: &str) -> Value {
    json!({
        "start_location": "default",
        "season_start": "default",
        "world_size": world_size,
        "task_set": "default",
        "layout_mode": "LinkNodesByKeys",
        "wormhole_prefab": "wormhole",
        "roads": roads,
        "keep_disconnected_tiles": true,
        "no_wormholes_to_disconnected_tiles": true,
        "no_joining_islands": true,
        "has_ocean": true
    })
}

pub(super) fn cave_overrides(world_size: &str) -> Value {
    json!({
        "task_set": "cave_default", "start_location": "caves", "season_start": "default",
        "world_size": world_size, "layout_mode": "RestrictNodesByKey",
        "wormhole_prefab": "tentacle_pillar", "roads": "never"
    })
}

fn with_menu(mut overrides: Value, location: &str) -> Value {
    overrides
        .as_object_mut()
        .unwrap()
        .extend(MENU[location].as_object().unwrap().clone());
    overrides
}

/// Complete survival forest settings written by the client when creating a world.
pub fn default_surface_overrides() -> Value {
    with_menu(surface_overrides("default", "default"), "forest")
}

/// A secondary cave inherits season lengths from the master, but has its own starting season.
pub fn default_cave_overrides(is_master: bool) -> Value {
    let mut overrides = with_menu(cave_overrides("default"), "cave");
    if !is_master {
        for season in ["autumn", "winter", "spring", "summer"] {
            overrides.as_object_mut().unwrap().remove(season);
        }
    }
    overrides
}

/// Minimal preset for an explicitly small, roadless forest.
pub fn small_surface_overrides() -> Value {
    surface_overrides("small", "never")
}

/// Minimal preset for an explicitly small cave.
pub fn small_cave_overrides() -> Value {
    cave_overrides("small")
}
