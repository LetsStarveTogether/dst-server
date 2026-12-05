use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, ensure};
use dst_worldgen::{GeneratedWorld, WorldKey, WorldValue, vanilla::VanillaWorldData};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::{VanillaRoom, VanillaSurface, inputs::PlayableConfig};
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
    pub(super) fn preflight(self) -> Result<()> {
        self.check()?;
        check_destinations(self.snapshots, self.playable)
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

pub(super) fn check_destinations(snapshots: Option<&Path>, playable: Option<&Path>) -> Result<()> {
    for path in snapshots.into_iter().chain(playable) {
        ensure!(
            !path.try_exists()?,
            "output already exists: {}",
            path.display()
        );
    }
    if let (Some(a), Some(b)) = (snapshots, playable) {
        let (a, b) = (std::path::absolute(a)?, std::path::absolute(b)?);
        ensure!(
            !a.starts_with(&b) && !b.starts_with(&a),
            "snapshot and playable outputs must be separate directories"
        );
    }
    Ok(())
}

pub(super) struct InitialShard<'a> {
    selected: SnapshotRef,
    world_file: PathBuf,
    world: Cow<'a, [u8]>,
    level: Option<&'a Value>,
}

pub(super) enum WorldSource<'bytes, 'record> {
    Bytes(&'bytes [u8]),
    Generated(&'record VanillaWorldData),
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
    fn validate(&self, name: &str, session: &str, build: &str, prefab: &str) -> Result<()> {
        for (key, actual, expected) in [
            ("session_identifier", self.session, session),
            ("build_version", self.build, build),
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

impl<'a> InitialShard<'a> {
    pub(super) fn new(
        name: &str,
        session: &str,
        input: WorldSource<'a, '_>,
        level: Option<&'a Value>,
        prefab: &str,
    ) -> Result<Self> {
        let selected = SnapshotRef {
            shard: name.into(),
            session: session.into(),
            snapshot: 2,
        };
        let world_file = selected.world_file()?;
        let build = dst_worldgen::vanilla::GAME_BUILD.to_string();
        let world = match input {
            WorldSource::Generated(world) => {
                let persist = world.world_network().get("persistdata");
                WorldFacts {
                    session: world
                        .meta()
                        .get("session_identifier")
                        .and_then(Value::as_str),
                    build: world.meta().get("build_version").and_then(Value::as_str),
                    prefab: Some(world.prefab()),
                    before_gameplay: persist.is_some_and(Value::is_object)
                        && persist.and_then(|v| v.get("clock")).is_none(),
                    populated: world.has_entities() && world.has_complete_grids(),
                }
                .validate(name, session, &build, prefab)?;
                Cow::Owned(world.to_bytes()?)
            }
            WorldSource::Bytes(bytes) => {
                let decoded = GeneratedWorld::from_bytes(bytes)?;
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
                    populated: !decoded.entities.is_empty()
                        && ["tiles", "tiledata", "nav", "nodeidtilemap"]
                            .iter()
                            .all(|key| matches!(field(map, key), Some(WorldValue::Grid(_)))),
                }
                .validate(name, session, &build, prefab)?;
                Cow::Borrowed(bytes)
            }
        };
        Ok(Self {
            selected,
            world_file,
            world,
            level,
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

fn publish(
    source: Option<&PlayableConfig>,
    shards: &[InitialShard<'_>],
    output: GenerationOutput<'_>,
) -> Result<()> {
    if let Some(path) = output.playable {
        output.check()?;
        let source = source.context("a playable room requires source room configuration")?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        publish_new_tree(path, |root| {
            source
                .inis
                .write(root, shards.iter().map(|s| s.selected.shard.as_str()), None)?;
            for (file, text) in &source.rules {
                fs::write(root.join(file), text)?;
            }
            for shard in shards {
                shard.write_playable(
                    root,
                    source.inis.encode_user_path(&shard.selected.shard),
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
    output.preflight()?;
    ensure!(
        !worlds.is_empty() && worlds.len() == source.shards.len(),
        "generation must provide exactly one world for every configured shard"
    );
    let mut shards = Vec::with_capacity(worlds.len());
    for config in &source.shards {
        output.check()?;
        let (session, world) = worlds
            .get(&config.name)
            .with_context(|| format!("missing generated shard {:?}", config.name))?;
        let prefab = config.level["location"]
            .as_str()
            .context("missing generated level location")?;
        shards.push(InitialShard::new(
            &config.name,
            session,
            WorldSource::Bytes(world),
            Some(&config.level),
            prefab,
        )?);
    }
    publish_room(source, shards, output)
}

pub(super) fn publish_room(
    source: &VanillaRoom,
    shards: Vec<InitialShard<'_>>,
    output: GenerationOutput<'_>,
) -> Result<BTreeMap<String, SnapshotRef>> {
    ensure!(
        !shards.is_empty() && shards.len() == source.shards.len(),
        "generation must provide exactly one world for every configured shard"
    );
    let mut sessions = BTreeSet::new();
    for shard in &shards {
        let session = &shard.selected.session;
        ensure!(
            sessions.insert(session),
            "duplicate generated session {session}"
        );
    }
    publish(Some(&source.playable), &shards, output)?;
    Ok(shards
        .into_iter()
        .map(|s| (s.selected.shard.clone(), s.selected))
        .collect())
}

/// Publish a single surface, including raw snapshots generated without a source room.
pub fn deliver_surface(
    source: Option<&VanillaSurface>,
    session: &str,
    world: &[u8],
    output: GenerationOutput<'_>,
) -> Result<SnapshotRef> {
    output.preflight()?;
    let name = source.map_or("Master", |room| room.shard.as_str());
    let shard = InitialShard::new(
        name,
        session,
        WorldSource::Bytes(world),
        source.map(|room| &room.level),
        "forest",
    )?;
    publish_surface(source, shard, output)
}

pub(super) fn publish_surface(
    source: Option<&VanillaSurface>,
    shard: InitialShard<'_>,
    output: GenerationOutput<'_>,
) -> Result<SnapshotRef> {
    publish(
        source.map(|room| room.playable.as_ref()),
        std::slice::from_ref(&shard),
        output,
    )?;
    Ok(shard.selected)
}
