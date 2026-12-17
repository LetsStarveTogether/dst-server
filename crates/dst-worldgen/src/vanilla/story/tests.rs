use std::collections::BTreeMap;
use std::fmt::Write;

use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::*;
use crate::vanilla::{
    StartingVariety,
    tests::{SMALL_CAVE, SMALL_SURFACE, hex, tile_digest},
};

#[path = "ground_tests.rs"]
mod layouts;

#[test]
fn terrain_previews_without_tiledata_preserve_other_layers() -> Result<()> {
    use crate::{GridLayer, Layer, MapFields};

    let all = MapFields {
        layers: None,
        grids: GridLayer::ALL.into(),
        roads: true,
        topology: true,
        adjacency: true,
        prefabs: ["wormhole".into()].into(),
    };
    let mut selected = all.clone();
    selected.grids.remove(&GridLayer::TileData);
    for (preview, (seed, draws_roads)) in [surface_map, cave_map]
        .into_iter()
        .zip([(12_346, true), (318_735, false)])
    {
        for stage in [
            TerrainStage::Converted,
            TerrainStage::Separated,
            TerrainStage::Connected,
            TerrainStage::Ground,
        ] {
            let mut expected = preview(seed, stage, &all)?;
            assert!(expected.width >= 425);
            let data = expected
                .grids
                .insert(GridLayer::TileData, Layer::NotRequested);
            let Some(Layer::Present(values)) = data else {
                panic!("missing tile data")
            };
            assert!(values.iter().any(|&v| v != 0));
            if stage == TerrainStage::Ground {
                assert_eq!(values.iter().any(|v| v & 0x2000 != 0), draws_roads);
            }
            assert_eq!(
                preview(seed, stage, &selected)?,
                expected,
                "{seed} {stage:?}"
            );
        }
    }
    Ok(())
}

#[test]
fn cancelling_previews_during_spring_layout_preserves_the_error() {
    fn cancel() -> impl Fn() -> Result<()> {
        let calls = std::cell::Cell::new(0);
        move || {
            calls.set(calls.get() + 1);
            // Phase boundaries alone cannot reach ten checks on a single attempt.
            if calls.get() == 10 {
                return Err(std::io::Error::from(std::io::ErrorKind::Interrupted).into());
            }
            Ok(())
        }
    }

    let fields = crate::MapFields::default();
    for error in [
        surface_map_checked(12_346, TerrainStage::Connected, &fields, cancel()).unwrap_err(),
        surface_map_checked(81_731, TerrainStage::Ocean, &fields, cancel()).unwrap_err(),
        cave_map_checked(10_541, TerrainStage::Populated, &fields, cancel()).unwrap_err(),
        surface_roads_checked(580_927, cancel()).unwrap_err(),
    ] {
        assert_eq!(
            error.downcast::<std::io::Error>().unwrap().kind(),
            std::io::ErrorKind::Interrupted
        );
    }
}

#[test]
fn lunar_bucket_sort_rejects_a_hole_in_the_first_swap() {
    let err = surface_story(3_898_711_524).unwrap_err();
    assert!(err.to_string().contains("cannot sort mainland buckets"));
}

#[test]
fn upper_endpoint_skips_the_bat_layout_but_keeps_the_blue_forest_entrance() -> Result<()> {
    // The first draw hits 1.0 for the tag, and the second for the entrance lookup.
    let mut bat = None;
    let mut rng = WorldRng::for_world(2_626_277_707);
    rooms::generate("BigBatCave", &mut rng, &mut bat, 1)?;
    assert!(bat.is_none());

    let mut rng = WorldRng::for_world(3_416_065_510);
    let graph = rooms::generate("BlueForest", &mut rng, &mut None, 1)?;
    assert_eq!(
        graph.nodes[graph.explicit_entrance().unwrap()].template,
        "PitRoom"
    );
    Ok(())
}

#[derive(Deserialize)]
struct Reference {
    story: BTreeMap<u32, Sample>,
    terrain: BTreeMap<u32, LandSample>,
    terrain_held_out: HeldOut,
}

#[derive(Deserialize)]
struct Ground {
    ground_layouts: BTreeMap<u32, layouts::Reference>,
}

#[derive(Deserialize)]
struct LandSample {
    side: u32,
    tile_sites_sha256: String,
    cell_polygons_sha256: String,
    flags_sha256: String,
    force_next_unit: Option<f64>,
    #[serde(flatten)]
    tiles: TileHashes,
}

#[derive(Deserialize)]
struct HeldOut {
    seed: u32,
    side: u32,
    #[serde(flatten)]
    tiles: TileHashes,
}

#[derive(Deserialize)]
struct TileHashes {
    convert_tiles_sha256: String,
    separate_tiles_sha256: String,
    force_tiles_sha256: String,
    topology_nodes_sha256: Option<String>,
    saved_topology_sha256: Option<String>,
    topology_polygons_sha256: Option<String>,
    initial_nodeidtilemap_sha256: Option<String>,
    convert_tiledata_sha256: Option<String>,
    separate_tiledata_sha256: Option<String>,
    force_tiledata_sha256: Option<String>,
}

#[derive(Deserialize)]
struct Sample {
    mainland_sha256: String,
    lunar_sha256: String,
    initial_vertex_ids_sha256: String,
    mainland_sites_sha256: Option<String>,
    surface_sites_sha256: Option<String>,
    mainland_next_unit: f64,
    lunar_next_unit: Option<f64>,
}

fn graph_digest(region: &RegionStory) -> String {
    let mut rows = String::new();
    for graph in &region.graphs {
        writeln!(rows, "T\t{}", graph.task).unwrap();
        for node in &graph.nodes {
            writeln!(
                rows,
                "N\t{}\t{}\t{}\t{}\t{}",
                node.id,
                node.name,
                u8::from(node.entrance),
                node.entrance_weight,
                node.exit_weight
            )
            .unwrap();
        }
        for &[a, b] in &graph.edges {
            writeln!(rows, "E\t{}\t{}", graph.nodes[a].id, graph.nodes[b].id).unwrap();
        }
    }
    for [a, b] in &region.links.edges {
        writeln!(rows, "X\t{a}\t{b}").unwrap();
    }
    for placed in &region.decorations.placements {
        let graph = region
            .graphs
            .iter()
            .find(|g| g.task == placed.task)
            .unwrap();
        writeln!(
            rows,
            "L\t{}\t{}\t{}",
            placed.task, graph.nodes[placed.node].id, placed.name
        )
        .unwrap();
    }
    hex(&Sha256::digest(rows))
}

fn site_digest(sites: &[SitePosition<'_>]) -> String {
    let mut sorted: Vec<_> = sites.iter().collect();
    sorted.sort_unstable_by_key(|site| site.id);
    let mut rows = String::new();
    for site in sorted {
        let x = (site.x as f32).to_bits();
        let y = (site.y as f32).to_bits();
        writeln!(rows, "{}\t{x:08x}\t{y:08x}", site.id).unwrap();
    }
    hex(&Sha256::digest(rows))
}

fn verify_saved_nodes(
    connected: &ConnectedRegions<'_>,
    terrain: &terrain::Terrain<'_>,
    sample: &TileHashes,
) {
    let Some(expected) = &sample.topology_nodes_sha256 else {
        return;
    };
    let mut rows = String::new();
    let topology = terrain.topology();
    if let Some(expected) = &sample.saved_topology_sha256 {
        let saved = connected.saved_topology(&topology).unwrap();
        assert_eq!(
            &hex(&Sha256::digest(serde_json::to_vec(&saved).unwrap())),
            expected,
            "complete native SaveEncode for {}",
            connected.story.seed,
        );
    }
    if let Some(expected) = &sample.topology_polygons_sha256 {
        let mut polygons = String::new();
        for node in &topology.nodes {
            write!(polygons, "{}\t", node.id).unwrap();
            for [x, y] in &node.polygon {
                write!(polygons, "{x},{y};").unwrap();
            }
            polygons.push('\n');
        }
        assert_eq!(
            &hex(&Sha256::digest(polygons)),
            expected,
            "saved room polygons"
        );
    }
    if let Some(ids) = &sample.initial_nodeidtilemap_sha256 {
        assert_eq!(
            &tile_digest(&topology.node_id_tiles),
            ids,
            "initial node ids {}",
            connected.story.seed
        );
    }
    for node in topology.nodes {
        let [x, y] = node.position;
        let [cx, cy] = node.centroid;
        writeln!(
            rows,
            "{}\t{}\t{}\t{x}\t{y}\t{cx:.2}\t{cy:.2}",
            node.id, node.kind, node.area
        )
        .unwrap();
        assert!(
            node.meets_minimum_area(),
            "{} failed the site's area check",
            node.id
        );
    }
    assert_eq!(
        &hex(&Sha256::digest(rows)),
        expected,
        "saved nodes {}",
        connected.story.seed
    );
}

fn verify_land(
    story: &SurfaceStory,
    sample: &Sample,
    land: &LandSample,
    rng: &mut WorldRng,
    ground: Option<&layouts::Reference>,
) {
    let seed = story.seed;
    let connected = story.connect_regions().unwrap();
    if let Some(expected) = &sample.mainland_sites_sha256 {
        assert_eq!(
            &site_digest(&connected.mainland_sites),
            expected,
            "mainland sites {seed}"
        );
    }
    let sites = connected.surface_sites();
    if let Some(expected) = &sample.surface_sites_sha256 {
        assert_eq!(&site_digest(&sites), expected, "surface sites {seed}");
    }
    let frame = TileFrame::from_layout(sites, 50).unwrap();
    assert_eq!(frame.side, land.side, "tile frame {seed}");
    assert_eq!(
        site_digest(&frame.sites),
        land.tile_sites_sha256,
        "tile sites {seed}"
    );
    let terrain = terrain::Terrain::new(&connected, &frame).unwrap();
    verify_saved_nodes(&connected, &terrain, &land.tiles);
    let mut cells: Vec<_> = terrain.cells.iter().zip(&terrain.sites).collect();
    cells.sort_unstable_by_key(|(cell, _)| cell.id);
    let mut polygons = String::new();
    let mut flags = String::new();
    for (cell, site) in cells {
        polygons.push_str(cell.id);
        for [x, y] in &cell.polygon {
            write!(polygons, "\t{:08x},{:08x}", x.to_bits(), y.to_bits()).unwrap();
        }
        polygons.push('\n');
        let value = u8::from(site.flags.force_connected) * 2 + u8::from(site.flags.road_poison) * 4;
        writeln!(
            flags,
            "{}\t{value}\t{}",
            cell.id,
            u8::from(site.flags.clear_links)
        )
        .unwrap();
    }
    assert_eq!(
        hex(&Sha256::digest(polygons)),
        land.cell_polygons_sha256,
        "polygons {seed}"
    );
    assert_eq!(
        hex(&Sha256::digest(flags)),
        land.flags_sha256,
        "terrain flags {seed}"
    );
    let map = verify_tiles(seed, &terrain, &land.tiles, rng);
    if let Some(next) = land.force_next_unit {
        assert_eq!(
            rng.clone().unit().to_bits(),
            next.to_bits(),
            "post-connectivity stream {seed}"
        );
    }
    if let Some(expected) = ground {
        layouts::verify(&connected, &terrain, map, rng, expected);
    }
}

fn verify_tiles(
    seed: u32,
    terrain: &terrain::Terrain<'_>,
    land: &TileHashes,
    rng: &mut WorldRng,
) -> SurfaceTerrain {
    let check = |map: &SurfaceTerrain, tiles: &str, tiledata: &Option<String>| {
        assert_eq!(
            tile_digest(&map.tiles),
            tiles,
            "{:?} tiles {seed}",
            map.stage
        );
        if let Some(expected) = tiledata {
            assert_eq!(
                &tile_digest(&map.tiledata),
                expected,
                "{:?} tile data {seed}",
                map.stage
            );
        }
    };
    let mut map = terrain.bake_to(seed, TerrainStage::Converted, rng, None);
    check(
        &map,
        &land.convert_tiles_sha256,
        &land.convert_tiledata_sha256,
    );
    terrain.separate(&mut map);
    check(
        &map,
        &land.separate_tiles_sha256,
        &land.separate_tiledata_sha256,
    );
    terrain.connect(&mut map);
    check(&map, &land.force_tiles_sha256, &land.force_tiledata_sha256);
    map
}

#[test]
fn native_room_graphs_and_rng_continuation() {
    let reference: Reference = crate::vanilla::tests::story_fixture();
    let Ground { ground_layouts } = crate::vanilla::tests::native_fixture();
    for (&seed, sample) in &reference.story {
        let mut rng = WorldRng::for_world(seed);
        let story = story_with_rng(seed, &SMALL_SURFACE, &mut rng).unwrap();
        verify_land(
            &story,
            sample,
            &reference.terrain[&seed],
            &mut rng,
            ground_layouts.get(&seed),
        );
        let mut sites = Sha256::new();
        for site in story.initial_sites() {
            sites.update(site.id);
            sites.update(b"\n");
        }
        assert_eq!(
            hex(&sites.finalize()),
            sample.initial_vertex_ids_sha256,
            "initial sites {seed}"
        );
        assert_eq!(
            graph_digest(&story.mainland),
            sample.mainland_sha256,
            "mainland {seed}"
        );
        assert_eq!(
            graph_digest(&story.lunar),
            sample.lunar_sha256,
            "lunar {seed}"
        );

        let mut rng = WorldRng::for_world(seed);
        let layouts =
            select_layouts(seed, TaskSet::Forest, StartingVariety::Default, &mut rng).unwrap();
        let (mainland, lunar) = partition(&layouts);
        let mainland = make_mainland(&layouts, mainland, &mut rng).unwrap();
        assert_eq!(
            rng.clone().unit().to_bits(),
            sample.mainland_next_unit.to_bits(),
            "mainland {seed}"
        );
        let _buckets = BucketOrder::shuffle(&mut rng).unwrap();
        make_lunar(&layouts, lunar, has_loop(&mainland.links), &mut rng).unwrap();
        if let Some(next) = sample.lunar_next_unit {
            assert_eq!(rng.unit().to_bits(), next.to_bits(), "lunar {seed}");
        }
    }
    // The prediction for this seed was frozen before the dedicated server ran it.
    let held = reference.terrain_held_out;
    let mut rng = WorldRng::for_world(held.seed);
    let story = story_with_rng(held.seed, &SMALL_SURFACE, &mut rng).unwrap();
    let connected = story.connect_regions().unwrap();
    let frame = connected.terrain_frame().unwrap();
    assert_eq!(frame.side, held.side);
    let terrain = terrain::Terrain::new(&connected, &frame).unwrap();
    verify_saved_nodes(&connected, &terrain, &held.tiles);
    let map = verify_tiles(held.seed, &terrain, &held.tiles, &mut rng);
    layouts::verify(
        &connected,
        &terrain,
        map,
        &mut rng,
        &ground_layouts[&held.seed],
    );
    for (seed, expected) in &ground_layouts {
        if reference.story.contains_key(seed) || *seed == held.seed {
            continue;
        }
        terrain::with_terrain(
            *seed,
            &SMALL_SURFACE,
            &|| Ok(()),
            |connected, _, terrain, rng| {
                let map = terrain.bake(*seed, rng);
                layouts::verify(connected, terrain, map, rng, expected);
                Ok(())
            },
        )
        .unwrap();
    }
}

#[test]
fn native_cave_graphs_and_terrain() {
    #[derive(Deserialize)]
    struct CaveSample {
        side: u32,
        graph_sha256: String,
        topology_sha256: Option<String>,
        adjacency_sha256: Option<String>,
        node_grid_sha256: Option<String>,
        initial_sites_sha256: String,
        framed_sites_sha256: String,
        graph_next_word: Option<u32>,
        terrain: Option<TileHashes>,
        force_next_word: Option<u32>,
    }
    let samples: BTreeMap<u32, CaveSample> = crate::vanilla::tests::cave_fixture();
    for (seed, sample) in samples {
        let mut rng = WorldRng::for_world(seed);
        let story = super::cave::with_rng(seed, &SMALL_CAVE, &mut rng).unwrap();
        assert_eq!(
            graph_digest(&story.region),
            sample.graph_sha256,
            "cave graph {seed}"
        );
        if let Some(next) = sample.graph_next_word {
            assert_eq!(rng.clone().next_word(), next, "cave graph stream {seed}");
        }
        let sites = story.sites();
        assert_eq!(
            site_digest(&sites),
            sample.initial_sites_sha256,
            "cave sites {seed}"
        );
        let frame = TileFrame::from_layout(sites, 50).unwrap();
        assert_eq!(frame.side, sample.side);
        assert_eq!(
            site_digest(&frame.sites),
            sample.framed_sites_sha256,
            "cave framed sites {seed}"
        );
        let terrain = terrain::Terrain::for_cave(&story, &frame).unwrap();
        if let Some(expected) = sample.adjacency_sha256 {
            let rows = terrain.landmasses().adjacency().unwrap();
            assert_eq!(
                hex(&Sha256::digest(serde_json::to_vec(&rows).unwrap())),
                expected,
                "cave adjacency {seed}"
            );
        }
        if sample.topology_sha256.is_some() || sample.node_grid_sha256.is_some() {
            let measured = terrain.topology();
            if let Some(saved) = sample.topology_sha256 {
                let json = story.saved_topology(&measured).unwrap();
                assert_eq!(
                    hex(&Sha256::digest(serde_json::to_vec(&json).unwrap())),
                    saved,
                    "cave SaveEncode {seed}"
                );
            }
            if let Some(grid) = sample.node_grid_sha256 {
                assert_eq!(
                    tile_digest(&measured.node_id_tiles),
                    grid,
                    "cave node IDs {seed}"
                );
            }
        }
        if let Some(sampled_terrain) = &sample.terrain {
            verify_tiles(seed, &terrain, sampled_terrain, &mut rng);
            if let Some(next) = sample.force_next_word {
                assert_eq!(rng.next_word(), next, "cave connectivity stream {seed}");
            }
        }
    }
}

#[test]
fn cave_maze_and_ground_from_seed() -> anyhow::Result<()> {
    #[derive(Deserialize)]
    struct CaveStages {
        maze: Option<Maze>,
        ground_layouts: Option<layouts::Reference>,
    }
    #[derive(Deserialize)]
    struct Maze {
        tiles_sha256: String,
        tiledata_sha256: String,
        entities_sha256: String,
        next_word: u32,
    }
    let samples: BTreeMap<u32, CaveStages> = crate::vanilla::tests::cave_fixture();
    for (seed, stages) in samples {
        let Some(maze) = stages.maze else { continue };
        super::cave::with_terrain(seed, &SMALL_CAVE, &|| Ok(()), |story, _, terrain, rng| {
            let mut map = terrain.bake(seed, rng);
            let mut entities = super::cave_population::set_tiles(terrain, &mut map, rng)?;
            let topology = terrain.topology();
            topology.validate_areas()?;
            entities.extend(super::cave_maze::place(story, terrain, &mut map, rng)?);
            let mut groups = BTreeMap::<_, Vec<_>>::new();
            for entity in entities {
                groups.entry(entity.prefab).or_default().push(entity);
            }
            let mut digest = Sha256::new();
            for (prefab, group) in groups {
                for entity in group {
                    digest.update(prefab);
                    digest.update([0]);
                    digest.update(entity.x.to_le_bytes());
                    digest.update(entity.z.to_le_bytes());
                    let mut properties = serde_json::Value::Object(entity.properties);
                    properties.sort_all_objects();
                    digest.update(serde_json::to_vec(&properties)?);
                    digest.update(b"\n");
                }
            }
            assert_eq!(
                (
                    tile_digest(&map.tiles),
                    tile_digest(&map.tiledata),
                    hex(&digest.finalize()),
                    rng.clone().next_word()
                ),
                (
                    maze.tiles_sha256,
                    maze.tiledata_sha256,
                    maze.entities_sha256,
                    maze.next_word
                ),
                "cave maze {seed}"
            );
            layouts::verify_cave(
                story,
                terrain,
                &mut map,
                rng,
                stages.ground_layouts.as_ref().unwrap(),
            );
            Ok(())
        })?;
    }
    Ok(())
}
