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
mod tests {
    use super::*;
    use crate::{files::render_lua_table, rooms::build_template, settings::ClusterConfig};
    use dst_worldgen::vanilla::small_surface_level;
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use std::fs;

    fn options_digest(level: &Value) -> String {
        Sha256::digest(serde_json::to_vec(level).unwrap())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    fn write_room(config: Value) -> Result<tempfile::TempDir> {
        let temp = tempfile::tempdir()?;
        for (name, contents) in ClusterConfig::from_value(config)?.files()? {
            let path = temp.path().join(name);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, contents)?;
        }
        Ok(temp)
    }

    fn paired_room() -> Result<tempfile::TempDir> {
        let mut config =
            build_template("pure_survival", 5, "", Some("test-key"), None)?.into_value();
        let mut forest = config["shards"]["forest"].take();
        let mut cave = config["shards"]["cave"].take();
        for shard in [&mut forest, &mut cave] {
            shard["world"]["overrides"]["values"] = json!({"world_size":"small"});
        }
        forest["settings"]["name"] = "Master".into();
        forest["settings"]["id"] = 1.into();
        cave["settings"]["name"] = "Caves".into();
        cave["settings"]["id"] = 7.into();
        cave["settings"]["encode_user_path"] = false.into();
        config["shards"] = json!({"surface":forest,"world-2":cave});
        write_room(config)
    }

    #[test]
    fn resolves_both_native_shard_indexes_and_keeps_the_announced_names_and_ids() -> Result<()> {
        let temp = paired_room()?;
        let room = read_vanilla_room(temp.path())?;
        let [surface, cave] = room.shards.as_slice() else {
            panic!("expected both shards")
        };
        assert!(surface.master && !cave.master);
        assert_eq!(
            (
                surface.name.as_str(),
                surface.advertised_name.as_deref(),
                surface.id
            ),
            ("surface", Some("Master"), Some(1))
        );
        assert_eq!(
            (cave.name.as_str(), cave.advertised_name.as_deref(), cave.id),
            ("world-2", Some("Caves"), Some(7))
        );
        assert!(
            matches!(surface.options, VanillaOptions::Surface(_))
                && matches!(cave.options, VanillaOptions::Cave(_))
        );
        assert_eq!(
            options_digest(&surface.level),
            "4d4a9c7503c5c676c68b58136668d2eeaae5a6d50fe4ad5e5e941c3747dd3c86"
        );
        assert_eq!(
            options_digest(&cave.level),
            "123b99c6c5fb85e908da5b5669e835b8dcfe1ef0b56418d7f93efa6ebe4c8644"
        );
        let ini = temp.path().join("world-2/server.ini");
        fs::write(&ini, fs::read_to_string(&ini)?.replace("Caves", "Hollows"))?;
        assert_eq!(
            read_vanilla_room(temp.path())?.shards[1]
                .advertised_name
                .as_deref(),
            Some("Hollows")
        );
        let world = temp.path().join("world-2/worldgenoverride.lua");
        fs::write(
            &world,
            "return {override_enabled=true,preset='DST_CAVE',overrides={world_size='teeny'}}",
        )?;
        let error = format!("{:#}", read_vanilla_room(temp.path()).unwrap_err());
        assert!(
            error.contains("world-2") && error.contains("world_size"),
            "{error}"
        );
        fs::write(&world, "return {override_enabled=true,preset='DST_CAVE'}")?;
        let standard = read_vanilla_room(temp.path())?;
        assert_eq!(
            standard.shards[1].level["overrides"]["world_size"],
            "default"
        );
        Ok(())
    }

    #[test]
    fn playable_room_uses_the_validated_files_after_the_source_is_moved() -> Result<()> {
        let source = paired_room()?;
        let out = tempfile::tempdir()?;
        let cluster = source.path().join("cluster.ini");
        let mut ini = RoomReader::open(source.path())?.read_ini("cluster.ini")?;
        ini.entry("gameplay".into())
            .or_default()
            .insert("pvp".into(), "true".into());
        ini.entry("network".into())
            .or_default()
            .insert("cluster_password".into(), "source-credential".into());
        fs::write(&cluster, crate::files::render_ini(&ini)?)?;
        let level = Path::new("surface/leveldataoverride.lua");
        let world = Path::new("world-2/worldgenoverride.lua");
        let mods = Path::new("surface/modoverrides.lua");
        fs::write(
            source.path().join(level),
            render_lua_table(&small_surface_level())?,
        )?;
        fs::write(
            source.path().join(mods),
            "return {['workshop-42']={enabled=false}}",
        )?;
        let original = [level, world, mods].map(|file| fs::read(source.path().join(file)).unwrap());
        let frozen = read_vanilla_room(source.path())?;
        fs::write(&cluster, "[GAMEPLAY]\npvp=false\n")?;
        fs::write(
            source.path().join(world),
            "return {override_enabled=true,preset='ENDLESS'}",
        )?;
        fs::write(
            source.path().join(mods),
            "return {['workshop-42']={enabled=true}}",
        )?;
        fs::rename(source.path(), out.path().join("changed-source"))?;
        let dest = out.path().join("result");
        crate::worldgen::generate_vanilla(
            &frozen,
            &BTreeMap::from([("surface".into(), 12346), ("world-2".into(), 12347)]),
            &Default::default(),
            crate::worldgen::GenerationOutput {
                playable: Some(&dest),
                ..Default::default()
            },
        )?;
        let room = RoomReader::open(&dest)?;
        for (file, bytes) in [level, world, mods].into_iter().zip(original) {
            assert_eq!(fs::read(dest.join(file))?, bytes);
        }
        assert_eq!(room.read_ini("cluster.ini")?["gameplay"]["pvp"], "true");
        assert!(!room.read_text("cluster.ini")?.contains("source-credential"));
        let reread = read_vanilla_room(&dest)?;
        for (before, after) in frozen.shards.iter().zip(reread.shards) {
            assert_eq!(
                (
                    &before.name,
                    &before.advertised_name,
                    before.master,
                    before.id
                ),
                (&after.name, &after.advertised_name, after.master, after.id)
            );
            let index = room.read_lua_table(Path::new(&before.name).join("save/shardindex"))?;
            assert_eq!(index["world"]["options"], before.level);
            assert_eq!(after.level, before.level);
            if !after.master {
                assert_eq!(index["server"]["encode_user_path"], false);
            }
        }
        Ok(())
    }

    #[test]
    fn reads_the_templates_shard_and_respects_native_file_precedence() -> Result<()> {
        let mut config =
            build_template("pure_survival", 5, "", Some("test-key"), None)?.into_value();
        let mut forest = config["shards"]["forest"].take();
        forest["world"]["overrides"]["values"] = json!({"world_size":"small","roads":"never"});
        config["shards"] = json!({"Island":forest});
        let temp = write_room(config)?;
        let root = temp.path();
        let level = root.join("Island/leveldataoverride.lua");
        let world = root.join("Island/worldgenoverride.lua");
        fs::write(
            &level,
            "return {id='DST_CAVE',name='Caves',desc='',location='cave',overrides={}}",
        )?;
        let accepted = read_vanilla_surface(root)?;
        assert_eq!(accepted.shard, "Island");
        assert_eq!(
            options_digest(&accepted.level),
            "32b25453c2ce3d3b57b26955a65d24fbd474d285f6cb1a1de9f80aa09a502a36"
        );
        fs::write(
            &world,
            "return {override_enabled=false,worldgen_preset='DST_CAVE',settings_preset='SURVIVAL_TOGETHER'}",
        )?;
        assert!(format!("{:#}", read_vanilla_surface(root).unwrap_err()).contains("DST_CAVE"));
        let mut original = small_surface_level();
        original["name"] = "A room title".into();
        original["desc"] = "A room description".into();
        fs::write(&level, render_lua_table(&original)?)?;
        assert_eq!(read_vanilla_surface(root)?.level, original);

        let mut custom = original.clone();
        let values = custom["overrides"].as_object_mut().unwrap();
        for key in ["roads", "start_location", "season_start"] {
            values.remove(key);
        }
        fs::write(&level, render_lua_table(&custom)?)?;
        assert_eq!(read_vanilla_surface(root)?.level, custom);
        fs::write(
            &world,
            "return {override_enabled=true,overrides={season_start='winter|summer'}}",
        )?;
        custom["overrides"]["season_start"] = "winter|summer".into();
        assert_eq!(read_vanilla_surface(root)?.level, custom);

        fs::remove_file(&level)?;
        fs::write(
            &world,
            "return {override_enabled=true,overrides={world_size='small'}}",
        )?;
        let with_roads = read_vanilla_surface(root)?;
        assert_eq!(with_roads.level["overrides"]["roads"], "default");
        assert_eq!(with_roads.level["overrides"]["season_start"], "default");
        fs::write(
            &world,
            "return {override_enabled=true,overrides={world_size='small',roads='never'}}",
        )?;
        let default_level = read_vanilla_surface(root)?.level;
        assert_eq!(default_level["overrides"], original["overrides"]);
        assert!(default_level.get("settings_id").is_none());
        assert_eq!(
            options_digest(&default_level),
            "b33d4ecbc24cc07db63281751cd8655dace01e09ee72499dfdddbd8840694c71"
        );
        fs::write(
            &world,
            "return {override_enabled=true,preset='SURVIVAL_TOGETHER'}",
        )?;
        let stock = read_vanilla_surface(root)?;
        assert_eq!(stock.level["overrides"]["world_size"], "default");
        let mods = root.join("Island/modoverrides.lua");
        fs::write(&mods, "return {['workshop-42']={enabled=true}}")?;
        assert!(format!("{:#}", read_vanilla_surface(root).unwrap_err()).contains("workshop-42"));
        fs::write(&mods, "return {['workshop-42']={enabled=false}}")?;
        fs::write(
            root.join("mods/modsettings.lua"),
            "ForceEnableMod('localmap')",
        )?;
        assert!(format!("{:#}", read_vanilla_surface(root).unwrap_err()).contains("localmap"));
        Ok(())
    }

    #[test]
    fn reports_unsupported_presets_and_the_exact_generation_setting() {
        for (body, item) in [
            ("worldgen_preset='DST_CAVE'", "DST_CAVE"),
            (
                "worldgen_preset='DST_CAVE',settings_preset='SURVIVAL_TOGETHER'",
                "DST_CAVE",
            ),
            ("settings_preset='CUSTOM_TEST'", "CUSTOM_TEST"),
            ("overrides={world_size='teeny',roads='never'}", "world_size"),
            (
                "overrides={world_size='small',roads='never',hallowed_nights='enabled'}",
                "hallowed_nights",
            ),
            ("overrides={world_size='small',roads='always'}", "roads"),
            (
                "overrides={world_size='small',season_start='year_round'}",
                "season_start",
            ),
        ] {
            let source = format!("return {{override_enabled=true,{body}}}");
            let error = resolve(None, active_override(&source).unwrap()).unwrap_err();
            assert!(error.to_string().contains(item), "{error}");
        }
        assert!(active_override("return {overrides={world_size=pick_size()}}").is_err());
    }
}
