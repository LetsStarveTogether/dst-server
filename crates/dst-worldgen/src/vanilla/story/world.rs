//! Complete survival worlds with direct map projection and native save encoding.
use std::{collections::BTreeMap, mem, sync::LazyLock};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, to_value};

use super::{
    EncodedTopology, GroundEntity, PopulatedRoom, SurfaceRoads, SurfaceTerrain, WorldRng,
    attempts::{GenerationCheckpoint, check_progress, run_attempts},
    cave,
    populate::with_attempt_population,
    story_from_level,
    terrain::Terrain,
    topology_save::{SavedTopology, saved_topology_data},
};
use crate::decode::record_tile_name;
use crate::decode::world::{
    MAX_WORLD_VALUES, RecordWriter, push_u64, quoted, saved_f64, take_budget, write_grid_unchecked,
    write_json_value, write_json_value_raw, write_number, write_saved_f64, write_value,
};
use crate::vanilla::{
    CaveOptions, SurfaceOptions, TaskSet, archive, bunches, geometry,
    map::TILE_NAMES,
    ocean, postpopulate, requirements,
    world_state::{self, GenerationMetadata, InitialWorldNetwork},
};
use crate::{
    GridLayer, Layer, MapEntity, MapFields, MapOrigin, MapStage, MapView, Road, WorldKey,
    WorldValue,
};

type Entities = BTreeMap<&'static str, Vec<GroundEntity>>;
type Field = WorldValue<'static>;

/// Project a generated world with [`Self::into_map`] or save it with [`Self::to_bytes`].
#[cfg_attr(test, derive(Clone))]
pub struct VanillaWorld {
    prefab: &'static str,
    name: &'static str,
    side: u32,
    has_ocean: bool,
    tiles: Vec<u16>,
    tiledata: Vec<u16>,
    nodeidtilemap: Vec<u16>,
    adjacency: Vec<Vec<u16>>,
    densities: Vec<(String, BTreeMap<&'static str, f64>)>,
    topology: SavedTopology,
    roads: BTreeMap<u32, Road>,
    world_network: InitialWorldNetwork,
    meta: GenerationMetadata,
    entities: Entities,
}

static STOCK_TILE_MAP_LUA: LazyLock<String> = LazyLock::new(|| {
    let tiles = Field::named(
        TILE_NAMES
            .iter()
            .map(|&(id, name)| (name, Field::Number(f64::from(id)))),
    );
    let mut out = String::with_capacity(2048);
    let mut budget = MAX_WORLD_VALUES;
    write_value(&mut out, &tiles, 1, &mut budget).expect("static tile map renders");
    out
});

static STOCK_TILE_NAMES: LazyLock<BTreeMap<u16, String>> = LazyLock::new(|| {
    let mut tile_names = BTreeMap::new();
    for &(id, name) in TILE_NAMES {
        record_tile_name(&mut tile_names, id, name);
    }
    tile_names
});

impl VanillaWorld {
    /// World prefab name (`"forest"` or `"cave"`).
    pub fn prefab(&self) -> &'static str {
        self.prefab
    }

    /// Generation metadata (`meta`).
    pub fn meta(&self) -> &GenerationMetadata {
        &self.meta
    }

    /// Initial `world_network` record.
    pub fn world_network(&self) -> &InitialWorldNetwork {
        &self.world_network
    }

    /// Whether any prefab group contains an entity.
    pub fn has_entities(&self) -> bool {
        self.entities.values().any(|group| !group.is_empty())
    }

    fn validated_cells(&self) -> Result<usize> {
        let cells = usize::try_from(self.side)
            .ok()
            .and_then(|s| s.checked_mul(s))
            .filter(|&c| c > 0)
            .context("invalid map dimensions")?;
        ensure!(
            self.tiles.len() == cells
                && self.tiledata.len() == cells
                && self.nodeidtilemap.len() == cells,
            "map grids must contain {cells} u16 cells"
        );
        Ok(cells)
    }

    /// Whether all native terrain rasters have complete `side × side` dimensions.
    pub fn has_complete_grids(&self) -> bool {
        self.validated_cells().is_ok()
    }

    fn write_map(&self, out: &mut String, nav: &[u16], budget: &mut usize) -> Result<()> {
        // map table + adj + generated + densities + height + hideminimap + name + nav
        // + nodeidtilemap + override_level_string + prefab + roads + tiledata + tiles
        // + width + world_tile_map + optional has_ocean
        take_budget(budget, 16 + usize::from(self.has_ocean) + TILE_NAMES.len())?;

        out.push_str("{[\"adj\"]={");
        for (i, edges) in self.adjacency.iter().enumerate() {
            if i != 0 {
                out.push(',');
            }
            take_budget(budget, 1 + edges.len())?;
            out.push('{');
            for (j, &n) in edges.iter().enumerate() {
                if j != 0 {
                    out.push(',');
                }
                push_u64(out, u64::from(n));
            }
            out.push('}');
        }

        out.push_str("},[\"generated\"]={[\"densities\"]={");
        for (i, (room, entries)) in self.densities.iter().enumerate() {
            if i != 0 {
                out.push(',');
            }
            take_budget(budget, 1 + entries.len())?;
            out.push('[');
            quoted(out, room)?;
            out.push_str("]={");
            for (j, (&name, &val)) in entries.iter().enumerate() {
                if j != 0 {
                    out.push(',');
                }
                out.push('[');
                quoted(out, name)?;
                out.push_str("]=");
                write_saved_f64(out, val)?;
            }
            out.push('}');
        }

        if self.has_ocean {
            out.push_str("}},[\"has_ocean\"]=true,[\"height\"]=");
        } else {
            out.push_str("}},[\"height\"]=");
        }
        push_u64(out, u64::from(self.side));
        out.push_str(",[\"hideminimap\"]=false,[\"name\"]=");
        quoted(out, self.name)?;
        out.push_str(",[\"nav\"]=");
        write_grid_unchecked(out, nav)?;
        out.push_str(",[\"nodeidtilemap\"]=");
        write_grid_unchecked(out, &self.nodeidtilemap)?;
        out.push_str(",[\"override_level_string\"]=false,[\"prefab\"]=");
        quoted(out, self.prefab)?;

        out.push_str(",[\"roads\"]={");
        let mut implicit = 1_u32;
        for (i, (&key, road)) in self.roads.iter().enumerate() {
            if i != 0 {
                out.push(',');
            }
            if key == implicit {
                implicit = implicit.saturating_add(1);
            } else {
                out.push('[');
                push_u64(out, u64::from(key));
                out.push_str("]=");
            }
            take_budget(budget, 2 + road.points.len() * 3)?;
            out.push('{');
            write_number(out, road.weight)?;
            for &[px, pz] in &road.points {
                out.push_str(",{");
                write_number(out, px)?;
                out.push(',');
                write_number(out, pz)?;
                out.push('}');
            }
            out.push('}');
        }

        out.push_str("},[\"tiledata\"]=");
        write_grid_unchecked(out, &self.tiledata)?;
        out.push_str(",[\"tiles\"]=");
        write_grid_unchecked(out, &self.tiles)?;
        out.push_str(",[\"topology\"]=");
        self.topology.write_lua(out, budget)?;
        out.push_str(",[\"width\"]=");
        push_u64(out, u64::from(self.side));
        out.push_str(",[\"world_tile_map\"]=");
        out.push_str(&STOCK_TILE_MAP_LUA);
        out.push('}');
        Ok(())
    }

    /// Serialize directly to Klei's native world save bytes without building intermediate
    /// `BTreeMap` record tables for the map or entities.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
        let cells = self.validated_cells()?;
        ensure!(
            self.meta.session_identifier.is_some(),
            "missing meta.session_identifier"
        );

        let nav = geometry::encoding::navigation(&self.tiles);
        let entity_count: usize = self.entities.values().map(Vec::len).sum();
        let grid_bytes = 4 * ((cells * 2 + 9).div_ceil(3) * 4 + 32);
        let mut writer = RecordWriter::new(grid_bytes + 512 * 1024 + entity_count * 48);
        writer.record("map", |out, budget| self.write_map(out, &nav, budget))?;
        writer.record("meta", |out, budget| {
            write_json_value_raw(out, &to_value(&self.meta)?, 0, budget)
        })?;
        writer.record("mods", |out, budget| {
            take_budget(budget, 1)?;
            out.push_str("{}");
            Ok(())
        })?;
        writer.record("world_network", |out, budget| {
            write_json_value_raw(out, &to_value(&self.world_network)?, 0, budget)
        })?;
        writer.entities();
        for (&name, entities) in &self.entities {
            ensure!(!name.is_empty(), "expected named prefab tables");
            writer.record(name, |out, budget| {
                take_budget(budget, 1)?;
                out.push('{');
                for (i, entity) in entities.iter().enumerate() {
                    if i != 0 {
                        out.push(',');
                    }
                    write_ground_entity(out, entity, budget)?;
                }
                out.push('}');
                Ok(())
            })?;
        }
        writer.finish()
    }

    /// Move the requested layers into the SDK map view directly from typed fields.
    pub fn into_map(mut self, fields: &MapFields) -> Result<MapView> {
        self.validated_cells()?;
        let origin = MapOrigin {
            build_version: Some(self.meta.build_version),
            seed: Some(self.meta.seed.into()),
            session: self.meta.session_identifier,
            stage: MapStage::AtGeneration,
            ..Default::default()
        };
        let mut grids = BTreeMap::new();
        grids.insert(
            GridLayer::TileData,
            if fields.grids.contains(&GridLayer::TileData) {
                Layer::Present(self.tiledata)
            } else {
                Layer::NotRequested
            },
        );
        grids.insert(
            GridLayer::Nav,
            if fields.grids.contains(&GridLayer::Nav) {
                Layer::Present(geometry::encoding::navigation(&self.tiles))
            } else {
                Layer::NotRequested
            },
        );
        let want_node_ids = fields.grids.contains(&GridLayer::NodeIdTileMap);
        grids.insert(
            GridLayer::NodeIdTileMap,
            if want_node_ids {
                Layer::Present(self.nodeidtilemap)
            } else {
                Layer::NotRequested
            },
        );
        let roads = if fields.roads {
            Layer::Present(self.roads)
        } else {
            Layer::NotRequested
        };
        let (topology, grid_node_ids) = if fields.topology {
            (Layer::Present(self.topology.into_json(true)?), None)
        } else {
            let ids = want_node_ids.then(|| saved_array(self.topology.ids));
            (Layer::NotRequested, ids)
        };
        let adjacency = if fields.adjacency {
            Layer::Present(saved_array(
                self.adjacency.into_iter().map(saved_array).collect(),
            ))
        } else {
            Layer::NotRequested
        };
        let mut projected = BTreeMap::new();
        for name in &fields.prefabs {
            let list = self
                .entities
                .remove(name.as_str())
                .map(|items| {
                    items
                        .into_iter()
                        .map(ground_entity_to_map)
                        .collect::<Result<Vec<_>>>()
                })
                .transpose()
                .with_context(|| format!("ents.{name}"))?
                .unwrap_or_default();
            projected.insert(name.clone(), Layer::Present(list));
        }
        Ok(MapView {
            width: self.side,
            height: self.side,
            tiles: self.tiles,
            tile_names: STOCK_TILE_NAMES.clone(),
            origin,
            roads,
            grids,
            grid_node_ids,
            topology,
            adjacency,
            entities: projected,
        })
    }
}

// An empty Lua table has no numeric keys to identify it as an array.
pub(super) fn saved_array(values: Vec<impl Into<Value>>) -> Value {
    if values.is_empty() {
        Value::Object(serde_json::Map::new())
    } else {
        values.into()
    }
}

fn ground_entity_to_map(entity: GroundEntity) -> Result<MapEntity> {
    let (id, target) = entity.ids()?;
    Ok(MapEntity {
        x: saved_f64(entity.x),
        z: saved_f64(entity.z),
        id,
        target,
    })
}

/// Return the one-based attempt number and the complete forest.
/// The 16-digit hexadecimal session ID is independent of the seed.
pub fn surface_world(
    seed: u32,
    session_identifier: &str,
    options: &SurfaceOptions,
) -> Result<(u8, VanillaWorld)> {
    surface_world_checked(seed, session_identifier, options, |_| Ok(()))
}

/// Like [`surface_world`], with a level visit and cancellation checks between phases.
pub fn surface_world_checked(
    seed: u32,
    session_identifier: &str,
    options: &SurfaceOptions,
    visit: impl Fn(GenerationCheckpoint<'_>) -> Result<()>,
) -> Result<(u8, VanillaWorld)> {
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
    run_attempts(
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
                |measured, terrain, paths, map, rooms, rng| {
                    check()?;
                    let (mut map, mut rooms, ocean) =
                        ocean::from_rooms(map, rooms, &story.prefab_swaps, rng)?.into_parts();
                    check()?;
                    let ground = map
                        .ground
                        .as_mut()
                        .context("missing completed ground placement")?;
                    let layouts = mem::take(&mut ground.layouts)
                        .into_iter()
                        .flat_map(|layout| layout.entities);
                    let entities = layouts.chain(take_room_entities(&mut rooms)).chain(ocean);
                    let groups = final_entities("wormhole", map.side, &map.tiles, entities, rng)?;
                    requirements::validate_forest(
                        terrain.topology_graphs().iter().copied(),
                        &groups,
                    )?;
                    map.populated_rooms = Some(rooms);
                    check()?;
                    writer.save(terrain, measured, map, groups, paths, rng)
                },
            )
        },
    )
}

/// Return the one-based attempt number and the complete cave for the room options.
pub fn cave_world(
    seed: u32,
    session_identifier: &str,
    options: &CaveOptions,
) -> Result<(u8, VanillaWorld)> {
    cave_world_checked(seed, session_identifier, options, |_| Ok(()))
}

/// Like [`cave_world`], with a level visit and cancellation checks between phases.
pub fn cave_world_checked(
    seed: u32,
    session_identifier: &str,
    options: &CaveOptions,
    visit: impl Fn(GenerationCheckpoint<'_>) -> Result<()>,
) -> Result<(u8, VanillaWorld)> {
    let check = || check_progress(&visit);
    let writer = WorldWriter {
        prefab: "cave",
        name: "Underground",
        overrides: &options.overrides,
        metadata: world_state::generation_metadata(seed, "DST_CAVE", Some(session_identifier))?,
    };
    run_attempts(
        seed,
        TaskSet::Cave,
        options.starting_variety,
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
                    requirements::validate_cave(
                        terrain.topology_graphs().iter().copied(),
                        &groups,
                    )?;
                    map.populated_rooms = Some(rooms);
                    check()?;
                    writer.save(terrain, measured, map, groups, None, rng)
                },
            )
        },
    )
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
    metadata: GenerationMetadata,
}

impl WorldWriter<'_> {
    fn save(
        &self,
        terrain: &Terrain<'_>,
        measured: &EncodedTopology<'_>,
        mut map: SurfaceTerrain,
        mut entities: Entities,
        paths: Option<SurfaceRoads>,
        rng: &mut WorldRng,
    ) -> Result<VanillaWorld> {
        let adjacency = terrain.finish_map(&mut map)?;
        let ground = map.ground.context("missing completed ground placement")?;
        let rooms = map
            .populated_rooms
            .context("missing completed room population")?;
        let mut densities: Vec<_> = rooms
            .into_iter()
            .filter_map(|room| Some((room.room, room.densities?)))
            .collect();
        densities.sort_by(|a, b| a.0.cmp(&b.0));
        let network =
            world_state::initial_world_network(self.overrides["season_start"].as_str(), || {
                rng.unit()
            })?;
        requirements::start_location(&entities)?;
        let topology = saved_topology_data(
            &terrain.story,
            terrain.topology_graphs(),
            measured,
            ground.node_names,
            &ground.ocean_islands,
            self.overrides,
        )?;
        let roads = match paths {
            Some(paths) => paths.saved_roads(3 + rng.offset(3))?,
            None => BTreeMap::new(),
        };
        world_state::add_world_entities(&mut entities);
        Ok(VanillaWorld {
            prefab: self.prefab,
            name: self.name,
            side: map.side,
            has_ocean: self.overrides["has_ocean"] == true,
            tiles: map.tiles,
            tiledata: map.tiledata,
            nodeidtilemap: ground.node_id_tiles,
            adjacency,
            densities,
            topology,
            roads,
            world_network: network,
            meta: self.metadata.clone(),
            entities,
        })
    }
}

fn write_ground_entity(out: &mut String, entity: &GroundEntity, budget: &mut usize) -> Result<()> {
    let props = &entity.properties;
    if !props.is_empty() {
        entity.ids()?;
        // Stock properties sort before x and z. Fall back for overlapping keys.
        if props.keys().next_back().is_some_and(|k| k.as_str() >= "x") {
            return write_value(out, &saved_entity(entity.clone()), 1, budget);
        }
    }
    take_budget(budget, 3)?;
    out.push('{');
    if !props.is_empty() {
        for (key, value) in props {
            out.push('[');
            quoted(out, key)?;
            out.push_str("]=");
            write_json_value(out, value, 2, budget)?;
            out.push(',');
        }
    }
    out.push_str("[\"x\"]=");
    write_saved_f64(out, entity.x)?;
    out.push_str(",[\"z\"]=");
    write_saved_f64(out, entity.z)?;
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
fn saved_number(value: f64) -> Field {
    Field::Number(saved_f64(value))
}

pub(super) fn saved_value(value: Value) -> Field {
    match value {
        Value::Object(fields) => Field::named(fields.into_iter().map(|(k, v)| (k, saved_value(v)))),
        Value::Array(values) => Field::array(values.into_iter().map(saved_value)),
        other => match Field::from(other) {
            Field::Number(n) if n.fract() != 0.0 => saved_number(n),
            field => field,
        },
    }
}

#[cfg(test)]
mod tests {
    use anyhow::{Result, bail};
    use serde::Deserialize;
    use serde_json::{Map, Value};
    use sha2::{Digest, Sha256};

    use super::{cave_world, surface_world};
    use crate::vanilla::{
        CaveOptions, SurfaceOptions, small_cave_overrides, small_surface_overrides, tests::hex,
    };
    use crate::{GeneratedWorld, GridLayer, Layer, MapFields, MapStage, decode_world};

    const SESSION: &str = "0000000000000000";

    #[derive(Deserialize)]
    struct Reference {
        target_build: u32,
        complete_worlds: Vec<Sample>,
    }

    #[derive(Deserialize)]
    struct Sample {
        seed: u32,
        attempt: u8,
        sha256: String,
        preset: Option<String>,
        #[serde(default)]
        overrides: Map<String, Value>,
    }

    fn effective(mut stock: Value, changes: &Map<String, Value>) -> Value {
        stock.as_object_mut().unwrap().extend(changes.clone());
        stock
    }

    #[test]
    fn stock_forests_match_original_records() -> Result<()> {
        check_worlds(|s| s.preset.is_none() && s.overrides.is_empty())
    }

    #[test]
    fn customized_forests_match_original_records() -> Result<()> {
        check_worlds(|s| s.preset.is_none() && !s.overrides.is_empty())
    }

    #[test]
    fn caves_match_original_records() -> Result<()> {
        check_worlds(|s| s.preset.is_some())
    }

    fn check_worlds(select: impl Fn(&Sample) -> bool) -> Result<()> {
        let reference: Reference = crate::vanilla::tests::native_fixture();
        assert_eq!(reference.target_build, crate::vanilla::GAME_BUILD);
        assert!(reference.complete_worlds.iter().any(&select));
        for sample in reference.complete_worlds.into_iter().filter(select) {
            let (attempt, world) = match sample.preset.as_deref() {
                Some("DST_CAVE") => {
                    let values = effective(small_cave_overrides(), &sample.overrides);
                    let options = CaveOptions::from_overrides(&values)?;
                    cave_world(sample.seed, SESSION, &options)?
                }
                None => {
                    let values = effective(small_surface_overrides(), &sample.overrides);
                    let options = SurfaceOptions::from_overrides(&values)?;
                    surface_world(sample.seed, SESSION, &options)?
                }
                Some(preset) => bail!("unsupported reference preset {preset:?}"),
            };
            assert_eq!(
                attempt, sample.attempt,
                "seed {} {:?}",
                sample.seed, sample.overrides
            );
            let bytes = world.to_bytes()?;
            assert_eq!(
                hex(&Sha256::digest(&bytes)),
                sample.sha256,
                "seed {} {:?}",
                sample.seed,
                sample.overrides
            );
            assert!(
                GeneratedWorld::from_bytes(&bytes)?.to_bytes()? == bytes,
                "save changed on round trip for seed {} {:?}",
                sample.seed,
                sample.overrides
            );
        }
        Ok(())
    }

    #[test]
    fn direct_map_and_record_writers_count_the_same_values() -> Result<()> {
        use super::{MAX_WORLD_VALUES, geometry, write_value};

        let (_, world) = surface_world(12346, SESSION, &SurfaceOptions::default())?;
        let nav = geometry::encoding::navigation(&world.tiles);
        let mut remaining = MAX_WORLD_VALUES;
        let bytes = world.to_bytes()?;
        let records = GeneratedWorld::from_bytes(&bytes)?;
        write_value(
            &mut String::new(),
            &records.fields["map"],
            0,
            &mut remaining,
        )?;

        let mut budget = MAX_WORLD_VALUES;
        world.write_map(&mut String::new(), &nav, &mut budget)?;
        assert_eq!(budget, remaining);
        let mut short = MAX_WORLD_VALUES - remaining - 1;
        assert!(
            world
                .write_map(&mut String::new(), &nav, &mut short)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn empty_prefab_groups_do_not_count_as_entities() -> Result<()> {
        let (_, mut world) = surface_world(12346, SESSION, &SurfaceOptions::default())?;
        world.entities.insert("empty", Vec::new());
        assert!(world.has_entities());
        world.entities.values_mut().for_each(Vec::clear);
        assert!(!world.has_entities());
        Ok(())
    }

    #[test]
    fn generated_coordinates_override_properties_in_native_key_order() -> Result<()> {
        use super::{GroundEntity, write_ground_entity};

        let mut entity = GroundEntity {
            prefab: "test",
            x: 1.75,
            z: -2.25,
            properties: serde_json::from_str(r#"{"id":123,"x":0,"y":1,"z":0,"zz":2}"#)?,
        };
        let mut direct = String::new();
        write_ground_entity(&mut direct, &entity, &mut 6)?;
        assert_eq!(
            direct,
            r#"{["id"]=123,["x"]=1.75,["y"]=1,["z"]=-2.25,["zz"]=2}"#
        );
        assert!(write_ground_entity(&mut String::new(), &entity, &mut 5).is_err());
        entity.properties["id"] = 0.9999999999999999.into();
        assert!(write_ground_entity(&mut String::new(), &entity, &mut 6).is_err());
        Ok(())
    }

    #[test]
    fn direct_into_map_matches_decoded_save() -> Result<()> {
        let all_fields = MapFields {
            grids: GridLayer::ALL.into(),
            roads: true,
            topology: true,
            adjacency: true,
            prefabs: [
                "wormhole".into(),
                "tentacle_pillar".into(),
                "multiplayer_portal".into(),
                "evergreen".into(),
                "missing_prefab".into(),
            ]
            .into(),
        };
        let node_ids_only = MapFields {
            grids: [GridLayer::NodeIdTileMap].into(),
            ..Default::default()
        };

        let mut forest_ov = small_surface_overrides();
        forest_ov["world_size"] = "default".into();
        forest_ov["roads"] = "default".into();
        let forest_opts = SurfaceOptions::from_overrides(&forest_ov)?;
        let (_, forest) = surface_world(694927, SESSION, &forest_opts)?;

        let mut cave_ov = small_cave_overrides();
        cave_ov["world_size"] = "default".into();
        let cave_opts = CaveOptions::from_overrides(&cave_ov)?;
        let (_, cave) = cave_world(4827569, SESSION, &cave_opts)?;

        for world in [&forest, &cave] {
            let bytes = world.to_bytes()?;
            for fields in [&all_fields, &node_ids_only] {
                let direct = world.clone().into_map(fields)?;
                let mut decoded = decode_world(&bytes, fields)?;
                assert_eq!(decoded.origin.stage, MapStage::Saved);
                decoded.origin.stage = MapStage::AtGeneration;
                assert_eq!(direct, decoded);
            }
        }
        Ok(())
    }

    #[test]
    fn generated_entity_ids_survive_projection_and_both_writers() -> Result<()> {
        let (_, mut world) = surface_world(12346, SESSION, &SurfaceOptions::default())?;
        let fields = MapFields {
            prefabs: ["wormhole".into()].into(),
            ..Default::default()
        };
        let id = 9_007_199_254_740_993_u64;
        let hole = &mut world.entities.get_mut("wormhole").unwrap()[0];
        hole.properties["id"] = id.into();
        hole.properties["data"]["teleporter"]["target"] = u64::MAX.into();

        let direct = world.clone().into_map(&fields)?;
        let Layer::Present(holes) = &direct.entities["wormhole"] else {
            bail!("missing wormholes")
        };
        assert_eq!((holes[0].id, holes[0].target), (Some(id), Some(u64::MAX)));
        let bytes = world.to_bytes()?;
        assert!(GeneratedWorld::from_bytes(&bytes)?.to_bytes()? == bytes);
        assert_eq!(decode_world(&bytes, &fields)?.entities, direct.entities);

        let fraction = 0.9999999999999999;
        for (id, target) in [(fraction, 1.0), (1.0, fraction)] {
            let hole = &mut world.entities.get_mut("wormhole").unwrap()[0];
            hole.properties["id"] = id.into();
            hole.properties["data"]["teleporter"]["target"] = target.into();
            assert!(world.clone().into_map(&fields).is_err());
            assert!(world.to_bytes().is_err());
        }
        Ok(())
    }

    #[test]
    fn terrain_entity_ids_require_exact_integers() -> Result<()> {
        use crate::vanilla::{GroundEntity, TerrainStage, surface_terrain};

        let terrain = surface_terrain(12346, TerrainStage::Ground)?;
        let fields = MapFields {
            prefabs: ["wormhole".into()].into(),
            ..Default::default()
        };
        let mut hole = GroundEntity {
            prefab: "wormhole",
            x: 1.0,
            z: 2.0,
            properties: serde_json::from_str(r#"{"id":1.0,"data":{"teleporter":{"target":2e0}}}"#)?,
        };
        let map = terrain
            .clone()
            .into_map_with_initial_entities(&fields, vec![hole.clone()])?;
        let Layer::Present(holes) = &map.entities["wormhole"] else {
            bail!("missing wormholes")
        };
        assert_eq!((holes[0].id, holes[0].target), (Some(1), Some(2)));
        hole.properties["data"]["teleporter"]["target"] = 0.9999999999999999.into();
        assert!(
            terrain
                .into_map_with_initial_entities(&fields, vec![hole])
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn generated_properties_round_only_fractional_values() -> Result<()> {
        let values = serde_json::json!([9_007_199_254_740_992_u64, i64::MIN, 0.1234567890123456]);
        let mut lua = String::new();
        super::write_json_value(&mut lua, &values, 0, &mut 4)?;
        assert_eq!(
            lua,
            "{9007199254740992,-9223372036854775808,0.12345678901235}"
        );
        assert_eq!(
            super::saved_value(values).json_table()?,
            serde_json::json!([9_007_199_254_740_992_u64, i64::MIN, 0.12345678901235])
        );
        let invalid = serde_json::from_str("[1e9999]")?;
        assert!(super::saved_value(invalid).json_table().is_err());
        Ok(())
    }
}
