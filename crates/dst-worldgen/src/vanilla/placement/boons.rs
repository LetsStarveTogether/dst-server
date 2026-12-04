//! Item and resource areas of the shared small_boon layout in the stock 763928 surface.

use anyhow::{Result, bail};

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

const TRINKETS: &[&str] = &["trinket_4", "trinket_13"];

fn pick(choices: &[&'static str], rng: &mut WorldRng) -> Result<&'static str> {
    // PickSome(1) and GetRandomItem both draw once, even from a one-element array.
    Ok(choices[rng.index(choices.len())?])
}

fn repeated(
    min: usize,
    max: usize,
    choices: &[&'static str],
    rng: &mut WorldRng,
) -> Result<Vec<&'static str>> {
    let count = min + rng.index(max - min + 1)?;
    (0..count).map(|_| pick(choices, rng)).collect()
}

pub(super) fn choose(layout: &str, area: &str, rng: &mut WorldRng) -> Result<Vec<&'static str>> {
    // The target build activates Hallowed Nights by default in its four basic resource boons.
    let objects = match (layout, area) {
        ("WoodBoon", "item_area") => vec![
            "candybag",
            "halloweencandy_1",
            "halloweencandy_2",
            "trinket_4",
            "pumpkin_bomb",
        ],
        ("WoodBoon", "resource_area") => repeated(2, 4, TRINKETS, rng)?,
        ("RockBoon", "item_area") => {
            let mut items = vec!["pumpkin_lantern"];
            items.extend(repeated(1, 2, TRINKETS, rng)?);
            items
        }
        ("RockBoon", "resource_area") => vec![pick(TRINKETS, rng)?],
        ("GrassBoon", "item_area") => vec![
            "candybag",
            "halloweencandy_3",
            "halloweencandy_4",
            "halloweencandy_5",
            "halloweencandy_6",
            "pumpkin_bomb",
            "pumpkin_bomb",
        ],
        ("GrassBoon", "resource_area") => repeated(
            2,
            4,
            &[
                "torch",
                "halloweencandy_8",
                "trinket_9",
                "trinket_9",
                "trinket_9",
            ],
            rng,
        )?,
        ("TwigsBoon", "item_area") => vec![
            "trinket_4",
            "candybag",
            "trinket_9",
            "skeleton",
            "skeleton",
            "skeleton",
            "pumpkin_bomb",
        ],
        ("TwigsBoon", "resource_area") => vec![
            "trinket_13",
            "trinket_9",
            "trinket_9",
            "halloweencandy_7",
            "skeleton",
            "skeleton",
            "pumpkin_bomb",
            "pumpkin_bomb",
        ],
        ("CookingBoon", "item_area") => {
            let mut items = vec!["cookingrecipecard", "cookingrecipecard", "cookbook"];
            items.extend(repeated(
                3,
                4,
                &["spoiled_food", "spoiled_fish", "spoiled_fish_small"],
                rng,
            )?);
            items
        }
        ("CookingBoon", "resource_area") => vec!["cookpot"],
        ("FishingBoon", "item_area") => vec![
            "oceanfishingrod",
            "spoiled_fish_small",
            pick(
                &[
                    "oceanfishinglure_spoon_red",
                    "oceanfishinglure_spoon_green",
                    "oceanfishinglure_spoon_blue",
                    "oceanfishinglure_spinner_red",
                    "oceanfishinglure_spinner_green",
                    "oceanfishinglure_spinner_blue",
                ],
                rng,
            )?,
            pick(
                &[
                    "trinket_8",
                    "oceanfishingbobber_ball",
                    "oceanfishingbobber_oval",
                    "oceanfishingbobber_crow",
                    "oceanfishingbobber_robin",
                ],
                rng,
            )?,
        ],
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
        ("Level2WoodBoon", "item_area") => vec![pick(&["armorwood", "axe"], rng)?],
        ("Level2WoodBoon", "resource_area") => repeated(3, 5, &["boards"], rng)?,
        ("Level2RockBoon", "item_area") => vec![pick(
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
        )?],
        ("Level2RockBoon", "resource_area") => repeated(3, 5, &["cutstone"], rng)?,
        ("Level2GrassBoon", "item_area") => vec![pick(&["torch", "trap"], rng)?],
        ("Level2GrassBoon", "resource_area") => repeated(3, 5, &["rope"], rng)?,
        ("Level2TwigsBoon", "item_area") => vec![pick(&["armorgrass"], rng)?],
        ("Level2TwigsBoon", "resource_area") => repeated(3, 5, &["twigs"], rng)?,
        ("MiscBoon", "item_area") => vec![pick(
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
        )?],
        ("WeaponBoon", "item_area") => vec![pick(
            &[
                "blowdart_sleep",
                "blowdart_fire",
                "blowdart_pipe",
                "boomerang",
            ],
            rng,
        )?],
        ("Level4Boon", "item_area") => vec![pick(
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
        )?],
        (
            "FishingBoon" | "FarmingBoon" | "MiscBoon" | "WeaponBoon" | "Level4Boon",
            "resource_area",
        ) => Vec::new(),
        _ => bail!("unknown boon area {layout}/{area}"),
    };
    Ok(objects)
}
