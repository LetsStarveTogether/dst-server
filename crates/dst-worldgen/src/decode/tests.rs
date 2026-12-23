use std::collections::BTreeSet;

use super::*;

#[test]
fn grids_validate_header_and_decoded_size_for_all_padding_lengths() {
    let cells = [0x0201, 0x0403, 0x0605];
    let two = b"VlJTTgABAAAAAQIDBA==";
    let three = b"VlJTTgABAAAAAQIDBAUG";
    assert_eq!(decode_grid(b"VlJTTgABAAAAAQI=", 1).unwrap(), cells[..1]);
    assert_eq!(decode_grid(two, 2).unwrap(), cells[..2]);
    assert_eq!(decode_grid(three, 3).unwrap(), cells);
    // Four and six payload bytes both take eight Base64 characters.
    for (encoded, count) in [(two, 3), (three, 2)] {
        assert_eq!(
            decode_grid(encoded, count).unwrap_err().to_string(),
            "decoded grid length does not match dimensions"
        );
    }
    assert!(decode_grid(b"VlJTTgACAAAAAQI=", 1).is_err());
    assert!(decode_grid(b"VlJTTgABAAAAAQ!=", 1).is_err());
}

#[test]
fn quoted_values_preserve_escapes_across_block_boundaries() {
    for quote in ['\'', '"'] {
        for length in [63, 64, 65] {
            let prefix = "x".repeat(length);
            let input = format!("{quote}{prefix}\\{quote}end{quote},next");
            let mut cursor = Cursor::new(input.as_bytes());
            assert_eq!(
                lua::string(cursor.value().unwrap()).unwrap(),
                format!("{prefix}{quote}end")
            );
            cursor.need(b",").unwrap();
            let truncated = format!("{quote}{prefix}\\{quote}");
            let err = Cursor::new(truncated.as_bytes()).value().unwrap_err();
            assert_eq!(err.to_string(), "unterminated Lua string");
        }
    }
}

fn fixture(map: &str, inhabitants: bool) -> Vec<u8> {
    let grid = STANDARD.encode(b"VRSN\0\x01\0\0\0\x01\0\x02\x01");
    let mut source = format!(
        r#"
local savedata = {{}}
local tablefunctions = {{}}
tablefunctions["map_fn"] = function()
return {{height=1,tiles="{grid}",world_tile_map={{GRASS=1,["MOD TILE"]=258}},width=2,{map}}}
end
savedata["map"] = tablefunctions["map_fn"]()
tablefunctions["meta_fn"] = function()
return {{build_version="763928",seed="007",session_identifier="test-session"}}
end
savedata["meta"] = tablefunctions["meta_fn"]()
"#
    );
    if inhabitants {
        source.push_str(
            r#"
savedata["ents"] = {}
tablefunctions["ents_wormhole_fn"] = function()
return {{x=2.5,z=-6,id=18,data={unrelated=loadstring("}"),teleporter={target=19}}},
        {x=5,z=7,id=19,data={teleporter={target=18}}}}
end
savedata["ents"]["wormhole"] = tablefunctions["ents_wormhole_fn"]()
"#,
        );
    }
    source.push_str("return savedata\n\0");
    source.into_bytes()
}

#[test]
fn node_grid_compares_with_only_its_identity_dictionary() {
    let grid = r#"nodeidtilemap="VlJTTgABAAAAAQACAA==""#;
    let fields = MapFields {
        grids: BTreeSet::from([GridLayer::NodeIdTileMap]),
        ..MapFields::default()
    };
    let read = |topology: &str, fields: &MapFields| {
        decode(
            &fixture(&format!("{grid},topology={topology}"), false),
            fields,
        )
        .unwrap()
    };
    let grid_only = read(r#"{ids={"A","B"},extra=loadstring("skip me")}"#, &fields);
    let full = read(
        r#"{ids={"A","B"},nodes={}}"#,
        &MapFields {
            topology: true,
            ..fields.clone()
        },
    );
    let missing = read("{nodes={}}", &fields);
    assert_eq!(grid_only.topology, Layer::NotRequested);
    for other in [&grid_only, &full] {
        assert_eq!(
            grid_only.compare(other, &fields).unwrap().fields["nodeidtilemap"],
            crate::FieldDifference::Cells(crate::CellDifference::default())
        );
    }
    assert!(matches!(
        missing.compare(&missing, &fields).unwrap().fields["nodeidtilemap"],
        crate::FieldDifference::Incomparable {
            reason: "node grid has no topology.ids dictionary"
        }
    ));
}

#[test]
fn reads_sparse_roads_and_file_local_entity_links() {
    let bytes = fixture(
        r#"roads={{3,{1,-1},{2,0}},[4]={1,{5,-3}}},topology={ids={"A",[3]="C"},nodes={{tags={}}}}"#,
        true,
    );
    let fields = MapFields {
        roads: true,
        topology: true,
        adjacency: true,
        prefabs: BTreeSet::from(["wormhole".into(), "missing_prefab".into()]),
        ..MapFields::default()
    };
    let view = decode(&bytes, &fields).unwrap();
    assert_eq!(MapView::from_cbor(&view.to_cbor().unwrap()).unwrap(), view);
    assert_eq!((view.width, view.height, view.tiles), (2, 1, vec![1, 258]));
    assert_eq!(view.tile_names[&258], "MOD TILE");
    assert_eq!(view.origin.seed, Some(Value::String("007".to_owned())));
    assert_eq!(view.origin.session.as_deref(), Some("test-session"));
    assert_eq!(view.origin.build_version.as_deref(), Some("763928"));
    let Layer::Present(roads) = view.roads else {
        panic!("missing roads")
    };
    assert_eq!(roads.keys().copied().collect::<Vec<_>>(), [1, 4]);
    assert_eq!(roads[&1].weight, 3.0);
    assert_eq!(roads[&4].points, [[5.0, -3.0]]);
    let Layer::Present(topology) = view.topology else {
        panic!("missing topology")
    };
    assert_eq!(topology["ids"]["3"], "C");
    let Layer::Present(holes) = &view.entities["wormhole"] else {
        panic!("missing wormholes")
    };
    assert_eq!(
        (holes[0].x, holes[0].z, holes[0].id, holes[0].target),
        (2.5, -6.0, Some(18), Some(19))
    );
    assert!(matches!(&view.entities["missing_prefab"], Layer::Present(group) if group.is_empty()));
    assert_eq!(
        (holes[1].id, holes[1].target),
        (holes[0].target, holes[0].id)
    );
    assert!(matches!(view.adjacency, Layer::Missing));
    assert!(matches!(view.grids[&GridLayer::Nav], Layer::NotRequested));
}

#[test]
fn display_layers_select_existing_groups_and_keep_explicit_requests() -> Result<()> {
    for roads in ["roads=nil", "roads=false"] {
        let view = decode(&fixture(roads, true), &MapFields::default())?;
        assert_eq!(view.roads, Layer::Missing);
        assert!(view.entities.contains_key("wormhole"));
        assert_eq!(view.entities["pigking"], Layer::Present(Vec::new()));
    }
    let fields = MapFields {
        prefabs: ["absent".into()].into(),
        ..MapFields::terrain()
    };
    let no_data = SAVE.replace("data={teleporter={target=20}}", "data=nil");
    decode(no_data.as_bytes(), &MapFields::default())?;
    let view = decode(&fixture("roads=1", true), &fields)?;
    assert_eq!(view.roads, Layer::NotRequested);
    assert_eq!(view.entities.len(), 1);
    assert_eq!(view.entities["absent"], Layer::Present(Vec::new()));
    Ok(())
}

#[test]
fn hermit_island_survives_without_a_house_or_full_topology() -> Result<()> {
    let topology = r#"topology={ids={"other",[3]="StaticLayoutIsland:HermitcrabIsland"},
        nodes={{x=1,y=2},[3]={x=-11.5,y=7}},extra=loadstring("opaque")}"#;
    let fields = MapFields {
        layers: Some([crate::MapLayer::Ocean].into()),
        ..Default::default()
    };
    let bytes = fixture(topology, true);
    let ocean = decode(&bytes, &fields)?;
    assert_eq!(ocean.hermit_island, Some([-11.5, 7.0]));
    assert_eq!(ocean.topology, Layer::NotRequested);
    assert!(!ocean.entities.contains_key("wormhole"));
    assert_eq!(MapView::from_cbor(&ocean.to_cbor()?)?, ocean);
    let moved = decode(&fixture(&topology.replace("y=7", "y=8"), true), &fields)?;
    assert_eq!(
        ocean.compare(&moved, &fields)?.fields["hermit_island"],
        crate::FieldDifference::Different
    );
    let mut terrain = MapFields::terrain();
    assert_eq!(decode(&bytes, &terrain)?.hermit_island, None);
    terrain.topology = true;
    let plain = fixture(&topology.replace(r#"loadstring("opaque")"#, "0"), false);
    assert_eq!(decode(&plain, &terrain)?.hermit_island, ocean.hermit_island);
    Ok(())
}

#[test]
fn validates_only_selected_rasters_and_requires_the_complete_envelope() {
    let bytes = fixture(r#"nav="damaged""#, false);
    let fields = MapFields {
        prefabs: BTreeSet::from(["wormhole".into()]),
        ..MapFields::default()
    };
    let view = decode(&bytes, &fields).unwrap();
    assert!(matches!(view.entities["wormhole"], Layer::Missing));
    let nav = MapFields {
        grids: BTreeSet::from([GridLayer::Nav]),
        ..fields
    };
    assert!(
        decode(&bytes, &nav)
            .unwrap_err()
            .to_string()
            .contains("map.nav")
    );
    let broken_topology = fixture("topology=17", false);
    assert!(decode(&broken_topology, &MapFields::default()).is_ok());
    assert!(
        decode(
            &broken_topology,
            &MapFields {
                topology: true,
                ..MapFields::default()
            }
        )
        .is_err()
    );
    let truncated = bytes.strip_suffix(b"return savedata\n\0").unwrap();
    assert!(decode(truncated, &MapFields::default()).is_err());
    assert!(decode(&fixture("width=10", false), &MapFields::default()).is_err());
    assert!(
        decode(
            &fixture(r#"tiles="AAAAAAAAAAAAAAAAAA==""#, false),
            &MapFields::default()
        )
        .is_err()
    );
}

#[test]
fn standalone_world_literal_uses_the_same_projection() {
    let grid = STANDARD.encode(b"VRSN\0\x01\0\0\0\x01\0\x02\x01");
    let literal = format!(
        r#"return {{ents={{}}, meta={{seed="007",build_version="763928",session_identifier="test-session"}}, map={{roads={{}}, width=2, height=1,tiles="{grid}", world_tile_map={{GRASS=1, ["MOD TILE"]=258}}}}}}"#
    );
    let fields = MapFields {
        layers: Some(BTreeSet::new()),
        roads: true,
        prefabs: BTreeSet::from(["absent".into()]),
        ..MapFields::default()
    };
    let direct = decode(literal.as_bytes(), &fields).unwrap();
    let wrapped = decode(&fixture("roads={}", true), &fields).unwrap();
    assert_eq!(
        serde_json::to_value(&direct).unwrap(),
        serde_json::to_value(&wrapped).unwrap()
    );
    assert!(decode(format!("{literal}; loadstring('')()").as_bytes(), &fields).is_err());
}

#[test]
fn compares_entity_order_within_each_prefab() -> Result<()> {
    let world = |ents: &str| {
        format!(r#"return {{map={{width=1,height=1,tiles="VlJTTgABAAAAAQA="}},ents={{{ents}}}}}"#)
    };
    let original = world("rock={{id=1},{id=2}},tree={{id=3}}");
    let groups = world("tree={{id=3}},rock={{id=1},{id=2}}");
    let swapped = world("rock={{id=2},{id=1}},tree={{id=3}}");
    assert!(compare_generated(original.as_bytes(), groups.as_bytes())?.is_equal());
    assert_eq!(
        compare_generated(original.as_bytes(), swapped.as_bytes())?.prefabs,
        ["rock"]
    );
    Ok(())
}

#[test]
fn compares_full_generation_state_and_preserves_content_identity() {
    let original = r#"return {
        ents={wormhole={{id=9, data={teleporter={target=18}}}}},
        map={width=1,height=1,tiles="VlJTTgABAAAAAQA=",adj={}},
        world_network={persistdata={seasons={season="autumn",remainingdaysinseason=20}}},
        meta={seed=12346,session_identifier="640F57902C957C7B"},
        extra={[3]="sparse"}
    }"#;
    let rerun = original
        .replace("640F57902C957C7B", "640F579054487ADD")
        .replace("width=1,height=1", "height=1,width=1.0");
    assert!(
        compare_generated(original.as_bytes(), rerun.as_bytes())
            .unwrap()
            .is_equal()
    );
    let changed_season = rerun.replace("autumn", "winter");
    assert_eq!(
        compare_generated(original.as_bytes(), changed_season.as_bytes()).unwrap(),
        GenerationDifference {
            sections: vec!["world_network".into()],
            prefabs: vec![],
        }
    );
    let changed_links = rerun
        .replace("target=18", "target=19")
        .replace("[3]", r#"["3"]"#);
    assert_eq!(
        compare_generated(original.as_bytes(), changed_links.as_bytes()).unwrap(),
        GenerationDifference {
            sections: vec!["extra".into()],
            prefabs: vec!["wormhole".into()],
        }
    );
    // A reused component may still refer to the old session in both worlds.
    for link in [
        r#"session="\05440F57902C957C7B""#,
        r#"["\05440F57902C957C7B"]=true"#,
        "old_640F57902C957C7B_session = true",
    ] {
        let stale = |s: &str| s.replace("extra={", &format!("extra={{{link},"));
        let diff = compare_generated(stale(original).as_bytes(), stale(&rerun).as_bytes()).unwrap();
        assert_eq!(diff.sections, ["meta"], "{link}");
        let diff = compare_generated(original.as_bytes(), stale(&rerun).as_bytes()).unwrap();
        assert_eq!(diff.sections, ["extra", "meta"], "{link}");
    }
    let numeric = original
        .replace("640F57902C957C7B", "1234567890123456")
        .replace("seed=12346", "seed=1234567890123456");
    let changed = numeric.replace(r#""1234567890123456""#, r#""640F579054487ADD""#);
    assert!(
        compare_generated(numeric.as_bytes(), changed.as_bytes())
            .unwrap()
            .is_equal()
    );
    for (from, to, section) in [
        (",adj={}", "", "map"),
        (
            "world_network={persistdata={seasons={season=\"autumn\",remainingdaysinseason=20}}},",
            "",
            "world_network",
        ),
        (",session_identifier=\"640F579054487ADD\"", "", "meta"),
    ] {
        let changed = rerun.replace(from, to);
        let diff = compare_generated(original.as_bytes(), changed.as_bytes()).unwrap();
        assert_eq!(diff.sections, [section]);
        assert!(diff.prefabs.is_empty());
    }
    for invalid in [
        rerun.replace("640F579054487ADD", ""),
        rerun.replace("height=1,", ""),
        rerun.replace(r#"extra={[3]="sparse"}"#, "extra=os.time()"),
    ] {
        assert!(compare_generated(invalid.as_bytes(), invalid.as_bytes()).is_err());
    }
}

const SAVE: &str = r#"return {
    map={prefab="forest",width=1,height=1,tiles="VlJTTgABAAAAAQA=",world_tile_map={GRASS=1},
         topology={ids={"A"},n=1,weight=0.125}},
    meta={seed=7,build_version=42,session_identifier="0123456789ABCDEF"},
    ents={wormhole={{x=0,z=-1,id=10,data={teleporter={target=20}}}}},
    world_network={}
}"#;

fn projection_fields() -> MapFields {
    MapFields {
        topology: true,
        prefabs: ["wormhole".into()].into(),
        ..MapFields::default()
    }
}

fn round_trip(input: &str, fields: &MapFields) -> Result<MapView> {
    let bytes = GeneratedWorld::from_bytes(input.as_bytes())?.to_bytes()?;
    decode(&bytes, fields)
}

#[test]
fn equivalent_integral_literals_survive_a_native_round_trip() -> Result<()> {
    let plain = SAVE
        .replace("x=0,z=-1", "x=10000000000000000,z=-10000000000000000")
        .replace("seed=7", "seed=10000000000000000000");
    let forms = SAVE
        .replace("width=1,height=1", "width=1.0,height=10e-1")
        .replace("GRASS=1", "GRASS=1e0")
        .replace("x=0,z=-1", "x=1e+16,z=-100000000000000000e-1")
        .replace("id=10", "id=10e0")
        .replace("target=20", "target=20.0")
        .replace(r#"ids={"A"}"#, r#"ids={[1.0]="A"}"#)
        .replace("n=1,", "n=1.0,")
        .replace("seed=7,build_version=42", "seed=1e19,build_version=42.0");
    let fields = projection_fields();
    let expected = decode(plain.as_bytes(), &fields)?;
    assert_eq!(decode(forms.as_bytes(), &fields)?, expected);
    assert_eq!(round_trip(&forms, &fields)?, expected);
    assert!(compare_generated(forms.as_bytes(), plain.as_bytes())?.is_equal());
    Ok(())
}

#[test]
fn large_integer_ids_remain_distinct_and_round_trip() -> Result<()> {
    let original = SAVE
        .replace("id=10", "id=9007199254740993")
        .replace("target=20", "target=18446744073709551615")
        .replace("n=1,", "n=18446744073709551615,")
        .replace("seed=7", "seed=-9223372036854775808");
    let changed = original.replace("9007199254740993", "9007199254740992");
    assert_eq!(
        compare_generated(original.as_bytes(), changed.as_bytes())?.prefabs,
        ["wormhole"]
    );
    let fields = projection_fields();
    let view = decode(original.as_bytes(), &fields)?;
    assert_eq!(view.origin.seed, Some(i64::MIN.into()));
    assert!(matches!(&view.topology, Layer::Present(t) if t["n"] == u64::MAX));
    let Layer::Present(holes) = &view.entities["wormhole"] else {
        panic!("missing wormholes")
    };
    assert_eq!(
        (holes[0].id, holes[0].target),
        (Some(9007199254740993), Some(u64::MAX))
    );
    assert_eq!(MapView::from_cbor(&view.to_cbor()?)?, view);
    assert_eq!(round_trip(&original, &fields)?, view);
    Ok(())
}

#[test]
fn invalid_numbers_cannot_be_normalized_into_valid_map_fields() {
    let fields = projection_fields();
    for (from, to) in [
        ("width=1", "width=1.5"),
        ("width=1", "width=1.0000000000000001"),
        ("height=1", "height=0"),
        ("GRASS=1", "GRASS=65536.0"),
        ("id=10", "id=-1"),
        ("id=10", "id=0.9999999999999999"),
        ("target=20", "target=1.2"),
        ("target=20", "target=0.9999999999999999"),
        ("id=10", "id=18446744073709551616"),
        ("target=20", "target=9007199254740993e0"),
        ("id=10", "id=1.00000000000000001e16"),
        ("id=10", "id=1e-9999"),
        ("x=0", "x=9007199254740993"),
        ("n=1,", "n=-9223372036854775809,"),
        ("n=1,", "n=1e20,"),
        ("n=1,", "n=1e9999,"),
    ] {
        let input = SAVE.replace(from, to);
        assert!(decode(input.as_bytes(), &fields).is_err(), "{to}");
        assert!(round_trip(&input, &fields).is_err(), "{to}");
    }
}

#[test]
fn native_named_tables_round_trip_up_to_the_depth_limit() -> Result<()> {
    let mut world = GeneratedWorld::from_bytes(SAVE.as_bytes())?;
    for depth in [127, 128, 129] {
        let nested = (0..depth).fold(WorldValue::Nil, |v, _| WorldValue::named([("k", v)]));
        world.fields.insert("extra".into(), nested);
        if depth <= 128 {
            let bytes = world.to_bytes()?;
            assert_eq!(GeneratedWorld::from_bytes(&bytes)?, world);
        } else {
            assert!(world.to_bytes().is_err());
        }
    }
    for extra in ["{}", "[[1]]=1", "(1)", "[1]", "v=[1]=1"] {
        let deep = format!("{}{extra}{}", "{".repeat(128), "}".repeat(128));
        assert!(Cursor::new(deep.as_bytes()).value().is_err(), "{extra}");
    }
    Ok(())
}

#[test]
fn native_buffer_scales_with_instances_in_a_single_prefab() -> Result<()> {
    let mut world = GeneratedWorld::from_bytes(SAVE.as_bytes())?;
    let small = world.to_bytes()?;
    assert!(small.capacity() < 8 * 1024);
    let entity = WorldValue::named([
        ("x", WorldValue::Number(1.0)),
        ("z", WorldValue::Number(2.0)),
    ]);
    world.entities.insert(
        "wormhole".into(),
        WorldValue::array(std::iter::repeat_n(entity, 1000)),
    );
    let bytes = world.to_bytes()?;
    assert!(bytes.capacity() < 4 * bytes.len());
    assert_eq!(GeneratedWorld::from_bytes(&bytes)?, world);
    Ok(())
}

#[test]
fn limited_entity_queries_validate_all_indices_and_follow_map_order() -> Result<()> {
    let group = b"{[4]={x=4,z=0},[1]={x=1,z=0}}";
    let points = entities_in(group, &mut lua::MAX_VALUES.clone())?;
    assert_eq!(points[0].x, 1.);
    for limit in [0, 1, usize::MAX] {
        let result = inspect_entity_group(group, false, limit)?;
        assert_eq!(result.count, 2);
        assert_eq!(result.records.len(), limit.min(2));
        for (record, point) in result.records.iter().zip(&points) {
            assert_eq!(record.x, Some(point.x));
        }
        for bad in ["[1e0]={}", "[0]={}", "[-1]={}", "extra={}", "nil"] {
            let raw = format!("{{{{x=1,z=0}},{bad}}}");
            assert!(
                inspect_entity_group(raw.as_bytes(), false, limit).is_err(),
                "{bad}"
            );
            assert!(
                entities_in(raw.as_bytes(), &mut lua::MAX_VALUES.clone()).is_err(),
                "{bad}"
            );
        }
    }
    Ok(())
}

#[test]
fn projection_rejects_duplicate_lua_keys() {
    let fields = MapFields {
        roads: true,
        adjacency: true,
        ..projection_fields()
    };
    for (from, to) in [
        ("width=1", r#"width=1,["\119idth"]=1"#),
        ("GRASS=1", r#"GRASS=1,["GRA\083S"]=2"#),
        ("seed=7", "seed=nil,seed=7"),
        ("n=1", "n=1,['n']=2"),
        (r#"ids={"A"}"#, r#"ids={"A",[1.0]="B"}"#),
        ("width=1", "width=1,adj={[1]=1,[1e0]=2}"),
        ("width=1", "width=1,roads={{1},[1.0]={2}}"),
        ("width=1", "width=1,roads={{1,[1]=2}}"),
        ("width=1", "width=1,roads={{1,{1,2},[2]={3,4}}}"),
        ("width=1", "width=1,roads={{1,{1,2,[2.0]=3}}}"),
        ("wormhole={", "wormhole={[1e0]={x=1,z=2},"),
        ("x=0", r#"x=0,["\120"]=1"#),
        ("data={", "data={},data={"),
        ("teleporter={", "teleporter={},teleporter={"),
        ("target=20", "target=20,target=21"),
    ] {
        let input = SAVE.replace(from, to);
        assert!(decode(input.as_bytes(), &fields).is_err(), "{to}");
    }
}

#[test]
fn node_grid_checks_only_requested_ids() {
    let fields = MapFields {
        grids: [GridLayer::NodeIdTileMap].into(),
        ..MapFields::default()
    };
    let both = MapFields {
        topology: true,
        ..fields.clone()
    };
    let input = SAVE.replace("width=1", r#"width=1,nodeidtilemap="VlJTTgABAAAAAQA=""#);
    for ids in ["ids={},ids={}", "ids={[1.0]=1,[1e0]=2}", "ids=1", "ids=nil"] {
        let invalid = input.replace(r#"ids={"A"}"#, ids);
        assert!(decode(invalid.as_bytes(), &MapFields::default()).is_ok());
        assert!(decode(invalid.as_bytes(), &fields).is_err(), "{ids}");
        assert!(decode(invalid.as_bytes(), &both).is_err(), "{ids}");
    }
}

#[test]
fn complete_records_share_one_value_limit_per_file() -> Result<()> {
    let input = SAVE.as_bytes();
    let world = GeneratedWorld::read(input, 25, false)?;
    let wrapped = world.to_bytes()?;
    assert!(generation::compare(input, &wrapped, 25)?.is_equal());
    // Enter the identical wormhole record with different remaining budgets.
    let shorter = SAVE.replace(",build_version=42", "");
    for bytes in [input, wrapped.as_slice()] {
        let error = GeneratedWorld::read(bytes, 24, false).unwrap_err();
        assert_eq!(error.to_string(), "read generated record wormhole");
        let error = generation::compare(shorter.as_bytes(), bytes, 24).unwrap_err();
        assert_eq!(error.to_string(), "right wormhole record");
        let error = generation::compare(bytes, shorter.as_bytes(), 24).unwrap_err();
        assert_eq!(error.to_string(), "left wormhole record");
    }
    Ok(())
}

#[test]
fn selected_layers_share_one_value_limit() -> Result<()> {
    let input = br#"return {
        map={width=1,height=1,tiles="VlJTTgABAAAAAQA=",world_tile_map={Z=1,A=1},
             roads={{1,{2,3}}},nodeidtilemap="VlJTTgABAAAAAQA=",topology={ids={"A"}},adj={1}},
        meta={seed=1},ents={wormhole={[3]={x=0,z=1}}}
    }"#;
    let fields = MapFields {
        roads: true,
        adjacency: true,
        grids: [GridLayer::NodeIdTileMap].into(),
        ..projection_fields()
    };
    let view = project(input, &fields, 25)?;
    assert_eq!(view.tile_names[&1], "A");
    assert!(project(input, &fields, 24).is_err());
    assert!(project(input, &MapFields::default(), 24).is_ok());
    Ok(())
}

#[test]
fn installing_checks_game_load_fields_and_ordered_entity_lists() -> Result<()> {
    let session = "0123456789ABCDEF";
    let world = SAVE.replace("seed=7", "seed=7,saveversion=5.27").replace(
        "n=1,weight",
        "nodes={},edges={},colours={},overrides={},level_type='SURVIVAL',weight",
    );
    let load = |s: &str| validate_save(s.as_bytes(), session);
    let terrain = MapFields::terrain();
    assert_eq!(load(&world)?, Some(5.27));
    let snapshot = GeneratedWorld::from_snapshot(world.as_bytes())?.to_bytes()?;
    for bytes in [world.as_bytes(), &snapshot] {
        GeneratedWorld::read(bytes, 30, true)?;
        assert!(GeneratedWorld::read(bytes, 29, true).is_err());
    }
    for field in [
        "persistdata=true",
        "persistdata=false",
        "roads=1",
        "roads={{3,{1}}}",
        "tiledata='broken'",
        "nav='broken'",
        "nodeidtilemap='broken'",
    ] {
        let damaged = world.replace("width=", &format!("{field},width="));
        decode(damaged.as_bytes(), &terrain)?;
        assert!(load(&damaged).is_err(), "{field}");
        assert!(
            GeneratedWorld::from_snapshot(damaged.as_bytes()).is_err(),
            "{field}"
        );
    }
    for (from, to) in [
        ("prefab=\"forest\",", ""),
        ("nodes={}", "nodes=false"),
        ("edges={},", ""),
        ("colours={}", "colours=0"),
        ("overrides={},", ""),
        ("level_type='SURVIVAL'", "level_type={}"),
        ("ids={\"A\"}", "ids={false}"),
        ("nodes={}", "nodes={false}"),
        ("edges={}", "edges={false}"),
        ("world_tile_map={GRASS=1}", "world_tile_map=true"),
        ("world_tile_map={GRASS=1}", "world_tile_map={GRASS=65536}"),
        ("world_network={}", "world_network={persistdata=false}"),
        (
            "world_network={}",
            "world_network={},shard_network={persistdata=2}",
        ),
        ("world_network={}", "world_network={},shard_network=false"),
        ("data={teleporter", "data=true,was={teleporter"),
        ("ents=", "ents=false,ignored="),
        ("wormhole={{", "wormhole={true,{"),
        ("wormhole={{", "wormhole={[2]={"),
        ("wormhole={{", "wormhole={[1]={},[1]={"),
    ] {
        let bad = world.replace(from, to);
        assert!(load(&bad).is_err(), "{from} → {to}");
        assert!(
            GeneratedWorld::from_snapshot(bad.as_bytes()).is_err(),
            "{from} → {to}"
        );
    }
    let reverse = world.replace(
        "wormhole={{",
        "wormhole={[2]={data={mod=loadstring('opaque')}},[1]={",
    );
    load(&reverse)?;
    load(&world.replace(
        "world_network={}",
        "world_network=nil,shard_network={persistdata=nil}",
    ))?;
    let old = world
        .replace(",saveversion=5.27", "")
        .replace("overrides={},", "")
        .replace("topology=", "persistdata={},topology=");
    assert_eq!(load(&old)?, None);
    assert!(load(&old.replace("persistdata={},", "")).is_err());
    assert!(load(&old.replace("seed=7", "seed=7,saveversion=1")).is_err());
    assert!(load(&old.replace("nodes={}", "nodes={},overrides=false")).is_err());
    Ok(())
}
