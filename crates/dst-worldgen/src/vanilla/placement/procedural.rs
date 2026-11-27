use anyhow::{Context, Result, ensure};

use super::{LayoutEntity, LayoutSpec, PreparedLayout, orient};
use crate::vanilla::WorldRng;

pub(super) const NAMES: &[&str] = &[
    "AntlionSpawningGround",
    "Farmplot",
    "SwampPig",
    "CropCircle",
    "HalloweenPumpkins",
    "MushroomRingSmall",
    "MushroomRingMedium",
    "MushroomRingLarge",
    "StoneHenge",
    "TreeFarm",
    "VillageSquare",
    "TreeBlocker",
    "RockBlocker",
    "InsanityBlocker",
    "SanityBlocker",
    "TeleportatoRingLayout",
];

const MUSHROOMS: &[&str] = &["red_mushroom", "green_mushroom", "blue_mushroom"];
const FARM: &[&str] = &["carrot_planted", "flower", "grass", "berrybush2"];
const CROPS: &[&str] = &["carrot_planted", "grass", "flower", "berrybush2"];
const HENGE: &[&str] = &[
    "rock2",
    "rock1",
    "evergreen_tall",
    "evergreen_normal",
    "evergreen_short",
    "sapling",
];
const ANTLION_GROUND: &[u16] = &[31, 4, 31, 4, 31, 31, 31, 4, 31, 31, 31, 31, 4, 31, 4, 31];
const RING_GROUND: &[u16] = &[
    0, 6, 6, 6, 0, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 6, 0, 6, 6, 6, 0,
];

enum Pattern {
    Center,
    Plot,
    Ring,
    Spiral,
    Grid,
    Square,
}
enum Plant {
    Fixed(&'static str),
    Choice(&'static [&'static str]),
}

pub(super) fn prepare(name: &str, rng: &mut WorldRng) -> Result<PreparedLayout> {
    use Pattern::{Center, Grid, Plot, Ring, Spiral, Square};
    use Plant::{Choice, Fixed};

    let name = *NAMES
        .iter()
        .find(|&&n| n == name)
        .context("unknown procedural layout")?;
    let (pattern, source, count, scale) = match name {
        "AntlionSpawningGround" => (Center, Fixed("antlion_spawner"), 1, 1.0),
        "Farmplot" => (Plot, Choice(FARM), 9, 0.3),
        "SwampPig" => (Plot, Choice(&FARM[..3]), 9, 0.3),
        "CropCircle" => (Spiral, Choice(CROPS), 15, 1.5),
        // Even a definition with a single prefab consumes one Lua random draw.
        "HalloweenPumpkins" => (Spiral, Choice(&["pumpkin"]), 15, 1.5),
        "MushroomRingSmall" => (Ring, Choice(MUSHROOMS), 7, 1.0),
        "MushroomRingMedium" => (Ring, Choice(MUSHROOMS), 10, 1.2),
        "MushroomRingLarge" => (Ring, Choice(MUSHROOMS), 15, 1.5),
        "StoneHenge" => (Ring, Choice(HENGE), 9, 1.2),
        "TreeFarm" => (Grid, Fixed("evergreen_short"), 16, 0.9),
        "VillageSquare" => (Square, Fixed("pighouse"), 8, 0.5),
        "TreeBlocker" => (
            Spiral,
            Choice(&["evergreen_short", "evergreen_normal", "evergreen_tall"]),
            185,
            0.9,
        ),
        "RockBlocker" => (Ring, Choice(&["rock1", "rock2"]), 35, 1.9),
        "InsanityBlocker" => (Ring, Choice(&["insanityrock"]), 55, 4.0),
        "SanityBlocker" => (Ring, Choice(&["sanityrock"]), 55, 4.0),
        "TeleportatoRingLayout" => (Ring, Fixed("flower_evil"), 15, 1.0),
        _ => unreachable!(),
    };
    let plant = match source {
        Fixed(id) => id,
        Choice(choices) => choices[rng.index(choices.len())?],
    };
    let mut entities = Vec::with_capacity(count + 1);
    if name == "TeleportatoRingLayout" {
        entities.push(entity("teleportato_ring", [0.0, 0.0]));
    }
    pattern.add(&mut entities, plant, count, rng)?;
    let mut spec = LayoutSpec {
        scale,
        ..LayoutSpec::default()
    };
    match name {
        "AntlionSpawningGround" => {
            spec.side = 4;
            spec.ground = ANTLION_GROUND;
            spec.start_mask = 7;
            spec.fill_mask = 7;
            spec.layout_position = 1;
        }
        "TreeBlocker"
        | "RockBlocker"
        | "InsanityBlocker"
        | "SanityBlocker"
        | "TeleportatoRingLayout" => {
            spec.fill_mask = 7;
            spec.layout_position = 1;
            if name == "TreeBlocker" {
                spec.side = 2;
                spec.ground = &[7; 4];
            }
            if name == "TeleportatoRingLayout" {
                spec.side = 5;
                spec.ground = RING_GROUND;
            }
        }
        _ => (),
    }
    Ok(orient(name, spec, entities, rng, false))
}

fn entity(prefab: &'static str, offset: [f64; 2]) -> LayoutEntity {
    LayoutEntity {
        prefab,
        offset,
        properties: Default::default(),
    }
}

impl Pattern {
    fn add(
        self,
        entities: &mut Vec<LayoutEntity>,
        prefab: &'static str,
        count: usize,
        rng: &mut WorldRng,
    ) -> Result<()> {
        let start = entities.len();
        for i in 1..=count {
            let n = i as f64;
            let offset = match self {
                Self::Center => [0.0, 0.0],
                Self::Plot => [((i - 1) % 3) as f64 - 1.0, ((i - 1) / 3) as f64 - 1.0],
                Self::Ring => {
                    let (x, y) = (std::f64::consts::TAU / count as f64 * n).sin_cos();
                    [x, y]
                }
                Self::Spiral => {
                    let s = n / 32.0;
                    let (x, y) = (s * 512.0).sqrt().sin_cos();
                    [x * s.sqrt(), y * s.sqrt()]
                }
                // GetGridPositions counts from one before taking the column remainder.
                Self::Grid => [
                    (i % 3) as f64 - 1.5,
                    (i / 3) as f64 - count.div_ceil(3) as f64 * 0.5,
                ],
                Self::Square => {
                    let t = 12.0 / count as f64 * n;
                    if t < 3.0 {
                        [t - 1.5, -1.5]
                    } else if t < 6.0 {
                        [1.5, t - 4.5]
                    } else if t < 9.0 {
                        [7.5 - t, 1.5]
                    } else {
                        [-1.5, 10.5 - t]
                    }
                }
            };
            entities.push(entity(prefab, offset));
        }
        if matches!(self, Self::Spiral) {
            // TranslateFunction reads every requested position after the shuffle.
            ensure!(
                rng.shuffle(&mut entities[start..]).len() == count,
                "missing position in spiral layout"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha256};

    #[test]
    fn crop_circle_can_swap_with_the_shuffled_suffix_but_needs_every_position() -> Result<()> {
        let mut rng = WorldRng::seeded(920_311_938);
        let layout = prepare("CropCircle", &mut rng)?;
        let [x, y] = layout.entities[13].offset;
        assert!((x - 0.2688401367269049).abs() < 1e-12);
        assert!((y - 0.917489771542255).abs() < 1e-12);
        assert_eq!(rng.next_word(), 3_944_662_637);

        // A nil definition fails immediately. A nil position fails after the full shuffle.
        for (seed, next) in [(1_754_662_845, 918_597_614), (2_626_277_707, 693_112_361)] {
            let mut rng = WorldRng::seeded(seed);
            assert!(prepare("CropCircle", &mut rng).is_err());
            assert_eq!(rng.next_word(), next);
        }
        Ok(())
    }

    #[test]
    fn prepared_layouts_match_the_dedicated_server() {
        // Build 763928, math.randomseed(317) before each original layout, ReserveSpace origin (0, 0).
        let mut digest = Sha256::new();
        for &name in NAMES {
            let mut rng = WorldRng::seeded(317);
            let layout = prepare(name, &mut rng).unwrap();
            digest.update(name.as_bytes());
            digest.update([0]);
            digest.update(layout.radius().to_le_bytes());
            digest.update([layout.start_mask, layout.fill_mask, layout.layout_position]);
            digest.update((layout.tiles.len() as u32).to_le_bytes());
            for &tile in &layout.tiles {
                digest.update(tile.to_le_bytes());
            }
            digest.update((layout.entities.len() as u32).to_le_bytes());
            for entity in &layout.entities {
                digest.update(entity.prefab.as_bytes());
                digest.update([0]);
                for value in layout.tile_position([0, 0], entity) {
                    digest.update(value.to_le_bytes());
                }
            }
            digest.update(rng.next_word().to_le_bytes());
        }
        let expected: [u8; 32] = [
            0x26, 0x7a, 0xae, 0x36, 0xd3, 0xd4, 0x4b, 0xae, 0x78, 0xeb, 0x0e, 0x76, 0x31, 0x8b,
            0x2a, 0x86, 0xc1, 0x79, 0x91, 0xcb, 0x1f, 0xef, 0xde, 0x41, 0x43, 0x93, 0x8b, 0x17,
            0xd8, 0x52, 0xb0, 0xe4,
        ];
        assert_eq!(digest.finalize().as_slice(), expected);
    }
}
