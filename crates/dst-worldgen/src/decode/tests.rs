use std::collections::BTreeSet;

use super::*;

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
    let stale_link = |s: &str| s.replace("extra={", r#"extra={session="\05440F57902C957C7B","#);
    let diff = compare_generated(
        stale_link(original).as_bytes(),
        stale_link(&rerun).as_bytes(),
    )
    .unwrap();
    assert_eq!(diff.sections, ["meta"]);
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
        rerun.replace(r#"extra={[3]="sparse"}"#, "extra=os.time()"),
    ] {
        assert!(compare_generated(invalid.as_bytes(), invalid.as_bytes()).is_err());
    }
}
