use std::collections::{BTreeMap, VecDeque};

use anyhow::{Result, ensure};
use serde::Serialize;

use super::terrain::{Terrain, with_terrain};
use super::{DEFAULT_SURFACE, SurfaceTerrain};
use crate::Road;

mod raster;
mod spline;

/// Road control points for one forest generation attempt, in native tile coordinates.
#[derive(Debug, Clone, Serialize)]
pub struct SurfaceRoads {
    pub side: u32,
    pub paths: Vec<Vec<[f32; 2]>>,
}

impl SurfaceRoads {
    /// Mark the surface cells covered by the engine's road brush, just after land connectivity.
    pub(super) fn paint(&self, map: &mut SurfaceTerrain) {
        debug_assert_eq!(map.side, self.side);
        for path in &self.paths {
            spline::visit_road_quads(self.side, path, |quad| raster::paint_quad(map, quad));
        }
    }

    /// Apply the minimum length drawn at the end of world generation and convert to saved world coordinates.
    pub fn saved_roads(&self, minimum_points: usize) -> Result<BTreeMap<u32, Road>> {
        ensure!(
            (3..=6).contains(&minimum_points),
            "the native minimum road length must be in 3..=6"
        );
        Ok(self
            .paths
            .iter()
            .enumerate()
            .filter(|(_, path)| path.len() >= minimum_points)
            .map(|(i, path)| {
                let points = path
                    .iter()
                    .map(|p| {
                        p.map(|v| {
                            ((f64::from(v) - f64::from(self.side) / 2.) * 4. * 10.).floor() / 10.
                        })
                    })
                    .collect();
                (
                    (i + 1) as u32,
                    Road {
                        weight: if i == 0 { 3. } else { 1. },
                        points,
                    },
                )
            })
            .collect())
    }
}

/// Derive the first forest attempt's road network before layouts and room population.
pub fn surface_roads(seed: u32) -> Result<SurfaceRoads> {
    surface_roads_checked(seed, || Ok(()))
}

/// Check for cancellation while laying out the first forest attempt's road network.
pub fn surface_roads_checked(seed: u32, check: impl Fn() -> Result<()>) -> Result<SurfaceRoads> {
    with_terrain(seed, &DEFAULT_SURFACE, &check, |_, frame, terrain, _| {
        Ok(terrain.roads(frame.side))
    })
}

impl Terrain<'_> {
    pub(super) fn roads(&self, side: u32) -> SurfaceRoads {
        let allowed = |i: usize| {
            let site = &self.sites[i];
            site.kind != 1
                && !site.flags.clear_links
                && (!site.flags.road_poison || site.flags.force_connected)
        };
        let landmasses = self.landmasses();
        // Stock forests pass join_islands=false. Even two rooms in the same task can lie on different landmasses.
        let edges = self.links.iter().copied().filter(|&[a, b]| {
            allowed(a)
                && allowed(b)
                && (landmasses.same(a, b)
                    || self.sites[a].flags.force_connected
                    || self.sites[b].flags.force_connected)
        });
        let trail = self.pig_village_trail(edges.clone());
        let mut roads: Vec<VecDeque<[f32; 2]>> = Vec::new();
        for [a, b] in edges {
            // Only the pig village trail may cross a forced link through a RoadPoison room.
            if self.sites[a].flags.road_poison || self.sites[b].flags.road_poison {
                continue;
            }
            let [p, q] = [a, b].map(|i| self.sites[i].position);
            if trail
                .windows(2)
                .any(|pair| pair == [p, q] || pair == [q, p])
            {
                continue;
            }
            let mut joined = false;
            for road in &mut roads {
                if road.back() == Some(&p) {
                    road.push_back(q);
                } else if road.front() == Some(&q) {
                    road.push_front(p);
                } else {
                    continue;
                }
                joined = true;
                break;
            }
            if !joined {
                roads.push([p, q].into());
            }
        }
        let mut result = Vec::with_capacity(roads.len() + 1);
        if !trail.is_empty() {
            result.push(trail);
        }
        result.extend(roads.into_iter().map(Vec::from));
        SurfaceRoads {
            side,
            paths: result,
        }
    }

    fn pig_village_trail(&self, edges: impl Iterator<Item = [usize; 2]>) -> Vec<[f32; 2]> {
        let named = |room: &str| {
            self.cells
                .iter()
                .position(|s| s.id.rsplit(':').next() == Some(room))
        };
        let (Some(start), Some(end)) = (named("PigVillage"), named("PigKingdom")) else {
            return Vec::new();
        };
        let mut adjacent = vec![Vec::new(); self.sites.len()];
        for [a, b] in edges {
            adjacent[a].push(b);
            adjacent[b].push(a);
        }
        let mut parents = vec![None; self.sites.len()];
        // The king's search visits the latest link first when paths have equal length.
        let mut queue = VecDeque::from([end]);
        parents[end] = Some(end);
        while let Some(u) = queue.pop_front() {
            if u == start {
                break;
            }
            for &v in adjacent[u].iter().rev() {
                if parents[v].is_none() {
                    parents[v] = Some(u);
                    queue.push_back(v);
                }
            }
        }
        if parents[start].is_none() {
            return Vec::new();
        }
        let mut trail = vec![self.sites[start].position];
        let mut a = start;
        while a != end {
            let b = parents[a].unwrap();
            let p = self.sites[a].position;
            let q = self.sites[b].position;
            if self.cells[a].edges.iter().any(|e| e.neighbor == Some(b)) {
                trail.push([(p[0] + q[0]) * 0.5, (p[1] + q[1]) * 0.5]);
            }
            trail.push(q);
            a = b;
        }
        trail
    }
}

#[cfg(test)]
mod tests;
