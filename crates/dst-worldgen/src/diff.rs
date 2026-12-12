use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{GridLayer, Layer, MapEntity, MapFields, MapView};

/// Corresponding tile rectangles in two maps. Coordinates use each map's own grid.
#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TerrainRegion {
    pub left: [u32; 2],
    pub right: [u32; 2],
    pub size: [u32; 2],
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct CellDifference {
    pub changed: u64,
    pub unknown: u64,
    /// Inclusive minimum x, minimum y, maximum x, maximum y of known differences.
    pub bounds: Option<[u32; 4]>,
}

impl CellDifference {
    fn change(&mut self, x: u32, y: u32) {
        self.changed += 1;
        self.bounds = Some(match self.bounds {
            Some([x0, y0, x1, y1]) => [x0.min(x), y0.min(y), x1.max(x), y1.max(y)],
            None => [x, y, x, y],
        });
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum FieldDifference {
    Equal,
    Different,
    Cells(CellDifference),
    Entities {
        added: usize,
        removed: usize,
    },
    Unavailable {
        left: &'static str,
        right: &'static str,
    },
    Incomparable {
        reason: &'static str,
    },
}

#[derive(Clone, Debug, Serialize)]
pub struct MapDifference {
    pub left_size: [u32; 2],
    pub right_size: [u32; 2],
    pub terrain: Option<CellDifference>,
    pub fields: BTreeMap<String, FieldDifference>,
}

fn status<T>(value: Option<&Layer<T>>) -> &'static str {
    match value {
        None | Some(Layer::NotRequested) => "not_requested",
        Some(Layer::Missing) => "missing",
        Some(Layer::Present(_)) => "present",
    }
}

fn compare_layers<T>(
    left: Option<&Layer<T>>,
    right: Option<&Layer<T>>,
    compare: impl FnOnce(&T, &T) -> FieldDifference,
) -> FieldDifference {
    match (left, right) {
        (Some(Layer::Present(a)), Some(Layer::Present(b))) => compare(a, b),
        _ => FieldDifference::Unavailable {
            left: status(left),
            right: status(right),
        },
    }
}

fn equality<T: PartialEq>(a: &T, b: &T) -> FieldDifference {
    if a == b {
        FieldDifference::Equal
    } else {
        FieldDifference::Different
    }
}

type Point = [u64; 2];
type Target<'a> = (&'a str, Point);

impl MapEntity {
    fn point(&self) -> Point {
        [self.x, self.z].map(|v| if v == 0.0 { 0 } else { v.to_bits() })
    }
}

impl MapView {
    fn entity_targets(&self) -> BTreeMap<u64, Target<'_>> {
        let mut targets = BTreeMap::new();
        for (prefab, records) in &self.entities {
            if let Layer::Present(records) = records {
                for entity in records {
                    if let Some(id) = entity.id {
                        targets.insert(id, (prefab.as_str(), entity.point()));
                    }
                }
            }
        }
        targets
    }

    /// Compare equal-size maps in their grid coordinates. Different dimensions are reported separately.
    pub fn compare(&self, other: &Self, fields: &MapFields) -> Result<MapDifference> {
        self.validate_terrain()?;
        other.validate_terrain()?;
        let left_size = [self.width, self.height];
        let right_size = [other.width, other.height];
        let mut result = MapDifference {
            left_size,
            right_size,
            terrain: None,
            fields: BTreeMap::new(),
        };
        if left_size == right_size {
            result.terrain = Some(self.compare_terrain_region(
                other,
                &TerrainRegion {
                    left: [0, 0],
                    right: [0, 0],
                    size: left_size,
                },
            )?);
        }

        for &layer in &fields.grids {
            let difference =
                compare_layers(self.grids.get(&layer), other.grids.get(&layer), |a, b| {
                    if left_size != right_size {
                        return FieldDifference::Incomparable {
                            reason: "different dimensions",
                        };
                    }
                    if self.origin.stage != other.origin.stage {
                        return FieldDifference::Incomparable {
                            reason: "different sampling stages",
                        };
                    }
                    if layer == GridLayer::NodeIdTileMap {
                        match (self.node_ids(), other.node_ids()) {
                            (Some(a), Some(b)) if a == b => {}
                            (Some(_), Some(_)) => {
                                return FieldDifference::Incomparable {
                                    reason: "topology.ids differs between maps",
                                };
                            }
                            _ => {
                                return FieldDifference::Incomparable {
                                    reason: "node grid has no topology.ids dictionary",
                                };
                            }
                        }
                    }
                    if a.len() != self.tiles.len() || b.len() != other.tiles.len() {
                        return FieldDifference::Incomparable {
                            reason: "grid length differs from terrain",
                        };
                    }
                    let mut changes = CellDifference::default();
                    for (i, (a, b)) in a.iter().zip(b).enumerate() {
                        if a != b {
                            changes.change(
                                (i % self.width as usize) as u32,
                                (i / self.width as usize) as u32,
                            );
                        }
                    }
                    FieldDifference::Cells(changes)
                });
            result.fields.insert(layer.as_str().into(), difference);
        }
        // A comparison defaults to terrain. Only expand explicitly chosen layers.
        let selected = fields.layers.as_ref().map(|_| fields.for_view());
        let fields = selected.as_deref().unwrap_or(fields);
        if selected.is_some() && fields.want_hermit_island() {
            result.fields.insert(
                "hermit_island".into(),
                equality(&self.hermit_island, &other.hermit_island),
            );
        }
        if fields.roads {
            result.fields.insert(
                "roads".into(),
                compare_layers(Some(&self.roads), Some(&other.roads), equality),
            );
        }
        if fields.topology {
            result.fields.insert(
                "topology".into(),
                compare_layers(Some(&self.topology), Some(&other.topology), equality),
            );
        }
        if fields.adjacency {
            result.fields.insert(
                "adj".into(),
                compare_layers(Some(&self.adjacency), Some(&other.adjacency), equality),
            );
        }
        if !fields.prefabs.is_empty() {
            let left_targets = self.entity_targets();
            let right_targets = other.entity_targets();
            for name in &fields.prefabs {
                let changes =
                    compare_layers(self.entities.get(name), other.entities.get(name), |a, b| {
                        entity_difference(a, b, &left_targets, &right_targets)
                    });
                result.fields.insert(format!("ents/{name}"), changes);
            }
        }
        Ok(result)
    }

    /// Report changes in left-map coordinates, comparing terrain by its name in each world.
    pub fn compare_terrain_region(
        &self,
        other: &Self,
        region: &TerrainRegion,
    ) -> Result<CellDifference> {
        let left_rows = self.terrain_rows(region.left, region.size)?;
        let right_rows = other.terrain_rows(region.right, region.size)?;
        let mut common = BTreeMap::new();
        let left = terrain_symbols(self, &mut common);
        let right = terrain_symbols(other, &mut common);
        let mut changes = CellDifference::default();
        for (y, (a, b)) in left_rows.zip(right_rows).enumerate() {
            for (x, (&a, &b)) in a.iter().zip(b).enumerate() {
                let a = left.get(usize::from(a)).copied().unwrap_or(0);
                let b = right.get(usize::from(b)).copied().unwrap_or(0);
                if a == 0 || b == 0 {
                    changes.unknown += 1;
                } else if a != b {
                    changes.change(region.left[0] + x as u32, region.left[1] + y as u32);
                }
            }
        }
        Ok(changes)
    }

    fn terrain_rows(
        &self,
        [x, y]: [u32; 2],
        [width, height]: [u32; 2],
    ) -> Result<impl Iterator<Item = &[u16]>> {
        self.validate_terrain()?;
        ensure!(
            width > 0
                && height > 0
                && x.checked_add(width).is_some_and(|end| end <= self.width)
                && y.checked_add(height).is_some_and(|end| end <= self.height),
            "comparison rectangle lies outside the map"
        );
        Ok(self
            .tiles
            .chunks_exact(self.width as usize)
            .skip(y as usize)
            .take(height as usize)
            .map(move |row| &row[x as usize..(x + width) as usize]))
    }

    fn node_ids(&self) -> Option<&Value> {
        match &self.topology {
            Layer::Present(topology) => topology.get("ids"),
            _ => self.grid_node_ids.as_ref(),
        }
        .filter(|ids| ids.is_object() || ids.is_array())
    }
}

fn terrain_symbols<'a>(map: &'a MapView, common: &mut BTreeMap<&'a str, u32>) -> Vec<u32> {
    let size = map
        .tile_names
        .last_key_value()
        .map_or(0, |(&id, _)| usize::from(id) + 1);
    let mut symbols = vec![0; size];
    for (&id, name) in &map.tile_names {
        // Zero is reserved for an ID missing from this world's dictionary.
        let next = common.len() as u32 + 1;
        symbols[usize::from(id)] = *common.entry(name).or_insert(next);
    }
    symbols
}

fn entity_difference(
    a: &[MapEntity],
    b: &[MapEntity],
    left: &BTreeMap<u64, Target<'_>>,
    right: &BTreeMap<u64, Target<'_>>,
) -> FieldDifference {
    let mut counts = BTreeMap::new();
    for (records, targets, delta) in [(a, left, -1isize), (b, right, 1isize)] {
        for entity in records {
            let target = match entity.target {
                Some(id) => {
                    let Some(value) = targets.get(&id) else {
                        return FieldDifference::Incomparable {
                            reason: "referenced entity is missing from the view",
                        };
                    };
                    Some(*value)
                }
                None => None,
            };
            *counts.entry((entity.point(), target)).or_default() += delta;
        }
    }
    let (mut added, mut removed) = (0, 0);
    for count in counts.into_values() {
        if count > 0 {
            added += count as usize;
        } else {
            removed += isize::unsigned_abs(count);
        }
    }
    FieldDifference::Entities { added, removed }
}
