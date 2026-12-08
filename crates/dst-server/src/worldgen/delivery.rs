use std::{
    borrow::Cow,
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use dst_worldgen::{GeneratedWorld, WorldKey, WorldValue, vanilla::VanillaWorld};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::{VanillaRoom, VanillaShard};
use crate::{files::publish_new_tree, lua, maps::SnapshotRef};

const INITIAL_SIDECAR: &[u8] = b"return {clock={},seasons={}}\0";

/// Optional destinations and cancellation for generation and publication.
#[derive(Clone, Copy, Default)]
pub struct GenerationOutput<'a> {
    pub snapshots: Option<&'a Path>,
    pub playable: Option<&'a Path>,
    pub cancel: Option<&'a CancellationToken>,
}

impl GenerationOutput<'_> {
    pub(super) fn preflight(self, source: Option<&VanillaRoom>) -> Result<()> {
        self.check()?;
        check_destinations(self.snapshots, self.playable, None)?;
        if self.playable.is_none() {
            return Ok(());
        }
        let room = source.context("provide a source configuration to publish a playable room")?;
        // Stock cave entrances match the secondary's advertised name exactly.
        if let [_, cave] = room.shards() {
            ensure!(
                cave.advertised_name.as_deref() == Some("Caves"),
                "stock cave entrances require [SHARD] name = Caves in {}/server.ini",
                cave.name
            );
        }
        Ok(())
    }

    pub(super) fn check(self) -> Result<()> {
        ensure!(
            !self.cancel.is_some_and(CancellationToken::is_cancelled),
            "world generation cancelled"
        );
        Ok(())
    }

    pub(super) fn keeps_world(self) -> bool {
        self.snapshots.is_some() || self.playable.is_some()
    }
}

fn check_destination(path: &Path) -> Result<PathBuf> {
    let absolute = std::path::absolute(path)?;
    let mut current = PathBuf::new();
    for part in absolute.components() {
        ensure!(
            part != Component::ParentDir,
            "room directory cannot contain parent traversal"
        );
        current.push(part);
        match current.symlink_metadata() {
            Ok(_) if current == absolute => bail!("output already exists: {}", path.display()),
            Ok(metadata) => ensure!(
                metadata.is_dir(),
                "output parent must be a directory without symlinks: {}",
                current.display()
            ),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("inspect {}", current.display()));
            }
        }
    }
    Ok(absolute)
}

pub(crate) fn check_destinations(
    snapshots: Option<&Path>,
    playable: Option<&Path>,
    maps: Option<&Path>,
) -> Result<()> {
    let mut checked: Vec<(&str, PathBuf)> = Vec::new();
    for (name, path) in [
        ("snapshot", snapshots),
        ("playable", playable),
        ("map", maps),
    ] {
        let Some(path) = path else { continue };
        let path = check_destination(path)?;
        for (other, previous) in &checked {
            ensure!(
                !path.starts_with(previous) && !previous.starts_with(&path),
                "{other} and {name} outputs must be separate directories"
            );
        }
        checked.push((name, path));
    }
    Ok(())
}

pub(super) struct InitialShard<'a> {
    pub(super) selected: SnapshotRef,
    world_file: PathBuf,
    world: Cow<'a, [u8]>,
    level: Option<&'a Value>,
}

pub(super) enum WorldSource<'bytes, 'record> {
    Bytes(&'bytes [u8]),
    Generated(&'record VanillaWorld),
}

fn field<'a, 'data>(
    table: Option<&'a WorldValue<'data>>,
    name: &'static str,
) -> Option<&'a WorldValue<'data>> {
    let WorldValue::Table(table) = table? else {
        return None;
    };
    table.get(&WorldKey::Name(name.into()))
}

struct WorldFacts<'a> {
    session: Option<&'a str>,
    build: Option<&'a str>,
    prefab: Option<&'a str>,
    before_gameplay: bool,
    populated: bool,
}

impl WorldFacts<'_> {
    fn validate(&self, selected: &SnapshotRef, prefab: &str) -> Result<()> {
        let name = &selected.shard;
        let build = dst_worldgen::vanilla::GAME_BUILD.to_string();
        for (key, actual, expected) in [
            (
                "session_identifier",
                self.session,
                selected.session.as_str(),
            ),
            ("build_version", self.build, build.as_str()),
            ("prefab", self.prefab, prefab),
        ] {
            ensure!(
                actual == Some(expected),
                "{name} snapshot does not match {key} {expected:?}"
            );
        }
        ensure!(
            self.before_gameplay,
            "{name} needs a generation snapshot from before gameplay"
        );
        ensure!(self.populated, "{name} needs a fully populated native map");
        Ok(())
    }
}

fn str_field<'a>(table: Option<&'a WorldValue<'_>>, key: &'static str) -> Option<&'a str> {
    match field(table, key) {
        Some(WorldValue::String(value)) => Some(value.as_ref()),
        _ => None,
    }
}

fn has_entity(group: &WorldValue<'_>) -> bool {
    let WorldValue::Table(entries) = group else {
        return false;
    };
    entries
        .values()
        .any(|value| matches!(value, WorldValue::Table(fields) if !fields.is_empty()))
}

impl<'a> InitialShard<'a> {
    pub(super) fn new(
        shard: Option<&'a VanillaShard>,
        session: &str,
        input: WorldSource<'a, '_>,
    ) -> Result<Self> {
        let name = shard.map_or("Master", |s| s.name.as_str());
        let prefab = match shard {
            Some(s) => s.level["location"]
                .as_str()
                .context("missing generated level location")?,
            None => "forest",
        };
        let selected = SnapshotRef {
            shard: name.into(),
            session: session.into(),
            snapshot: 2,
        };
        let world_file = selected.world_file()?;
        let world = match input {
            WorldSource::Generated(world) => {
                WorldFacts {
                    session: world.meta().session_identifier.as_deref(),
                    build: Some(&world.meta().build_version),
                    prefab: Some(world.prefab()),
                    // InitialWorldNetwork always has persistdata and no clock.
                    before_gameplay: true,
                    populated: world.has_entities() && world.has_complete_grids(),
                }
                .validate(&selected, prefab)?;
                Cow::Owned(world.to_bytes()?)
            }
            WorldSource::Bytes(bytes) => {
                let decoded = GeneratedWorld::from_snapshot(bytes)?;
                let fields = &decoded.fields;
                let meta = fields.get("meta");
                let map = fields.get("map");
                let network = field(fields.get("world_network"), "persistdata");
                WorldFacts {
                    session: str_field(meta, "session_identifier"),
                    build: str_field(meta, "build_version"),
                    prefab: str_field(map, "prefab"),
                    before_gameplay: matches!(network, Some(WorldValue::Table(_)))
                        && field(network, "clock").is_none(),
                    populated: decoded.entities.values().any(has_entity)
                        && ["tiles", "tiledata", "nav", "nodeidtilemap"]
                            .iter()
                            .all(|key| matches!(field(map, key), Some(WorldValue::Grid(_)))),
                }
                .validate(&selected, prefab)?;
                Cow::Borrowed(bytes)
            }
        };
        Ok(Self {
            selected,
            world_file,
            world,
            level: shard.map(|s| &s.level),
        })
    }

    fn write_snapshot(&self, root: &Path) -> Result<()> {
        let path = root.join(&self.world_file);
        fs::create_dir_all(path.parent().context("missing snapshot parent")?)?;
        fs::write(&path, self.world.as_ref())?;
        fs::write(path.with_extension("meta"), INITIAL_SIDECAR)?;
        Ok(())
    }

    fn write_playable(&self, root: &Path, encode_user_path: bool, created: u64) -> Result<()> {
        let shard = Path::new(&self.selected.shard);
        self.write_snapshot(root)?;
        let save = root.join(shard).join("save");
        let level = self
            .level
            .context("a playable shard requires resolved level options")?;
        let index = json!({
            "version": 5, "session_id": self.selected.session, "server": {"encode_user_path": encode_user_path},
            "enabled_mods": {}, "world": {"options": level}
        });
        fs::write(
            save.join("shardindex"),
            format!("KLEI     1 return {}\n", lua::render_literal(&index)?),
        )?;
        fs::write(
            save.join("shardindex_time"),
            format!("KLEI     1 return {{created={created},saved={created}}}\n"),
        )?;
        Ok(())
    }
}

pub(super) fn publish(
    source: Option<&VanillaRoom>,
    shards: &[InitialShard<'_>],
    output: GenerationOutput<'_>,
) -> Result<()> {
    ensure!(
        output.keeps_world(),
        "provide a snapshot or playable destination"
    );
    ensure!(
        !shards.is_empty() && shards.len() == source.map_or(1, |room| room.shards().len()),
        "generation must provide exactly one world for every configured shard"
    );
    if let [master, cave] = shards {
        ensure!(
            master.selected.session != cave.selected.session,
            "duplicate generated session {}",
            master.selected.session
        );
    }
    if let Some(path) = output.playable {
        output.check()?;
        let config = &source
            .context("a playable room requires source room configuration")?
            .playable;
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        publish_new_tree(path, |root| {
            // The container mounts this directory before the Agent can populate it.
            fs::create_dir(root.join("mods"))?;
            config
                .inis
                .write(root, shards.iter().map(|s| s.selected.shard.as_str()), None)?;
            for (file, text) in &config.rules {
                fs::write(root.join(file), text)?;
            }
            for shard in shards {
                shard.write_playable(
                    root,
                    config.inis.encode_user_path(&shard.selected.shard),
                    now,
                )?;
            }
            output.check()
        })?;
    }
    if let Some(path) = output.snapshots {
        output.check()?;
        publish_new_tree(path, |root| {
            for shard in shards {
                shard.write_snapshot(root)?;
            }
            output.check()
        })?;
    }
    Ok(())
}

/// Publish the initial #2 for every configured shard in a single new room or snapshot tree.
pub fn deliver_room(
    source: &VanillaRoom,
    worlds: &BTreeMap<String, (String, Vec<u8>)>,
    output: GenerationOutput<'_>,
) -> Result<BTreeMap<String, SnapshotRef>> {
    output.preflight(Some(source))?;
    ensure!(
        worlds.len() == source.shards().len(),
        "generation must provide exactly one world for every configured shard"
    );
    let mut shards = Vec::with_capacity(worlds.len());
    for config in source.shards() {
        output.check()?;
        let (session, world) = worlds
            .get(&config.name)
            .with_context(|| format!("missing generated shard {:?}", config.name))?;
        shards.push(InitialShard::new(
            Some(config),
            session,
            WorldSource::Bytes(world),
        )?);
    }
    publish(Some(source), &shards, output)?;
    Ok(shards
        .into_iter()
        .map(|s| (s.selected.shard.clone(), s.selected))
        .collect())
}

/// Publish a single surface, including raw snapshots generated without a source room.
pub fn deliver_surface(
    source: Option<&VanillaRoom>,
    session: &str,
    world: &[u8],
    output: GenerationOutput<'_>,
) -> Result<SnapshotRef> {
    let config = source.map(VanillaRoom::single_surface).transpose()?;
    output.preflight(source)?;
    let shard = InitialShard::new(config, session, WorldSource::Bytes(world))?;
    publish(source, std::slice::from_ref(&shard), output)?;
    Ok(shard.selected)
}

#[cfg(test)]
#[test]
fn direct_publication_preserves_original_bytes_and_rejects_incomplete_worlds() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let snapshots = temp.path().join("snapshots");
    let output = GenerationOutput {
        snapshots: Some(&snapshots),
        ..Default::default()
    };
    let session = "0123456789ABCDEF";
    let grid = "VlJTTgABAAAAAQI=";
    let mut world = json!({
        "meta": {"session_identifier": session, "saveversion": 5.27, "build_version": dst_worldgen::vanilla::GAME_BUILD.to_string()},
        "map": {
            "width": 1, "height": 1, "prefab": "forest", "topology": {
                "ids": [], "nodes": [], "edges": [], "colours": [], "overrides": {}, "level_type": "SURVIVAL"
            },
            "tiles": grid, "tiledata": grid, "nav": grid, "nodeidtilemap": grid
        },
        "world_network": {"persistdata": {}}, "ents": {"tree": [{"x": 1, "z": 2}], "grass": []}
    });
    let original = crate::files::render_lua_table(&world)?;
    assert!(
        deliver_surface(
            None,
            session,
            original.as_bytes(),
            GenerationOutput::default()
        )
        .is_err()
    );
    for empty in [
        json!([]),
        json!([true]),
        json!([{}]),
        json!([{"x":1}, true]),
    ] {
        let mut invalid = world.clone();
        invalid["ents"]["tree"] = empty;
        let bytes = crate::files::render_lua_table(&invalid)?;
        assert!(deliver_surface(None, session, bytes.as_bytes(), output).is_err());
        assert!(!snapshots.exists());
    }
    world["map"].as_object_mut().unwrap().remove("nav");
    let incomplete = crate::files::render_lua_table(&world)?;
    assert!(deliver_surface(None, session, incomplete.as_bytes(), output).is_err());
    assert!(!snapshots.exists());

    let saved = deliver_surface(None, session, original.as_bytes(), output)?;
    assert_eq!((saved.shard.as_str(), saved.snapshot), ("Master", 2));
    assert_eq!(
        fs::read(snapshots.join(saved.world_file()?))?,
        original.as_bytes()
    );
    Ok(())
}
