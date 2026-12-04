//! Select and populate the dispensers that supply the ancient archive's three recipes.
use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

use super::{GroundEntity, WorldRng};

const DISPENSER: &str = "archive_lockbox_dispencer";
const TEMPORARY: &str = "archive_lockbox_dispencer_temp";
const PRODUCTS: [&str; 3] = [
    "archive_resonator_item",
    "refined_dust",
    "turfcraftingstation",
];

pub(super) fn place_products(
    groups: &mut BTreeMap<&'static str, Vec<GroundEntity>>,
    rng: &mut WorldRng,
) -> Result<()> {
    let temporary = groups.remove(TEMPORARY);
    let Some(dispensers) = groups.get_mut(DISPENSER) else {
        return Ok(());
    };
    if dispensers.len() < PRODUCTS.len() {
        let mut candidates = temporary.context("missing temporary archive dispensers")?;
        // The game makes three picks, even if only one or two dispensers are missing.
        // Deleting numeric Lua slots leaves the remaining candidates in their original order.
        for _ in 0..PRODUCTS.len().min(candidates.len()) {
            let mut entity = candidates.remove(rng.index(candidates.len())?);
            entity.prefab = DISPENSER;
            dispensers.push(entity);
        }
    }
    for (entity, product) in dispensers.iter_mut().zip(PRODUCTS.into_iter().cycle()) {
        match entity.properties.entry("data").or_insert(Value::Null) {
            Value::Object(data) => {
                data.insert("product_orchestrina".into(), product.into());
            }
            data @ (Value::Null | Value::Bool(false)) => {
                *data = json!({"product_orchestrina": product});
            }
            _ => bail!(
                "invalid data on archive dispenser at {},{}",
                entity.x,
                entity.z
            ),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_fixed_dispensers_still_take_three_candidates_in_lua_slot_order() {
        // Stock map/archive_worldgen.lua with the dedicated server's randomseed(0) sequence.
        let entity = |prefab, x: u8| GroundEntity {
            prefab,
            x: f64::from(x),
            z: 0.0,
            properties: [("data".to_owned(), json!({"source": x}))]
                .into_iter()
                .collect(),
        };
        let mut groups = BTreeMap::from([
            (
                DISPENSER,
                vec![entity(DISPENSER, 10), entity(DISPENSER, 20)],
            ),
            (TEMPORARY, (21..=26).map(|x| entity(TEMPORARY, x)).collect()),
        ]);
        let mut rng = WorldRng::seeded(0);
        place_products(&mut groups, &mut rng).unwrap();

        assert!(!groups.contains_key(TEMPORARY));
        let result: Vec<_> = groups[DISPENSER]
            .iter()
            .map(|e| {
                assert_eq!(e.prefab, DISPENSER);
                let data = &e.properties["data"];
                (
                    e.x as u8,
                    data["source"].as_u64().unwrap(),
                    data["product_orchestrina"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            result,
            [
                (10, 10, "archive_resonator_item"),
                (20, 20, "refined_dust"),
                (21, 21, "turfcraftingstation"),
                (24, 24, "archive_resonator_item"),
                (26, 26, "refined_dust"),
            ]
        );
        assert_eq!(rng.unit(), 0.9429519860872422);
    }
}
