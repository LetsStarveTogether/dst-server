//! Exercise public gameplay methods through the same socket used by an Agent.
use std::time::Duration;

use dst_server::{
    AgentClient, ErrorCode, Outcome,
    client::{
        GentlemanShutdown, RegenerateOptions, Request, RoomReply, ShardResult, SnapshotList,
        StopResult, Target, Vitals,
    },
    config::ClusterSettings,
    runtime::rpc::{self, EventHub, Incoming},
};
use serde_json::json;
use tokio::sync::{mpsc, oneshot};

#[tokio::test]
async fn room_and_shard_controls_preserve_scope_defaults_and_outcomes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("control.sock");
    let (dispatch, mut requests) = mpsc::channel::<Incoming>(4);
    let (shutdown, stop) = oneshot::channel();
    let agent = async {
        while let Some(call) = requests.recv().await {
            let target = call.request.target;
            let caves = Target::Shard("Caves".into());
            let reply = match call.request.request {
                Request::ListPlayers {} if target == Target::Room => RoomReply::Shards(vec![
                    ShardResult {
                        shard: "Master".into(),
                        result: Outcome::Success {
                            value: json!([{"userid":"KU_1","position":{"x":1,"y":0,"z":-2}}]),
                        },
                    },
                    ShardResult {
                        shard: "Caves".into(),
                        result: Outcome::Success { value: json!([]) },
                    },
                ]),
                Request::ListPlayers {} if target == caves => RoomReply::Native(json!([])),
                Request::GetPlayer { .. } if target == caves => RoomReply::Native(json!(null)),
                Request::Inventory { .. } if target == caves => RoomReply::Native(json!(null)),
                Request::Inventory { .. } => RoomReply::Native(json!({
                    "userid": "KU_wrong", "items": [], "equipment": []
                })),
                Request::Snapshots { limit, before } => {
                    match target {
                        Target::Room => assert_eq!((limit, before), (100, None)),
                        _ => {
                            assert_eq!(target, caves);
                            assert_eq!((limit, before), (4, Some(9)));
                        }
                    }
                    RoomReply::Snapshots(SnapshotList {
                        session_id: "SESSION".into(),
                        snapshots: vec![],
                        has_more: false,
                    })
                }
                Request::Announce {
                    message,
                    count,
                    interval,
                } if target == Target::Room => {
                    match message.as_str() {
                        "maintenance" => assert_eq!((count, interval), (1, 30.0)),
                        "repeat" => assert_eq!((count, interval), (3, 1.5)),
                        _ => panic!("unexpected announcement"),
                    }
                    assert_eq!(call.request.timeout, Some(2.5));
                    RoomReply::Bool(true)
                }
                Request::SetVitals {
                    health: Some(0.0), ..
                } if target == caves => RoomReply::Bool(true),
                Request::Regenerate {
                    require_empty: Some(true),
                    seeds,
                    ..
                } if target == Target::Room && seeds.get("Caves") == Some(&0) => {
                    RoomReply::Bool(false)
                }
                Request::GentlemanShutdown {
                    message,
                    interval,
                    delay,
                } => {
                    assert_eq!(message, "Maintenance in {remaining}s");
                    assert_eq!((interval, delay), (10.0, 120.0));
                    RoomReply::Stopped(StopResult {
                        force_requested: false,
                        shards: vec![],
                    })
                }
                Request::EditConfiguration { changes, unset } => {
                    assert!(unset.is_empty());
                    assert_eq!(changes, [("/cluster/settings/pvp".into(), json!(false))]);
                    RoomReply::Configured {
                        changed: vec!["cluster.ini".into()],
                        policy_changed: false,
                    }
                }
                Request::GetVote {} | Request::StartVote { .. } => {
                    RoomReply::Native(json!({"enabled": "false", "current": 42}))
                }
                request => panic!("unexpected {} on {target:?}", request.method()),
            };
            call.reply.send(Ok(reply)).unwrap();
        }
    };
    let exercise = async {
        while !path.exists() {
            tokio::task::yield_now().await;
        }
        let game = AgentClient::connect(&path).await.unwrap();
        let caves = game.shard("Caves");
        let players = game.list_players().await.unwrap();
        assert_eq!(players["Master"][0].position.as_ref().unwrap().z, -2.0);
        assert!(players["Caves"].is_empty());
        assert!(caves.list_players().await.unwrap().is_empty());
        assert!(caves.get_player("KU_1").await.unwrap().is_none());
        assert!(caves.get_inventory("KU_1").await.unwrap().is_none());
        assert_eq!(
            game.get_inventory("KU_1").await.unwrap_err().code,
            ErrorCode::Protocol
        );
        assert_eq!(game.list_snapshots().await.unwrap().session_id, "SESSION");
        let mut custom = game.with_timeout(Duration::from_millis(2500));
        assert!(custom.announce("maintenance").await.unwrap());
        custom.defaults.snapshot_limit = Some(4);
        custom.defaults.announcement_interval = Some(Duration::from_millis(1500));
        custom
            .shard("Caves")
            .list_snapshots_with(None, Some(9))
            .await
            .unwrap();
        assert!(custom.announce_with("repeat", 3, None).await.unwrap());
        assert!(
            caves
                .set_vitals(
                    "KU_1",
                    Vitals {
                        health: Some(0.0),
                        ..Default::default()
                    }
                )
                .await
                .unwrap()
        );
        assert!(
            !game
                .regenerate_with(RegenerateOptions {
                    seeds: [("Caves".into(), 0)].into(),
                    require_empty: Some(true),
                    ..Default::default()
                })
                .await
                .unwrap()
        );
        game.gentleman_shutdown_with(GentlemanShutdown {
            message: Some("Maintenance in {remaining}s".into()),
            ..Default::default()
        })
        .await
        .unwrap();
        let changes = game
            .patch_config(&ClusterSettings {
                pvp: Some(false),
                ..Default::default()
            })
            .await
            .unwrap();
        assert_eq!(changes.changed, [std::path::Path::new("cluster.ini")]);
        let unchanged = game
            .patch_config(&ClusterSettings::default())
            .await
            .unwrap();
        assert!(unchanged.changed.is_empty());
        let invalid = ClusterSettings {
            max_players: Some(0),
            ..Default::default()
        };
        assert_eq!(
            game.patch_config(&invalid).await.unwrap_err().code,
            ErrorCode::Invalid
        );
        assert_eq!(
            game.shard("../bad").get_world().await.unwrap_err().code,
            ErrorCode::Invalid
        );
        assert_eq!(
            caves.give_with("KU_1", "twigs", 65).await.unwrap_err().code,
            ErrorCode::Invalid
        );
        assert_eq!(game.get_vote().await.unwrap_err().code, ErrorCode::Protocol);
        assert_eq!(
            game.start_vote("kick", "KU_1", Some("KU_2"))
                .await
                .unwrap_err()
                .code,
            ErrorCode::Unknown
        );
        game.close().await.unwrap();
        shutdown.send(()).unwrap();
    };
    tokio::task::LocalSet::new()
        .run_until(async {
            tokio::time::timeout(Duration::from_secs(5), async {
                let (server, (), ()) = tokio::join!(
                    rpc::serve(&path, dispatch, EventHub::default(), stop),
                    agent,
                    exercise
                );
                server.unwrap();
            })
            .await
            .unwrap();
        })
        .await;
}
