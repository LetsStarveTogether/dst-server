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
fn bundled_templates_round_trip_through_native_files() {
    let templates = crate::rooms::template_names();
    assert!(!templates.is_empty());
    for name in templates {
        let directory = tempfile::tempdir().unwrap();
        let cluster =
            crate::rooms::build_template(name, 0, "private-token", Some("private-key"), None)
                .unwrap_or_else(|error| panic!("{name}: {error}"));
        let expected = cluster.files().unwrap();
        match name {
            "forge" => assert_eq!(cluster.resolved()["settings"]["game_mode"], "lavaarena"),
            "gorge" => assert_eq!(cluster.resolved()["settings"]["game_mode"], "quagmire"),
            _ => {}
        }
        let expanded = ClusterConfig::from_value(cluster.resolved())
            .unwrap()
            .files()
            .unwrap();
        for (path, source) in &expected {
            if matches!(
                path.file_name().and_then(|name| name.to_str()),
                Some("worldgenoverride.lua" | "leveldataoverride.lua")
            ) {
                assert_eq!(
                    lua::parse_return_table(&expanded[path]).unwrap(),
                    lua::parse_return_table(source).unwrap(),
                    "{name}: {}",
                    path.display()
                );
            }
        }
        let mut room = RoomLock::try_acquire(directory.path()).unwrap();
        cluster
            .save(&mut room.while_stopped(), files::PermissionFiles::Preserve)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        let loaded = ClusterConfig::load(&room).unwrap_or_else(|error| panic!("{name}: {error}"));
        assert_eq!(loaded.files().unwrap(), expected, "{name}");
        assert!(
            loaded
                .save(&mut room.while_stopped(), files::PermissionFiles::Preserve)
                .unwrap()
                .is_empty(),
            "{name}"
        );
        let public = serde_json::to_string(&loaded).unwrap();
        assert!(!public.contains("private-key") && !public.contains("private-token"));
        assert!(loaded.as_value()["token"] == "private-token");
    }
}

#[test]
fn event_modes_require_matching_levels_and_enabled_presets() {
    let mut cluster = crate::rooms::build_template("gorge", 0, "", None, None)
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
fn resolved_sharding_matches_the_native_files_when_the_flag_is_omitted() {
    let mut value = json!({
        "settings":{"master_ip":"127.0.0.1"},
        "shards":{
            "Master":{"settings":{}},
            "Caves":{"settings":{"is_master":false,"name":"Caves","server_port":11000,"master_server_port":27017}}
        }
    });
    let cluster = ClusterConfig::from_value(value.clone()).unwrap();
    assert!(
        cluster.as_value()["settings"]
            .get("shard_enabled")
            .is_none()
    );
    let expanded = cluster.resolved();
    assert_eq!(expanded["settings"]["shard_enabled"], true);
    let directory = tempfile::tempdir().unwrap();
    let mut room = RoomLock::try_acquire(directory.path()).unwrap();
    ClusterConfig::from_value(expanded)
        .unwrap()
        .save(&mut room.while_stopped(), files::PermissionFiles::Preserve)
        .unwrap();
    assert_eq!(
        ClusterConfig::load(&room).unwrap().as_value()["settings"]["shard_enabled"],
        true
    );
    value["settings"]["shard_enabled"] = json!(false);
    assert!(ClusterConfig::from_value(value).is_err());
}

#[test]
fn expanding_a_preset_keeps_inherited_room_settings() {
    let base = crate::rooms::preset("FOREST_CAVES").unwrap();
    let weekend =
        json!({"settings":{"cluster_name":"Weekend","cluster_password":"fixture","pvp":true}});
    let capacity = json!({"settings":{"max_players":12,"cluster_password":null}});
    let parts = [
        base,
        RoomPreset::from_value(weekend).unwrap(),
        RoomPreset::from_value(resolved("RoomPreset", &capacity).unwrap()).unwrap(),
    ];
    let cluster = RoomPreset::compose(&parts)
        .unwrap()
        .build("", None, None)
        .unwrap();
    let settings = cluster.data().settings();
    assert_eq!(settings.cluster_name().as_deref(), Some("Weekend"));
    assert_eq!(settings.cluster_password, Some(None));
    assert!(settings.pvp() && settings.shard_enabled());
    assert_eq!(settings.max_players(), 12);
}

#[test]
fn preset_relationships_are_checked_when_the_cluster_is_built() {
    let base = RoomPreset::from_value(json!({
        "settings":{"max_players":32, "steam_group_id":123, "master_ip":"localhost"},
        "shards":{
            "forest":{"settings":{}},
            "caves":{"settings":{
                "is_master":false, "name":"Caves", "server_port":11000, "master_server_port":27017
            }}
        }
    }))
    .unwrap();
    let patch = RoomPreset::from_value(json!({
        "settings":{"whitelist_slots":20, "steam_group_only":true},
        "shards":{"caves":{"settings":{"id":2}}}
    }))
    .unwrap();
    let composed = RoomPreset::compose(&[base, patch]).unwrap();
    let overrides = Map::from_iter([
        ("steam_group_admins".into(), true.into()),
        ("cluster_key".into(), false.into()),
    ]);
    let error = RoomPreset::settings_patch(overrides.clone(), None).unwrap_err();
    assert_eq!(
        error.to_string(),
        "invalid ClusterConfig at settings.cluster_key"
    );
    let final_settings = RoomPreset::settings_patch(overrides, Some("shared")).unwrap();
    let cluster = composed
        .build("", Some("shared"), Some(final_settings))
        .unwrap()
        .into_value();
    assert_eq!(cluster["settings"]["cluster_key"], "shared");
    assert_eq!(cluster["settings"]["whitelist_slots"], 20);
    assert_eq!(cluster["settings"]["steam_group_id"], 123);
    assert_eq!(cluster["settings"]["steam_group_admins"], true);
    assert_eq!(cluster["shards"]["caves"]["settings"]["id"], 2);

    let invalid = RoomPreset::from_value(json!({"settings":{"steam_group_id":0}})).unwrap();
    let invalid = RoomPreset::compose(&[composed, invalid]).unwrap();
    assert!(invalid.build("", None, None).is_err());
    for fields in [
        json!({"settings":{"whitelist_slots":"twenty"}}),
        json!({"settings":{"master_ip":"not a host"}}),
        json!({"shards":{"..":{"settings":{}}}}),
        json!({"mods":{"entries":{"bad/name":{}}}}),
    ] {
        assert!(RoomPreset::from_value(fields).is_err());
    }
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
    let parts = [
        crate::rooms::preset("FOREST")?,
        patch,
        crate::rooms::preset("CAVES")?,
    ];
    let cluster = RoomPreset::compose(&parts)?
        .build("", None, None)?
        .into_value();
    assert_eq!(
        cluster["shards"]["forest"]["mods"],
        json!({
            "client_mods_disabled":null, "entries":{"local":{"enabled":false}}
        })
    );
    assert_eq!(
        cluster["shards"]["cave"]["mods"],
        parts[1].as_value()["mods"]
    );
    Ok(())
}

#[test]
fn loaded_world_patches_keep_unmentioned_native_and_custom_values() -> Result<()> {
    let world = |values| {
        RoomPreset::from_value(json!({"shards":{"forest":{
            "settings":{}, "world":{"overrides":{"kind":"loaded_forest", "values":values}}
        }}}))
    };
    let parts = [
        world(json!({"day":"onlynight", "islands":"always", "density":0.5, "feature":true}))?,
        world(json!({"islands":null, "density":0.75}))?,
    ];
    let cluster = RoomPreset::compose(&parts)?
        .build("", None, None)?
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
    let build = preset.build("", None, None).unwrap_err();
    let compose = RoomPreset::compose(&[preset]).unwrap_err();
    for error in [build, compose] {
        assert!(error.to_string().contains("complexity limit"), "{error:#}");
    }
    Ok(())
}

#[test]
fn sparse_composition_preserves_defaults_and_explicit_null() {
    let base = RoomPreset::from_value(json!({"settings":{"cluster_name":"first"},"shards":{"forest":{"settings":{"encode_user_path":false},"world":{"overrides":{"kind":"forest","values":{"day":"onlynight"}}},"mods":{"entries":{"local":{"enabled":true,"configuration_options":{"value":1}}}}}}})).unwrap();
    let patch = RoomPreset::from_value(json!({"settings":{"cluster_name":null},"shards":{"forest":{"settings":{"server_port":12000},"world":null}},"mods":{"entries":{"local":{"enabled":false},"other":{"enabled":true}}}})).unwrap();
    let merged = RoomPreset::compose(&[base.clone(), patch]).unwrap();
    let cluster = merged.build("token", Some("key"), None).unwrap();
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
    }}}))
    .unwrap();
    let expanded = RoomPreset::from_value(preset_only.resolved()).unwrap();
    for preset in [preset_only, expanded] {
        let world = &RoomPreset::compose(&[preset, base.clone()])
            .unwrap()
            .as_value()["shards"]["forest"]["world"];
        assert_eq!(world["worldgen_preset"], "ENDLESS");
        assert_eq!(world["settings_preset"], "ENDLESS");
        assert_eq!(
            world["overrides"],
            json!({"kind":"forest","values":{"day":"onlynight"}})
        );
    }
    let caves = RoomPreset::from_value(json!({"shards":{"forest":{
        "settings":{}, "world":{"overrides":{"kind":"cave","values":{}}}
    }}}))
    .unwrap();
    assert!(
        RoomPreset::compose(&[base.clone(), caves])
            .unwrap_err()
            .to_string()
            .contains("different world override kinds")
    );
    assert_eq!(base.as_value()["settings"]["cluster_name"], "first");
    assert!(
        ClusterSettings::from_value(json!({}))
            .unwrap()
            .as_value()
            .get("cluster_name")
            .is_none()
    );
    assert_eq!(
        ClusterSettings::from_value(json!({}))
            .unwrap()
            .render(false)
            .unwrap(),
        ""
    );
    assert_eq!(
        ShardSettings::from_value(json!({}))
            .unwrap()
            .render(true)
            .unwrap(),
        "[SHARD]\nis_master = true\n\n[ACCOUNT]\nencode_user_path = false\n"
    );
}

#[test]
fn saving_writes_default_encoding_and_preserves_explicit_encoding() {
    let directory = tempfile::tempdir().unwrap();
    fs::create_dir(directory.path().join("forest")).unwrap();
    fs::write(
        directory.path().join("cluster.ini"),
        "[SHARD]\ncluster_key = existing-key\n",
    )
    .unwrap();
    let server = directory.path().join("forest/server.ini");
    fs::write(&server, "[NETWORK]\nserver_port = 12000\n").unwrap();
    let mut room = RoomLock::try_acquire(directory.path()).unwrap();
    let cluster = ClusterConfig::load(&room).unwrap();
    assert!(
        cluster.as_value()["shards"]["forest"]["settings"]
            .get("encode_user_path")
            .is_none()
    );
    assert_eq!(
        cluster.resolved()["shards"]["forest"]["settings"]["encode_user_path"],
        false
    );
    assert!(
        cluster.files().unwrap()[Path::new("forest/server.ini")]
            .contains("encode_user_path = false\n")
    );
    cluster
        .save(&mut room.while_stopped(), files::PermissionFiles::Preserve)
        .unwrap();
    assert!(
        fs::read_to_string(&server)
            .unwrap()
            .contains("encode_user_path = false\n")
    );

    // Maintenance must repair a file that omits the setting even when its effective value agrees.
    let source = fs::read_to_string(&server)
        .unwrap()
        .replace("encode_user_path = false\n", "");
    fs::write(&server, source).unwrap();
    let cluster = ClusterConfig::load(&room).unwrap();
    assert_eq!(
        cluster
            .save(&mut room.while_stopped(), files::PermissionFiles::Preserve)
            .unwrap(),
        vec![PathBuf::from("forest/server.ini")]
    );
    assert!(
        cluster
            .save(&mut room.while_stopped(), files::PermissionFiles::Preserve)
            .unwrap()
            .is_empty()
    );

    let mut value = cluster.into_value();
    value["shards"]["forest"]["settings"]["encode_user_path"] = json!(true);
    let encoded = ClusterConfig::from_value(value).unwrap();
    encoded
        .save(&mut room.while_stopped(), files::PermissionFiles::Preserve)
        .unwrap();
    assert!(
        fs::read_to_string(&server)
            .unwrap()
            .contains("encode_user_path = true\n")
    );
    assert_eq!(
        ClusterConfig::load(&room).unwrap().resolved()["shards"]["forest"]["settings"]["encode_user_path"],
        true
    );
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
fn native_mod_calls_and_world_tables_are_static_and_bounded() {
    let downloads = WorkshopDownloads::parse("ServerModSetup('')\nServerModSetup('42')\nreturn ServerModCollectionSetup('18446744073709551615')").unwrap();
    assert!(WorkshopDownloads::from_value(json!({"items":[42.0]})).is_err());
    assert_eq!(
        downloads.render().unwrap(),
        "ServerModSetup(\"42\")\nServerModCollectionSetup(\"18446744073709551615\")\n"
    );
    assert_eq!(
        ModSettings::parse("ForceEnableMod('local')\nreturn EnableModError()")
            .unwrap()
            .render()
            .unwrap(),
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
        )
        .unwrap()
        .workshop_items()
            == BTreeSet::from([42])
    );
    let untyped = WorldgenOverride::parse("return {overrides={day='onlynight'}}").unwrap();
    assert_eq!(
        untyped.as_value()["overrides"],
        json!({"kind":"custom","values":{"day":"onlynight"}})
    );
    let event =
        WorldgenOverride::parse("return {overrides={task_set='quagmire_taskset'}}").unwrap();
    assert_eq!(event.as_value()["overrides"]["kind"], "quagmire");
    let modded = WorldgenOverride::parse(
        "return {preset='SURVIVAL_TOGETHER',overrides={custom_density=0.25}}",
    )
    .unwrap();
    assert_eq!(modded.as_value()["overrides"]["kind"], "loaded_forest");
    for (name, kind) in [
        ("ENDLESS", "forest"),
        ("DST_CAVE", "cave"),
        ("MOD_PRESET", "world"),
    ] {
        let preset = WorldgenOverride::from_value(json!({"worldgen_preset":name})).unwrap();
        let source = preset.render().unwrap();
        assert_eq!(
            WorldgenOverride::parse(&source).unwrap().as_value()["overrides"]["kind"],
            kind
        );
        let expanded = preset.resolved();
        assert!(expanded.get("overrides").is_none());
        assert_eq!(
            WorldgenOverride::from_value(expanded)
                .unwrap()
                .render()
                .unwrap(),
            source
        );
    }
    let world =
        WorldgenOverride::parse_with_kind("return {overrides={day='onlynight'}}", Some("forest"))
            .unwrap();
    assert_eq!(world.as_value()["enabled"], false);
    assert_eq!(
        WorldgenOverride::parse(&world.render().unwrap().replace('\n', "\r")).unwrap(),
        world
    );
    let native = WorldgenOverride::parse("return {preset='SURVIVAL_TOGETHER', override_enabled=true, overrides={day='onlynight',grass='often'}}").unwrap();
    assert_eq!(
        native.as_value()["overrides"]["values"],
        json!({"day":"onlynight","grass":"often"})
    );
    assert_eq!(native.as_value()["worldgen_preset"], "SURVIVAL_TOGETHER");
    assert_eq!(native.as_value()["settings_preset"], "SURVIVAL_TOGETHER");
    assert_eq!(
        WorldgenOverride::parse(&native.render().unwrap()).unwrap(),
        native
    );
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
    let level = LevelDataOverride::parse("return {id='SAVED',name='world',desc='',location='forest',overrides={task_set='default',islands='always',custom_density=0.25}}").unwrap();
    assert_eq!(level.as_value()["overrides"]["kind"], "loaded_forest");
    assert_eq!(
        LevelDataOverride::parse(&level.render().unwrap()).unwrap(),
        level
    );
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
fn explicit_downloads_replace_extras_and_follow_current_enabled_mods() {
    let directory = tempfile::tempdir().unwrap();
    let mut lock = RoomLock::try_acquire(directory.path()).unwrap();
    let reader = files::RoomReader::open(directory.path()).unwrap();
    let mut save = |fields: &Value| {
        ClusterConfig::from_ref(fields)?
            .save(&mut lock.while_stopped(), files::PermissionFiles::Preserve)
    };
    let setup = || {
        let source = reader
            .read_text("mods/dedicated_server_mods_setup.lua")
            .unwrap();
        WorkshopDownloads::parse(&source).unwrap().into_value()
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
    save(&fields).unwrap();
    let fresh = json!({"shards":{"forest":{"settings":{}}}, "mod_settings":{}});
    save(&fresh).unwrap();
    assert_eq!(setup(), json!({"items":[11],"collections":[41]}));
    save(&fields).unwrap();
    fields.as_object_mut().unwrap().remove("mod_settings");
    fields["downloads"] = json!({"items":[12],"collections":[42]});
    save(&fields).unwrap();
    assert_eq!(setup(), json!({"items":[12,20,30],"collections":[42]}));

    fields.as_object_mut().unwrap().remove("downloads");
    save(&resolved("ClusterConfig", &fields).unwrap()).unwrap();
    assert_eq!(setup(), json!({"items":[12,20,30],"collections":[42]}));
    fields["downloads"] = json!({});
    save(&fields).unwrap();
    assert_eq!(setup(), json!({"items":[20,30],"collections":[]}));

    let mut loaded = ClusterConfig::load(&reader).unwrap().into_value();
    assert_eq!(loaded["downloads"]["items"], json!([]));
    loaded["shards"]["forest"]["mods"] = json!({});
    save(&loaded).unwrap();
    assert_eq!(setup(), json!({"items":[20,30],"collections":[]}));
    loaded["shards"]["caves"]["mods"] = json!({});
    save(&loaded).unwrap();
    assert_eq!(setup(), json!({"items":[30],"collections":[]}));
    loaded["mod_settings"] = json!({});
    save(&loaded).unwrap();
    assert_eq!(setup(), json!({"items":[],"collections":[]}));
}

#[test]
fn expanded_config_preserves_omitted_launch_token_and_mod_settings_on_disk() {
    let directory = tempfile::tempdir().unwrap();
    let mut lock = RoomLock::try_acquire(directory.path()).unwrap();
    let token = directory.path().join("cluster_token.txt");
    let mods = directory.path().join("mods/modsettings.lua");
    fs::create_dir(directory.path().join("mods")).unwrap();
    let existing_token = "fixture-token\n";
    let existing_mods = "local name = '42'\nForceEnableMod(name)\n";
    fs::write(&token, existing_token).unwrap();
    fs::write(&mods, existing_mods).unwrap();
    let setup = directory
        .path()
        .join("mods/dedicated_server_mods_setup.lua");
    let existing_setup = "local id = '42'\nServerModSetup(id)\n";
    fs::write(&setup, existing_setup).unwrap();

    let replacement = ClusterConfig::from_value(json!({
        "shards":{"forest":{"settings":{}}}, "downloads":{}
    }))
    .unwrap();
    let error = replacement
        .save(&mut lock.while_stopped(), files::PermissionFiles::Preserve)
        .unwrap_err();
    assert!(error.to_string().contains("provide mod_settings"));
    assert_eq!(fs::read_to_string(&setup).unwrap(), existing_setup);

    for (mut fields, expected_token, expected_mods) in [
        (json!({}), existing_token, existing_mods),
        (json!({"token":"","mod_settings":{}}), "", ""),
    ] {
        fields["shards"] = json!({"forest":{"settings":{}}});
        let expanded = resolved("ClusterConfig", &fields).unwrap();
        ClusterConfig::from_value(expanded)
            .unwrap()
            .save(&mut lock.while_stopped(), files::PermissionFiles::Preserve)
            .unwrap();
        assert_eq!(fs::read_to_string(&token).unwrap(), expected_token);
        assert_eq!(fs::read_to_string(&mods).unwrap(), expected_mods);
        assert_eq!(fs::read_to_string(&setup).unwrap(), existing_setup);
    }
    replacement
        .save(&mut lock.while_stopped(), files::PermissionFiles::Preserve)
        .unwrap();
    assert_eq!(fs::read_to_string(&setup).unwrap(), "");
}

#[test]
fn offline_save_repairs_a_missing_native_shard_key() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let mut lock = RoomLock::try_acquire(root).unwrap();
    fs::create_dir(root.join("Master")).unwrap();
    fs::write(
        root.join("Master/server.ini"),
        "[SHARD]\nis_master = true\nname =\n",
    )
    .unwrap();
    fs::write(root.join("cluster.ini"), "[SHARD]\ncluster_key =\n").unwrap();
    assert!(!configuration::discover(root).unwrap().shard_enabled);
    let standalone = ClusterConfig::load(&lock).unwrap();
    assert_eq!(standalone.as_value()["settings"]["cluster_key"], "");
    assert_eq!(
        standalone.as_value()["shards"]["Master"]["settings"]["name"],
        ""
    );

    fs::write(
        root.join("cluster.ini"),
        "[SHARD]\nshard_enabled = true\nmaster_ip = localhost\n",
    )
    .unwrap();
    assert!(
        configuration::discover(root)
            .unwrap_err()
            .to_string()
            .contains("cluster_key")
    );
    fs::create_dir(root.join("Caves")).unwrap();
    fs::write(root.join("Caves/server.ini"), "[SHARD]\nis_master = false\nname = Caves\n[NETWORK]\nserver_port = 11000\n[STEAM]\nmaster_server_port = 27017\n").unwrap();
    assert!(
        configuration::discover(root)
            .unwrap_err()
            .to_string()
            .contains("cluster_key")
    );
    let editable = ClusterConfig::load(&lock).unwrap();
    editable
        .save(&mut lock.while_stopped(), files::PermissionFiles::Preserve)
        .unwrap();
    assert_eq!(configuration::discover(root).unwrap().shards.len(), 2);
    assert!(
        ClusterConfig::load(&lock).unwrap().as_value()["settings"]["cluster_key"]
            .as_str()
            .is_some_and(|key| !key.is_empty())
    );
}

#[test]
fn saving_retains_live_permissions_keys_and_retired_worlds() {
    let directory = tempfile::tempdir().unwrap();
    let mut lock = RoomLock::try_acquire(directory.path()).unwrap();
    let cluster = ClusterConfig::from_value(json!({"settings":{"master_ip":"127.0.0.1"},"shards":{"A":{"settings":{}},"B":{"settings":{"is_master":false,"name":"Caves","id":2,"server_port":11000,"master_server_port":27017}}},"token":"token"})).unwrap();
    cluster
        .save(&mut lock.while_stopped(), files::PermissionFiles::Preserve)
        .unwrap();
    let loaded = ClusterConfig::load(&lock).unwrap();
    let key = loaded.as_value()["settings"]["cluster_key"].clone();
    fs::write(directory.path().join("blocklist.txt"), "KU_NEW\r\n").unwrap();
    fs::create_dir_all(directory.path().join("B/save")).unwrap();
    fs::write(directory.path().join("B/save/world"), "saved cave").unwrap();
    let mut changed = loaded.into_value();
    changed["settings"]["max_players"] = json!(8);
    changed["settings"]
        .as_object_mut()
        .unwrap()
        .remove("cluster_key");
    changed["shards"].as_object_mut().unwrap().remove("B");
    let changed = ClusterConfig::from_value(changed).unwrap();
    let written = changed
        .save(&mut lock.while_stopped(), files::PermissionFiles::Preserve)
        .unwrap();
    assert!(
        written.contains(&PathBuf::from("cluster.ini"))
            && written.contains(&PathBuf::from("B/server.ini"))
    );
    assert!(!directory.path().join("B/server.ini").exists());
    assert_eq!(
        fs::read_to_string(directory.path().join("B/save/world")).unwrap(),
        "saved cave"
    );
    assert_eq!(
        fs::read_to_string(directory.path().join("blocklist.txt")).unwrap(),
        "KU_NEW\r\n"
    );
    assert_eq!(
        ClusterConfig::load(&lock).unwrap().as_value()["settings"]["cluster_key"],
        key
    );
    fs::write(
        directory.path().join("A/worldgenoverride.lua"),
        "return {overrides={day='onlynight'}}",
    )
    .unwrap();
    assert_eq!(
        ClusterConfig::load(&lock).unwrap().as_value()["shards"]["A"]["world"]["overrides"]["kind"],
        "custom"
    );
    let kinds = BTreeMap::from([("A".to_owned(), "forest".to_owned())]);
    assert_eq!(
        ClusterConfig::load_with_kinds(&lock, &kinds, &BTreeMap::new())
            .unwrap()
            .as_value()["shards"]["A"]["world"]["overrides"]["kind"],
        "forest"
    );
    fs::write(
        directory.path().join("A/modoverrides.lua"),
        "return generate_mods()",
    )
    .unwrap();
    assert!(ClusterConfig::load(&lock).is_err());
    assert!(configuration::discover(directory.path()).is_ok());
}

#[tokio::test]
async fn native_room_and_archive_keep_world_and_level_override_models() {
    use crate::archive::{ImportSource, import_cluster};

    let world = json!({"kind":"forest","values":{"day":"onlynight"}});
    let level = json!({"kind":"forest","values":{"task_set":"default"}});
    let cluster = ClusterConfig::from_value(json!({"settings":{}, "shards":{
        "Master":{"settings":{"is_master":true}, "world":{"overrides":world},
            "level":{"id":"SAVED","name":"world","desc":"","location":"forest","overrides":level}}
    }}))
    .unwrap();
    let directory = tempfile::tempdir().unwrap();
    let mut lock = RoomLock::try_acquire(directory.path()).unwrap();
    cluster
        .save(&mut lock.while_stopped(), files::PermissionFiles::Preserve)
        .unwrap();
    let from_room = ClusterConfig::load(&lock).unwrap();
    drop(lock);
    let archive = import_cluster(ImportSource::Path(directory.path().to_owned()))
        .await
        .unwrap();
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
}
