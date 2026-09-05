//! Item and resource areas of the shared small_boon layout.

use anyhow::{Result, bail};

use super::areas::sample;
use crate::vanilla::WorldRng;

pub(super) const LAYOUTS: &[&str] = &[
    "WoodBoon",
    "RockBoon",
    "GrassBoon",
    "TwigsBoon",
    "CookingBoon",
    "FishingBoon",
    "FarmingBoon",
    "Level2WoodBoon",
    "Level2RockBoon",
    "Level2GrassBoon",
    "Level2TwigsBoon",
    "MiscBoon",
    "WeaponBoon",
    "Level4Boon",
];

fn resources(choices: &[&'static str], rng: &mut WorldRng) -> Vec<&'static str> {
    sample(3 + rng.offset(3), choices, rng)
}

pub(super) fn choose(layout: &str, area: &str, rng: &mut WorldRng) -> Result<Vec<&'static str>> {
    let objects = match (layout, area) {
        ("WoodBoon", "item_area") => sample(1, &["shovel", "axe"], rng),
        ("WoodBoon", "resource_area") => resources(&["log"], rng),
        ("RockBoon", "resource_area") => {
            resources(&["rocks", "rocks", "rocks", "rocks", "flint"], rng)
        }
        ("GrassBoon", "resource_area") => resources(&["cutgrass"], rng),
        ("TwigsBoon", "item_area") => Vec::new(),
        ("CookingBoon", "item_area") => {
            let mut items = vec!["cookingrecipecard", "cookingrecipecard", "cookbook"];
            items.extend(sample(
                3 + rng.offset(2),
                &["spoiled_food", "spoiled_fish", "spoiled_fish_small"],
                rng,
            ));
            items
        }
        ("CookingBoon", "resource_area") => vec!["cookpot"],
        ("FishingBoon", "item_area") => {
            let lures = [
                "oceanfishinglure_spoon_red",
                "oceanfishinglure_spoon_green",
                "oceanfishinglure_spoon_blue",
                "oceanfishinglure_spinner_red",
                "oceanfishinglure_spinner_green",
                "oceanfishinglure_spinner_blue",
            ];
            let bobbers = [
                "trinket_8",
                "oceanfishingbobber_ball",
                "oceanfishingbobber_oval",
                "oceanfishingbobber_crow",
                "oceanfishingbobber_robin",
            ];
            vec![
                "oceanfishingrod",
                "spoiled_fish_small",
                lures[rng.pairs_index(lures.len())],
                bobbers[rng.pairs_index(bobbers.len())],
            ]
        }
        ("FarmingBoon", "item_area") => vec![
            "farm_plow_item",
            "plantregistryhat",
            "poop",
            "poop",
            "spoiled_food",
            "spoiled_food",
            "spoiled_food",
            "guano",
        ],
        ("Level2WoodBoon", "item_area") => sample(1, &["armorwood", "axe"], rng),
        ("Level2WoodBoon", "resource_area") => resources(&["boards"], rng),
        ("RockBoon" | "Level2RockBoon", "item_area") => sample(
            1,
            &[
                "pickaxe",
                "pickaxe",
                "pickaxe",
                "pickaxe",
                "pickaxe",
                "pickaxe",
                "rock1",
                "rock2",
                "gunpowder",
            ],
            rng,
        ),
        ("Level2RockBoon", "resource_area") => resources(&["cutstone"], rng),
        ("GrassBoon" | "Level2GrassBoon", "item_area") => sample(1, &["torch", "trap"], rng),
        ("Level2GrassBoon", "resource_area") => resources(&["rope"], rng),
        ("Level2TwigsBoon", "item_area") => sample(1, &["armorgrass"], rng),
        ("TwigsBoon" | "Level2TwigsBoon", "resource_area") => resources(&["twigs"], rng),
        ("MiscBoon", "item_area") => sample(
            1,
            &[
                "winterhat",
                "tophat",
                "bushhat",
                "featherhat",
                "trunkvest_winter",
                "trunkvest_summer",
                "cane",
                "sweatervest",
            ],
            rng,
        ),
        ("WeaponBoon", "item_area") => sample(
            1,
            &[
                "blowdart_sleep",
                "blowdart_fire",
                "blowdart_pipe",
                "boomerang",
            ],
            rng,
        ),
        ("Level4Boon", "item_area") => sample(
            1,
            &[
                "firestaff",
                "icestaff",
                "armormarble",
                "panflute",
                "cane",
                "hambat",
                "nightsword",
                "onemanband",
            ],
            rng,
        ),
        (
            "FishingBoon" | "FarmingBoon" | "MiscBoon" | "WeaponBoon" | "Level4Boon",
            "resource_area",
        ) => Vec::new(),
        _ => bail!("unknown boon area {layout}/{area}"),
    };
    Ok(objects)
}

#[test]
fn upper_endpoint_skips_the_wood_tool_and_picks_the_last_fishing_lure() -> Result<()> {
    let mut rng = WorldRng::seeded(1_754_662_845);
    assert!(choose("WoodBoon", "item_area", &mut rng.clone())?.is_empty());
    let gear = choose("FishingBoon", "item_area", &mut rng)?;
    assert_eq!(gear[2], "oceanfishinglure_spinner_blue");
    assert_eq!(gear[3], "oceanfishingbobber_ball");
    Ok(())
}
