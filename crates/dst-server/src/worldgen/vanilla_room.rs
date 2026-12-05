use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use dst_worldgen::{MapFields, MapView};
use serde::Serialize;

use super::{
    GenerationOutput, VanillaOptions, VanillaRoom, VanillaShard,
    delivery::{InitialShard, WorldSource, publish},
    vanilla,
};

#[derive(Serialize)]
pub struct VanillaShardMap {
    pub attempt: u8,
    pub map: MapView,
}

pub type VanillaGeneration = BTreeMap<String, VanillaShardMap>;

/// Generate one surface from a seed, optionally using a source room's gameplay.
pub fn generate_surface(
    seed: u32,
    source: Option<&VanillaRoom>,
    fields: &MapFields,
    session: Option<&str>,
    output: GenerationOutput<'_>,
) -> Result<VanillaShardMap> {
    let shard = source.map(VanillaRoom::single_surface).transpose()?;
    output.preflight(source)?;
    let (map, initial) = generate_shard(shard, seed, session, fields, output)?;
    if initial.is_some() {
        publish(source, initial.as_slice(), output)?;
    }
    Ok(map)
}

/// Generate each shard of the configured vanilla room, preserving its directory name and independent seed.
pub fn generate_vanilla<'a>(
    source: &'a VanillaRoom,
    seeds: &BTreeMap<String, u32>,
    fields: &MapFields,
    output: GenerationOutput<'_>,
) -> Result<VanillaGeneration> {
    let shards = source.shards();
    for name in seeds.keys() {
        ensure!(
            shards.iter().any(|s| &s.name == name),
            "unknown seed shard {name:?}"
        );
    }
    output.preflight(Some(source))?;
    let generate = |shard: &'a VanillaShard| {
        let seed = seeds
            .get(&shard.name)
            .copied()
            .unwrap_or_else(|| fastrand::u32(..));
        generate_shard(Some(shard), seed, None, fields, output)
            .with_context(|| format!("generate shard {:?} with seed {seed}", shard.name))
    };
    let generated = match shards {
        [first, second] if rayon::current_num_threads() > 1 => {
            let (first, second) = rayon::join(|| generate(first), || generate(second));
            vec![first?, second?]
        }
        _ => shards.iter().map(generate).collect::<Result<_>>()?,
    };
    let mut snapshots = Vec::new();
    let mut result = BTreeMap::new();
    for (shard, (map, initial)) in shards.iter().zip(generated) {
        snapshots.extend(initial);
        result.insert(shard.name.clone(), map);
    }
    if output.keeps_world() {
        publish(Some(source), &snapshots, output)?;
    }
    Ok(result)
}

fn generate_shard<'a>(
    shard: Option<&'a VanillaShard>,
    seed: u32,
    session: Option<&str>,
    fields: &MapFields,
    output: GenerationOutput<'_>,
) -> Result<(VanillaShardMap, Option<InitialShard<'a>>)> {
    output.check()?;
    let game_session = session.map_or_else(|| format!("{:016X}", fastrand::u64(..)), str::to_owned);
    let check = |_: vanilla::GenerationCheckpoint<'_>| output.check();
    let (attempt, world) = match shard.map(|s| &s.options) {
        Some(VanillaOptions::Surface(options)) => {
            vanilla::surface_world_checked(seed, &game_session, options, check)
        }
        Some(VanillaOptions::Cave(options)) => {
            vanilla::cave_world_checked(seed, &game_session, options, check)
        }
        None => vanilla::surface_world_checked(seed, &game_session, &Default::default(), check),
    }?;
    output.check()?;
    let initial = if output.keeps_world() {
        let initial = InitialShard::new(shard, &game_session, WorldSource::Generated(&world))?;
        output.check()?;
        Some(initial)
    } else {
        None
    };
    let mut map = world.into_map(fields)?;
    if let Some(saved) = &initial {
        map.origin.shard = Some(saved.selected.shard.clone());
        map.origin.snapshot_id = Some(saved.selected.snapshot);
    } else {
        map.origin.shard = shard.map(|s| s.name.clone());
        if session.is_none() {
            map.origin.session = None;
        }
    }
    Ok((VanillaShardMap { attempt, map }, initial))
}

#[cfg(test)]
#[test]
fn in_memory_surface_only_exposes_an_explicit_session() -> Result<()> {
    for session in [None, Some("0123456789ABCDEF")] {
        let result = generate_surface(
            12346,
            None,
            &MapFields::default(),
            session,
            Default::default(),
        )?;
        let origin = result.map.origin;
        assert_eq!(origin.session.as_deref(), session);
        assert!(origin.shard.is_none() && origin.snapshot_id.is_none());
    }
    Ok(())
}
