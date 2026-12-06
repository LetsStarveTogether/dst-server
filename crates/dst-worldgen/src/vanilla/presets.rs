//! Native preset records used in this build's shard indexes and initial world files.
use serde_json::{Value, json};

use super::{
    default_cave_overrides, default_surface_overrides, layout_rules, options, small_cave_overrides,
    small_surface_overrides,
};

/// Base `DST_CAVE` level before applying client menu settings.
pub fn stock_cave_level() -> Value {
    cave_level(options::cave_overrides("default"))
}

/// Native `DST_CAVE` level with the client's settings for the selected shard role.
pub fn default_cave_level(is_master: bool) -> Value {
    cave_level(default_cave_overrides(is_master))
}

/// Native `shardindex.world.options` from both stock `DST_CAVE` presets, on a small map.
pub fn small_cave_level() -> Value {
    cave_level(small_cave_overrides())
}

fn cave_level(overrides: Value) -> Value {
    let mut level = preset(
        "DST_CAVE",
        "The Caves",
        "Delve into the caves... together!",
        "cave",
        overrides,
    );
    level["background_node_range"] = json!([0, 1]);
    level["numrandom_set_pieces"] = 0.into();
    level
}

/// Native `SURVIVAL_TOGETHER` level with the client's default settings.
pub fn default_surface_level() -> Value {
    surface_level(default_surface_overrides())
}

/// Base `SURVIVAL_TOGETHER` level before applying client menu settings.
pub fn stock_surface_level() -> Value {
    surface_level(options::surface_overrides("default", "default"))
}

/// Native `shardindex.world.options` from both stock survival presets, on a small roadless map.
pub fn small_surface_level() -> Value {
    surface_level(small_surface_overrides())
}

fn surface_level(overrides: Value) -> Value {
    let mut level = preset(
        "SURVIVAL_TOGETHER",
        "Survival",
        "The standard Don't Starve experience.",
        "forest",
        overrides,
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
