use std::{fs, path::Path};

use dst_server::{
    ErrorCode,
    archive::{self, ImportLevel},
    config::{ClusterConfig, ConfigFiles},
    maps::{self, MapFields},
    saves::{self, EntityFilter, KleiEncoding, PlayerSnapshotState, Save},
};

const SESSION: &str = "0123456789ABCDEF";
const WORLD: &[u8] = br#"return {meta={session_identifier="0123456789ABCDEF",saveversion=5.27},
    ents={},map={prefab="forest",width=1,height=1,tiles="VlJTTgABAAAAAQA=",
    topology={ids={},nodes={},edges={},colours={},overrides={},level_type="SURVIVAL"}}}"#;
const PLAYER: &str = "Upper/save/session/0123456789ABCDEF/A7H8MC6JHT1V";

fn fixture() -> ConfigFiles {
    [
        ("cluster.ini", b"[SHARD]\ncluster_key = original-key\n[NETWORK]\ncluster_password = private-password\nwhitelist_slots = 20\n[GAMEPLAY]\npvp = false\n".as_slice()),
        ("cluster_token.txt", b"local-token\n"),
        ("Upper/server.ini", b"[SHARD]\nname = Surface\nid = 1\nis_master = true\n[ACCOUNT]\nencode_user_path = true\n"),
        ("Upper/save/shardindex", br#"KLEI     1 return {session_id="0123456789ABCDEF",server={max_players=32,pvp=true,encode_user_path=false}}"#),
        ("Upper/save/session/0123456789ABCDEF/0000000001", WORLD),
        ("Upper/save/session/0123456789ABCDEF/0000000001.meta", b"original-meta"),
        ("Upper/save/session/0123456789ABCDEF/0000000002", b"return {"),
        ("Upper/save/session/0123456789ABCDEF/A7H8MC6JHT1V/0000000001", b"player\x00\xff"),
        ("Upper/save/session/0123456789ABCDEF/A7H8MC6JHT1V/savelocation", b"\x81\0\0\0\x01"),
    ].into_iter().map(|(path, bytes)| (path.into(), bytes.to_vec())).collect()
}

fn write_files(root: &Path, files: &ConfigFiles) -> anyhow::Result<()> {
    for (path, bytes) in files {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(path, bytes)?;
    }
    Ok(())
}

#[tokio::test]
async fn reading_keeps_the_native_files_and_selects_only_complete_worlds() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let files = fixture();
    write_files(root.path(), &files)?;
    let directory = Save::open(root.path()).await?;
    let memory = Save::from_files(files.clone())?;
    assert_eq!(memory.config()?, directory.config()?);
    assert_eq!(memory.files(), Some(&files));
    assert!(!format!("{memory:?}").contains("local-token"));

    for save in [memory, directory] {
        let config = save.config()?;
        assert_eq!(config.settings.cluster_key(), Some("original-key".into()));
        assert_eq!(config.settings.max_players(), 32);
        assert_eq!(config.settings.whitelist_slots(), 20);
        assert!(!config.settings.pvp());
        assert!(config.shards["Upper"].settings.encode_user_path());
        assert_eq!(
            config.shards["Upper"].settings.name(),
            Some("Surface".into())
        );
        assert_eq!(config.shards["Upper"].settings.id(), Some(1));
        assert_eq!(config.token.as_deref(), Some("local-token"));
        let display = serde_json::to_string(&config)?;
        for secret in ["original-key", "private-password", "local-token"] {
            assert!(!display.contains(secret));
        }
        assert_eq!(save.active_session("Upper")?.as_deref(), Some(SESSION));
        assert!(save.has_worlds()?);
        let snapshots = save.list_snapshots("Upper")?;
        assert_eq!(
            snapshots
                .iter()
                .map(|item| item.snapshot_id)
                .collect::<Vec<_>>(),
            [2, 1]
        );
        assert_eq!(save.read_map("Upper").await?.origin.snapshot_id, Some(1));
        let inspection = save.inspect().await?;
        let upper = &inspection.shards["Upper"];
        assert_eq!(upper.latest_snapshot_id, Some(2));
        assert_eq!(upper.snapshot_count, 2);
        assert_eq!(upper.world.as_ref().unwrap().snapshot_id, Some(1));
        assert_eq!(save.inspect_world("Upper").await?.snapshot_id, Some(1));
        assert!(save.inspect_shard("Upper", Some(2)).await.is_err());
        let filter = EntityFilter::default();
        assert_eq!(
            save.query_entities("Upper", &filter).await?.total_matched,
            0
        );
        assert!(
            save.query_entities_with("Upper", Some(2), &filter)
                .await
                .is_err()
        );
        assert!(
            save.read_map_with("Upper", Some(2), MapFields::default())
                .await
                .is_err()
        );
        assert!(save.read_snapshot(&snapshots[0]).await.is_err());
        let map = save.read_snapshot(&snapshots[1]).await?;
        assert_eq!(map.origin.session.as_deref(), Some(SESSION));
        let out = tempfile::tempdir()?;
        let export = out.path().join("selected");
        assert!(save.export_snapshots(&snapshots, &export).is_err());
        assert!(!export.exists());
        save.export_snapshots(&snapshots[1..], &export)?;
        let path = snapshots[1].world_file()?;
        assert_eq!(fs::read(export.join(&path))?, WORLD);
        assert_eq!(
            fs::read(export.join(path.with_extension("meta")))?,
            b"original-meta"
        );
        assert!(save.export_snapshots(&snapshots[1..], &export).is_err());
        let exported = Save::open(export).await?;
        assert_eq!(
            exported
                .read_snapshot(&snapshots[1])
                .await?
                .origin
                .snapshot_id,
            Some(1)
        );
    }

    let mut config = ClusterConfig::from_dir(root.path())?;
    config.settings.max_players = Some(40);
    config.save(root.path())?;
    let reread = ClusterConfig::from_dir(root.path())?;
    assert_eq!(reread.settings.max_players(), 40);
    assert_eq!(reread.settings.cluster_key(), Some("original-key".into()));
    assert!(reread.shards["Upper"].settings.encode_user_path());
    for (path, bytes) in files.iter().filter(|(p, _)| p.starts_with("Upper/save")) {
        assert_eq!(fs::read(root.path().join(path))?, *bytes);
    }
    let imported = archive::import_cluster(root.path()).await?;
    assert!(
        !imported.config().shards["Upper"]
            .settings
            .encode_user_path()
    );
    assert_ne!(
        imported.config().settings.cluster_key(),
        reread.settings.cluster_key()
    );
    assert_eq!(imported.config().token.as_deref(), Some(""));
    assert_eq!(
        imported.files()
            [Path::new("Upper/save/session/0123456789ABCDEF/KU_ABCDEFG__/savelocation")],
        b"\x81\0\0\0\x01"
    );
    assert!(root.path().join(PLAYER).is_dir());
    Ok(())
}

#[tokio::test]
async fn inspection_rejects_a_foreign_session_without_implicit_fallback() -> anyhow::Result<()> {
    let mut files = fixture();
    let foreign =
        br#"return {meta={session_identifier="OTHER",mod=loadstring("unused")},map={},ents={}}"#;
    files.insert(
        format!("Upper/save/session/{SESSION}/0000000002").into(),
        foreign.to_vec(),
    );
    let save = Save::from_files(files)?;
    for error in [
        save.inspect().await.unwrap_err(),
        save.query_entities("Upper", &EntityFilter::default())
            .await
            .unwrap_err(),
    ] {
        assert!(error.message.contains("disagrees"));
    }
    assert_eq!(
        save.inspect_world_with("Upper", Some(1)).await?.snapshot_id,
        Some(1)
    );
    assert_eq!(
        saves::parse_world(foreign)?.session.as_deref(),
        Some("OTHER")
    );
    Ok(())
}

#[tokio::test]
async fn a_longer_identifier_cannot_trigger_incomplete_world_fallback() -> anyhow::Result<()> {
    let mut files = fixture();
    // Exercise the directory reader's 64-byte sample as well as full snapshot parsing.
    files.insert(
        format!("Upper/save/session/{SESSION}/0000000002").into(),
        b"locally_corrupt".repeat(5),
    );
    let root = tempfile::tempdir()?;
    write_files(root.path(), &files)?;
    for save in [Save::open(root.path()).await?, Save::from_files(files)?] {
        assert!(save.read_map("Upper").await.is_err());
        assert!(save.inspect_world("Upper").await.is_err());
    }
    Ok(())
}

#[tokio::test]
async fn compressed_snapshots_keep_their_bytes_and_player_identity() -> anyhow::Result<()> {
    let mut files = fixture();
    let path = format!("Upper/save/session/{SESSION}/0000000002");
    let wrapped = saves::encode_klei(WORLD, KleiEncoding::Klei1D)?;
    files.insert(path.clone().into(), wrapped.clone());
    // The writer can stop within a Base64 quartet or the compressed header.
    let n = wrapped.len();
    for (id, end) in (3..).zip([n - 4, n - 5, n - 6, n - 7, 31]) {
        files.insert(
            format!("Upper/save/session/{SESSION}/{id:010}").into(),
            wrapped[..end].to_vec(),
        );
    }
    files.insert(format!("{PLAYER}/0000000002").into(), Vec::new());
    files.insert(
        format!("Upper/save/session/{SESSION}/unused/note").into(),
        Vec::new(),
    );
    let root = tempfile::tempdir()?;
    write_files(root.path(), &files)?;
    for save in [Save::open(root.path()).await?, Save::from_files(files)?] {
        let inspection = save.inspect().await?;
        let upper = &inspection.shards["Upper"];
        assert_eq!(upper.player_count, 1);
        assert_eq!(upper.latest_snapshot_id, Some(7));
        assert!(save.inspect_world_with("Upper", Some(7)).await.is_err());
        let world = upper.world.as_ref().unwrap();
        assert_eq!(world.encoding, KleiEncoding::Klei1D);
        assert_eq!(world.byte_size, wrapped.len() as u64);
        assert_eq!(world.snapshot_id, Some(2));
        let players = save.list_players().await?;
        assert_eq!(players.len(), 1);
        assert_eq!(players[0].userid, "KU_ABCDEFG_");
        assert_eq!(players[0].snapshot_count, 2);
        assert_eq!(players[0].player.state, PlayerSnapshotState::Despawned);
        let map = save.read_map("Upper").await?;
        assert_eq!(map.origin.snapshot_id, Some(2));
        let output = tempfile::tempdir()?;
        let selected = output.path().join("selected");
        save.export_snapshots(&[(&map.origin).try_into()?], &selected)?;
        assert_eq!(fs::read(selected.join(&path))?, wrapped);
    }
    assert_eq!(maps::decode(&wrapped)?, maps::decode(WORLD)?);
    Ok(())
}

#[test]
fn non_world_tables_and_invalid_clocks_cannot_report_progress() -> anyhow::Result<()> {
    let index = br#"return {server={},session_id="SESSION"}"#;
    assert!(saves::parse_world(index).is_err());
    assert!(saves::parse_world_entities(index, &EntityFilter::default()).is_err());
    let bad_clock = br#"return {map={},world_network={persistdata={clock={cycles="bad"}}}}"#;
    assert!(saves::parse_world(bad_clock)?.clock.is_none());
    Ok(())
}

#[tokio::test]
async fn config_and_maps_do_not_read_unselected_player_files_or_lua() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    write_files(root.path(), &fixture())?;
    std::os::unix::fs::symlink("missing", root.path().join(PLAYER).join("0000000002"))?;
    let save = Save::open(root.path()).await?;
    assert_eq!(save.config()?.settings.max_players(), 32);
    fs::write(
        root.path().join("Upper/worldgenoverride.lua"),
        "local p='CUSTOM_FROST' return {override_enabled=true,preset=p}",
    )?;
    assert_eq!(save.config().unwrap_err().code, ErrorCode::Unsupported);
    assert_eq!(save.read_map("Upper").await?.width, 1);
    assert!(archive::import_cluster(root.path()).await.is_err());
    let mut invalid = fixture();
    invalid.insert("../escape".into(), Vec::new());
    assert!(Save::from_files(invalid).is_err());
    Ok(())
}

#[test]
fn reading_keeps_the_native_path_defaults_for_client_and_dedicated_saves() -> anyhow::Result<()> {
    let mut files = ConfigFiles::from([(
        "Master/save/shardindex".into(),
        b"return {server={}}".to_vec(),
    )]);
    let client = Save::from_files(files.clone())?;
    assert!(
        !client.config()?.shards["Master"]
            .settings
            .encode_user_path()
    );
    files.insert("Master/server.ini".into(), Vec::new());
    files.insert("cluster.ini".into(), Vec::new());
    let dedicated = Save::from_files(files)?;
    assert!(
        dedicated.config()?.shards["Master"]
            .settings
            .encode_user_path()
    );
    Ok(())
}

#[test]
fn client_indexes_with_only_a_location_preserve_the_world_type() -> anyhow::Result<()> {
    let files = ConfigFiles::from([
        (
            "Above/save/shardindex".into(),
            b"return {server={},world={options={location='forest'}}}".to_vec(),
        ),
        (
            "Lower/save/shardindex".into(),
            b"return {server={},world={options={location='cave'}}}".to_vec(),
        ),
    ]);
    let config = Save::from_files(files)?.config()?;
    for (name, preset) in [("Above", "SURVIVAL_TOGETHER"), ("Lower", "DST_CAVE")] {
        assert_eq!(
            config.shards[name]
                .world()
                .unwrap()
                .worldgen_preset()
                .as_deref(),
            Some(preset)
        );
    }
    Ok(())
}

#[tokio::test]
async fn an_index_can_exist_before_the_first_world_file() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let files = ConfigFiles::from([(
        "Master/save/shardindex".into(),
        format!("return {{server={{}},session_id='{SESSION}'}}").into_bytes(),
    )]);
    write_files(root.path(), &files)?;
    for save in [Save::open(root.path()).await?, Save::from_files(files)?] {
        assert_eq!(save.active_session("Master")?.as_deref(), Some(SESSION));
        assert!(save.list_snapshots("Master")?.is_empty());
        assert!(save.read_map("Master").await.is_err());
    }
    Ok(())
}

#[tokio::test]
async fn reading_keeps_the_native_shard_name_even_if_windows_rejects_it() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    write_files(root.path(), &fixture())?;
    fs::rename(root.path().join("Upper"), root.path().join("Upper:west"))?;
    let shard = root.path().join("Upper:west");
    fs::write(
        shard.join("worldgenoverride.lua"),
        "return {override_enabled=true,settings_preset='CUSTOM_WEST',worldgen_preset='SURVIVAL_TOGETHER'}",
    )?;
    fs::create_dir(shard.join("save/world_presets"))?;
    fs::write(
        shard.join("save/world_presets/CUSTOM_WEST.wsp"),
        "return {baseid='SURVIVAL_TOGETHER',name='West',desc='',overrides={day='onlyday'}}",
    )?;
    let save = Save::open(root.path()).await?;
    assert!(save.config()?.shards.contains_key("Upper:west"));
    assert_eq!(save.read_map("Upper:west").await?.width, 1);
    assert!(archive::import_cluster(root.path()).await.is_err());
    Ok(())
}

#[tokio::test]
async fn restore_keeps_index_settings_and_validates_before_publication() -> anyhow::Result<()> {
    let source = tempfile::tempdir()?;
    let mut files = fixture();
    files.remove(Path::new("Upper/save/session/0123456789ABCDEF/0000000002"));
    files.insert("cluster.ini".into(), Vec::new());
    files.insert(
        "Upper/save/shardindex".into(),
        br#"return {session_id="0123456789ABCDEF",server={max_players=12}}"#.to_vec(),
    );
    write_files(source.path(), &files)?;
    let imported = archive::import_cluster(source.path()).await?;
    for level in [ImportLevel::Data, ImportLevel::Runtime] {
        let target = tempfile::tempdir()?;
        let root = target.path();
        fs::create_dir_all(root.join("Upper/save"))?;
        fs::write(root.join("Upper/server.ini"), "[SHARD]\nis_master=true\n")?;
        let index = root.join("Upper/save/shardindex");
        fs::write(
            &index,
            "return {server={max_players=32,online_mode=false,privacy_type=2,pvp=true,encode_user_path=false}}",
        )?;
        let ini = root.join("cluster.ini");
        fs::write(&ini, "[NETWORK]\nwhitelist_slots=33\n")?;
        let before = fs::read(&index)?;
        let error = imported.restore_with(root, level).unwrap_err();
        assert!(error.message.contains("whitelist_slots"));
        assert_eq!(fs::read(&index)?, before);
        assert!(!root.join("Upper/save/session").exists());
        fs::write(
            &ini,
            "[NETWORK]\nwhitelist_slots=20\ncluster_password=local-secret\n",
        )?;
        let restored = imported.restore_with(root, level)?;
        assert_eq!(restored, ClusterConfig::from_dir(root)?);
        let settings = restored.settings;
        assert_eq!(
            (settings.max_players(), settings.whitelist_slots()),
            (32, 20)
        );
        assert!(settings.offline_cluster() && settings.lan_only_cluster() && settings.pvp());
        assert!(!restored.shards["Upper"].settings.encode_user_path());
        assert!(
            root.join("Upper/save/session/0123456789ABCDEF/KU_ABCDEFG__/savelocation")
                .is_file()
        );
        assert!(!fs::read_to_string(&index)?.contains("local-secret"));
    }
    Ok(())
}

#[tokio::test]
async fn restore_rejects_incomplete_heads_and_keeps_local_restrictions() -> anyhow::Result<()> {
    let source = tempfile::tempdir()?;
    write_files(source.path(), &fixture())?;
    let target = tempfile::tempdir()?;
    write_files(target.path(), &fixture())?;
    fs::write(
        target.path().join("cluster.ini"),
        "[NETWORK]\ncluster_password = target-password\n[STEAM]\nsteam_group_id = 42\nsteam_group_only = true\nsteam_group_admins = true\n",
    )?;
    fs::write(target.path().join("adminlist.txt"), "KU_01234567\n")?;
    let world = target
        .path()
        .join("Upper/save/session/0123456789ABCDEF/0000000001");
    fs::write(&world, b"target-progress")?;
    assert!(
        archive::restore(source.path(), target.path())
            .await
            .is_err()
    );
    assert_eq!(fs::read(&world)?, b"target-progress");
    fs::remove_file(
        source
            .path()
            .join("Upper/save/session/0123456789ABCDEF/0000000002"),
    )?;
    fs::write(target.path().join("Upper/save/shardindex"), "return {")?;
    let restored = archive::restore_with(source.path(), target.path(), ImportLevel::All).await?;
    assert_eq!(fs::read(&world)?, WORLD);
    assert_eq!(restored.settings.max_players(), 32);
    let local = ClusterConfig::from_dir(target.path())?;
    assert_eq!(
        local.settings.cluster_password(),
        Some("target-password".into())
    );
    assert_eq!(local.settings.steam_group_id(), 42);
    assert!(local.settings.steam_group_only() && local.settings.steam_group_admins());
    assert_eq!(
        fs::read(target.path().join("cluster_token.txt"))?,
        b"local-token\n"
    );
    assert_eq!(
        fs::read(target.path().join("adminlist.txt"))?,
        b"KU_01234567\n"
    );
    Ok(())
}
