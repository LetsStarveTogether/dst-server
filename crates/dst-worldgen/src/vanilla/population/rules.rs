//! Stock room population with Hallowed Nights inactive.
//! The arrays keep the insertion order of the Lua literals in map/rooms.
use std::{collections::BTreeMap, sync::LazyLock};

use anyhow::{Context, Result};
use serde::Deserialize;

use super::{Choices, PrefabSwaps, room_table};
use crate::vanilla::table::LuaTable;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Count {
    Fixed(usize),
    Random { min: usize, max: usize },
    PerArea(usize),
    Chance(f64),
}

#[derive(Deserialize)]
struct Template<'a> {
    #[serde(default, borrow)]
    counts: Vec<(&'a str, Count)>,
    #[serde(default, borrow)]
    weights: Vec<(&'a str, f64)>,
    chance: Option<f64>,
    #[serde(default, borrow)]
    tags: Vec<&'a str>,
    #[serde(default)]
    spiderden_stage: bool,
    #[serde(default)]
    vent_data: bool,
}

#[derive(Deserialize)]
struct Templates<'a> {
    #[serde(borrow)]
    rooms: BTreeMap<&'a str, Option<Template<'a>>>,
    #[serde(borrow)]
    roomified: BTreeMap<&'a str, &'a str>,
}

pub(super) struct CountPlan {
    pub(super) eval: Vec<(&'static str, Count)>,
    pub(super) emit_order: Vec<usize>,
}

pub(super) struct WeightPlan {
    pub(super) source: Vec<(&'static str, f64)>,
    pub(super) direct: Vec<(&'static str, f64)>,
    pub(super) all_allowed: Choices,
}

struct CachedTemplate {
    counts: [CountPlan; 3],
    weights: [WeightPlan; 3],
    chance: Option<f64>,
    tags: Vec<&'static str>,
    spiderden_stage: bool,
    vent_data: bool,
    has_choices: bool,
    has_proxies: bool,
}

struct CachedTemplates {
    rooms: BTreeMap<&'static str, Option<CachedTemplate>>,
    roomified: BTreeMap<&'static str, &'static str>,
}

fn build_count_plan(fields: &[(&'static str, Count)], copies: u8) -> CountPlan {
    let eval: Vec<_> = room_table(fields, copies).entries().collect();
    let mut emit_table = LuaTable::new();
    for (idx, &(name, _)) in eval.iter().enumerate() {
        emit_table.insert_new(name, idx);
    }
    let emit_order = emit_table.entries().map(|(_, idx)| idx).collect();
    CountPlan { eval, emit_order }
}

fn build_weight_plan(fields: &[(&'static str, f64)], copies: u8) -> WeightPlan {
    let source_table = room_table(fields, copies);
    let source: Vec<_> = source_table.iter().map(|(&k, &v)| (k, v)).collect();
    let mut direct_table = LuaTable::new();
    for &(name, weight) in &source {
        direct_table.insert(name, weight);
    }
    let direct: Vec<_> = direct_table.iter().map(|(&k, &v)| (k, v)).collect();
    let mut eligible = LuaTable::new();
    for &(name, weight) in &direct {
        eligible.insert_new(name, weight);
    }
    let entries: Vec<_> = eligible.entries().collect();
    let all_allowed = Choices::from_entries(entries);
    WeightPlan {
        source,
        direct,
        all_allowed,
    }
}

fn cache_template(template: Template<'static>) -> CachedTemplate {
    let has_choices = template
        .weights
        .iter()
        .any(|&(name, _)| choices(name).is_some());
    let has_proxies = template
        .weights
        .iter()
        .any(|&(name, _)| proxy(name).is_some());
    let counts = std::array::from_fn(|i| build_count_plan(&template.counts, (i + 1) as u8));
    let weights = std::array::from_fn(|i| build_weight_plan(&template.weights, (i + 1) as u8));
    CachedTemplate {
        counts,
        weights,
        chance: template.chance,
        tags: template.tags,
        spiderden_stage: template.spiderden_stage,
        vent_data: template.vent_data,
        has_choices,
        has_proxies,
    }
}

static TEMPLATES: LazyLock<CachedTemplates> = LazyLock::new(|| {
    let mut templates: Templates<'static> =
        serde_json::from_str(include_str!("caves-763928.json")).expect("invalid stock cave rooms");
    let surface: BTreeMap<&'static str, Option<Template<'static>>> =
        serde_json::from_str(include_str!("rooms-765779.json"))
            .expect("invalid stock surface rooms");
    templates.rooms.extend(surface);
    CachedTemplates {
        rooms: templates
            .rooms
            .into_iter()
            .map(|(name, room)| (name, room.map(cache_template)))
            .collect(),
        roomified: templates.roomified,
    }
});

pub(in crate::vanilla) struct RoomContents {
    pub(super) counts: &'static [CountPlan; 3],
    pub(super) weights: &'static [WeightPlan; 3],
    pub(super) chance: Option<f64>,
    pub(super) spiderden_stage: bool,
    pub(super) roomified: bool,
    pub(super) vent_data: bool,
    pub(super) has_choices: bool,
    pub(super) has_proxies: bool,
}

fn definition(template: &str) -> Option<(Option<&'static CachedTemplate>, bool)> {
    // Roomify copies its source via pairs, changing the slot order before Story:GetRoom runs.
    let source = TEMPLATES.roomified.get(template);
    TEMPLATES
        .rooms
        .get(source.copied().unwrap_or(template))
        .map(|room| (room.as_ref(), source.is_some()))
}

pub(in crate::vanilla) fn room(template: &str) -> Result<Option<RoomContents>> {
    let (template, roomified) =
        definition(template).with_context(|| format!("no population rules for {template}"))?;
    Ok(template.map(|room| RoomContents {
        counts: &room.counts,
        weights: &room.weights,
        chance: room.chance,
        spiderden_stage: room.spiderden_stage,
        roomified,
        vent_data: room.vent_data,
        has_choices: room.has_choices,
        has_proxies: room.has_proxies,
    }))
}

pub(in crate::vanilla) fn item_tags(template: &str) -> &'static [&'static str] {
    definition(template)
        .and_then(|(room, _)| room)
        .map_or(&[], |room| room.tags.as_slice())
}

/// map/rooms/cave/vents.lua chooses each rock's initial mineable state after placement.
pub(super) fn vent_state(
    prefab: &str,
    unit: &mut impl FnMut() -> f64,
) -> Option<serde_json::Value> {
    use serde_json::json;
    let tree = match prefab {
        "cave_vent_rock" => false,
        "tree_rock1" | "tree_rock2" if unit() < 1.0 / 3.0 => true,
        _ => return None,
    };
    let roll = unit();
    let state = if roll > 2.0 / 3.0 {
        Some((4, "cave_vent_rock_med"))
    } else if roll > 1.0 / 3.0 {
        Some((2, "cave_vent_rock_low"))
    } else {
        None
    };
    if tree {
        let mut data = json!({"boulder": true});
        if let Some((work, _)) = state {
            data["workable"] = json!({"workleft": work});
        }
        Some(data)
    } else {
        state.map(|(work, loot)| json!({"workable": {"workleft": work}, "set_loot_table": loot}))
    }
}

pub(super) fn choices(name: &str) -> Option<&'static [&'static str]> {
    Some(match name {
        "trees" => &["evergreen", "evergreen_sparse"],
        "tree" => &["evergreen", "deciduoustree"],
        "smallmammal" => &["rabbithole", "molehill"],
        _ => return None,
    })
}

pub(super) fn active(prefab: &str, swaps: &PrefabSwaps) -> bool {
    match prefab {
        "berrybush" => swaps.berries == "regular berries",
        "berrybush_juicy" => swaps.berries == "juicy berries",
        "grass" => swaps.grass == "regular grass",
        "grassgekko" => swaps.grass == "grass gekko",
        "sapling" => swaps.twigs == "regular twigs",
        "twiggytree" | "ground_twigs" => swaps.twigs == "twiggy trees",
        _ => true,
    }
}

pub(super) fn alternate(prefab: &str) -> bool {
    matches!(
        prefab,
        "berrybush_juicy" | "grassgekko" | "twiggytree" | "ground_twigs"
    )
}

pub(super) fn proxy(prefab: &str) -> Option<&'static str> {
    match prefab {
        "perma_grass" => Some("grass"),
        "perma_sapling" => Some("sapling"),
        "ground_twigs" => Some("twigs"),
        _ => None,
    }
}

/// map/terrain.lua lists the tiles each prefab rejects, and allows any tile for absent keys.
pub(super) fn allows(prefab: &str, tile: u16) -> bool {
    let excluded = match prefab {
        "dead_sea_bones" | "driftwood_small1" | "driftwood_small2" | "driftwood_tall" => {
            return matches!(tile, 4 | 42);
        }
        "moon_fissure" | "moonglass_rock" => return tile == 43,
        "trap_starfish" => return matches!(tile, 8 | 42),
        "daywalkerspawningground" => return tile == 17,
        "monkeybarrel_spawner" | "slurper_spawner" => return matches!(tile, 17 | 126),
        "worm_spawner" => return matches!(tile, 13 | 17 | 20..=23 | 126),
        "cave_hole" => return matches!(tile, 13 | 16 | 17 | 20..=23 | 126),
        "flower_cave" | "mushtree_tall" => return !matches!(tile, 45 | 46 | 261..=263),
        "lightflier_flower" => return !matches!(tile, 14 | 24 | 25 | 45 | 261..=263),
        "mushtree_moon" => return !matches!(tile, 4 | 14 | 24 | 25 | 45 | 261..=263),
        "critterlab" => return !matches!(tile, 2 | 5..=8 | 45 | 261 | 262),
        "beequeenhive" => matches!(tile, 3..=5 | 7 | 8 | 31 | 263),
        "deerspawningground" => matches!(tile, 5 | 8),
        "beefalo" | "beehive" | "wasphive" => matches!(tile, 3 | 8),
        "berrybush" | "berrybush_juicy" | "flower" => matches!(tile, 3 | 4 | 8 | 31 | 263),
        "bullkelp_beachedroot" => matches!(tile, 3 | 4 | 31 | 43 | 263),
        "carrot_planted" => matches!(tile, 3..=5 | 8 | 31 | 263),
        "blue_mushroom" | "green_mushroom" | "red_mushroom" => matches!(tile, 3 | 31 | 263),
        "deciduoustree" | "evergreen" | "evergreen_sparse" | "moon_tree" | "twiggytree" => {
            matches!(tile, 3 | 4 | 31 | 263)
        }
        "driftwood_log" => matches!(tile, 3 | 43),
        "flint" | "rock1" | "rock2" => tile == 43,
        "depleted_grass" | "marsh_bush" | "marsh_tree" | "pond" | "pond_mos" => {
            matches!(tile, 3 | 263)
        }
        "grass" | "reeds" => matches!(tile, 3 | 43 | 263),
        "molehill" => matches!(tile, 8 | 263),
        "rabbithole" => matches!(tile, 3 | 8 | 263),
        "rock_moon" => matches!(tile, 6 | 7 | 43),
        "rocks" => tile == 36,
        "sapling" => matches!(tile, 3 | 8 | 37 | 263),
        "tentacle" => matches!(tile, 3 | 5..=7 | 263),
        "twigs" => matches!(tile, 3 | 4),
        "catcoonden" | "fireflies" | "gravestone" | "houndbone" | "houndmound" | "mermhouse"
        | "moonrocknugget" | "pighouse" | "rock_flintless" | "rock_ice" | "spiderden"
        | "tallbirdnest" => false,
        _ => return true,
    };
    // Every remaining filter excludes roads, constructed floors, the Archives and the vault.
    !excluded && !matches!(tile, 2 | 10..=12 | 32 | 45 | 261 | 262)
}
