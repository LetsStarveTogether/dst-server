//! Compile the public SDK as the sole dependency of a downstream application.
use std::{collections::BTreeMap, time::Duration};

use dst_server::{
    AgentClient, ClusterConfig, Error, KleiClient, LocalHost, Manager, RemoteHost, Result, RoomId,
    RoomSpec, SteamClient,
    activity::{ActivityPage, PlayerReport},
    assets::{
        AnimSet, AssetCatalog, AssetEntry, AssetOrigin, AssetStore, Atlas, AtlasPackOptions,
        AudioCodec, AudioEncoding, AudioExtractReport, AudioFormat, BitmapFormat, BuildArchive,
        Canvas, CatalogEntry, CatalogKind, ExtractOptions, ExtractScriptsOptions, Frame, FsbBank,
        FsbInfo, Ingredient, IngredientAmount, KtexDecodeOptions, KtexEncodeOptions, KtexHeader,
        ListFilter, LoadingScreen, LootDrop, LootPool, LootTable, PoCatalog, Recipe, RenderFormat,
        RenderOptions as AssetRenderOptions, RenderVariant, ScrapbookEntry, Skin, SubsoundInfo,
        TechTree,
    },
    client::{Snapshot, SnapshotList},
    config::{ClusterSettings, ConfigFiles, ShardConfig},
    klei::VersionOptions,
    management::{GetStatus, HostStatus, LifecycleResult, ModCheck, RoomOutcome, StartOptions},
    maps::{
        self, CellDifference, FieldDifference, GenerateOptions, GeneratedShard, Generation,
        ImageFormat, Layer, MapDifference, MapEntity, MapFields, MapLayer, MapView, RenderOptions,
        Road, TerrainRegion,
    },
    rooms::{Catalog, TemplateOptions},
    saves::{
        self, DecodedKlei, EntityFilter, EntityQueryResult, KleiEncoding, PlayerData,
        PlayerSummary, Save, SaveInspection, SnapshotRef, WorldSummary,
    },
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
    let _: Result<Vec<u8>> = view.render(ImageFormat::WebP);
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
    let land: maps::Region = view.land()?;
    let moon = view.points(&view.sites("moonbase")?)?;
    let walk = moon.walking(&land, &view.passages("wormhole")?)?;
    let _: Option<maps::LocationScore> = land.best(&[(&walk, 1.)])?;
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
    let _: Result<ModCheck> = manager.get_mod_check(&id).await;
    let _: Result<ActivityPage> = manager.read_activity(&id).await;
    let _: Result<PlayerReport> = manager.get_player_stats("KU_example").await;
    manager.batch(&[id], GetStatus::default()).await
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

pub async fn runtime_types(
    driver: &dst_server::runtime::driver::Driver,
    target: dst_server::runtime::SavedShard,
) {
    let _: std::result::Result<dst_server::runtime::ExitReport, _> = driver.wait().await;
    let _ = dst_server::runtime::driver::RecoveryRequest::Apply {
        target,
        original: None,
    };
}

pub fn nested_types(
    snapshots: SnapshotList,
    position: dst_server::events::types::Position,
    snapshot: &SnapshotRef,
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

pub fn assets_api(path: &std::path::Path, raw: &[u8]) -> Result<()> {
    let store = AssetStore::open(path)?;
    let _ = store.info();
    let entries: Vec<AssetEntry> = store.list(&ListFilter::default());
    let _: Option<&AssetOrigin> = entries.first().map(|e| &e.origin);
    let _: &AssetCatalog = store.catalog()?;
    let _: Vec<CatalogEntry> = store.search("wendy", Some(CatalogKind::Character), 5)?;
    let _: Vec<u8> = store.render("wendy")?;
    let recipes: &BTreeMap<String, Recipe> = store.read_recipes()?;
    let _: Option<&Ingredient> = recipes["spear"].ingredients.first();
    let _: Option<&IngredientAmount> = recipes["spear"].ingredients.first().map(|i| &i.amount);
    let tree: &TechTree = store.read_tech_tree()?;
    let _: Vec<&str> = tree.stations_for(&recipes["spear"].tech)?;
    let loot: &BTreeMap<String, LootTable> = store.read_loot_tables()?;
    let _: Option<&LootPool> = loot.values().next().and_then(|t| t.pools.first());
    let _: Option<&LootDrop> = loot
        .values()
        .next()
        .and_then(|t| t.pools.first())
        .and_then(|p| p.drops.first());
    let skins: &BTreeMap<String, Skin> = store.read_skins()?;
    let _: Option<&str> = skins.get("wendy_rose").map(|s| s.build.as_str());
    let _: &BTreeMap<String, ScrapbookEntry> = store.read_scrapbook()?;
    let _: &[String] = store.read_characters()?;
    let _: &BTreeMap<String, LoadingScreen> = store.read_loading_screens()?;
    let _: Vec<u8> = store.render_with(
        "wendy_rose",
        &AssetRenderOptions {
            variant: RenderVariant::Anim,
            format: RenderFormat::WebP,
            frame: Frame::All,
            canvas: Canvas::Auto,
            state: Some("ghost_skin".into()),
            ..Default::default()
        },
    )?;
    let _ = RenderFormat::Gif;
    let _: PoCatalog = store.read_po("chinese_s")?;
    let _: KtexHeader = dst_server::assets::inspect_ktex(raw)?;
    let decoded: dst_server::assets::RgbaImage =
        dst_server::assets::decode_atlas_texture(raw, &KtexDecodeOptions::default())?;
    let _: Vec<u8> = dst_server::assets::encode_bitmap(&decoded, BitmapFormat::Png)?;
    let _: Vec<u8> =
        dst_server::assets::ktex_to_bitmap(raw, &KtexDecodeOptions::default(), BitmapFormat::WebP)?;
    let _: Vec<u8> = dst_server::assets::bitmap_to_ktex(raw, &KtexEncodeOptions::default())?;
    let atlas: Atlas = dst_server::assets::parse_atlas("")?;
    let _: String = dst_server::assets::render_atlas_xml(&atlas)?;
    let _: Vec<u8> =
        dst_server::assets::slice_atlas_element(&atlas, &decoded, "a.tex", BitmapFormat::Png)?;
    let _ = dst_server::assets::slice_atlas_all(&atlas, &decoded, BitmapFormat::WebP)?;
    let _ = dst_server::assets::pack_atlas(&[], "a.tex", &AtlasPackOptions::default())?;
    let _ = dst_server::assets::inspect_anim(raw, None)?;
    let _ = dst_server::assets::render_anim(
        BuildArchive::with_textures(raw, raw),
        None,
        &Default::default(),
    )?;
    let _: AnimSet = AnimSet::load(BuildArchive::zip(raw), None)?;
    let _ = store.extract(path, &ExtractOptions::default())?;
    let _ = dst_server::assets::extract_scripts(path, path, &ExtractScriptsOptions::default())?;
    let fsb_info: FsbInfo = dst_server::assets::inspect_fsb(raw)?;
    let _: AudioCodec = fsb_info.codec;
    let _: Option<&SubsoundInfo> = fsb_info.subsounds.first();
    let _: FsbInfo = store.inspect_audio("wendy")?;
    let stored = store.open_fsb("wendy")?;
    let _: Vec<u8> = stored.transcode(0usize, AudioEncoding::OPUS)?;
    let _: AudioExtractReport = stored.extract_to(path, AudioEncoding::WAV, false)?;
    let bank = FsbBank::parse(raw)?;
    let _: Vec<u8> = bank.transcode("clip", AudioEncoding::WAV)?;
    let opus = AudioEncoding::new(AudioFormat::Opus, Some(64_000))?;
    let _: AudioExtractReport = bank.extract_to(path, opus, false)?;
    let _: FsbBank<'static> = FsbBank::open(path)?;
    Ok(())
}

pub async fn saves_api(save: &Save, path: &std::path::Path, raw: &[u8]) -> Result<()> {
    let decoded: DecodedKlei = saves::decode_klei(raw)?;
    let _: Vec<u8> = saves::encode_klei(&decoded.payload, KleiEncoding::Klei1D)?;
    let _: WorldSummary = saves::parse_world(raw)?;
    let _: EntityQueryResult = saves::parse_world_entities(raw, &EntityFilter::default())?;
    let _: PlayerData = saves::parse_player(raw, false)?;
    let _: SaveInspection = save.inspect().await?;
    let _: SaveInspection = saves::inspect(path).await?;
    let _: WorldSummary = save.inspect_world("Master").await?;
    let _: Vec<PlayerSummary> = save.list_players().await?;
    let _: Vec<PlayerSummary> = save.list_players_with(Some("Master".into()), true).await?;
    let _: EntityQueryResult = save
        .query_entities("Master", &EntityFilter::default())
        .await?;
    Ok(())
}
