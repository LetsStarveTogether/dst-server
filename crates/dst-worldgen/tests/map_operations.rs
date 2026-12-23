use std::collections::{BTreeMap, BTreeSet};

use dst_worldgen::{
    FieldDifference, GridLayer, ImageFormat, ImageOrigin, Layer, MapEntity, MapFields, MapLayer,
    MapOrigin, MapView, PatchTiles, RenderOptions, Road, TerrainRegion, TilePatch,
};

#[test]
fn aligned_rectangles_report_coordinates_in_the_left_grid() {
    let left = MapView {
        width: 3,
        height: 2,
        tiles: vec![1; 6],
        tile_names: BTreeMap::from([(1, "GRASS".into())]),
        ..Default::default()
    };
    let right = MapView {
        width: 2,
        height: 1,
        tiles: vec![2, 3],
        tile_names: BTreeMap::from([(2, "GRASS".into()), (3, "ROAD".into())]),
        ..Default::default()
    };
    assert!(
        left.compare(&right, &MapFields::default())
            .unwrap()
            .terrain
            .is_none()
    );
    let region = TerrainRegion {
        left: [1, 1],
        right: [0, 0],
        size: [2, 1],
    };
    let diff = left.compare_terrain_region(&right, &region).unwrap();
    assert_eq!((diff.changed, diff.bounds), (1, Some([2, 1, 2, 1])));
    assert!(
        left.compare_terrain_region(
            &right,
            &TerrainRegion {
                size: [3, 1],
                ..region
            }
        )
        .is_err()
    );
}

#[test]
fn removing_an_initial_loop_node_invalidates_raw_node_numbers_in_the_same_session() {
    let mut initial = MapView {
        width: 1,
        height: 1,
        tiles: vec![1],
        topology: Layer::Present(serde_json::json!({"ids":["LOOP_BLANK_SUB 1","Clearing"]})),
        grids: BTreeMap::from([(GridLayer::NodeIdTileMap, Layer::Present(vec![2]))]),
        ..Default::default()
    };
    initial.origin.session = Some("same session".into());
    let mut loaded = initial.clone();
    loaded.topology = Layer::Present(serde_json::json!({"ids":["Clearing"]}));
    loaded
        .grids
        .insert(GridLayer::NodeIdTileMap, Layer::Present(vec![1]));
    let fields = MapFields {
        grids: BTreeSet::from([GridLayer::NodeIdTileMap]),
        ..Default::default()
    };
    assert!(matches!(
        initial.compare(&loaded, &fields).unwrap().fields["nodeidtilemap"],
        FieldDifference::Incomparable { .. }
    ));
}

#[test]
fn previews_keep_terrain_and_overlays_together_with_positive_z_up() -> anyhow::Result<()> {
    let portal = MapEntity {
        x: 4.0,
        z: 0.0,
        id: None,
        target: None,
    };
    let road = Road {
        weight: 3.0,
        points: vec![[-8.0, -8.0], [3.0, -8.0], [3.0, -2.0], [0.0, 0.0]],
    };
    let map = MapView {
        width: 5,
        height: 3,
        tiles: vec![42, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2],
        tile_names: BTreeMap::from([(2, "GRASS".into()), (42, "MARSH".into())]),
        entities: BTreeMap::from([("portal".into(), Layer::Present(vec![portal]))]),
        roads: Layer::Present(BTreeMap::from([(1, road)])),
        ..MapView::default()
    };
    let mut options = RenderOptions {
        scale: Some(1),
        layers: Some([MapLayer::Roads].into()),
        prefabs: BTreeSet::from(["portal".into()]),
        patch: Some(TilePatch {
            x: 1,
            y: 2,
            width: 2,
            height: 1,
            tiles: PatchTiles::Indexed {
                palette: BTreeMap::from([(7, "MARSH".into())]),
                indices: vec![7, 7],
            },
        }),
        ..RenderOptions::default()
    };
    assert_eq!(map.world_to_image(0.0, 0.0), [12.0, 4.0]);
    let png = map.render(ImageFormat::Png, &options)?;
    let webp = map.render(ImageFormat::WebP, &options)?;
    assert!(ImageOrigin::read(&png)?.preview_patch);
    assert_eq!(ImageOrigin::read(&webp)?, ImageOrigin::read(&png)?);
    let png = image::load_from_memory_with_format(&png, image::ImageFormat::Png)?.into_rgb8();
    let webp = image::load_from_memory_with_format(&webp, image::ImageFormat::WebP)?.into_rgb8();
    assert_eq!(webp, png);
    assert_eq!(png.dimensions(), (20, 12));
    assert_eq!(png.get_pixel(16, 3).0, [221, 62, 46]); // portal on a tile boundary
    assert!((4..=15).all(|x| png.get_pixel(x, 11).0 == [215, 189, 139]));
    assert_eq!(png.get_pixel(12, 3).0, [215, 189, 139]); // diagonal ends on the origin
    assert_eq!(png.get_pixel(0, 11).0, [112, 80, 107]); // original marsh
    assert_eq!(png.get_pixel(4, 0), png.get_pixel(0, 11)); // patch in native row 2
    assert_eq!(png.get_pixel(11, 3), png.get_pixel(0, 11));
    assert_eq!(png.get_pixel(11, 4).0, [113, 152, 73]);
    assert_eq!(map.tiles[11], 2);

    assert!(map.render(ImageFormat::Svg, &options).is_err());
    options.scale = None;
    let svg = String::from_utf8(map.render(ImageFormat::Svg, &options)?)?;
    assert!(svg.contains(r#"width="20" height="12" viewBox="0 0 20 12""#));
    assert!(svg.contains(r#"transform="scale(4)""#));
    assert!(svg.contains("M1 0h2v1h-2z"));
    assert!(svg.contains(r#"points="4,12 15,12 15,6 12,4"#));
    assert!(svg.contains(r#"<rect x="15.5" y="3.5""#));
    assert!(!svg.contains("<metadata"));
    assert!(MapView::from_svg(svg.as_bytes()).is_err());
    options.embed_map = true;
    let embedded = map.render(ImageFormat::Svg, &options)?;
    assert!(ImageOrigin::read(&embedded)?.preview_patch);
    assert_eq!(MapView::from_svg(&embedded)?, map);
    let declared = [b"<?xml version=\"1.0\"?>\n".as_slice(), &embedded].concat();
    assert_eq!(ImageOrigin::read(&declared)?, ImageOrigin::read(&embedded)?);
    let junk = [b"junk".as_slice(), &embedded].concat();
    assert!(ImageOrigin::read(&junk).is_err());
    assert!(MapView::from_svg(&junk).is_err());
    assert!(map.render(ImageFormat::Png, &options).is_err());
    assert!(map.render(ImageFormat::WebP, &options).is_err());
    options.embed_map = false;
    for scale in [0, 600, u32::MAX] {
        assert!(
            map.render(
                ImageFormat::Png,
                &RenderOptions {
                    scale: Some(scale),
                    ..Default::default()
                }
            )
            .is_err()
        );
    }
    options.patch.as_mut().unwrap().y = 3;
    assert!(map.render(ImageFormat::Png, &options).is_err());
    Ok(())
}

#[test]
fn overlays_keep_world_positions_inside_a_single_tile() -> anyhow::Result<()> {
    let entity = |x, z| MapEntity {
        x,
        z,
        id: None,
        target: None,
    };
    let map = MapView {
        width: 1,
        height: 1,
        tiles: vec![2],
        tile_names: BTreeMap::from([(2, "GRASS".into())]),
        entities: BTreeMap::from([(
            "tree".into(),
            Layer::Present(vec![entity(-3.75, -0.25), entity(-0.75, -2.25)]),
        )]),
        roads: Layer::Present(BTreeMap::from([
            (
                1,
                Road {
                    weight: 3.0,
                    points: vec![[-2.75, -3.5], [-2.75, -0.5]],
                },
            ),
            (
                2,
                Road {
                    weight: 3.0,
                    points: vec![[-0.5, -3.5]; 2],
                },
            ),
        ])),
        ..Default::default()
    };
    let render = |format, scale| -> anyhow::Result<_> {
        let options = RenderOptions {
            scale: Some(scale),
            prefabs: BTreeSet::from(["tree".into()]),
            layers: Some([MapLayer::Roads].into()),
            ..Default::default()
        };
        Ok(image::load_from_memory(&map.render(format, &options)?)?.into_rgb8())
    };
    let base = render(ImageFormat::Png, 1)?;
    assert_eq!(base.dimensions(), (4, 4));
    assert_eq!(base.get_pixel(0, 0).0, [221, 62, 46]);
    assert_eq!(base.get_pixel(3, 2).0, [221, 62, 46]);
    assert_eq!(base.get_pixel(3, 3).0, [113, 152, 73]);
    let zoom = render(ImageFormat::Png, 4)?;
    assert_eq!(zoom, render(ImageFormat::WebP, 4)?);
    assert_eq!(zoom.dimensions(), (16, 16));
    assert_eq!(zoom.get_pixel(3, 8).0, [215, 189, 139]);
    assert_eq!(zoom.get_pixel(14, 10).0, [221, 62, 46]);
    assert_eq!(zoom.get_pixel(15, 11).0, [113, 152, 73]);
    Ok(())
}

#[test]
fn dock_post_projects_inside_its_native_tile() {
    // Seed 694927. GetTileCoordsAtPoint(392.2, 0, 554) returns (311, 351).
    let map = MapView {
        width: 425,
        height: 425,
        ..Default::default()
    };
    let [x, y] = map.world_to_image(392.2, 554.0);
    assert_eq!((x as u32 / 4, y as u32 / 4), (311, 425 - 1 - 351));
}

#[test]
fn original_images_share_the_origin_including_unicode_and_string_seeds() -> anyhow::Result<()> {
    let map = MapView {
        width: 1,
        height: 1,
        tiles: vec![2],
        origin: MapOrigin {
            build_version: Some("763928".into()),
            shard: Some("森林<&> 🗺".into()),
            seed: Some("007".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    let options = RenderOptions::default();
    let portable = MapView::from_cbor(&map.to_cbor()?)?;
    for format in [ImageFormat::Png, ImageFormat::WebP, ImageFormat::Svg] {
        let info = ImageOrigin::read(&map.render(format, &options)?)?;
        assert_eq!(info.origin, portable.origin);
        let description = serde_json::to_value(info)?;
        assert_eq!(description["game"], "Don't Starve Together");
        assert!(
            !description
                .as_object()
                .unwrap()
                .contains_key("preview_patch")
        );
        assert!(!description.as_object().unwrap().contains_key("session"));
    }
    Ok(())
}

#[test]
fn renamed_numeric_tiles_and_renumbered_wormhole_guids_keep_their_meaning() {
    fn view(ids: [u16; 2], guids: [u64; 2]) -> MapView {
        let entities = [
            MapEntity {
                x: -2.,
                z: 4.,
                id: Some(guids[0]),
                target: Some(guids[1]),
            },
            MapEntity {
                x: 6.,
                z: 2.,
                id: Some(guids[1]),
                target: Some(guids[0]),
            },
        ];
        MapView {
            width: 4,
            height: 1,
            tiles: vec![ids[0], ids[0], ids[1], 999],
            tile_names: BTreeMap::from([(ids[0], "GRASS".into()), (ids[1], "ROAD".into())]),
            entities: BTreeMap::from([("wormhole".into(), Layer::Present(entities.into()))]),
            ..MapView::default()
        }
    }
    let left = view([1, 2], [21, 22]);
    let mut right = view([2, 1], [11, 88]);
    right.tiles[1] = 1;
    let fields = MapFields {
        layers: Some([MapLayer::Navigation].into()),
        ..MapFields::default()
    };
    let diff = left.compare(&right, &fields).unwrap();
    let terrain = diff.terrain.unwrap();
    assert_eq!(
        (terrain.changed, terrain.unknown, terrain.bounds),
        (1, 1, Some([1, 0, 1, 0]))
    );
    assert_eq!(
        diff.fields["ents/wormhole"],
        FieldDifference::Entities {
            added: 0,
            removed: 0
        }
    );
    assert!(matches!(
        diff.fields["roads"],
        FieldDifference::Unavailable { .. }
    ));
    let ocean = MapFields {
        layers: Some([MapLayer::Ocean].into()),
        ..MapFields::default()
    };
    for island in [None, Some([-2., 0.])] {
        right.hermit_island = island;
        assert!(matches!(
            left.compare(&right, &ocean).unwrap().fields["hermit_island"],
            FieldDifference::Unavailable { .. }
        ));
    }
    let Layer::Present(records) = right.entities.get_mut("wormhole").unwrap() else {
        unreachable!()
    };
    records[1].target = records[1].id;
    let diff = left.compare(&right, &fields).unwrap();
    assert_eq!(
        diff.fields["ents/wormhole"],
        FieldDifference::Entities {
            added: 1,
            removed: 1
        }
    );
}

#[test]
fn map_layers_share_presets_and_connect_only_reciprocal_passages() -> anyhow::Result<()> {
    let point = |x, id, target| MapEntity {
        x,
        z: 0.0,
        id,
        target,
    };
    let map = MapView {
        width: 24,
        height: 8,
        tiles: vec![2; 24 * 8],
        tile_names: BTreeMap::from([(2, "GRASS".into())]),
        hermit_island: Some([-32.0, 0.0]),
        entities: BTreeMap::from([
            (
                "wormhole".into(),
                Layer::Present(vec![
                    point(-16.0, Some(5), Some(8)),
                    point(16.0, Some(8), Some(5)),
                    point(32.0, Some(9), Some(5)),
                ]),
            ),
            (
                "hermithouse".into(),
                Layer::Present(vec![point(0.0, None, None)]),
            ),
            (
                "pighouse".into(),
                Layer::Present(vec![point(40.0, None, None)]),
            ),
        ]),
        ..Default::default()
    };
    let svg = |options: &RenderOptions| -> anyhow::Result<_> {
        Ok(String::from_utf8(map.render(ImageFormat::Svg, options)?)?)
    };
    let mut options = RenderOptions::default();
    let standard = svg(&options)?;
    assert!(standard.contains(r#"data-prefab="hermit_island""#));
    assert!(standard.contains(r#"id="wormholes""#));
    assert!(!standard.contains("hermithouse") && !standard.contains("pighouse"));
    assert!(!standard.contains("<polyline"));
    options.layers = Some([MapLayer::Default, MapLayer::Wormholes].into());
    options.prefabs.insert("wormhole".into());
    assert_eq!(standard, svg(&options)?);
    options.exclude.insert(MapLayer::Wormholes);
    options.layers = Some([MapLayer::Connections, MapLayer::Ocean].into());
    let connected = svg(&options)?;
    assert!(connected.contains("hermit_island") && !connected.contains("wormhole"));
    assert_eq!(connected.matches("<polyline").count(), 1);
    assert!(connected.contains(r#"points="34,14 66,14 "#));

    options.layers = Some(BTreeSet::new());
    assert!(!svg(&options)?.contains("data-prefab"));
    options.prefabs.insert("hermithouse".into());
    let named = svg(&options)?;
    assert!(named.contains("hermithouse") && !named.contains("hermit_island"));
    options.prefabs.insert("not_retained".into());
    assert!(svg(&options).is_err());
    options.prefabs.clear();
    options.exclude.insert(MapLayer::Terrain);
    assert!(svg(&options).is_err());
    Ok(())
}

#[test]
fn passage_numbers_survive_startup_id_changes() -> anyhow::Result<()> {
    let render = |first, second| {
        let mut pillars = Vec::new();
        for (x, id) in [(-12.0, first), (12.0, second)] {
            for (z, from, to) in [(-7.0, id, id + 1), (7.0, id + 1, id)] {
                pillars.push(MapEntity {
                    x,
                    z,
                    id: Some(from),
                    target: Some(to),
                });
            }
        }
        MapView {
            width: 10,
            height: 8,
            tiles: vec![2; 80],
            entities: BTreeMap::from([("tentacle_pillar".into(), Layer::Present(pillars))]),
            ..Default::default()
        }
        .render(ImageFormat::Png, &RenderOptions::default())
    };
    assert_eq!(render(20, 30)?, render(210, 110)?);
    Ok(())
}
