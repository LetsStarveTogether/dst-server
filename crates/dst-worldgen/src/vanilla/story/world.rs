//! Complete survival worlds through the native save records.
use std::{collections::BTreeMap, mem, sync::LazyLock};

use anyhow::{Context, Result, ensure};
use serde_json::Value;

use super::{
    GroundEntity, PopulatedRoom, SurfaceRoads, SurfaceTerrain, WorldRng,
    attempts::{GenerationCheckpoint, check_progress, run_attempts},
    cave,
    populate::with_attempt_population,
    story_from_level,
    terrain::Terrain,
};
use crate::decode::world::{
    MAX_RECORD_VALUES, estimate_fields_bytes, quoted, write_json_value, write_number, write_record,
    write_record_prefix, write_record_suffix,
};
use crate::vanilla::{
    CaveOptions, StartingVariety, SurfaceOptions, TaskSet, archive, bunches, geometry,
    map::TILE_NAMES, ocean, postpopulate, requirements, world_state,
};
use crate::{GeneratedWorld, MAX_SAVE_BYTES, MapFields, MapView, WorldKey, WorldValue};

type Entities = BTreeMap<&'static str, Vec<GroundEntity>>;
type Field = WorldValue<'static>;

/// A complete game world and the forest_map.Generate attempt that produced it.
pub struct VanillaWorld<T = GeneratedWorld<'static>> {
    pub attempt: u8,
    pub world: T,
}

/// Complete native generation, with entity groups still in their gameplay representation.
pub struct VanillaWorldData {
    fields: BTreeMap<String, Field>,
    entities: Entities,
}

impl VanillaWorldData {
    /// Inspect the generated top-level fields without materializing entity record tables.
    pub fn fields(&self) -> &BTreeMap<String, Field> {
        &self.fields
    }

    /// Whether the generated world contains at least one entity group.
    pub fn has_entities(&self) -> bool {
        !self.entities.is_empty()
    }

    /// Serialize directly to Klei's native world save bytes without building intermediate
    /// `BTreeMap` record tables for every entity.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        GeneratedWorld::validate_fields(&self.fields)?;
        let entity_count: usize = self.entities.values().map(Vec::len).sum();
        let mut out = String::with_capacity(
            (estimate_fields_bytes(&self.fields) + entity_count * 48).min(MAX_SAVE_BYTES),
        );
        out.push_str("local savedata = {}\nlocal tablefunctions = {}\n");
        for (name, value) in &self.fields {
            write_record(&mut out, name, value, false)?;
        }
        out.push_str("savedata[\"ents\"] = {}\n");
        for (&name, entities) in &self.entities {
            ensure!(!name.is_empty(), "expected named prefab tables");
            write_record_prefix(&mut out, name)?;
            let mut budget = MAX_RECORD_VALUES;
            budget = budget
                .checked_sub(1)
                .context("native record exceeds the value limit")?;
            out.push('{');
            for (i, entity) in entities.iter().enumerate() {
                if i != 0 {
                    out.push(',');
                }
                write_ground_entity(&mut out, entity, &mut budget)?;
            }
            out.push('}');
            ensure!(
                out.len() <= MAX_SAVE_BYTES,
                "native world exceeds the byte limit"
            );
            write_record_suffix(&mut out, name, true)?;
        }
        out.push_str("return savedata\n\0");
        ensure!(
            out.len() <= MAX_SAVE_BYTES,
            "native world exceeds the byte limit"
        );
        Ok(out.into_bytes())
    }

    /// Prepare all records for saving or comparing a complete world.
    pub fn into_records(self) -> GeneratedWorld<'static> {
        GeneratedWorld {
            fields: self.fields,
            entities: self
                .entities
                .into_iter()
                .map(|(prefab, entities)| (prefab.to_owned(), entity_table(entities)))
                .collect(),
        }
    }

    /// Move the requested layers into the SDK map view.
    pub fn into_map(mut self, fields: &MapFields) -> Result<MapView> {
        GeneratedWorld::project_fields(self.fields, fields, |name| {
            self.entities.remove(name).map(entity_table)
        })
    }
}

impl VanillaWorld<VanillaWorldData> {
    fn into_records(self) -> VanillaWorld {
        VanillaWorld {
            attempt: self.attempt,
            world: self.world.into_records(),
        }
    }
}

fn entity_table(entities: Vec<GroundEntity>) -> Field {
    Field::array(entities.into_iter().map(saved_entity))
}

/// Generate one complete stock SURVIVAL_TOGETHER forest on build 763928.
/// Supply the host's 16-digit hexadecimal session identity independently of the map seed.
pub fn surface_world(seed: u32, session_identifier: &str) -> Result<VanillaWorld> {
    surface_world_with_options(seed, session_identifier, &SurfaceOptions::default())
}

/// Generate the native forest records with the effective options from the room.
pub fn surface_world_with_options(
    seed: u32,
    session_identifier: &str,
    options: &SurfaceOptions,
) -> Result<VanillaWorld> {
    surface_world_checked(seed, session_identifier, options, |_| Ok(()))
        .map(VanillaWorld::into_records)
}

/// Visit the selected level and check for an early stop between generation phases.
pub fn surface_world_checked(
    seed: u32,
    session_identifier: &str,
    options: &SurfaceOptions,
    visit: impl Fn(GenerationCheckpoint<'_>) -> Result<()>,
) -> Result<VanillaWorld<VanillaWorldData>> {
    let check = || check_progress(&visit);
    let writer = WorldWriter {
        prefab: "forest",
        name: "Together",
        overrides: &options.overrides,
        metadata: world_state::generation_metadata(
            seed,
            "SURVIVAL_TOGETHER",
            Some(session_identifier),
        )?,
    };
    let (attempt, world) = run_attempts(
        seed,
        TaskSet::Forest,
        options.starting_variety,
        &visit,
        |level, _, rng| {
            let story = story_from_level(level, options.minimum_side, rng)?;
            check()?;
            with_attempt_population(
                &story,
                rng,
                usize::MAX,
                false,
                options.roads,
                &check,
                |connected, measured, terrain, paths, map, rooms, rng| {
                    check()?;
                    let mut map =
                        ocean::from_rooms(map, rooms, &story.prefab_swaps, rng)?.into_terrain();
                    check()?;
                    let ground = map
                        .ground
                        .as_mut()
                        .context("missing completed ground placement")?;
                    let layouts = mem::take(&mut ground.layouts)
                        .into_iter()
                        .flat_map(|layout| layout.entities);
                    let rooms = map
                        .populated_rooms
                        .as_mut()
                        .context("missing completed room population")?;
                    let ocean = map
                        .ocean_entities
                        .take()
                        .context("missing completed ocean population")?;
                    let entities = layouts.chain(take_room_entities(rooms)).chain(ocean);
                    let groups = final_entities("wormhole", map.side, &map.tiles, entities, rng)?;
                    requirements::validate_forest(connected.topology_graphs(), &groups)?;
                    check()?;
                    let topology = connected.saved_topology_field(
                        measured,
                        map.side,
                        &map.ground
                            .as_ref()
                            .context("missing completed ground placement")?
                            .ocean_islands,
                        writer.overrides,
                    )?;
                    writer.save(terrain, map, topology, groups, paths, rng)
                },
            )
        },
    )?;
    Ok(VanillaWorld { attempt, world })
}

/// Generate a small DST_CAVE shard with the stock task set, opening season and terrain settings.
pub fn cave_world(seed: u32, session_identifier: &str) -> Result<VanillaWorld> {
    cave_world_with_options(seed, session_identifier, &CaveOptions::default())
}

/// Generate the native cave records with the effective options from the room.
pub fn cave_world_with_options(
    seed: u32,
    session_identifier: &str,
    options: &CaveOptions,
) -> Result<VanillaWorld> {
    cave_world_checked(seed, session_identifier, options, |_| Ok(()))
        .map(VanillaWorld::into_records)
}

/// Visit the selected level and check for an early stop between generation phases.
pub fn cave_world_checked(
    seed: u32,
    session_identifier: &str,
    options: &CaveOptions,
    visit: impl Fn(GenerationCheckpoint<'_>) -> Result<()>,
) -> Result<VanillaWorld<VanillaWorldData>> {
    let check = || check_progress(&visit);
    let writer = WorldWriter {
        prefab: "cave",
        name: "Underground",
        overrides: &options.overrides,
        metadata: world_state::generation_metadata(seed, "DST_CAVE", Some(session_identifier))?,
    };
    let (attempt, world) = run_attempts(
        seed,
        TaskSet::Cave,
        StartingVariety::Default,
        &visit,
        |level, attempt, rng| {
            let story = cave::from_level(level, options.minimum_side, attempt, rng)?;
            check()?;
            cave::with_population(
                &story,
                rng,
                &check,
                |measured, terrain, mut map, mut rooms, initial, rng| {
                    check()?;
                    let entities = initial.into_iter().chain(take_room_entities(&mut rooms));
                    let groups =
                        final_entities("tentacle_pillar", map.side, &map.tiles, entities, rng)?;
                    requirements::validate_cave(story.topology_graphs(), &groups)?;
                    map.populated_rooms = Some(rooms);
                    check()?;
                    let topology = story.saved_topology_field(measured, writer.overrides)?;
                    writer.save(terrain, map, topology, groups, None, rng)
                },
            )
        },
    )?;
    Ok(VanillaWorld { attempt, world })
}

fn take_room_entities(rooms: &mut [PopulatedRoom]) -> impl Iterator<Item = GroundEntity> {
    rooms
        .iter_mut()
        .flat_map(|room| mem::take(&mut room.entities))
}

fn final_entities(
    wormhole: &'static str,
    side: u32,
    tiles: &[u16],
    ordered: impl IntoIterator<Item = GroundEntity>,
    rng: &mut WorldRng,
) -> Result<Entities> {
    let mut entities = postpopulate::resolve_entities(wormhole, ordered, || rng.unit())?;
    geometry::visual::remove_from_impassable(side, tiles, &mut entities);
    bunches::populate_bunches(side, tiles, &mut entities, || rng.unit())?;
    archive::place_products(&mut entities, rng)?;
    Ok(entities)
}

struct WorldWriter<'a> {
    prefab: &'static str,
    name: &'static str,
    overrides: &'a Value,
    metadata: Value,
}

static STOCK_TILE_MAP: LazyLock<Field> = LazyLock::new(|| {
    Field::named(
        TILE_NAMES
            .iter()
            .map(|&(id, name)| (name, Field::Number(f64::from(id)))),
    )
});

impl WorldWriter<'_> {
    fn save(
        &self,
        terrain: &Terrain<'_>,
        map: SurfaceTerrain,
        topology: Field,
        mut entities: Entities,
        paths: Option<SurfaceRoads>,
        rng: &mut WorldRng,
    ) -> Result<VanillaWorldData> {
        let map = self.map_fields(terrain, map, topology)?;
        let network =
            world_state::initial_world_network(self.overrides["season_start"].as_str(), || {
                rng.unit()
            })?;
        requirements::start_location(&entities)?;
        let roads = match paths {
            Some(paths) => paths.saved_table(3 + rng.index(3)?)?,
            None => Field::Table(BTreeMap::new()),
        };
        world_state::add_world_entities(&mut entities);
        let fields = [
            (
                "map".into(),
                Field::named(map.into_iter().chain([("roads", roads)])),
            ),
            ("world_network".into(), network.into()),
            ("mods".into(), Field::Table(BTreeMap::new())),
            ("meta".into(), self.metadata.clone().into()),
        ]
        .into();
        Ok(VanillaWorldData { fields, entities })
    }

    fn map_fields(
        &self,
        terrain: &Terrain<'_>,
        mut map: SurfaceTerrain,
        topology: Field,
    ) -> Result<Vec<(&'static str, Field)>> {
        let (nav, adjacent) = terrain.encode_map(&mut map)?;
        let adjacency = Field::array(
            adjacent
                .into_iter()
                .map(|edges| Field::array(edges.into_iter().map(|n| Field::Number(f64::from(n))))),
        );
        let ground = map.ground.context("missing completed ground placement")?;
        let rooms = map
            .populated_rooms
            .context("missing completed room population")?;
        let densities = Field::named(rooms.into_iter().filter_map(|room| {
            let entries = room.densities?;
            Some((
                room.room,
                Field::named(
                    entries
                        .into_iter()
                        .map(|(name, value)| (name, saved_number(value))),
                ),
            ))
        }));
        let mut fields = vec![
            ("adj", adjacency),
            ("generated", Field::named([("densities", densities)])),
            ("height", Field::Number(f64::from(map.side))),
            ("hideminimap", Field::Bool(false)),
            ("name", self.name.into()),
            ("nav", Field::Grid(nav)),
            ("nodeidtilemap", Field::Grid(ground.node_id_tiles)),
            ("override_level_string", Field::Bool(false)),
            ("prefab", self.prefab.into()),
            ("tiledata", Field::Grid(map.tiledata)),
            ("tiles", Field::Grid(map.tiles)),
            ("topology", topology),
            ("width", Field::Number(f64::from(map.side))),
            ("world_tile_map", STOCK_TILE_MAP.clone()),
        ];
        if self.overrides["has_ocean"] == true {
            fields.push(("has_ocean", Field::Bool(true)));
        }
        Ok(fields)
    }
}

fn saved_f64(value: f64) -> f64 {
    if (value.abs() < 1e12 && (value * 100.0).round() / 100.0 == value)
        || (value.abs() < 1e14 && value.fract() == 0.0)
    {
        value
    } else {
        format!("{value:.13e}")
            .parse()
            .expect("finite native field")
    }
}

fn write_ground_entity(out: &mut String, entity: &GroundEntity, budget: &mut usize) -> Result<()> {
    *budget = budget
        .checked_sub(1)
        .context("native record exceeds the value limit")?;
    out.push('{');
    if entity.properties.is_empty() {
        // Common path (~95%+ of entities): only "x" and "z".
        *budget = budget
            .checked_sub(2)
            .context("native record exceeds the value limit")?;
        out.push_str("[\"x\"]=");
        write_number(out, saved_f64(entity.x))?;
        out.push_str(",[\"z\"]=");
        write_number(out, saved_f64(entity.z))?;
        out.push('}');
        return Ok(());
    }
    let mut first = true;
    let mut emitted_x = false;
    let mut emitted_z = false;
    let emit_coord = |out: &mut String,
                      first: &mut bool,
                      key: &str,
                      val: f64,
                      budget: &mut usize|
     -> Result<()> {
        *budget = budget
            .checked_sub(1)
            .context("native record exceeds the value limit")?;
        if !*first {
            out.push(',');
        }
        *first = false;
        out.push_str("[\"");
        out.push_str(key);
        out.push_str("\"]=");
        write_number(out, saved_f64(val))
    };
    for (k, v) in &entity.properties {
        if k == "x" || k == "z" {
            continue;
        }
        if !emitted_x && k.as_str() > "x" {
            emit_coord(out, &mut first, "x", entity.x, budget)?;
            emitted_x = true;
        }
        if !emitted_z && k.as_str() > "z" {
            emit_coord(out, &mut first, "z", entity.z, budget)?;
            emitted_z = true;
        }
        if !first {
            out.push(',');
        }
        first = false;
        out.push('[');
        quoted(out, k)?;
        out.push_str("]=");
        write_json_value(out, v, 2, budget)?;
    }
    if !emitted_x {
        emit_coord(out, &mut first, "x", entity.x, budget)?;
    }
    if !emitted_z {
        emit_coord(out, &mut first, "z", entity.z, budget)?;
    }
    out.push('}');
    Ok(())
}

fn saved_entity(entity: GroundEntity) -> Field {
    let mut fields = BTreeMap::new();
    fields.extend(
        entity
            .properties
            .into_iter()
            .map(|(name, value)| (WorldKey::Name(name.into()), saved_value(value))),
    );
    fields.insert(WorldKey::Name("x".into()), saved_number(entity.x));
    fields.insert(WorldKey::Name("z".into()), saved_number(entity.z));
    Field::Table(fields)
}

// Lua 5.1 writes nonintegral generation fields to its DataDumper records at 14 significant digits.
pub(super) fn saved_number(value: f64) -> Field {
    Field::Number(saved_f64(value))
}

pub(super) fn saved_value(value: Value) -> Field {
    match value {
        Value::Number(value) => saved_number(value.as_f64().expect("finite native field")),
        Value::Object(fields) => Field::named(fields.into_iter().map(|(k, v)| (k, saved_value(v)))),
        Value::Array(values) => Field::array(values.into_iter().map(saved_value)),
        other => other.into(),
    }
}

#[cfg(test)]
mod tests {
    use anyhow::{Result, bail};
    use serde::Deserialize;
    use serde_json::{Map, Value};
    use sha2::{Digest, Sha256};

    use super::{cave_world_checked, surface_world_checked};
    use crate::vanilla::{
        CaveOptions, SurfaceOptions, small_cave_overrides, small_surface_overrides, tests::hex,
    };

    #[derive(Deserialize)]
    struct Reference {
        complete_worlds: Vec<Sample>,
    }

    #[derive(Deserialize)]
    struct Sample {
        seed: u32,
        attempt: u8,
        sha256: String,
        preset: Option<String>,
        overrides: Option<Map<String, Value>>,
    }

    fn effective(mut stock: Value, changes: &Map<String, Value>) -> Value {
        stock.as_object_mut().unwrap().extend(changes.clone());
        stock
    }

    #[test]
    fn complete_worlds_match_original_generation_records() -> Result<()> {
        let reference: Reference =
            serde_json::from_str(include_str!("../../../tests/fixtures/native-763928.json"))?;
        for sample in reference.complete_worlds {
            let session = "0000000000000000";
            let world = match (sample.preset.as_deref(), &sample.overrides) {
                (Some("DST_CAVE"), None) => {
                    cave_world_checked(sample.seed, session, &CaveOptions::default(), |_| Ok(()))?
                }
                (Some("DST_CAVE"), Some(changes)) => {
                    let options =
                        CaveOptions::from_overrides(&effective(small_cave_overrides(), changes))?;
                    cave_world_checked(sample.seed, session, &options, |_| Ok(()))?
                }
                (None, Some(changes)) => {
                    let options = SurfaceOptions::from_overrides(&effective(
                        small_surface_overrides(),
                        changes,
                    ))?;
                    surface_world_checked(sample.seed, session, &options, |_| Ok(()))?
                }
                (None, None) => {
                    surface_world_checked(sample.seed, session, &SurfaceOptions::default(), |_| {
                        Ok(())
                    })?
                }
                (preset, _) => bail!("unsupported reference preset {preset:?}"),
            };
            assert_eq!(
                world.attempt, sample.attempt,
                "seed {} {:?}",
                sample.seed, sample.overrides
            );
            let direct_bytes = world.world.to_bytes()?;
            let record_bytes = world.world.into_records().to_bytes()?;
            assert_eq!(
                direct_bytes, record_bytes,
                "direct vs records mismatch for seed {} {:?}",
                sample.seed, sample.overrides
            );
            assert_eq!(
                hex(&Sha256::digest(&direct_bytes)),
                sample.sha256,
                "seed {} {:?}",
                sample.seed,
                sample.overrides
            );
        }
        Ok(())
    }
}
