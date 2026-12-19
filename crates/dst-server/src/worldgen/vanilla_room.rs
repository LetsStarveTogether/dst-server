use std::{
    cell::Cell,
    collections::BTreeMap,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use dst_worldgen::MapFields;

use super::{
    GenerationOutput, NativeAttempts, VanillaOptions, VanillaRoom, VanillaShard, attempts,
    delivery::{InitialShard, publish},
    vanilla,
};
use crate::maps::{GeneratedShard, Generation, Placement, SearchOptions, seeds::contains_layouts};
use tokio_util::sync::CancellationToken;
use vanilla::GenerationCheckpoint;

// Layout selection can fail before the native retry loop even starts.
pub(crate) fn check_regeneration(
    directory: &Path,
    seeds: &BTreeMap<String, u32>,
) -> crate::Result<()> {
    let Ok(room) = super::read_vanilla_room(directory) else {
        return Ok(());
    };
    for shard in room.shards() {
        if let Some(&seed) = seeds.get(&shard.name) {
            shard
                .generate(seed, "0000000000000000", |_| Ok(()))
                .map_err(|error| {
                    crate::Error::invalid("seeds", format!("{} seed {seed}: {error:#}", shard.name))
                })?;
        }
    }
    Ok(())
}

impl VanillaShard {
    fn generate(
        &self,
        seed: u32,
        session: &str,
        visit: impl Fn(GenerationCheckpoint<'_>) -> Result<()>,
    ) -> Result<(u8, vanilla::VanillaWorld)> {
        match &self.options {
            VanillaOptions::Surface(options) => {
                vanilla::surface_world_checked(seed, session, options, visit)
            }
            VanillaOptions::Cave(options) => {
                vanilla::cave_world_checked(seed, session, options, visit)
            }
        }
    }
}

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
        generate_shard(
            shard,
            seeds.get(&shard.name).copied(),
            session,
            fields,
            output,
            |_| Ok(()),
        )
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
            Ok((generated, initial)) => {
                let counts = generated.attempts;
                snapshots.extend(initial);
                result.insert(shard.name.clone(), generated);
                counts.map(|counts| attempts::Observed {
                    counts,
                    exhaustion: None,
                })
            }
            Err(error) => {
                let record = exhaustion(shard, &error);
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

fn exhaustion(shard: &VanillaShard, error: &anyhow::Error) -> Option<attempts::Observed> {
    error
        .downcast_ref::<vanilla::GenerationExhausted>()
        .map(|e| {
            let setting = |key: &str| shard.level["overrides"][key].as_str().map(String::from);
            attempts::Observed {
                counts: NativeAttempts::rust(e.attempts, true),
                exhaustion: Some(attempts::GenerationRejection {
                    build_version: Some(vanilla::GAME_BUILD.to_string()),
                    seed: Some(e.seed),
                    id: shard.level["id"].as_str().map(String::from),
                    world_size: setting("world_size"),
                    roads: setting("roads"),
                    task_set: setting("task_set"),
                    season_start: setting("season_start"),
                    prefabswaps_start: setting("prefabswaps_start"),
                    reason: Some(error.root_cause().to_string()),
                }),
            }
        })
}

#[derive(Debug, thiserror::Error)]
#[error("search conditions did not match")]
struct NoMatch;

pub(crate) fn search_shard(
    room: &VanillaRoom,
    seed: u32,
    options: &SearchOptions,
    cancel: &CancellationToken,
) -> Result<Option<GeneratedShard>> {
    let [shard] = room.shards() else {
        anyhow::bail!("expected one shard for map search");
    };
    let output = GenerationOutput {
        cancel: Some(cancel),
        ..Default::default()
    };
    let visit = |point: GenerationCheckpoint<'_>| {
        let matches = match point {
            GenerationCheckpoint::Tasks(tasks) => options.seed_filter.matches_tasks(tasks)?,
            GenerationCheckpoint::Level(level) => options.seed_filter.matches_layouts(level)?,
            GenerationCheckpoint::GroundLayouts(layouts) => {
                contains_layouts(&options.placed_layouts, |name| {
                    layouts
                        .iter()
                        .filter(|entry| entry.layout == name && entry.site.is_some())
                        .count()
                })
            }
            GenerationCheckpoint::Progress => true,
        };
        anyhow::ensure!(matches, NoMatch);
        Ok(())
    };
    match generate_shard(shard, Some(seed), None, &options.fields, output, visit) {
        Ok((generated, _)) => Ok(Some(generated)),
        Err(error) if error.is::<NoMatch>() => Ok(None),
        Err(error) => match exhaustion(shard, &error) {
            Some(record) => Err(attempts::failure(
                error,
                &[(shard.name.clone(), Some(record))].into(),
            )),
            None => Err(error),
        },
    }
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
    requested_seed: Option<u32>,
    session: Option<&str>,
    fields: &MapFields,
    output: GenerationOutput<'_>,
    visit: impl Fn(GenerationCheckpoint<'_>) -> Result<()>,
) -> Result<(GeneratedShard, Option<InitialShard<'a>>)> {
    output.check()?;
    let seed = match requested_seed {
        Some(seed) => seed,
        None => clock_seed(SystemTime::now())?,
    };
    let game_session = session.map_or_else(|| format!("{:016X}", fastrand::u64(..)), str::to_owned);
    let swaps = Cell::new(None);
    let placements = Cell::new(None);
    let check = |point: GenerationCheckpoint<'_>| {
        output.check()?;
        visit(point)?;
        match point {
            GenerationCheckpoint::Level(level) => swaps.set(Some(level.prefab_swaps.clone())),
            GenerationCheckpoint::GroundLayouts(layouts) => {
                let placed = layouts.iter().filter_map(|entry| {
                    let site = entry.site?;
                    Some(Placement {
                        tile: site.tile,
                        position: site.position,
                        name: entry.layout.into(),
                        room: entry.room.clone(),
                    })
                });
                placements.set(Some(placed.collect()));
            }
            _ => {}
        }
        Ok(())
    };
    let (attempt, world) = shard
        .generate(seed, &game_session, check)
        .with_context(|| format!("generate shard {:?} with seed {seed}", shard.name))?;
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
        map.origin.snapshot_id = Some(saved.selected.snapshot_id);
    } else if session.is_none() {
        map.origin.session = None;
    }
    let generated = GeneratedShard {
        map: map.into(),
        requested_seed,
        attempts: Some(NativeAttempts::rust(attempt, false)),
        playable_snapshot: initial
            .as_ref()
            .filter(|_| output.playable.is_some())
            .map(|saved| saved.selected.clone()),
        placements: placements.into_inner(),
        swaps: swaps.into_inner(),
    };
    Ok((generated, initial))
}
