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
    topology_save::SavedTopology,
};
use crate::decode::world::{
    MAX_RECORD_VALUES, push_u64, quoted, write_grid_unchecked, write_json_value,
    write_json_value_raw, write_number, write_record_prefix, write_record_suffix, write_saved_f64,
    write_value,
};
use crate::vanilla::{
    CaveOptions, StartingVariety, SurfaceOptions, TaskSet, archive, bunches, geometry,
    map::TILE_NAMES, ocean, postpopulate, requirements, world_state,
};
use crate::{
    GeneratedWorld, GridLayer, Layer, MAX_SAVE_BYTES, MapEntity, MapFields, MapOrigin, MapStage,
    MapView, Road, WorldKey, WorldValue,
};

type Entities = BTreeMap<&'static str, Vec<GroundEntity>>;
type Field = WorldValue<'static>;

/// A complete game world and the forest_map.Generate attempt that produced it.
pub struct VanillaWorld<T = GeneratedWorld<'static>> {
    pub attempt: u8,
    pub world: T,
}

/// Complete native generation kept in typed gameplay representations, avoiding
/// intermediate `BTreeMap` `WorldValue::Table` trees unless `into_records` is requested.
pub struct VanillaWorldData {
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
    world_network: Value,
    meta: Value,
    entities: Entities,
}

static STOCK_TILE_MAP_LUA: LazyLock<String> = LazyLock::new(|| {
    let mut out = String::with_capacity(2048);
    let mut budget = MAX_RECORD_VALUES;
    write_value(&mut out, &STOCK_TILE_MAP, 1, &mut budget).expect("static tile map renders");
    out
});

static STOCK_TILE_NAMES: LazyLock<BTreeMap<u16, String>> = LazyLock::new(|| {
    let mut tile_names = BTreeMap::new();
    for &(id, name) in TILE_NAMES {
        tile_names
            .entry(id)
            .and_modify(|previous: &mut String| {
                if name < previous.as_str() {
                    *previous = name.to_owned();
                }
            })
            .or_insert_with(|| name.to_owned());
    }
    tile_names
});

impl VanillaWorldData {
    /// World prefab name (`"forest"` or `"cave"`).
    pub fn prefab(&self) -> &'static str {
        self.prefab
    }

    /// Generation metadata JSON table (`meta`).
    pub fn meta(&self) -> &Value {
        &self.meta
    }

    /// Initial `world_network` JSON table.
    pub fn world_network(&self) -> &Value {
        &self.world_network
    }

    /// Whether the generated world contains at least one entity group.
    pub fn has_entities(&self) -> bool {
        !self.entities.is_empty()
    }

    /// Whether all native terrain rasters have complete `side × side` dimensions.
    pub fn has_complete_grids(&self) -> bool {
        let cells = usize::try_from(self.side)
            .ok()
            .and_then(|s| s.checked_mul(s));
        cells.is_some_and(|cells| {
            cells > 0
                && self.tiles.len() == cells
                && self.tiledata.len() == cells
                && self.nodeidtilemap.len() == cells
        })
    }

    /// Serialize directly to Klei's native world save bytes without building intermediate
    /// `BTreeMap` record tables for the map or entities.
    pub fn to_bytes(&self) -> Result<Vec<u8>> {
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
        let session = self
            .meta
            .get("session_identifier")
            .and_then(Value::as_str)
            .context("missing or invalid meta.session_identifier")?;
        ensure!(
            session.len() == 16 && session.bytes().all(|b| b.is_ascii_hexdigit()),
            "missing or invalid meta.session_identifier"
        );
        ensure!(self.world_network.is_object(), "missing world_network");

        let nav = geometry::encoding::navigation(&self.tiles);
        let entity_count: usize = self.entities.values().map(Vec::len).sum();
        let grid_bytes = 4 * ((cells * 2 + 9).div_ceil(3) * 4 + 32);
        let mut out = String::with_capacity(
            (grid_bytes + 512 * 1024 + entity_count * 48).min(MAX_SAVE_BYTES),
        );
        out.push_str("local savedata = {}\nlocal tablefunctions = {}\n");

        // 1. "map" record (alphabetical keys)
        write_record_prefix(&mut out, "map")?;
        let mut budget = MAX_RECORD_VALUES;
        let take = |budget: &mut usize, n: usize| -> Result<()> {
            *budget = budget
                .checked_sub(n)
                .context("native record exceeds the value limit")?;
            Ok(())
        };
        // map table + adj + generated + densities + height + hideminimap + name + nav
        // + nodeidtilemap + override_level_string + prefab + roads + tiledata + tiles
        // + width + world_tile_map + optional has_ocean
        take(
            &mut budget,
            16 + usize::from(self.has_ocean) + TILE_NAMES.len(),
        )?;

        out.push_str("{[\"adj\"]={");
        for (i, edges) in self.adjacency.iter().enumerate() {
            if i != 0 {
                out.push(',');
            }
            take(&mut budget, 1 + edges.len())?;
            out.push('{');
            for (j, &n) in edges.iter().enumerate() {
                if j != 0 {
                    out.push(',');
                }
                push_u64(&mut out, u64::from(n));
            }
            out.push('}');
        }

        out.push_str("},[\"generated\"]={[\"densities\"]={");
        for (i, (room, entries)) in self.densities.iter().enumerate() {
            if i != 0 {
                out.push(',');
            }
            take(&mut budget, 1 + entries.len())?;
            out.push('[');
            quoted(&mut out, room)?;
            out.push_str("]={");
            for (j, (&name, &val)) in entries.iter().enumerate() {
                if j != 0 {
                    out.push(',');
                }
                out.push('[');
                quoted(&mut out, name)?;
                out.push_str("]=");
                write_saved_f64(&mut out, val)?;
            }
            out.push('}');
        }

        if self.has_ocean {
            out.push_str("}},[\"has_ocean\"]=true,[\"height\"]=");
        } else {
            out.push_str("}},[\"height\"]=");
        }
        push_u64(&mut out, u64::from(self.side));
        out.push_str(",[\"hideminimap\"]=false,[\"name\"]=");
        quoted(&mut out, self.name)?;
        out.push_str(",[\"nav\"]=");
        write_grid_unchecked(&mut out, &nav)?;
        out.push_str(",[\"nodeidtilemap\"]=");
        write_grid_unchecked(&mut out, &self.nodeidtilemap)?;
        out.push_str(",[\"override_level_string\"]=false,[\"prefab\"]=");
        quoted(&mut out, self.prefab)?;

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
                push_u64(&mut out, u64::from(key));
                out.push_str("]=");
            }
            take(&mut budget, 2 + road.points.len() * 3)?;
            out.push('{');
            write_number(&mut out, road.weight)?;
            for &[px, pz] in &road.points {
                out.push_str(",{");
                write_number(&mut out, px)?;
                out.push(',');
                write_number(&mut out, pz)?;
                out.push('}');
            }
            out.push('}');
        }

        out.push_str("},[\"tiledata\"]=");
        write_grid_unchecked(&mut out, &self.tiledata)?;
        out.push_str(",[\"tiles\"]=");
        write_grid_unchecked(&mut out, &self.tiles)?;
        out.push_str(",[\"topology\"]=");
        self.topology.write_lua(&mut out, &mut budget)?;
        out.push_str(",[\"width\"]=");
        push_u64(&mut out, u64::from(self.side));
        out.push_str(",[\"world_tile_map\"]=");
        out.push_str(&STOCK_TILE_MAP_LUA);
        out.push('}');
        ensure!(
            out.len() <= MAX_SAVE_BYTES,
            "native world exceeds the byte limit"
        );
        write_record_suffix(&mut out, "map", false)?;

        // 2. "meta"
        write_record_prefix(&mut out, "meta")?;
        let mut meta_budget = MAX_RECORD_VALUES;
        write_json_value_raw(&mut out, &self.meta, 0, &mut meta_budget)?;
        write_record_suffix(&mut out, "meta", false)?;

        // 3. "mods"
        write_record_prefix(&mut out, "mods")?;
        out.push_str("{}");
        write_record_suffix(&mut out, "mods", false)?;

        // 4. "world_network"
        write_record_prefix(&mut out, "world_network")?;
        let mut net_budget = MAX_RECORD_VALUES;
        write_json_value_raw(&mut out, &self.world_network, 0, &mut net_budget)?;
        write_record_suffix(&mut out, "world_network", false)?;

        // 5. "ents"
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
        let nav = geometry::encoding::navigation(&self.tiles);
        let adjacency = Field::array(
            self.adjacency
                .into_iter()
                .map(|edges| Field::array(edges.into_iter().map(|n| Field::Number(f64::from(n))))),
        );
        let densities = Field::named(self.densities.into_iter().map(|(room, entries)| {
            (
                room,
                Field::named(
                    entries
                        .into_iter()
                        .map(|(name, value)| (name, saved_number(value))),
                ),
            )
        }));
        let mut roads_table = BTreeMap::new();
        for (key, road) in self.roads {
            let points = road
                .points
                .into_iter()
                .map(|point| WorldValue::array(point.map(WorldValue::Number)));
            let entry =
                WorldValue::array(std::iter::once(WorldValue::Number(road.weight)).chain(points));
            roads_table.insert(WorldKey::Index(i64::from(key)), entry);
        }
        let mut map_fields = vec![
            ("adj", adjacency),
            ("generated", Field::named([("densities", densities)])),
            ("height", Field::Number(f64::from(self.side))),
            ("hideminimap", Field::Bool(false)),
            ("name", self.name.into()),
            ("nav", Field::Grid(nav)),
            ("nodeidtilemap", Field::Grid(self.nodeidtilemap)),
            ("override_level_string", Field::Bool(false)),
            ("prefab", self.prefab.into()),
            ("roads", Field::Table(roads_table)),
            ("tiledata", Field::Grid(self.tiledata)),
            ("tiles", Field::Grid(self.tiles)),
            ("topology", self.topology.into_world_value()),
            ("width", Field::Number(f64::from(self.side))),
            ("world_tile_map", STOCK_TILE_MAP.clone()),
        ];
        if self.has_ocean {
            map_fields.push(("has_ocean", Field::Bool(true)));
        }
        let fields = [
            ("map".into(), Field::named(map_fields)),
            ("world_network".into(), self.world_network.into()),
            ("mods".into(), Field::Table(BTreeMap::new())),
            ("meta".into(), self.meta.into()),
        ]
        .into();
        GeneratedWorld {
            fields,
            entities: self
                .entities
                .into_iter()
                .map(|(prefab, entities)| (prefab.to_owned(), entity_table(entities)))
                .collect(),
        }
    }

    /// Move the requested layers into the SDK map view directly from typed fields.
    pub fn into_map(mut self, fields: &MapFields) -> Result<MapView> {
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
        let mut origin = MapOrigin {
            stage: MapStage::AtGeneration,
            ..Default::default()
        };
        if let Value::Object(meta) = self.meta {
            for (name, value) in meta {
                origin.read_native_field(&name, || Ok(value))?;
            }
        }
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
        let grid_node_ids = if !fields.topology && want_node_ids {
            if self.topology.ids.is_empty() {
                Some(Value::Object(serde_json::Map::new()))
            } else {
                Some(Value::Array(
                    self.topology
                        .ids
                        .iter()
                        .cloned()
                        .map(Value::String)
                        .collect(),
                ))
            }
        } else {
            None
        };
        let topology = if fields.topology {
            Layer::Present(self.topology.into_world_value().json_table()?)
        } else {
            Layer::NotRequested
        };
        let adjacency = if fields.adjacency {
            let adj_val = if self.adjacency.is_empty() {
                Value::Object(serde_json::Map::new())
            } else {
                Value::Array(
                    self.adjacency
                        .into_iter()
                        .map(|edges| {
                            if edges.is_empty() {
                                Value::Object(serde_json::Map::new())
                            } else {
                                Value::Array(edges.into_iter().map(Value::from).collect())
                            }
                        })
                        .collect(),
                )
            };
            Layer::Present(adj_val)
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

fn json_u64(v: &Value) -> Result<u64> {
    let n = v
        .as_f64()
        .filter(|n| n.is_finite())
        .context("expected a finite number")?;
    let n = saved_f64(n);
    ensure!(
        n >= 0.0 && n < u64::MAX as f64 && n.fract() == 0.0,
        "expected an unsigned integer"
    );
    Ok(n as u64)
}

fn ground_entity_to_map(entity: GroundEntity) -> Result<MapEntity> {
    let id = entity.properties.get("id").map(json_u64).transpose()?;
    let target = entity
        .properties
        .get("data")
        .and_then(|d| d.get("teleporter"))
        .and_then(|t| t.get("target"))
        .map(json_u64)
        .transpose()?;
    Ok(MapEntity {
        x: saved_f64(entity.x),
        z: saved_f64(entity.z),
        id,
        target,
    })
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
                    let topology = connected.saved_topology_data(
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
                    let topology = story.saved_topology_data(measured, writer.overrides)?;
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
        mut map: SurfaceTerrain,
        topology: SavedTopology,
        mut entities: Entities,
        paths: Option<SurfaceRoads>,
        rng: &mut WorldRng,
    ) -> Result<VanillaWorldData> {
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
        let roads = match paths {
            Some(paths) => paths.saved_roads(3 + rng.index(3)?)?,
            None => BTreeMap::new(),
        };
        world_state::add_world_entities(&mut entities);
        Ok(VanillaWorldData {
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

fn saved_f64(value: f64) -> f64 {
    if (value.abs() < 1e12 && (value * 100.0).round() / 100.0 == value)
        || (value.abs() < 1e14 && value.fract() == 0.0)
    {
        value
    } else {
        use std::fmt::Write;
        struct StackBuf {
            buf: [u8; 32],
            len: usize,
        }
        impl Write for StackBuf {
            fn write_str(&mut self, s: &str) -> std::fmt::Result {
                let bytes = s.as_bytes();
                let end = self.len + bytes.len();
                if end > self.buf.len() {
                    return Err(std::fmt::Error);
                }
                self.buf[self.len..end].copy_from_slice(bytes);
                self.len = end;
                Ok(())
            }
        }
        let mut tmp = StackBuf {
            buf: [0; 32],
            len: 0,
        };
        write!(&mut tmp, "{value:.13e}").expect("finite native field");
        std::str::from_utf8(&tmp.buf[..tmp.len])
            .expect("ascii scientific")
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
        write_saved_f64(out, entity.x)?;
        out.push_str(",[\"z\"]=");
        write_saved_f64(out, entity.z)?;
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
        write_saved_f64(out, val)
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

    #[test]
    fn direct_into_map_matches_records_projection() -> Result<()> {
        use std::collections::BTreeSet;

        use crate::{GridLayer, MapFields};

        let all_fields = MapFields {
            grids: BTreeSet::from([
                GridLayer::TileData,
                GridLayer::Nav,
                GridLayer::NodeIdTileMap,
            ]),
            roads: true,
            topology: true,
            adjacency: true,
            prefabs: BTreeSet::from([
                "wormhole".into(),
                "tentacle_pillar".into(),
                "multiplayer_portal".into(),
                "evergreen".into(),
                "missing_prefab".into(),
            ]),
        };
        let node_ids_only = MapFields {
            grids: BTreeSet::from([GridLayer::NodeIdTileMap]),
            ..Default::default()
        };

        let mut forest_ov = small_surface_overrides();
        forest_ov["world_size"] = "default".into();
        forest_ov["roads"] = "default".into();
        let forest_opts = SurfaceOptions::from_overrides(&forest_ov)?;
        for fields in [&all_fields, &node_ids_only] {
            let direct =
                surface_world_checked(694927, "0000000000000000", &forest_opts, |_| Ok(()))?
                    .world
                    .into_map(fields)?;
            let via_records =
                surface_world_checked(694927, "0000000000000000", &forest_opts, |_| Ok(()))?
                    .world
                    .into_records()
                    .into_map(fields)?;
            assert_eq!(direct, via_records);
        }

        let mut cave_ov = small_cave_overrides();
        cave_ov["world_size"] = "default".into();
        let cave_opts = CaveOptions::from_overrides(&cave_ov)?;
        for fields in [&all_fields, &node_ids_only] {
            let direct = cave_world_checked(4827569, "0000000000000000", &cave_opts, |_| Ok(()))?
                .world
                .into_map(fields)?;
            let via_records =
                cave_world_checked(4827569, "0000000000000000", &cave_opts, |_| Ok(()))?
                    .world
                    .into_records()
                    .into_map(fields)?;
            assert_eq!(direct, via_records);
        }
        Ok(())
    }
}
