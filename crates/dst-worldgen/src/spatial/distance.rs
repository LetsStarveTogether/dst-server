//! Distances to the nearest target tile, in world units.
use std::collections::{HashMap, VecDeque};

use anyhow::{Result, ensure};
use imageproc::distance_transform::euclidean_squared_distance_transform;
use serde::Serialize;

use super::{Grid, Link, Point, Region, TILE_SCALE};

#[derive(Debug)]
pub struct DistanceField {
    grid: Grid,
    values: Vec<f64>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LocationScore {
    pub point: Point,
    pub distances: Vec<f64>,
    pub total: f64,
}

impl Region {
    /// Exact Euclidean distances between tile centres, ignoring obstacles.
    pub fn distances(&self) -> DistanceField {
        let mut values = euclidean_squared_distance_transform(&self.mask).into_raw();
        for value in &mut values {
            *value = value.sqrt() * f64::from(TILE_SCALE);
        }
        DistanceField {
            grid: self.grid,
            values,
        }
    }

    /// Distance to this region through a mask. A reciprocal crossing adds no walking length.
    /// Targets and crossings outside the traversable region are excluded.
    pub fn walking(&self, through: &Self, links: &[Link]) -> Result<DistanceField> {
        let grid = self.grid;
        grid.check(through.grid)?;
        let open = |i: usize| through.mask.as_raw()[i] != 0;
        let mut crossings: HashMap<usize, Vec<usize>> = HashMap::new();
        for &[a, b] in links {
            let (a, b) = (grid.index(a)?, grid.index(b)?);
            if open(a) && open(b) {
                crossings.entry(a).or_default().push(b);
                crossings.entry(b).or_default().push(a);
            }
        }
        let mut values = vec![f64::INFINITY; self.mask.len()];
        let mut queue = VecDeque::new();
        for i in self.indices().filter(|&i| open(i)) {
            values[i] = 0.;
            queue.push_back(i);
        }
        // Multi-source 0-1 BFS. Crossings stay on this frontier, walking goes to the next.
        while let Some(i) = queue.pop_front() {
            let distance = values[i];
            if let Some(destinations) = crossings.get(&i) {
                for &j in destinations {
                    if distance < values[j] {
                        values[j] = distance;
                        queue.push_front(j);
                    }
                }
            }
            let step = distance + f64::from(TILE_SCALE);
            for j in grid.neighbors(i) {
                if open(j) && step < values[j] {
                    values[j] = step;
                    queue.push_back(j);
                }
            }
        }
        Ok(DistanceField { grid, values })
    }

    /// Minimise a weighted sum at a single selected tile. Ties follow row-major order.
    pub fn best(&self, goals: &[(&DistanceField, f64)]) -> Result<Option<LocationScore>> {
        ensure!(!goals.is_empty(), "expected at least one distance field");
        for (field, weight) in goals {
            self.grid.check(field.grid)?;
            ensure!(
                weight.is_finite() && *weight > 0.,
                "weights must be positive and finite"
            );
        }
        let mut minimum = f64::INFINITY;
        let mut best = None;
        'candidate: for i in self.indices() {
            let mut total = 0.;
            for (field, weight) in goals {
                let distance = field.values[i];
                if !distance.is_finite() {
                    continue 'candidate;
                }
                total += distance * weight;
                ensure!(total.is_finite(), "weighted distance overflow");
                if total >= minimum {
                    continue 'candidate;
                }
            }
            minimum = total;
            best = Some(i);
        }
        Ok(best.map(|index| LocationScore {
            point: self.grid.center(self.grid.tile(index)),
            distances: goals.iter().map(|(field, _)| field.values[index]).collect(),
            total: minimum,
        }))
    }
}

impl DistanceField {
    /// None means that no target can be reached from this tile.
    pub fn at(&self, point: Point) -> Result<Option<f64>> {
        let value = self.values[self.grid.index(point)?];
        Ok(value.is_finite().then_some(value))
    }

    pub fn within(&self, minimum: f64, maximum: f64) -> Result<Region> {
        ensure!(
            minimum.is_finite() && minimum >= 0. && minimum <= maximum,
            "invalid distance interval"
        );
        let range = minimum..=maximum;
        Ok(Region::from_iter(
            self.grid,
            self.values
                .iter()
                .map(|d| d.is_finite() && range.contains(d)),
        ))
    }
}
