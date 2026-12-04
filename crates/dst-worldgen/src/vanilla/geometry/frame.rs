use anyhow::{Result, ensure};
use serde::Serialize;

use super::SitePosition;
use crate::vanilla::story::TerrainFlags;

pub(in crate::vanilla) struct TerrainSite<'a> {
    pub position: [f32; 2],
    pub parent: &'a str,
    pub kind: u8,
    pub connection: u8,
    pub tile: u16,
    pub flags: TerrainFlags,
}

/// Site coordinates in the square used by `WorldGen_ConvertToTileMap`.
#[derive(Debug, Clone, Serialize)]
pub struct TileFrame<'a> {
    pub side: u32,
    pub sites: Vec<SitePosition<'a>>,
}

impl<'a> TileFrame<'a> {
    pub(in crate::vanilla) fn from_layout(
        mut sites: Vec<SitePosition<'a>>,
        minimum_side: u32,
    ) -> Result<Self> {
        ensure!(!sites.is_empty(), "cannot frame an empty graph");
        let (minimum, span) = bounds(&sites);
        let committed_side = span[0].max(span[1]) as u32 + 40;
        center(&mut sites, committed_side, minimum, span);

        let side = committed_side.max(minimum_side);
        if committed_side != side {
            let scale = side as f32 / committed_side as f32;
            for site in &mut sites {
                site.x = f64::from(site.x as f32 * scale);
                site.y = f64::from(site.y as f32 * scale);
            }
        }
        // Conversion measures the rounded coordinates again, even at the original size.
        let (minimum, span) = bounds(&sites);
        center(&mut sites, side, minimum, span);
        Ok(Self { side, sites })
    }
}

fn bounds(sites: &[SitePosition<'_>]) -> ([f32; 2], [f32; 2]) {
    let mut min = [f32::INFINITY; 2];
    let mut max = [f32::NEG_INFINITY; 2];
    for site in sites {
        for (i, value) in [site.x as f32, site.y as f32].into_iter().enumerate() {
            min[i] = min[i].min(value);
            max[i] = max[i].max(value);
        }
    }
    (min, [max[0] - min[0], max[1] - min[1]])
}

fn center(sites: &mut [SitePosition<'_>], side: u32, min: [f32; 2], span: [f32; 2]) {
    let offset = std::array::from_fn::<_, 2, _>(|i| side as f32 * 0.5 - (min[i] + span[i] * 0.5));
    for site in sites {
        site.x = f64::from(site.x as f32 + offset[0]);
        site.y = f64::from(site.y as f32 + offset[1]);
    }
}
