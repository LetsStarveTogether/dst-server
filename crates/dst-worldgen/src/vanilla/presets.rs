//! Native preset records used in this build's shard indexes and initial world files.
use serde_json::{Value, json};

use super::{layout_rules, small_surface_overrides};

/// Effective generation overrides shared by the stock small cave's shard index and map topology.
pub fn small_cave_overrides() -> Value {
    json!({
        "task_set": "cave_default", "start_location": "caves", "season_start": "default",
        "world_size": "small", "layout_mode": "RestrictNodesByKey",
        "wormhole_prefab": "tentacle_pillar", "roads": "never"
    })
}

/// Native `shardindex.world.options` from both stock `DST_CAVE` presets, on a small map.
pub fn small_cave_level() -> Value {
    let mut level = preset(
        "DST_CAVE",
        "The Caves",
        "Delve into the caves... together!",
        "cave",
        small_cave_overrides(),
    );
    level["background_node_range"] = json!([0, 1]);
    level["numrandom_set_pieces"] = 0.into();
    level
}

/// Native `shardindex.world.options` from both stock survival presets, on a small roadless map.
pub fn small_surface_level() -> Value {
    let mut level = preset(
        "SURVIVAL_TOGETHER",
        "Survival",
        "The standard Don't Starve experience.",
        "forest",
        small_surface_overrides(),
    );
    level["playstyle"] = "survival".into();
    level["required_setpieces"] = json!(layout_rules::REQUIRED);
    level["random_set_pieces"] = json!(layout_rules::RANDOM);
    level["numrandom_set_pieces"] = layout_rules::RANDOM_COUNT.into();
    level
}

fn preset(id: &str, name: &str, desc: &str, location: &str, overrides: Value) -> Value {
    json!({
        "id": id, "name": name, "desc": desc, "location": location,
        "worldgen_id": id, "worldgen_name": name, "worldgen_desc": desc,
        "settings_id": id, "settings_name": name, "settings_desc": desc,
        "version": 4, "hideminimap": false, "min_playlist_position": 0, "max_playlist_position": 999,
        "override_level_string": false, "required_prefabs": ["multiplayer_portal"],
        "substitutes": {}, "overrides": overrides
    })
}
