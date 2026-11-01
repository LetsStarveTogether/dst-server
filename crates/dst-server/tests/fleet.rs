//! Exercise cancellation across a Host batch with real Agent sockets.

use std::{fs, time::Duration};

use dst_server::{
    management::BatchOptions,
    rooms,
    runtime::files::AGENT_SOCKET,
    runtime::host::{Host, HostOperation, HostReply},
    runtime::model::{Error, ErrorCode, Request},
    runtime::room::RoomReply,
    runtime::rpc::{self, EventHub},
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
                let mut room = rooms::Catalog::lst()
                    .fleet_room(number, Some("fixture-token"), Some("fixture-key"))
                    .unwrap();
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
            let options = BatchOptions {
                concurrency: Some(8),
                stop_on_error: Some(false),
                ..Default::default()
            };
            let mut batch = Box::pin(host.batch_with(&numbers, &save, options));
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

            let (results, ()) = tokio::join!(host.batch_with(&numbers, &save, options), async {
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

#[test]
fn cli_preserves_explicit_order_stops_by_default_and_finishes_published_units() {
    use serde_json::{Value, json};
    use std::process::Command;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let trace = root.join("calls");
    script::write_executable(
        &root.join("systemctl"),
        r#"#!/bin/sh
echo "$*" >> calls
case "$*" in
    *show*) printf 'LoadState=loaded\nActiveState=inactive\nJob=0\nResult=success\n';;
    *restart*dst-009.service) test ! -f reject;;
esac
"#,
    );
    fs::write(
        root.join("catalog.json"),
        r#"{"templates":[{"name":"demo","parts":["FOREST"],"rooms":[[7,9]]}]}"#,
    )
    .unwrap();
    fs::write(root.join("token"), "fixture-token").unwrap();
    let cli = |arguments: &[&str], success: bool| -> Value {
        let output = Command::new(env!("CARGO_BIN_EXE_dst-server"))
            .current_dir(root)
            .args(["--json", "host", "--root"])
            .arg(root.join("rooms"))
            .arg("--quadlet-dir")
            .arg(root.join("units"))
            .arg("--systemctl")
            .arg(root.join("systemctl"))
            .args(arguments)
            .output()
            .unwrap();
        assert_eq!(output.status.success(), success, "{output:?}");
        let text = if output.stdout.is_empty() {
            &output.stderr
        } else {
            &output.stdout
        };
        serde_json::from_slice(text).unwrap_or_else(|_| panic!("{output:?}"))
    };
    let provision = |rooms, ok| {
        cli(
            &[
                "fleet",
                "--catalog",
                "catalog.json",
                "--token-file",
                "token",
                "--room",
                rooms,
            ],
            ok,
        )
    };
    provision("8", true);
    fs::write(&trace, "").unwrap();
    let rows = provision("7-9", false);
    assert_eq!(rows[0]["result"]["value"]["number"], 7);
    assert_eq!(rows[1]["state"], "failed");
    assert_eq!(rows[1]["submitted"], false);
    assert_eq!(rows[2]["state"], "not_started");
    assert_eq!(rows[2]["submitted"], false);
    assert!(!root.join("rooms/009").exists());
    assert_eq!(
        fs::read_to_string(&trace)
            .unwrap()
            .matches("daemon-reload")
            .count(),
        1
    );

    provision("9", true);
    fs::write(&trace, "").unwrap();
    let request = ["restart", "--no-wait", "--room", "9,7"];
    cli(&["restart", "--room", "9,7-9"], false);
    cli(&["restart", "--room", "9,7", "--concurrency", "0"], false);
    let expired = cli(&["restart", "7", "--batch-timeout", "0"], false);
    assert_eq!(expired[0]["state"], "not_started");
    assert!(fs::read_to_string(&trace).unwrap().is_empty());

    let results = cli(&request, true);
    assert_eq!(
        json!([results[0]["number"], results[1]["number"]]),
        json!([9, 7])
    );
    let calls = fs::read_to_string(&trace).unwrap();
    let mut restarts = calls.lines().filter(|line| line.contains("restart"));
    assert!(restarts.next().unwrap().ends_with("dst-009.service"));
    assert!(restarts.next().unwrap().ends_with("dst-007.service"));
    assert!(restarts.next().is_none());

    fs::write(root.join("reject"), "").unwrap();
    let rows = cli(&request, false);
    assert_eq!(rows[0]["state"], "failed");
    assert_eq!(rows[0]["submitted"], false);
    assert_eq!(rows[1]["state"], "not_started");
    let continued = cli(
        &[
            "restart",
            "--no-wait",
            "--room",
            "9,7",
            "--stop-on-error",
            "false",
        ],
        false,
    );
    assert_eq!(continued[1]["state"], "done");
}
