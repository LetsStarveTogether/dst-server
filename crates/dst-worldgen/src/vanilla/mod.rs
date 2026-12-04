//! Seeded world generation for the unmodded Linux dedicated server.
//! Survival forests and caves produce complete initial world files with their terrain and entities.

mod archive;
pub mod bunches;
pub mod geometry;
pub mod ground_cleanup;
mod layout_rules;
mod layouts;
mod map;
pub mod ocean;
mod options;
pub mod placement;
pub mod population;
pub mod postpopulate;
mod presets;
mod requirements;
mod rng;
mod rules;
pub mod story;
mod table;
#[cfg(test)]
mod tests;
pub mod world_state;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use self::rng::WorldRng;
pub use layouts::{LayoutSelection, TaskLayouts, choose_layouts};
pub use options::{CaveOptions, SurfaceOptions, SurfaceRoadSetting, small_surface_overrides};
pub use presets::{small_cave_level, small_cave_overrides, small_surface_level};
pub use story::{
    CaveStory, GenerationCheckpoint, GroundEntity, GroundLayout, GroundPlacement, PopulatedRoom,
    SurfaceRoads, SurfaceStory, SurfaceTerrain, TerrainStage, VanillaWorld, VanillaWorldData,
    cave_map, cave_story, cave_world, cave_world_checked, cave_world_with_options,
    surface_ground_layouts, surface_map, surface_population, surface_roads, surface_story,
    surface_terrain, surface_world, surface_world_checked, surface_world_with_options,
};

/// Game build whose world generation rules are compiled into this module.
pub const GAME_BUILD: u32 = 763_928;

// The snapshot's Lua number writer omits a decimal point on integral values.
pub(super) fn lua_number(value: f64) -> serde_json::Value {
    if value.fract() == 0.0 {
        (value as i64).into()
    } else {
        value.into()
    }
}

/// Effective value of the game's `task_set` world generation setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
pub enum TaskSet {
    #[default]
    #[serde(rename = "default")]
    Forest,
    #[serde(rename = "classic")]
    ClassicForest,
    #[serde(rename = "cave_default")]
    Cave,
}

/// Effective value of the game's `prefabswaps_start` setting.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
pub enum StartingVariety {
    #[default]
    #[serde(rename = "default")]
    Default,
    #[serde(rename = "classic")]
    Classic,
    #[serde(rename = "highly random")]
    HighlyRandom,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PrefabSwaps {
    pub grass: &'static str,
    pub twigs: &'static str,
    pub berries: &'static str,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskSelection {
    pub seed: u32,
    pub prefab_swaps: PrefabSwaps,
    /// Chosen tasks in the order passed to story generation.
    pub tasks: Vec<&'static str>,
}

/// Reproduce the game's starting resource varieties and initial ordered task list.
pub fn choose_tasks(
    seed: u32,
    task_set: TaskSet,
    variety: StartingVariety,
) -> Result<TaskSelection> {
    let mut rng = WorldRng::for_world(seed);
    select_tasks(seed, task_set, variety, &mut rng)
}

fn select_tasks(
    seed: u32,
    task_set: TaskSet,
    variety: StartingVariety,
    rng: &mut WorldRng,
) -> Result<TaskSelection> {
    // prefabswaps.lua traverses the three categories in this order on this build.
    let mut choose = |primary, alternate, available| -> Result<&'static str> {
        let use_alternate = match variety {
            StartingVariety::Classic => false,
            StartingVariety::Default => rng.unit() > 0.75 && available,
            StartingVariety::HighlyRandom => rng.index(if available { 2 } else { 1 })? == 1,
        };
        Ok(if use_alternate { alternate } else { primary })
    };
    let prefab_swaps = PrefabSwaps {
        grass: choose("regular grass", "grass gekko", task_set != TaskSet::Cave)?,
        twigs: choose("regular twigs", "twiggy trees", true)?,
        berries: choose("regular berries", "juicy berries", true)?,
    };

    let (required, optional, count) = rules::task_lists(task_set);
    let mut tasks = Vec::with_capacity(required.len() + optional.len());
    tasks.extend_from_slice(required);
    tasks.extend_from_slice(optional);
    for remaining in (2..=optional.len()).rev() {
        let pick = rng.index(remaining)?;
        tasks.swap(required.len() + remaining - 1, required.len() + pick);
    }
    tasks.truncate(required.len() + count);
    Ok(TaskSelection {
        seed,
        prefab_swaps,
        tasks,
    })
}
