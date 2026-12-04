use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use dst_worldgen::{GeneratedWorld, MapFields, MapView};
use serde::Serialize;

use super::{
    GenerationOutput, VanillaOptions, VanillaRoom, VanillaShard, VanillaSurface,
    delivery::{InitialShard, WorldSource, publish_room, publish_surface},
    vanilla,
};

#[derive(Serialize)]
pub struct VanillaShardMap {
    pub attempt: u8,
    pub map: MapView,
}

pub type VanillaGeneration = BTreeMap<String, VanillaShardMap>;

fn new_session() -> String {
    format!("{:016X}", fastrand::u64(..))
}

fn project<'a>(
    result: vanilla::VanillaWorld<vanilla::VanillaWorldData>,
    shard: Option<&str>,
    session: Option<&str>,
    fields: &MapFields,
    output: GenerationOutput<'_>,
    snapshot: impl FnOnce(&GeneratedWorld<'_>) -> Result<InitialShard<'a>>,
) -> Result<(VanillaShardMap, Option<InitialShard<'a>>)> {
    output.check()?;
    let (mut map, initial) = if output.keeps_world() {
        let records = result.world.into_records();
        let initial = snapshot(&records)?;
        output.check()?;
        (records.into_map(fields)?, Some(initial))
    } else {
        let mut map = result.world.into_map(fields)?;
        map.origin.session = session.map(str::to_owned);
        (map, None)
    };
    map.origin.shard = shard.map(str::to_owned);
    Ok((
        VanillaShardMap {
            attempt: result.attempt,
            map,
        },
        initial,
    ))
}

/// Generate one surface from a seed, optionally using a source room's gameplay.
pub fn generate_surface(
    seed: u32,
    source: Option<&VanillaSurface>,
    fields: &MapFields,
    session: Option<&str>,
    output: GenerationOutput<'_>,
) -> Result<VanillaShardMap> {
    output.preflight()?;
    ensure!(
        output.playable.is_none() || source.is_some(),
        "provide a source configuration to publish a playable room"
    );
    let game_session = session.map_or_else(new_session, str::to_owned);
    let default;
    let options = match source {
        Some(config) => &config.options,
        None => {
            default = vanilla::SurfaceOptions::default();
            &default
        }
    };
    let world = vanilla::surface_world_checked(seed, &game_session, options, |_| output.check())?;
    let name = source.map(|config| config.shard.as_str());
    let (mut result, initial) = project(world, name, session, fields, output, |records| {
        InitialShard::new(
            name.unwrap_or("Master"),
            &game_session,
            WorldSource::Generated(records),
            source.map(|config| &config.level),
            "forest",
        )
    })?;
    if let Some(initial) = initial {
        let saved = publish_surface(source, initial, output)?;
        result.map.origin.shard = Some(saved.shard);
        result.map.origin.snapshot_id = Some(saved.snapshot);
    }
    Ok(result)
}

/// Generate each shard of the configured vanilla room, preserving its directory name and independent seed.
pub fn generate_vanilla(
    source: &VanillaRoom,
    seeds: &BTreeMap<String, u32>,
    fields: &MapFields,
    output: GenerationOutput<'_>,
) -> Result<VanillaGeneration> {
    for name in seeds.keys() {
        ensure!(
            source.shards.iter().any(|s| &s.name == name),
            "unknown seed shard {name:?}"
        );
    }
    output.preflight()?;
    let generate = |shard| generate_shard(shard, seeds, fields, output);
    let generated = match source.shards.as_slice() {
        [first, second] if rayon::current_num_threads() > 1 => {
            let (first, second) = rayon::join(|| generate(first), || generate(second));
            vec![first?, second?]
        }
        shards => shards.iter().map(generate).collect::<Result<_>>()?,
    };
    let mut snapshots = Vec::new();
    let mut result = BTreeMap::new();
    for (shard, (map, initial)) in source.shards.iter().zip(generated) {
        snapshots.extend(initial);
        result.insert(shard.name.clone(), map);
    }
    if output.keeps_world() {
        for (name, saved) in publish_room(source, snapshots, output)? {
            result
                .get_mut(&name)
                .expect("published a generated shard")
                .map
                .origin
                .snapshot_id = Some(saved.snapshot);
        }
    }
    Ok(result)
}

fn generate_shard<'a>(
    shard: &'a VanillaShard,
    seeds: &BTreeMap<String, u32>,
    fields: &MapFields,
    output: GenerationOutput<'_>,
) -> Result<(VanillaShardMap, Option<InitialShard<'a>>)> {
    output.check()?;
    let session = new_session();
    let seed = seeds
        .get(&shard.name)
        .copied()
        .unwrap_or_else(|| fastrand::u32(..));
    let world = match &shard.options {
        VanillaOptions::Surface(options) => {
            vanilla::surface_world_checked(seed, &session, options, |_| output.check())
        }
        VanillaOptions::Cave(options) => {
            vanilla::cave_world_checked(seed, &session, options, |_| output.check())
        }
    }
    .with_context(|| format!("generate shard {:?} with seed {seed}", shard.name))?;
    project(world, Some(&shard.name), None, fields, output, |records| {
        let prefab = shard.level["location"]
            .as_str()
            .context("missing generated level location")?;
        InitialShard::new(
            &shard.name,
            &session,
            WorldSource::Generated(records),
            Some(&shard.level),
            prefab,
        )
    })
}
