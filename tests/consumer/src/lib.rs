//! Compile the public SDK as the sole dependency of a downstream application.
use std::{collections::BTreeMap, time::Duration};

use dst_server::{
    AgentClient, ClusterConfig, Error, KleiClient, LocalHost, Manager, RemoteHost, Result, RoomId,
    RoomSpec, SteamClient,
    client::{Snapshot, SnapshotList},
    config::{ClusterSettings, ConfigFiles, ShardConfig},
    klei::VersionOptions,
    management::{GetStatus, HostStatus, LifecycleResult, RoomOutcome, StartOptions},
    maps::{
        self, CellDifference, FieldDifference, GenerateOptions, GeneratedShard, Generation,
        ImageFormat, Layer, MapDifference, MapEntity, MapFields, MapLayer, MapView, RenderOptions,
        Road, TerrainRegion,
    },
    rooms::{Catalog, TemplateOptions},
    saves::Save,
    steam::{PublishedFile, PublishedFileId, QueryOptions},
};

pub use dst_server::{
    archive::ExportOptions,
    config::{
        CaveOverrides, DailyWindow, DeploymentOptions, ForestOverrides, LevelDataOverride,
        ModOverride, ModOverrides, ModSettings, Policy, RoomPreset, ShardSettings,
        WorkshopDownloads, WorldgenOverride,
    },
    events::GameEvent,
    history::HistoryPage,
    logs::JournalQuery,
    maps::seeds::{LayoutSelection, TaskSelection},
    rooms::RoomInfo,
    runtime::RoomRuntime,
    tools::scripts::ScriptBundle,
};

pub fn template(catalog: &Catalog, name: &str) -> Result<ClusterConfig> {
    let _: Result<String> = catalog.room_name(7);
    let preset: RoomPreset = catalog.preset("FOREST_CAVES")?;
    let _: Result<ClusterConfig> = preset.build();
    let _: Result<ClusterConfig> = catalog.build_template(name);
    catalog.build_template_with(
        name,
        TemplateOptions {
            number: 7,
            ..Default::default()
        },
    )
}

pub fn inspect(
    view: &MapView,
    other: &MapView,
    region: &TerrainRegion,
) -> std::result::Result<MapView, Error> {
    let _: &Layer<BTreeMap<u32, Road>> = &view.roads;
    let _: &BTreeMap<String, Layer<Vec<MapEntity>>> = &view.entities;
    let _: Result<Vec<u8>> = view.render(ImageFormat::Png);
    let _: Result<Vec<u8>> = view.render_with(
        ImageFormat::Png,
        &RenderOptions {
            scale: Some(1),
            layers: Some([MapLayer::Default, MapLayer::Bosses].into()),
            exclude: [MapLayer::Roads, MapLayer::Wormholes].into(),
            prefabs: ["rock2".into()].into(),
            ..Default::default()
        },
    );
    let difference: Result<MapDifference> = view.compare(other);
    let _: BTreeMap<String, FieldDifference> = difference?.fields;
    let _: Result<MapDifference> = view.compare_with(other, &MapFields::default());
    let _: Result<CellDifference> = view.compare_terrain_region(other, region);
    let encoded: Result<Vec<u8>> = view.encode();
    let bytes = encoded?;
    let _: Result<MapView> = maps::decode(&bytes);
    maps::decode_with(
        &bytes,
        &MapFields {
            layers: Some([MapLayer::Wormholes].into()),
            ..Default::default()
        },
    )
}

pub async fn generate(save: &Save) -> Result<Generation> {
    let mut config: ClusterConfig = save.config()?;
    let settings: &mut ClusterSettings = &mut config.settings;
    settings.max_players = Some(12);
    let files: ConfigFiles = config.to_files()?;
    let config = ClusterConfig::from_files(&files)?;
    let _: &ShardConfig = &config.shards["Master"];
    let _: Result<MapView> = save.read_map("Master").await;
    let _: Result<Generation> = maps::generate().await;
    let _: Result<GeneratedShard> = maps::generate_surface(0).await;
    let options = GenerateOptions::from_source(&config);
    maps::generate_with(options).await
}

pub async fn manage(
    local: LocalHost,
    remote: RemoteHost,
    spec: RoomSpec,
) -> Result<Vec<RoomOutcome<HostStatus>>> {
    let _: Result<RoomSpec> = local.create(7, spec).await;
    let _: Result<HostStatus> = local.start(7).await;
    let options = StartOptions {
        timeout: Some(Duration::from_secs(300)),
        ..Default::default()
    };
    let _: Result<LifecycleResult> = remote.start_with(7, options).await;
    let manager = Manager::new([local.into(), remote.into()])?;
    let id = RoomId::new("local", 7)?;
    let _: Result<HostStatus> = manager.get_status(&id).await;
    manager.batch(&[id], GetStatus).await
}

pub async fn query(game: &AgentClient, klei: &KleiClient, steam: &SteamClient) {
    let _: Result<SnapshotList> = game.list_snapshots().await;
    let _: Result<SnapshotList> = game.list_snapshots_with(10, None).await;
    let _: Result<u64> = klei.get_latest_build().await;
    let _: Result<u64> = klei.get_latest_build_with(VersionOptions::default()).await;
    let ids = [PublishedFileId(123)];
    let _: Result<Vec<PublishedFile>> = steam.get_published_file_details(&ids).await;
    let _: Result<Vec<PublishedFile>> = steam
        .get_published_file_details_with(&ids, QueryOptions::default())
        .await;
}

pub fn nested_types(
    snapshots: SnapshotList,
    position: dst_server::events::types::Position,
    snapshot: &maps::SnapshotRef,
    path: &std::path::Path,
    left: &[u8],
    right: &[u8],
) {
    let _: Option<Snapshot> = snapshots
        .snapshots
        .into_iter()
        .next()
        .map(|record| record.snapshot);
    let _: dst_server::events::FiniteNumber = position.x;
    let _: Result<_> = snapshot.world_file();
    let _: Result<_> = maps::read_image_origin(path);
    let _: Result<_> = maps::compare_generated(left, right);
    let _: Result<_> = dst_server::rooms::Room::new(7, ClusterConfig::default());
    let _: Result<_> = dst_server::rooms::RoomStore::new(path).load(7);
    let _: Result<()> = DeploymentOptions::default().validate();
    let _: Result<()> = JournalQuery::default().validate();
}
