//! Opening records from the stock generator, before the first gameplay tick.
use std::collections::BTreeMap;

use anyhow::{Result, bail, ensure};
use serde::Serialize;

use super::{GAME_BUILD, GroundEntity};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Season {
    Autumn,
    Winter,
    Spring,
    Summer,
}

#[derive(Debug, Clone, Serialize)]
pub struct InitialWorldNetwork {
    pub persistdata: InitialWorldState,
}

#[derive(Debug, Clone, Serialize)]
pub struct InitialWorldState {
    pub seasons: InitialSeasons,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weather: Option<InitialWeather>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InitialSeasons {
    pub elapseddaysinseason: u8,
    pub remainingdaysinseason: u8,
    pub season: Season,
    pub totaldaysinseason: u8,
}

#[derive(Debug, Clone, Serialize)]
pub struct InitialWeather {
    pub snowlevel: u8,
}

/// Build `world_network` after map encoding, just before the spawnpoint check.
/// A list of seasons consumes one draw from the generation attempt at this point.
pub fn initial_world_network(
    season_start: Option<&str>,
    next_unit: impl FnOnce() -> f64,
) -> Result<InitialWorldNetwork> {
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
    let season = match start {
        "autumn" => Season::Autumn,
        "winter" => Season::Winter,
        "spring" => Season::Spring,
        "summer" => Season::Summer,
        _ => bail!("unknown starting season {start:?}"),
    };
    let (total, remaining) = if season == Season::Summer {
        (15, 15)
    } else {
        (40, 20)
    };
    Ok(InitialWorldNetwork {
        persistdata: InitialWorldState {
            seasons: InitialSeasons {
                elapseddaysinseason: 0,
                remainingdaysinseason: remaining,
                season,
                totaldaysinseason: total,
            },
            weather: (season == Season::Winter).then_some(InitialWeather { snowlevel: 1 }),
        },
    })
}

#[derive(Debug, Clone, Serialize)]
pub struct GenerationMetadata {
    pub build_date: &'static str,
    pub build_time: &'static str,
    pub build_version: String,
    pub generated_on_saveversion: f64,
    pub level_id: String,
    pub saveversion: f64,
    pub seed: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_identifier: Option<String>,
}

/// Build a vanilla level's generation metadata. The host supplies the optional
/// session identifier after the attempt succeeds.
pub fn generation_metadata(
    seed: u32,
    level_id: &str,
    session_identifier: Option<&str>,
) -> Result<GenerationMetadata> {
    if let Some(id) = session_identifier {
        ensure!(
            id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()),
            "invalid native session identifier"
        );
    }
    // worldgen_main.lua includes the upstream build stamps in the native save itself.
    Ok(GenerationMetadata {
        build_date: "674",
        build_time: "23:01:47",
        build_version: GAME_BUILD.to_string(),
        generated_on_saveversion: 5.27,
        level_id: level_id.into(),
        saveversion: 5.27,
        seed,
        session_identifier: session_identifier.map(str::to_owned),
    })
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
    use serde_json::{Value, to_value};

    use super::*;

    #[test]
    fn reproduces_the_initial_native_records_and_consumes_the_season_draw() -> Result<()> {
        let sample: Value =
            serde_json::from_str(include_str!("../../tests/fixtures/opening-state.json"))?;
        let default =
            initial_world_network(None, || panic!("default season drew from the world RNG"))?;
        assert_eq!(to_value(default)?, sample["fixed"]["default"]);
        for (setting, network) in sample["fixed"].as_object().unwrap() {
            let actual = initial_world_network(Some(setting), || {
                panic!("fixed season drew from the world RNG")
            })?;
            assert_eq!(to_value(actual)?, *network);
        }
        for random in sample["random"].as_array().unwrap() {
            let mut words = random["before_words"].as_array().unwrap().iter();
            let network = initial_world_network(random["season_start"].as_str(), || {
                words.next().unwrap().as_f64().unwrap() / f64::from(u32::MAX)
            })?;
            assert_eq!(
                to_value(network.persistdata.seasons.season)?,
                random["observed_season"]
            );
            let next_word = random
                .get("after_word")
                .unwrap_or(&random["before_words"][1]);
            assert_eq!(words.next(), Some(next_word));
        }
        let meta = &sample["meta"];
        let seed = meta["seed"].as_u64().unwrap() as u32;
        let level = "SURVIVAL_TOGETHER";
        let generated = generation_metadata(seed, level, meta["session_identifier"].as_str())?;
        assert_eq!(to_value(generated)?, *meta);
        let anonymous = generation_metadata(seed, level, None)?;
        assert!(to_value(anonymous)?.get("session_identifier").is_none());
        assert!(generation_metadata(seed, level, Some("0123456789ABCDEG")).is_err());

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
