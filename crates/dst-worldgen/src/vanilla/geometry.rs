//! Graph site positions used by build 763928 before the mainland raster is baked.

pub(in crate::vanilla) mod automaton;
mod cells;
pub(super) mod connectivity;
pub(in crate::vanilla) mod encoding;
pub(super) mod frame;
pub(super) mod islands;
pub(super) mod landmasses;
pub(in crate::vanilla) mod maze;
pub(in crate::vanilla) mod maze_lines;
pub(in crate::vanilla) mod meta_maze;
pub mod points;
pub(super) mod raster;
pub(super) mod reservation;
pub(super) mod visual;

pub use cells::{CellEdge, SiteCell, site_cells};

use std::collections::HashMap;

mod springs;
use springs::Point;

use anyhow::Result;
use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SitePosition<'a> {
    pub id: &'a str,
    /// The native layout keeps doubles and rounds each coordinate to f32 for Lua's GetSite.
    pub x: f64,
    pub y: f64,
}

/// Initial positions from the ordered AddLink and AddExternalLink calls.
pub fn initial_sites<'a>(
    size: [u32; 2],
    links: impl IntoIterator<Item = [&'a str; 2]>,
) -> Vec<SitePosition<'a>> {
    layout_sites(size, links, 0)
}

/// Run the spring layout that drives the site positions in WorldGen_VoronoiPass.
/// The small surface initializes at 50 × 50 and uses 100 passes before adding islands.
pub fn layout_sites<'a>(
    size: [u32; 2],
    links: impl IntoIterator<Item = [&'a str; 2]>,
    passes: usize,
) -> Vec<SitePosition<'a>> {
    extend_sites(size, links, &[], passes, &|| Ok(())).expect("layout cannot be cancelled")
}

/// Lay out the graph, continuing from any existing unrounded mainland coordinates.
pub(super) fn extend_sites<'a>(
    size: [u32; 2],
    links: impl IntoIterator<Item = [&'a str; 2]>,
    existing: &[SitePosition<'_>],
    passes: usize,
    check: &dyn Fn() -> Result<()>,
) -> Result<Vec<SitePosition<'a>>> {
    let mut indices = HashMap::new();
    let mut names = Vec::new();
    let mut adjacency = Vec::new();
    for [first, second] in links {
        let [b, a] = [second, first].map(|id| {
            *indices.entry(id).or_insert_with(|| {
                names.push(id);
                adjacency.push(Vec::new());
                names.len() - 1
            })
        });
        adjacency[a].push(b);
        adjacency[b].push(a);
    }

    // Boost rectangle_topology owns a fresh minstd_rand independent of the world's PCG.
    let mut state = 1_u64;
    let mut coordinate = |extent: u32| {
        state = state * 48_271 % 2_147_483_647;
        (state - 1) as f64 * (1.0 / 2_147_483_646.0) * f64::from(extent)
    };
    let mut positions: Vec<_> = names
        .iter()
        .map(|_| Point {
            x: coordinate(size[0]),
            y: coordinate(size[1]),
        })
        .collect();
    for ((point, &id), old) in positions.iter_mut().zip(&names).zip(existing) {
        debug_assert_eq!(id, old.id);
        *point = Point { x: old.x, y: old.y };
    }
    springs::solve(&mut positions, &adjacency, passes, check)?;
    Ok(names
        .into_iter()
        .zip(positions)
        .map(|(id, Point { x, y })| SitePosition { id, x, y })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn independent_components_retain_the_native_initial_positions() {
        // Build 763928 GetSite after one pass. Disjoint components preserve the
        // initial positions because Boost cannot lay out a disconnected graph.
        let sites = layout_sites(
            [50, 50],
            [["START", "geo2"], ["geo2", "geo3"], ["geo4", "geo5"]],
            1,
        );
        let expected = [
            ("geo2", 0x3a93_4ef0, 0x4088_0d4a),
            ("START", 0x41f0_8a82, 0x4232_527f),
            ("geo3", 0x4241_9755, 0x4117_c077),
            ("geo5", 0x41cd_fd86, 0x419f_340f),
            ("geo4", 0x4152_532f, 0x4214_b3d6),
        ];
        let actual: Vec<_> = sites
            .iter()
            .map(|site| {
                (
                    site.id,
                    (site.x as f32).to_bits(),
                    (site.y as f32).to_bits(),
                )
            })
            .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn native_chain_converges_across_separate_passes() {
        // Read from build 763928 using GetSite after VoronoiPass(1), then (99).
        let links = [["START", "g2"], ["g2", "g3"], ["g3", "g4"], ["g4", "g5"]];
        let first = layout_sites([50, 50], links, 1);
        let last = extend_sites([50, 50], links, &first, 99, &|| Ok(())).unwrap();
        let bits = |sites: &[SitePosition<'_>]| -> Vec<_> {
            sites
                .iter()
                .map(|p| [(p.x as f32).to_bits(), (p.y as f32).to_bits()])
                .collect()
        };
        assert_eq!(
            bits(&first),
            [
                [0x420e_294e, 0x4211_b085],
                [0x4221_20a2, 0x4234_eeed],
                [0x41f8_218a, 0x41dc_0418],
                [0x41cd_fd6e, 0x4197_d42a],
                [0x419f_fbd0, 0x412c_b858],
            ]
        );
        assert_eq!(
            bits(&last),
            [
                [0x420e_dcd3, 0x4211_56fb],
                [0x4222_76f1, 0x4234_35b0],
                [0x41f6_497b, 0x41dd_1153],
                [0x41cc_d4e5, 0x4198_a130],
                [0x419f_fbd0, 0x412c_b858],
            ]
        );
    }
}
