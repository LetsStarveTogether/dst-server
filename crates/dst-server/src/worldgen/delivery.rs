use std::{
    fs,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail, ensure};
use dst_worldgen::vanilla::{GAME_BUILD, VanillaWorld};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::{VanillaRoom, VanillaShard};
use crate::{files::publish_new_tree, lua, saves::SnapshotRef};

const INITIAL_SIDECAR: &[u8] = b"return {clock={},seasons={}}\0";

/// Optional destinations and cancellation for generation and publication.
#[derive(Clone, Copy, Default)]
pub(super) struct GenerationOutput<'a> {
    pub snapshots: Option<&'a Path>,
    pub playable: Option<&'a Path>,
    pub cancel: Option<&'a CancellationToken>,
}

impl GenerationOutput<'_> {
    pub(super) fn preflight(self, room: &VanillaRoom) -> Result<()> {
        self.check()?;
        // Stock cave entrances match the secondary's advertised name exactly.
        if self.playable.is_some()
            && let [_, cave] = room.shards()
        {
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

pub(super) fn check_destinations(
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
    world: Vec<u8>,
    level: &'a Value,
}

impl<'a> InitialShard<'a> {
    pub(super) fn new(
        shard: &'a VanillaShard,
        session: &str,
        world: &VanillaWorld,
    ) -> Result<Self> {
        let name = &shard.name;
        let prefab = shard.level["location"]
            .as_str()
            .context("missing generated level location")?;
        let selected = SnapshotRef {
            shard: name.clone(),
            session: session.into(),
            snapshot_id: 2,
        };
        let world_file = selected.world_file()?;
        ensure!(
            world.meta().session_identifier.as_deref() == Some(session),
            "{name} snapshot does not match session_identifier {session:?}"
        );
        ensure!(
            world.meta().build_version == GAME_BUILD.to_string(),
            "{name} snapshot does not match build_version {GAME_BUILD}"
        );
        ensure!(
            world.prefab() == prefab,
            "{name} snapshot does not match prefab {prefab:?}"
        );
        ensure!(
            world.has_entities() && world.has_complete_grids(),
            "{name} needs a fully populated native map"
        );
        Ok(Self {
            selected,
            world_file,
            world: world.to_bytes()?,
            level: &shard.level,
        })
    }

    fn write_snapshot(&self, root: &Path) -> Result<()> {
        let path = root.join(&self.world_file);
        fs::create_dir_all(path.parent().context("missing snapshot parent")?)?;
        fs::write(&path, &self.world)?;
        fs::write(path.with_extension("meta"), INITIAL_SIDECAR)?;
        Ok(())
    }

    fn write_playable(&self, root: &Path, encode_user_path: bool, created: u64) -> Result<()> {
        let shard = Path::new(&self.selected.shard);
        self.write_snapshot(root)?;
        let save = root.join(shard).join("save");
        let index = json!({
            "version": 5, "session_id": self.selected.session, "server": {"encode_user_path": encode_user_path},
            "enabled_mods": {}, "world": {"options": self.level}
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
    source: &VanillaRoom,
    shards: &[InitialShard<'_>],
    output: GenerationOutput<'_>,
) -> Result<()> {
    ensure!(
        !shards.is_empty() && shards.len() == source.shards().len(),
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
        let config = &source.playable;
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

#[cfg(test)]
#[test]
fn publication_rejects_a_different_session_or_world_type() -> Result<()> {
    use dst_worldgen::vanilla::{CaveOptions, cave_world, small_cave_overrides};

    let session = "0123456789ABCDEF";
    let options = CaveOptions::from_overrides(&small_cave_overrides())?;
    let (_, cave) = cave_world(12347, session, &options)?;
    let room = super::inputs::from_files(&crate::ClusterConfig::default().validated()?.files()?)?;
    for (id, field) in [
        ("AAAAAAAAAAAAAAAA", "session_identifier"),
        (session, "prefab"),
    ] {
        let error = InitialShard::new(&room.shards()[0], id, &cave)
            .err()
            .context("published an unrelated world")?;
        assert!(error.to_string().contains(field), "{error}");
    }
    Ok(())
}
