use super::*;
use crate::files::RoomLock;
use std::fs;

#[test]
fn native_configuration_limits_apply_across_shards() -> Result<()> {
    let mut files = BTreeMap::from([(
        PathBuf::from("cluster.ini"),
        b"[SHARD]\nshard_enabled = true\nmaster_ip = localhost\ncluster_key = shared\n".to_vec(),
    )]);
    let mut mods = String::from("return { sample = { configuration_options = {");
    for i in 0..8200 {
        write!(mods, "key{i}=1,")?;
    }
    mods.push_str("} } }");
    for i in 0..8 {
        let dir = PathBuf::from(format!("Shard{i}"));
        let ini = format!(
            "[SHARD]\nis_master = {}\nname = Shard{i}\n[NETWORK]\nserver_port = {}\n[STEAM]\nmaster_server_port = {}\n",
            i == 0,
            11000 + i,
            27016 + i,
        );
        files.insert(dir.join("server.ini"), ini.into_bytes());
        files.insert(dir.join("modoverrides.lua"), mods.as_bytes().to_vec());
        if i == 1 {
            ClusterConfig::from_files(&files)?;
        }
    }
    let error = ClusterConfig::from_files(&files).unwrap_err();
    assert!(error.to_string().contains("complexity limit"), "{error:#}");
    Ok(())
}

#[test]
fn bundled_templates_round_trip_through_native_files() -> Result<()> {
    let templates = crate::rooms::Catalog::lst().template_names();
    assert!(!templates.is_empty());
    for name in templates {
        let directory = tempfile::tempdir()?;
        let cluster = crate::rooms::Catalog::lst()
            .validated_template(name, 0, Some("private-token"), Some("private-key"), None)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        let expected = cluster.files()?;
        match name {
            "forge" => assert_eq!(cluster.resolved()["settings"]["game_mode"], "lavaarena"),
            "gorge" => assert_eq!(cluster.resolved()["settings"]["game_mode"], "quagmire"),
            _ => {}
        }
        let expanded = ClusterConfig::from_value(cluster.resolved())?.files()?;
        for (path, source) in &expected {
            if matches!(
                path.file_name().and_then(|name| name.to_str()),
                Some("worldgenoverride.lua" | "leveldataoverride.lua")
            ) {
                assert_eq!(
                    lua::parse_return_table(&expanded[path])?,
                    lua::parse_return_table(source)?,
                    "{name}: {}",
                    path.display()
                );
            }
        }
        let mut room = RoomLock::try_acquire(directory.path())?;
        cluster
            .save(&mut room.while_stopped(), files::PermissionFiles::Preserve)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        let loaded = ClusterConfig::load(&room).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(loaded.files()?, expected, "{name}");
        assert!(
            loaded
                .save(&mut room.while_stopped(), files::PermissionFiles::Preserve)?
                .is_empty(),
            "{name}"
        );
        let public = serde_json::to_string(&loaded)?;
        assert!(!public.contains("private-key") && !public.contains("private-token"));
        assert!(loaded.as_value()["token"] == "private-token");
    }
    Ok(())
}

#[test]
fn event_modes_require_matching_levels_and_enabled_presets() {
    let mut cluster = crate::rooms::Catalog::lst()
        .validated_template("gorge", 0, None, None, None)
        .unwrap()
        .into_value();
    let level = cluster["shards"]["gorge"]["level"].take();
    assert!(ClusterConfig::from_ref(&cluster).is_err());
    cluster["shards"]["gorge"]["level"] = level;
    for preset in [
        "preset='LAVAARENA'",
        "worldgen_preset='LAVAARENA'",
        "settings_preset='LAVAARENA'",
        "worldgen_preset='MOD_PRESET',settings_preset='DST_CAVE'",
    ] {
        let world =
            WorldgenOverride::parse(&format!("return {{override_enabled=true,{preset}}}")).unwrap();
        cluster["shards"]["gorge"]["world"] = world.into_value();
        assert!(ClusterConfig::from_ref(&cluster).is_err(), "{preset}");
        cluster["shards"]["gorge"]["world"]["enabled"] = json!(false);
        ClusterConfig::from_ref(&cluster).unwrap();
    }
    cluster["shards"]["gorge"]["world"] = json!({"worldgen_preset":"MOD_PRESET"});
    ClusterConfig::from_ref(&cluster).unwrap();
}

#[test]
fn resolved_sharding_matches_the_native_files_when_the_flag_is_omitted() -> Result<()> {
    let mut value = json!({
        "settings":{"master_ip":"127.0.0.1"},
        "shards":{
            "Master":{"settings":{}},
            "Caves":{"settings":{"is_master":false,"name":"Caves","server_port":11000,"master_server_port":27017}}
        }
    });
    let cluster = ClusterConfig::from_value(value.clone())?;
    assert!(
        cluster.as_value()["settings"]
            .get("shard_enabled")
            .is_none()
    );
    let expanded = cluster.resolved();
    assert_eq!(expanded["settings"]["shard_enabled"], true);
    let directory = tempfile::tempdir()?;
    let mut room = RoomLock::try_acquire(directory.path())?;
    ClusterConfig::from_value(expanded)?
        .save(&mut room.while_stopped(), files::PermissionFiles::Preserve)?;
    assert_eq!(
        ClusterConfig::load(&room)?.as_value()["settings"]["shard_enabled"],
        true
    );
    value["settings"]["shard_enabled"] = json!(false);
    assert!(ClusterConfig::from_value(value).is_err());
    Ok(())
}

#[test]
fn expanding_a_preset_keeps_inherited_room_settings() -> Result<()> {
    let base = RoomPreset(crate::rooms::Catalog::native().preset("FOREST_CAVES")?);
    let weekend =
        json!({"settings":{"cluster_name":"Weekend","cluster_password":"fixture","pvp":true}});
    let capacity = json!({"settings":{"max_players":12,"cluster_password":null}});
    let parts = [
        base,
        RoomPreset::from_value(weekend)?,
        RoomPreset::from_value(resolved("RoomPreset", &capacity)?)?,
    ];
    let cluster = RoomPreset::compose(&parts)?.build(None, None, None)?;
    let settings = cluster.data().settings();
    assert_eq!(settings.cluster_name().as_deref(), Some("Weekend"));
    assert_eq!(settings.cluster_password, Some(None));
    assert!(settings.pvp() && settings.shard_enabled());
    assert_eq!(settings.max_players(), 12);
    Ok(())
}

#[test]
fn preset_relationships_are_checked_when_the_cluster_is_built() -> Result<()> {
    let base = RoomPreset::from_value(json!({
        "settings":{"max_players":32, "steam_group_id":123, "master_ip":"localhost"},
        "shards":{
            "forest":{"settings":{}},
            "caves":{"settings":{
                "is_master":false, "name":"Caves", "server_port":11000, "master_server_port":27017
            }}
        }
    }))?;
    let patch = RoomPreset::from_value(json!({
        "settings":{"whitelist_slots":20, "steam_group_only":true},
        "shards":{"caves":{"settings":{"id":2}}}
    }))?;
    let composed = RoomPreset::compose(&[base, patch])?;
    let overrides = Map::from_iter([
        ("steam_group_admins".into(), true.into()),
        ("cluster_key".into(), false.into()),
    ]);
    let error = RoomPreset::settings_patch(overrides.clone(), None).unwrap_err();
    assert_eq!(
        error.to_string(),
        "invalid ClusterConfig at settings.cluster_key"
    );
    let final_settings = RoomPreset::settings_patch(overrides, Some("shared"))?;
    let cluster = composed
        .build(None, Some("shared"), Some(final_settings))?
        .into_value();
    assert_eq!(cluster["settings"]["cluster_key"], "shared");
    assert_eq!(cluster["settings"]["whitelist_slots"], 20);
    assert_eq!(cluster["settings"]["steam_group_id"], 123);
    assert_eq!(cluster["settings"]["steam_group_admins"], true);
    assert_eq!(cluster["shards"]["caves"]["settings"]["id"], 2);

    let invalid = RoomPreset::from_value(json!({"settings":{"steam_group_id":0}}))?;
    let invalid = RoomPreset::compose(&[composed, invalid])?;
    assert!(invalid.build(None, None, None).is_err());
    for fields in [
        json!({"settings":{"whitelist_slots":"twenty"}}),
        json!({"settings":{"master_ip":"not a host"}}),
        json!({"shards":{"..":{"settings":{}}}}),
        json!({"mods":{"entries":{"bad/name":{}}}}),
    ] {
        assert!(RoomPreset::from_value(fields).is_err());
    }
    Ok(())
}

#[test]
fn preset_mods_apply_in_order_to_existing_and_future_shards() -> Result<()> {
    let patch = RoomPreset::from_value(json!({
        "mods":{"client_mods_disabled":true, "entries":{
            "local":{"enabled":true, "configuration_options":{"mode":1}}
        }},
        "shards":{"forest":{"settings":{}, "mods":{
            "client_mods_disabled":null, "entries":{"local":{"enabled":false}}
        }}}
    }))?;
    let catalog = crate::rooms::Catalog::native();
    let base = RoomPreset::compose(&[RoomPreset(catalog.preset("FOREST")?), patch])?;
    let cluster = base.build(None, None, None)?.into_value();
    assert_eq!(
        cluster["shards"]["forest"]["mods"],
        json!({
            "client_mods_disabled":null, "entries":{"local":{"enabled":false}}
        })
    );
    let global = base.as_value()["mods"].clone();
    let patch = |entries| {
        RoomPreset::from_value(json!({"shards":{"forest":{
            "settings":{}, "mods":{"entries":entries}
        }}}))
    };
    let cluster = RoomPreset::compose(&[
        base,
        patch(json!({}))?,
        patch(json!({"other":{"enabled":true}}))?,
    ])?;
    let cluster = RoomPreset::compose(&[cluster, RoomPreset(catalog.preset("CAVES")?)])?
        .build(None, None, None)?
        .into_value();
    assert_eq!(
        cluster["shards"]["forest"]["mods"]["entries"],
        json!({"other":{"enabled":true}})
    );
    assert_eq!(cluster["shards"]["cave"]["mods"], global);
    assert_eq!(global["entries"]["local"]["enabled"], true);
    Ok(())
}

#[test]
fn loaded_world_patches_keep_unmentioned_native_and_custom_values() -> Result<()> {
    let world = |values| {
        RoomPreset::from_value(json!({"shards":{"forest":{
            "settings":{}, "world":{"overrides":{"kind":"loaded_forest", "values":values}}
        }}}))
    };
    let ordinary = RoomPreset::from_value(json!({"shards":{"forest":{
        "settings":{},"world":{"overrides":{"kind":"forest","values":{"day":"onlynight"}}}
    }}}))?;
    let parts = [
        ordinary.clone(),
        world(json!({"islands":"always", "density":0.5, "feature":true}))?,
        ordinary,
        world(json!({"islands":null, "density":0.75}))?,
    ];
    let cluster = RoomPreset::compose(&parts)?
        .build(None, None, None)?
        .into_value();
    assert_eq!(
        cluster["shards"]["forest"]["world"]["overrides"]["values"],
        json!({"day":"onlynight", "islands":null, "density":0.75, "feature":true})
    );
    Ok(())
}

#[test]
fn preset_limits_include_mods_copied_into_each_shard() -> Result<()> {
    let shards: Map<_, _> = (0..256)
        .map(|i| (format!("Shard{i}"), json!({"settings":{}})))
        .collect();
    let preset = RoomPreset::from_value(json!({
        "mods":{"entries":{"local":{"configuration_options":{"flags":vec![true;256]}}}},
        "shards":shards
    }))?;
    let build = preset.build(None, None, None).unwrap_err();
    let compose = RoomPreset::compose(&[preset]).unwrap_err();
    for error in [build, compose] {
        assert!(error.to_string().contains("complexity limit"), "{error:#}");
    }
    Ok(())
}

#[test]
fn sparse_composition_preserves_defaults_and_explicit_null() -> Result<()> {
    let base = RoomPreset::from_value(
        json!({"settings":{"cluster_name":"first"},"shards":{"forest":{"settings":{"encode_user_path":false},"world":{"overrides":{"kind":"forest","values":{"day":"onlynight"}}},"mods":{"entries":{"local":{"enabled":true,"configuration_options":{"value":1}}}}}}}),
    )?;
    let patch = RoomPreset::from_value(
        json!({"settings":{"cluster_name":null},"shards":{"forest":{"settings":{"server_port":12000},"world":null}},"mods":{"entries":{"local":{"enabled":false},"other":{"enabled":true}}}}),
    )?;
    let merged = RoomPreset::compose(&[base.clone(), patch])?;
    let cluster = merged.build(Some("token"), Some("key"), None)?;
    assert_eq!(cluster.as_value()["settings"]["cluster_name"], Value::Null);
    assert_eq!(cluster.as_value()["shards"]["forest"]["world"], Value::Null);
    assert_eq!(
        cluster.as_value()["shards"]["forest"]["settings"],
        json!({"encode_user_path":false,"server_port":12000})
    );
    assert_eq!(
        cluster.as_value()["shards"]["forest"]["mods"]["entries"]["local"],
        json!({"enabled":false})
    );
    let preset_only = RoomPreset::from_value(json!({"shards":{"forest":{
        "settings":{}, "world":{"worldgen_preset":"ENDLESS","settings_preset":"ENDLESS"}
    }}}))?;
    let expanded = RoomPreset::from_value(preset_only.resolved())?;
    for preset in [preset_only, expanded] {
        let world =
            &RoomPreset::compose(&[preset, base.clone()])?.as_value()["shards"]["forest"]["world"];
        assert_eq!(world["worldgen_preset"], "ENDLESS");
        assert_eq!(world["settings_preset"], "ENDLESS");
        assert_eq!(
            world["overrides"],
            json!({"kind":"forest","values":{"day":"onlynight"}})
        );
    }
    let caves = RoomPreset::from_value(json!({"shards":{"forest":{
        "settings":{}, "world":{"overrides":{"kind":"cave","values":{}}}
    }}}))?;
    assert!(
        RoomPreset::compose(&[base.clone(), caves])
            .unwrap_err()
            .to_string()
            .contains("different world override kinds")
    );
    assert_eq!(base.as_value()["settings"]["cluster_name"], "first");
    assert!(
        ClusterSettings::from_value(json!({}))?
            .as_value()
            .get("cluster_name")
            .is_none()
    );
    assert_eq!(ClusterSettings::from_value(json!({}))?.render(false)?, "");
    assert_eq!(
        ShardSettings::from_value(json!({}))?.render(true)?,
        "[SHARD]\nis_master = true\n\n[ACCOUNT]\nencode_user_path = true\n"
    );
    Ok(())
}

#[test]
fn saving_writes_default_encoding_and_preserves_explicit_encoding() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    fs::create_dir(root.join("forest"))?;
    fs::write(
        root.join("cluster.ini"),
        "[SHARD]\ncluster_key = existing-key\n",
    )?;
    let server = root.join("forest/server.ini");
    fs::write(&server, "[NETWORK]\nserver_port = 12000\n")?;
    let mut room = RoomLock::try_acquire(root)?;
    let cluster = ClusterConfig::load(&room)?;
    let settings = &cluster.data().shards["forest"].settings;
    assert_eq!(settings.encode_user_path, None);
    assert!(settings.encode_user_path());
    assert!(cluster.files()?[Path::new("forest/server.ini")].contains("encode_user_path = true\n"));
    cluster.save(&mut room.while_stopped(), files::PermissionFiles::Preserve)?;
    assert!(fs::read_to_string(&server)?.contains("encode_user_path = true\n"));

    // Maintenance must repair a file that omits the setting even when its effective value agrees.
    let source = fs::read_to_string(&server)?.replace("encode_user_path = true\n", "");
    fs::write(&server, source)?;
    let cluster = ClusterConfig::load(&room)?;
    assert_eq!(
        cluster.save(&mut room.while_stopped(), files::PermissionFiles::Preserve)?,
        vec![PathBuf::from("forest/server.ini")]
    );
    assert!(
        cluster
            .save(&mut room.while_stopped(), files::PermissionFiles::Preserve)?
            .is_empty()
    );

    let mut data = cluster.into_data();
    data.shards
        .get_mut("forest")
        .unwrap()
        .settings
        .encode_user_path = Some(false);
    let unencoded = ClusterConfig::from_data(data)?;
    unencoded.save(&mut room.while_stopped(), files::PermissionFiles::Preserve)?;
    assert!(fs::read_to_string(&server)?.contains("encode_user_path = false\n"));
    assert_eq!(
        ClusterConfig::load(&room)?.resolved()["shards"]["forest"]["settings"]["encode_user_path"],
        false
    );
    Ok(())
}

#[test]
fn settings_require_objects_at_each_typed_boundary() {
    for (model, value) in [
        ("RoomPreset", json!([])),
        ("ClusterSettings", json!([4])),
        ("WorkshopDownloads", json!([[42]])),
        ("ShardConfig", json!([{}])),
        ("WorldgenOverride", json!({"overrides":["forest",{}]})),
        (
            "WorldgenOverride",
            json!({"overrides":{"kind":"forest","values":[]}}),
        ),
        (
            "WorldgenOverride",
            json!({"overrides":{"kind":"loaded_cave","values":[]}}),
        ),
    ] {
        assert!(validate(model, &value).is_err(), "{model}: {value}");
    }
    let error = ClusterConfig::from_value(json!({
        "shards":{"forest":{"settings":{},"mods":{"entries":{"local":[]}}}}
    }))
    .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("shards.forest.mods.entries.local"),
        "{error}"
    );
}

#[test]
fn native_models_reject_invalid_presence_collections_and_world_values() {
    for (model, value) in [
        ("ShardSettings", json!({"encode_user_path":null})),
        ("ClusterSettings", json!({"autosaver_enabled":null})),
        ("ClusterSettings", json!({"cluster_language":{"zh":null}})),
        ("ForestOverrides", json!({"day":{"onlynight":null}})),
        (
            "WorldgenOverride",
            json!({"overrides":{"kind":{"forest":null},"values":{}}}),
        ),
        ("ClusterConfig", json!({"shards":{}})),
        ("WorkshopDownloads", json!({"items":[1,1]})),
        ("ModSettings", json!({"force_enabled":["local","local"]})),
        (
            "ModOverride",
            json!({"configuration_options":{"value":null}}),
        ),
        ("QuagmireOverrides", json!({"loop_percent":1.01})),
        ("QuagmireOverrides", json!({"loop_percent":-0.01})),
        ("WorldgenOverride", json!({"overrides":{"kind":"forest"}})),
        (
            "WorldgenOverride",
            json!({"overrides":{"kind":"forest","values":{},"unexpected":true}}),
        ),
    ] {
        assert!(validate(model, &value).is_err(), "{model}: {value}");
    }
    for value in [0, 1] {
        validate("QuagmireOverrides", &json!({"loop_percent":value})).unwrap();
    }
    let values = json!({"cluster_name":null,"pvp":false});
    assert_eq!(
        ClusterSettings::from_value(values.clone())
            .unwrap()
            .into_value(),
        values
    );
}

#[test]
fn ini_constraints_and_cross_field_errors_never_echo_credentials() {
    let network = ClusterSettings::parse(
        "[NETWORK]\ntick_rate=1\ncluster_password=PRIVATE\nautosaver_enabled=FaLsE\n",
    )
    .unwrap();
    assert_eq!(network.data().autosaver_enabled, Some(false));
    let steam = ClusterSettings::parse("[STEAM]\nsteam_group_id=18446744073709551615\n").unwrap();
    assert_eq!(steam.data().steam_group_id, Some(u64::MAX));
    for source in [
        "[NETWORK]\nunknown=PRIVATE\n",
        "[NETWORK]\nmax_players=1\n",
        "[NETWORK]\ncluster_password=PRIVATE\ncluster_password=PRIVATE\n",
        "[NETWORK]\ncluster_language=PRIVATE\n",
        "[NETWORK]\ntick_rate=+1\n",
        "[STEAM]\nsteam_group_id=18446744073709551616\n",
        "[MISC]\nmods_enabled=yes\n",
        "[SHARD]\nmaster_port=1023\n",
    ] {
        let error = ClusterSettings::parse(source).unwrap_err();
        assert!(!format!("{error:#}").contains("PRIVATE"), "{error:#}");
    }
    for value in [
        json!({"steam_group_only":true}),
        json!({"max_players":1,"whitelist_slots":2}),
        json!({"tick_rate":61}),
        json!({"bind_ip":"::1"}),
        json!({"cluster_key":"PRIVATE\n"}),
        json!({"cluster_key":"PRIVATE\u{00a0}"}),
        json!({"cluster_password":" PRIVATE"}),
        json!({"max_players":1.0}),
        json!({"steam_group_id":18446744073709551616_f64}),
    ] {
        let error = ClusterSettings::from_value(value).unwrap_err().to_string();
        assert!(!error.contains("PRIVATE"));
    }
    assert!(ShardSettings::from_value(json!({"name":"\u{3000}Caves"})).is_err());
    let settings = ClusterSettings::from_value(json!({"cluster_name":"洞 穴"})).unwrap();
    assert_eq!(
        ClusterSettings::parse(&settings.render(false).unwrap())
            .unwrap()
            .as_value()["cluster_name"],
        "洞 穴"
    );
    let shard = ShardSettings::parse(
        "[SHARD]\nname=\n[STEAM]\nmaster_server_port=27016\n[ACCOUNT]\nencode_user_path=TrUe\n",
    )
    .unwrap();
    assert_eq!(
        shard.as_value(),
        json!({"name":"","master_server_port":27016,"encode_user_path":true})
    );
    assert!(ShardSettings::parse("[STEAM]\nauthentication_port=8766\n").is_err());
    assert!(ShardSettings::from_value(json!({"authentication_port":8766})).is_err());
    for value in [json!({"id":2}), json!({"is_master":false,"id":1})] {
        assert!(ShardSettings::from_value(value).is_err());
    }
}

#[test]
fn native_choices_keep_their_spelling_in_json_and_lua() -> Result<()> {
    let settings = ClusterSettings::parse("[NETWORK]\ncluster_language=zht\n")?;
    assert_eq!(settings.as_value()["cluster_language"], "zht");
    assert_eq!(
        types::ClusterSettings::parse_field("NETWORK", "cluster_language", "ZHT")?,
        "ZHT"
    );
    assert!(ClusterSettings::parse("[NETWORK]\ncluster_language=ZHT\n").is_err());

    let values = json!({
        "extrastartingitems": "15",
        "layout_mode": "LinkNodesByKeys",
        "ocean_seastack": "ocean_often",
        "prefabswaps_start": "highly random",
        "season_start": "autumn|winter|spring|summer"
    });
    let world = WorldgenOverride::from_value(json!({
        "enabled": true,
        "overrides": {"kind": "forest", "values": values}
    }))?;
    let source = world.render()?;
    assert_eq!(lua::parse_return_table(&source)?["overrides"], values);
    assert_eq!(WorldgenOverride::parse(&source)?, world);
    assert!(ForestOverrides::from_value(json!({"extrastartingitems": 15})).is_err());
    assert!(ForestOverrides::from_value(json!({"layout_mode": "link_nodes_by_keys"})).is_err());
    Ok(())
}

#[test]
fn native_mod_calls_and_world_tables_are_static_and_bounded() -> Result<()> {
    let downloads = WorkshopDownloads::parse(
        "ServerModSetup('')\nServerModSetup('42')\nreturn ServerModCollectionSetup('18446744073709551615')",
    )?;
    assert!(WorkshopDownloads::from_value(json!({"items":[42.0]})).is_err());
    assert_eq!(
        downloads.render()?,
        "ServerModSetup(\"42\")\nServerModCollectionSetup(\"18446744073709551615\")\n"
    );
    assert_eq!(
        ModSettings::parse("ForceEnableMod('local')\nreturn EnableModError()")?.render()?,
        "ForceEnableMod(\"local\")\nEnableModError()\n"
    );
    for source in [
        "ServerModSetup('01')",
        "ServerModSetup('18446744073709551616')",
        "local id='42'; ServerModSetup(id)",
        "ServerModSetup([[42]])",
        "return ServerModSetup('1'); return ServerModSetup('2')",
        "os.execute('bad')",
        "ServerModSetup('1')()",
    ] {
        assert!(WorkshopDownloads::parse(source).is_err(), "{source}");
    }
    for name in [
        "0",
        "01",
        " 12",
        "0x1",
        "1e2",
        "NaN",
        "+1",
        "18446744073709551616",
    ] {
        assert!(
            ModSettings::from_value(json!({"force_enabled":[name]})).is_err(),
            "{name}"
        );
    }
    assert!(ModSettings::from_value(json!({"force_enabled":["0xnot-a-number"]})).is_ok());
    assert!(
        ModOverrides::parse(
            "return {['workshop-42']={enabled=true}, ['workshop-43']={enabled=false}}"
        )?
        .workshop_items()
            == BTreeSet::from([42])
    );
    let untyped = WorldgenOverride::parse("return {overrides={day='onlynight'}}")?;
    assert_eq!(
        untyped.as_value()["overrides"],
        json!({"kind":"custom","values":{"day":"onlynight"}})
    );
    let event = WorldgenOverride::parse("return {overrides={task_set='quagmire_taskset'}}")?;
    assert_eq!(event.as_value()["overrides"]["kind"], "quagmire");
    let modded = WorldgenOverride::parse(
        "return {preset='SURVIVAL_TOGETHER',overrides={custom_density=0.25}}",
    )?;
    assert_eq!(modded.as_value()["overrides"]["kind"], "loaded_forest");
    for (name, kind) in [
        ("ENDLESS", "forest"),
        ("DST_CAVE", "cave"),
        ("MOD_PRESET", "world"),
    ] {
        let preset = WorldgenOverride::from_value(json!({"worldgen_preset":name}))?;
        let source = preset.render()?;
        assert_eq!(
            WorldgenOverride::parse(&source)?.as_value()["overrides"]["kind"],
            kind
        );
        let expanded = preset.resolved();
        assert!(expanded.get("overrides").is_none());
        assert_eq!(WorldgenOverride::from_value(expanded)?.render()?, source);
    }
    let world =
        WorldgenOverride::parse_with_kind("return {overrides={day='onlynight'}}", Some("forest"))?;
    assert_eq!(world.as_value()["enabled"], false);
    assert_eq!(
        WorldgenOverride::parse(&world.render()?.replace('\n', "\r"))?,
        world
    );
    let native = WorldgenOverride::parse(
        "return {preset='SURVIVAL_TOGETHER', override_enabled=true, overrides={day='onlynight',grass='often'}}",
    )?;
    assert_eq!(
        native.as_value()["overrides"]["values"],
        json!({"day":"onlynight","grass":"often"})
    );
    assert_eq!(native.as_value()["worldgen_preset"], "SURVIVAL_TOGETHER");
    assert_eq!(native.as_value()["settings_preset"], "SURVIVAL_TOGETHER");
    assert_eq!(WorldgenOverride::parse(&native.render()?)?, native);
    for source in [
        "return {actualpreset='SURVIVAL_TOGETHER'}",
        "return {preset='SURVIVAL_TOGETHER',presetdata={overrides={{'day','onlynight'}}}}",
        "return {preset='SURVIVAL_TOGETHER',resources={grass='often'}}",
        "return {preset='SURVIVAL_TOGETHER',enabled=true}",
    ] {
        assert!(WorldgenOverride::parse(source).is_err(), "{source}");
    }
    assert!(
        WorldgenOverride::from_value(
            json!({"worldgen_preset":"DST_CAVE","overrides":{"kind":"forest","values":{}}})
        )
        .is_err()
    );
    assert!(LevelDataOverride::from_value(json!({"id":"CUSTOM","name":"name","desc":"","location":"forest","overrides":{"kind":"forest","values":{}}})).is_err());
    let level = LevelDataOverride::parse(
        "return {id='SAVED',name='world',desc='',location='forest',overrides={task_set='default',islands='always',custom_density=0.25}}",
    )?;
    assert_eq!(level.as_value()["overrides"]["kind"], "loaded_forest");
    assert_eq!(LevelDataOverride::parse(&level.render()?)?, level);
    Ok(())
}

#[test]
fn only_cave_ranges_allow_extra_safe_integers() {
    let mut level = json!({
        "id": "DST_CAVE", "name": "Caves", "desc": "", "location": "cave",
        "overrides": {"kind": "cave", "values": {"task_set": "cave_default"}}
    });
    for range in [
        json!([]),
        json!([0]),
        json!([-1, 1]),
        json!([2, 1, 3]),
        json!([0, 1, "2"]),
        json!([0, 1, 2.5]),
        json!([0, 1, lua::MAX_SAFE_INTEGER + 1]),
    ] {
        level["background_node_range"] = range;
        assert!(LevelDataOverride::from_ref(&level).is_err(), "{level}");
    }
    level["background_node_range"] = json!([0, 1, lua::MAX_SAFE_INTEGER]);
    LevelDataOverride::from_ref(&level).unwrap();
    level["location"] = "forest".into();
    level["overrides"] = json!({"kind": "forest", "values": {"task_set": "default"}});
    assert!(LevelDataOverride::from_ref(&level).is_err());
    level["background_node_range"] = json!([0, 1]);
    LevelDataOverride::from_ref(&level).unwrap();
}

#[test]
fn explicit_downloads_replace_extras_and_follow_current_enabled_mods() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut lock = RoomLock::try_acquire(directory.path())?;
    let reader = files::RoomReader::open(directory.path())?;
    let mut save = |fields: &Value| {
        ClusterConfig::from_ref(fields)?
            .save(&mut lock.while_stopped(), files::PermissionFiles::Preserve)
    };
    let setup = || -> Result<Value> {
        Ok(WorkshopDownloads::parse(&reader.read_text(crate::mods::SETUP)?)?.into_value())
    };
    let shard_mods = json!({"entries":{"workshop-20":{"enabled":true}}});
    let mut fields = json!({
        "settings":{"master_ip":"localhost"},
        "shards":{
            "forest":{"settings":{}, "mods":shard_mods},
            "caves":{"settings":{"is_master":false,"name":"Caves","server_port":11000,"master_server_port":27017}, "mods":shard_mods}
        },
        "mod_settings":{"force_enabled":["30"]}, "downloads":{"items":[11],"collections":[41]}
    });
    save(&fields)?;
    let fresh = json!({"shards":{"forest":{"settings":{}}}, "mod_settings":{}});
    save(&fresh)?;
    assert_eq!(setup()?, json!({"items":[11],"collections":[41]}));
    save(&fields)?;
    fields
        .as_object_mut()
        .expect("object")
        .remove("mod_settings");
    fields["downloads"] = json!({"items":[12],"collections":[42]});
    save(&fields)?;
    assert_eq!(setup()?, json!({"items":[12,20,30],"collections":[42]}));

    fields.as_object_mut().expect("object").remove("downloads");
    save(&resolved("ClusterConfig", &fields)?)?;
    assert_eq!(setup()?, json!({"items":[12,20,30],"collections":[42]}));
    fields["downloads"] = json!({});
    save(&fields)?;
    assert_eq!(setup()?, json!({"items":[20,30],"collections":[]}));

    let mut loaded = ClusterConfig::load(&reader)?.into_value();
    assert_eq!(loaded["downloads"]["items"], json!([]));
    loaded["shards"]["forest"]["mods"] = json!({});
    save(&loaded)?;
    assert_eq!(setup()?, json!({"items":[20,30],"collections":[]}));
    loaded["shards"]["caves"]["mods"] = json!({});
    save(&loaded)?;
    assert_eq!(setup()?, json!({"items":[30],"collections":[]}));
    loaded["mod_settings"] = json!({});
    save(&loaded)?;
    assert_eq!(setup()?, json!({"items":[],"collections":[]}));
    Ok(())
}

#[test]
fn expanded_config_preserves_omitted_launch_token_and_mod_settings_on_disk() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let mut lock = RoomLock::try_acquire(directory.path())?;
    let token = directory.path().join("cluster_token.txt");
    let mods = directory.path().join("mods/modsettings.lua");
    fs::create_dir(directory.path().join("mods"))?;
    let existing_token = "fixture-token\n";
    let existing_mods = "local name = '42'\nForceEnableMod(name)\n";
    fs::write(&token, existing_token)?;
    fs::write(&mods, existing_mods)?;
    let setup = directory
        .path()
        .join("mods/dedicated_server_mods_setup.lua");
    let existing_setup = "local id = '42'\nServerModSetup(id)\n";
    fs::write(&setup, existing_setup)?;

    let replacement = ClusterConfig::from_value(json!({
        "shards":{"forest":{"settings":{}}}, "downloads":{}
    }))?;
    let error = replacement
        .save(&mut lock.while_stopped(), files::PermissionFiles::Preserve)
        .unwrap_err();
    assert!(error.to_string().contains("provide mod_settings"));
    assert_eq!(fs::read_to_string(&setup)?, existing_setup);

    for (mut fields, expected_token, expected_mods) in [
        (json!({}), existing_token, existing_mods),
        (json!({"token":"","mod_settings":{}}), "", ""),
    ] {
        fields["shards"] = json!({"forest":{"settings":{}}});
        let expanded = resolved("ClusterConfig", &fields)?;
        ClusterConfig::from_value(expanded)?
            .save(&mut lock.while_stopped(), files::PermissionFiles::Preserve)?;
        assert_eq!(fs::read_to_string(&token)?, expected_token);
        assert_eq!(fs::read_to_string(&mods)?, expected_mods);
        assert_eq!(fs::read_to_string(&setup)?, existing_setup);
    }
    replacement.save(&mut lock.while_stopped(), files::PermissionFiles::Preserve)?;
    assert_eq!(fs::read_to_string(&setup)?, "");
    Ok(())
}

#[test]
fn offline_save_repairs_a_missing_native_shard_key() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    let mut lock = RoomLock::try_acquire(root)?;
    fs::create_dir(root.join("Master"))?;
    fs::write(
        root.join("Master/server.ini"),
        "[SHARD]\nis_master = true\nname =\n",
    )?;
    fs::write(root.join("cluster.ini"), "[SHARD]\ncluster_key =\n")?;
    assert!(!configuration::discover(root)?.shard_enabled);
    let standalone = ClusterConfig::load(&lock)?;
    assert_eq!(standalone.as_value()["settings"]["cluster_key"], "");
    assert_eq!(
        standalone.as_value()["shards"]["Master"]["settings"]["name"],
        ""
    );

    fs::write(
        root.join("cluster.ini"),
        "[SHARD]\nshard_enabled = true\nmaster_ip = localhost\n",
    )?;
    assert!(
        configuration::discover(root)
            .unwrap_err()
            .to_string()
            .contains("cluster_key")
    );
    fs::create_dir(root.join("Caves"))?;
    fs::write(
        root.join("Caves/server.ini"),
        "[SHARD]\nis_master = false\nname = Caves\n[NETWORK]\nserver_port = 11000\n[STEAM]\nmaster_server_port = 27017\n",
    )?;
    assert!(
        configuration::discover(root)
            .unwrap_err()
            .to_string()
            .contains("cluster_key")
    );
    let editable = ClusterConfig::load(&lock)?;
    editable.save(&mut lock.while_stopped(), files::PermissionFiles::Preserve)?;
    assert_eq!(configuration::discover(root)?.shards.len(), 2);
    assert!(
        ClusterConfig::load(&lock)?.as_value()["settings"]["cluster_key"]
            .as_str()
            .is_some_and(|key| !key.is_empty())
    );
    Ok(())
}

#[test]
fn saving_retains_live_permissions_keys_and_retired_worlds() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    let mut lock = RoomLock::try_acquire(root)?;
    let cluster = ClusterConfig::from_value(json!({
        "token":"token", "settings":{"master_ip":"127.0.0.1"},
        "shards":{"A":{"settings":{}}, "B":{"settings":{
            "is_master":false,"name":"Caves","id":2,"server_port":11000,"master_server_port":27017
        }}}
    }))?;
    cluster.save(&mut lock.while_stopped(), files::PermissionFiles::Preserve)?;
    let mut changed = ClusterConfig::load(&lock)?.into_data();
    fs::write(root.join("blocklist.txt"), "KU_NEW\r\n")?;
    fs::create_dir_all(root.join("B/save"))?;
    fs::write(root.join("B/save/world"), "saved cave")?;
    let settings = changed.settings.as_mut().unwrap();
    settings.max_players = Some(8);
    let key = settings.cluster_key.take();
    changed.shards.remove("B");
    let changed = ClusterConfig::from_data(changed)?;
    let written = changed.save(&mut lock.while_stopped(), files::PermissionFiles::Preserve)?;
    assert!(
        written.contains(&PathBuf::from("cluster.ini"))
            && written.contains(&PathBuf::from("B/server.ini"))
    );
    assert!(!root.join("B/server.ini").exists());
    assert_eq!(fs::read_to_string(root.join("B/save/world"))?, "saved cave");
    assert_eq!(
        fs::read_to_string(root.join("blocklist.txt"))?,
        "KU_NEW\r\n"
    );
    assert_eq!(
        ClusterConfig::load(&lock)?.data().settings().cluster_key,
        key
    );
    fs::write(
        root.join("A/worldgenoverride.lua"),
        "return {overrides={day='onlynight'}}",
    )?;
    assert_eq!(
        ClusterConfig::load(&lock)?.as_value()["shards"]["A"]["world"]["overrides"]["kind"],
        "custom"
    );
    let kinds = BTreeMap::from([("A".to_owned(), "forest".to_owned())]);
    assert_eq!(
        ClusterConfig::load_with_kinds(&lock, &kinds, &BTreeMap::new())?.as_value()["shards"]["A"]
            ["world"]["overrides"]["kind"],
        "forest"
    );
    fs::write(root.join("A/modoverrides.lua"), "return generate_mods()")?;
    assert!(ClusterConfig::load(&lock).is_err());
    assert!(configuration::discover(root).is_ok());
    Ok(())
}

#[tokio::test]
async fn native_room_and_archive_keep_world_and_level_override_models() -> Result<()> {
    use crate::archive::{ImportSource, import_cluster};

    let world = json!({"kind":"forest","values":{"day":"onlynight"}});
    let level = json!({"kind":"forest","values":{"task_set":"default"}});
    let cluster = ClusterConfig::from_value(json!({"settings":{}, "shards":{
        "Master":{"settings":{"is_master":true}, "world":{"overrides":world},
            "level":{"id":"SAVED","name":"world","desc":"","location":"forest","overrides":level}}
    }}))?;
    let directory = tempfile::tempdir()?;
    let mut lock = RoomLock::try_acquire(directory.path())?;
    cluster.save(&mut lock.while_stopped(), files::PermissionFiles::Preserve)?;
    let from_room = ClusterConfig::load(&lock)?;
    drop(lock);
    let archive = import_cluster(ImportSource::Path(directory.path().to_owned())).await?;
    for read in [&from_room, archive.configuration()] {
        assert_eq!(
            read.as_value()["shards"]["Master"]["world"]["overrides"],
            world
        );
        assert_eq!(
            read.as_value()["shards"]["Master"]["level"]["overrides"],
            level
        );
    }
    Ok(())
}

#[test]
fn settings_only_patch_preserves_dynamic_scripts_saved_paths_and_credentials() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let root = directory.path();
    let cluster = crate::config::ClusterConfig::default();
    cluster.save(root)?;
    let world = root.join("Master/worldgenoverride.lua");
    fs::write(
        &world,
        "local p = 'CUSTOM_FROST'\nreturn {override_enabled=true,preset=p}",
    )?;
    fs::create_dir_all(root.join("Master/save"))?;
    fs::write(
        root.join("Master/save/shardindex"),
        "KLEI 1 local t={server={max_players=32},mods={{[2]='two',label='custom'},nil}}; t.mods[2]=t.mods[1]; return t",
    )?;
    let mut lock = RoomLock::try_acquire(root)?;
    let before = fs::read(&world)?;
    let server = lock.read_text("Master/server.ini")?;
    let key = native_key("cluster.ini", &lock.read_text("cluster.ini")?)?;
    let edit = |lock: &mut RoomLock, field: &str, value| {
        let pointer = format!("/cluster/settings/{field}");
        ClusterConfig::edit_settings(&mut lock.while_stopped(), &[(pointer, value)], &[])
    };
    edit(&mut lock, "whitelist_slots", json!(20))?;
    edit(&mut lock, "cluster_password", Value::Null)?;
    let original = lock.read_text("cluster.ini")?;
    assert!(edit(&mut lock, "max_players", json!(16)).is_err());
    assert_eq!(lock.read_text("cluster.ini")?, original);
    assert_eq!(
        edit(&mut lock, "max_players", json!(24))?,
        [Path::new("cluster.ini")]
    );
    let ini = lock.read_text("cluster.ini")?;
    assert_eq!(native_key("cluster.ini", &ini)?, key);
    let settings = ClusterSettings::parse_fields(&ini)?;
    assert_eq!(settings.max_players, Some(24));
    assert_eq!(settings.cluster_password, Some(None));
    assert_eq!(fs::read(&world)?, before);
    assert_eq!(lock.read_text("Master/server.ini")?, server);
    ClusterConfig::edit_settings(
        &mut lock.while_stopped(),
        &[],
        &["/cluster/settings/max_players".into()],
    )?;
    assert_eq!(
        ClusterSettings::parse_fields(&lock.read_text("cluster.ini")?)?.max_players,
        None
    );
    assert_eq!(fs::read(&world)?, before);
    Ok(())
}
