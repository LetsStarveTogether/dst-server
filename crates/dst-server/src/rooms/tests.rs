use std::os::unix::fs::symlink;

use chrono::Timelike;
use serde_json::Map;

use super::*;

fn ordinary() -> Room {
    Room::new(
        299,
        build_template("pure_survival", 299, "test-token", None, None).unwrap(),
    )
    .unwrap()
}

#[test]
fn templates_and_fleet_keep_game_modes_schedules_and_independent_room_slots() {
    assert!(Room::from_value(ordinary().as_value()).is_ok());
    let mut old_policy = ordinary().as_value();
    old_policy["schedule"] = json!([]);
    assert!(Room::from_value(old_policy).is_err());
    assert_eq!(
        preset_names(),
        [
            "CAVES",
            "ENDLESS",
            "ENDLESS_GENERATION",
            "ENDLESS_SETTINGS",
            "FOREST",
            "FOREST_CAVES",
            "FOREST_ONLY_NIGHT",
            "LAVAARENA",
            "LIGHTS_OUT_GENERATION",
            "LIGHTS_OUT_SETTINGS",
            "QUAGMIRE",
            "SHARDED"
        ]
    );
    for name in preset_names() {
        preset(name).unwrap();
    }
    assert_eq!(
        preset("SHARDED").unwrap().resolved()["settings"]["shard_enabled"],
        true
    );
    assert_eq!(
        preset("FOREST_CAVES").unwrap().resolved()["shards"]
            .as_object()
            .unwrap()
            .len(),
        2
    );
    assert!(preset("unknown").is_err());
    assert_eq!(
        template_names(),
        [
            "pure_survival",
            "pure_endless",
            "semi_survival",
            "semi_endless",
            "afk",
            "lights_out_survival",
            "lights_out_endless",
            "island_adventure",
            "hamlet",
            "adventure",
            "gorge",
            "forge"
        ]
    );
    assert_eq!(
        room_numbers(),
        (0..=100).chain(200..220).collect::<Vec<_>>()
    );
    for template in template_names() {
        let cluster =
            build_template(template, 299, "test-token", Some("shared-key"), None).unwrap();
        let files = cluster.files().unwrap();
        assert!(files[Path::new("cluster.ini")].contains("LST-朗诵团-299-"));
        assert_eq!(files[Path::new("cluster_token.txt")], "test-token\n");
        assert_eq!(cluster.resolved()["settings"]["cluster_key"], "shared-key");
        let expected = match template {
            "gorge" => "quagmire",
            "forge" => "lavaarena",
            _ => "survival",
        };
        assert_eq!(cluster.resolved()["settings"]["game_mode"], expected);
        if matches!(template, "forge" | "gorge") {
            assert!(files.keys().any(|path| {
                path.file_name()
                    .is_some_and(|name| name == "leveldataoverride.lua")
            }));
        }
    }
    for number in room_numbers() {
        let fleet = fleet_room(number, "test-token", None).unwrap();
        assert_eq!(fleet.number, number);
        assert_eq!(fleet.policy.idle_regeneration, number <= 100);
        assert!(fleet.deployment.start_on_boot);
        assert_eq!(
            fleet.cluster.resolved()["settings"]["cluster_name"],
            room_name(number).unwrap()
        );
        if let Some((label, start, end)) = room_schedule(number).unwrap() {
            assert!(!label.is_empty());
            assert_eq!(fleet.policy.schedule.len(), 1);
            let window = &fleet.policy.schedule[0];
            assert_eq!(window.start.hour(), u32::from(start));
            assert_eq!(window.end.hour(), u32::from(end));
            assert_eq!(window.start.minute(), 0);
            assert_eq!(window.end.minute(), 0);
        } else {
            assert!(fleet.policy.schedule.is_empty());
        }
    }
    assert_eq!(room_schedule(16).unwrap(), Some(("白饭", 10, 18)));
    assert_eq!(room_schedule(20).unwrap(), Some(("晚宴", 18, 0)));
    assert_eq!(room_schedule(28).unwrap(), Some(("夜饮", 0, 8)));
    assert!(room_name(20).unwrap().contains("18-24"));
    assert!(ordinary().policy.schedule.is_empty());
    assert!(!ordinary().policy.idle_regeneration);
    for number in [101, 199, 220, 299] {
        assert!(fleet_room(number, "", None).is_err());
        assert!(room_schedule(number).is_err());
    }
    assert!(build_template("pure_survival", 300, "", None, None).is_err());
    assert!(build_template("unknown", 0, "", None, None).is_err());
    let settings = Map::from_iter([
        ("cluster_name".into(), "Custom".into()),
        ("max_players".into(), 7.into()),
        ("steam_group_only".into(), true.into()),
    ]);
    let customized = build_template("afk", 250, "test-token", None, Some(settings)).unwrap();
    assert_eq!(customized.resolved()["settings"]["cluster_name"], "Custom");
    assert_eq!(customized.resolved()["settings"]["max_players"], 7);
    assert_eq!(customized.resolved()["settings"]["tick_rate"], 1);
}

#[test]
fn edits_validate_once_preserve_secrets_and_handle_defaults_arrays_and_escapes() {
    let mut original = ordinary();
    original.deployment.environment.insert(
        "OTEL_EXPORTER_OTLP_LOGS_HEADERS".into(),
        "authorization=fixture-credential".into(),
    );
    let changed = original
        .edit_many(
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
        changed.as_value()["deployment"]["environment"]["OTEL_EXPORTER_OTLP_LOGS_HEADERS"],
        "authorization=fixture-credential"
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
            .edit("/cluster/settings/whitelist_slots", json!(12), false)
            .is_err()
    );
    assert!(
        changed
            .edit("/cluster/settings/max_players", json!(65), false)
            .is_err()
    );
    let reset = changed
        .edit("/policy/schedule/0", Value::Null, true)
        .unwrap()
        .edit("/deployment/image", Value::Null, true)
        .unwrap()
        .edit("/cluster/settings/max_snapshots", Value::Null, true)
        .unwrap();
    assert!(reset.policy.schedule.is_empty());
    assert_eq!(reset.deployment.image, DeploymentOptions::default().image);
    assert_eq!(reset.get("/cluster/settings/max_snapshots").unwrap(), 6);
    assert!(
        reset
            .edit("/cluster/settings/max_snapshots", Value::Null, true)
            .is_err()
    );
    let changed = changed
        .edit(
            "/cluster/shards/forest/mods/entries/custom",
            json!({"configuration_options":{"a/b~c":"old"}}),
            false,
        )
        .unwrap()
        .edit(
            "/cluster/shards/forest/mods/entries/custom/configuration_options/a~1b~0c",
            json!("new"),
            false,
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
        assert!(
            changed.edit(pointer, Value::Null, true).is_err(),
            "{pointer}"
        );
    }
    assert!(
        changed
            .edit("/cluster", json!({"blocklist":"new"}), false)
            .is_err()
    );
    assert!(
        changed
            .edit("/policy/timezone", json!("invalid"), false)
            .is_err()
    );
}

#[test]
fn store_round_trip_keeps_live_lists_saves_control_state_and_existing_keys() {
    let directory = tempfile::tempdir().unwrap();
    let store = RoomStore::new(directory.path().join("rooms"));
    assert!(store.numbers().unwrap().is_empty());
    assert!(!store.root().exists());
    let mut room = fleet_room(16, "test-token", None).unwrap();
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
            state.insert("recovery".into(), json!({"used":true}));
            Ok(())
        })
        .unwrap();
    assert!(store.save(&room).is_err());
    assert_eq!(store.numbers().unwrap(), [16]);
    drop(guard);
    let previous = store.load(16).unwrap();
    let changed = previous
        .edit("/cluster/settings/max_players", json!(12), false)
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
    let new_label = loaded.edit("/template", json!("custom"), false).unwrap();
    store.save(&new_label).unwrap();
    let policy_edit = loaded
        .edit("/policy/mod_auto_update", json!(false), false)
        .unwrap();
    let native = fs::read(root.join("cluster.ini")).unwrap();
    store.save_policy(&policy_edit).unwrap();
    assert_eq!(fs::read(root.join("cluster.ini")).unwrap(), native);
    let guard = RoomLock::try_acquire(&root).unwrap();
    let control = guard.read_state().unwrap();
    assert_eq!(control["template"], "custom");
    assert_eq!(control["policy"]["mod_auto_update"], false);
    assert_eq!(crate::policy::PolicyState::load(&guard).unwrap(), state);
    assert_eq!(control["recovery"]["used"], true);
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
