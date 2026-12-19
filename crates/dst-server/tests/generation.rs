use std::{fs, io::Write};

use anyhow::Result;
use dst_server::{
    ClusterConfig, ErrorCode,
    maps::{
        self, Engine, GameEngine, GameStage, GenerateOptions, Generator, Layer, MapFields, MapStage,
    },
    saves::Save,
};
use serde_json::json;

#[tokio::test]
async fn configured_sources_share_one_projection_and_keep_zero_seeds() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let config = ClusterConfig::from_value(json!({
        "shards": {"Island": {
            "settings": {},
            "world": {
                "settings_preset": null,
                "overrides": {"kind": "forest", "values": {"season_start": "winter"}}
            }
        }}
    }))?;
    let json = temp.path().join("cluster");
    let directory = temp.path().join("Cluster_1");
    let archive = temp.path().join("Cluster_1.zip");
    fs::write(&json, config.render()?)?;
    config.save(&directory)?;
    let files = config.to_files()?;
    let mut zip = zip::ZipWriter::new(fs::File::create(&archive)?);
    for (path, contents) in &files {
        zip.start_file(
            format!("Cluster_1/{}", path.display()),
            zip::write::SimpleFileOptions::default(),
        )?;
        zip.write_all(contents)?;
    }
    zip.finish()?;
    let save = Save::open(&directory).await?;
    let fields = MapFields {
        topology: true,
        ..Default::default()
    };
    let defaults = GenerateOptions {
        fields: Some(fields.clone()),
        ..GenerateOptions::surface(Some(0))
    };
    let generator = Generator::new(defaults);
    let playable = temp.path().join("playable");
    let mut first = GenerateOptions::from_source(&config);
    first.maps = Some(temp.path().join("maps"));
    first.playable = Some(playable.clone());
    let expected = generator.generate_with(first).await?;
    let shard = &expected.shards["Island"];
    assert_eq!(shard.requested_seed, Some(0));
    assert_eq!(shard.map.origin.seed, Some(json!(0)));
    assert_eq!(shard.map.origin.stage, MapStage::AtGeneration);
    assert!(shard.attempts.unwrap().finished_attempts >= 1);
    assert!(shard.map.width >= 425);
    let Layer::Present(topology) = &shard.map.topology else {
        panic!("missing requested topology")
    };
    assert_eq!(topology["overrides"].as_object().unwrap().len(), 201);
    assert_eq!(topology["overrides"]["season_start"], "winter");
    let selected = shard.playable_snapshot.as_ref().unwrap();
    let saved = Save::open(&playable)
        .await?
        .read_snapshot_with(selected, fields)
        .await?;
    assert_eq!(saved.topology, shard.map.topology);
    assert_eq!(
        maps::read(temp.path().join("maps/Island.cbor"))
            .await?
            .tiles,
        shard.map.tiles
    );
    let mut batch = generator.generate_many([
        GenerateOptions::from_source(&json),
        GenerateOptions::from_source(&directory),
        GenerateOptions::from_source(&directory),
        GenerateOptions::from_source(&save),
        GenerateOptions::from_source(Save::from_files(files)?),
        GenerateOptions::from_source(&archive),
    ]);
    for index in 0..6 {
        let (actual, item) = batch.next().await.unwrap();
        assert_eq!(actual, index);
        if index == 1 {
            fs::rename(&directory, temp.path().join("moved"))?;
        }
        let item = item?;
        let generated = &item.shards["Island"];
        assert_eq!(generated.requested_seed, Some(0));
        assert!(generated.map.origin.session.is_none());
        assert!(generated.map.origin.snapshot_id.is_none());
        assert_eq!(generated.map.tiles, shard.map.tiles);
        assert_eq!(generated.map.topology, shard.map.topology);
        assert!(generated.playable_snapshot.is_none());
    }
    assert!(batch.next().await.is_none());
    batch.close().await?;
    Ok(())
}

#[tokio::test]
async fn single_map_validates_the_whole_source_before_selecting_or_expanding() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let path = temp.path().join("cluster.json");
    let error = maps::generate_shard(GenerateOptions::default())
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Invalid);
    for (field, value, reason) in [
        (
            "/shards/Master/world/overrides/kind",
            json!("cave"),
            "different world types",
        ),
        (
            "/shards/Caves/settings/server_port",
            json!(10999),
            "UDP port",
        ),
    ] {
        let mut config = ClusterConfig::default().to_value();
        *config.pointer_mut(field).unwrap() = value;
        fs::write(&path, config.to_string())?;
        for source in [ClusterConfig::from_value(config)?.into(), (&path).into()] {
            let error = maps::generate_shard(GenerateOptions {
                source: Some(source),
                ..GenerateOptions::surface(Some(0))
            })
            .await
            .unwrap_err();
            assert_eq!(error.code, ErrorCode::Invalid);
            assert!(error.message.contains(reason), "{error}");
        }
    }
    Ok(())
}

#[tokio::test]
async fn rejected_inputs_are_indexed_and_do_not_start_a_game_or_publish() -> Result<()> {
    let temp = tempfile::tempdir()?;
    let game = GameEngine::new(temp.path().join("missing-install"));
    assert_eq!(game.stage, GameStage::AtGeneration);
    let bad = GenerateOptions {
        seeds: Some([("unknown".into(), 42)].into()),
        maps: Some(temp.path().join("maps")),
        ..Default::default()
    };
    let mut batch = maps::generate_many([
        bad.clone(),
        GenerateOptions {
            engine: Some(Engine::Game(game)),
            ..bad
        },
    ]);
    for i in 0..2 {
        let (index, result) = batch.next().await.unwrap();
        assert_eq!(index, i);
        let error = result.unwrap_err();
        assert_eq!(error.code, ErrorCode::Invalid);
        assert!(error.message.contains("unknown seed shard"), "{error}");
    }
    batch.close().await?;
    assert!(!temp.path().join("maps").exists());
    Ok(())
}

#[tokio::test]
async fn generates_only_the_requested_cave_from_a_pair() -> Result<()> {
    let source = Save::from_files(
        [
            (
                "Above/save/shardindex".into(),
                b"return {server={},world={options={location='forest'}}}".to_vec(),
            ),
            (
                "Lower/save/shardindex".into(),
                b"return {server={},world={options={location='cave'}}}".to_vec(),
            ),
        ]
        .into(),
    )?;
    let fields = MapFields {
        topology: true,
        ..Default::default()
    };
    let options = GenerateOptions {
        fields: Some(fields),
        session: Some("0123456789ABCDEF".into()),
        source: Some(source.into()),
        ..GenerateOptions::cave(Some(4_827_569))
    };
    let cave = maps::generate_shard(options).await?;
    assert_eq!(cave.map.origin.shard.as_deref(), Some("Lower"));
    assert_eq!(cave.map.origin.session.as_deref(), Some("0123456789ABCDEF"));
    assert_eq!(cave.map.origin.seed, Some(json!(4_827_569)));
    let Layer::Present(topology) = &cave.map.topology else {
        panic!("missing requested topology")
    };
    assert_eq!(topology["overrides"]["task_set"], "cave_default");
    Ok(())
}

#[tokio::test]
async fn instance_defaults_distinguish_absent_empty_and_single_seeds() {
    let generator = Generator::new(GenerateOptions {
        seeds: Some([("Master".into(), 7)].into()),
        ..Default::default()
    });
    let inherited = generator.options(GenerateOptions::default());
    assert_eq!(inherited.seeds.unwrap()["Master"], 7);
    let clear = generator.options(GenerateOptions {
        seeds: Some(Default::default()),
        ..Default::default()
    });
    assert!(clear.seeds.unwrap().is_empty());
    let surface = generator.options(GenerateOptions::surface(Some(0)));
    assert_eq!(surface.seed, Some(0));
    assert_eq!(surface.seeds, None);

    let invalid = Generator::new(GenerateOptions {
        seed: Some(0),
        ..Default::default()
    });
    let error = invalid.generate().await.unwrap_err();
    assert_eq!(error.code, ErrorCode::Invalid);
    assert_eq!(
        invalid.generate_with(Default::default()).await.unwrap_err(),
        error
    );
}

#[tokio::test]
async fn five_failed_attempts_include_the_shard_and_counts() -> Result<()> {
    let mut config = ClusterConfig::default().to_value();
    config["shards"]["Master"]["world"]["overrides"]["values"]["world_size"] = "small".into();
    let error = maps::generate_shard(GenerateOptions {
        source: Some(ClusterConfig::from_value(config)?.into()),
        ..GenerateOptions::surface(Some(4_319_701))
    })
    .await
    .unwrap_err();
    assert_eq!(
        error.details()["attempts_by_shard"]["Master"],
        json!({
            "generate_new_calls": 1,
            "finished_attempts": 5,
            "retries": 4,
            "exhausted_calls": 1,
            "outer_restarts": 0,
        }),
        "{error}"
    );
    Ok(())
}
