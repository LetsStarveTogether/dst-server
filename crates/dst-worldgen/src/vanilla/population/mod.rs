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
pub(super) fn room_table<V: Copy>(
    fields: &[(&'static str, V)],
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

enum ResolvedWeights {
    Static(&'static rules::WeightPlan),
    Dynamic(Weights),
}

impl ResolvedWeights {
    fn choices_on_tile(&self, tile: u16) -> ChoicesRef {
        match self {
            Self::Static(plan) => {
                if plan
                    .direct
                    .iter()
                    .all(|&(name, _)| rules::allows(name, tile))
                {
                    ChoicesRef::Static(&plan.all_allowed)
                } else {
                    ChoicesRef::Owned(Choices::on_tile_entries(plan.direct.iter().copied(), tile))
                }
            }
            Self::Dynamic(weights) => ChoicesRef::Owned(Choices::on_tile_entries(
                weights.iter().map(|(&k, &v)| (k, v)),
                tile,
            )),
        }
    }
}

enum ChoicesRef {
    Static(&'static Choices),
    Owned(Choices),
}

impl ChoicesRef {
    #[inline]
    fn as_ref(&self) -> &Choices {
        match self {
            Self::Static(c) => c,
            Self::Owned(c) => c,
        }
    }
}

/// Reusable scratch buffers across rooms in one world population pass.
#[derive(Default)]
pub(in crate::vanilla) struct PopulateScratch {
    resolved_counts: Vec<usize>,
    tiles: Vec<(u16, ChoicesRef)>,
    counts_by_prefab: Vec<(&'static str, usize)>,
}

impl RoomContents {
    fn distribution(
        &self,
        swaps: &PrefabSwaps,
        copies: u8,
        chance: f64,
        unit: &mut impl FnMut() -> f64,
    ) -> (ResolvedWeights, Densities) {
        let plan = &self.weights[(copies - 1) as usize];
        if !self.has_choices
            && !self.has_proxies
            && plan
                .source
                .iter()
                .all(|&(name, _)| rules::active(name, swaps))
        {
            return (ResolvedWeights::Static(plan), Densities::new());
        }

        let mut weights = Weights::new();
        for &(name, weight) in &plan.source {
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
            let total = plan
                .source
                .iter()
                .filter(|&&(other, _)| other != name && !rules::alternate(other))
                .map(|&(_, w)| w)
                .sum::<f64>()
                + weight;
            removed.insert(name, weight / total * chance);
        }
        if self.has_proxies {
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
        }
        (ResolvedWeights::Dynamic(weights), removed)
    }

    fn eval_counts(
        &self,
        area: usize,
        copies: u8,
        unit: &mut impl FnMut() -> f64,
        out: &mut Vec<usize>,
    ) -> (&'static rules::CountPlan, usize) {
        let plan = &self.counts[(copies - 1) as usize];
        out.clear();
        let mut total = 0;
        for &(_, count) in &plan.eval {
            let n = match count {
                Count::Fixed(n) => n,
                Count::Chance(chance) => usize::from(unit() < chance),
                Count::PerArea(divisor) => (area / divisor).max(1),
                Count::Random { min, max } => {
                    min + (unit() * (max - min + 1) as f64).floor() as usize
                }
            };
            total += n;
            out.push(n);
        }
        (plan, total)
    }
}

// The native picker inserts each key before applying its filter, which affects later hash slots.
pub(in crate::vanilla) struct Choices {
    entries: Vec<(&'static str, f64)>,
    total: f64,
}

impl Choices {
    pub(super) fn from_entries(entries: Vec<(&'static str, f64)>) -> Self {
        Self {
            total: entries.iter().map(|&(_, w)| w).sum(),
            entries,
        }
    }

    pub(in crate::vanilla) fn from_room(
        weights: &'static [(&'static str, f64)],
        tile: u16,
    ) -> Self {
        let table = room_table(weights, 1);
        Self::on_tile_entries(table.iter().map(|(&k, &v)| (k, v)), tile)
    }

    fn on_tile_entries(weights: impl IntoIterator<Item = (&'static str, f64)>, tile: u16) -> Self {
        let mut eligible = Weights::new();
        for (name, weight) in weights {
            eligible.insert_new(name, weight);
            if !rules::allows(name, tile) {
                eligible.remove(name);
            }
        }
        Self::from_entries(eligible.entries().collect())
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
#[allow(clippy::too_many_arguments)]
pub(in crate::vanilla) fn populate_room(
    contents: &RoomContents,
    background: bool,
    swaps: &PrefabSwaps,
    extra_prefabs: &[&'static str],
    points: &[SitePoint],
    terrain: &mut SurfaceTerrain,
    scratch: &mut PopulateScratch,
    mut unit: impl FnMut() -> f64,
) -> (Vec<GroundEntity>, Option<Densities>) {
    let area = points.len();
    let copies = 1 + u8::from(background) + u8::from(contents.roomified);
    let (count_plan, count_total) =
        contents.eval_counts(area, copies, &mut unit, &mut scratch.resolved_counts);
    if count_total > points.len() {
        return (Vec::new(), None);
    }
    let mut entities = Vec::new();
    let mut points = points.iter();
    for prefab in count_plan
        .emit_order
        .iter()
        .flat_map(|&idx| {
            let (name, _) = count_plan.eval[idx];
            std::iter::repeat_n(name, scratch.resolved_counts[idx])
        })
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
    // Almost every room spans 1–3 distinct tile IDs; a tiny linear cache beats BTreeMap lookups.
    scratch.tiles.clear();
    for point in points {
        if unit() < chance {
            let idx = match scratch.tiles.iter().position(|(t, _)| *t == point.tile) {
                Some(i) => i,
                None => {
                    scratch
                        .tiles
                        .push((point.tile, weights.choices_on_tile(point.tile)));
                    scratch.tiles.len() - 1
                }
            };
            if let Some(prefab) = scratch.tiles[idx].1.as_ref().pick(&mut unit) {
                add_entity(terrain, contents, prefab, point, &mut unit, &mut entities);
            }
        }
    }
    scratch.counts_by_prefab.clear();
    for entity in &entities {
        if let Some((_, n)) = scratch
            .counts_by_prefab
            .iter_mut()
            .find(|(p, _)| *p == entity.prefab)
        {
            *n += 1;
        } else {
            scratch.counts_by_prefab.push((entity.prefab, 1));
        }
    }
    let inv_area = area as f64;
    let mut densities = Densities::new();
    for &(prefab, count) in &scratch.counts_by_prefab {
        densities.insert(prefab, count as f64 / inv_area);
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
