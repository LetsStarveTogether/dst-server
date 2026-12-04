//! Entity placement in ordinary small surface rooms after GetPointsForSite.
mod rules;
#[cfg(test)]
pub(in crate::vanilla) mod tests;

use std::collections::BTreeMap;

use super::{
    GroundEntity, PrefabSwaps, SurfaceTerrain, geometry::points::SitePoint, story::hundredths,
    table::LuaTable,
};
use rules::{Count, RoomContents};
pub(in crate::vanilla) use rules::{item_tags, room};

type Weights = LuaTable<&'static str, f64>;
type Densities = BTreeMap<&'static str, f64>;

// Room literals reserve their hash slots. Story:GetRoom then deep-copies them with pairs.
fn room_table<V: Copy>(
    fields: &'static [(&'static str, V)],
    copies: u8,
) -> LuaTable<&'static str, V> {
    let mut literal = LuaTable::with_capacity(fields.len());
    for &(name, value) in fields {
        literal.insert_new(name, value);
    }
    let mut result = literal;
    for _ in 0..copies {
        result = copy_pairs(&result);
    }
    result
}

fn copy_pairs<V: Copy>(source: &LuaTable<&'static str, V>) -> LuaTable<&'static str, V> {
    let mut result = LuaTable::new();
    for (&name, &value) in source.iter() {
        result.insert_new(name, value);
    }
    result
}

impl RoomContents {
    fn distribution(
        &self,
        swaps: &PrefabSwaps,
        copies: u8,
        chance: f64,
        unit: &mut impl FnMut() -> f64,
    ) -> (Weights, Densities) {
        let source = room_table(self.weights, copies);
        let mut weights = Weights::new();
        for (&name, &weight) in source.iter() {
            let name = rules::choices(name).map_or(name, |choices| {
                // GetRandomItem returns the last visited element even at Lua's inclusive upper bound.
                let i = ((unit() * choices.len() as f64) as usize).min(choices.len() - 1);
                choices[i]
            });
            weights.insert(name, weight);
        }
        let inactive: Vec<_> = weights
            .iter()
            .filter_map(|(&name, &weight)| (!rules::active(name, swaps)).then_some((name, weight)))
            .collect();
        let mut removed = Densities::new();
        for (name, weight) in inactive {
            weights.remove(name);
            // getFilteredSpawnWeight excludes the requested prefab and all alternative
            // resource prefabs, then puts this weight back after the summation.
            let total = source
                .iter()
                .filter(|&(&other, _)| other != name && !rules::alternate(other))
                .map(|(_, &w)| w)
                .sum::<f64>()
                + weight;
            removed.insert(name, weight / total * chance);
        }
        let proxies: Vec<_> = weights
            .iter()
            .filter_map(|(&name, &weight)| Some((name, rules::proxy(name)?, weight)))
            .collect();
        for &(name, _, _) in &proxies {
            weights.remove(name);
        }
        for (_, name, weight) in proxies {
            weights.insert(name, weight);
        }
        (weights, removed)
    }

    fn counts(
        &self,
        area: usize,
        copies: u8,
        unit: &mut impl FnMut() -> f64,
    ) -> LuaTable<&'static str, usize> {
        let mut counts = LuaTable::new();
        for (prefab, count) in room_table(self.counts, copies).entries() {
            let count = match count {
                Count::Fixed(n) => n,
                Count::Chance(chance) => usize::from(unit() < chance),
                Count::PerArea(divisor) => (area / divisor).max(1),
                Count::Random { min, max } => {
                    min + (unit() * (max - min + 1) as f64).floor() as usize
                }
            };
            counts.insert_new(prefab, count);
        }
        counts
    }
}

// The native picker inserts each key before applying its filter, which affects later hash slots.
pub(in crate::vanilla) struct Choices {
    entries: Vec<(&'static str, f64)>,
    total: f64,
}

impl Choices {
    pub(in crate::vanilla) fn from_room(
        weights: &'static [(&'static str, f64)],
        tile: u16,
    ) -> Self {
        Self::on_tile(&room_table(weights, 1), tile)
    }

    fn on_tile(weights: &Weights, tile: u16) -> Self {
        let mut eligible = Weights::new();
        for (&name, &weight) in weights.iter() {
            eligible.insert_new(name, weight);
            if !rules::allows(name, tile) {
                eligible.remove(name);
            }
        }
        let entries: Vec<_> = eligible.entries().collect();
        Self {
            total: entries.iter().map(|&(_, w)| w).sum(),
            entries,
        }
    }

    pub(in crate::vanilla) fn pick(&self, unit: &mut impl FnMut() -> f64) -> Option<&'static str> {
        if self.total <= 0.0 {
            return None;
        }
        let mut threshold = unit() * self.total;
        for &(name, weight) in &self.entries {
            threshold -= weight;
            if threshold <= 0.0 {
                return Some(name);
            }
        }
        None
    }
}

/// Populate a stock room template with the default world density settings.
/// Points must be the result of its one natural GetPointsForSite call and the stream
/// must continue immediately after that call. Tags have already assigned extra prefabs.
/// The function reserves every placed tile on the same map for subsequent rooms.
pub(in crate::vanilla) fn populate_room(
    contents: &RoomContents,
    background: bool,
    swaps: &PrefabSwaps,
    extra_prefabs: &[&'static str],
    points: &[SitePoint],
    terrain: &mut SurfaceTerrain,
    mut unit: impl FnMut() -> f64,
) -> (Vec<GroundEntity>, Option<Densities>) {
    let area = points.len();
    let copies = 1 + u8::from(background) + u8::from(contents.roomified);
    let counts = contents.counts(area, copies, &mut unit);
    if counts.iter().map(|(_, n)| *n).sum::<usize>() > points.len() {
        return (Vec::new(), None);
    }
    let mut entities = Vec::new();
    let mut points = points.iter();
    for prefab in counts
        .entries()
        .flat_map(|(name, count)| std::iter::repeat_n(name, count))
        .chain(extra_prefabs.iter().copied())
    {
        let Some(point) = points.next() else {
            return (entities, None);
        };
        add_entity(terrain, contents, prefab, point, &mut unit, &mut entities);
    }
    if points.as_slice().is_empty() {
        return (entities, None);
    }
    let Some(chance) = contents.chance else {
        return (entities, Some(Densities::new()));
    };
    let (weights, removed) = contents.distribution(swaps, copies, chance, &mut unit);
    let mut tiles = BTreeMap::new();
    for point in points {
        if unit() < chance {
            let choices = tiles
                .entry(point.tile)
                .or_insert_with(|| Choices::on_tile(&weights, point.tile));
            if let Some(prefab) = choices.pick(&mut unit) {
                add_entity(terrain, contents, prefab, point, &mut unit, &mut entities);
            }
        }
    }
    let mut densities = Densities::new();
    for entity in &entities {
        *densities.entry(entity.prefab).or_default() += 1.0;
    }
    for count in densities.values_mut() {
        *count /= area as f64;
    }
    densities.extend(removed);
    (entities, Some(densities))
}

fn add_entity(
    terrain: &mut SurfaceTerrain,
    contents: &RoomContents,
    prefab: &'static str,
    point: &SitePoint,
    unit: &mut impl FnMut() -> f64,
    entities: &mut Vec<GroundEntity>,
) {
    if let Some(position) = terrain.reserve_entity([f64::from(point.x), f64::from(point.y)]) {
        let [x, z] = scattered_position(position, &mut *unit);
        let mut properties = serde_json::Map::new();
        if contents.spiderden_stage && prefab == "spiderden" {
            let stage = if unit() < 0.2 { 2 } else { 1 };
            properties.insert(
                "data".into(),
                serde_json::json!({"growable":{"stage":stage}}),
            );
        } else if contents.vent_data
            && let Some(data) = rules::vent_state(prefab, unit)
        {
            properties.insert("data".into(), data);
        }
        entities.push(GroundEntity {
            prefab,
            x,
            z,
            properties,
        });
    }
}

// Lua evaluates (world + draw * 2) - 1 separately on each axis.
pub(in crate::vanilla) fn scattered_position(
    position: [f64; 2],
    mut unit: impl FnMut() -> f64,
) -> [f64; 2] {
    position.map(|world| hundredths(world + unit() * 2.0 - 1.0))
}
