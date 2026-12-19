//! Resolve an input once for adjacent jobs, keeping the native staging directory alive until cleanup.
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use serde_json::Value;
use tempfile::TempDir;
use tokio::{sync::OnceCell, task::spawn_blocking, time::Instant};
use tokio_util::sync::CancellationToken;

use super::{
    GenerationOutput, NativeJob, SharedSource, VanillaRoom, check_destinations, inputs, prepare,
    vanilla, vanilla_room,
};
use crate::{
    Error, ErrorCode,
    config::{ClusterConfig, ShardConfig, WorldValues},
    configuration::validate_configured_shard_name,
    files::{FileChanges, publish_new_tree},
    maps::{Engine, GenerateOptions, GenerateSource, Generation, Location},
    saves::{self, Save},
};

pub(crate) struct WorldSource {
    source: Option<GenerateSource>,
    location: Option<Location>,
    install: Option<PathBuf>,
    ready: OnceCell<Prepared>,
}

enum Prepared {
    Rust(Arc<VanillaRoom>),
    Game {
        staging: TempDir,
        names: Vec<String>,
        frozen: Arc<SharedSource>,
    },
}

fn install(options: &GenerateOptions) -> Option<&Path> {
    match options.engine.as_ref()? {
        Engine::Game(game) => Some(&game.install),
        Engine::Rust => None,
    }
}

impl WorldSource {
    pub(crate) fn new(options: &GenerateOptions) -> Self {
        Self {
            source: options.source.clone(),
            location: options.location,
            install: install(options).map(Path::to_owned),
            ready: OnceCell::new(),
        }
    }

    pub(crate) fn matches(&self, options: &GenerateOptions) -> bool {
        if self.location != options.location || self.install.as_deref() != install(options) {
            return false;
        }
        match (&self.source, &options.source) {
            (None, None) => true,
            (Some(GenerateSource::Path(a)), Some(GenerateSource::Path(b))) => a == b,
            (Some(GenerateSource::Config(a)), Some(GenerateSource::Config(b))) => a == b,
            (Some(GenerateSource::Save(a)), Some(GenerateSource::Save(b))) => a.same_source(b),
            _ => false,
        }
    }

    async fn prepare(&self) -> Result<Prepared> {
        let source = match self.source.clone() {
            Some(GenerateSource::Path(path)) => {
                use saves::inspect::Source;

                Some(match Source::open(path, None, None).await? {
                    Source::Save(save) => GenerateSource::Save(save),
                    Source::Archive(file) => {
                        GenerateSource::Save(Save::from_archive_config(file).await?)
                    }
                    Source::File { path, .. } => GenerateSource::Path(path),
                })
            }
            source => source,
        };
        let location = self.location;
        let game = self.install.is_some();
        spawn_blocking(move || resolve(source, location, game)).await?
    }

    pub(crate) async fn vanilla(&self) -> Result<Arc<VanillaRoom>> {
        match self.ready.get_or_try_init(|| self.prepare()).await? {
            Prepared::Rust(room) => Ok(room.clone()),
            Prepared::Game { .. } => anyhow::bail!("map search requires the Rust generator"),
        }
    }

    pub(crate) async fn generate(
        &self,
        mut options: GenerateOptions,
        cancel: CancellationToken,
    ) -> Result<Generation> {
        let started = Instant::now();
        if options.location.is_none() && options.seed.is_some() {
            return Err(Error::invalid("seed", "a whole world requires seeds by shard").into());
        }
        if options.location.is_some() && options.seeds.is_some() {
            return Err(Error::invalid("seeds", "a single map takes one seed").into());
        }
        if let Some(Engine::Game(game)) = &options.engine {
            if game.timeout.is_zero() || started.checked_add(game.timeout).is_none() {
                return Err(Error::invalid("timeout", "invalid game timeout").into());
            }
            if options.session.is_some() {
                return Err(
                    Error::new(ErrorCode::Unsupported, "the game assigns its own session").into(),
                );
            }
        }
        check_destinations(
            options.snapshots.as_deref(),
            options.playable.as_deref(),
            options.maps.as_deref(),
        )?;
        ensure!(!cancel.is_cancelled(), "world generation cancelled");
        let source = self.ready.get_or_try_init(|| self.prepare()).await?;
        ensure!(!cancel.is_cancelled(), "world generation cancelled");
        let names: Vec<&String> = match source {
            Prepared::Rust(room) => room.shards().iter().map(|s| &s.name).collect(),
            Prepared::Game { names, .. } => names.iter().collect(),
        };
        let mut seeds = options.seeds.take().unwrap_or_default();
        if let Some(seed) = options.seed {
            seeds.insert(names[0].clone(), seed);
        }
        if let Some(name) = seeds.keys().find(|name| !names.contains(name)) {
            return Err(Error::invalid("seeds", format!("unknown seed shard {name:?}")).into());
        }
        let fields = options.fields.take().unwrap_or_default();
        let maps = options.maps.take();
        let result = match source {
            Prepared::Rust(room) => {
                if options.session.is_some() && names.len() != 1 {
                    return Err(
                        Error::invalid("session", "a session requires a single shard").into(),
                    );
                }
                if let Some(session) = options.session.as_deref() {
                    saves::checked_session(Some(session))?.context("session must not be empty")?;
                }
                let room = room.clone();
                let worker = cancel.clone();
                spawn_blocking(move || {
                    vanilla_room::generate_room(
                        &room,
                        &seeds,
                        &fields,
                        GenerationOutput {
                            snapshots: options.snapshots.as_deref(),
                            playable: options.playable.as_deref(),
                            cancel: Some(&worker),
                        },
                        options.session.as_deref(),
                    )
                })
                .await??
            }
            Prepared::Game {
                staging, frozen, ..
            } => {
                let Some(Engine::Game(game)) = options.engine else {
                    unreachable!()
                };
                let job = NativeJob {
                    source: staging.path().to_owned(),
                    install: game.install,
                    stage: game.stage,
                    timeout: game.timeout.saturating_sub(started.elapsed()),
                    seeds,
                    snapshots: options.snapshots,
                    playable: options.playable,
                };
                super::run(job, fields, cancel.clone(), frozen.clone()).await?
            }
        };
        let Some(maps) = maps else { return Ok(result) };
        spawn_blocking(move || {
            publish_new_tree(&maps, |root| {
                for (name, shard) in &result.shards {
                    ensure!(!cancel.is_cancelled(), "world generation cancelled");
                    validate_configured_shard_name(name)?;
                    fs::write(root.join(format!("{name}.cbor")), shard.map.encode()?)?;
                }
                ensure!(!cancel.is_cancelled(), "world generation cancelled");
                Ok(())
            })?;
            Ok(result)
        })
        .await?
    }
}

fn resolve(
    source: Option<GenerateSource>,
    location: Option<Location>,
    game: bool,
) -> Result<Prepared> {
    let mut resources = None;
    let mut existing = false;
    let mut scripts = FileChanges::new();
    let mut config = match source {
        None => ClusterConfig::default(),
        Some(GenerateSource::Config(config)) => Arc::unwrap_or_clone(config),
        Some(GenerateSource::Path(path)) => ClusterConfig::from_file(path)?,
        Some(GenerateSource::Save(save)) => {
            let config = match (save.config(), save.reader()) {
                (Err(error), Some(room)) if game && error.code == ErrorCode::Unsupported => {
                    prepare::read_dynamic(room, &mut scripts)?
                }
                (result, _) => result?,
            };
            existing = save.has_worlds()?;
            resources = Some(save);
            config
        }
    };
    // Selecting a shard or filling the menu can erase invalid ports, roles or override kinds.
    config.validate()?;
    if let Some(location) = location {
        if config
            .shards
            .keys()
            .any(|name| prepare::dynamic_world(&scripts, name))
        {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "dynamic world scripts require whole-world generation",
            )
            .into());
        }
        config
            .shards
            .retain(|_, shard| shard_location(shard, !existing) == Some(location));
        if config.shards.len() != 1 {
            return Err(
                Error::invalid("source", format!("expected one {location:?} shard")).into(),
            );
        }
        let shard = config.shards.values_mut().next().unwrap();
        if !shard.settings.is_master() {
            shard.settings.is_master = Some(true);
            shard.settings.id = Some(Some(1));
        }
        config.settings.shard_enabled = Some(false);
    }
    if !existing {
        for (name, shard) in &mut config.shards {
            if prepare::dynamic_world(&scripts, name) {
                continue;
            }
            complete_menu(shard)?;
        }
    }
    let files = config.validated()?.files()?;
    if !game {
        return inputs::from_files(&files)
            .map(|room| Prepared::Rust(Arc::new(room)))
            .map_err(|error| Error::new(ErrorCode::Unsupported, format!("{error:#}")).into());
    }
    let staging = prepare::stage_config(&files, resources.as_ref(), &config, &scripts)?;
    Ok(Prepared::Game {
        staging,
        names: config.shards.into_keys().collect(),
        frozen: Arc::default(),
    })
}

fn shard_location(shard: &ShardConfig, fill_menu: bool) -> Option<Location> {
    let active = shard
        .world
        .as_ref()
        .and_then(Option::as_ref)
        .filter(|world| world.enabled());
    let kind = if let Some(world) = active
        && (world.worldgen_preset().is_some() || world.settings_preset().is_some())
    {
        world.preset_kinds().next()?
    } else if let Some(Some(level)) = &shard.level {
        &level.location
    } else if fill_menu
        && let Some(world) = active
        && world.worldgen_preset.is_none()
        && world.settings_preset.is_none()
        && matches!(
            world.overrides,
            Some(WorldValues::Cave(_) | WorldValues::LoadedCave(_))
        )
    {
        "cave"
    } else {
        "forest"
    };
    match kind {
        "forest" => Some(Location::Surface),
        "cave" => Some(Location::Cave),
        _ => None,
    }
}

fn complete_menu(shard: &mut ShardConfig) -> Result<()> {
    let Some(location) = shard_location(shard, true) else {
        return Ok(());
    };
    // Two active presets replace the whole level. A partial preset merges into it.
    if matches!(shard.level, Some(Some(_)))
        && !matches!(&shard.world, Some(Some(world))
            if world.worldgen_preset().is_some() && world.settings_preset().is_some())
    {
        return Ok(());
    }
    let Some(world) = shard.world.get_or_insert_with(|| Some(Default::default())) else {
        return Ok(());
    };
    let preset = location.preset();
    if !world.enabled()
        || [world.worldgen_preset(), world.settings_preset()]
            .into_iter()
            .flatten()
            .any(|id| !id.eq_ignore_ascii_case(preset))
    {
        return Ok(());
    }
    if world.worldgen_preset.is_none() && world.settings_preset.is_none() {
        world.worldgen_preset = Some(Some(preset.into()));
        world.settings_preset = Some(Some(preset.into()));
    }
    let mut values = match location {
        Location::Surface => vanilla::default_surface_overrides(),
        Location::Cave => vanilla::default_cave_overrides(shard.settings.is_master()),
    };
    if let Some(existing) = &world.overrides {
        let Value::Object(overrides) = existing.values() else {
            anyhow::bail!("invalid world overrides")
        };
        values.as_object_mut().unwrap().extend(overrides);
    }
    world.overrides = Some(match location {
        Location::Surface => WorldValues::LoadedForest(serde_json::from_value(values)?),
        Location::Cave => WorldValues::LoadedCave(serde_json::from_value(values)?),
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{FrozenSource, tests::sleeping_game};
    use super::*;
    use crate::{
        config::{LevelDataOverride, SeasonStart, WorldValues},
        files::RoomReader,
    };

    #[test]
    fn cave_overrides_only_choose_the_preset_for_new_worlds() -> Result<()> {
        let config = ClusterConfig::from_value(serde_json::json!({
            "shards":{"Master":{"settings":{},"world":{
                "enabled":true,"overrides":{"kind":"cave","values":{}}
            }}}
        }))?;
        let mut files = config.to_files()?;
        let fresh = Save::from_files(files.clone())?;
        let Prepared::Rust(caves) = resolve(Some(fresh.into()), Some(Location::Cave), false)?
        else {
            unreachable!()
        };
        assert!(matches!(
            caves.shards()[0].options,
            inputs::VanillaOptions::Cave(_)
        ));

        files.insert(
            "Master/save/shardindex".into(),
            b"return {server={},session_id='existing'}".to_vec(),
        );
        let saved = Save::from_files(files)?;
        assert!(resolve(Some((&saved).into()), Some(Location::Cave), false).is_err());
        let Prepared::Rust(surface) = resolve(Some(saved.into()), Some(Location::Surface), false)?
        else {
            unreachable!()
        };
        surface.single_surface()?;
        Ok(())
    }

    #[test]
    fn known_locations_can_use_game_only_presets() -> Result<()> {
        for (name, preset, location) in [
            ("Master", "ENDLESS", Location::Surface),
            ("Caves", "DST_CAVE_PLUS", Location::Cave),
        ] {
            let mut config = ClusterConfig::default();
            let shard = config.shards.get_mut(name).unwrap();
            let world = shard.world.as_mut().unwrap().as_mut().unwrap();
            world.worldgen_preset = Some(Some(preset.into()));
            let Prepared::Game { staging, .. } =
                resolve(Some((&config).into()), Some(location), true)?
            else {
                panic!()
            };
            let script =
                fs::read_to_string(staging.path().join(name).join("worldgenoverride.lua"))?;
            assert!(script.contains(preset));
            let error = resolve(Some(config.into()), Some(location), false)
                .err()
                .unwrap();
            assert_eq!(Error::from(error).code, ErrorCode::Unsupported);
        }
        Ok(())
    }

    #[test]
    fn engines_receive_identical_menu_and_explicit_world_settings() -> Result<()> {
        let mut config = ClusterConfig::default();
        let shard = config.shards.get_mut("Master").unwrap();
        shard.level = Some(Some(LevelDataOverride::parse(
            "return {id='DST_CAVE',name='Caves',desc='',location='cave',overrides={task_set='cave_default'}}",
        )?));
        let world = shard.world.as_mut().unwrap().as_mut().unwrap();
        let Some(WorldValues::Forest(overrides)) = world.overrides.as_mut() else {
            panic!()
        };
        overrides.season_start = Some(SeasonStart::Winter);
        config.token = Some("keep-private".to_owned());
        config.settings.cluster_password = Some(Some("keep-private".into()));
        config.settings.cluster_key = Some(Some("keep-private".into()));
        let Prepared::Rust(rust) = resolve(Some((&config).into()), None, false)? else {
            panic!()
        };
        let Prepared::Game { staging, .. } = resolve(Some((&config).into()), None, true)? else {
            panic!()
        };
        let game = super::super::read_vanilla_room(staging.path())?;
        let room = RoomReader::open(staging.path())?;
        for file in [
            "cluster.ini",
            "cluster_token.txt",
            "Master/server.ini",
            "Caves/server.ini",
        ] {
            assert!(!room.read_text(file)?.contains("keep-private"));
        }
        for (a, b) in rust.shards().iter().zip(game.shards()) {
            assert_eq!(a.level, b.level);
        }
        let [surface, cave] = rust.shards() else {
            panic!()
        };
        let surface = &surface.level["overrides"];
        let cave = &cave.level["overrides"];
        assert_eq!(surface.as_object().unwrap().len(), 201);
        assert_eq!(cave.as_object().unwrap().len(), 134);
        assert_eq!(surface["season_start"], "winter");
        assert_eq!(cave["season_start"], "default");
        assert_eq!(surface["roads"], "default");
        assert_eq!(cave["roads"], "never");
        Ok(())
    }

    #[test]
    fn an_existing_world_keeps_its_shard_identity_and_sparse_settings() -> Result<()> {
        let mut config = ClusterConfig::default();
        let mut underground = config.shards.remove("Caves").unwrap();
        underground.settings.name = Some(Some("Hollows".into()));
        underground.settings.id = Some(Some(7));
        config.shards.insert("Lower".into(), underground);
        let mut files = config.to_files()?;
        files.insert(
            "Master/save/shardindex".into(),
            b"return {server={},session_id='existing'}".to_vec(),
        );
        let save = Save::from_files(files)?;
        let Prepared::Rust(room) = resolve(Some(save.into()), None, false)? else {
            panic!()
        };
        let [surface, cave] = room.shards() else {
            panic!()
        };
        assert_eq!(surface.level["overrides"].as_object().unwrap().len(), 11);
        assert_eq!(cave.level["overrides"].as_object().unwrap().len(), 7);
        assert_eq!(cave.name, "Lower");
        assert_eq!(cave.advertised_name.as_deref(), Some("Hollows"));
        assert_eq!(cave.id, Some(7));
        Ok(())
    }

    async fn freeze(job: &NativeJob) -> Result<FrozenSource> {
        let save = Save::open(&job.source).await?;
        let Prepared::Game { staging, .. } = resolve(Some(save.into()), None, true)? else {
            unreachable!()
        };
        prepare::freeze(&NativeJob {
            source: staging.path().to_owned(),
            ..job.clone()
        })
    }

    #[tokio::test]
    async fn native_world_presets_follow_only_the_source_mod_settings() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let (job, _) = sleeping_game(&tmp)?;
        fs::create_dir(job.install.join("mods"))?;
        let settings = job.install.join("mods/modsettings.lua");
        fs::write(&settings, "local x = 'localmap'; ForceEnableMod(x)")?;
        let dir = Path::new("Master/save/world_presets");
        let presets = job.source.join(dir);
        fs::create_dir_all(presets.join("nested"))?;
        for name in [
            "CUSTOM_A.wgp",
            "CUSTOM_B.wsp",
            "nested/CUSTOM_C.wsp",
            "private.wgp",
            "CUSTOM_D.txt",
        ] {
            fs::write(presets.join(name), name)?;
        }
        let frozen = freeze(&job).await?;
        assert!(!frozen.template.join(dir).exists());
        assert!(fs::read(frozen.template.join("mods/modsettings.lua"))?.is_empty());
        fs::create_dir(job.source.join("mods"))?;
        let local = job.source.join("mods/modsettings.lua");
        fs::rename(settings, &local)?;
        let frozen = freeze(&job).await?;
        let copied = frozen.template.join(dir);
        assert!(copied.join("CUSTOM_A.wgp").is_file());
        assert!(copied.join("CUSTOM_B.wsp").is_file());
        assert_eq!(copied.read_dir()?.count(), 2);
        std::os::unix::fs::symlink(
            job.install.join("version.txt"),
            presets.join("CUSTOM_LINK.wgp"),
        )?;
        assert!(freeze(&job).await.is_err());
        fs::write(local, "EnableModDebugPrint()")?;
        assert!(!freeze(&job).await?.template.join(dir).exists());
        Ok(())
    }

    #[tokio::test]
    async fn native_world_presets_follow_mod_overrides_per_shard() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let (job, _) = sleeping_game(&tmp)?;
        ClusterConfig::default().save(&job.source)?;
        let preset = Path::new("save/world_presets/CUSTOM_A.wgp");
        for shard in ["Master", "Caves"] {
            let path = job.source.join(shard).join(preset);
            fs::create_dir_all(path.parent().unwrap())?;
            fs::write(path, shard)?;
        }
        for (script, modded) in [
            ("local on = true; return {localmap={enabled=on}}", true),
            ("return {localmap={enabled=true}}", true),
            ("return {localmap={enabled=false}}", false),
        ] {
            fs::write(job.source.join("Master/modoverrides.lua"), script)?;
            let frozen = freeze(&job).await?;
            assert_eq!(
                frozen.template.join("Master").join(preset).is_file(),
                modded
            );
            assert!(!frozen.template.join("Caves").join(preset).exists());
        }
        Ok(())
    }

    #[tokio::test]
    async fn native_world_presets_follow_active_references_without_following_save_links()
    -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let (job, _) = sleeping_game(&tmp)?;
        fs::write(
            job.source.join("cluster.ini"),
            "[MISC]\nmods_enabled=false\n",
        )?;
        let shard = job.source.join("Master");
        let world = shard.join("worldgenoverride.lua");
        fs::write(
            &world,
            "return {override_enabled=true,worldgen_preset='CUSTOM_FROST'}",
        )?;
        assert!(freeze(&job).await.is_err());
        let save = tmp.path().join("private");
        let presets = save.join("world_presets");
        fs::create_dir_all(&presets)?;
        let used = "CUSTOM_FROST.wgp";
        let unused = "CUSTOM_FROST.wsp";
        fs::write(
            presets.join(used),
            "return {baseid='SURVIVAL_TOGETHER',name='Frost',desc='',overrides={}}",
        )?;
        fs::write(presets.join(unused), "private")?;
        std::os::unix::fs::symlink(&save, shard.join("save"))?;
        assert!(freeze(&job).await.is_err());
        fs::remove_file(shard.join("save"))?;
        fs::rename(save, shard.join("save"))?;
        for dynamic in [false, true] {
            if dynamic {
                fs::write(
                    &world,
                    "local p = 'CUSTOM_FROST' return {override_enabled=true,preset=p}",
                )?;
            }
            let frozen = freeze(&job).await?;
            let (_work, prepared) = prepare::prepare(&frozen, &job)?;
            let output = tmp.path().join(format!("published-{dynamic}"));
            prepare::stage_room(&prepared, &frozen, &output, || Ok(()))?.publish()?;
            let dir = output.join("Master/save/world_presets");
            assert!(dir.join(used).is_file());
            assert_eq!(dir.join(unused).exists(), dynamic);
        }
        Ok(())
    }

    #[tokio::test]
    async fn dynamic_lua_is_local_only_and_staged_byte_for_byte() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let (job, _) = sleeping_game(&temp)?;
        let world = "Master/worldgenoverride.lua";
        let preset = "Master/save/world_presets/CUSTOM_FROST.wgp";
        let script = b"local p = 'CUSTOM_FROST' return {override_enabled=true,preset=p}";
        fs::write(job.source.join(world), script)?;
        fs::create_dir(job.source.join("Master/save"))?;
        let save = Save::open(&job.source).await?;
        let err = resolve(Some((&save).into()), None, false).err().unwrap();
        assert_eq!(Error::from(err).code, ErrorCode::Unsupported);
        let err = resolve(Some((&save).into()), Some(Location::Surface), true)
            .err()
            .unwrap();
        assert_eq!(Error::from(err).code, ErrorCode::Unsupported);
        fs::write(
            job.source.join("cluster.ini"),
            "[GAMEPLAY]\nmax_players=10\n[NETWORK]\nwhitelist_slots=25\n",
        )?;
        let error = resolve(Some(save.into()), None, true).err().unwrap();
        assert!(error.to_string().contains("whitelist_slots"), "{error:#}");
        fs::remove_file(job.source.join("cluster.ini"))?;
        fs::remove_file(job.source.join("Master/server.ini"))?;
        fs::write(
            job.source.join("Master/save/shardindex"),
            "return {server={max_players=10},world={options={location='cave'}}}",
        )?;
        let save = Save::open(&job.source).await?;
        let Prepared::Game { staging, .. } = resolve(Some(save.into()), None, true)? else {
            panic!()
        };
        let room = RoomReader::open(staging.path())?;
        assert_eq!(
            room.read_ini("cluster.ini")?["gameplay"]["max_players"],
            "10"
        );
        assert_eq!(fs::read(staging.path().join(world))?, script);
        let mut files = ClusterConfig::default().to_files()?;
        files.insert(world.into(), script.to_vec());
        let save = Save::from_files(files.clone())?;
        let err = resolve(Some(save.into()), None, true).err().unwrap();
        assert_eq!(Error::from(err).code, ErrorCode::Unsupported);
        files.insert(
            world.into(),
            b"return {override_enabled=true,worldgen_preset='CUSTOM_FROST'}".to_vec(),
        );
        let config = ClusterConfig::from_files(&files)?;
        let err = resolve(Some(config.into()), None, true).err().unwrap();
        assert!(err.to_string().contains("CUSTOM_FROST.wgp"));
        files.insert(preset.into(), script.to_vec());
        let save = Save::from_files(files)?;
        let err = resolve(Some(save.into()), None, true).err().unwrap();
        assert_eq!(Error::from(err).code, ErrorCode::Unsupported);
        Ok(())
    }
}
