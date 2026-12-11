use super::HostOperation::{Restart, Start, Stop};
use super::*;
use crate::{policy::PolicyState, test_support::write_executable};
use chrono::Timelike;
use serde_json::json;
use std::collections::BTreeMap;

const WAIT: LifecycleOptions = LifecycleOptions {
    wait: true,
    timeout: 2.0,
};
const NO_WAIT: LifecycleOptions = LifecycleOptions {
    wait: false,
    ..WAIT
};

fn empty_host() -> (tempfile::TempDir, Host) {
    let temporary = tempfile::tempdir().unwrap();
    let script = temporary.path().join("systemctl");
    write_executable(
        &script,
        "#!/bin/sh\ncase \"$*\" in *show*) printf 'Id=dst-001.service\\nLoadState=loaded\\nActiveState=inactive\\nSubState=dead\\nJob=0\\nResult=success\\n';; esac\n",
    );
    let mut host = Host::new(
        temporary.path().join("rooms"),
        temporary.path().join("units"),
    );
    host.systemd.executable = script;
    (temporary, host)
}

async fn offline_host() -> (tempfile::TempDir, Host) {
    let (temporary, host) = empty_host();
    let cluster = crate::rooms::Catalog::lst()
        .validated_template("pure_survival", 1, Some("token"), None, None)
        .unwrap();
    host.create(&Room::new(1, cluster).unwrap()).await.unwrap();
    (temporary, host)
}

fn trace_jobs(host: &Host) {
    write_executable(
        &host.systemd.executable,
        r#"#!/bin/sh
base=${0%/*}
read -r mode < "$base/mode"
for action in "$@"; do
    case "$action" in daemon-reload|show|start|stop|restart) break;; esac
done
echo "$action" >> "$base/calls"
case "$action" in restart|stop) : > "$base/submitted";; esac
if [ "$action:$mode" = show:missing-reply ] && [ -f "$base/submitted" ]; then
    echo 'system manager unavailable' >&2
    exit 1
fi
if [ "$action" = show ] && [ -f "$base/submitted" ]; then
    case "$mode" in
        signal-wait) kill -TERM "$$";;
        exiting) echo stopped > "$base/mode"
            printf 'LoadState=loaded\nActiveState=deactivating\nJob=0\nResult=success\n'; exit 0;;
        stopped) echo 'LoadState=loaded
ActiveState=inactive
Job=0
Result=success'; exit 0;;
        failed) echo 'LoadState=loaded
ActiveState=failed
Job=0
Result=exit-code
ExecMainCode=1
ExecMainStatus=78'; exit 0;;
    esac
fi
case "$action:$mode" in
    show:signal-prepare|show:not-found)
        printf 'LoadState=not-found\nActiveState=inactive\n'
        if [ "$mode" = signal-prepare ]; then kill -TERM "$$"; fi
        exit 4;;
    restart:signal-submit) kill -TERM "$$";;
    daemon-reload:prepare|restart:submit) exec sleep 30;;
    restart:reject|daemon-reload:reject-reload) echo 'fixture rejected job' >&2; exit 1;;
    show:queued-restart) printf 'LoadState=loaded\nActiveState=active\nJob=42\n';;
    show:activating|show:deactivating) printf 'LoadState=loaded\nActiveState=%s\nJob=0\n' "$mode";;
    show:*) echo 'LoadState=loaded
ActiveState=active
SubState=running
Job=0
Result=success';;
esac
"#,
    );
}

#[tokio::test]
async fn signalled_systemctl_reports_the_last_confirmed_job_stage() {
    let (temporary, host) = offline_host().await;
    trace_jobs(&host);
    let mode = temporary.path().join("mode");
    std::fs::write(&mode, "not-found").unwrap();
    let missing = host.systemd.status("missing.service").await.unwrap();
    assert_eq!(missing.load, "not-found");

    for (stage, code, submitted) in [
        ("prepare", ErrorCode::Transport, Some(false)),
        ("submit", ErrorCode::Unknown, None),
        ("wait", ErrorCode::Unknown, Some(true)),
    ] {
        std::fs::write(&mode, format!("signal-{stage}")).unwrap();
        let error = host.operate(1, &Restart(WAIT)).await.unwrap_err();
        let error = error.downcast_ref::<model::Error>().unwrap();
        assert!(error.message.contains("signal 15"), "{error}");
        assert_eq!(error.code, code);
        let details = error.public().unwrap();
        assert_eq!(details.stage.as_deref(), Some(stage));
        assert_eq!(details.submitted, submitted);
        if stage != "prepare" {
            std::fs::remove_file(temporary.path().join("submitted")).unwrap();
        }
    }
}

#[tokio::test]
async fn systemd_stops_and_reaps_a_command_exceeding_the_combined_output_limit() {
    let (temporary, mut host) = offline_host().await;
    host.systemd.command_timeout = Duration::from_secs(2);
    write_executable(
        &host.systemd.executable,
        r#"#!/bin/sh
head -c 524288 /dev/zero
head -c 524288 /dev/zero >&2
if [ "$2" = --no-block ]; then
    echo "$$" > "${0%/*}/pid"
    printf x >&2
    exec sleep 30
fi
"#,
    );
    host.systemd.reload().await.unwrap();
    let error = host
        .operate(
            1,
            &Stop(LifecycleOptions {
                timeout: 5.0,
                ..NO_WAIT
            }),
        )
        .await
        .unwrap_err();
    let error = error.downcast_ref::<model::Error>().unwrap();
    assert!(
        error.message.contains("systemd output exceeded limit"),
        "{error}"
    );
    assert_eq!(error.code, ErrorCode::Unknown);
    assert_eq!(error.public().unwrap().stage.as_deref(), Some("submit"));
    let pid = std::fs::read_to_string(temporary.path().join("pid")).unwrap();
    assert!(!std::path::Path::new(&format!("/proc/{}", pid.trim())).exists());
}

#[tokio::test]
async fn restart_timeouts_report_whether_systemd_accepted_the_job() {
    let (temporary, mut host) = offline_host().await;
    trace_jobs(&host);
    let calls = temporary.path().join("calls");
    let mode = temporary.path().join("mode");
    for (phase, code, submitted) in [
        ("prepare", ErrorCode::Timeout, Some(false)),
        ("submit", ErrorCode::Unknown, None),
        ("wait", ErrorCode::Unknown, Some(true)),
    ] {
        std::fs::write(&calls, "").unwrap();
        std::fs::write(&mode, phase).unwrap();
        // Exercise both the systemctl command timeout and the caller's overall deadline.
        host.systemd.command_timeout = if phase == "submit" {
            Duration::from_millis(150)
        } else {
            Duration::from_secs(10)
        };
        let error = host
            .operate(
                1,
                &Restart(LifecycleOptions {
                    timeout: 0.7,
                    ..WAIT
                }),
            )
            .await
            .unwrap_err();
        let error = error.downcast_ref::<model::Error>().unwrap();
        assert_eq!(error.code, code);
        let details = error.public().unwrap();
        assert_eq!(details.stage.as_deref(), Some(phase));
        assert_eq!(details.submitted, submitted);
        let trace = std::fs::read_to_string(&calls).unwrap();
        assert_eq!(
            trace.lines().any(|line| line == "restart"),
            phase != "prepare"
        );
    }
    std::fs::write(&mode, "reject").unwrap();
    let error = host.operate(1, &Restart(NO_WAIT)).await.unwrap_err();
    assert!(error.to_string().contains("fixture rejected job"));
    let rejection = error.downcast_ref::<model::Error>().unwrap();
    assert_ne!(rejection.code, ErrorCode::Unknown);
    assert_eq!(rejection.public().unwrap().submitted, Some(false));
    std::fs::remove_file(temporary.path().join("submitted")).unwrap();
    std::fs::write(&mode, "missing-reply").unwrap();
    let error = host.operate(1, &Restart(WAIT)).await.unwrap_err();
    let error = error.downcast_ref::<model::Error>().unwrap();
    assert_eq!(error.code, ErrorCode::Unknown);
    assert_eq!(error.public().unwrap().submitted, Some(true));
    assert!(error.message.contains("system manager unavailable"));
}

#[tokio::test]
async fn lifecycle_uses_the_terminal_service_sample_for_its_result() {
    let (temporary, host) = offline_host().await;
    trace_jobs(&host);
    let mode = temporary.path().join("mode");
    let calls = temporary.path().join("calls");
    std::fs::write(&mode, "stopped").unwrap();
    let HostReply::Status(stopped) = host.operate(1, &Stop(WAIT)).await.unwrap() else {
        panic!("stop did not return the final service state")
    };
    assert_eq!(stopped.service.active, "inactive");
    assert_eq!(std::fs::read_to_string(&calls).unwrap(), "stop\nshow\n");
    std::fs::remove_file(temporary.path().join("submitted")).unwrap();
    std::fs::write(&calls, "").unwrap();
    std::fs::write(&mode, "failed").unwrap();
    let failed = host.operate(1, &Restart(WAIT)).await.unwrap_err();
    assert!(failed.to_string().contains("exit status 78"));
    assert_eq!(
        std::fs::read_to_string(&calls).unwrap(),
        "daemon-reload\nshow\nrestart\nshow\n"
    );
}

#[tokio::test]
async fn maintenance_rejects_service_transitions_before_connecting() {
    let (temporary, host) = offline_host().await;
    trace_jobs(&host);
    let socket = host.rooms.path(1).unwrap().join(files::AGENT_SOCKET);
    let agent = std::os::unix::net::UnixListener::bind(socket).unwrap();
    agent.set_nonblocking(true).unwrap();
    for mode in ["queued-restart", "activating", "deactivating"] {
        std::fs::write(temporary.path().join("mode"), mode).unwrap();
        for operation in [
            HostOperation::gentleman_shutdown(),
            HostOperation::UpdateMods {
                restart: true,
                notice: None,
            },
        ] {
            let result = timeout(Duration::from_secs(2), host.operate(1, &operation))
                .await
                .unwrap();
            let error = result.unwrap_err().downcast::<model::Error>().unwrap();
            assert_eq!(error.code, ErrorCode::Busy);
            assert_eq!(error.submitted(), Some(false));
        }
    }
    assert_eq!(
        agent.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    assert_eq!(
        std::fs::read_to_string(temporary.path().join("calls")).unwrap(),
        "show\n".repeat(6)
    );
}

#[tokio::test]
async fn gentleman_shutdown_waits_for_agent_exit_without_submitting_a_second_stop() {
    let (temporary, host) = offline_host().await;
    let operation = HostOperation::gentleman_shutdown();
    let rows = host
        .batch_with(
            &[2, 1],
            &operation,
            BatchOptions {
                stop_on_error: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert_eq!(
        rows[0].result.as_ref().unwrap_err().code,
        ErrorCode::NotFound
    );
    assert!(matches!(&rows[1].result, Ok(HostReply::Status(s)) if s.service.stopped_cleanly()));

    trace_jobs(&host);
    let root = temporary.path();
    std::fs::write(root.join("mode"), "exiting").unwrap();
    let socket = host.rooms.path(1).unwrap().join(files::AGENT_SOCKET);
    let (dispatch, mut calls) = tokio::sync::mpsc::channel(1);
    let (shutdown, stop) = tokio::sync::oneshot::channel();
    let server = crate::rpc::serve(&socket, dispatch, Default::default(), stop);
    let agent = async {
        let call = calls.recv().await.unwrap();
        assert_eq!(call.request.request, Request::gentleman_shutdown());
        std::fs::write(root.join("submitted"), "").unwrap();
        call.reply
            .send(Ok(RoomReply::Stopped(model::StopResult {
                force_requested: false,
                shards: vec![],
            })))
            .unwrap();
    };
    let checks = async {
        crate::test_support::wait_for(|| socket.exists()).await;
        let HostReply::Status(status) = host.operate(1, &operation).await.unwrap() else {
            panic!("expected a confirmed service stop");
        };
        assert!(status.service.stopped_cleanly());
        assert_eq!(
            std::fs::read_to_string(root.join("calls")).unwrap(),
            "show\nshow\nshow\n"
        );
        shutdown.send(()).unwrap();
    };
    let exercise = async {
        let (result, (), ()) = tokio::join!(server, agent, checks);
        result.unwrap();
    };
    tokio::task::LocalSet::new()
        .run_until(timeout(Duration::from_secs(5), exercise))
        .await
        .unwrap();
}

#[tokio::test]
async fn waits_retry_unavailable_agents_but_stop_on_invalid_status() {
    let (temporary, host) = offline_host().await;
    trace_jobs(&host);
    std::fs::write(temporary.path().join("mode"), "running").unwrap();
    let socket = host.rooms.path(1).unwrap().join(files::AGENT_SOCKET);
    let (dispatch, mut calls) = tokio::sync::mpsc::channel(1);
    let (shutdown, stop) = tokio::sync::oneshot::channel();
    let server = crate::rpc::serve(&socket, dispatch, Default::default(), stop);
    let agent = async {
        let invalid = || Ok(RoomReply::Bool(true));
        for (method, reply) in [
            ("status", Err(crate::rpc::transport("connection lost"))),
            ("status", invalid()),
            ("status", invalid()),
            (
                "update_mods",
                Ok(RoomReply::Queued {
                    queued: true,
                    restart: true,
                }),
            ),
            ("status", invalid()),
            ("status", invalid()),
        ] {
            let call = calls.recv().await.unwrap();
            assert_eq!(call.request.request.method(), method);
            call.reply.send(reply).unwrap();
        }
    };
    let checks = async {
        crate::test_support::wait_for(|| socket.exists()).await;
        let error = host
            .wait_ready(1, Duration::from_secs(2))
            .await
            .unwrap_err();
        let error = error.downcast_ref::<model::Error>().unwrap();
        assert_eq!(error.code, ErrorCode::Protocol);
        assert!(error.message.starts_with("invalid Agent status: "));
        let mods = HostOperation::UpdateMods {
            restart: true,
            notice: None,
        };
        for (operation, action) in [(Start(WAIT), "start"), (mods, "update_mods")] {
            let failure = host.operate(1, &operation).await.unwrap_err();
            let failure = failure.downcast_ref::<model::Error>().unwrap();
            assert_eq!(failure.code, ErrorCode::Unknown);
            assert_eq!(
                failure.details(),
                json!({"number":1, "action":action, "stage":"wait", "submitted":true})
            );
            assert!(failure.message.contains(&error.message));
        }
        let rows = host
            .batch(&[1], &HostOperation::Status { game: true })
            .await
            .unwrap();
        let Ok(HostReply::Status(status)) = &rows[0].result else {
            panic!("missing room status")
        };
        assert!(status.service.running());
        assert!(status.game.is_none());
        assert!(status.configuration_error.is_none());
        assert_eq!(status.error.as_ref(), Some(&error.message));
        shutdown.send(()).unwrap();
    };
    let exercise = async {
        let (result, (), ()) = tokio::join!(server, agent, checks);
        result.unwrap();
    };
    tokio::task::LocalSet::new()
        .run_until(timeout(Duration::from_secs(5), exercise))
        .await
        .unwrap();
}

#[tokio::test]
async fn batch_jobs_reload_once_after_a_selected_room_passes_preflight() {
    let (temporary, host) = offline_host().await;
    let cluster = crate::rooms::Catalog::lst()
        .validated_template("pure_survival", 2, Some("fixture"), None, None)
        .unwrap();
    host.create(&Room::new(2, cluster).unwrap()).await.unwrap();
    trace_jobs(&host);
    let calls = temporary.path().join("calls");
    let mode = temporary.path().join("mode");
    std::fs::write(&mode, "").unwrap();
    let options = LifecycleOptions {
        timeout: 3.0,
        ..NO_WAIT
    };
    let start = Start(options);
    for (operation, action, reloads) in [
        (&start, LifecycleAction::Start, 1),
        (&Restart(options), LifecycleAction::Restart, 1),
        (&Stop(options), LifecycleAction::Stop, 0),
    ] {
        std::fs::write(&calls, "").unwrap();
        let rows = host
            .batch_with(
                &[2, 3, 1],
                operation,
                BatchOptions {
                    concurrency: Some(2),
                    stop_on_error: Some(false),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(rows.iter().map(|row| row.number).eq([2, 3, 1]));
        for row in [&rows[0], &rows[2]] {
            let Ok(HostReply::Submitted(job)) = &row.result else {
                panic!("missing job submission for room {}", row.number)
            };
            assert_eq!(job.number, row.number);
            assert_eq!(job.action, action);
            assert!(job.waiting);
        }
        assert_eq!(
            rows[1].result.as_ref().unwrap_err().code,
            ErrorCode::NotFound
        );
        let trace = std::fs::read_to_string(&calls).unwrap();
        assert_eq!(
            trace
                .lines()
                .filter(|line| *line == "daemon-reload")
                .count(),
            reloads
        );
    }
    std::fs::write(&calls, "").unwrap();
    assert!(host.batch(&[], &start).await.unwrap().is_empty());
    assert!(
        host.batch_matching(
            Some(&[2, 1]),
            &start,
            Some("other"),
            BatchOptions::default(),
            std::future::pending()
        )
        .await
        .unwrap()
        .is_empty()
    );
    assert!(host.batch(&[3], &start).await.unwrap()[0].result.is_err());
    assert!(std::fs::read_to_string(&calls).unwrap().is_empty());
    std::fs::write(&mode, "reject-reload").unwrap();
    let rows = host
        .batch_with(
            &[1, 2],
            &start,
            BatchOptions {
                stop_on_error: Some(false),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(rows.iter().all(|row| {
        row.result
            .as_ref()
            .unwrap_err()
            .message
            .contains("fixture rejected job")
    }));
    assert_eq!(std::fs::read_to_string(&calls).unwrap(), "daemon-reload\n");
}

fn closed_policy() -> Policy {
    let hour = chrono::Utc::now().hour();
    Policy {
        timezone: "UTC".into(),
        schedule: vec![crate::policy::DailyWindow {
            start: chrono::NaiveTime::from_hms_opt((hour + 6) % 24, 0, 0).unwrap(),
            end: chrono::NaiveTime::from_hms_opt((hour + 7) % 24, 0, 0).unwrap(),
        }],
        ..Default::default()
    }
}

#[tokio::test]
async fn offline_edits_keep_each_shards_game_and_query_host_ports() -> Result<()> {
    let (_temporary, host) = offline_host().await;
    let directory = host.rooms.path(1)?;
    let ini = directory.join("cluster.ini");
    let without_key = std::fs::read_to_string(&ini)?
        .lines()
        .filter(|line| !line.starts_with("cluster_key ="))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&ini, without_key)?;
    assert!(crate::configuration::discover(&directory).is_err());
    host.rooms.save(&host.load(1).await?)?;
    assert!(crate::configuration::discover(&directory).is_ok());

    let port = |room: &Room, container: u16| {
        room.deployment
            .ports
            .iter()
            .find(|port| port.container == container)
            .unwrap()
            .host
    };
    let fixed = std::net::UdpSocket::bind("127.0.0.1:0")?
        .local_addr()?
        .port();
    let ports = json!([{"container":10999, "host":fixed}]);
    host.edit_fields(1, &[("/deployment/ports".into(), ports)], &[])
        .await?;
    let room = host.load(1).await?;
    let query = port(&room, 27016);
    assert_eq!(port(&room, 10999), fixed);

    let game_field = "/cluster/shards/forest/settings/server_port";
    let query_field = "/cluster/shards/forest/settings/master_server_port";
    let swap = [
        (game_field.to_owned(), json!(27016)),
        (query_field.to_owned(), json!(10999)),
    ];
    let swapped = room.edit_fields(&swap, &[])?;
    assert!(host.rooms.save(&swapped).is_err());
    let change_deployment = room.with_field("/deployment/start_on_boot", json!(false))?;
    assert!(host.rooms.save(&change_deployment).is_err());
    assert_eq!(host.load(1).await?.get(game_field)?, 10999);

    host.edit_fields(1, &swap, &[]).await?;
    let swapped = host.load(1).await?;
    assert_eq!(
        (port(&swapped, 27016), port(&swapped, 10999)),
        (fixed, query)
    );
    host.edit_fields(
        1,
        &[(game_field.into(), json!(19388))],
        &["/cluster/shards/cave".into()],
    )
    .await?;
    let edited = host.load(1).await?;
    assert_eq!(edited.deployment.ports.len(), 2);
    assert_eq!((port(&edited, 19388), port(&edited, 10999)), (fixed, query));
    assert_eq!(
        host.managed_unit(1)?.published_game_ports,
        [("forest".into(), fixed)].into()
    );

    let changes = [
        (
            "/cluster".into(),
            json!({"shards":{"forest":{"settings":{}}}}),
        ),
        ("/cluster/downloads/items/-".into(), json!(42)),
    ];
    host.edit_fields(1, &changes, &[]).await?;
    let saved = host.load(1).await?;
    assert_eq!(saved.get("/cluster/downloads/items")?, json!([42]));
    assert_eq!((port(&saved, 19388), port(&saved, 10999)), (fixed, query));
    assert_eq!(saved.cluster.to_value()["token"], "token");
    host.managed_unit(1)?.check_native_ports()?;
    Ok(())
}

#[tokio::test]
async fn explicit_field_edits_keep_the_requested_mapping_when_shard_ports_swap() -> Result<()> {
    let (_temporary, host) = offline_host().await;
    let game = "/cluster/shards/forest/settings/server_port";
    let query = "/cluster/shards/forest/settings/master_server_port";
    let mut room = host.load(1).await?;
    let published = |room: &Room| {
        room.deployment
            .ports
            .iter()
            .map(|port| (port.container, port.host))
            .collect::<BTreeMap<_, _>>()
    };
    let requested = published(&room);
    for path in [
        "/deployment/ports",
        "/deployment/ports/0/host",
        "/deployment",
    ] {
        let changes = [
            (game.into(), room.get(query)?),
            (query.into(), room.get(game)?),
            (path.into(), room.get(path)?),
        ];
        host.edit_fields(1, &changes, &[]).await?;
        room = host.load(1).await?;
        assert_eq!(published(&room), requested, "{path}");
    }
    Ok(())
}

#[tokio::test]
async fn settings_edits_leave_shard_paths_and_dynamic_worlds_alone() -> Result<()> {
    use crate::config::ClusterSettings;
    use std::fs;

    let (_temporary, host) = offline_host().await;
    let room = host.rooms.path(1)?;
    let replacement = host.rooms.load(1)?.to_value()["cluster"].take();
    let shard = room.join("forest");
    fs::create_dir_all(shard.join("save"))?;
    fs::write(
        shard.join("save/shardindex"),
        "return {server={encode_user_path=false}}",
    )?;
    let server = shard.join("server.ini");
    let original = fs::read_to_string(&server)?.replace("encode_user_path = true\n", "");
    fs::write(&server, &original)?;
    let lua = shard.join("worldgenoverride.lua");
    let script = "local preset = 'CUSTOM_FROST'\nreturn {preset=preset}\n";
    fs::write(&lua, script)?;
    let field = "/cluster/settings/max_snapshots";
    let ini = room.join("cluster.ini");
    host.operate(
        1,
        &HostOperation::Edit {
            changes: vec![(field.into(), json!(8))],
            unset: Vec::new(),
        },
    )
    .await?;
    assert_eq!(ClusterSettings::from_file(&ini)?.max_snapshots, Some(8));
    host.edit_fields(1, &[], &[field.into()]).await?;
    assert_eq!(ClusterSettings::from_file(ini)?.max_snapshots, None);
    assert_eq!(fs::read_to_string(server)?, original);
    assert_eq!(fs::read_to_string(lua)?, script);

    let edits = [
        ("/policy/timezone".into(), json!("UTC")),
        ("/cluster".into(), replacement),
    ];
    host.edit_fields(1, &edits, &[]).await?;
    assert_eq!(host.rooms.load(1)?.policy.timezone, "UTC");
    Ok(())
}

#[tokio::test]
async fn offline_policy_and_template_edits_only_write_room_state() -> Result<()> {
    let (temporary, host) = offline_host().await;
    let calls = temporary.path().join("calls");
    write_executable(
        &host.systemd.executable,
        r#"#!/bin/sh
echo "$2" >> "${0%/*}/calls"
echo 'LoadState=loaded
ActiveState=inactive'
"#,
    );
    assert!(host.edit_fields(1, &[], &[]).await.is_err());
    assert!(!calls.exists());

    let ini = host.rooms.path(1)?.join("cluster.ini");
    let source = format!("# local comment\n{}", std::fs::read_to_string(&ini)?);
    std::fs::write(&ini, &source)?;
    std::fs::write(
        host.quadlet_dir.join("other.container"),
        "[Container]\nPublishPort=invalid:10999/udp\n",
    )?;
    let changes = [
        ("/policy/timezone".into(), json!("UTC")),
        ("/template".into(), json!("custom")),
    ];
    host.edit_fields(1, &changes, &[]).await?;
    let saved = host.rooms.load(1)?;
    assert_eq!(saved.policy.timezone, "UTC");
    assert_eq!(saved.template.as_deref(), Some("custom"));
    host.operate(
        1,
        &HostOperation::Edit {
            changes: vec![],
            unset: vec!["/template".into()],
        },
    )
    .await?;
    assert_eq!(host.rooms.load(1)?.template, None);
    assert_eq!(std::fs::read_to_string(ini)?, source);
    assert_eq!(std::fs::read_to_string(calls)?, "show\nshow\nshow\nshow\n");
    Ok(())
}

#[tokio::test]
async fn native_port_drift_blocks_start_and_both_offline_edits_can_repair_it() -> Result<()> {
    let (_temporary, host) = offline_host().await;
    let native = RoomStore::new(host.rooms.root());
    let field = "/cluster/shards/forest/settings/server_port";
    let initial = host.managed_unit(1)?.published_game_ports;
    for (port, restore_definition) in [(19388, false), (19389, true)] {
        let before = host.load(1).await?;
        let changed = native.load(1)?.with_field(field, json!(port))?;
        native.save(&changed)?;
        let status = host.status(1, false).await?;
        assert!(status.configuration_error.unwrap().contains("host edit"));
        assert!(
            host.load(1)
                .await
                .unwrap_err()
                .is::<crate::deployment::PublishedPortMismatch>()
        );
        assert!(
            host.edit_fields(1, &[("/template".into(), json!("custom"))], &[])
                .await
                .unwrap_err()
                .is::<crate::deployment::PublishedPortMismatch>()
        );
        assert!(
            host.operate(1, &Start(NO_WAIT))
                .await
                .unwrap_err()
                .is::<crate::deployment::PublishedPortMismatch>()
        );
        if restore_definition {
            host.replace_config(1, before.cluster.into()).await?;
        } else {
            host.edit_fields(1, &[(field.into(), json!(port))], &[])
                .await?;
        }
        let room = host.load(1).await?;
        assert_eq!(room.get(field)?, 19388);
        assert_eq!(host.managed_unit(1)?.published_game_ports, initial);
        host.operate(1, &Start(NO_WAIT)).await?;
    }
    let before = host.load(1).await?;
    let cave = "/cluster/shards/cave/settings/master_server_port";
    let forest = "/cluster/shards/forest/settings/master_server_port";
    let changes = [
        (cave.into(), before.get(forest)?),
        (forest.into(), before.get(cave)?),
    ];
    let changed = native.load(1)?.edit_fields(&changes, &[])?;
    native.save(&changed)?;
    assert!(host.status(1, false).await?.configuration_error.is_some());
    assert!(host.operate(1, &Start(NO_WAIT)).await.is_err());
    host.edit_fields(1, &changes, &[]).await?;
    let after = host.load(1).await?;
    assert!(
        before
            .deployment
            .ports
            .iter()
            .map(|port| port.host)
            .eq(after.deployment.ports.iter().map(|port| port.host))
    );
    host.operate(1, &Start(NO_WAIT)).await?;
    Ok(())
}

#[tokio::test]
async fn offline_field_edits_do_not_overwrite_another_edit() {
    let (temporary, host) = offline_host().await;
    let paused = temporary.path().join("paused-systemctl");
    write_executable(
        &paused,
        include_str!("../../tests/fixtures/edit_systemctl.py"),
    );
    std::fs::write(temporary.path().join("service-state"), "inactive").unwrap();
    let mut first = Host::new(host.rooms.root(), &host.quadlet_dir);
    first.systemd.executable = paused;
    let editing = tokio::spawn(async move {
        first
            .edit_fields(
                1,
                &[("/cluster/settings/cluster_name".into(), json!("renamed"))],
                &[],
            )
            .await
    });
    timeout(Duration::from_secs(5), async {
        while !temporary.path().join("waiting").exists() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let changes = [("/cluster/settings/max_players".into(), json!(12))];
    let second = host.edit_fields(1, &changes, &[]).await;
    std::fs::write(temporary.path().join("release"), "").unwrap();
    editing.await.unwrap().unwrap();
    if second.is_err() {
        host.edit_fields(1, &changes, &[]).await.unwrap();
    }
    let saved = host.load(1).await.unwrap();
    assert_eq!(
        saved.get("/cluster/settings/cluster_name").unwrap(),
        "renamed"
    );
    assert_eq!(saved.get("/cluster/settings/max_players").unwrap(), 12);
}

#[tokio::test]
async fn offline_edit_and_store_save_cancel_only_applied_mod_participants() -> Result<()> {
    use crate::{config::ModOverrides, mods::UpdateTarget};
    let (_temporary, host) = offline_host().await;
    let mut config: crate::ClusterConfig = host.rooms.load(1)?.cluster.into();
    let shards: Vec<_> = config.shards.keys().cloned().collect();
    for shard in config.shards.values_mut() {
        shard.mods = Some(ModOverrides::from_value(
            json!({"entries":{"workshop-42":{"enabled":true}}}),
        )?);
    }
    host.replace_config(1, config).await?;
    let directory = host.rooms.path(1)?;
    let mut lock = RoomLock::try_acquire(&directory)?;
    let mut state = PolicyState::default();
    state.mods.enter_pending();
    state.mods.phase = ModPhase::Verifying;
    state.mods.attempts = 1;
    state.mods.targets = [(
        42,
        UpdateTarget {
            version: "2".into(),
            shards: shards.iter().cloned().collect(),
        },
    )]
    .into();
    state.save(&mut lock)?;
    drop(lock);
    for (index, shard) in shards.iter().enumerate() {
        let field = format!("/cluster/shards/{shard}/mods");
        let room = host.rooms.load(1)?.with_field(&field, json!({}))?;
        if index == 0 {
            host.replace_config(1, room.cluster.into()).await?;
        } else {
            host.rooms.save(&room)?;
        }
        let lock = RoomLock::try_acquire(&directory)?;
        let remaining = PolicyState::load(&lock)?;
        if index + 1 == shards.len() {
            assert_eq!(remaining.mods, Default::default());
        } else {
            assert_eq!(
                remaining.mods.targets[&42].shards,
                shards[index + 1..].iter().cloned().collect()
            );
        }
        assert_eq!(Policy::load(&lock)?, room.policy);
    }
    Ok(())
}

#[tokio::test]
async fn a_closed_schedule_still_requires_a_resident_agent() {
    let (_temporary, host) = offline_host().await;
    let policy = HostOperation::SetPolicy {
        policy: closed_policy(),
    };
    let applied = host.batch(&[1], &policy).await.unwrap();
    assert!(matches!(applied[0].result, Ok(HostReply::Done)));
    assert_eq!(
        json!(applied),
        json!([{
            "number": 1, "state": "done", "submitted": true,
            "result": {"ok": true, "value": null}
        }])
    );
    let error = host.operate(1, &Start(WAIT)).await.unwrap_err();
    assert_eq!(error.to_string(), "room Agent service is stopped");
    let status = json!(host.status(1, true).await.unwrap());
    assert_eq!(status["running"], false);
    assert_eq!(status["desired"], false);
    assert!(status["game"].is_null());
    assert_eq!(status["policy"]["timezone"], "UTC");
    assert_eq!(status["schedule"]["open"], false);
    assert_eq!(status["maintenance"]["phase"]["state"], "idle");
    assert_eq!(status["recovery"]["phase"], "clear");
    assert!(status["configuration_error"].is_null());
    assert!(host.wait_ready(1, Duration::from_secs(1)).await.is_err());
}

#[tokio::test]
async fn diagnosis_keeps_status_when_the_journal_is_unavailable() {
    let (temporary, mut host) = offline_host().await;
    host.journals.executable = temporary.path().join("missing-journalctl");
    let reply = host.operate(1, &HostOperation::Diagnose).await.unwrap();
    let HostReply::Diagnosis(diagnosis) = &reply else {
        panic!("diagnose did not return a diagnosis")
    };
    let error = diagnosis.logs.as_ref().unwrap_err();
    assert!(!error.is_empty());
    let view = json!(reply);
    assert_eq!(view["logs_error"], *error);
    assert!(view.get("logs").is_none());
    assert_eq!(view["active"], "inactive");
    assert_eq!(view["units"]["dst-001.service"]["active"], "inactive");
}

#[tokio::test]
async fn mismatched_quadlet_cannot_edit_or_start_a_room_or_queue_maintenance() {
    let (_temporary, host) = offline_host().await;
    let edit = [("/cluster/settings/max_players".into(), json!(12))];
    let path = host.quadlet_dir.join("dst-001.container");
    let mut unit = ContainerUnit::load(&path).unwrap();
    unit.cluster = host.rooms.path(2).unwrap();
    let foreign = unit.render().unwrap();
    std::fs::write(&path, &foreign).unwrap();
    let directory = host.rooms.path(1).unwrap();
    let ini = std::fs::read(directory.join("cluster.ini")).unwrap();
    let state = directory.join(files::STATE_FILE);
    assert!(!state.exists());
    let expected = format!(
        "{}: Container.Volume must mount the selected room directory",
        path.display()
    );
    assert_eq!(host.managed_numbers().unwrap(), [1]);
    assert_eq!(
        host.operate(1, &Stop(NO_WAIT))
            .await
            .unwrap_err()
            .to_string(),
        expected
    );
    assert_eq!(host.load(1).await.unwrap_err().to_string(), expected);
    assert_eq!(
        host.edit_fields(1, &edit, &[])
            .await
            .unwrap_err()
            .to_string(),
        expected
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), foreign);
    assert_eq!(std::fs::read(directory.join("cluster.ini")).unwrap(), ini);
    for (active, sub) in [("inactive", "dead"), ("active", "running")] {
        write_executable(
            &host.systemd.executable,
            format!(
                "#!/bin/sh\ncase \"$*\" in *show*) printf 'Id=dst-001.service\\nLoadState=loaded\\nActiveState={active}\\nSubState={sub}\\nJob=0\\nResult=success\\n';; *) exit 1;; esac\n"
            ),
        );
        assert_eq!(
            host.wait_ready(1, Duration::from_secs(1))
                .await
                .unwrap_err()
                .to_string(),
            expected
        );
        assert_eq!(
            host.set_policy(1, &closed_policy())
                .await
                .unwrap_err()
                .to_string(),
            expected
        );
        let change = Request::SetAdmin {
            userid: "KU_test".into(),
            enabled: true,
        };
        assert_eq!(
            host.call(1, change).await.unwrap_err().to_string(),
            expected
        );
        assert_eq!(
            host.operate(1, &Start(NO_WAIT))
                .await
                .unwrap_err()
                .to_string(),
            expected
        );
        assert_eq!(
            host.operate(1, &Restart(NO_WAIT))
                .await
                .unwrap_err()
                .to_string(),
            expected
        );
        for restart in [false, true] {
            assert_eq!(
                host.update_mods(1, restart, None)
                    .await
                    .unwrap_err()
                    .to_string(),
                expected
            );
        }
    }
    for request in [
        Request::Start {},
        Request::Restart { notice: None },
        Request::UpdateMods {
            restart: false,
            notice: None,
        },
        Request::UpdateMods {
            restart: true,
            notice: None,
        },
    ] {
        assert_eq!(
            host.operate(1, &HostOperation::Call { request })
                .await
                .unwrap_err()
                .to_string(),
            expected
        );
    }
    assert_eq!(
        host.call(1, Request::Status {})
            .await
            .unwrap_err()
            .downcast::<crate::model::Error>()
            .unwrap()
            .code,
        crate::model::ErrorCode::Transport
    );
    assert!(!state.exists());
}

#[tokio::test]
async fn host_edits_do_not_deploy_a_standalone_room() {
    let (_temporary, host) = offline_host().await;
    let room = host.rooms.path(1).unwrap();
    let unit = host.quadlet_dir.join("dst-001.container");
    let lock = room.join(files::ROOM_LOCK_FILE);
    std::fs::remove_file(&unit).unwrap();
    std::fs::remove_file(&lock).unwrap();
    let standalone = RoomStore::new(host.rooms.root());
    let definition = standalone.load(1).unwrap();
    let state = room.join(files::STATE_FILE);
    assert!(!state.exists());
    for result in [
        host.replace_config(1, definition.cluster.clone().into())
            .await
            .map(drop),
        host.edit_fields(1, &[("/policy/timezone".into(), json!("UTC"))], &[])
            .await,
    ] {
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("no managed Quadlet")
        );
    }
    assert!(!state.exists());
    assert!(!unit.exists());
    assert!(!lock.exists());
    standalone.save_policy(&definition).unwrap();
}

#[test]
fn discovery_reports_an_unreadable_ownership_marker() {
    let directory = tempfile::tempdir().unwrap();
    let host = Host::new(directory.path().join("rooms"), directory.path());
    let malformed = directory.path().join("dst-002.container");
    std::fs::create_dir(&malformed).unwrap();
    let error = host.managed_numbers().unwrap_err();
    assert!(
        error.to_string().contains(malformed.to_str().unwrap()),
        "{error}"
    );
}

#[tokio::test]
async fn dropins_must_preserve_both_room_volumes() {
    let (_temporary, host) = offline_host().await;
    let room = host.load(1).await.unwrap();
    let directory = host.rooms.path(1).unwrap();
    let mounts = format!(
        "Volume={}:/cluster\nVolume={}/mods:/install/mods\n",
        directory.display(),
        directory.display()
    );
    let global = host.quadlet_dir.join("container.d");
    let local = host.quadlet_dir.join("dst-001.container.d");
    std::fs::create_dir(&global).unwrap();
    std::fs::create_dir(&local).unwrap();
    std::fs::write(global.join("10-reset.conf"), "[Container]\nVolume=\n").unwrap();
    let path = local.join("20-volumes.conf");
    for invalid in [
        mounts.replace(":/cluster", "-old:/cluster"),
        mounts.replace("/mods:/install/mods", "/old:/install/mods"),
        mounts.lines().next().unwrap().to_owned(),
        format!("{mounts}Volume=/cluster/"),
    ] {
        std::fs::write(&path, format!("[Container]\n{invalid}\n")).unwrap();
        assert!(host.load(1).await.is_err());
        assert!(
            host.replace_config(1, room.cluster.clone().into())
                .await
                .is_err()
        );
        assert!(host.operate(1, &Start(NO_WAIT)).await.is_err());
    }
    std::fs::write(
        path,
        format!("[Container]\n{mounts}Volume=/srv/extra:/extra:ro\n"),
    )
    .unwrap();
    host.replace_config(1, room.cluster.into()).await.unwrap();
    host.operate(1, &Start(NO_WAIT)).await.unwrap();
}

#[tokio::test]
async fn agent_connections_refuse_links_to_another_room() {
    use std::os::unix::{fs::symlink, net::UnixListener};

    let root = tempfile::tempdir().unwrap();
    let host = Host::new(root.path(), root.path());
    let room = host.rooms.path(7).unwrap();
    let other = host.rooms.path(8).unwrap();
    std::fs::create_dir(&other).unwrap();
    let socket = other.join(files::AGENT_SOCKET);
    let agent = UnixListener::bind(&socket).unwrap();
    agent.set_nonblocking(true).unwrap();

    let client = host.connect_agent(8).await.unwrap();
    drop(agent.accept().unwrap());
    client.close().await.unwrap();

    symlink(&other, &room).unwrap();
    assert!(host.connect_agent(7).await.is_err());
    std::fs::remove_file(&room).unwrap();
    std::fs::create_dir(&room).unwrap();
    let alias = room.join(files::AGENT_SOCKET);
    symlink(&socket, &alias).unwrap();
    assert!(host.connect_agent(7).await.is_err());
    std::fs::remove_file(&alias).unwrap();
    std::fs::hard_link(&socket, alias).unwrap();
    assert!(host.connect_agent(7).await.is_err());
    assert_eq!(
        agent.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[tokio::test]
async fn invalid_room_calls_fail_before_service_checks_or_agent_connections() {
    let (temporary, host) = offline_host().await;
    trace_jobs(&host);
    let socket = host.rooms.path(1).unwrap().join(files::AGENT_SOCKET);
    let agent = std::os::unix::net::UnixListener::bind(socket).unwrap();
    agent.set_nonblocking(true).unwrap();
    // Discovery would fail on this marker if it ran before validation.
    std::fs::create_dir(host.quadlet_dir.join("dst-002.container")).unwrap();
    assert!(host.load(300).await.is_err());
    assert!(host.call(300, Request::ReadPermissions {}).await.is_err());
    assert!(host.set_policy(300, &Policy::default()).await.is_err());

    for (request, code, details) in [
        (
            Request::World {},
            ErrorCode::Unsupported,
            json!({"method":"world","target":{"scope":"room"}}),
        ),
        (
            Request::Announce {
                message: "notice".into(),
                count: 1000,
                interval: 1e18,
            },
            ErrorCode::Invalid,
            json!({"field":"completion_timeout"}),
        ),
        (
            Request::SetAdmin {
                userid: String::new(),
                enabled: true,
            },
            ErrorCode::Invalid,
            json!({"field":"userid"}),
        ),
    ] {
        let single = host.call(2, request.clone()).await;
        let operation = HostOperation::Call { request };
        let batch = host.batch(&[1, 2], &operation).await;
        let all = host
            .batch_matching(
                None,
                &operation,
                None,
                BatchOptions::default(),
                std::future::pending(),
            )
            .await;
        for error in [single.unwrap_err(), batch.unwrap_err(), all.unwrap_err()] {
            let error = error.downcast::<model::Error>().unwrap();
            assert_eq!(error.code, code);
            assert_eq!(error.details(), details);
        }
    }
    assert!(!temporary.path().join("calls").exists());
    assert_eq!(
        agent.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[tokio::test]
async fn offline_queries_work_without_creating_or_acquiring_the_room_lock() {
    let (_temporary, host) = offline_host().await;
    let directory = host.rooms.path(1).unwrap();
    let lock_path = directory.join(files::ROOM_LOCK_FILE);
    std::fs::remove_file(&lock_path).unwrap();
    std::fs::write(directory.join("blocklist.txt"), "KU_test\n").unwrap();

    let check_queries = async || {
        let status = host.status(1, true).await.unwrap();
        assert!(!status.service.running());
        assert!(status.configuration_error.is_none());
        assert!(status.saved.is_some());
        assert_eq!(host.load(1).await.unwrap().number, 1);
        assert!(matches!(
            host.call(1, Request::Blocklist {}).await.unwrap(),
            RoomReply::Users(users) if users == ["KU_test"]
        ));
    };
    check_queries().await;
    assert!(!lock_path.exists());

    let _writer = RoomLock::try_acquire(&directory).unwrap();
    check_queries().await;
    let unban = Request::Unban {
        userid: "KU_test".into(),
    };
    let error = host.call(1, unban).await.unwrap_err();
    assert_eq!(
        error.downcast_ref::<std::io::Error>().unwrap().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[tokio::test]
async fn offline_status_checks_native_workshop_scripts_without_requiring_a_download_list() {
    let (_temporary, host) = offline_host().await;
    let directory = host.rooms.path(1).unwrap();
    let setup = directory.join(crate::mods::SETUP);
    let script = "local id = '42'\nServerModSetup(id)\n";
    std::fs::write(&setup, script).unwrap();
    assert!(
        host.status(1, false)
            .await
            .unwrap()
            .configuration_error
            .is_none()
    );
    let view = host.load(1).await.unwrap_err();
    let edit = host
        .edit_fields(1, &[("/cluster/downloads/items".into(), json!([7]))], &[])
        .await
        .unwrap_err();
    host.edit_fields(1, &[("/policy/timezone".into(), json!("UTC"))], &[])
        .await
        .unwrap();
    for error in [view, edit] {
        assert!(error.to_string().contains("Edit this file directly"));
    }
    assert_eq!(std::fs::read_to_string(&setup).unwrap(), script);

    let overrides = directory.join("forest/modoverrides.lua");
    let original = std::fs::read(&overrides).unwrap();
    std::fs::write(&overrides, "PRIVATE_VALUE has invalid syntax").unwrap();
    assert_eq!(
        host.status(1, false)
            .await
            .unwrap()
            .configuration_error
            .unwrap(),
        format!("{}: invalid shard mods configuration", overrides.display())
    );
    std::fs::write(&overrides, original).unwrap();
    std::fs::write(&setup, "ServerModSetup('PRIVATE_VALUE'").unwrap();
    assert_eq!(
        host.status(1, false)
            .await
            .unwrap()
            .configuration_error
            .unwrap(),
        format!("{}: invalid Workshop downloads", setup.display())
    );
}

#[tokio::test]
async fn status_rechecks_the_service_after_an_offline_read_error() {
    let (temporary, host) = offline_host().await;
    let marker = temporary.path().join("starting");
    write_executable(
        &host.systemd.executable,
        format!(
            "#!/usr/bin/env python3\nimport pathlib\nmarker = pathlib.Path({})\nactive = 'active' if marker.exists() else 'inactive'\nmarker.touch()\nprint(f'Id=dst-001.service\\nLoadState=loaded\\nActiveState={{active}}\\nSubState=running\\nJob=0\\nResult=success')\n",
            serde_json::to_string(&marker).unwrap(),
        ),
    );
    std::fs::write(host.rooms.path(1).unwrap().join(files::STATE_FILE), "{").unwrap();
    let status = host.status(1, false).await.unwrap();
    assert!(status.service.running());
    assert!(status.configuration_error.is_none());
    assert!(status.error.is_none());
    host.operate(1, &Start(NO_WAIT)).await.unwrap();
}

#[tokio::test]
async fn host_start_and_restart_preserve_the_rollback_budget_for_every_schedule() {
    let (_temporary, host) = offline_host().await;
    let directory = host.rooms.path(1).unwrap();
    let mut lock = RoomLock::try_acquire(&directory).unwrap();
    lock.update_state(|document| {
        document.insert(
            "recovery".into(),
            json!({"phase":"used","shards":["forest","cave"]}),
        );
        Ok(())
    })
    .unwrap();
    drop(lock);
    for policy in [Policy::default(), closed_policy()] {
        host.set_policy(1, &policy).await.unwrap();
        let before = RoomLock::try_acquire(&directory)
            .unwrap()
            .read_state()
            .unwrap();
        for operation in [Start(NO_WAIT), Restart(NO_WAIT)] {
            host.operate(1, &operation).await.unwrap();
            assert_eq!(
                RoomLock::try_acquire(&directory)
                    .unwrap()
                    .read_state()
                    .unwrap(),
                before
            );
            assert_eq!(
                json!(host.status(1, false).await.unwrap())["recovery"]["phase"],
                "used"
            );
        }
    }
}

#[tokio::test]
async fn failed_and_invalid_offline_maintenance_do_not_look_like_a_clean_closure() {
    let (_temporary, host) = offline_host().await;
    host.set_policy(1, &closed_policy()).await.unwrap();
    let mut lock = RoomLock::try_acquire(host.rooms.path(1).unwrap()).unwrap();
    let mut state = PolicyState::default();
    state.mods.enter_pending();
    state.mods.phase = ModPhase::Failed;
    state.mods.attempts = crate::policy::MOD_ATTEMPTS;
    state.save(&mut lock).unwrap();
    drop(lock);
    let status = host.status(1, true).await.unwrap();
    assert_eq!(
        status.control().unwrap().maintenance.phase,
        ModPhase::Failed
    );
    assert!(status.error.unwrap().contains("exhausted"));
    assert!(
        host.wait_ready(1, Duration::from_secs(1))
            .await
            .unwrap_err()
            .to_string()
            .contains("exhausted three attempts")
    );
    let mut lock = RoomLock::try_acquire(host.rooms.path(1).unwrap()).unwrap();
    lock.update_state(|control| {
        control.get_mut("policy_state").unwrap()["mods"]["attempts"] = json!(4);
        Ok(())
    })
    .unwrap();
    drop(lock);
    let status = host.status(1, true).await.unwrap();
    assert!(status.configuration_error.is_some());
    assert!(status.control().is_none());
    assert!(host.wait_ready(1, Duration::from_secs(1)).await.is_err());
}

#[tokio::test]
async fn offline_mod_update_reports_a_stopped_agent_while_still_pending() {
    let (_temporary, host) = offline_host().await;
    let error = timeout(Duration::from_secs(2), host.update_mods(1, false, None))
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "room Agent service stopped during Mod maintenance"
    );
}

#[tokio::test]
async fn offline_mod_updates_persist_intent_and_require_the_requested_agent() {
    let (temporary, host) = offline_host().await;
    host.set_policy(1, &closed_policy()).await.unwrap();
    let control = host.rooms.path(1).unwrap().join(files::STATE_FILE);
    let observed = temporary.path().join("observed.json");
    let mut lock = RoomLock::try_acquire(host.rooms.path(1).unwrap()).unwrap();
    let mut maintenance = PolicyState::load(&lock).unwrap();
    maintenance.mods.enter_pending();
    let targets = json!({"42":{"version":"2","shards":["Master"]}});
    maintenance.mods.targets = serde_json::from_value(targets.clone()).unwrap();
    maintenance.save(&mut lock).unwrap();
    let activity = json!({"sessions":{"forest":"SURFACE","cave":"CAVES"},"last_active_at":"2026-01-02T00:00:00Z"});
    lock.update_state(|document| {
        document.insert(
            "recovery".into(),
            json!({"phase":"used","shards":["forest","cave"]}),
        );
        document.get_mut("policy_state").unwrap()["closed_activity"] = activity.clone();
        Ok(())
    })
    .unwrap();
    drop(lock);
    write_executable(
        &host.systemd.executable,
        format!(
            r#"#!/usr/bin/env python3
import json, pathlib, sys
control = pathlib.Path({})
observed = pathlib.Path({})
if 'daemon-reload' in sys.argv and observed.with_name('reject-reload').exists():
    sys.exit('reload failed')
if 'start' in sys.argv:
    state = json.loads(control.read_text())
    mods = state['policy_state']['mods']
    assert mods['phase']['state'] == 'pending' and mods['manual']
    observed.write_text(json.dumps(mods))
    state['policy_state']['mods'] = json.loads({idle_mods:?})
    control.write_text(json.dumps(state))
    if observed.with_name('unreadable-state').exists():
        control.write_text('{{')
if 'show' in sys.argv:
    if observed.exists() and observed.with_name('fail-observation').exists():
        sys.exit('status unavailable')
    print('Id=dst-001.service\nLoadState=loaded\nActiveState=inactive\nSubState=dead\nJob=0\nResult=success')
"#,
            serde_json::to_string(&control).unwrap(),
            serde_json::to_string(&observed).unwrap(),
            idle_mods = serde_json::to_string(&crate::policy::ModMaintenance::default()).unwrap(),
        ),
    );
    let reject_reload = temporary.path().join("reject-reload");
    std::fs::write(&reject_reload, "").unwrap();
    let error = host.update_mods(1, false, None).await.unwrap_err();
    let error = error.downcast_ref::<crate::model::Error>().unwrap();
    assert_eq!(error.code, crate::model::ErrorCode::PartialFailure);
    assert_eq!(
        error.details(),
        json!({"number":1, "stage":"daemon_reload", "applied":true})
    );
    let state: Value = serde_json::from_slice(&std::fs::read(&control).unwrap()).unwrap();
    assert_eq!(state["policy_state"]["closed_activity"], activity);
    assert_eq!(
        state["recovery"],
        json!({"phase":"used","shards":["forest","cave"]})
    );
    let pending = &state["policy_state"]["mods"];
    assert!(pending["origin"]["operation_id"].is_string());
    assert_eq!(pending["origin"]["source"], "manual");
    assert_eq!(pending["targets"], targets);
    std::fs::remove_file(reject_reload).unwrap();
    assert!(
        host.update_mods(1, true, None)
            .await
            .unwrap_err()
            .to_string()
            .contains("already pending")
    );
    assert!(!observed.exists());

    for restart in [false, true] {
        let result = host.update_mods(1, restart, None).await;
        if restart {
            assert_eq!(
                result.unwrap_err().to_string(),
                "room Agent service stopped after Mod maintenance"
            );
        } else {
            assert_eq!(
                result.unwrap(),
                ModUpdate {
                    restarted: false,
                    verification_pending: false
                }
            );
        }
        let intent: Value = serde_json::from_slice(&std::fs::read(&observed).unwrap()).unwrap();
        assert_eq!(intent["resume_game"], restart);
        if !restart {
            assert_eq!(&intent, pending);
        }
    }
    for (fault, message) in [
        ("fail-observation", "status unavailable"),
        ("unreadable-state", files::STATE_FILE),
    ] {
        std::fs::remove_file(&observed).unwrap();
        let flag = temporary.path().join(fault);
        std::fs::write(&flag, "").unwrap();
        let error = host.update_mods(1, false, None).await.unwrap_err();
        let error = error.downcast_ref::<model::Error>().unwrap();
        assert!(observed.is_file());
        assert_eq!(error.code, ErrorCode::Unknown);
        assert_eq!(
            error.details(),
            json!({"number":1, "action":"update_mods", "stage":"wait", "submitted":true})
        );
        assert!(error.message.contains(message));
        std::fs::remove_file(flag).unwrap();
    }
}

#[tokio::test]
async fn offline_maintenance_preserves_failed_services_until_an_explicit_restart() {
    let (_temporary, host) = offline_host().await;
    let control = host.rooms.path(1).unwrap().join(files::STATE_FILE);
    assert!(!control.exists());
    for result in ["exit-code", "start-limit-hit"] {
        write_executable(
            &host.systemd.executable,
            format!(
                "#!/bin/sh\ncase \"$*\" in *show*) printf 'Id=dst-001.service\\nLoadState=loaded\\nActiveState=failed\\nJob=0\\nResult={result}\\n';; *) exit 1;; esac\n"
            ),
        );
        let error = host.update_mods(1, false, None).await.unwrap_err();
        assert!(error.to_string().contains("use host restart"), "{error}");
        assert!(!control.exists());
    }
}

#[tokio::test]
async fn native_permission_metadata_survives_configuration_and_targeted_edits() -> Result<()> {
    let (_temporary, host) = empty_host();
    use std::fs;
    let definition = Room::new(
        1,
        crate::ClusterConfig {
            blocklist: Some("KU_initial_ban\n".into()),
            adminlist: Some("KU_initial_admin\n".into()),
            whitelist: Some("KU_initial_guest\n".into()),
            ..Default::default()
        },
    )?;
    let definition = definition
        .with_field("/cluster", definition.to_value()["cluster"].take())?
        .with_field("/cluster/settings/max_players", json!(10))?;
    host.create(&definition).await?;
    let room = host.rooms.path(1)?;
    let blocklist = room.join("blocklist.txt");
    for (name, contents) in [
        ("blocklist.txt", "KU_initial_ban\n"),
        ("adminlist.txt", "KU_initial_admin\n"),
        ("whitelist.txt", "KU_initial_guest\n"),
    ] {
        assert_eq!(fs::read_to_string(room.join(name))?, contents);
    }
    let first = b"KU_first\xba\xba1790989763\xba\xbaRoom \xff\xba\n";
    let second = b"KU_second\xbaName\xba1790989764\xba\xbaOther room\xba\n";
    let native = [first.as_slice(), second.as_slice()].concat();
    fs::write(&blocklist, &native)?;
    fs::write(room.join("adminlist.txt"), b"KU_admin\r\n")?;
    fs::write(room.join("whitelist.txt"), b"KU_guest\n")?;
    let mut changed: crate::ClusterConfig = host.load(1).await?.cluster.into();
    changed.settings.max_players = Some(12);
    host.replace_config(1, changed).await?;
    assert_eq!(fs::read(&blocklist)?, native);
    assert!(matches!(
        host.call(1, Request::Blocklist {}).await?,
        RoomReply::Users(users) if users == ["KU_first", "KU_second"]
    ));
    let ban = |userid: &str| Request::Ban {
        userid: userid.into(),
        seconds: None,
    };
    host.call(1, ban("KU_first")).await?;
    assert_eq!(fs::read(&blocklist)?, native);
    host.call(1, ban("KU_new")).await?;
    assert_eq!(fs::read(&blocklist)?, [&native[..], b"KU_new\n"].concat());
    host.call(
        1,
        Request::Unban {
            userid: "KU_first".into(),
        },
    )
    .await?;
    let remaining = [&second[..], b"KU_new\n"].concat();
    assert_eq!(fs::read(&blocklist)?, remaining);
    host.call(
        1,
        Request::SetAdmin {
            userid: "KU_newadmin".into(),
            enabled: true,
        },
    )
    .await?;
    assert_eq!(
        fs::read(room.join("adminlist.txt"))?,
        b"KU_admin\r\nKU_newadmin\n"
    );
    assert_eq!(fs::read(room.join("whitelist.txt"))?, b"KU_guest\n");
    assert_eq!(fs::read(&blocklist)?, remaining);
    Ok(())
}

#[tokio::test]
async fn provisioning_retries_a_rejected_quadlet_and_initializes_permission_lists() {
    let (_temporary, host) = offline_host().await;
    let mut cluster = crate::rooms::Catalog::lst()
        .validated_template("pure_survival", 2, Some("token"), None, None)
        .unwrap()
        .to_value();
    cluster["adminlist"] = json!("KU_owner\n");
    cluster["blocklist"] = json!("");
    cluster.as_object_mut().unwrap().remove("whitelist");
    let definition = Room::new(2, ClusterConfig::from_value(cluster).unwrap()).unwrap();
    let mut oversized_label = definition.clone();
    oversized_label.template = Some("界".repeat(86));
    assert!(host.create(&oversized_label).await.is_err());
    assert!(!host.rooms.path(2).unwrap().exists());
    let mut too_large = definition.clone();
    too_large
        .deployment
        .environment
        .insert("TEST_VALUE".into(), "x".repeat(files::MAX_FILE_BYTES));
    let error = host.create(&too_large).await.unwrap_err();
    assert!(
        error.to_string().contains("host file exceeds limit"),
        "{error}"
    );
    let directory = host.rooms.path(2).unwrap();
    assert!(
        std::fs::read_dir(&directory)
            .unwrap()
            .all(|entry| { entry.unwrap().file_name() == files::ROOM_LOCK_FILE })
    );
    assert!(!host.quadlet_dir.join("dst-002.container").exists());
    let result = host
        .provision(std::slice::from_ref(&definition))
        .await
        .unwrap();
    assert_eq!(result[0].result.as_ref().unwrap().number, 2);
    assert_eq!(
        std::fs::read(directory.join("adminlist.txt")).unwrap(),
        b"KU_owner\n"
    );
    for name in ["blocklist.txt", "whitelist.txt"] {
        assert!(std::fs::read(directory.join(name)).unwrap().is_empty());
    }
    std::fs::write(directory.join("adminlist.txt"), b"KU_new_owner\n").unwrap();
    assert_eq!(
        host.create(&definition).await.unwrap_err().to_string(),
        "room already exists"
    );
    assert_eq!(
        std::fs::read(directory.join("adminlist.txt")).unwrap(),
        b"KU_new_owner\n"
    );
}

#[tokio::test]
async fn waited_stop_reports_systemd_failures() {
    let (_temporary, host) = offline_host().await;
    for (active, result) in [("failed", "timeout"), ("inactive", "exit-code")] {
        write_executable(
            &host.systemd.executable,
            format!(
                "#!/bin/sh\ncase \"$*\" in *show*) printf 'LoadState=loaded\\nActiveState={active}\\nJob=0\\nResult={result}\\n';; esac\n"
            ),
        );
        let failure = host.operate(1, &Stop(WAIT)).await.unwrap_err();
        let failure = failure.downcast_ref::<model::Error>().unwrap();
        assert_eq!(failure.public().unwrap().submitted, Some(true));
        let error = failure.to_string();
        assert!(
            error.contains(&format!("ActiveState={active}, Result={result}")),
            "{error}"
        );
    }
}

#[tokio::test]
async fn deployment_preflight_and_room_lock_protect_native_edits() -> Result<()> {
    let (_temporary, host) = offline_host().await;
    let root = host.rooms.root();
    let units = &host.quadlet_dir;
    assert_eq!(host.load(1).await?.deployment.ports.len(), 4);
    let changed = [("/cluster/settings/max_players".into(), json!(12))];
    let guard = RoomLock::try_acquire(root.join("001"))?;
    assert!(host.edit_fields(1, &changed, &[]).await.is_err());
    drop(guard);
    host.edit_fields(1, &changed, &[]).await?;
    let native = std::fs::read(root.join("001/cluster.ini"))?;
    let dropin = units.join("dst-001.container.d");
    std::fs::create_dir(&dropin)?;
    std::fs::write(
        dropin.join("image.conf"),
        "[Container]\nImage=foreign/image\n",
    )?;
    let changed = [
        ("/deployment/image".into(), json!("example/new:image")),
        ("/cluster/settings/max_players".into(), json!(13)),
    ];
    assert!(host.edit_fields(1, &changed, &[]).await.is_err());
    assert_eq!(std::fs::read(root.join("001/cluster.ini"))?, native);
    std::fs::remove_file(dropin.join("image.conf"))?;
    let unit_path = units.join("dst-001.container");
    let current = std::fs::read_to_string(&unit_path)?;
    let old = current
        .replace("StopSignal=SIGTERM\n", "")
        .replace("StopTimeout=540", "StopTimeout=360")
        .replace("TimeoutStopSec=600", "TimeoutStopSec=420");
    std::fs::write(&unit_path, &old)?;
    assert!(
        host.edit_fields(1, &changed, &[])
            .await
            .unwrap_err()
            .to_string()
            .contains("unsupported or inconsistent managed Quadlet field: Container.StopSignal")
    );
    assert_eq!(std::fs::read(root.join("001/cluster.ini"))?, native);
    assert_eq!(std::fs::read_to_string(&unit_path)?, old);
    std::fs::write(&unit_path, current)?;
    host.edit_fields(1, &changed, &[]).await?;
    assert!(std::fs::read_to_string(unit_path)?.contains("StopSignal=SIGTERM\nStopTimeout=540\n"));
    Ok(())
}

#[tokio::test]
async fn corrupt_room_still_has_status_and_stop_uses_only_its_service() {
    let (temporary, mut host) = offline_host().await;
    let root = host.rooms.root();
    std::fs::write(root.join("001/cluster.ini"), "broken").unwrap();
    std::fs::write(root.join("001/.dst-server.json"), "[bad").unwrap();
    let script = temporary.path().join("systemctl");
    let trace = temporary.path().join("calls");
    write_executable(
        &script,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncase \"$*\" in *show*) printf 'Id=dst-001.service\\nLoadState=loaded\\nActiveState=inactive\\nSubState=dead\\nJob=0\\nResult=success\\n';; esac\n",
            trace.display()
        ),
    );
    host.systemd.executable = script;
    let status = host.status(1, true).await.unwrap();
    assert!(status.configuration_error.is_some());
    assert_eq!(status.service.active, "inactive");
    let view = json!(status);
    assert_eq!(view["error"], view["configuration_error"]);
    let dropin = host.quadlet_dir.join("dst-001.container.d");
    std::fs::create_dir(&dropin).unwrap();
    let settings = dropin.join("service.conf");
    std::fs::write(&settings, "[Service]\nRestart=always\n").unwrap();
    host.operate(1, &Stop(WAIT)).await.unwrap();
    let calls = std::fs::read_to_string(&trace).unwrap();
    assert!(calls.contains("--no-block stop -- dst-001.service"));
    assert!(!calls.contains("daemon-reload"));
    assert!(!calls.contains("start --"));
    std::fs::write(settings, "[Container]\nStopSignal=SIGKILL\n").unwrap();
    assert!(
        host.operate(1, &Stop(NO_WAIT))
            .await
            .unwrap_err()
            .to_string()
            .contains("Container.StopSignal")
    );
    assert_eq!(std::fs::read_to_string(trace).unwrap(), calls);
}

#[tokio::test]
async fn cancelling_restart_after_systemd_receipt_keeps_evidence_and_stops_dispatch() {
    let (temporary, host) = offline_host().await;
    trace_jobs(&host);
    let directory = temporary.path();
    std::fs::write(directory.join("mode"), "queued-restart").unwrap();
    let cancel = async {
        crate::test_support::wait_for(|| {
            std::fs::read_to_string(directory.join("calls"))
                .is_ok_and(|log| log.contains("restart\nshow\n"))
        })
        .await;
    };
    let rows = host
        .batch_matching(
            Some(&[1, 2]),
            &Restart(WAIT),
            None,
            BatchOptions::default(),
            cancel,
        )
        .await
        .unwrap();
    assert_eq!(
        (rows[0].state, rows[0].submitted),
        (OutcomeState::Unknown, Some(true))
    );
    assert_eq!(
        (rows[1].state, rows[1].submitted),
        (OutcomeState::NotStarted, Some(false))
    );
    let calls = std::fs::read_to_string(directory.join("calls")).unwrap();
    assert_eq!(calls.matches("restart").count(), 1);
}
