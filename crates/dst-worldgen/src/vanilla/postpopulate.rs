//! Entity names and teleporter links resolved by Graph:GlobalPostPopulate.
use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasherDefault, Hasher};

use anyhow::{Context, Result};
use serde_json::json;

use super::GroundEntity;

const WORMHOLE_ID: u32 = 2_300_000;

#[derive(Default)]
struct FnvHasher(u64);

impl Hasher for FnvHasher {
    #[inline]
    fn write(&mut self, bytes: &[u8]) {
        let mut h = if self.0 == 0 {
            0xcbf2_9ce4_8422_2325
        } else {
            self.0
        };
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0100_0000_01b3);
        }
        self.0 = h;
    }

    #[inline]
    fn finish(&self) -> u64 {
        self.0
    }
}

/// Pair consecutive markers using the location's prefab and preserve each group's entity order.
/// The stock forest and cave both begin at ID 2,300,000. The two atrium pillars already carry
/// their separate, authored targets.
pub fn resolve_entities(
    wormhole_prefab: &'static str,
    entities: impl IntoIterator<Item = GroundEntity>,
    mut next_unit: impl FnMut() -> f64,
) -> Result<BTreeMap<&'static str, Vec<GroundEntity>>> {
    let mut buckets: HashMap<&'static str, Vec<GroundEntity>, BuildHasherDefault<FnvHasher>> =
        HashMap::with_capacity_and_hasher(160, Default::default());
    for entity in entities {
        buckets.entry(entity.prefab).or_default().push(entity);
    }
    let mut groups: BTreeMap<_, Vec<_>> = buckets.into_iter().collect();

    if let Some(markers) = groups.remove("wormhole_MARKER") {
        let wormholes = groups.entry(wormhole_prefab).or_default();
        let mut markers = markers.into_iter();
        let mut id = WORMHOLE_ID;
        while let (Some(first), Some(second)) = (markers.next(), markers.next()) {
            for (mut marker, own, target) in [(first, id, id + 1), (second, id + 1, id)] {
                marker.prefab = wormhole_prefab;
                marker.properties.insert("id".into(), own.into());
                marker
                    .properties
                    .insert("data".into(), json!({"teleporter": {"target": target}}));
                wormholes.push(marker);
            }
            id += 2;
        }
    }

    for (proxy, name) in [
        ("lunar_island_rock1", "rock1"),
        ("lunar_island_rock2", "rock2"),
        ("lunar_island_rocks", "rocks"),
    ] {
        if let Some(source) = groups.remove(proxy) {
            groups
                .entry(name)
                .or_default()
                .extend(source.into_iter().map(|mut entity| {
                    entity.prefab = name;
                    entity
                }));
        }
    }

    if let Some(pieces) = groups.remove("worldgen_chesspieces") {
        let names = ["knight", "bishop", "rook"];
        for mut entity in pieces {
            let selected = (next_unit() * names.len() as f64) as usize;
            let name = *names
                .get(selected)
                .context("worldgen chess piece choice outside its list")?;
            entity.prefab = name;
            groups.entry(name).or_default().push(entity);
        }
    }
    Ok(groups)
}

#[cfg(test)]
pub(in crate::vanilla) mod tests {
    use super::*;
    use crate::vanilla::{PopulatedRoom, SurfaceTerrain, tests::hex};
    use serde_json::Value;
    use sha2::{Digest, Sha256};
    use std::fmt::Write;

    /// Only these four source groups are exclusive to land. Use the original order
    /// already present in the population test, then compare the entries appended by the server.
    pub(in crate::vanilla) fn check_land_proxies(map: &SurfaceTerrain, rooms: &[PopulatedRoom]) {
        let expected = match map.seed {
            12346 => "11278e00f02f375acc62ad67074de46c2b0cdccb6c4b2ca823a1706f40a2dd91",
            81731 => "5d43939848cd0cf4ea32d896fcb91782fca7092d7312d97981c3344a0bd40381",
            _ => return,
        };
        let layouts = &map.ground.as_ref().unwrap().layouts;
        let proxies = layouts
            .iter()
            .flat_map(|layout| &layout.entities)
            .chain(rooms.iter().flat_map(|room| &room.entities))
            .filter(|e| {
                matches!(
                    e.prefab,
                    "wormhole_MARKER"
                        | "lunar_island_rock1"
                        | "lunar_island_rock2"
                        | "lunar_island_rocks"
                )
            });
        let groups = resolve_entities("wormhole", proxies.cloned(), || {
            panic!("default forest spent RNG on entity resolution")
        })
        .unwrap();
        let mut rows = String::new();
        for (name, entities) in groups {
            for entity in entities {
                let mut props = Value::Object(entity.properties);
                props.sort_all_objects();
                writeln!(
                    rows,
                    "{name}\t{:016x}\t{:016x}\t{props}",
                    entity.x.to_bits(),
                    entity.z.to_bits()
                )
                .unwrap();
            }
        }
        assert_eq!(
            hex(&Sha256::digest(rows)),
            expected,
            "global post-population seed {}",
            map.seed
        );
    }
}
