//! Project a Klei world snapshot into the requested map layers.
mod generation;
mod lua;
#[cfg(test)]
mod tests;
pub(crate) mod world;

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    str,
};

use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::Value;

use crate::{GridLayer, Layer, MapEntity, MapFields, MapOrigin, MapView, Road};
pub use generation::{GenerationDifference, compare_generated};
use lua::Cursor;
pub use lua::Key as WorldKey;
pub use world::{GeneratedWorld, WorldTable, WorldValue};

/// Limit for one native world file, including its entity groups and encoded rasters.
pub const MAX_SAVE_BYTES: usize = 128 * 1024 * 1024;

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

#[derive(Default)]
struct Sections<'a> {
    groups: BTreeMap<String, &'a [u8]>,
    entities: Option<BTreeMap<String, &'a [u8]>>,
}

fn collect<'a>(
    groups: &mut BTreeMap<String, &'a [u8]>,
    key: Cow<'_, str>,
    raw: &'a [u8],
    requested: Option<&BTreeSet<String>>,
) -> Result<()> {
    if requested.is_none_or(|names| names.contains(key.as_ref())) {
        ensure!(
            !groups.contains_key(key.as_ref()),
            "duplicate world group {key}"
        );
        groups.insert(key.into_owned(), raw);
    }
    Ok(())
}

fn sections<'a>(bytes: &'a [u8], prefabs: Option<&BTreeSet<String>>) -> Result<Sections<'a>> {
    ensure!(
        bytes.len() <= MAX_SAVE_BYTES,
        "native world exceeds {MAX_SAVE_BYTES} bytes"
    );
    let mut cursor = Cursor::new(bytes.strip_suffix(&[0]).unwrap_or(bytes));
    let mut literal = cursor;
    let mut result = Sections::default();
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
    let sections = sections(bytes, Some(&fields.prefabs)).context("read native world envelope")?;
    let mut map = BTreeMap::new();
    lua::named(
        sections.groups.get("map").context("world is missing map")?,
        |name, value| {
            map.insert(name.to_owned(), value);
            Ok(())
        },
    )
    .context("read map fields")?;
    let dimension = |key: &str| -> Result<u32> {
        let raw = map.get(key).with_context(|| format!("missing map.{key}"))?;
        let value: u32 = str::from_utf8(raw)?
            .parse()
            .with_context(|| format!("invalid map.{key}"))?;
        ensure!(value > 0, "map.{key} must be positive");
        Ok(value)
    };
    let width = dimension("width")?;
    let height = dimension("height")?;
    let cells = (width as usize)
        .checked_mul(height as usize)
        .context("map area overflow")?;
    let tiles = grid(map.get("tiles").context("missing map.tiles")?, cells).context("map.tiles")?;
    let mut tile_names = BTreeMap::new();
    if let Some(raw) = map.get("world_tile_map") {
        lua::named(raw, |name, id| {
            let id = str::from_utf8(id)?
                .parse::<u16>()
                .context("invalid tile ID")?;
            record_tile_name(&mut tile_names, id, name);
            Ok(())
        })
        .context("map.world_tile_map")?;
    }

    let mut grids = BTreeMap::new();
    for layer in [
        GridLayer::TileData,
        GridLayer::Nav,
        GridLayer::NodeIdTileMap,
    ] {
        let name = layer.as_str();
        let contents = selected(
            fields.grids.contains(&layer),
            map.get(name).copied(),
            |value| grid(value, cells),
        )
        .with_context(|| format!("map.{name}"))?;
        grids.insert(layer, contents);
    }
    let roads = selected(fields.roads, map.get("roads").copied(), roads).context("map.roads")?;
    let topology = selected(
        fields.topology,
        map.get("topology").copied(),
        lua::json_table,
    )
    .context("map.topology")?;
    let mut grid_node_ids = None;
    if !fields.topology
        && matches!(
            grids.get(&GridLayer::NodeIdTileMap),
            Some(Layer::Present(_))
        )
        && let Some(raw) = map.get("topology").filter(|raw| raw.starts_with(b"{"))
    {
        lua::named(raw, |key, value| {
            if key == "ids" && value.starts_with(b"{") {
                grid_node_ids = Some(lua::json_table(value)?);
            }
            Ok(())
        })
        .context("map.topology.ids")?;
    }
    let adjacency =
        selected(fields.adjacency, map.get("adj").copied(), lua::json_table).context("map.adj")?;
    let mut entities = BTreeMap::new();
    for name in &fields.prefabs {
        let group = match &sections.entities {
            Some(groups) => Layer::Present(match groups.get(name) {
                Some(raw) => entities_in(raw).with_context(|| format!("ents.{name}"))?,
                None => Vec::new(),
            }),
            None => Layer::Missing,
        };
        entities.insert(name.clone(), group);
    }
    let mut origin = MapOrigin::default();
    if let Some(meta) = sections.groups.get("meta") {
        lua::named(meta, |name, raw| {
            origin.read_native_field(name, || lua::json(raw))
        })
        .context("world metadata")?;
    }
    Ok(MapView {
        width,
        height,
        tiles,
        tile_names,
        origin,
        roads,
        grids,
        grid_node_ids,
        topology,
        adjacency,
        entities,
    })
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
    let bytes = STANDARD.decode(encoded).context("invalid base64 grid")?;
    ensure!(
        bytes.len() == len,
        "decoded grid length does not match dimensions"
    );
    let data = bytes
        .strip_prefix(GRID_HEADER)
        .context("unsupported grid header")?;
    crate::codec::read_cells(data)
}

fn roads(raw: &[u8]) -> Result<BTreeMap<u32, Road>> {
    let mut roads = BTreeMap::new();
    lua::table(raw, |key, raw| {
        let index = u32::try_from(key.index()?).context("invalid road index")?;
        ensure!(index > 0, "road index must be positive");
        let mut weight = None;
        let mut points = BTreeMap::new();
        lua::table(raw, |key, value| {
            let i = key.index()?;
            match i {
                1 => weight = Some(lua::number(value)?),
                2.. => {
                    let mut coords = [None; 2];
                    lua::table(value, |key, v| {
                        match key.index()? {
                            1 => coords[0] = Some(lua::number(v)?),
                            2 => coords[1] = Some(lua::number(v)?),
                            _ => bail!("unexpected road coordinate"),
                        }
                        Ok(())
                    })?;
                    points.insert(
                        i,
                        [
                            coords[0].context("missing road x")?,
                            coords[1].context("missing road z")?,
                        ],
                    );
                }
                _ => bail!("invalid road control point index"),
            }
            Ok(())
        })?;
        roads.insert(
            index,
            Road {
                weight: weight.context("missing road weight")?,
                points: points.into_values().collect(),
            },
        );
        Ok(())
    })?;
    Ok(roads)
}

fn entities_in(raw: &[u8]) -> Result<Vec<MapEntity>> {
    let mut group = BTreeMap::new();
    lua::table(raw, |key, record| {
        let index = key.index()?;
        ensure!(index > 0, "invalid prefab instance index");
        let (mut x, mut z, mut id, mut target) = (None, None, None, None);
        lua::named(record, |key, value| {
            match key {
                "x" => x = Some(lua::number(value)?),
                "z" => z = Some(lua::number(value)?),
                "id" => {
                    id = Some(
                        str::from_utf8(value)?
                            .parse()
                            .context("invalid entity ID")?,
                    )
                }
                "data" => lua::named(value, |key, value| {
                    if key == "teleporter" {
                        lua::named(value, |key, value| {
                            if key == "target" {
                                target = Some(
                                    str::from_utf8(value)?
                                        .parse()
                                        .context("invalid teleporter target")?,
                                );
                            }
                            Ok(())
                        })?;
                    }
                    Ok(())
                })?,
                _ => {}
            }
            Ok(())
        })?;
        group.insert(
            index,
            MapEntity {
                x: x.context("missing entity x")?,
                z: z.context("missing entity z")?,
                id,
                target,
            },
        );
        Ok(())
    })?;
    Ok(group.into_values().collect())
}
