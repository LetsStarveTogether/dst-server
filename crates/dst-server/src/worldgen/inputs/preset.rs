//! Resolve the effective level using the build's shardindex preset precedence.
use anyhow::{Context, Result, bail, ensure};
use dst_worldgen::vanilla::{CaveOptions, SurfaceOptions, small_cave_level, small_surface_level};
use serde_json::{Map, Value};

use super::VanillaOptions;
use crate::settings::{level_integer, native_worldgen_table};

pub(super) fn active_override(source: &str) -> Result<Option<Map<String, Value>>> {
    let table = native_worldgen_table(source)?;
    match table.get("override_enabled") {
        Some(Value::Bool(true)) => Ok(Some(table)),
        None | Some(Value::Bool(false)) => Ok(None),
        Some(value) => bail!("override_enabled must be a boolean, found {value}"),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Preset {
    Forest,
    Cave,
}

impl Preset {
    fn named(id: &Value, key: &str) -> Result<Self> {
        match id.as_str() {
            Some(id) if id.eq_ignore_ascii_case("SURVIVAL_TOGETHER") => Ok(Self::Forest),
            Some(id) if id.eq_ignore_ascii_case("DST_CAVE") => Ok(Self::Cave),
            _ => bail!("unsupported {key} {id}"),
        }
    }

    /// Both presets include their location defaults. World size and forest roads start at normal.
    fn stock(self) -> Value {
        let mut stock = match self {
            Self::Forest => small_surface_level(),
            Self::Cave => small_cave_level(),
        };
        stock["overrides"]["world_size"] = "default".into();
        if self == Self::Forest {
            stock["overrides"]["roads"] = "default".into();
        }
        stock
    }

    fn generation(self) -> Value {
        let mut level = self.stock();
        level
            .as_object_mut()
            .unwrap()
            .retain(|key, _| !key.starts_with("settings_") && key != "playstyle");
        level
    }

    fn settings(self) -> Value {
        let mut level = self.stock();
        level.as_object_mut().unwrap().retain(|key, _| {
            key.starts_with("settings_")
                || matches!(
                    key.as_str(),
                    "id" | "name" | "desc" | "location" | "version" | "hideminimap" | "playstyle"
                )
        });
        level
    }
}

pub(super) fn resolve(
    level: Option<Value>,
    world: Option<Map<String, Value>>,
) -> Result<(Value, VanillaOptions)> {
    if let Some(level) = &level {
        for field in ["id", "name", "desc", "location", "overrides"] {
            ensure!(
                level.get(field).is_some(),
                "leveldataoverride.lua requires {field}"
            );
        }
    }
    // GetDefaultLevelData uses the game's default survival forest for every shard.
    let mut level = level.unwrap_or_else(|| Preset::Forest.generation());
    if let Some(mut world) = world {
        let read = |name| {
            world
                .get(name)
                .map(|id| Preset::named(id, name))
                .transpose()
        };
        match (read("worldgen_preset")?, read("settings_preset")?) {
            (Some(gen_preset), Some(settings_preset)) => {
                ensure!(
                    gen_preset == settings_preset,
                    "unsupported mixed presets: worldgen_preset={}, settings_preset={}",
                    world["worldgen_preset"],
                    world["settings_preset"]
                );
                level = gen_preset.stock();
            }
            (Some(preset), None) => merge(&mut level, preset.generation())?,
            (None, Some(preset)) => merge(&mut level, preset.settings())?,
            (None, None) => {}
        }
        if let Some(overrides) = world.remove("overrides") {
            ensure!(overrides.is_object(), "overrides must be a table");
            merge(&mut level["overrides"], overrides)?;
        }
    }
    let options = match level["location"].as_str() {
        Some("forest") => {
            validate_level(&level, &small_surface_level())?;
            VanillaOptions::Surface(SurfaceOptions::from_overrides(&level["overrides"])?)
        }
        Some("cave") => {
            let stock = small_cave_level();
            validate_level(&level, &stock).context("unsupported DST_CAVE level")?;
            VanillaOptions::Cave(CaveOptions::from_overrides(&level["overrides"])?)
        }
        _ => bail!("unsupported level.location = {}", level["location"]),
    };
    Ok((level, options))
}

// Native MergeMapsDeep merges arrays by their numeric keys, retaining any longer tail.
fn merge(base: &mut Value, patch: Value) -> Result<()> {
    match (base, patch) {
        (Value::Object(map), Value::Object(items)) => {
            for (key, value) in items {
                if let Some(old) = map.get_mut(&key) {
                    merge(old, value).with_context(|| format!("merging {key}"))?;
                } else {
                    map.insert(key, value);
                }
            }
        }
        (Value::Array(base), Value::Array(items)) => {
            for (index, value) in items.into_iter().enumerate() {
                if let Some(old) = base.get_mut(index) {
                    merge(old, value).with_context(|| format!("merging [{}]", index + 1))?;
                } else {
                    base.push(value);
                }
            }
        }
        (Value::Array(_), Value::Object(map)) if map.is_empty() => {}
        (slot @ Value::Object(_), value @ Value::Array(_))
            if slot.as_object().unwrap().is_empty() =>
        {
            *slot = value
        }
        (slot, value) if std::mem::discriminant(slot) == std::mem::discriminant(&value) => {
            *slot = value
        }
        _ => bail!("native preset merge has incompatible field types"),
    }
    Ok(())
}

fn same_level_value(key: &str, actual: &Value, expected: &Value) -> bool {
    match (actual, expected) {
        (Value::Number(a), Value::Number(b)) => {
            a.as_f64().zip(b.as_f64()).is_some_and(|(a, b)| a == b)
        }
        (Value::Array(items), Value::Array(stock)) => {
            let Some((head, tail)) = items.split_at_checked(stock.len()) else {
                return false;
            };
            // Story:GenerationPipeline reads only the two cave bounds. The index keeps the tail.
            (tail.is_empty()
                || key == "background_node_range"
                    && tail.iter().all(|v| level_integer(v).is_some()))
                && head
                    .iter()
                    .zip(stock)
                    .all(|(a, b)| same_level_value(key, a, b))
        }
        _ => actual == expected,
    }
}

fn validate_level(level: &Value, expected: &Value) -> Result<()> {
    // ChooseTasks replaces the level's name with the task set's name in the generated map.
    // The original display name and description belong in the shard index.
    for key in ["name", "desc"] {
        ensure!(level[key].is_string(), "level.{key} must be a string");
    }
    for key in [
        "location",
        "id",
        "required_prefabs",
        "required_setpieces",
        "numrandom_set_pieces",
        "random_set_pieces",
        "background_node_range",
    ] {
        ensure!(
            same_level_value(key, &level[key], &expected[key]),
            "unsupported level.{key} = {}",
            level[key]
        );
    }
    for key in [
        "substitutes",
        "override_level_string",
        "hideminimap",
        "override_triggers",
        "blocker_blank_room_name",
        "ordered_story_setpieces",
        "set_pieces",
        "numoptionaltasks",
        "optionaltasks",
        "valid_start_tasks",
    ] {
        if let Some(value) = level.get(key) {
            ensure!(
                expected
                    .get(key)
                    .is_some_and(|stock| same_level_value(key, value, stock)),
                "unsupported level.{key} = {value}"
            );
        }
    }
    Ok(())
}
