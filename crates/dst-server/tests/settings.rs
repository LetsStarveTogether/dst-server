use dst_server::{
    config::RoomPreset,
    rooms::{Catalog, TemplateOptions},
    runtime::files::{PermissionFiles, RoomLock},
    runtime::settings::{
        ClusterConfig, LevelDataOverride, ModSettings, WorkshopDownloads, types::ClusterSettings,
    },
    tools::lua::{MAX_SOURCE_BYTES, parse_return_table},
};
use serde_json::json;

#[test]
fn event_templates_reject_the_other_game_mode_after_settings_are_merged() {
    for (template, mode) in [("forge", "quagmire"), ("gorge", "lavaarena")] {
        let settings = ClusterSettings {
            game_mode: Some(mode.into()),
            ..Default::default()
        };
        assert!(
            Catalog::lst()
                .build_template_with(
                    template,
                    TemplateOptions {
                        settings: Some(settings),
                        ..Default::default()
                    }
                )
                .is_err()
        );
    }
}

#[test]
fn event_modes_check_imported_secondary_levels_when_the_cluster_is_built() {
    let forest = LevelDataOverride::parse(
        "return {id='SAVED',name='World',desc='',location='forest',overrides={task_set='default'}}",
    )
    .unwrap();
    let patch = RoomPreset::from_value(json!({
        "settings": {"master_ip": "localhost", "game_mode": "quagmire"},
        "shards": {"secondary": {
            "settings": {
                "is_master": false, "name": "Secondary",
                "server_port": 11000, "master_server_port": 27017
            },
            "level": forest
        }}
    }))
    .unwrap();
    let composed =
        RoomPreset::compose(&[Catalog::native().preset("QUAGMIRE").unwrap(), patch]).unwrap();
    assert!(composed.build().is_err());
    let settings = ClusterSettings {
        game_mode: Some("custom".into()),
        ..Default::default()
    };
    composed.build_with(None, None, Some(settings)).unwrap();
}

#[test]
fn level_render_omits_null_fields_and_preserves_the_explicit_override_kind() {
    let level = LevelDataOverride::from_value(json!({
        "id": "SAVED", "name": "World", "desc": "", "location": "cave", "version": null,
        "overrides": {"kind": "cave", "values": {"task_set": "cave_default", "has_ocean": null}}
    }))
    .unwrap();
    let source = level.render().unwrap();
    assert_eq!(
        parse_return_table(&source).unwrap(),
        json!({
            "id": "SAVED", "name": "World", "desc": "", "location": "cave",
            "overrides": {"task_set": "cave_default"}
        })
    );
    let parsed = LevelDataOverride::parse(&source).unwrap();
    assert_eq!(parsed.data().overrides.kind(), "cave");
}

#[test]
fn oversized_call_lists_fail_during_rendering() {
    let names: Vec<_> = (1..=17_000).map(|i| format!("local{i}")).collect();
    let mods = ModSettings::from_value(json!({"force_enabled": names})).unwrap();
    assert!(mods.render().is_err());

    let items: Vec<_> = (1..=17_000).collect();
    let downloads = WorkshopDownloads::from_value(json!({"items": items})).unwrap();
    assert!(downloads.render().is_err());
}

#[test]
fn mod_flags_count_toward_the_token_limit() {
    // 16,383 string calls, one flag and EOF fill all 65,536 tokens.
    let names: Vec<_> = (1..=16_383).map(|i| format!("local{i:05}")).collect();
    let mut values = json!({"force_enabled": names, "mod_errors": true});
    let mods = ModSettings::from_value(values.clone()).unwrap();
    assert_eq!(ModSettings::parse(&mods.render().unwrap()).unwrap(), mods);

    values["debug_print"] = json!(true);
    assert!(ModSettings::from_value(values).unwrap().render().is_err());
}

#[test]
fn escaped_mod_names_fit_the_entire_script_byte_limit() {
    let padding = "x".repeat(256 - "ForceEnableMod(\"0000\\\"\")\n".len());
    let mut names: Vec<_> = (0..MAX_SOURCE_BYTES / 256)
        .map(|i| format!("{i:04}\"{padding}"))
        .collect();
    let mods = ModSettings::from_value(json!({"force_enabled": names})).unwrap();
    let source = mods.render().unwrap();
    assert_eq!(source.len(), MAX_SOURCE_BYTES);
    assert_eq!(ModSettings::parse(&source).unwrap(), mods);

    names[0].push('x');
    let larger = ModSettings::from_value(json!({"force_enabled": names})).unwrap();
    assert!(larger.render().is_err());
}

#[test]
fn overflowing_merged_downloads_leave_the_saved_files_unchanged() {
    let directory = tempfile::tempdir().unwrap();
    let mut room = RoomLock::try_acquire(directory.path()).unwrap();
    let mut values = json!({
        "shards": {"Master": {"settings": {}}},
        "mod_settings": {"force_enabled": ["workshop-1"]},
        "downloads": {"items": (1..=16_382).rev().collect::<Vec<_>>(), "collections": [1]}
    });
    ClusterConfig::from_value(values.clone())
        .unwrap()
        .save(&mut room.while_stopped(), PermissionFiles::Preserve)
        .unwrap();
    ClusterConfig::load(&room).unwrap();
    let files = [
        "mods/modsettings.lua",
        "mods/dedicated_server_mods_setup.lua",
    ]
    .map(|path| (path, room.read_text(path).unwrap()));

    values["mod_settings"]["force_enabled"] = json!(["workshop-1", "workshop-16383"]);
    let config = ClusterConfig::from_value(values).unwrap();
    assert!(config.files().is_err());
    assert!(
        config
            .save(&mut room.while_stopped(), PermissionFiles::Preserve)
            .is_err()
    );
    for (path, contents) in files {
        assert_eq!(room.read_text(path).unwrap(), contents);
    }
}
