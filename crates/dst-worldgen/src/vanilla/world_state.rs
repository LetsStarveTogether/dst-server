//! Opening records from the stock 763928 generator, before the first gameplay tick.
use std::collections::BTreeMap;

use anyhow::{Result, bail, ensure};
use serde_json::{Value, json};

use super::{GAME_BUILD, GroundEntity};

/// Build `world_network` after map encoding, just before the spawnpoint check.
/// A list of seasons consumes one draw from the generation attempt at this point.
pub fn initial_world_network(
    season_start: Option<&str>,
    next_unit: impl FnOnce() -> f64,
) -> Result<Value> {
    let start = match season_start {
        None | Some("default") => "autumn",
        Some(list) if list.contains('|') => {
            let choices: Vec<_> = list.split('|').filter(|s| !s.is_empty()).collect();
            ensure!(!choices.is_empty(), "empty list of starting seasons");
            let unit = next_unit();
            ensure!((0.0..=1.0).contains(&unit), "season draw outside [0, 1]");
            // GetRandomItem retains the last visited choice at the upper endpoint.
            choices[((unit * choices.len() as f64) as usize).min(choices.len() - 1)]
        }
        Some(season) => season,
    };
    let (total, remaining) = match start {
        "autumn" | "winter" | "spring" => (40, 20),
        "summer" => (15, 15),
        _ => bail!("unknown starting season {start:?}"),
    };
    let mut data = json!({
        "seasons": {
            "season": start,
            "totaldaysinseason": total,
            "remainingdaysinseason": remaining,
            "elapseddaysinseason": 0
        }
    });
    if start == "winter" {
        data["weather"] = json!({"snowlevel": 1});
    }
    Ok(json!({"persistdata": data}))
}

/// Build a vanilla level's generation metadata. The host supplies the optional
/// session identifier after the attempt succeeds.
pub fn generation_metadata(
    seed: u32,
    level_id: &str,
    session_identifier: Option<&str>,
) -> Result<Value> {
    // worldgen_main.lua includes the upstream build stamps in the native save itself.
    let mut meta = json!({
        "build_version": GAME_BUILD.to_string(),
        "build_date": "601",
        "build_time": "19:22:18",
        "seed": seed,
        "level_id": level_id,
        "saveversion": 5.27,
        "generated_on_saveversion": 5.27
    });
    if let Some(id) = session_identifier {
        ensure!(
            id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid native session identifier"
        );
        meta["session_identifier"] = id.into();
    }
    Ok(meta)
}

/// Inject the missing pocket dimension containers after GenerateNew accepts the world.
pub fn add_world_entities(entities: &mut BTreeMap<&'static str, Vec<GroundEntity>>) {
    for prefab in ["shadow_container", "rabbitkinghorn_container"] {
        let group = entities.entry(prefab).or_default();
        if group.is_empty() {
            group.push(GroundEntity {
                prefab,
                x: 0.0,
                z: 0.0,
                properties: Default::default(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reproduces_the_initial_native_records_and_consumes_the_season_draw() -> Result<()> {
        let sample: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/opening-state-763928.json"
        ))?;
        assert_eq!(
            initial_world_network(None, || panic!("default season drew from the world RNG"))?,
            sample["fixed"]["default"]
        );
        for (setting, network) in sample["fixed"].as_object().unwrap() {
            let actual = initial_world_network(Some(setting), || {
                panic!("fixed season drew from the world RNG")
            })?;
            assert_eq!(&actual, network);
        }
        for random in sample["random"].as_array().unwrap() {
            let mut words = random["before_words"].as_array().unwrap().iter();
            let network = initial_world_network(random["season_start"].as_str(), || {
                words.next().unwrap().as_f64().unwrap() / f64::from(u32::MAX)
            })?;
            assert_eq!(
                network["persistdata"]["seasons"]["season"],
                random["observed_season"]
            );
            let next_word = random
                .get("after_word")
                .unwrap_or(&random["before_words"][1]);
            assert_eq!(words.next(), Some(next_word));
        }
        let meta = &sample["meta"];
        let seed = meta["seed"].as_u64().unwrap() as u32;
        assert_eq!(
            generation_metadata(
                seed,
                "SURVIVAL_TOGETHER",
                meta["session_identifier"].as_str()
            )?,
            *meta
        );
        assert!(
            generation_metadata(seed, "SURVIVAL_TOGETHER", None)?
                .get("session_identifier")
                .is_none()
        );

        let mut groups = BTreeMap::new();
        add_world_entities(&mut groups);
        let expected = sample["world_entities"].as_object().unwrap();
        assert_eq!(groups.len(), expected.len());
        for (&name, group) in &groups {
            let [entity] = group.as_slice() else {
                bail!("expected one {name}")
            };
            let record = &expected[name][0];
            assert_eq!(entity.prefab, name);
            assert!(entity.properties.is_empty());
            assert_eq!(Some(entity.x), record["x"].as_f64());
            assert_eq!(Some(entity.z), record["z"].as_f64());
        }
        groups.get_mut("shadow_container").unwrap()[0].x = 12.0;
        add_world_entities(&mut groups);
        assert_eq!(groups["shadow_container"].len(), 1);
        assert_eq!(groups["shadow_container"][0].x, 12.0);
        Ok(())
    }
}
