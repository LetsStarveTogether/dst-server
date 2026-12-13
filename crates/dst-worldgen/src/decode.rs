//! Project a Klei world snapshot into the requested map layers.
mod generation;
mod lua;
#[cfg(test)]
mod tests;
pub(crate) mod world;

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

use anyhow::{Context, Result, bail, ensure};
use base64::{DecodeSliceError, Engine, engine::general_purpose::STANDARD};
use serde_json::Value;

use crate::{GridLayer, Layer, MapEntity, MapFields, MapOrigin, MapView, Road};
pub use generation::{GenerationDifference, compare_generated};
use lua::Cursor;
pub use lua::Key as WorldKey;
pub use world::{GeneratedWorld, WorldTable, WorldValue};

/// Limit for one native world file, including its entity groups and encoded rasters.
pub const MAX_SAVE_BYTES: usize = 128 * 1024 * 1024;

pub(crate) const HERMIT_ISLAND: &str = "StaticLayoutIsland:HermitcrabIsland";

pub(crate) fn record_tile_name(tile_names: &mut BTreeMap<u16, String>, id: u16, name: &str) {
    tile_names
        .entry(id)
        .and_modify(|prior| {
            if name < prior.as_str() {
                name.clone_into(prior);
            }
        })
        .or_insert_with(|| name.to_owned());
}

impl MapOrigin {
    pub(crate) fn read_native_field(
        &mut self,
        name: &str,
        read: impl FnOnce() -> Result<Value>,
    ) -> Result<()> {
        match name {
            "build_version" => {
                self.build_version = Some(match read()? {
                    Value::String(s) => s,
                    Value::Number(n) => n.to_string(),
                    _ => bail!("invalid build_version"),
                })
            }
            "session_identifier" => match read()? {
                Value::String(s) => self.session = Some(s),
                _ => bail!("invalid session_identifier"),
            },
            "seed" => {
                self.seed = match read()? {
                    seed @ (Value::String(_) | Value::Number(_)) => Some(seed),
                    Value::Null => None,
                    _ => bail!("invalid seed"),
                }
            }
            _ => {}
        }
        Ok(())
    }
}

/// Top-level raw Lua slices extracted from a Klei DataDumper world snapshot.
///
/// Untouched sections (including modded `loadstring(...)` records) stay as verbatim raw slices.
#[derive(Clone, Debug, Default)]
pub struct WorldSections<'a> {
    pub groups: BTreeMap<String, &'a [u8]>,
    pub entities: Option<BTreeMap<String, &'a [u8]>>,
}

/// One entity record projected from an `ents.<prefab>` raw table slice.
#[derive(Clone, Debug, PartialEq)]
pub struct RawEntity {
    pub id: Option<u64>,
    pub x: Option<f64>,
    pub y: Option<f64>,
    pub z: Option<f64>,
    pub data: Option<Value>,
}

/// Count and optional records projected from one `ents.<prefab>` raw slice.
#[derive(Clone, Debug, Default)]
pub struct RawEntityGroup {
    pub count: usize,
    pub records: Vec<RawEntity>,
}

/// Parse a native world snapshot into its top-level raw Lua slices without evaluating Lua.
pub fn parse_world_sections(bytes: &[u8]) -> Result<WorldSections<'_>> {
    let mut budget = lua::MAX_VALUES;
    sections(bytes, None, &mut budget)
}

fn lua_value(bytes: &[u8]) -> Result<&[u8]> {
    ensure!(
        bytes.len() <= MAX_SAVE_BYTES,
        "native Lua payload exceeds {MAX_SAVE_BYTES} bytes"
    );
    let mut cursor = Cursor::new(bytes.strip_suffix(&[0]).unwrap_or(bytes));
    let mut probe = cursor;
    if probe.word() == Some(b"return") {
        cursor = probe;
    }
    let value = cursor.value()?;
    cursor.eat(b";");
    ensure!(cursor.done(), "unexpected trailing Lua data");
    Ok(value)
}

/// Parse a Klei DataDumper Lua value or `return <value>` chunk into JSON without evaluating Lua.
pub fn parse_lua_json(bytes: &[u8]) -> Result<Value> {
    let mut budget = lua::MAX_VALUES;
    lua::json_value(lua_value(bytes)?, &mut budget)
}

/// Extract named fields from a Lua table or `return {…}` without decoding unrelated values.
pub fn extract_table_fields<'a, const N: usize>(
    table: &'a [u8],
    names: [&str; N],
) -> Result<[Option<&'a [u8]>; N]> {
    let mut budget = lua::MAX_VALUES;
    lua::fields(lua_value(table)?, names, &mut budget)
}

fn entity_records<'a>(raw: &'a [u8], budget: &mut usize) -> Result<Vec<(i64, &'a [u8])>> {
    let mut records = Vec::new();
    lua::projected(raw, budget, |key, record, _| {
        let index = key.index()?;
        ensure!(index > 0, "invalid prefab instance index");
        ensure!(record.starts_with(b"{"), "expected an entity table");
        records.push((index, record));
        Ok(())
    })?;
    records.sort_unstable_by_key(|&(index, _)| index);
    for &[(index, _), (next, _)] in records.array_windows() {
        ensure!(index != next, "duplicate prefab instance index {index}");
    }
    Ok(records)
}

/// Count entries in one `ents.<prefab>` raw Lua slice and collect up to `limit` records.
pub fn inspect_entity_group(
    raw: &[u8],
    include_data: bool,
    limit: usize,
) -> Result<RawEntityGroup> {
    let mut budget = lua::MAX_VALUES;
    let entries = entity_records(raw, &mut budget)?;
    let count = entries.len();
    let mut records = Vec::with_capacity(count.min(limit));
    for (_, record) in entries.into_iter().take(limit) {
        let [x, y, z, id, data] = lua::fields(record, ["x", "y", "z", "id", "data"], &mut budget)?;
        let coord = |raw: Option<&[u8]>| -> Result<Option<f64>> {
            raw.filter(|v| *v != b"nil")
                .map(|v| lua::number(v)?.as_f64())
                .transpose()
        };
        let id = id
            .filter(|v| *v != b"nil")
            .map(|v| lua::number(v)?.integer::<u64>())
            .transpose()
            .context("invalid entity ID")?;
        let data = if include_data {
            data.filter(|v| *v != b"nil")
                .map(|v| lua::json_value(v, &mut budget))
                .transpose()
                .context("invalid entity data")?
        } else {
            None
        };
        records.push(RawEntity {
            id,
            x: coord(x).context("invalid entity x")?,
            y: coord(y).context("invalid entity y")?,
            z: coord(z).context("invalid entity z")?,
            data,
        });
    }
    Ok(RawEntityGroup { count, records })
}

fn sections<'a>(
    bytes: &'a [u8],
    prefabs: Option<&BTreeSet<String>>,
    budget: &mut usize,
) -> Result<WorldSections<'a>> {
    ensure!(
        bytes.len() <= MAX_SAVE_BYTES,
        "native world exceeds {MAX_SAVE_BYTES} bytes"
    );
    let mut collect = |groups: &mut BTreeMap<String, &'a [u8]>,
                       key: Cow<'_, str>,
                       raw: &'a [u8],
                       requested: Option<&BTreeSet<String>>| {
        if requested.is_none_or(|names| names.contains(key.as_ref())) {
            world::take_budget(budget, 1)?;
            ensure!(
                !groups.contains_key(key.as_ref()),
                "duplicate world group {key}"
            );
            groups.insert(key.into_owned(), raw);
        }
        Ok(())
    };
    let mut cursor = Cursor::new(bytes.strip_suffix(&[0]).unwrap_or(bytes));
    let mut literal = cursor;
    let mut result = WorldSections::default();
    if literal.next_word()? == b"return" {
        let root = literal.value()?;
        literal.eat(b";");
        ensure!(literal.done(), "unexpected code after world literal");
        lua::table(root, |key, raw| {
            let name = key.name()?;
            if name == "ents" {
                ensure!(result.entities.is_none(), "duplicate world group ents");
                let groups = result.entities.insert(BTreeMap::new());
                if prefabs.is_none_or(|p| !p.is_empty()) {
                    lua::table(raw, |key, value| {
                        collect(groups, key.name()?, value, prefabs)
                    })?;
                }
            } else {
                collect(&mut result.groups, name, raw, None)?;
            }
            Ok(())
        })?;
        return Ok(result);
    }
    for variable in [b"savedata".as_slice(), b"tablefunctions"] {
        cursor.keyword(b"local")?;
        cursor.keyword(variable)?;
        cursor.need(b"=")?;
        cursor.need(b"{")?;
        cursor.need(b"}")?;
        cursor.eat(b";");
    }

    loop {
        match cursor.next_word()? {
            b"return" => {
                cursor.keyword(b"savedata")?;
                cursor.eat(b";");
                ensure!(cursor.done(), "unexpected data after return savedata");
                return Ok(result);
            }
            b"savedata" => {
                let name = cursor.string_index()?;
                ensure!(
                    name == "ents" && result.entities.is_none(),
                    "unexpected native group initializer"
                );
                cursor.need(b"=")?;
                cursor.need(b"{")?;
                cursor.need(b"}")?;
                result.entities = Some(BTreeMap::new());
            }
            b"tablefunctions" => {
                let function = cursor.string_index()?;
                cursor.need(b"=")?;
                cursor.keyword(b"function")?;
                cursor.need(b"(")?;
                cursor.need(b")")?;
                cursor.keyword(b"return")?;
                let body = cursor.value().with_context(|| format!("read {function}"))?;
                cursor.keyword(b"end")?;
                cursor.eat(b";");
                cursor.keyword(b"savedata")?;
                let group = cursor.string_index()?;
                let prefab = if group == "ents" {
                    Some(cursor.string_index()?)
                } else {
                    None
                };
                cursor.need(b"=")?;
                cursor.keyword(b"tablefunctions")?;
                ensure!(
                    cursor.string_index()? == function,
                    "native group calls a different function"
                );
                cursor.need(b"(")?;
                cursor.need(b")")?;

                if let Some(name) = prefab {
                    let groups = result
                        .entities
                        .as_mut()
                        .context("native entity table was not initialized")?;
                    collect(groups, name, body, prefabs)?;
                } else {
                    collect(&mut result.groups, group, body, None)?;
                }
            }
            _ => bail!("unexpected statement in native world file"),
        }
        cursor.eat(b";");
    }
}

/// Decode the requested fields without executing the Lua in the snapshot.
pub fn decode(bytes: &[u8], fields: &MapFields) -> Result<MapView> {
    project(bytes, fields, lua::MAX_VALUES)
}

/// Check the native envelope, terrain and original session before installing a save.
/// Old saves can omit the version and go through the game's upgrade path.
pub fn validate_save(bytes: &[u8], session: &str) -> Result<Option<f64>> {
    let mut budget = lua::MAX_VALUES;
    let saved = sections(bytes, None, &mut budget).context("read native world envelope")?;
    check_load(&saved, budget, Some(session))
}

fn check_load(
    saved: &WorldSections<'_>,
    mut budget: usize,
    session: Option<&str>,
) -> Result<Option<f64>> {
    let meta = saved.groups.get("meta").context("missing world metadata")?;
    let meta = lua::named_table(meta, &mut budget).context("world metadata")?;
    let version = meta
        .get("saveversion")
        .map(|v| lua::number(v)?.as_f64())
        .transpose()
        .context("invalid meta.saveversion")?;

    // DoInitGame reads these fields before applying the shard's overrides.
    let map = saved
        .groups
        .get("map")
        .context("missing native map table")?;
    let map = lua::named_table(map, &mut budget).context("read map fields")?;
    let prefab = map.get("prefab").context("missing map.prefab")?;
    ensure!(!lua::string(prefab)?.is_empty(), "empty map.prefab");
    let persist = has_data(map.get("persistdata").copied()).context("map.persistdata")?;
    for name in ["world_network", "shard_network"] {
        if let Some(&raw) = saved.groups.get(name)
            && raw != b"nil"
        {
            let [data] = lua::fields(raw, ["persistdata"], &mut budget).context(name)?;
            has_data(data).with_context(|| format!("{name}.persistdata"))?;
        }
    }
    if let Some(&raw) = map.get("roads")
        && !matches!(raw, b"nil" | b"false")
    {
        roads(raw, &mut budget).context("map.roads")?;
    }
    // Upgrade 1 supplies missing overrides for pre-versioned persistent maps.
    let legacy = version.unwrap_or_default() < 1.0 && persist;
    check_topology(
        map.get("topology").context("missing map.topology")?,
        legacy,
        &mut budget,
    )?;

    // A generated world decodes its grids in full. A restore can discard each grid immediately.
    if let Some(session) = session {
        ensure!(
            origin(meta, &mut budget)?.session.as_deref() == Some(session),
            "world metadata disagrees with session {session}"
        );
        let cells = terrain(&map, &mut budget)?.tiles.len();
        for name in GridLayer::ALL.map(GridLayer::as_str) {
            if let Some(raw) = map.get(name) {
                grid(raw, cells).with_context(|| format!("map.{name}"))?;
            }
        }
    } else {
        tile_names(&map, &mut budget)?;
    }

    // ipairs stops at the first hole. Keep Mod data opaque and never allocate by supplied index.
    for (prefab, group) in saved
        .entities
        .as_ref()
        .context("missing native entity table")?
    {
        ensure!(!prefab.is_empty(), "empty prefab name");
        let records =
            entity_records(group, &mut budget).with_context(|| format!("ents.{prefab}"))?;
        for (expected, (index, value)) in (1..).zip(records) {
            ensure!(index == expected, "invalid entity indices in ents.{prefab}");
            let [data] = lua::fields(value, ["data"], &mut budget)
                .with_context(|| format!("ents.{prefab}"))?;
            has_data(data).with_context(|| format!("ents.{prefab} record {index}.data"))?;
        }
    }
    Ok(version)
}

// SetPersistData iterates any non-nil value, including false.
fn has_data(raw: Option<&[u8]>) -> Result<bool> {
    match raw {
        None | Some(b"nil") => Ok(false),
        Some([b'{', ..]) => Ok(true),
        _ => bail!("expected a persistent data table"),
    }
}

fn check_topology(raw: &[u8], legacy: bool, budget: &mut usize) -> Result<()> {
    let topology = lua::named_table(raw, budget)?;
    let level = topology
        .get("level_type")
        .context("missing topology.level_type")?;
    ensure!(!lua::string(level)?.is_empty(), "empty topology.level_type");
    for key in ["colours", "overrides"] {
        let value = topology.get(key);
        ensure!(
            value.is_some_and(|v| v.starts_with(b"{"))
                || (legacy && key == "overrides" && value.is_none()),
            "missing or invalid topology.{key}"
        );
    }
    for name in ["ids", "nodes", "edges"] {
        let list = topology
            .get(name)
            .with_context(|| format!("missing topology.{name}"))?;
        lua::projected(list, budget, |key, value, _| {
            if matches!(key, WorldKey::Index(1..)) {
                if name == "ids" {
                    lua::string(value)?;
                } else {
                    ensure!(value.starts_with(b"{"), "expected a table");
                }
            }
            Ok(())
        })
        .with_context(|| format!("topology.{name}"))?;
    }
    Ok(())
}

fn origin(meta: lua::Fields<'_>, budget: &mut usize) -> Result<MapOrigin> {
    let mut origin = MapOrigin::default();
    for (name, raw) in meta {
        origin
            .read_native_field(&name, || lua::json_value(raw, budget))
            .context("world metadata")?;
    }
    Ok(origin)
}

fn terrain(map: &lua::Fields<'_>, budget: &mut usize) -> Result<MapView> {
    let dimension = |key: &str| -> Result<u32> {
        let raw = map.get(key).with_context(|| format!("missing map.{key}"))?;
        lua::number(raw)?.dimension(key)
    };
    let width = dimension("width")?;
    let height = dimension("height")?;
    let cells = (width as usize)
        .checked_mul(height as usize)
        .context("map area overflow")?;
    let tiles = grid(map.get("tiles").context("missing map.tiles")?, cells).context("map.tiles")?;
    Ok(MapView {
        width,
        height,
        tiles,
        tile_names: tile_names(map, budget)?,
        ..MapView::default()
    })
}

fn tile_names(map: &lua::Fields<'_>, budget: &mut usize) -> Result<BTreeMap<u16, String>> {
    let mut tile_names = BTreeMap::new();
    if let Some(raw) = map.get("world_tile_map") {
        for (name, id) in lua::named_table(raw, budget).context("map.world_tile_map")? {
            let id = lua::number(id)
                .and_then(|n| n.integer())
                .context("invalid tile ID in map.world_tile_map")?;
            record_tile_name(&mut tile_names, id, &name);
        }
    }

    Ok(tile_names)
}

fn project(bytes: &[u8], requested: &MapFields, mut budget: usize) -> Result<MapView> {
    let fields = requested.for_view();
    let sections = sections(bytes, Some(&fields.prefabs), &mut budget)
        .context("read native world envelope")?;
    let map = lua::named_table(
        sections.groups.get("map").context("world is missing map")?,
        &mut budget,
    )
    .context("read map fields")?;
    let mut view = terrain(&map, &mut budget)?;
    let cells = view.tiles.len();
    for layer in GridLayer::ALL {
        let name = layer.as_str();
        let contents = selected(
            fields.grids.contains(&layer),
            map.get(name).copied(),
            |value| grid(value, cells),
        )
        .with_context(|| format!("map.{name}"))?;
        view.grids.insert(layer, contents);
    }
    let road_data = map
        .get("roads")
        .copied()
        .filter(|raw| !matches!(*raw, b"nil" | b"false"));
    view.roads =
        selected(fields.roads, road_data, |raw| roads(raw, &mut budget)).context("map.roads")?;
    view.topology = selected(fields.topology, map.get("topology").copied(), |raw| {
        lua::json_table(raw, &mut budget)
    })
    .context("map.topology")?;
    if matches!(
        view.grids.get(&GridLayer::NodeIdTileMap),
        Some(Layer::Present(_))
    ) {
        if let Layer::Present(topology) = &view.topology {
            ensure!(
                topology
                    .get("ids")
                    .is_none_or(|ids| ids.is_array() || ids.is_object()),
                "map.topology.ids must be a Lua table"
            );
        } else if let Some(raw) = map.get("topology") {
            let [ids] = lua::fields(raw, ["ids"], &mut budget).context("map.topology.ids")?;
            view.grid_node_ids = ids
                .map(|raw| lua::json_table(raw, &mut budget))
                .transpose()
                .context("map.topology.ids")?;
        }
    }
    view.adjacency = selected(fields.adjacency, map.get("adj").copied(), |raw| {
        lua::json_table(raw, &mut budget)
    })
    .context("map.adj")?;
    for name in &fields.prefabs {
        let group = match &sections.entities {
            Some(groups) => Layer::Present(match groups.get(name) {
                Some(raw) => {
                    entities_in(raw, &mut budget).with_context(|| format!("ents.{name}"))?
                }
                None => Vec::new(),
            }),
            None => Layer::Missing,
        };
        view.entities.insert(name.clone(), group);
    }
    if let Some(meta) = sections.groups.get("meta") {
        let meta = lua::named_table(meta, &mut budget).context("world metadata")?;
        view.origin = origin(meta, &mut budget)?;
    }
    if fields.want_hermit_island() {
        view.hermit_island = match &view.topology {
            Layer::Present(topology) => hermit_island(topology),
            _ => map
                .get("topology")
                .and_then(|raw| read_hermit_island(raw, view.grid_node_ids.as_ref(), &mut budget)),
        };
    }
    Ok(view)
}

fn hermit_index(ids: &Value) -> Option<usize> {
    if let Some(ids) = ids.as_array() {
        return Some(ids.iter().position(|id| id == HERMIT_ISLAND)? + 1);
    }
    let (key, _) = ids
        .as_object()?
        .iter()
        .find(|(_, id)| *id == HERMIT_ISLAND)?;
    key.parse().ok()
}

fn hermit_island(topology: &Value) -> Option<[f64; 2]> {
    let index = hermit_index(&topology["ids"])?;
    let nodes = &topology["nodes"];
    let node = if nodes.is_array() {
        nodes.get(index.checked_sub(1)?)?
    } else {
        nodes.get(index.to_string())?
    };
    Some([node["x"].as_f64()?, node["y"].as_f64()?])
}

// A marker alone must not require a well-formed or fully decoded topology.
fn read_hermit_island(
    raw: &[u8],
    grid_ids: Option<&Value>,
    budget: &mut usize,
) -> Option<[f64; 2]> {
    let mut island = match grid_ids {
        Some(ids) => Some(WorldKey::Index(hermit_index(ids)?.try_into().ok()?)),
        None => None,
    };
    let [ids, nodes] = lua::fields(raw, ["ids", "nodes"], budget).ok()?;
    if island.is_none() {
        lua::projected(ids?, budget, |key, raw, _| {
            if matches!(key, WorldKey::Index(1..))
                && lua::string(raw).is_ok_and(|id| id == HERMIT_ISLAND)
            {
                ensure!(island.replace(key).is_none(), "duplicate island ID");
            }
            Ok(())
        })
        .ok()?;
    }
    let island = island?;
    let mut node = None;
    lua::projected(nodes?, budget, |key, raw, _| {
        if key == island {
            ensure!(node.replace(raw).is_none(), "duplicate island node");
        }
        Ok(())
    })
    .ok()?;
    let [x, y] = lua::fields(node?, ["x", "y"], budget).ok()?;
    Some([
        lua::number(x?).ok()?.as_f64().ok()?,
        lua::number(y?).ok()?.as_f64().ok()?,
    ])
}

fn selected<S, T>(
    requested: bool,
    raw: Option<S>,
    read: impl FnOnce(S) -> Result<T>,
) -> Result<Layer<T>> {
    match (requested, raw) {
        (false, _) => Ok(Layer::NotRequested),
        (true, None) => Ok(Layer::Missing),
        (true, Some(raw)) => Ok(Layer::Present(read(raw)?)),
    }
}

const GRID_HEADER: &[u8] = b"VRSN\0\x01\0\0\0";
// The nine-byte header ends on a Base64 block boundary.
const GRID_HEADER_B64: &str = "VlJTTgABAAAA";

fn grid(raw: &[u8], cells: usize) -> Result<Vec<u16>> {
    let quote = raw.first().context("missing grid string")?;
    ensure!(
        matches!(quote, b'\'' | b'"') && raw.len() >= 2 && raw.last() == Some(quote),
        "expected a base64 grid string"
    );
    decode_grid(&raw[1..raw.len() - 1], cells)
}

fn decode_grid(encoded: &[u8], cells: usize) -> Result<Vec<u16>> {
    let len = cells
        .checked_mul(2)
        .and_then(|v| v.checked_add(GRID_HEADER.len()))
        .context("grid size overflow")?;
    ensure!(
        len <= MAX_SAVE_BYTES,
        "map dimensions exceed the world file limit"
    );
    ensure!(
        encoded.len() == len.div_ceil(3) * 4,
        "encoded grid length does not match dimensions"
    );
    let data = encoded
        .strip_prefix(GRID_HEADER_B64.as_bytes())
        .context("unsupported grid header")?;
    let mut values = vec![0u16; cells];
    let bytes = bytemuck::cast_slice_mut(&mut values);
    let size_matches = match STANDARD.decode_slice(data, bytes) {
        Ok(written) => written == bytes.len(),
        Err(DecodeSliceError::OutputSliceTooSmall) => false,
        Err(DecodeSliceError::DecodeError(err)) => return Err(err).context("invalid base64 grid"),
    };
    ensure!(
        size_matches,
        "decoded grid length does not match dimensions"
    );
    #[cfg(target_endian = "big")]
    for value in &mut values {
        *value = u16::from_le(*value);
    }
    Ok(values)
}

fn roads(raw: &[u8], budget: &mut usize) -> Result<BTreeMap<u32, Road>> {
    let mut roads = BTreeMap::new();
    lua::projected(raw, budget, |key, raw, budget| {
        let index = u32::try_from(key.index()?).context("invalid road index")?;
        ensure!(index > 0, "road index must be positive");
        let mut weight = None;
        let mut points = BTreeMap::new();
        lua::projected(raw, budget, |key, value, budget| {
            let i = key.index()?;
            match i {
                1 => ensure!(
                    weight.replace(lua::number(value)?.as_f64()?).is_none(),
                    "duplicate road weight"
                ),
                2.. => {
                    let mut coords = [None; 2];
                    lua::projected(value, budget, |key, v, _| {
                        let slot = match key.index()? {
                            1 => &mut coords[0],
                            2 => &mut coords[1],
                            _ => bail!("unexpected road coordinate"),
                        };
                        ensure!(
                            slot.replace(lua::number(v)?.as_f64()?).is_none(),
                            "duplicate road coordinate"
                        );
                        Ok(())
                    })?;
                    let point = [
                        coords[0].context("missing road x")?,
                        coords[1].context("missing road z")?,
                    ];
                    ensure!(
                        points.insert(i, point).is_none(),
                        "duplicate road control point {i}"
                    );
                }
                _ => bail!("invalid road control point index"),
            }
            Ok(())
        })?;
        let road = Road {
            weight: weight.context("missing road weight")?,
            points: points.into_values().collect(),
        };
        ensure!(
            roads.insert(index, road).is_none(),
            "duplicate road index {index}"
        );
        Ok(())
    })?;
    Ok(roads)
}

fn entities_in(raw: &[u8], budget: &mut usize) -> Result<Vec<MapEntity>> {
    let records = entity_records(raw, budget)?;
    let mut group = Vec::with_capacity(records.len());
    for (_, record) in records {
        let [x, z, id, mut target] = lua::fields(record, ["x", "z", "id", "data"], budget)?;
        for name in ["teleporter", "target"] {
            target = target.filter(|v| *v != b"nil");
            if let Some(table) = target {
                [target] = lua::fields(table, [name], budget)?;
            }
        }
        let integer = |raw| lua::number(raw)?.integer();
        group.push(MapEntity {
            x: lua::number(x.context("missing entity x")?)?.as_f64()?,
            z: lua::number(z.context("missing entity z")?)?.as_f64()?,
            id: id.map(integer).transpose().context("invalid entity ID")?,
            target: target
                .map(integer)
                .transpose()
                .context("invalid teleporter target")?,
        });
    }
    Ok(group)
}
