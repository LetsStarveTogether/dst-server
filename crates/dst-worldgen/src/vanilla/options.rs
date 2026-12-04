//! Effective generation overrides of stock survival worlds.

use std::sync::LazyLock;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{StartingVariety, TaskSet, small_cave_overrides};

pub(super) const SMALL_SIDE: u32 = 50;

// The client also writes unchanged menu options. Even "default" can change
// generation on other keys (e.g. islands), so match both the key and value.
static MENU: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!("menu-765779.json")).expect("stock menu defaults")
});

// On Linux the Large menu entry writes "default". The engine also accepts "large".
fn minimum_side(overrides: &Value) -> Result<u32> {
    Ok(match overrides["world_size"].as_str() {
        Some("small") => SMALL_SIDE,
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
        (small_cave_overrides(), &MENU["cave"])
    } else {
        (small_surface_overrides(), &MENU["forest"])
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
        Self {
            minimum_side: SMALL_SIDE,
            starting_variety: StartingVariety::default(),
            overrides: small_cave_overrides(),
        }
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
        Self {
            minimum_side: SMALL_SIDE,
            starting_variety: StartingVariety::Default,
            roads: SurfaceRoadSetting::Never,
            overrides: small_surface_overrides(),
        }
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

/// Stock overrides for the small roadless surface used by the seed-only entry point.
pub fn small_surface_overrides() -> Value {
    json!({
        "start_location": "default",
        "season_start": "default",
        "world_size": "small",
        "task_set": "default",
        "layout_mode": "LinkNodesByKeys",
        "wormhole_prefab": "wormhole",
        "roads": "never",
        "keep_disconnected_tiles": true,
        "no_wormholes_to_disconnected_tiles": true,
        "no_joining_islands": true,
        "has_ocean": true
    })
}
