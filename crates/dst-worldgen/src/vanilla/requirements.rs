//! Prefabs and start locations required by the stock forest and cave.

use std::collections::BTreeMap;

use anyhow::Result;

use super::story::{GroundEntity, RoomGraph, attempts::AttemptRejected};
use super::table::LuaTable;

type Counts = LuaTable<&'static str, usize>;
type Entities = BTreeMap<&'static str, Vec<GroundEntity>>;

const FOREST_LEVEL: &[&str] = &[
    "gravestone",
    "sculpture_rook",
    "sculpture_bishop",
    "sculpture_knight",
    "terrariumchest",
    "charlie_stage_post",
    "statueharp_hedgespawner",
    "balatro_machine",
];
const CAVE_LEVEL: &[&str] = &[
    "tentacle_pillar_atrium",
    "tentacle_pillar_atrium",
    "batbosscave",
];
const MOON_BATHS: &[&str] = &[
    "moon_fissure",
    "moon_fissure",
    "moon_altar_rock_glass",
    "moon_altar_rock_seed",
    "moon_altar_rock_idol",
    "junk_pile_big",
];
const OCEAN: &[&str] = &[
    "crabking_spawner",
    "hermithouse_construction1",
    "waterplant",
    "monkeyqueen",
    "oceanwhirlbigportal",
];
const STARTS: [&str; 4] = [
    "spawnpoint_multiplayer",
    "multiplayer_portal",
    "quagmire_portal",
    "lavaarena_portal",
];

fn add(counts: &mut Counts, name: &'static str, count: usize) {
    if let Some(previous) = counts.get_mut(name) {
        *previous += count;
    } else {
        counts.insert_new(name, count);
    }
}

fn required<'a>(
    graphs: impl IntoIterator<Item = &'a RoomGraph>,
    level: &[&'static str],
    ocean: &[&'static str],
) -> Counts {
    let mut root = Counts::new();
    for graph in graphs {
        let mut child = Counts::new();
        let task_prefabs: &[&str] = match graph.task {
            "MoonIsland_Baths" => MOON_BATHS,
            "AtriumMaze" => &["atrium_gate"],
            "ArchiveMaze" => &[
                "archive_orchestrina_main",
                "archive_lockbox_dispencer",
                "archive_lockbox_dispencer",
                "archive_lockbox_dispencer",
            ],
            _ => &[],
        };
        for &name in task_prefabs {
            add(&mut child, name, 1);
        }
        for node in &graph.nodes {
            match node.template {
                "PigKingdom" | "PigCity" => add(&mut child, "pigking", 1),
                "MagicalDeciduous" => add(&mut child, "statueglommer", 1),
                "Altar" => add(&mut child, "sacred_chest", 1),
                "RuinedGuarden" => add(&mut child, "minotaur_spawner", 1),
                "CentipedeNest" => add(&mut child, "shadowthrall_centipede_spawner", 1),
                _ => {}
            }
        }
        // Graph:GetRequiredPrefabs deep-copies each child before traversal. Its Lua slot
        // order determines which missing prefab the generator reports first.
        let mut copy = Counts::new();
        for (name, count) in child.entries() {
            copy.insert_new(name, count);
        }
        for (name, count) in copy.entries() {
            add(&mut root, name, count);
        }
    }
    let mut counts = Counts::new();
    for &name in level {
        add(&mut counts, name, 1);
    }
    for (name, count) in root.entries() {
        add(&mut counts, name, count);
    }
    for &name in ocean {
        add(&mut counts, name, 1);
    }
    counts
}

/// Both stock profiles traverse the root's children in Lua order.
pub(in crate::vanilla) fn validate_forest<'a>(
    graphs: impl IntoIterator<Item = &'a RoomGraph>,
    entities: &Entities,
) -> Result<()> {
    validate(required(graphs, FOREST_LEVEL, OCEAN), entities)
}

pub(in crate::vanilla) fn validate_cave<'a>(
    graphs: impl IntoIterator<Item = &'a RoomGraph>,
    entities: &Entities,
) -> Result<()> {
    validate(required(graphs, CAVE_LEVEL, &[]), entities)
}

fn validate(required: Counts, entities: &Entities) -> Result<()> {
    let count = |name: &str| entities.get(name).map_or(0, Vec::len);
    for (name, minimum) in required.entries() {
        let actual = count(name);
        if actual < minimum {
            return Err(AttemptRejected(format!(
                "missing required prefab [{name}]! Expected {minimum}, got {actual}"
            ))
            .into());
        }
    }
    Ok(())
}

/// The original checks these groups after choosing the starting season.
pub(in crate::vanilla) fn start_location(entities: &Entities) -> Result<()> {
    if !STARTS
        .iter()
        .any(|name| entities.get(name).is_some_and(|group| !group.is_empty()))
    {
        return Err(AttemptRejected("No start location!".to_owned()).into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};

    use super::*;
    use crate::vanilla::{cave_story, surface_story, tests::hex};

    fn entity_counts(counts: impl IntoIterator<Item = (&'static str, usize)>) -> Entities {
        counts
            .into_iter()
            .map(|(prefab, count)| {
                let entity = GroundEntity {
                    prefab,
                    x: 0.0,
                    z: 0.0,
                    properties: Default::default(),
                };
                (prefab, vec![entity; count])
            })
            .collect()
    }

    #[test]
    fn checks_match_completed_and_rejected_native_surfaces() -> Result<()> {
        // SHA-256 of the space-separated `name/minimum` rows in the dedicated server log.
        for seed in [12_346, 81_731] {
            let story = surface_story(seed)?;
            let ordered = required(
                story.connect_regions()?.topology_graphs(),
                FOREST_LEVEL,
                OCEAN,
            )
            .entries()
            .map(|(name, minimum)| format!("{name}/{minimum}"))
            .collect::<Vec<_>>()
            .join(" ");
            assert_eq!(
                hex(&Sha256::digest(ordered.as_bytes())),
                "3fbc5d1613b68924afbc65f13430c019b23fda6f92b5bfe384a2e8348ce8e45c",
                "{seed}: {ordered}"
            );
        }

        // The first native attempt for 947801 reported these groups, then rejected monkeyqueen.
        let groups = entity_counts([
            ("moon_altar_rock_glass", 1),
            ("sculpture_bishop", 1),
            ("pigking", 1),
            ("moon_fissure", 54),
        ]);
        let story = surface_story(947_801)?;
        let error =
            validate_forest(story.connect_regions()?.topology_graphs(), &groups).unwrap_err();
        assert_eq!(
            error.downcast::<AttemptRejected>()?.0,
            "missing required prefab [monkeyqueen]! Expected 1, got 0"
        );
        Ok(())
    }

    #[test]
    fn cave_requirements_follow_the_native_graph_and_first_missing_prefab() -> Result<()> {
        // All eight native log rows from 318735, in the order they were checked.
        let completed = [
            ("atrium_gate", 1),
            ("archive_orchestrina_main", 1),
            ("sacred_chest", 1),
            ("tentacle_pillar_atrium", 2),
            ("archive_lockbox_dispencer", 3),
            ("minotaur_spawner", 1),
            ("shadowthrall_centipede_spawner", 1),
            ("batbosscave", 1),
        ];
        let story = cave_story(318_735)?;
        let requirements = required(story.topology_graphs(), CAVE_LEVEL, &[]);
        assert_eq!(requirements.entries().collect::<Vec<_>>(), completed);
        validate_cave(story.topology_graphs(), &entity_counts(completed))?;

        // The first attempt for 12346 checked the minotaur before failing on the dispensers.
        let mut rejected = completed[..6].to_vec();
        rejected.swap(4, 5);
        let story = cave_story(12_346)?;
        let requirements = required(story.topology_graphs(), CAVE_LEVEL, &[]);
        assert_eq!(
            requirements
                .entries()
                .take(rejected.len())
                .collect::<Vec<_>>(),
            rejected
        );
        rejected.pop();
        let err = validate_cave(story.topology_graphs(), &entity_counts(rejected)).unwrap_err();
        assert_eq!(
            err.downcast::<AttemptRejected>()?.0,
            "missing required prefab [archive_lockbox_dispencer]! Expected 3, got 0"
        );
        Ok(())
    }
}
