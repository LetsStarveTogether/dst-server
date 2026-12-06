//! Read the stock room and shard configurations used by the Rust generator.
mod preset;
use super::prepare::IsolatedInis;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use dst_worldgen::vanilla::{CaveOptions, GAME_BUILD, SurfaceOptions};
use preset::{active_override, resolve};
use serde_json::Value;

use crate::{
    configuration::{self, ClusterKey},
    files::{FileChanges, RoomReader},
    lua,
    settings::{ModOverrides, ModSettings, WorkshopDownloads},
};

/// The effective source configuration for a single world or a stock forest and cave pair.
#[derive(Clone, Debug)]
pub struct VanillaRoom {
    pub directory: PathBuf,
    pub(super) playable: PlayableConfig,
    shards: Vec<VanillaShard>,
}

impl VanillaRoom {
    /// Shards resolved from the same configuration that will be published.
    pub fn shards(&self) -> &[VanillaShard] {
        &self.shards
    }

    /// Require a single forest for the surface-only APIs.
    pub fn single_surface(&self) -> Result<&VanillaShard> {
        let [shard] = self.shards() else {
            bail!("surface generation requires one shard");
        };
        ensure!(
            matches!(shard.options, VanillaOptions::Surface(_)),
            "surface generation requires a forest, found cave shard {:?}",
            shard.name
        );
        Ok(shard)
    }
}

#[derive(Clone, Debug)]
pub struct VanillaShard {
    /// Directory name used to select the shard and its seed.
    pub name: String,
    pub advertised_name: Option<String>,
    pub master: bool,
    pub id: Option<u32>,
    /// The resolved native shardindex.world.options, including display settings from the source.
    pub level: Value,
    /// Generation settings resolved from this shard's effective level.
    pub options: VanillaOptions,
}

#[derive(Clone, Debug)]
pub enum VanillaOptions {
    Surface(SurfaceOptions),
    Cave(CaveOptions),
}

#[derive(Clone, Debug)]
pub(super) struct PlayableConfig {
    pub(super) inis: IsolatedInis,
    pub(super) rules: BTreeMap<PathBuf, String>,
}

impl PlayableConfig {
    // Validation and eventual publication consume the same source text.
    fn read_rule(
        &mut self,
        read: &impl Fn(&Path) -> Result<Option<String>>,
        path: PathBuf,
    ) -> Result<Option<&str>> {
        let Some(text) = read(&path)? else {
            return Ok(None);
        };
        Ok(Some(self.rules.entry(path).or_insert(text)))
    }
}

pub fn read_vanilla_room(source: &Path) -> Result<VanillaRoom> {
    let directory = std::path::absolute(source)?;
    let room = RoomReader::open(&directory)?;
    let inis = configuration::RoomInis::read(&room)?;
    load(directory, inis, |path| room.read_optional_text(path))
}

pub(super) fn from_files(files: &FileChanges) -> Result<VanillaRoom> {
    load(PathBuf::new(), file_inis(files)?, |path| {
        Ok(files.get(path).cloned())
    })
}

pub(super) fn file_inis(files: &FileChanges) -> Result<configuration::RoomInis> {
    let ini = |path: &Path, shard| -> Result<_> {
        let text = files
            .get(path)
            .with_context(|| format!("missing {}", path.display()))?;
        Ok(configuration::Ini::parse(path, text, Some(shard))?.into_sections())
    };
    let cluster = ini(Path::new("cluster.ini"), false)?;
    let mut shards = BTreeMap::new();
    for path in files
        .keys()
        .filter(|path| path.ends_with("server.ini") && path.components().count() == 2)
    {
        let name = path
            .parent()
            .and_then(Path::to_str)
            .context("invalid shard name")?;
        shards.insert(name.to_owned(), ini(path, true)?);
    }
    Ok(configuration::RoomInis { cluster, shards })
}

fn load(
    directory: PathBuf,
    inis: configuration::RoomInis,
    read: impl Fn(&Path) -> Result<Option<String>>,
) -> Result<VanillaRoom> {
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
        check_cluster_mods(&read)?;
    }
    let mut playable = PlayableConfig {
        inis: IsolatedInis::new(inis),
        rules: BTreeMap::new(),
    };
    let mut shards = Vec::with_capacity(topology.shards.len());
    for shard in topology.shards {
        if enabled {
            check_shard_mods(&read, &shard.name, &mut playable)?;
        }
        shards.push(read_shard(&read, shard, &mut playable)?);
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
        playable,
    })
}

fn read_shard(
    read: &impl Fn(&Path) -> Result<Option<String>>,
    shard: configuration::Shard,
    playable: &mut PlayableConfig,
) -> Result<VanillaShard> {
    let base = Path::new(&shard.name);
    let level = playable
        .read_rule(read, base.join("leveldataoverride.lua"))?
        .map(lua::parse_return_table)
        .transpose()
        .with_context(|| {
            format!(
                "{}/leveldataoverride.lua must contain a literal level table",
                shard.name
            )
        })?;
    let world = playable
        .read_rule(read, base.join("worldgenoverride.lua"))?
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

fn check_shard_mods(
    read: &impl Fn(&Path) -> Result<Option<String>>,
    shard: &str,
    playable: &mut PlayableConfig,
) -> Result<()> {
    let path = Path::new(shard).join("modoverrides.lua");
    if let Some(source) = playable.read_rule(read, path.clone())? {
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

fn check_cluster_mods(read: &impl Fn(&Path) -> Result<Option<String>>) -> Result<()> {
    if let Some(source) = read(Path::new("mods/modsettings.lua"))? {
        let mods = ModSettings::parse(&source)
            .context("mods/modsettings.lua requires literal Mod settings")?;
        if let Some(name) = mods.data().force_enabled().first() {
            bail!("mods/modsettings.lua force-enables unsupported Mod {name:?}");
        }
    }
    if let Some(source) = read(Path::new(crate::mods::SETUP))? {
        WorkshopDownloads::parse(&source).with_context(|| {
            format!("{} requires literal Workshop downloads", crate::mods::SETUP)
        })?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
