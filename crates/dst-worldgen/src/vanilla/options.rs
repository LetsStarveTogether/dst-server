//! Effective generation overrides of stock survival worlds on build 763928.

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{StartingVariety, small_cave_overrides};

pub(super) const SMALL_SIDE: u32 = 50;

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

/// Resolved generation overrides for a stock cave.
#[derive(Debug, Clone)]
pub struct CaveOptions {
    pub(super) minimum_side: u32,
    pub(super) overrides: Value,
}

impl Default for CaveOptions {
    fn default() -> Self {
        Self {
            minimum_side: SMALL_SIDE,
            overrides: small_cave_overrides(),
        }
    }
}

impl CaveOptions {
    pub fn from_overrides(overrides: &Value) -> Result<Self> {
        let values = overrides
            .as_object()
            .context("level.overrides must be a table")?;
        let stock = small_cave_overrides();
        let expected = stock.as_object().unwrap();
        let side = minimum_side(overrides)?;
        for (key, value) in values {
            ensure!(
                key == "world_size" || expected.get(key) == Some(value),
                "unsupported DST_CAVE overrides.{key} = {value}"
            );
        }
        for (key, value) in expected {
            ensure!(
                values.contains_key(key),
                "DST_CAVE overrides.{key} must be {value}"
            );
        }
        Ok(Self {
            minimum_side: side,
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
        let values = overrides
            .as_object()
            .context("level.overrides must be a table")?;
        let mut roads = SurfaceRoadSetting::Default;
        let mut starting_variety = StartingVariety::Default;
        let minimum_side = minimum_side(overrides)?;
        let stock = small_surface_overrides();
        let baseline = stock.as_object().unwrap();
        for (key, value) in values {
            match key.as_str() {
                "world_size" => {}
                "prefabswaps_start" => {
                    starting_variety =
                        serde_json::from_value(value.clone()).with_context(|| {
                            format!("unsupported overrides.prefabswaps_start = {value}")
                        })?;
                }
                "roads" => {
                    roads = serde_json::from_value(value.clone())
                        .with_context(|| format!("unsupported overrides.roads = {value}"))?;
                }
                "season_start" => ensure!(
                    matches!(
                        value.as_str(),
                        Some(
                            "default"
                                | "winter"
                                | "spring"
                                | "summer"
                                | "autumn|spring"
                                | "winter|summer"
                                | "autumn|winter|spring|summer"
                        )
                    ),
                    "unsupported overrides.season_start = {value}"
                ),
                _ => ensure!(
                    baseline.get(key) == Some(value),
                    "unsupported overrides.{key} = {value}"
                ),
            }
        }
        for (key, value) in baseline {
            ensure!(
                matches!(key.as_str(), "start_location" | "roads" | "season_start")
                    || values.contains_key(key),
                "overrides.{key} must be {value}"
            );
        }
        // The original fills only start_location in its working copy. An absent road setting
        // draws roads and an absent season starts in autumn, without writing either key.
        let mut overrides = overrides.clone();
        if !values.contains_key("start_location") {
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
