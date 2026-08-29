use std::collections::HashSet;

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
    #[serde(skip)]
    pub(in crate::vanilla) overlaps: Vec<usize>,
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

        // WorldGen_Commit merges coincident integer sites before ConvertToTileMap scales them.
        let overlaps = coincident_sites(&sites, committed_side);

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
        Ok(Self {
            side,
            sites,
            overlaps,
        })
    }
}

fn coincident_sites(sites: &[SitePosition<'_>], side: u32) -> Vec<usize> {
    let points = sites.iter().map(|p| [p.x as i32, p.y as i32]);
    let mut occupied = HashSet::with_capacity(sites.len());
    if points.clone().all(|p| occupied.insert(p)) {
        return Vec::new();
    }
    // Each border contributes both endpoints and a segment to the sweep.
    // At either extreme x, order by low point, vertical, high point, then horizontals.
    let side = side as i32;
    let [a, b, c, d] = [[0, 0], [side, 0], [side, 2], [0, 2]];
    let border = [a, b, [0, 3], b, c, [side, 1], c, d, [0, 4], d, a, [0, 1]];
    let mut events: Vec<_> = points.chain(border).enumerate().collect();
    partition_sites(&mut events);
    occupied.clear();
    events
        .into_iter()
        .filter_map(|(i, point)| (i < sites.len() && !occupied.insert(point)).then_some(i))
        .collect()
}

// Only libstdc++'s partition steps permute equal points. The final insertion
// sort preserves their order, which determines which room loses its cell.
fn partition_sites(events: &mut [(usize, [i32; 2])]) {
    let n = events.len();
    if n <= 16 {
        return;
    }
    let mut sample = [n - 1, n / 2, 1];
    sample.sort_by_key(|&i| events[i].1);
    events.swap(0, sample[1]);
    let pivot = events[0].1;
    let (mut left, mut right) = (1, n - 1);
    loop {
        while events[left].1 < pivot {
            left += 1;
        }
        while events[right].1 > pivot {
            right -= 1;
        }
        if left >= right {
            break;
        }
        events.swap(left, right);
        left += 1;
        right -= 1;
    }
    partition_sites(&mut events[..left]);
    partition_sites(&mut events[left..]);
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
