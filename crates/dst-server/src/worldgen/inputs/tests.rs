use super::*;
use crate::{files::render_lua_table, rooms::build_template, settings::ClusterConfig};
use dst_worldgen::vanilla::{small_cave_level, small_surface_level};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::fs;

fn options_digest(level: &Value) -> String {
    crate::hex_lower(&Sha256::digest(serde_json::to_vec(level).unwrap()))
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
    let mut config = build_template("pure_survival", 5, "", Some("test-key"), None)?.into_value();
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
    assert!(room.single_surface().is_err());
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
fn custom_cave_names_allow_snapshots_but_cannot_bind_stock_portals() -> Result<()> {
    use crate::worldgen::{GenerationOutput, generate_vanilla};

    let source = paired_room()?;
    let ini = source.path().join("world-2/server.ini");
    fs::write(&ini, fs::read_to_string(&ini)?.replace("Caves", "caves"))?;
    let room = read_vanilla_room(source.path())?;
    let seeds = BTreeMap::from([("surface".into(), 12346), ("world-2".into(), 12347)]);
    let out = tempfile::tempdir()?;
    let snapshots = out.path().join("snapshots");
    let playable = out.path().join("playable");
    let mut output = GenerationOutput {
        snapshots: Some(&snapshots),
        playable: Some(&playable),
        ..Default::default()
    };
    let error = generate_vanilla(&room, &seeds, &Default::default(), output)
        .err()
        .context("published a room with unbound cave entrances")?;
    assert!(error.to_string().contains("Caves"), "{error}");
    assert!(!playable.exists() && !snapshots.exists());

    output.playable = None;
    generate_vanilla(&room, &seeds, &Default::default(), output)?;
    assert!(snapshots.join("world-2/save/session").is_dir());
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
    let mut cave = small_cave_level();
    cave["background_node_range"] = json!([0, 1, 2]);
    fs::write(
        source.path().join("world-2/leveldataoverride.lua"),
        render_lua_table(&cave)?,
    )?;
    fs::write(
        source.path().join(world),
        "return {override_enabled=true,worldgen_preset='DST_CAVE',overrides={world_size='small'}}",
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
    assert!(dest.join("mods").read_dir()?.next().is_none());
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
            assert_eq!(
                index["world"]["options"]["background_node_range"],
                json!([0, 1, 2])
            );
        }
    }
    Ok(())
}

#[test]
fn reads_the_templates_shard_and_respects_native_file_precedence() -> Result<()> {
    let mut config = build_template("pure_survival", 5, "", Some("test-key"), None)?.into_value();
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
    let room = || read_vanilla_room(root);
    let accepted = room()?;
    let accepted = accepted.single_surface()?;
    assert_eq!(accepted.name, "Island");
    assert_eq!(
        options_digest(&accepted.level),
        "32b25453c2ce3d3b57b26955a65d24fbd474d285f6cb1a1de9f80aa09a502a36"
    );
    fs::write(
        &world,
        "return {override_enabled=false,worldgen_preset='DST_CAVE',settings_preset='SURVIVAL_TOGETHER'}",
    )?;
    assert!(format!("{:#}", room().unwrap_err()).contains("DST_CAVE"));
    let mut original = small_surface_level();
    original["name"] = "A room title".into();
    original["desc"] = "A room description".into();
    fs::write(&level, render_lua_table(&original)?)?;
    assert_eq!(room()?.single_surface()?.level, original);

    let mut custom = original.clone();
    let values = custom["overrides"].as_object_mut().unwrap();
    for key in ["roads", "start_location", "season_start"] {
        values.remove(key);
    }
    fs::write(&level, render_lua_table(&custom)?)?;
    assert_eq!(room()?.single_surface()?.level, custom);
    fs::write(
        &world,
        "return {override_enabled=true,overrides={season_start='winter|summer'}}",
    )?;
    custom["overrides"]["season_start"] = "winter|summer".into();
    assert_eq!(room()?.single_surface()?.level, custom);

    fs::remove_file(&level)?;
    fs::write(
        &world,
        "return {override_enabled=true,overrides={world_size='small'}}",
    )?;
    let with_roads = room()?;
    let overrides = &with_roads.single_surface()?.level["overrides"];
    assert_eq!(overrides["roads"], "default");
    assert_eq!(overrides["season_start"], "default");
    fs::write(
        &world,
        "return {override_enabled=true,overrides={world_size='small',roads='never'}}",
    )?;
    let defaults = room()?;
    let default_level = &defaults.single_surface()?.level;
    assert_eq!(default_level["overrides"], original["overrides"]);
    assert!(default_level.get("settings_id").is_none());
    assert_eq!(
        options_digest(default_level),
        "b33d4ecbc24cc07db63281751cd8655dace01e09ee72499dfdddbd8840694c71"
    );
    fs::write(
        &world,
        "return {override_enabled=true,preset='SURVIVAL_TOGETHER'}",
    )?;
    assert_eq!(
        room()?.single_surface()?.level["overrides"]["world_size"],
        "default"
    );
    let mods = root.join("Island/modoverrides.lua");
    fs::write(&mods, "return {['workshop-42']={enabled=true}}")?;
    assert!(format!("{:#}", room().unwrap_err()).contains("workshop-42"));
    fs::write(&mods, "return {['workshop-42']={enabled=false}}")?;
    fs::write(
        root.join("mods/modsettings.lua"),
        "ForceEnableMod('localmap')",
    )?;
    assert!(format!("{:#}", room().unwrap_err()).contains("localmap"));
    Ok(())
}

#[test]
fn partial_cave_presets_merge_range_entries_by_lua_index() -> Result<()> {
    let resolve_range = |range: &str, preset: &str| {
        let mut level = small_cave_level();
        level["background_node_range"] = lua::parse_literal(range)?;
        let source = format!("return {{override_enabled=true,{preset}='DST_CAVE'}}");
        resolve(Some(level), active_override(&source)?)
    };
    for (range, index) in [("{'0','1'}", 1), ("{0,false}", 2)] {
        let error = resolve_range(range, "worldgen_preset").unwrap_err();
        let message = format!("{error:#}");
        assert!(
            message.contains("background_node_range")
                && message.contains(&format!("merging [{index}]"))
                && message.contains("incompatible"),
            "{message}"
        );
    }
    for (range, preset) in [
        ("{'0','1'}", "preset"),
        ("{}", "worldgen_preset"),
        ("{2.0}", "worldgen_preset"),
    ] {
        let (level, _) = resolve_range(range, preset)?;
        assert_eq!(level["background_node_range"], json!([0, 1]));
    }
    let (level, _) = resolve_range("{3,4,2}", "worldgen_preset")?;
    assert_eq!(level["background_node_range"], json!([0, 1, 2]));
    Ok(())
}

#[tokio::test]
async fn cave_range_survives_a_native_room_edit() -> Result<()> {
    use crate::{
        archive::{ImportSource, import_cluster},
        files::{PermissionFiles, RoomLock},
        rooms::Room,
    };

    let temp = paired_room()?;
    let cave = temp.path().join("world-2");
    fs::remove_file(cave.join("worldgenoverride.lua"))?;
    let mut level = small_cave_level();
    level["numrandom_set_pieces"] = json!(0.0);
    level["background_node_range"] = lua::parse_literal("{0.0,1e0,2.0}")?;
    fs::write(
        cave.join("leveldataoverride.lua"),
        render_lua_table(&level)?,
    )?;
    assert_eq!(read_vanilla_room(temp.path())?.shards[1].level, level);
    let imported = import_cluster(ImportSource::Path(temp.path().to_owned())).await?;
    let path = "/cluster/shards/world-2/level/name";
    let room =
        Room::new(5, imported.configuration().clone())?.edit(path, "Hollows".into(), false)?;

    let mut lock = RoomLock::try_acquire(temp.path())?;
    room.cluster
        .save(&mut lock.while_stopped(), PermissionFiles::Preserve)?;
    let edited = &read_vanilla_room(temp.path())?.shards[1].level;
    assert_eq!(edited["name"], "Hollows");
    assert_eq!(edited["background_node_range"], json!([0, 1, 2]));
    assert_eq!(edited["numrandom_set_pieces"], 0);
    Ok(())
}

#[test]
fn cave_level_accepts_equivalent_lua_numbers_only() -> Result<()> {
    let mut level = small_cave_level();
    level["numrandom_set_pieces"] = lua::parse_literal("0.0")?;
    level["background_node_range"] = lua::parse_literal("{0.0,1e0}")?;
    assert_eq!(resolve(Some(level.clone()), None)?.0, level);
    for (key, value) in [
        ("numrandom_set_pieces", "'0'"),
        ("numrandom_set_pieces", "0.5"),
        ("background_node_range", "{0}"),
        ("background_node_range", "{0,'1'}"),
        ("background_node_range", "{0,1.5}"),
        ("background_node_range", "{0,2,3}"),
        ("background_node_range", "{1,1,2}"),
        ("background_node_range", "{0,1,false}"),
        ("background_node_range", "{0,1,2.5}"),
        ("background_node_range", "{0,1,9007199254740992.0}"),
        ("required_prefabs", "{'multiplayer_portal','extra'}"),
    ] {
        let mut invalid = level.clone();
        invalid[key] = lua::parse_literal(value)?;
        let error = resolve(Some(invalid), None).unwrap_err();
        assert!(format!("{error:#}").contains(key), "{error:#}");
    }
    let mut forest = small_surface_level();
    forest["background_node_range"] = json!([0, 1, 2]);
    assert!(resolve(Some(forest), None).is_err());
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
        ("overrides={islands='default'}", "islands"),
        ("overrides={alternatehunt='never'}", "alternatehunt"),
        ("overrides={acidrain_enabled='always'}", "acidrain_enabled"),
        ("overrides={unknown='default'}", "unknown"),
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
