use super::*;
use dst_server::external::{LobbyFilter, RoomFilter};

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
    let client = KleiClient::new(KleiConfig {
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
        let error = client.search_rooms(&[], &[], &filter).await.unwrap_err();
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
    let client = KleiClient::new(server.config())?;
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
            .search_rooms(&[Region::UsEast], &[Platform::Steam], &filter)
            .await?;
        assert_eq!(result.rooms.len(), matched, "{filter:?}");
        assert_eq!(result.rooms[0].lobby.row_id, "hit");
        assert_eq!(result.unmatched.len(), unmatched, "{filter:?}");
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
    let client = KleiClient::new(KleiConfig {
        access_token: None,
        ..server.config()
    })?;
    let filter: LobbyFilter = serde_json::from_value(json!({
        "host": "KU_HOST", "name_contains": "clüst", "tags": ["PvE", "合作"],
        "min_players": 0, "max_players": 3, "min_free_slots": 3,
        "password": false, "paused": false, "dedicated": true, "mods": true, "pvp": false,
        "allow_new_players": true, "clan_only": false, "client_hosted": false, "lan_only": false,
        "season": "dry", "mode": "custom", "intent": "social", "version": 736959
    }))?;
    let result = client
        .search_lobbies(
            &[Region::UsEast, Region::EuCentral, Region::UsEast],
            &[Platform::Steam, Platform::Rail, Platform::Steam],
            &filter,
        )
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
    let empty = client
        .search_lobbies(
            &[Region::EuCentral],
            &[Platform::Steam],
            &LobbyFilter {
                min_players: Some(1),
                ..filter
            },
        )
        .await?;
    assert_eq!(empty.summary, Default::default());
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
    let client = KleiClient::new(server.config())?;
    let filter = serde_json::from_value(json!({
        "lobby": {"host":"KU_HOST"}, "min_day": 9, "max_day": 9,
        "player_name_contains":"hERO", "player_netid":"76561198000000002",
        "player_prefab":"workshop-123-character"
    }))?;
    let result = client
        .search_rooms(
            &[Region::UsEast, Region::EuCentral],
            &[Platform::Steam],
            &filter,
        )
        .await?;
    assert_eq!(details.load(Ordering::SeqCst), 7);
    assert_eq!(result.rooms[0].lobby.row_id, "hit");
    assert_eq!(result.summary.matched, 1);
    assert_eq!(result.summary.players, 4);
    assert_eq!(result.summary.capacity, 6);
    assert!(result.summary.incomplete);
    assert_eq!(result.lobby_errors[0].query.region, Region::EuCentral);
    assert_eq!(result.lobby_errors[0].error.details()["status"], 503);
    assert_eq!(result.room_errors[0].query.row_id, "failed");
    assert_eq!(result.room_errors[0].error.details()["status"], 502);
    assert_eq!(result.missing[0].row_id, "gone");
    assert_eq!(result.unknown_day[0].row_id, "unknown");
    assert!(result.unknown_players.is_empty());
    assert_eq!(
        result
            .unmatched
            .iter()
            .map(|q| q.row_id.as_str())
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
    let client = KleiClient::new(server.config())?;
    for name in [None, Some("Hero"), Some("Absent")] {
        let filter = RoomFilter {
            player_name_contains: name.map(str::to_owned),
            ..Default::default()
        };
        let result = client
            .search_rooms(&[Region::UsEast], &[Platform::Steam], &filter)
            .await?;
        assert!(result.unmatched.is_empty());
        if name == Some("Absent") {
            assert!(result.summary.incomplete);
            assert!(result.rooms.is_empty());
            assert_eq!(result.unknown_players[0].row_id, "partial");
        } else {
            assert!(!result.summary.incomplete);
            assert!(result.unknown_players.is_empty());
            assert_eq!(result.rooms[0].lobby.row_id, "partial");
        }
    }
    Ok(())
}
