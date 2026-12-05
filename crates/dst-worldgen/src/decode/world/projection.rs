//! Project already generated fields without serializing a world or reparsing its Lua.
use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value};

use super::{GeneratedWorld, Key, WorldTable, WorldValue, key, map_dimensions};
use crate::{
    GridLayer, Layer, MapEntity, MapFields, MapOrigin, MapStage, MapView, Road, decode::selected,
};

impl<'a> WorldValue<'a> {
    fn table(self) -> Result<WorldTable<'a>> {
        match self {
            Self::Table(v) => Ok(v),
            _ => bail!("expected a Lua table"),
        }
    }

    fn grid(self) -> Result<Vec<u16>> {
        match self {
            Self::Grid(v) => Ok(v),
            _ => bail!("expected a map grid"),
        }
    }

    fn number(self) -> Result<f64> {
        match self {
            Self::Number(n) if n.is_finite() => Ok(n),
            _ => bail!("expected a finite number"),
        }
    }

    fn unsigned(self) -> Result<u64> {
        let n = self.number()?;
        ensure!(
            n >= 0.0 && n < u64::MAX as f64 && n.fract() == 0.0,
            "expected an unsigned integer"
        );
        Ok(n as u64)
    }

    pub(crate) fn json_table(self) -> Result<Value> {
        ensure!(matches!(self, Self::Table(_)), "expected a Lua table");
        self.json()
    }

    fn json(self) -> Result<Value> {
        Ok(match self {
            Self::Nil => Value::Null,
            Self::Bool(b) => b.into(),
            Self::Number(n) => {
                ensure!(n.is_finite(), "expected a finite Lua number");
                if n.fract() == 0.0 && n >= i64::MIN as f64 && n < i64::MAX as f64 {
                    (n as i64).into()
                } else if n.fract() == 0.0 && n > 0.0 && n < u64::MAX as f64 {
                    (n as u64).into()
                } else {
                    n.into()
                }
            }
            Self::String(s) => s.into_owned().into(),
            Self::Table(table) => {
                if !table.is_empty() && table.keys().zip(1..).all(|(k, i)| *k == Key::Index(i)) {
                    Value::Array(table.into_values().map(Self::json).collect::<Result<_>>()?)
                } else {
                    let mut object = Map::new();
                    for (key, val) in table {
                        let name = match key {
                            Key::Name(name) => name.into_owned(),
                            Key::Index(i) => i.to_string(),
                        };
                        ensure!(
                            object.insert(name, val.json()?).is_none(),
                            "ambiguous numeric and string keys"
                        );
                    }
                    Value::Object(object)
                }
            }
            Self::Grid(_) => bail!("expected a Lua scalar or table"),
        })
    }
}

fn roads(value: WorldValue<'_>) -> Result<BTreeMap<u32, Road>> {
    let mut roads = BTreeMap::new();
    for (index, road) in value.table()? {
        let index = u32::try_from(index.index()?)?;
        ensure!(index > 0, "invalid road index");
        let mut data = road.table()?;
        let weight = data
            .remove(&Key::Index(1))
            .context("missing road weight")?
            .number()?;
        let mut points = Vec::with_capacity(data.len());
        for (idx, pair) in data {
            ensure!(idx.index()? >= 2, "invalid road control point index");
            let mut coords = pair.table()?;
            ensure!(coords.len() == 2, "expected two road coordinates");
            points.push([
                coords
                    .remove(&Key::Index(1))
                    .context("missing road x")?
                    .number()?,
                coords
                    .remove(&Key::Index(2))
                    .context("missing road z")?
                    .number()?,
            ]);
        }
        roads.insert(index, Road { weight, points });
    }
    Ok(roads)
}

fn entities(value: WorldValue<'_>) -> Result<Vec<MapEntity>> {
    let mut entities = Vec::new();
    for (i, record) in value.table()? {
        ensure!(i.index()? > 0, "invalid prefab instance index");
        let mut record = record.table()?;
        let x = record
            .remove(&key("x"))
            .context("missing entity x")?
            .number()?;
        let z = record
            .remove(&key("z"))
            .context("missing entity z")?
            .number()?;
        let id = record
            .remove(&key("id"))
            .map(WorldValue::unsigned)
            .transpose()?;
        let mut target = record.remove(&key("data"));
        for field in ["teleporter", "target"] {
            target = match target {
                Some(v) => v.table()?.remove(&key(field)),
                None => None,
            };
        }
        entities.push(MapEntity {
            x,
            z,
            id,
            target: target.map(WorldValue::unsigned).transpose()?,
        });
    }
    Ok(entities)
}

impl<'a> GeneratedWorld<'a> {
    /// Move the terrain and selected map layers out of complete initial generation data.
    pub fn into_map(mut self, fields: &MapFields) -> Result<MapView> {
        self.validate_entities()?;
        Self::project_fields(self.fields, fields, |name| self.entities.remove(name))
    }

    pub(crate) fn project_fields(
        mut records: BTreeMap<String, WorldValue<'a>>,
        fields: &MapFields,
        mut group: impl FnMut(&str) -> Option<WorldValue<'a>>,
    ) -> Result<MapView> {
        Self::validate_fields(&records)?;
        let mut map = records.remove("map").context("missing map")?.table()?;
        let [width, height] = map_dimensions(&map)?;
        let meta = records.remove("meta").context("missing meta")?.table()?;
        let mut origin = MapOrigin {
            stage: MapStage::AtGeneration,
            ..Default::default()
        };
        for (name, value) in meta {
            if let Key::Name(name) = name {
                origin.read_native_field(&name, || value.json())?;
            }
        }
        let mut tile_names = BTreeMap::new();
        if let Some(names) = map.remove(&key("world_tile_map")) {
            for (label, id) in names.table()? {
                if let Key::Name(name) = label {
                    let id = u16::try_from(id.unsigned()?)?;
                    tile_names
                        .entry(id)
                        .and_modify(|previous: &mut String| {
                            if name.as_ref() < previous.as_str() {
                                *previous = name.to_string();
                            }
                        })
                        .or_insert_with(|| name.into_owned());
                }
            }
        }
        let tiles = map
            .remove(&key("tiles"))
            .context("missing map.tiles")?
            .grid()?;
        let mut grids = BTreeMap::new();
        for layer in [
            GridLayer::TileData,
            GridLayer::Nav,
            GridLayer::NodeIdTileMap,
        ] {
            grids.insert(
                layer,
                selected(
                    fields.grids.contains(&layer),
                    map.remove(&key(layer.as_str())),
                    WorldValue::grid,
                )?,
            );
        }
        let roads = selected(fields.roads, map.remove(&key("roads")), roads)?;
        let mut top = map.remove(&key("topology"));
        let grid_node_ids = if !fields.topology
            && matches!(
                grids.get(&GridLayer::NodeIdTileMap),
                Some(Layer::Present(_))
            )
            && let Some(WorldValue::Table(top)) = &mut top
        {
            top.remove(&key("ids"))
                .map(WorldValue::json_table)
                .transpose()?
        } else {
            None
        };
        let topology = selected(fields.topology, top, WorldValue::json_table)?;
        let adjacency = selected(
            fields.adjacency,
            map.remove(&key("adj")),
            WorldValue::json_table,
        )
        .context("map.adj")?;
        let mut projected = BTreeMap::new();
        for name in &fields.prefabs {
            let group = group(name)
                .map(entities)
                .transpose()
                .with_context(|| format!("ents.{name}"))?
                .unwrap_or_default();
            projected.insert(name.clone(), Layer::Present(group));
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
            entities: projected,
        })
    }
}
