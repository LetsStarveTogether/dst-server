//! Seed-independent templates from build 763928's `scripts/map/static_layouts/*.lua`.
//! `map/static_layout.lua` samples BG_TILES on a 64-pixel grid and measures FG_OBJECTS
//! from the layout center in the same units. The JSON preserves the authored object order
//! and nested properties so resource swaps can rebuild the original Lua table.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::LazyLock;

use anyhow::{Context, Result};
use serde::Deserialize;
use serde_json::{Map, Value};

use super::{Direction, LayoutDraft, LayoutEntity, LayoutSpec, areas, boons, maze, ocean};
use crate::vanilla::{PrefabSwaps, WorldRng, table::LuaTable};

type Properties = Map<String, Value>;

#[derive(Deserialize)]
struct AuthoredObject(String, [f64; 2], [f64; 2], Properties);

#[derive(Deserialize)]
pub(super) struct Asset {
    side: u32,
    ground: Vec<u16>,
    objects: Vec<AuthoredObject>,
    #[serde(default)]
    start_mask: u8,
    #[serde(default)]
    fill_mask: u8,
    #[serde(default)]
    layout_position: u8,
    #[serde(default)]
    disable_transform: bool,
    #[serde(default)]
    force_rotation: Option<Direction>,
}

static ASSETS: LazyLock<BTreeMap<String, Asset>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("static-763928.json")).expect("invalid bundled Tiled layouts")
});

// The boats use the same Tiled map with different area callbacks. The two monkey definitions
// mutate one Lua table, so loading the small island last also replaces the large island.
const SHARED_ASSETS: &[(&str, &str)] = &[
    ("AbandonedBoat2", "AbandonedBoat1"),
    ("MonkeyIsland", "MonkeyIslandSmall"),
];

pub(super) fn names() -> impl Iterator<Item = &'static str> {
    ASSETS
        .keys()
        .map(String::as_str)
        .filter(|name| *name != "small_boon")
        .chain(SHARED_ASSETS.iter().map(|&(name, _)| name))
        .chain(boons::LAYOUTS.iter().copied())
}

#[derive(Clone)]
struct Object {
    position: [f64; 2],
    size: [f64; 2],
    properties: Cow<'static, Properties>,
}

fn selected_prefab(prefab: &'static str, swaps: &PrefabSwaps) -> Option<&'static str> {
    match prefab {
        "grass" if swaps.grass != "regular grass" => None,
        "grassgekko" if swaps.grass != "grass gekko" => None,
        "sapling" if swaps.twigs != "regular twigs" => None,
        "twiggytree" | "ground_twigs" if swaps.twigs != "twiggy trees" => None,
        "berrybush" if swaps.berries != "regular berries" => None,
        "berrybush_juicy" if swaps.berries != "juicy berries" => None,
        "perma_grass" => Some("grass"),
        "perma_sapling" => Some("sapling"),
        "ground_twigs" => Some("twigs"),
        _ => Some(prefab),
    }
}

fn is_area(layout: &str, marker: &str) -> bool {
    matches!(
        (layout, marker),
        ("MooseNest", "randomtree") | ("moontrees_2", "tree_area" | "fissure_area")
    ) || areas::is_area(layout, marker)
        || ocean::is_area(layout, marker)
        || maze::is_area(layout, marker)
        || (matches!(marker, "item_area" | "resource_area") && boons::LAYOUTS.contains(&layout))
}

fn choose_area(
    layout: &str,
    marker: &str,
    area: f64,
    rng: &mut WorldRng,
) -> Result<Vec<&'static str>> {
    match (layout, marker) {
        ("MooseNest", "randomtree") => Ok(vec![["evergreen", "deciduoustree"][rng.index(2)?]]),
        ("moontrees_2", "tree_area") => Ok(if rng.unit() < 0.9 {
            vec!["moon_tree"]
        } else {
            vec![]
        }),
        ("moontrees_2", "fissure_area") => Ok(vec!["moon_fissure"]),
        _ if ocean::is_area(layout, marker) => ocean::choose(layout, marker, area, rng),
        _ if maze::is_area(layout, marker) => maze::choose_area(marker, area, rng),
        _ if boons::LAYOUTS.contains(&layout) => boons::choose(layout, marker, rng),
        _ => areas::choose(layout, marker, area, rng),
    }
}

type Groups = LuaTable<&'static str, Vec<Object>>;

fn extend_group(
    groups: &mut Groups,
    name: &'static str,
    objects: impl IntoIterator<Item = Object>,
) {
    if let Some(group) = groups.get_mut(name) {
        group.extend(objects);
    } else {
        groups.insert_new(name, objects.into_iter().collect());
    }
}

fn objects(
    name: &str,
    asset: &'static Asset,
    swaps: &PrefabSwaps,
    rng: &mut WorldRng,
) -> Result<Vec<LayoutEntity>> {
    let mut authored = Groups::new();
    for AuthoredObject(prefab, position, size, properties) in &asset.objects {
        if let Some(prefab) = selected_prefab(prefab, swaps) {
            let object = Object {
                position: *position,
                size: *size,
                properties: Cow::Borrowed(properties),
            };
            extend_group(&mut authored, prefab, [object]);
        }
    }
    // LayoutForDefinition deep-copies the table in its Lua slot order before expanding areas.
    let mut groups = Groups::new();
    for (prefab, group) in authored.entries() {
        groups.insert_new(prefab, group);
    }
    let mut additions = Groups::new();
    for (&prefab, group) in groups.iter() {
        if is_area(name, prefab) {
            for object in group {
                let anchored = match prefab {
                    "monkeyisland_docksafearea" => Some((
                        "monkeyisland_dockgen_safeareacenter",
                        ocean::dock_area_properties(object.size),
                    )),
                    "archive_cookpot_area" => {
                        if rng.unit() >= 0.2 {
                            continue;
                        }
                        Some((
                            "archive_cookpot",
                            Map::from_iter([(
                                "data".into(),
                                serde_json::json!({"additems": ["refined_dust"]}),
                            )]),
                        ))
                    }
                    _ => None,
                };
                if let Some((name, properties)) = anchored {
                    let mut anchor = object.clone();
                    anchor.properties = Cow::Owned(properties);
                    extend_group(&mut additions, name, [anchor]);
                    continue;
                }
                for chosen in choose_area(name, prefab, object.size[0] * object.size[1], rng)? {
                    // Both draws are consumed even when the author specified a zero-size area.
                    let position = std::array::from_fn(|i| {
                        object.position[i] - object.size[i] / 2.0 + rng.unit() * object.size[i]
                    });
                    extend_group(
                        &mut additions,
                        chosen,
                        [Object {
                            position,
                            ..object.clone()
                        }],
                    );
                }
            }
        }
    }
    for (prefab, group) in additions.entries() {
        extend_group(&mut groups, prefab, group);
    }
    // Assigning nil to absent area keys still inserts hash slots in the game's Lua 5.1.
    // A rehash here can reorder every prefab, even in a room without any area markers.
    for &key in maze::area_keys(name) {
        if groups.get_mut(key).is_none() {
            groups.insert_new(key, Vec::new());
        }
        groups.remove(key);
    }
    let mut replacements = Vec::new();
    for (&key, group) in groups.iter() {
        if let Some(prefab) = areas::replacement(name, key, rng)? {
            replacements.push((key, prefab, group.clone()));
        }
    }
    let mut removed = Vec::new();
    for (key, prefab, objects) in replacements {
        groups.insert(prefab, objects);
        removed.push(key);
    }
    let mut entities = Vec::new();
    for (prefab, group) in groups.entries() {
        // Area keys retain their table slots while the generated prefab groups are added.
        if is_area(name, prefab) || removed.contains(&prefab) {
            continue;
        }
        for object in group {
            entities.push(LayoutEntity {
                prefab,
                offset: object.position,
                properties: object.properties.into_owned(),
            });
        }
    }
    Ok(entities)
}

pub(in crate::vanilla) fn prepare(
    name: &str,
    swaps: &PrefabSwaps,
    rng: &mut WorldRng,
) -> Result<LayoutDraft> {
    let (name, asset) = if let Some(&name) = boons::LAYOUTS.iter().find(|&&boon| boon == name) {
        (name, &ASSETS["small_boon"])
    } else if let Some(&(name, source)) = SHARED_ASSETS.iter().find(|&&(n, _)| n == name) {
        (name, &ASSETS[source])
    } else {
        let (key, asset) = ASSETS
            .get_key_value(name)
            .filter(|(key, _)| key.as_str() != "small_boon")
            .with_context(|| format!("unsupported authored layout {name}"))?;
        (key.as_str(), asset)
    };
    draft(name, asset, swaps, rng)
}

pub(super) fn draft(
    name: &'static str,
    asset: &'static Asset,
    swaps: &PrefabSwaps,
    rng: &mut WorldRng,
) -> Result<LayoutDraft> {
    let entities = objects(name, asset, swaps, rng)?;
    let spec = LayoutSpec {
        side: asset.side,
        ground: &asset.ground,
        start_mask: asset.start_mask,
        fill_mask: asset.fill_mask,
        layout_position: asset.layout_position,
        disable_transform: asset.disable_transform,
        force_rotation: asset.force_rotation,
        ..LayoutSpec::default()
    };
    Ok(LayoutDraft {
        name,
        spec,
        entities,
    })
}
