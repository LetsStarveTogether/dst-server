use std::os::unix::fs::symlink;

use super::*;
use crate::settings::types::ClusterSettings;

fn ordinary() -> Room {
    Room::new(
        299,
        Catalog::lst()
            .validated_template("pure_survival", 299, Some("test-token"), None, None)
            .unwrap(),
    )
    .unwrap()
}

#[test]
fn room_definition_defaults_only_omitted_sections() -> Result<()> {
    let room = Room::new(7, crate::ClusterConfig::default())?;
    let minimal = json!({"number":room.number,"cluster":{}});
    let decoded = Room::from_value(minimal.clone())?;
    assert_eq!(decoded.cluster, room.cluster);
    assert_eq!(decoded.policy, Policy::default());
    assert_eq!(decoded.deployment, DeploymentOptions::default());
    for field in ["policy", "cluster", "deployment", "extra"] {
        for invalid in [Value::Null, json!([])] {
            let mut value = minimal.clone();
            value[field] = invalid;
            assert!(Room::from_value(value).is_err());
        }
    }
    Ok(())
}

#[test]
fn native_presets_are_available_without_templates_or_room_assignments() {
    let native = Catalog::native();
    assert!(native.room_numbers().is_empty());
    assert!(native.template_names().is_empty());
    let world = native.preset("FOREST_CAVES").unwrap().to_value();
    assert!(world["shards"]["forest"].is_object());
    assert!(world["shards"]["cave"].is_object());
    assert!(native.preset("unknown").is_err());
}

#[test]
fn fleet_slots_apply_schedules_and_room_overrides() {
    let evening = Catalog::lst()
        .fleet_room(20, Some("test-token"), Some("shared-key"))
        .unwrap();
    let settings = evening.cluster.resolved();
    assert_eq!(
        settings["settings"]["cluster_name"],
        Catalog::lst().room_name(20).unwrap()
    );
    assert_eq!(settings["settings"]["cluster_key"], "shared-key");
    assert!(evening.policy.idle_regeneration);
    let (label, window) = Catalog::lst().room_schedule(20).unwrap().unwrap();
    assert_eq!(label, "晚宴");
    assert_eq!(window, &evening.policy.schedule[0]);
    assert_eq!(
        json!(evening.policy.schedule),
        json!([{"start":"18:00","end":"00:00"}])
    );
    let beta = Catalog::lst().fleet_room(100, None, None).unwrap();
    assert_eq!(beta.deployment.image, crate::deployment::BETA_IMAGE);
    assert!(beta.policy.schedule.is_empty());
    assert!(
        !Catalog::lst()
            .fleet_room(200, None, None)
            .unwrap()
            .policy
            .idle_regeneration
    );
    assert!(Catalog::lst().fleet_room(101, None, None).is_err());
}

#[test]
fn template_overrides_preserve_unrelated_defaults() {
    assert!(
        Catalog::lst()
            .validated_template("pure_survival", 300, None, None, None)
            .is_err()
    );
    assert!(
        Catalog::lst()
            .validated_template("unknown", 0, None, None, None)
            .is_err()
    );
    let settings = ClusterSettings {
        cluster_name: Some(Some("Custom".into())),
        max_players: Some(7),
        steam_group_only: Some(true),
        ..Default::default()
    };
    let customized = Catalog::lst()
        .validated_template("afk", 250, Some("test-token"), None, Some(settings))
        .unwrap();
    let settings = customized.data().settings();
    assert_eq!(settings.cluster_name().as_deref(), Some("Custom"));
    assert_eq!(settings.max_players(), 7);
    assert_eq!(settings.tick_rate(), 1);
    assert!(settings.steam_group_only() && settings.steam_group_id() != 0);
}

#[test]
fn custom_rooms_do_not_inherit_community_defaults() {
    let catalog = Catalog::from_value(json!({
        "templates":[{"name":"forest","parts":["FOREST"],"rooms":[[100,100]]}]
    }))
    .unwrap();
    let room = catalog.fleet_room(100, Some("token"), None).unwrap();
    assert_eq!(room.deployment, DeploymentOptions::default());
    assert_eq!(room.policy, Policy::default());
    assert_eq!(
        room.cluster.resolved()["settings"]["cluster_name"],
        "100-forest"
    );
    assert_eq!(
        room.cluster.resolved()["settings"]["cluster_description"],
        ""
    );
    assert_eq!(room.cluster.resolved()["settings"]["steam_group_id"], 0);
    assert_eq!(catalog.room(100).unwrap(), ("forest", "forest", 16));
    assert!(catalog.fleet_room(99, None, None).is_err());
    assert!(
        catalog
            .validated_template("forest", 99, None, None, None)
            .is_ok()
    );
    let patch = ClusterSettings {
        cluster_name: Some(None),
        ..Default::default()
    };
    let unnamed = catalog
        .validated_template("forest", 99, None, None, Some(patch))
        .unwrap();
    assert_eq!(unnamed.data().settings().cluster_name, Some(None));
}

#[test]
fn custom_catalog_composes_mods_assigns_three_shards_and_opens_across_midnight() {
    let catalog = Catalog::from_value(json!({
        "base":{"settings":{"max_players":4},"mods":{"entries":{"local":{
            "enabled":true,"configuration_options":{"numbers":[1,2]}
        }}}},
        "parts":{"extra":{"shards":{"abyss":{"settings":{
            "name":"Abyss","id":3,"is_master":false,"server_port":11001,"master_server_port":27018
        }}}}},
        "shared":{"small":{"settings":{"max_players":6,"pause_when_empty":true}}},
        "templates":[{
            "name":"trio","label":"World","rooms":[[7,8]],
            "parts":["FOREST_CAVES","extra","small"],"preset":{"settings":{"max_players":8}}
        }],
        "name_prefix":"Team-",
        "deployment":{"image":"example:stable","start_on_boot":false},
        "port_plan":{"base":40000,"stride":6},
        "overrides":[{"rooms":[[7,7]],"label":"Preview","image":"example:next"}],
        "policy":{"timezone":"UTC","mod_auto_update":false},
        "idle_regeneration":[[8,8]],
        "schedules":[{"rooms":[[7,7]],"label":"night","name_suffix":" (night)",
                      "window":{"start":"23:45","end":"04:15"}}]
    }))
    .unwrap();
    assert!(catalog.preset("extra").is_ok());
    assert!(catalog.preset("small").is_err());
    assert_eq!(catalog.room_numbers(), [7, 8]);
    assert_eq!(catalog.room(7).unwrap(), ("trio", "World", 8));
    let room = catalog.fleet_room(7, Some("token"), Some("key")).unwrap();
    let cluster = room.cluster.resolved();
    assert_eq!(
        cluster["settings"]["cluster_name"],
        "Team-007-Preview (night)"
    );
    assert_eq!(cluster["settings"]["pause_when_empty"], true);
    for shard in cluster["shards"].as_object().unwrap().values() {
        let local = &shard["mods"]["entries"]["local"];
        assert_eq!(local["enabled"], true);
        assert_eq!(local["configuration_options"]["numbers"], json!([1, 2]));
    }
    assert_eq!(room.deployment.image, "example:next");
    assert!(!room.deployment.start_on_boot);
    let mut ports: Vec<_> = room
        .deployment
        .ports
        .iter()
        .map(|p| (p.host, p.container))
        .collect();
    ports.sort_unstable();
    assert_eq!(
        ports,
        [
            (40042, 10999),
            (40043, 27016),
            (40044, 11001),
            (40045, 27018),
            (40046, 11000),
            (40047, 27017)
        ]
    );
    let (label, window) = catalog.room_schedule(7).unwrap().unwrap();
    assert_eq!(label, "night");
    assert_eq!(window, &room.policy.schedule[0]);
    assert!(!room.policy.mod_auto_update);
    assert!(!room.policy.idle_regeneration);
    for (time, open) in [
        ("00:30", true),
        ("04:15", false),
        ("23:44", false),
        ("23:45", true),
    ] {
        let instant = format!("2026-01-01T{time}:00Z").parse().unwrap();
        assert_eq!(room.policy.schedule_at(instant).unwrap().open, open);
    }
    let other = catalog.fleet_room(8, None, None).unwrap();
    assert_eq!(other.deployment.image, "example:stable");
    assert!(other.policy.idle_regeneration);
    assert!(other.policy.schedule.is_empty());
    assert_eq!(catalog.room_name(8).unwrap(), "Team-008-World");
}

#[test]
fn catalog_rejects_positional_arrays_in_place_of_objects() {
    let template = json!({"name":"a","parts":["FOREST"],"rooms":[[1,1]]});
    let window = json!({"start":"09:00","end":"13:00"});
    for input in [
        json!([]),
        json!({"templates":[template],"deployment":["example:stable"]}),
        json!({"deployment":{"ports":[[31000,10999]]}}),
        json!({"port_plan":[30000,4]}),
        json!({"policy":["UTC"]}),
        json!({"policy":{"schedule":[["09:00","13:00"]]}}),
        json!({"parts":{"a":[]}}),
        json!({"shared":{"a":[]}}),
        json!({"base":{"settings":[]}}),
        json!({"base":{"mods":{"entries":{"token":[]}}}}),
        json!({"templates":[["a",null,[[1,1]],["FOREST"],null]]}),
        json!({"templates":[{"name":"a","parts":["FOREST"],"preset":[]}]}),
        json!({"templates":[template],"overrides":[[[[1,1]],"Preview","example:next"]]}),
        json!({"templates":[template],"schedules":[[[[1,1]],"day",window]]}),
        json!({"templates":[template],"schedules":[{"rooms":[[1,1]],"label":"day","window":["09:00","13:00"]}]}),
    ] {
        assert!(Catalog::from_value(input.clone()).is_err(), "{input}");
    }
}

#[test]
fn catalog_rejects_conflicts_and_invalid_ranges_before_building_rooms() {
    let template = json!({"name":"a","parts":["FOREST_CAVES"],"rooms":[[1,2]]});
    let schedule = json!({"label":"day","rooms":[[1,1]],"window":{"start":"09:00","end":"13:00"}});
    let deployment = json!({"ports":[{"container":10999,"host":31000}]});
    for fields in [
        json!({"parts":{"FOREST":{}}}),
        json!({"shared":{"custom":{}},"parts":{"custom":{}}}),
        json!({"templates":[{"name":"bad","parts":["missing"]}]}),
        json!({"templates":[template,{"name":"a","parts":["FOREST"]}]}),
        json!({"templates":[template,{"name":"b","parts":["FOREST"],"rooms":[[2,3]]}]}),
        json!({"idle_regeneration":[[2,1]]}),
        json!({"idle_regeneration":[[1,300]]}),
        json!({"idle_regeneration":[[3,3]]}),
        json!({"overrides":[{"rooms":[[1,2],[2,2]],"label":"X"}]}),
        json!({"schedules":[schedule,schedule]}),
        json!({"schedules":[schedule],"policy":{"schedule":[schedule["window"]]}}),
        json!({"idle_regeneration":[[1,1]],"policy":{"idle_regeneration":true}}),
        json!({"port_plan":{"base":65530,"stride":4}}),
        json!({"port_plan":{"base":30000,"stride":3}}),
        json!({"port_plan":{"base":30000,"stride":4},"deployment":deployment}),
        json!({"deployment":deployment}),
        json!({"deployment":{"ports":[{"container":4433,"host":31000}]}}),
        json!({"unknown_field":true}),
    ] {
        let mut input = json!({"templates":[template]});
        input
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        assert!(Catalog::from_value(input).is_err(), "{fields}");
    }
}

#[test]
fn edits_reject_positional_arrays_that_would_reset_room_configuration() -> Result<()> {
    let room = Room::new(
        1,
        ClusterConfig::from_value(json!({
            "shards":{"forest":{"settings":{}}},
            "settings":{"max_players":7},
            "downloads":{"items":[42]}
        }))?,
    )?;
    for (path, value) in [
        ("/cluster/downloads", json!([])),
        ("/cluster/settings", json!([])),
        ("/cluster/shards/forest/settings", json!([])),
        ("/deployment/ports", json!([[31000, 10999]])),
    ] {
        assert!(room.with_field(path, value).is_err(), "{path}");
    }
    let reset = ("/cluster/downloads", json!({}));
    let append = ("/cluster/downloads/items/-", json!(50));
    let updated = room.edit_fields(&[reset.clone(), append], &[])?;
    assert_eq!(updated.get("/cluster/downloads/items")?, json!([50]));
    let index = "/cluster/downloads/items/0";
    assert!(
        room.edit_fields(&[reset.clone(), (index, json!(7))], &[])
            .is_err()
    );
    assert!(room.edit_fields(&[reset], &[index]).is_err());

    let cleared = room.with_field("/cluster/downloads/items", json!([]))?;
    assert_eq!(cleared.get("/cluster/downloads/items")?, json!([]));
    assert_eq!(cleared.get("/cluster/settings/max_players")?, 7);
    Ok(())
}

#[test]
fn edits_validate_once_preserve_secrets_and_handle_defaults_arrays_and_escapes() {
    let mut original = ordinary();
    original.deployment.environment.insert(
        "OTEL_EXPORTER_OTLP_LOGS_HEADERS".into(),
        "authorization=fixture-credential".into(),
    );
    let changed = original
        .edit_fields(
            &[
                ("/cluster/settings/whitelist_slots", json!(12)),
                ("/cluster/settings/max_players", json!(12)),
                ("/cluster/mod_settings/force_enabled/-", json!("local")),
                (
                    "/policy/schedule/-",
                    json!({"start":"22:00", "end":"05:00"}),
                ),
                ("/policy/schedule/0/end", json!("06:00")),
                ("/deployment/image", json!("quay.io/example/dst:beta")),
                (
                    "/deployment/environment/API_KEY",
                    json!("fixture-credential"),
                ),
            ],
            &[],
        )
        .unwrap();
    assert_eq!(
        changed.get("/cluster/settings/whitelist_slots").unwrap(),
        12
    );
    assert_eq!(changed.get("/policy/schedule/0/end").unwrap(), "06:00");
    assert_eq!(
        changed
            .get("/cluster/mod_settings/force_enabled/0")
            .unwrap(),
        "local"
    );
    assert!(
        !serde_json::to_string(&changed)
            .unwrap()
            .contains("fixture-credential")
    );
    assert_eq!(
        changed.to_value()["deployment"]["environment"]["OTEL_EXPORTER_OTLP_LOGS_HEADERS"],
        "authorization=fixture-credential"
    );
    assert_eq!(
        changed.get("/deployment/environment/API_KEY").unwrap(),
        "**********"
    );
    assert_eq!(
        changed.deployment.environment["API_KEY"],
        "fixture-credential"
    );
    assert_eq!(changed.cluster.resolved()["token"], "test-token");
    assert_eq!(original.get("/cluster/settings/max_players").unwrap(), 9);
    assert!(original.policy.schedule.is_empty());
    assert!(
        !serde_json::to_string(&changed)
            .unwrap()
            .contains("test-token")
    );
    assert!(
        original
            .with_field("/cluster/settings/whitelist_slots", json!(12))
            .is_err()
    );
    assert!(
        changed
            .with_field("/cluster/settings/max_players", json!(65))
            .is_err()
    );
    let reset = changed
        .without_field("/policy/schedule/0")
        .unwrap()
        .without_field("/deployment/image")
        .unwrap()
        .without_field("/cluster/settings/max_snapshots")
        .unwrap();
    assert!(reset.policy.schedule.is_empty());
    assert_eq!(reset.deployment.image, DeploymentOptions::default().image);
    assert_eq!(reset.get("/cluster/settings/max_snapshots").unwrap(), 6);
    assert!(
        reset
            .without_field("/cluster/settings/max_snapshots")
            .is_err()
    );
    let changed = changed
        .with_field(
            "/cluster/shards/forest/mods/entries/custom",
            json!({"configuration_options":{"a/b~c":"old"}}),
        )
        .unwrap()
        .with_field(
            "/cluster/shards/forest/mods/entries/custom/configuration_options/a~1b~0c",
            json!("new"),
        )
        .unwrap();
    assert_eq!(
        changed
            .get("/cluster/shards/forest/mods/entries/custom/configuration_options/a~1b~0c")
            .unwrap(),
        "new"
    );
    for pointer in [
        "/number",
        "",
        "/cluster/blocklist",
        "/cluster/adminlist/child",
        "/cluster/settings/~2",
        "/policy/schedule/01",
        "/policy/schedule/-1",
        "/policy/schedule/1",
    ] {
        assert!(changed.without_field(pointer).is_err(), "{pointer}");
    }
    assert!(
        changed
            .with_field("/cluster", json!({"blocklist":"new"}))
            .is_err()
    );
    assert!(
        changed
            .with_field("/policy/timezone", json!("invalid"))
            .is_err()
    );
    assert!(
        changed
            .with_field("/policy/schedule", json!([["20:00", "02:00"]]))
            .is_err()
    );
}

#[test]
fn saving_an_unset_ini_field_restores_the_native_default() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let store = RoomStore::new(directory.path());
    let field = "/cluster/settings/max_snapshots";
    store.save(&ordinary().with_field(field, json!(8))?)?;
    let loaded = store.load(299)?;
    assert_eq!(loaded.get(field)?, 8);
    store.save(&loaded.without_field(field)?)?;
    let saved = store.load(299)?;
    assert!(saved.to_value().pointer(field).is_none());
    assert_eq!(saved.get(field)?, 6);
    Ok(())
}

#[test]
fn store_round_trip_keeps_live_lists_saves_control_state_and_existing_keys() {
    let directory = tempfile::tempdir().unwrap();
    let store = RoomStore::new(directory.path().join("rooms"));
    assert!(store.numbers().unwrap().is_empty());
    assert!(!store.root().exists());
    let mut room = Catalog::lst()
        .fleet_room(16, Some("test-token"), None)
        .unwrap();
    assert!(store.save(&room).is_err());
    room.deployment = DeploymentOptions::default();
    let written = store.save(&room).unwrap();
    let root = store.path(16).unwrap();
    assert!(written.contains(&root.join("cluster.ini")));
    let previous = store.load(16).unwrap();
    assert_eq!(previous.template, room.template);
    assert_eq!(previous.policy, room.policy);
    assert_eq!(store.numbers().unwrap(), [16]);
    let key = previous.cluster.resolved()["settings"]["cluster_key"].clone();
    assert!(key.as_str().is_some_and(|value| !value.is_empty()));
    fs::write(root.join("blocklist.txt"), b"KU_newlybanned\r\n").unwrap();
    fs::create_dir_all(root.join("cave/save/session")).unwrap();
    fs::write(root.join("cave/save/session/world"), b"world\0\xff").unwrap();
    let mut guard = RoomLock::try_acquire(&root).unwrap();
    let mut state = crate::policy::PolicyState::load(&guard).unwrap();
    state.queue_mod_update(false).unwrap();
    state.save(&mut guard).unwrap();
    guard
        .update_state(|state| {
            state.insert(
                "recovery".into(),
                json!({"phase":"used","shards":["forest","cave"]}),
            );
            Ok(())
        })
        .unwrap();
    let locked = store.save(&room).unwrap_err();
    assert_eq!(locked.code, crate::ErrorCode::Busy);
    assert_eq!(store.numbers().unwrap(), [16]);
    drop(guard);
    let previous = store.load(16).unwrap();
    let changed = previous
        .with_field("/cluster/settings/max_players", json!(12))
        .unwrap();
    assert_eq!(store.save(&changed).unwrap(), [root.join("cluster.ini")]);
    assert_eq!(
        fs::read(root.join("blocklist.txt")).unwrap(),
        b"KU_newlybanned\r\n"
    );
    assert_eq!(
        fs::read(root.join("cave/save/session/world")).unwrap(),
        b"world\0\xff"
    );
    let loaded = store.load(16).unwrap();
    assert!(
        serde_json::to_value(&loaded).unwrap()["cluster"]
            .get("blocklist")
            .is_none()
    );
    assert_eq!(loaded.cluster.resolved()["settings"]["cluster_key"], key);
    let new_label = loaded.with_field("/template", json!("custom")).unwrap();
    store.save(&new_label).unwrap();
    let policy_edit = loaded
        .with_field("/policy/mod_auto_update", json!(false))
        .unwrap();
    let native = fs::read(root.join("cluster.ini")).unwrap();
    store.save_policy(&policy_edit).unwrap();
    assert_eq!(fs::read(root.join("cluster.ini")).unwrap(), native);
    let guard = RoomLock::try_acquire(&root).unwrap();
    let control = guard.read_state().unwrap();
    assert_eq!(control["template"], "custom");
    assert_eq!(control["policy"]["mod_auto_update"], false);
    assert_eq!(crate::policy::PolicyState::load(&guard).unwrap(), state);
    assert_eq!(control["recovery"]["phase"], "used");
    assert!(!control.contains_key("cluster"));
    assert!(!control.contains_key("deployment"));
    drop(guard);
    fs::remove_file(root.join(files::STATE_FILE)).unwrap();
    let loaded = store.load(16).unwrap();
    assert_eq!(loaded.policy, Policy::default());
    assert!(loaded.template.is_none());
    assert!(!root.join(files::STATE_FILE).exists());
}

#[test]
fn store_reads_external_changes_and_rejects_unsafe_paths_and_control_before_writing() {
    let directory = tempfile::tempdir().unwrap();
    let store = RoomStore::new(directory.path().join("rooms"));
    store.save(&ordinary()).unwrap();
    let root = store.path(299).unwrap();
    let cluster = root.join("cluster.ini");
    fs::write(
        &cluster,
        fs::read_to_string(&cluster)
            .unwrap()
            .replace("max_players = 9", "max_players = 11"),
    )
    .unwrap();
    assert_eq!(
        store
            .load(299)
            .unwrap()
            .get("/cluster/settings/max_players")
            .unwrap(),
        11
    );
    let before = fs::read(&cluster).unwrap();
    fs::write(root.join(files::STATE_FILE), "[]").unwrap();
    assert!(store.save(&ordinary()).is_err());
    assert_eq!(fs::read(&cluster).unwrap(), before);
    assert!(store.path(300).is_err());
    let alias = directory.path().join("alias");
    symlink(store.root(), &alias).unwrap();
    let alias = RoomStore::new(alias);
    assert!(alias.numbers().is_err());
    assert!(alias.load(299).is_err());
    assert!(alias.save(&ordinary()).is_err());
    let quadlets = directory.path().join("quadlets");
    fs::create_dir(&quadlets).unwrap();
    fs::write(quadlets.join("dst-299.container"), "invalid").unwrap();
    fs::remove_file(root.join(files::STATE_FILE)).unwrap();
    assert!(store.with_quadlet_dir(quadlets).load(299).is_err());
}
