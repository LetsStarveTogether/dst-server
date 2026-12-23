//! Local transport fixture for Python cancellation and interpreter lifecycle checks.
use dst_server::{
    ClusterConfig, Outcome,
    runtime::model::{PlayerLocation, PlayerState, Request, SessionIdentity, ShardResult, Target},
    runtime::room::{RoomConfiguration, RoomReply},
    runtime::rpc::{self, EventHub, Incoming, StreamKind},
};
use serde_json::json;
use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};
use tokio::sync::{Notify, mpsc, oneshot};

#[tokio::main(flavor = "current_thread")]
async fn main() -> anyhow::Result<()> {
    let socket = PathBuf::from(std::env::args_os().nth(1).expect("socket path"));
    tokio::task::LocalSet::new()
        .run_until(async move {
            let (dispatch, mut incoming) = mpsc::channel::<Incoming>(64);
            let (shutdown, stop) = oneshot::channel();
            let accepted = Arc::new(AtomicU64::new(0));
            let completed = Arc::new(AtomicU64::new(0));
            let release = Arc::new(Notify::new());
            let hub = EventHub::default();
            let events = hub.clone();
            tokio::spawn(async move {
                let mut cluster = ClusterConfig::default().validated().unwrap();
                while let Some(call) = incoming.recv().await {
                    if let Request::Configure { configuration, .. } = &call.request.request {
                        cluster = configuration.validated().unwrap();
                    }
                    let cluster = cluster.clone();
                    let accepted = accepted.clone();
                    let completed = completed.clone();
                    let release = release.clone();
                    let events = events.clone();
                    tokio::spawn(async move {
                        let request = call.request.request;
                        let reply = match &request {
                            Request::Save {} => {
                                accepted.fetch_add(1, Ordering::SeqCst);
                                release.notified().await;
                                completed.fetch_add(1, Ordering::SeqCst);
                                RoomReply::Bool(true)
                            }
                            Request::Announce { .. } => {
                                // The test releases accepted saves after disconnecting their caller.
                                release.notify_one();
                                RoomReply::Bool(true)
                            }
                            Request::Configure { .. } | Request::EditConfiguration { .. } => {
                                RoomReply::Configured { changed: Vec::new(), policy_changed: false }
                            }
                            Request::ReadConfiguration {} => RoomReply::Configuration(Box::new(
                                RoomConfiguration { cluster, policy: Default::default(), template: None }
                            )),
                            Request::StartVote { target_userid: None, .. } => {
                                RoomReply::Native(json!({"enabled": false}))
                            }
                            Request::GetVote {} | Request::StartVote { .. } => {
                                RoomReply::Native(json!({"enabled":"false", "current":42, "extension":7}))
                            }
                            Request::ListPlayers {} => match call.request.target {
                                Target::Room => RoomReply::Shards(vec![ShardResult {
                                    shard: "Caves".into(),
                                    result: Outcome::Success {
                                        value: json!([{"userid":"KU_1", "position":{"x":1,"y":2,"z":3}}]),
                                    },
                                }]),
                                Target::Shard(_) => RoomReply::Native(json!([{"userid":"KU_1","admin":"false"}])),
                            },
                            Request::GetPlayer { userid } => {
                                let player = json!({
                                    "userid": userid,
                                    "vitals": {"health": {"current": 71, "maximum": 150}},
                                    "state": {
                                        "followers": [{"prefab": "pigman", "guid": 42}],
                                        "follower_count": 1, "activated_skills": [], "mod_extra": true
                                    }
                                });
                                match call.request.target {
                                    Target::Room => RoomReply::Player(Box::new(PlayerLocation {
                                        userid: userid.clone(),
                                        shard: Some("Caves".into()),
                                        identity: Some(SessionIdentity {
                                            session_id: "SESSION".into(),
                                            process_id: "fixture".into(),
                                            generation: 1,
                                        }),
                                        state: PlayerState::Active,
                                        player,
                                    })),
                                    Target::Shard(_) => RoomReply::Native(player),
                                }
                            }
                            Request::Regenerate { .. } | Request::RegenerateShard { .. } => RoomReply::Done,
                            Request::Runtime {} => RoomReply::Native(json!({
                                "session_id": "SESSION",
                                "snapshot": 12,
                                "shard_id": "1",
                                "is_master_shard": true,
                                "is_cave": false,
                                "build_version": "768999",
                                "save_version": 5.27,
                                "generated_on_save_version": 5.26,
                                "seed": 12346,
                                "seeded_regeneration": true,
                                "level_id": "SURVIVAL_TOGETHER",
                                "branch": "release",
                                "app_version": "1",
                                "accepted": accepted.load(Ordering::SeqCst),
                                "completed": completed.load(Ordering::SeqCst),
                                "exact": 9_007_199_254_740_993_u64,
                                "unsigned": u64::MAX,
                                "huge": "1267650600228229401496703205376".parse::<serde_json::Number>().unwrap(),
                                "nested": [null, false, 0, "", {"float": 0.25}],
                            })),
                            _ => panic!("unexpected fixture request: {}", request.method()),
                        };
                        if let Request::EditConfiguration { changes, .. } = &request
                            && let [(path, batch)] = changes.as_slice()
                            && path == "/cluster/publish"
                        {
                            for kind in [StreamKind::Events, StreamKind::Lifecycle] {
                                if let Some(records) = batch[kind.as_str()].as_array() {
                                    for record in records {
                                        events.publish(kind, record);
                                    }
                                }
                            }
                        } else if let RoomReply::Native(report) = &reply {
                            events.publish(StreamKind::Events, report);
                        } else {
                            events.publish(StreamKind::Events, &json!(request));
                        }
                        let _ = call.reply.send(Ok(reply));
                    });
                }
            });
            tokio::spawn(async move {
                let _ = tokio::signal::ctrl_c().await;
                let _ = shutdown.send(());
            });
            rpc::serve(&socket, dispatch, hub, stop).await
        })
        .await?;
    Ok(())
}
