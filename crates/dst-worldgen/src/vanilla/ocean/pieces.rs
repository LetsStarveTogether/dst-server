//! Authored set pieces placed on the unpainted ocean and during water population.

use anyhow::{Context, Result, ensure};
use serde::Serialize;
use serde_json::json;

use super::{COASTAL, IMPASSABLE, ROUGH, SWELL};
use crate::vanilla::{
    GroundEntity, PrefabSwaps, SurfaceTerrain, WorldRng,
    placement::{PreparedLayout, prepare_authored_layout},
};

/// The map/ocean_gen.lua calls on a default survival surface, in generation order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::vanilla) enum OceanLayouts {
    Prefill,
    Coastal,
    Swell,
    Rough,
}

#[derive(Debug, Clone, Serialize)]
pub struct OceanLayout {
    pub name: &'static str,
    /// A layout that fits nowhere has no origin or entities.
    pub origin: Option<[u32; 2]>,
    pub side: u32,
    pub entities: Vec<GroundEntity>,
}

impl OceanLayouts {
    fn tile(self) -> u16 {
        match self {
            Self::Prefill => IMPASSABLE,
            Self::Coastal => COASTAL,
            Self::Swell => SWELL,
            Self::Rough => ROUGH,
        }
    }

    // The game expands the definitions in Lua table traversal order before shuffling instances.
    fn names(self) -> &'static [&'static str] {
        match self {
            Self::Prefill => &["BrinePool1", "Waterlogged1", "BrinePool2", "BrinePool3"],
            Self::Coastal => &["BullkelpFarmSmall", "BullkelpFarmMedium"],
            Self::Swell => &[
                "CrabKing",
                "AbandonedBoat1",
                "AbandonedBoat2",
                "OceanMonument",
            ],
            Self::Rough => &[
                "HermitcrabIsland",
                "MonkeyIsland",
                "MonkeyIslandSmall",
                "OceanWhirlBigPortal",
            ],
        }
    }
}

fn count(name: &str, side: u32, rng: &mut WorldRng) -> Result<usize> {
    Ok(match name {
        "BrinePool1" => 4,
        "BrinePool2" | "BrinePool3" => 2,
        "Waterlogged1" | "BullkelpFarmMedium" => 3,
        "BullkelpFarmSmall" => 6,
        "AbandonedBoat1" | "AbandonedBoat2" => rng.index(2)?,
        "OceanMonument" => rng.index(3)?,
        "MonkeyIsland" => usize::from(side >= 425),
        "MonkeyIslandSmall" => usize::from(side < 425),
        _ => 1,
    })
}

/// Expand each definition once, then choose and orient each placement that fits.
pub(in crate::vanilla) fn place_water_layouts(
    kind: OceanLayouts,
    map: &mut SurfaceTerrain,
    swaps: &PrefabSwaps,
    rng: &mut WorldRng,
) -> Result<Vec<OceanLayout>> {
    let mut definitions = Vec::new();
    let mut sequence = Vec::new();
    for &name in kind.names() {
        let draft = prepare_authored_layout(name, swaps, rng)?;
        let index = definitions.len();
        definitions.push(draft);
        sequence.extend(std::iter::repeat_n(index, count(name, map.side, rng)?));
    }
    for len in (2..=sequence.len()).rev() {
        sequence.swap(len - 1, rng.index(len)?);
    }
    let mut layouts = Vec::with_capacity(sequence.len());
    for index in sequence {
        let draft = &definitions[index];
        let name = kind.names()[index];
        let side = draft.side();
        let margin = if matches!(name, "HermitcrabIsland" | "CrabKing") {
            0
        } else {
            5
        };
        let origin = find_site(map, side, margin, kind.tile(), rng)?;
        let mut entities = Vec::new();
        if let Some(origin) = origin {
            rng.index(1)?; // PlaceOceanLayout chooses among its single candidate.
            let layout = draft.positioned(rng)?;
            entities = install(map, origin, &layout);
            if kind == OceanLayouts::Rough {
                add_island(map, name, origin, side)?;
            }
        }
        layouts.push(OceanLayout {
            name,
            origin,
            side,
            entities,
        });
    }
    Ok(layouts)
}

fn find_site(
    map: &SurfaceTerrain,
    size: u32,
    margin: usize,
    tile: u16,
    rng: &mut WorldRng,
) -> Result<Option<[u32; 2]>> {
    const EDGE: usize = 16;
    let width = map.side as usize;
    let size = size as usize;
    ensure!(
        size > 0 && width > 2 * EDGE + size,
        "ocean layout does not fit the map dimensions"
    );
    let span = width - 2 * EDGE - size;
    let start_x = rng.index(span + 1)?;
    let start_y = rng.index(span + 1)?;
    let available = |x: usize, y: usize| {
        let i = y * width + x;
        map.tiles[i] == tile && map.tiledata[i] & 0x4000 == 0
    };
    for j in 0..span {
        let y = (start_y + j) % span + EDGE;
        let top = y - margin;
        let bottom = y + size - 1 + margin;
        let mut i = 0;
        while i < span {
            let x = (start_x + i) % span + EDGE;
            let left = x - margin;
            let right = x + size - 1 + margin;
            if !available(right, top) || !available(right, bottom) {
                i += size + 1;
            } else if !available(left, top) || !available(left, bottom) {
                i += 1;
            } else {
                let blocked =
                    (top..=bottom).find_map(|yy| (left..=right).find(|&xx| !available(xx, yy)));
                match blocked {
                    Some(xx) => i += xx.clamp(x, x + size - 1) - x + 1,
                    None => return Ok(Some([x as u32, y as u32])),
                }
            }
        }
    }
    Ok(None)
}

fn install(
    map: &mut SurfaceTerrain,
    origin: [u32; 2],
    layout: &PreparedLayout,
) -> Vec<GroundEntity> {
    let width = map.side as usize;
    let [x, y] = origin.map(|v| v as usize);
    let side = layout.side as usize;
    let entities = layout.install_positioned(map, origin.map(|v| v as i32));
    for yy in y..y + side {
        for flag in &mut map.tiledata[yy * width + x..yy * width + x + side] {
            *flag |= 0x4000;
        }
    }
    entities
}

fn add_island(map: &mut SurfaceTerrain, layout: &str, origin: [u32; 2], size: u32) -> Result<()> {
    let ground = map
        .ground
        .as_mut()
        .context("ocean islands require the existing story topology")?;
    let name = if layout == "MonkeyIslandSmall" {
        "MonkeyIsland"
    } else {
        layout
    };
    let id = format!("StaticLayoutIsland:{name}");
    let index = u16::try_from(ground.node_names.len() + 1)?;
    if let Some(topology) = &mut ground.topology {
        let [left, top] = origin.map(|v| v as i32 * 4 - map.side as i32 * 2);
        let world_side = (size * 4) as i32;
        let x = left + world_side / 2;
        let y = top + world_side / 2;
        let node = json!({
            "area": world_side * world_side,
            "c": 1,
            "cent": [x, y],
            "neighbours": {},
            "poly": [[left, top], [left + world_side, top],
                     [left + world_side, top + world_side], [left, top + world_side]],
            "tags": ["RoadPoison", "nohunt", "nohasslers", "not_mainland"],
            "type": 0,
            "x": x,
            "y": y,
            "validedges": {},
        });
        for (key, value) in [
            ("ids", json!(id)),
            ("story_depths", json!(0)),
            ("nodes", node),
        ] {
            topology[key]
                .as_array_mut()
                .context("incomplete story topology")?
                .push(value);
        }
    } else {
        ground.ocean_islands.push((id.clone(), origin, size));
    }
    ground.node_names.push(id);
    // AddSquareTopology includes both sides of the square.
    let [x, y] = origin.map(|v| v as usize);
    let width = map.side as usize;
    for yy in y..=y + size as usize {
        ground.node_id_tiles[yy * width + x..=yy * width + x + size as usize].fill(index);
    }
    Ok(())
}
