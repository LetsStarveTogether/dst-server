//! Area and placeholder callbacks in the vanilla land layouts.

use anyhow::{Result, bail};

use crate::vanilla::WorldRng;

pub(super) fn is_area(layout: &str, marker: &str) -> bool {
    matches!(
        (layout, marker),
        ("Balatro", "balatro_card_area")
            | ("HalloweenPumpkinCarving", "pumpkincarver")
            | ("Sculptures_2" | "Sculptures_5", "sculpture_random")
            | ("junk_yard", "grass_area" | "wobot_area")
            | ("EvergreenSinkhole", "lights" | "innertrees" | "outertrees")
            | ("GrassySinkhole", "lights" | "grassarea")
            | ("PondSinkhole", "lights" | "pondarea")
            | ("MilitaryEntrance", "cave_hole_area")
            | ("WalledGarden", "plants")
            | ("Spiral", "relics")
            | ("lures_and_worms", "lures")
            | ("skeleton_mushjack", "stumps")
    )
}

pub(super) fn choose(
    layout: &str,
    marker: &str,
    area: f64,
    rng: &mut WorldRng,
) -> Result<Vec<&'static str>> {
    debug_assert!(is_area(layout, marker));
    Ok(match marker {
        "balatro_card_area" => sample(2 + rng.offset(3), &["playing_card"], rng),
        "pumpkincarver" => {
            // Lua concatenates the roll onto the prefab name, even for a roll of 4.
            let names = [
                "pumpkincarver1",
                "pumpkincarver2",
                "pumpkincarver3",
                "pumpkincarver4",
            ];
            vec![names[rng.offset(3)]]
        }
        "sculpture_random" => {
            let choices = if layout == "Sculptures_5" {
                if rng.offset(2) != 0 {
                    return Ok(Vec::new());
                }
                [
                    "statue_marble",
                    "marblepillar",
                    "sculpture_knight",
                    "sculpture_bishop",
                ]
            } else {
                [
                    "statue_marble_muse",
                    "statue_marble_pawn",
                    "sculpture_knight",
                    "sculpture_bishop",
                ]
            };
            sample(1, &choices, rng)
        }
        "wobot_area" => vec!["storage_robot"],
        "lights" => vec!["cavelight"; 2],
        "innertrees" => sample((area * 0.5) as usize, &["evergreen"], rng),
        "outertrees" => sample((area * 0.2) as usize, &["evergreen", "sapling"], rng),
        "grassarea" => sample((area * 0.4) as usize, &["grass"], rng),
        "pondarea" => vec!["pond", "grass", "grass", "berrybush", "sapling", "sapling"],
        "cave_hole_area" => vec!["cave_hole"],
        "plants" => sample(
            (area * 0.3) as usize,
            &[
                "cave_fern",
                "lichen",
                "flower_cave",
                "flower_cave_double",
                "flower_cave_triple",
            ],
            rng,
        ),
        "relics" => sample(
            15,
            &[
                "ruins_plate",
                "ruins_bowl",
                "ruins_chair",
                "ruins_chipbowl",
                "ruins_vase",
                "ruins_table",
                "ruins_rubble_table",
                "ruins_rubble_chair",
                "ruins_rubble_vase",
                "thulecite_pieces",
                "rocks",
            ],
            rng,
        ),
        "lures" => {
            let mut plants = sample(10, &["wormlight_plant"], rng);
            plants.extend(sample(3, &["worm_spawner"], rng));
            plants
        }
        // The blue mushroom version is the last definition registered by pointsofinterest.lua.
        "stumps" => vec!["mushtree_tall_stump"; 3],
        "grass_area" => {
            let mut choices = vec!["grass"; 1 + rng.offset(4)];
            for _ in 0..1 + rng.offset(3) {
                if rng.unit() < 0.5 {
                    choices.push("evergreen_stump");
                }
            }
            choices
        }
        _ => bail!("unknown area {marker} in {layout}"),
    })
}

// PickSomeWithDups and PickSome(1) skip nil without repeating the draw.
pub(super) fn sample(
    count: usize,
    choices: &[&'static str],
    rng: &mut WorldRng,
) -> Vec<&'static str> {
    (0..count).filter_map(|_| rng.pick(choices)).collect()
}

pub(super) fn replacement(
    layout: &str,
    marker: &str,
    rng: &mut WorldRng,
) -> Result<Option<&'static str>> {
    if (layout, marker) == ("DefaultStart", "welcomitem") {
        // All three welcome markers share a single random draw.
        rng.index(1)?;
        return Ok(Some("flower"));
    }
    Ok(None)
}

#[test]
fn balatro_allows_a_fifth_card_and_skips_nil_draws() -> Result<()> {
    let swaps = crate::vanilla::PrefabSwaps {
        grass: "regular grass",
        twigs: "regular twigs",
        berries: "regular berries",
    };
    for (seed, count, next) in [
        (1_754_662_845, 5, 743_448_089),
        (920_311_938, 2, 1_879_671_834),
    ] {
        let mut rng = WorldRng::seeded(seed);
        let layout = super::prepare_layout("Balatro", &swaps, &mut rng)?;
        let cards = layout
            .entities
            .iter()
            .filter(|e| e.prefab == "playing_card");
        assert_eq!(cards.count(), count);
        assert_eq!(rng.next_word(), next);
    }
    Ok(())
}
