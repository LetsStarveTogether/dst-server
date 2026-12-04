//! Area callbacks from build 763928's `map/layouts.lua`.

use anyhow::{Result, bail};
use serde_json::{Map, Value, json};

use crate::vanilla::{WorldRng, lua_number};

pub(super) fn is_area(layout: &str, marker: &str) -> bool {
    matches!(
        (layout, marker),
        ("BrinePool1" | "BrinePool2" | "BrinePool3", "saltstack_area")
            | ("BullkelpFarmSmall" | "BullkelpFarmMedium", "kelp_area")
            | ("CrabKing", "stack_area")
            | (
                "AbandonedBoat1" | "AbandonedBoat2",
                "item_area1" | "item_area2" | "mast_area" | "fishing_item_area" | "seastack_area"
            )
            | ("Waterlogged1", "treearea")
            | ("OceanWhirlBigPortal", "mast_area" | "stack_area")
            | (
                "MonkeyIsland" | "MonkeyIslandSmall",
                "monkeyisland_prefabs" | "monkeyhut_area" | "monkeyisland_docksafearea"
            )
    )
}

pub(super) fn dock_area_properties([width, height]: [f64; 2]) -> Map<String, Value> {
    Map::from_iter([(
        "data".into(),
        json!({"width": lua_number(width), "height": lua_number(height)}),
    )])
}

pub(super) fn choose(
    layout: &str,
    marker: &str,
    area: f64,
    rng: &mut WorldRng,
) -> Result<Vec<&'static str>> {
    let selected = match marker {
        "saltstack_area" => optional("saltstack", 0.9, rng),
        "kelp_area" => optional("bullkelp_plant", 0.9, rng),
        "stack_area" | "seastack_area" => optional(
            "seastack",
            if layout == "OceanWhirlBigPortal" {
                0.3
            } else {
                0.9
            },
            rng,
        ),
        "item_area1" => {
            let choices = if layout == "AbandonedBoat1" {
                ["spoiled_fish", "spoiled_fish_small"]
            } else {
                ["oar_driftwood", "oar"]
            };
            vec![choices[usize::from(rng.unit() >= 0.5)]]
        }
        "item_area2" => vec![if rng.unit() >= 0.5 {
            "twigs"
        } else {
            "cutgrass"
        }],
        "fishing_item_area" if layout == "AbandonedBoat1" => vec!["chum"],
        "fishing_item_area" => vec![if rng.unit() >= 0.5 {
            "oceanfishinglure_hermit_snow"
        } else {
            "oceanfishinglure_hermit_heavy"
        }],
        "mast_area" if layout == "AbandonedBoat1" => vec!["mast_broken"],
        "mast_area" if layout == "AbandonedBoat2" => vec![],
        "monkeyhut_area" => vec!["monkeyhut", "monkeyhut"],
        "monkeyisland_prefabs" => {
            let choices = [
                "bananabush",
                "monkeytail",
                "palmconetree_short",
                "palmconetree_normal",
                "palmconetree_tall",
                "pirate_flag_pole",
            ];
            let mut contents = Vec::new();
            for _ in 0..(area / 5.0 + 0.5).floor() as usize {
                contents.push(choices[rng.index(choices.len())?]);
            }
            contents.extend([
                "bananabush",
                "palmconetree_normal",
                "monkeytail",
                "lightcrab",
            ]);
            if rng.unit() > 0.5 {
                contents.push("lightcrab");
            }
            contents
        }
        "treearea" => {
            let mut contents = vec!["oceantree"];
            append_chances(&mut contents, "oceantree", 6, 0.1, rng);
            contents.extend(["oceanvine", "oceanvine_deco"]);
            for (prefab, tries, chance) in [
                ("oceanvine", 1, 0.2),
                ("watertree_root", 3, 0.3),
                ("oceanvine_deco", 3, 0.3),
                ("oceanvine_cocoon", 2, 0.3),
                ("fireflies", 10, 0.4),
            ] {
                append_chances(&mut contents, prefab, tries, chance, rng);
            }
            contents
        }
        "mast_area" => {
            let choices = ["boards", "twigs", "cutgrass"];
            let mut goods = Vec::new();
            if rng.unit() < 0.75 {
                goods.push(choices[rng.index(choices.len())?]);
                for _ in 0..3 {
                    if rng.unit() < 0.5 {
                        goods.push(choices[rng.index(choices.len())?]);
                    }
                }
            }
            goods
        }
        _ => bail!("unknown ocean layout area {marker}"),
    };
    Ok(selected)
}

fn optional(prefab: &'static str, chance: f64, rng: &mut WorldRng) -> Vec<&'static str> {
    (rng.unit() < chance)
        .then_some(prefab)
        .into_iter()
        .collect()
}

fn append_chances(
    out: &mut Vec<&'static str>,
    prefab: &'static str,
    tries: usize,
    chance: f64,
    rng: &mut WorldRng,
) {
    for _ in 0..tries {
        if rng.unit() < chance {
            out.push(prefab);
        }
    }
}
