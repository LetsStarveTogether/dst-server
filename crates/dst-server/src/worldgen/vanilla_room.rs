use std::{
    collections::BTreeMap,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use dst_worldgen::{MapFields, MapView};
use serde_json::json;

use super::{
    GenerationOutput, NativeAttempts, VanillaOptions, VanillaRoom, VanillaShard, attempts,
    delivery::{InitialShard, publish},
    vanilla,
};
use crate::maps::{GeneratedShard, Generation};

// worldgen_main.lua reverses os.time() and takes the first six decimal digits.
fn clock_seed(now: SystemTime) -> Result<u32> {
    let seconds = now.duration_since(UNIX_EPOCH)?.as_secs();
    Ok(seconds
        .to_string()
        .chars()
        .rev()
        .take(6)
        .collect::<String>()
        .parse()?)
}

pub(super) fn generate_room<'a>(
    source: &'a VanillaRoom,
    seeds: &BTreeMap<String, u32>,
    fields: &MapFields,
    output: GenerationOutput<'_>,
    session: Option<&str>,
) -> Result<Generation> {
    let shards = source.shards();
    output.preflight(source)?;
    let generate = |shard: &'a VanillaShard| {
        let seed = match seeds.get(&shard.name) {
            Some(&seed) => seed,
            None => clock_seed(SystemTime::now())?,
        };
        generate_shard(shard, seed, session, fields, output)
            .with_context(|| format!("generate shard {:?} with seed {seed}", shard.name))
    };
    let generated = match shards {
        [first, second] if rayon::current_num_threads() > 1 => {
            let (first, second) = rayon::join(|| generate(first), || generate(second));
            vec![first, second]
        }
        _ => shards.iter().map(generate).collect(),
    };
    let mut snapshots = Vec::new();
    let mut result = BTreeMap::new();
    let mut observed = BTreeMap::new();
    let mut failure = None;
    for (shard, generated) in shards.iter().zip(generated) {
        let record = match generated {
            Ok((attempt, map, initial)) => {
                let counts = NativeAttempts::rust(attempt, false);
                let playable_snapshot = initial
                    .as_ref()
                    .filter(|_| output.playable.is_some())
                    .map(|saved| saved.selected.clone());
                snapshots.extend(initial);
                result.insert(
                    shard.name.clone(),
                    GeneratedShard {
                        map: map.into(),
                        requested_seed: seeds.get(&shard.name).copied(),
                        attempts: Some(counts),
                        playable_snapshot,
                    },
                );
                Some(attempts::Observed {
                    counts,
                    exhaustion: None,
                })
            }
            Err(error) => {
                let record = error
                    .downcast_ref::<vanilla::GenerationExhausted>()
                    .map(|e| {
                        let settings = &shard.level["overrides"];
                        attempts::Observed {
                            counts: NativeAttempts::rust(e.attempts, true),
                            exhaustion: Some(json!({
                                "build_version": vanilla::GAME_BUILD.to_string(),
                                "seed": e.seed,
                                "id": shard.level["id"],
                                "world_size": settings["world_size"],
                                "roads": settings["roads"],
                                "task_set": settings["task_set"],
                                "season_start": settings["season_start"],
                                "prefabswaps_start": settings["prefabswaps_start"],
                                "reason": error.root_cause().to_string(),
                            })),
                        }
                    });
                failure.get_or_insert(error);
                record
            }
        };
        observed.insert(shard.name.clone(), record);
    }
    if let Some(error) = failure {
        return Err(attempts::failure(error, &observed));
    }
    if output.keeps_world() {
        publish(source, &snapshots, output)?;
    }
    Ok(Generation { shards: result })
}

#[cfg(test)]
#[test]
fn game_clock_seed_preserves_reversed_leading_zeroes() -> Result<()> {
    use std::time::Duration;
    for (seconds, seed) in [(1_700_123_450, 54_321), (1_700_000_000, 0), (123, 321)] {
        assert_eq!(clock_seed(UNIX_EPOCH + Duration::from_secs(seconds))?, seed);
    }
    Ok(())
}

fn generate_shard<'a>(
    shard: &'a VanillaShard,
    seed: u32,
    session: Option<&str>,
    fields: &MapFields,
    output: GenerationOutput<'_>,
) -> Result<(u8, MapView, Option<InitialShard<'a>>)> {
    output.check()?;
    let game_session = session.map_or_else(|| format!("{:016X}", fastrand::u64(..)), str::to_owned);
    let check = |_: vanilla::GenerationCheckpoint<'_>| output.check();
    let (attempt, world) = match &shard.options {
        VanillaOptions::Surface(options) => {
            vanilla::surface_world_checked(seed, &game_session, options, check)
        }
        VanillaOptions::Cave(options) => {
            vanilla::cave_world_checked(seed, &game_session, options, check)
        }
    }?;
    output.check()?;
    let initial = if output.keeps_world() {
        let initial = InitialShard::new(shard, &game_session, &world)?;
        output.check()?;
        Some(initial)
    } else {
        None
    };
    let mut map = world.into_map(fields)?;
    map.origin.shard = Some(shard.name.clone());
    if let Some(saved) = &initial {
        map.origin.snapshot_id = Some(saved.selected.snapshot);
    } else if session.is_none() {
        map.origin.session = None;
    }
    Ok((attempt, map, initial))
}
