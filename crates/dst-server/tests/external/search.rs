use super::*;
use dst_server::klei::{LobbyFilter, RoomFilter};

#[tokio::test]
async fn filters_reject_mistakes_before_searching() -> anyhow::Result<()> {
    for value in [
        json!({"host": "KU_HOST"}),
        json!({"lobby": {"min_player": 1}}),
        json!({"min_day": -1}),
        json!({"lobby": {"paused": 0}}),
    ] {
        assert!(serde_json::from_value::<RoomFilter>(value).is_err());
    }
    let client = KleiClient::new_with(KleiConfig {
        access_token: Some("fixture".into()),
        ..Default::default()
    })?;
    for value in [
        json!({"lobby": {"min_players": 2, "max_players": 1}}),
        json!({"lobby": {"tags": ["one,two"]}}),
        json!({"lobby": {"tags": vec!["one"; 65]}}),
        json!({"lobby": {"name_contains": " "}}),
        json!({"min_day": 5, "max_day": 4}),
        json!({"player_name_contains": " "}),
        json!({"player_netid": "x\0y"}),
        json!({"player_prefab": "a".repeat(4097)}),
    ] {
        let filter = serde_json::from_value(value)?;
        let error = client
            .search_rooms_with(SearchOptions {
                filter,
                regions: Some(vec![]),
                ..Default::default()
            })
            .await
            .unwrap_err();
        assert_eq!(error.code, ErrorCode::Invalid);
    }
    Ok(())
}

#[tokio::test]
async fn lobby_and_player_filters_match_unicode_literals() -> anyhow::Result<()> {
    const LITERAL: &str = "ΟΣΑ [.*]";
    const PLAIN: &str = "ΟΣΑ .";
    let server = Server::start(|request| async move {
        if request.method == "GET" {
            let rows =
                [("hit", LITERAL), ("renamed", LITERAL), ("plain", PLAIN)].map(|(id, name)| {
                    let mut row = lobby_row(id);
                    row["name"] = json!(name);
                    row
                });
            return Response::json(json!({"GET": rows}));
        }
        let payload: Value = serde_json::from_slice(&request.body).unwrap();
        let id = payload["query"]["__rowId"].as_str().unwrap();
        let mut row = room_row(id);
        let name = if id == "hit" { LITERAL } else { PLAIN };
        row["name"] = json!(name);
        row["connected"] = json!(1);
        row["players"] = json!([{
            "name": name, "netid": "one", "prefab": "wilson", "colour": "red", "eventlevel": 1
        }]);
        Response::json(json!({"GET": [row]}))
    })
    .await?;
    let client = KleiClient::new_with(server.config())?;
    for (lobby, player, matched, unmatched) in [
        ("ΟΣ", "ος", 3, 0),
        ("ος", "ΟΣ", 3, 0),
        ("[.*]", "ΟΣ", 1, 1),
        ("ΟΣ", "[.*]", 1, 2),
    ] {
        let filter = serde_json::from_value(json!({
            "lobby": {"name_contains": lobby}, "player_name_contains": player
        }))?;
        let result = client
            .search_rooms_with(SearchOptions {
                filter,
                regions: Some(vec![Region::UsEast]),
                platforms: Some(vec![Platform::Steam]),
                ..Default::default()
            })
            .await?;
        assert_eq!(result.rooms.len(), matched, "{lobby} {player}");
        assert_eq!(result.rooms[0].lobby.row_id, "hit");
        assert_eq!(result.unmatched.len(), unmatched, "{lobby} {player}");
    }
    Ok(())
}

#[tokio::test]
async fn lobby_search_counts_each_matching_row_once_per_region() -> anyhow::Result<()> {
    let requests = Arc::new(AtomicUsize::new(0));
    let server = Server::start({
        let requests = requests.clone();
        move |request| {
            requests.fetch_add(1, Ordering::SeqCst);
            async move {
                let mut row = lobby_row("same");
                row["name"] = json!("DST CLÜSTER");
                row["tags"] = json!("modded, 合作, PvE");
                row["mode"] = json!("custom");
                if request.path.ends_with("-Rail") {
                    row["connected"] = json!(1);
                    return Response::json(json!({"GET": [row]}));
                }
                if request.path == "/eu-central-1-Steam" {
                    row["connected"] = json!(0);
                    return Response::json(json!({"GET": [row]}));
                }
                let mut partial = row.clone();
                partial["__rowId"] = json!("partial");
                partial["tags"] = json!("合作,PvEvP");
                let mut over = row.clone();
                over["__rowId"] = json!("over");
                over["maxconnections"] = json!(2);
                Response::json(json!({"GET": [partial, over, row, null]}))
            }
        }
    })
    .await?;
    let client = KleiClient::new_with(KleiConfig {
        access_token: None,
        ..server.config()
    })?;
    let filter: LobbyFilter = serde_json::from_value(json!({
        "host": "KU_HOST", "name_contains": "clüst", "tags": ["PvE", "合作"],
        "min_players": 0, "max_players": 3, "min_free_slots": 3,
        "password": false, "paused": false, "dedicated": true, "mods": true, "pvp": false,
        "allow_new_players": true, "clan_only": false, "client_hosted": false, "lan_only": false,
        "season": "dry", "mode": "custom", "intent": "social", "build": 736959
    }))?;
    let result = client
        .search_lobbies_with(SearchOptions {
            regions: Some(vec![Region::UsEast, Region::EuCentral, Region::UsEast]),
            platforms: Some(vec![Platform::Steam, Platform::Rail, Platform::Steam]),
            filter: filter.clone(),
            ..Default::default()
        })
        .await?;
    assert_eq!(requests.load(Ordering::SeqCst), 4);
    assert!(result.lobby_errors.is_empty());
    assert_eq!(
        result
            .lobbies
            .iter()
            .map(|row| (row.region, row.connected))
            .collect::<Vec<_>>(),
        [(Region::UsEast, 3), (Region::EuCentral, 0)]
    );
    assert_eq!(result.summary.matched, 2);
    assert_eq!(result.summary.active, 1);
    assert_eq!(result.summary.players, 3);
    assert_eq!(result.summary.capacity, 12);
    assert_eq!(result.summary.invalid_lobbies, 1);
    assert!(result.summary.incomplete);
    let raw = client
        .get_lobbies_with(SearchOptions {
            regions: Some(vec![Region::UsEast, Region::UsEast]),
            platforms: Some(vec![Platform::Steam]),
            ..Default::default()
        })
        .await?;
    assert_eq!(raw.len(), 2);
    assert_eq!(raw[0], raw[1]);
    let empty = client
        .search_lobbies_with(SearchOptions {
            regions: Some(vec![Region::EuCentral]),
            platforms: Some(vec![Platform::Steam]),
            filter: LobbyFilter {
                min_players: Some(1),
                ..filter
            },
            ..Default::default()
        })
        .await?;
    assert_eq!(empty.summary, Default::default());
    Ok(())
}

#[tokio::test]
async fn malformed_lobbies_only_affect_searches_that_could_match() -> anyhow::Result<()> {
    let server = Server::start(|request| async move {
        if request.method == "POST" {
            return Response::json(json!({"GET": [room_row("hit")]}));
        }
        let mut missing_fo = lobby_row("missing-fo");
        missing_fo["host"] = json!("KU_OTHER");
        missing_fo.as_object_mut().unwrap().remove("fo");
        let mut bad_id = lobby_row("");
        bad_id["host"] = json!("KU_OTHER");
        Response::json(json!({"GET": [missing_fo, lobby_row("hit"), bad_id]}))
    })
    .await?;
    let client = KleiClient::new_with(KleiConfig {
        regions: vec![Region::ApSoutheast],
        platforms: vec![Platform::Steam],
        ..server.config()
    })?;
    let raw = client
        .get_lobby(Region::ApSoutheast, Platform::Steam)
        .await?;
    assert_eq!(raw.invalid, 2);
    assert_eq!(raw.rows.len(), 1);
    let filter: RoomFilter = serde_json::from_value(json!({"lobby": {"host": "KU_HOST"}}))?;
    let lobbies = client
        .search_lobbies_with(SearchOptions {
            filter: filter.lobby.clone(),
            ..Default::default()
        })
        .await?;
    assert_eq!(lobbies.summary.matched, 1);
    assert_eq!(lobbies.summary.invalid_lobbies, 0);
    assert!(!lobbies.summary.incomplete);
    let rooms = client
        .search_rooms_with(SearchOptions {
            filter,
            ..Default::default()
        })
        .await?;
    assert_eq!(rooms.rooms[0].lobby.row_id, "hit");
    assert_eq!(rooms.summary, lobbies.summary);

    for host in [None, Some("KU_OTHER".into())] {
        let filter = LobbyFilter {
            host,
            ..Default::default()
        };
        let result = client
            .search_lobbies_with(SearchOptions {
                filter,
                ..Default::default()
            })
            .await?;
        assert_eq!(result.summary.invalid_lobbies, 2);
        assert!(result.summary.incomplete);
    }
    Ok(())
}

#[tokio::test]
async fn unreadable_owners_and_failed_regions_cannot_rule_out_matches() -> anyhow::Result<()> {
    let server = Server::start(|request| async move {
        if request.path == "/ap-east-1-Rail" {
            let mut ownerless = lobby_row("missing");
            ownerless.as_object_mut().unwrap().remove("host");
            let mut blank = lobby_row("blank");
            blank["host"] = json!(" ");
            return Response::json(json!({"GET": [ownerless, blank, {"host":42}]}));
        }
        Response {
            status: 503,
            ..Response::json(Value::Null)
        }
    })
    .await?;
    let client = KleiClient::new_with(KleiConfig {
        platforms: vec![Platform::Steam],
        ..server.config()
    })?;
    let lobbies = client.search_lobbies().await?;
    let rooms = client.search_rooms().await?;
    assert_eq!(lobbies.lobby_errors, rooms.lobby_errors);
    assert_eq!(lobbies.summary, rooms.summary);
    assert!(rooms.summary.incomplete);
    assert_eq!(rooms.summary.matched, 0);
    assert_eq!(rooms.lobby_errors.len(), 4);
    for (failure, region) in rooms.lobby_errors.iter().zip(Region::ALL) {
        assert_eq!(failure.query.region, region);
        assert_eq!(failure.error.details()["status"], 503);
    }
    let result = client
        .search_lobbies_with(SearchOptions {
            filter: LobbyFilter {
                host: Some("KU_HOST".into()),
                ..Default::default()
            },
            platforms: Some(vec![Platform::Rail]),
            regions: Some(vec![Region::ApEast]),
            ..Default::default()
        })
        .await?;
    assert!(result.lobby_errors.is_empty());
    assert_eq!(result.summary.invalid_lobbies, 3);
    assert!(result.summary.incomplete);
    Ok(())
}

#[tokio::test]
async fn room_search_rechecks_candidates_and_explains_omissions() -> anyhow::Result<()> {
    let details = Arc::new(AtomicUsize::new(0));
    let server = Server::start({
        let details = details.clone();
        move |request| {
            let details = details.clone();
            async move {
                if request.path == "/eu-central-1-Steam" {
                    return Response { status: 503, ..Response::json(Value::Null) };
                }
                if request.method == "GET" {
                    let mut excluded = lobby_row("excluded");
                    excluded["host"] = json!("KU_OTHER");
                    let mut rows = vec![excluded];
                    rows.extend(["hit", "gone", "failed", "hit", "changed", "split", "late", "unknown"]
                        .map(lobby_row));
                    return Response::json(json!({"GET": rows}));
                }
                details.fetch_add(1, Ordering::SeqCst);
                let payload: Value = serde_json::from_slice(&request.body).unwrap();
                let id = payload["query"]["__rowId"].as_str().unwrap();
                let mut row = room_row(id);
                row["data"] = json!("day=9");
                match id {
                    "hit" => row["connected"] = json!(4),
                    "gone" => return Response::json(json!({"GET": []})),
                    "failed" => return Response { status: 502, ..Response::json(Value::Null) },
                    "changed" => row["host"] = json!("KU_OTHER"),
                    "split" => {
                        row["connected"] = json!(2);
                        row["players"] = json!([
                            {"name":"Hero","netid":"other","prefab":"wilson","colour":"red","eventlevel":1},
                            {"name":"Other","netid":"76561198000000002","prefab":"workshop-123-character","colour":"blue","eventlevel":1}
                        ]);
                    }
                    "late" => {
                        row["players"] = json!([]);
                        row["data"] = json!("day=10");
                    }
                    "unknown" => row["data"] = Value::Null,
                    _ => unreachable!(),
                }
                Response::json(json!({"GET": [row]}))
            }
        }
    }).await?;
    let client = KleiClient::new_with(server.config())?;
    let filter = serde_json::from_value(json!({
        "lobby": {"host":"KU_HOST"}, "min_day": 9, "max_day": 9,
        "player_name_contains":"hERO", "player_netid":"76561198000000002",
        "player_prefab":"workshop-123-character"
    }))?;
    let result = client
        .search_rooms_with(SearchOptions {
            filter,
            regions: Some(vec![Region::UsEast, Region::EuCentral]),
            platforms: Some(vec![Platform::Steam]),
            ..Default::default()
        })
        .await?;
    assert_eq!(details.load(Ordering::SeqCst), 7);
    assert_eq!(result.rooms[0].lobby.row_id, "hit");
    assert_eq!(result.summary.matched, 1);
    assert_eq!(result.summary.players, 4);
    assert_eq!(result.summary.capacity, 6);
    assert!(result.summary.incomplete);
    assert_eq!(result.lobby_errors[0].query.region, Region::EuCentral);
    assert_eq!(result.lobby_errors[0].error.details()["status"], 503);
    assert_eq!(result.room_errors[0].query.row_id(), "failed");
    assert_eq!(result.room_errors[0].error.details()["status"], 502);
    assert_eq!(result.missing[0].row_id(), "gone");
    assert_eq!(result.unknown_day[0].row_id(), "unknown");
    assert!(result.unknown_players.is_empty());
    assert_eq!(
        result
            .unmatched
            .iter()
            .map(RoomQuery::row_id)
            .collect::<Vec<_>>(),
        ["changed", "split", "late"]
    );
    Ok(())
}

#[tokio::test]
async fn partial_rosters_only_make_unsatisfied_player_filters_incomplete() -> anyhow::Result<()> {
    let server = Server::start(|request| async move {
        let row = if request.method == "GET" {
            lobby_row("partial")
        } else {
            room_row("partial")
        };
        Response::json(json!({"GET": [row]}))
    })
    .await?;
    let client = KleiClient::new_with(server.config())?;
    for name in [None, Some("Hero"), Some("Absent")] {
        let filter = RoomFilter {
            player_name_contains: name.map(str::to_owned),
            ..Default::default()
        };
        let result = client
            .search_rooms_with(SearchOptions {
                filter,
                regions: Some(vec![Region::UsEast]),
                platforms: Some(vec![Platform::Steam]),
                ..Default::default()
            })
            .await?;
        assert!(result.unmatched.is_empty());
        if name == Some("Absent") {
            assert!(result.summary.incomplete);
            assert!(result.rooms.is_empty());
            assert_eq!(result.unknown_players[0].row_id(), "partial");
        } else {
            assert!(!result.summary.incomplete);
            assert!(result.unknown_players.is_empty());
            assert_eq!(result.rooms[0].lobby.row_id, "partial");
        }
    }
    Ok(())
}
