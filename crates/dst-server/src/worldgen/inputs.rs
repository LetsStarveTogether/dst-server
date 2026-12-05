//! Read the stock room and shard configurations used by the Rust generator.
mod preset;
use super::prepare::IsolatedInis;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, bail, ensure};
use dst_worldgen::vanilla::{CaveOptions, GAME_BUILD, SurfaceOptions};
use preset::{active_override, resolve};
use serde_json::Value;

use crate::{
    configuration::{self, ClusterKey},
    files::RoomReader,
    lua,
    settings::{ModOverrides, ModSettings, WorkshopDownloads},
};

#[derive(Clone, Debug)]
pub struct VanillaSurface {
    pub directory: PathBuf,
    pub(super) playable: Arc<PlayableConfig>,
    pub shard: String,
    /// The resolved native shardindex.world.options, including display settings from the source.
    pub level: Value,
    /// Generation settings resolved from this shard's effective level.
    pub options: SurfaceOptions,
}

/// The effective source configuration for a single world or a stock forest and cave pair.
#[derive(Clone, Debug)]
pub struct VanillaRoom {
    pub directory: PathBuf,
    pub(super) playable: Arc<PlayableConfig>,
    pub shards: Vec<VanillaShard>,
}

#[derive(Clone, Debug)]
pub struct VanillaShard {
    /// Directory name used to select the shard and its seed.
    pub name: String,
    pub advertised_name: Option<String>,
    pub master: bool,
    pub id: Option<u32>,
    pub level: Value,
    pub options: VanillaOptions,
}

#[derive(Clone, Debug)]
pub enum VanillaOptions {
    Surface(SurfaceOptions),
    Cave(CaveOptions),
}

#[derive(Debug)]
pub(super) struct PlayableConfig {
    pub(super) inis: IsolatedInis,
    pub(super) rules: BTreeMap<PathBuf, String>,
}

impl PlayableConfig {
    // Validation and eventual publication consume the same source text.
    fn read_rule(&mut self, room: &RoomReader, path: PathBuf) -> Result<Option<&str>> {
        let Some(text) = room.read_optional_text(&path)? else {
            return Ok(None);
        };
        Ok(Some(self.rules.entry(path).or_insert(text)))
    }
}

/// Read one stock survival surface, including configurations written by RoomPreset.
pub fn read_vanilla_surface(source: &Path) -> Result<VanillaSurface> {
    let mut room = read_vanilla_room(source)?;
    ensure!(
        room.shards.len() == 1,
        "surface generation requires one shard"
    );
    let shard = room.shards.pop().unwrap();
    let VanillaOptions::Surface(options) = shard.options else {
        bail!(
            "surface generation requires a forest, found cave shard {:?}",
            shard.name
        );
    };
    Ok(VanillaSurface {
        directory: room.directory,
        playable: room.playable,
        shard: shard.name,
        level: shard.level,
        options,
    })
}

pub fn read_vanilla_room(source: &Path) -> Result<VanillaRoom> {
    let directory = std::path::absolute(source)?;
    let room = RoomReader::open(&directory)?;
    let inis = configuration::RoomInis::read(&room)?;
    let topology = inis.topology(&directory, ClusterKey::GenerateOnSave)?;
    ensure!(
        topology.shards.len() <= 2,
        "build {GAME_BUILD} Rust room generation supports one shard or a forest and cave pair, found {}",
        topology.shards.len()
    );
    let mode = inis
        .cluster
        .get("gameplay")
        .and_then(|s| s.get("game_mode"))
        .map(String::as_str)
        .unwrap_or("survival");
    ensure!(
        mode == "survival",
        "unsupported cluster.ini GAMEPLAY.game_mode {mode:?}"
    );
    let enabled = super::mods::enabled(&inis.cluster);
    if enabled {
        check_cluster_mods(&room)?;
    }
    let mut playable = PlayableConfig {
        inis: IsolatedInis::new(inis),
        rules: BTreeMap::new(),
    };
    let mut shards = Vec::with_capacity(topology.shards.len());
    for shard in topology.shards {
        if enabled {
            check_shard_mods(&room, &shard.name, &mut playable)?;
        }
        shards.push(read_shard(&room, shard, &mut playable)?);
    }
    if let [master, secondary] = shards.as_slice() {
        ensure!(
            matches!(
                (&master.options, &secondary.options),
                (VanillaOptions::Surface(_), VanillaOptions::Cave(_))
            ),
            "unsupported Rust room pairing: master {:?} is {}, secondary {:?} is {}; expected forest and cave",
            master.name,
            master.level["location"],
            secondary.name,
            secondary.level["location"]
        );
    }
    Ok(VanillaRoom {
        directory,
        shards,
        playable: Arc::new(playable),
    })
}

fn read_shard(
    room: &RoomReader,
    shard: configuration::Shard,
    playable: &mut PlayableConfig,
) -> Result<VanillaShard> {
    let base = Path::new(&shard.name);
    let level = playable
        .read_rule(room, base.join("leveldataoverride.lua"))?
        .map(lua::parse_return_table)
        .transpose()
        .with_context(|| {
            format!(
                "{}/leveldataoverride.lua must contain a literal level table",
                shard.name
            )
        })?;
    let world = playable
        .read_rule(room, base.join("worldgenoverride.lua"))?
        .map(active_override)
        .transpose()
        .with_context(|| {
            format!(
                "{}/worldgenoverride.lua must contain literal preset settings",
                shard.name
            )
        })?
        .flatten();
    let (level, options) = resolve(level, world).with_context(|| {
        format!(
            "Rust world generation for shard {:?} on build {GAME_BUILD}",
            shard.name
        )
    })?;
    Ok(VanillaShard {
        name: shard.name,
        advertised_name: shard.advertised_name,
        master: shard.master,
        id: shard.id,
        level,
        options,
    })
}

fn check_shard_mods(room: &RoomReader, shard: &str, playable: &mut PlayableConfig) -> Result<()> {
    let path = Path::new(shard).join("modoverrides.lua");
    if let Some(source) = playable.read_rule(room, path.clone())? {
        let mods = ModOverrides::parse(source)
            .with_context(|| format!("{} requires literal Mod settings", path.display()))?;
        for (name, settings) in mods.data().entries() {
            ensure!(
                settings.enabled() != Some(true),
                "{} enables unsupported Mod {name:?}",
                path.display()
            );
        }
    }
    Ok(())
}

fn check_cluster_mods(room: &RoomReader) -> Result<()> {
    if let Some(source) = room.read_optional_text("mods/modsettings.lua")? {
        let mods = ModSettings::parse(&source)
            .context("mods/modsettings.lua requires literal Mod settings")?;
        if let Some(name) = mods.data().force_enabled().first() {
            bail!("mods/modsettings.lua force-enables unsupported Mod {name:?}");
        }
    }
    if let Some(source) = room.read_optional_text(crate::mods::SETUP)? {
        WorkshopDownloads::parse(&source).with_context(|| {
            format!("{} requires literal Workshop downloads", crate::mods::SETUP)
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
