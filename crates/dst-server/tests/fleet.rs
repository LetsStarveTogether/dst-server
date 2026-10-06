//! Exercise cancellation across a Host batch with real Agent sockets.

use std::{fs, time::Duration};

use dst_server::{
    files::AGENT_SOCKET,
    host::{Host, HostOperation, HostReply},
    model::{Error, ErrorCode, Request},
    room::RoomReply,
    rooms,
    rpc::{self, EventHub},
};
use tokio::{
    sync::{mpsc, oneshot},
    task::{LocalSet, spawn_local},
    time::timeout,
};

#[path = "fixtures/script.rs"]
mod script;

#[tokio::test]
async fn cancelling_a_batch_leaves_accepted_saves_with_the_agents() {
    LocalSet::new()
        .run_until(async {
            let temporary = tempfile::tempdir().unwrap();
            let directory = temporary.path();
            let mut host = Host::new(directory.join("rooms"), directory.join("units"));
            host.systemd.executable = directory.join("systemctl");
            script::write_executable(
                &host.systemd.executable,
                include_str!("fixtures/fleet_systemctl.py"),
            );
            fs::write(
                directory.join("systemd-counts.json"),
                r#"{"active":0,"peak":0,"started":0,"finished":0}"#,
            )
            .unwrap();

            // One room must remain queued behind the eight in-flight calls.
            let numbers = [20, 1, 42, 3, 4, 5, 6, 7, 8];
            let definitions = numbers.map(|number| {
                let mut room =
                    rooms::fleet_room(number, "fixture-token", Some("fixture-key")).unwrap();
                room.deployment.ports.clear();
                room
            });
            for outcome in host.provision(&definitions).await.unwrap() {
                outcome.result.unwrap();
            }

            let mut servers = Vec::new();
            let mut agents = Vec::new();
            for number in numbers {
                let path = host.rooms.path(number).unwrap().join(AGENT_SOCKET);
                let socket = path.clone();
                let (dispatch, incoming) = mpsc::channel(2);
                let (shutdown, stop) = oneshot::channel();
                let server = spawn_local(async move {
                    rpc::serve(&socket, dispatch, EventHub::default(), stop).await
                });
                servers.push((path, shutdown, server));
                agents.push(incoming);
            }
            timeout(Duration::from_secs(3), async {
                while !servers.iter().all(|(path, ..)| path.exists()) {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .unwrap();

            let save = HostOperation::Call {
                request: Request::Save {},
            };
            let mut batch = Box::pin(host.batch(&numbers, &save));
            let accepted = tokio::select! {
                result = &mut batch => panic!("blocked saves completed: {result:?}"),
                ready = timeout(Duration::from_secs(3), async {
                    let mut pending = Vec::new();
                    for agent in &mut agents[..8] {
                        pending.push(agent.recv().await.unwrap());
                    }
                    pending
                }) => ready.unwrap(),
            };
            drop(batch);
            for message in accepted {
                assert!(matches!(message.request.request, Request::Save {}));
                let _ = message.reply.send(Ok(RoomReply::Bool(true)));
            }

            let (results, ()) = tokio::join!(host.batch(&numbers, &save), async {
                for (number, agent) in numbers.into_iter().zip(&mut agents) {
                    let message = agent.recv().await.unwrap();
                    let result = if number == 42 {
                        Err(Error::new(ErrorCode::NotReady, "room unavailable"))
                    } else {
                        Ok(RoomReply::Bool(true))
                    };
                    message.reply.send(result).unwrap();
                }
            });
            let results = results.unwrap();
            assert!(results.iter().map(|row| row.number).eq(numbers));
            for row in results {
                if row.number == 42 {
                    assert_eq!(row.result.unwrap_err().code, ErrorCode::NotReady);
                } else {
                    assert!(matches!(
                        row.result,
                        Ok(HostReply::Call(RoomReply::Bool(true)))
                    ));
                }
            }
            for ((path, stop, server), mut agent) in servers.into_iter().zip(agents) {
                stop.send(()).unwrap();
                server.await.unwrap().unwrap();
                assert!(!path.exists());
                assert!(agent.recv().await.is_none(), "unexpected extra save");
            }
        })
        .await;
}
