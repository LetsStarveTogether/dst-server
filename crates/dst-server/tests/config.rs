use std::{fs, path::Path};

use dst_server::{
    ClusterConfig, ErrorCode,
    config::{
        ClusterSettings, ConfigFiles, ModOverrides, ModSettings, RoomPreset, ShardSettings,
        WorkshopDownloads, WorldgenOverride,
    },
    rooms::Catalog,
};
use serde_json::json;

fn native_room(
    files: impl IntoIterator<Item = (impl AsRef<Path>, impl AsRef<[u8]>)>,
) -> std::io::Result<tempfile::TempDir> {
    let root = tempfile::tempdir()?;
    for (path, data) in files {
        let file = root.path().join(path);
        fs::create_dir_all(file.parent().unwrap())?;
        fs::write(file, data)?;
    }
    Ok(root)
}

#[test]
fn client_defaults_do_not_rename_existing_templates() -> anyhow::Result<()> {
    let mut config = ClusterConfig::default();
    config.settings.max_players = Some(12);
    config.settings.pvp = Some(false);
    config.settings.pause_when_empty = Some(true);
    config.settings.idle_timeout = Some(0);
    config.validate()?;
    for (shard, preset, master) in [
        ("Master", "SURVIVAL_TOGETHER", true),
        ("Caves", "DST_CAVE", false),
    ] {
        let shard = &config.shards[shard];
        assert_eq!(shard.settings.is_master(), master);
        assert!(shard.settings.encode_user_path());
        let world = shard.world().unwrap();
        assert_eq!(world.settings_preset().as_deref(), Some(preset));
        assert_eq!(world.worldgen_preset().as_deref(), Some(preset));
    }
    let files = config.to_files()?;
    assert_eq!(ClusterConfig::from_files(&files)?, config);
    let old = Catalog::native().preset("FOREST_CAVES")?.build()?;
    assert!(old.shards.contains_key("forest") && old.shards.contains_key("cave"));
    assert_eq!(old.token, None);
    let effective = config.resolve()?;
    assert_eq!(effective.settings.max_players, Some(12));
    assert_eq!(effective.settings.idle_timeout, Some(0));
    assert_eq!(effective.settings.pvp, Some(false));
    assert_eq!(ClusterConfig::parse("{}")?, ClusterConfig::default());
    assert!(ClusterConfig::parse(r#"{"shards":{}}"#).is_err());
    Ok(())
}

#[test]
fn trusted_json_and_native_files_keep_credentials_but_display_masks_them() -> anyhow::Result<()> {
    let mut config = ClusterConfig {
        token: Some("private-token".into()),
        adminlist: Some("private-owner\n".into()),
        ..Default::default()
    };
    config.settings.cluster_password = Some(Some("private-password".into()));
    config.settings.cluster_key = Some(Some("private-key".into()));
    let master = config.shards.get_mut("Master").unwrap();
    master.settings.cluster_key = Some(Some("private-key".into()));
    master.settings.encode_user_path = Some(false);
    let mut deployment = dst_server::config::DeploymentOptions::default();
    deployment
        .environment
        .insert("API_KEY".into(), "private-key".into());
    assert_eq!(
        deployment.to_value()["environment"]["API_KEY"],
        "private-key"
    );
    for display in [
        format!("{deployment:?}"),
        serde_json::to_string(&deployment)?,
        format!("{config:?}"),
        serde_json::to_string(&config)?,
        serde_json::to_string(&config.settings)?,
        serde_json::to_string(&config.shards)?,
    ] {
        assert!(!display.contains("private-"));
    }
    let json = tempfile::NamedTempFile::new_in(".")?;
    fs::write(json.path(), config.render()?)?;
    assert_eq!(
        ClusterConfig::from_file(json.path().file_name().unwrap())?,
        config
    );
    let root = native_room(config.to_files()?)?;
    assert_eq!(ClusterConfig::from_dir(root.path())?, config);
    assert_eq!(
        ClusterSettings::from_file(root.path().join("cluster.ini"))?,
        config.settings
    );
    assert_eq!(
        ShardSettings::from_file(root.path().join("Master/server.ini"))?,
        config.shards["Master"].settings
    );
    assert_eq!(
        WorldgenOverride::from_file(root.path().join("Caves/worldgenoverride.lua"))?,
        config.shards["Caves"].world().unwrap()
    );
    Ok(())
}

#[test]
fn applying_memory_files_and_directories_preserves_omitted_empty_and_replaced_files()
-> anyhow::Result<()> {
    for value in [None, Some(""), Some("new")] {
        let mut input = ClusterConfig {
            token: value.map(str::to_owned),
            mod_settings: value.map(|v| ModSettings {
                force_enabled: Some(if v.is_empty() { vec![] } else { vec![v.into()] }),
                ..Default::default()
            }),
            downloads: value.map(|v| WorkshopDownloads {
                items: Some(if v.is_empty() { vec![] } else { vec![42] }),
                ..Default::default()
            }),
            ..Default::default()
        };
        input.settings.cluster_password = value.map(|v| (!v.is_empty()).then(|| v.to_owned()));
        input.shards.get_mut("Caves").unwrap().mods = match value {
            None => None,
            Some("") => Some(ModOverrides::default()),
            _ => Some(ModOverrides::parse("return {new={enabled=true}}")?),
        };
        input.shards.get_mut("Master").unwrap().world = match value {
            None => None,
            Some("") => Some(None),
            _ => input.shards["Master"].world.clone(),
        };
        let files = input.to_files()?;
        for name in [
            "cluster_token.txt",
            "mods/modsettings.lua",
            "mods/dedicated_server_mods_setup.lua",
            "Caves/modoverrides.lua",
        ] {
            assert_eq!(
                files.contains_key(Path::new(name)),
                value.is_some(),
                "{name}"
            );
        }
        let source = native_room(&files)?;
        for config in [
            input.resolve()?,
            input,
            ClusterConfig::from_files(&files)?,
            ClusterConfig::from_dir(source.path())?,
        ] {
            let directory = tempfile::tempdir()?;
            let root = directory.path();
            let mut original = ClusterConfig {
                token: Some("old".into()),
                mod_settings: Some(ModSettings::parse("ForceEnableMod('old')")?),
                downloads: Some(WorkshopDownloads::parse("ServerModSetup('11')")?),
                ..Default::default()
            };
            original.shards.get_mut("Caves").unwrap().mods =
                Some(ModOverrides::parse("return {old={enabled=true}}")?);
            original.settings.cluster_password = Some(Some("old".into()));
            original.save(root)?;
            config.save(root)?;
            let applied = ClusterConfig::from_dir(root)?;
            let expected = value.unwrap_or("old");
            assert_eq!(applied.token.as_deref(), Some(expected));
            assert_eq!(
                applied.settings.cluster_password().as_deref().unwrap_or(""),
                expected
            );
            assert_eq!(
                applied.mod_settings.unwrap().force_enabled().join(""),
                expected
            );
            let cave_mods = applied.shards["Caves"].mods().entries();
            assert_eq!(cave_mods.keys().cloned().collect::<String>(), expected);
            let expected_items = match value {
                None => vec![11],
                Some("") => vec![],
                _ => vec![42],
            };
            assert_eq!(applied.downloads.unwrap().items(), expected_items);
            assert_eq!(
                root.join("Master/worldgenoverride.lua").exists(),
                value != Some("")
            );
        }
    }
    Ok(())
}

#[test]
fn inheritance_precedes_field_relationships_and_explicit_values_win() -> anyhow::Result<()> {
    let settings = ClusterSettings::parse("[NETWORK]\nwhitelist_slots=20\n")?;
    assert!(settings.validate().is_err());
    let preset = RoomPreset::from_value(
        json!({"shards":{"Main":{"settings":{}}},"settings":{"max_players":32}}),
    )?;
    let patch = RoomPreset {
        settings: Some(settings),
        ..Default::default()
    };
    let built = RoomPreset::compose(&[preset, patch])?.build()?;
    assert_eq!(built.settings.whitelist_slots, Some(20));
    assert_eq!(built.token, None);
    assert!(built.shards["Main"].mods.is_none());

    let mut files = ConfigFiles::from([
        (
            "cluster.ini".into(),
            b"[NETWORK]\nwhitelist_slots=20\n[GAMEPLAY]\npvp=false\n".to_vec(),
        ),
        (
            "Surface/server.ini".into(),
            b"[SHARD]\nis_master=true\n".to_vec(),
        ),
        (
            "Surface/save/shardindex".into(),
            b"return {server={max_players=32,pvp=true}}".to_vec(),
        ),
    ]);
    let merged = ClusterConfig::from_files(&files)?;
    assert_eq!(merged.settings.max_players, Some(32));
    assert_eq!(merged.settings.pvp, Some(false));
    files
        .get_mut(Path::new("cluster.ini"))
        .unwrap()
        .extend_from_slice(b"max_players=16\n");
    assert!(ClusterConfig::from_files(&files).is_err());
    Ok(())
}

#[test]
fn editable_replacement_retains_shard_identity_and_honors_optional_key_clears() -> anyhow::Result<()>
{
    let original = ClusterConfig::from_value(json!({
        "settings":{"cluster_key":"private-old"},
        "shards":{"Surface":{"settings":{
            "id":1,"name":"Above","server_port":12001,"encode_user_path":false
        }}}
    }))?;
    let mut replacement = ClusterConfig::from_value(json!({
        "shards":{"Surface":{"settings":{},"world":null,"level":null}}
    }))?;
    for key in [None, Some(None), Some(Some("private-new".to_owned()))] {
        let directory = tempfile::tempdir()?;
        original.save(directory.path())?;
        replacement.settings.cluster_key = key.clone();
        let mut files = replacement.to_files()?;
        let overrides = [
            "Surface/worldgenoverride.lua",
            "Surface/leveldataoverride.lua",
        ];
        for path in overrides {
            fs::write(directory.path().join(path), "return {}")?;
        }
        let level = files
            .get_mut(Path::new("Surface/leveldataoverride.lua"))
            .unwrap();
        *level = std::str::from_utf8(level)?
            .replace('\n', "\r\n")
            .into_bytes();
        files.insert(
            "Surface/save/shardindex".into(),
            b"return {server={}}".to_vec(),
        );
        let parsed = ClusterConfig::from_files(&files)?;
        assert_eq!(parsed.shards["Surface"].world, Some(None));
        assert_eq!(parsed.shards["Surface"].level, Some(None));
        parsed.save(directory.path())?;
        for path in overrides {
            assert!(!directory.path().join(path).exists());
        }
        let saved = ClusterConfig::from_dir(directory.path())?;
        assert_eq!(
            saved.settings.cluster_key,
            key.or(original.settings.cluster_key.clone())
        );
        assert_eq!(
            saved.shards["Surface"].settings,
            original.shards["Surface"].settings
        );
    }
    let mut multi = ClusterConfig::default();
    multi.settings.cluster_key = Some(None);
    assert_eq!(multi.validate().unwrap_err().code, ErrorCode::Invalid);
    Ok(())
}

#[test]
fn sparse_save_keeps_the_native_shard_and_never_revives_old_overrides() -> anyhow::Result<()> {
    let server = "[SHARD]\nid=1\nname=Surface\n[ACCOUNT]\nencode_user_path=false\n";
    let index = "return {server={max_players=32},enabled_mods={old={enabled=true}},
        world={options={id='SAVED',name='World',desc='',location='forest',overrides={task_set='default'}}}}";
    let root = native_room([
        ("Master/server.ini", server),
        ("Master/save/shardindex", index),
    ])?;
    let path = root.path();
    let mut patch = ClusterConfig::from_value(json!({
        "settings": {"whitelist_slots":20}, "shards":{"Master":{"settings":{}}}
    }))?;
    assert_eq!(patch.save(path)?, [Path::new("cluster.ini")]);
    let mut saved = ClusterConfig::from_dir(path)?;
    assert_eq!(saved.settings.max_players(), 32);
    assert!(!saved.shards["Master"].settings.encode_user_path());
    assert!(saved.shards["Master"].mods.is_none());
    assert!(saved.shards["Master"].level.is_none());
    saved.settings.max_players = Some(24);
    assert_eq!(saved.save(path)?, [Path::new("cluster.ini")]);
    assert_eq!(fs::read_to_string(path.join("Master/server.ini"))?, server);
    patch.settings.max_players = Some(16);
    assert!(patch.save(path).is_err());
    assert_eq!(ClusterConfig::from_dir(path)?, saved);
    Ok(())
}

#[test]
fn changing_mode_checks_the_world_that_would_stay_on_disk() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let catalog = Catalog::native();
    catalog.preset("FOREST")?.build()?.save(root.path())?;
    let original = ClusterConfig::from_dir(root.path())?;
    let mut patch = catalog.preset("LAVAARENA")?.build()?;
    let mut shard = patch.shards.remove("xforge").unwrap();
    shard.world = None;
    patch.shards.insert("forest".into(), shard);
    assert!(patch.save(root.path()).is_err());
    assert_eq!(ClusterConfig::from_dir(root.path())?, original);
    Ok(())
}

#[test]
fn derived_downloads_keep_extra_items_and_explicit_empty_lua_fields() -> anyhow::Result<()> {
    let source = native_room([
        ("Master/server.ini", ""),
        ("Master/modoverrides.lua", "return load_mods()"),
        ("mods/modsettings.lua", "load_mods()"),
    ])?;
    let target = tempfile::tempdir()?;
    let config = ClusterConfig::from_value(json!({
        "mod_settings":{"debug_print":false, "force_enabled":[]},
        "shards":{"Master":{"settings":{}, "world":{"settings_preset":null},
            "mods":{"entries":{"workshop-42":{"enabled":true}}}}}
    }))?;
    config.save(source.path())?;
    let setup = source.path().join("mods/dedicated_server_mods_setup.lua");
    assert_eq!(WorkshopDownloads::from_file(&setup)?.items(), [42]);
    let saved = ClusterConfig::from_dir(source.path())?;
    assert_eq!(saved.downloads, None);
    assert!(saved.save(source.path())?.is_empty());
    assert_eq!(saved.mod_settings, config.mod_settings);
    assert_eq!(
        saved.shards["Master"].world().unwrap().settings_preset,
        Some(None)
    );
    let extras =
        WorkshopDownloads::parse("ServerModSetup('777')\nServerModCollectionSetup('888')")?;
    let mut original = config;
    original.downloads = Some(extras.clone());
    original.save(target.path())?;
    saved.save(target.path())?;
    assert_eq!(
        ClusterConfig::from_dir(target.path())?.downloads,
        Some(extras)
    );
    Ok(())
}

#[test]
fn reject_unsafe_inputs_without_exposing_values_or_running_lua() -> anyhow::Result<()> {
    assert!(
        !ClusterConfig::parse(r#"{"token":"private-value","token":""}"#)
            .unwrap_err()
            .to_string()
            .contains("private-value")
    );
    assert!(ClusterConfig::from_value(json!({"shards":{"..":{"settings":{}}}})).is_err());
    assert!(ClusterSettings::parse("[GAMEPLAY]\nmax_players=65\n").is_err());
    assert_eq!(
        ModSettings::parse("ApplyServerMods()").unwrap_err().code,
        ErrorCode::Unsupported
    );
    assert_eq!(
        WorkshopDownloads::parse("ReadWorkshopItems()")
            .unwrap_err()
            .code,
        ErrorCode::Unsupported
    );
    assert_eq!(
        ModSettings::parse("ForceEnableMod(false)")
            .unwrap_err()
            .code,
        ErrorCode::Invalid
    );
    for invalid in [
        "return {preset='x',preset='y'}",
        "local p =\nreturn {preset=p}",
        "return {preset=false}",
    ] {
        assert_eq!(
            WorldgenOverride::parse(invalid).unwrap_err().code,
            ErrorCode::Invalid
        );
    }
    assert_eq!(
        WorldgenOverride::parse("return {preset=choose()}")
            .unwrap_err()
            .code,
        ErrorCode::Unsupported
    );
    let mut files = ClusterConfig::default().to_files()?;
    let source = "local p = 'CUSTOM_FROST'\nreturn { override_enabled=true, preset=p }";
    assert_eq!(
        WorldgenOverride::parse(source).unwrap_err().code,
        ErrorCode::Unsupported
    );
    files.insert("Master/worldgenoverride.lua".into(), source.into());
    let error = ClusterConfig::from_files(&files).unwrap_err();
    assert_eq!(error.code, ErrorCode::Unsupported);
    assert!(!error.to_string().contains("CUSTOM_FROST"));
    files.insert("../secret".into(), vec![]);
    assert_eq!(
        ClusterConfig::from_files(&files).unwrap_err().code,
        ErrorCode::Invalid
    );
    Ok(())
}
