use std::collections::{BTreeMap, BTreeSet};

use dst_worldgen::{
    FieldDifference, GridLayer, ImageFormat, ImageOrigin, Layer, MapEntity, MapFields, MapOrigin,
    MapView, PatchTiles, RenderOptions, TerrainRegion, TilePatch,
};

fn portal() -> MapEntity {
    MapEntity {
        x: 6.0,
        z: -2.0,
        id: None,
        target: None,
    }
}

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
fn an_odd_size_map_uses_one_coordinate_system_and_previews_only_the_patch() {
    let map = MapView {
        width: 5,
        height: 3,
        tiles: vec![2; 15],
        tile_names: BTreeMap::from([(2, "GRASS".into()), (42, "MARSH".into())]),
        entities: BTreeMap::from([("portal".into(), Layer::Present(vec![portal()]))]),
        ..MapView::default()
    };
    let mut options = RenderOptions {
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
    let png = image::load_from_memory(&map.render(ImageFormat::Png, &options).unwrap())
        .unwrap()
        .to_rgb8();
    assert_eq!(png.get_pixel(4, 1).0, [221, 62, 46]);
    assert_eq!(png.get_pixel(1, 2).0, png.get_pixel(2, 2).0);
    assert_ne!(png.get_pixel(1, 2).0, png.get_pixel(0, 2).0);
    assert_eq!(map.tiles, vec![2; 15]);
    let svg = String::from_utf8(map.render(ImageFormat::Svg, &options).unwrap()).unwrap();
    assert!(svg.contains(r#"data-tile-id="42""#));
    assert!(svg.contains(r#"<rect x="4" y="1""#));
    assert!(!svg.contains("<metadata"));
    assert!(MapView::from_svg(svg.as_bytes()).is_err());
    let jpeg = image::load_from_memory(&map.render(ImageFormat::Jpeg, &options).unwrap()).unwrap();
    assert_eq!((jpeg.width(), jpeg.height()), (5, 3));
    options.embed_map = true;
    let embedded = map.render(ImageFormat::Svg, &options).unwrap();
    assert!(ImageOrigin::read(&embedded).unwrap().preview_patch);
    assert_eq!(MapView::from_svg(&embedded).unwrap(), map);
    assert!(map.render(ImageFormat::Png, &options).is_err());
    options.embed_map = false;
    options.patch.as_mut().unwrap().y = 3;
    assert!(map.render(ImageFormat::Png, &options).is_err());
}

#[test]
fn original_images_share_the_origin_including_unicode_and_string_seeds() -> anyhow::Result<()> {
    let mut map = MapView {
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
    for format in [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::Svg] {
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
    map.origin.seed = Some("x".repeat(65_535).into());
    assert!(map.render(ImageFormat::Jpeg, &options).is_err());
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
        prefabs: BTreeSet::from(["wormhole".into()]),
        roads: true,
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
