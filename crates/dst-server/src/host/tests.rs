use super::*;
use crate::{policy::PolicyState, test_support::write_executable};
use chrono::Timelike;
use std::collections::BTreeMap;

async fn offline_host() -> (tempfile::TempDir, Host) {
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
    let cluster = crate::rooms::build_template("pure_survival", 1, "token", None, None).unwrap();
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
    daemon-reload:prepare|restart:submit) exec sleep 30;;
    restart:reject|daemon-reload:reject-reload) echo 'fixture rejected job' >&2; exit 1;;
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
            .restart(1, true, Duration::from_millis(700))
            .await
            .unwrap_err();
        let error = error.downcast_ref::<model::Error>().unwrap();
        assert_eq!(error.code, code);
        assert_eq!(error.details["stage"], phase);
        assert_eq!(
            error.details.get("submitted").and_then(Value::as_bool),
            submitted
        );
        let trace = std::fs::read_to_string(&calls).unwrap();
        assert_eq!(
            trace.lines().any(|line| line == "restart"),
            phase != "prepare"
        );
    }
    std::fs::write(&mode, "reject").unwrap();
    let error = host
        .restart(1, false, Duration::from_secs(2))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("fixture rejected job"));
    std::fs::remove_file(temporary.path().join("submitted")).unwrap();
    std::fs::write(&mode, "missing-reply").unwrap();
    let error = host
        .restart(1, true, Duration::from_secs(2))
        .await
        .unwrap_err();
    let error = error.downcast_ref::<model::Error>().unwrap();
    assert_eq!(error.code, ErrorCode::Unknown);
    assert_eq!(error.details["submitted"], true);
    assert!(error.message.contains("system manager unavailable"));
}

#[tokio::test]
async fn lifecycle_uses_the_terminal_service_sample_for_its_result() {
    let (temporary, host) = offline_host().await;
    trace_jobs(&host);
    let mode = temporary.path().join("mode");
    let calls = temporary.path().join("calls");
    std::fs::write(&mode, "stopped").unwrap();
    let stopped = host.stop(1, true, Duration::from_secs(2)).await.unwrap();
    assert_eq!(stopped["active"], "inactive");
    assert_eq!(std::fs::read_to_string(&calls).unwrap(), "stop\nshow\n");
    std::fs::remove_file(temporary.path().join("submitted")).unwrap();
    std::fs::write(&calls, "").unwrap();
    std::fs::write(&mode, "failed").unwrap();
    let failed = host
        .restart(1, true, Duration::from_secs(2))
        .await
        .unwrap_err();
    assert!(failed.to_string().contains("exit status 78"));
    assert_eq!(
        std::fs::read_to_string(&calls).unwrap(),
        "daemon-reload\nshow\nrestart\nshow\n"
    );
}

#[tokio::test]
async fn batch_jobs_reload_once_after_a_selected_room_passes_preflight() {
    use crate::host_operations::HostOperation;
    let (temporary, host) = offline_host().await;
    let cluster = crate::rooms::build_template("pure_survival", 2, "fixture", None, None).unwrap();
    host.create(&Room::new(2, cluster).unwrap()).await.unwrap();
    trace_jobs(&host);
    let calls = temporary.path().join("calls");
    let mode = temporary.path().join("mode");
    std::fs::write(&mode, "").unwrap();
    let start = HostOperation::Start {
        wait: false,
        timeout: 3.0,
    };
    for (operation, reloads) in [
        (&start, 1),
        (
            &HostOperation::Restart {
                wait: false,
                timeout: 3.0,
            },
            1,
        ),
        (
            &HostOperation::Stop {
                wait: false,
                timeout: 3.0,
            },
            0,
        ),
    ] {
        std::fs::write(&calls, "").unwrap();
        let rows = host.batch(&[2, 3, 1], operation).await.unwrap();
        assert_eq!(
            rows.iter()
                .map(|row| row["result"]["ok"].as_bool().unwrap())
                .collect::<Vec<_>>(),
            [true, false, true]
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
    assert!(
        host.batch_matching(&[2, 1], &start, Some("other"))
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        host.batch(&[3], &start).await.unwrap()[0]["result"]["ok"],
        false
    );
    assert!(std::fs::read_to_string(&calls).unwrap().is_empty());
    std::fs::write(&mode, "reject-reload").unwrap();
    let rows = host.batch(&[1, 2], &start).await.unwrap();
    assert!(rows.iter().all(|row| {
        row["result"]["error"]["message"]
            .as_str()
            .unwrap()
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
async fn offline_edits_keep_each_shards_game_and_query_host_ports() {
    use crate::deployment::PortMapping;

    let (_temporary, host) = offline_host().await;
    let directory = host.rooms.path(1).unwrap();
    let ini = directory.join("cluster.ini");
    let without_key = std::fs::read_to_string(&ini)
        .unwrap()
        .lines()
        .filter(|line| !line.starts_with("cluster_key ="))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&ini, without_key).unwrap();
    assert!(crate::configuration::discover(&directory).is_err());
    host.rooms.save(&host.load(1).await.unwrap()).unwrap();
    assert!(crate::configuration::discover(&directory).is_ok());

    let port = |room: &Room, container: u16| {
        room.deployment
            .ports
            .iter()
            .find(|port| port.container == container)
            .unwrap()
            .host
    };
    let mut room = host.load(1).await.unwrap();
    let fixed = std::net::UdpSocket::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    room.deployment.ports = vec![PortMapping {
        container: 10999,
        host: fixed,
    }];
    let room = host.edit(&room).await.unwrap();
    let query = port(&room, 27016);
    assert_eq!(port(&room, 10999), fixed);

    let game_field = "/cluster/shards/forest/settings/server_port";
    let query_field = "/cluster/shards/forest/settings/master_server_port";
    let swapped = room
        .edit_many(
            &[(game_field, json!(27016)), (query_field, json!(10999))],
            &[],
        )
        .unwrap();
    assert!(host.rooms.save(&swapped).is_err());
    let change_deployment = room
        .edit("/deployment/start_on_boot", json!(false), false)
        .unwrap();
    assert!(host.rooms.save(&change_deployment).is_err());
    assert_eq!(host.load(1).await.unwrap().get(game_field).unwrap(), 10999);

    let swapped = host.edit(&swapped).await.unwrap();
    assert_eq!(
        (port(&swapped, 27016), port(&swapped, 10999)),
        (fixed, query)
    );
    let edited = host
        .edit_fields(
            1,
            &[(game_field.into(), json!(19388))],
            &["/cluster/shards/cave".into()],
        )
        .await
        .unwrap();
    assert_eq!(edited.deployment.ports.len(), 2);
    assert_eq!((port(&edited, 19388), port(&edited, 10999)), (fixed, query));
    assert_eq!(
        host.managed_unit(1).unwrap().published_game_ports,
        [("forest".into(), fixed)].into()
    );
}

#[tokio::test]
async fn explicit_field_edits_keep_the_requested_mapping_when_shard_ports_swap() {
    let (_temporary, host) = offline_host().await;
    let game = "/cluster/shards/forest/settings/server_port";
    let query = "/cluster/shards/forest/settings/master_server_port";
    let mut room = host.load(1).await.unwrap();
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
            (game.into(), room.get(query).unwrap()),
            (query.into(), room.get(game).unwrap()),
            (path.into(), room.get(path).unwrap()),
        ];
        room = host.edit_fields(1, &changes, &[]).await.unwrap();
        assert_eq!(published(&room), requested, "{path}");
    }
}

#[tokio::test]
async fn native_port_drift_blocks_start_and_both_offline_edits_can_repair_it() {
    let (_temporary, host) = offline_host().await;
    let native = RoomStore::new(host.rooms.root());
    let field = "/cluster/shards/forest/settings/server_port";
    let initial = host.managed_unit(1).unwrap().published_game_ports;
    for (port, restore_definition) in [(19388, false), (19389, true)] {
        let before = host.load(1).await.unwrap();
        let changed = native
            .load(1)
            .unwrap()
            .edit(field, json!(port), false)
            .unwrap();
        native.save(&changed).unwrap();
        let status = host.status(1, false).await.unwrap();
        assert!(
            status["configuration_error"]
                .as_str()
                .unwrap()
                .contains("host edit")
        );
        assert!(
            host.load(1)
                .await
                .unwrap_err()
                .is::<crate::deployment::PublishedPortMismatch>()
        );
        assert!(
            host.start(1, false, Duration::from_secs(2))
                .await
                .unwrap_err()
                .is::<crate::deployment::PublishedPortMismatch>()
        );
        if restore_definition {
            host.edit(&before).await.unwrap();
        } else {
            host.edit_fields(1, &[(field.into(), json!(port))], &[])
                .await
                .unwrap();
        }
        let room = host.load(1).await.unwrap();
        assert_eq!(room.get(field).unwrap(), 19388);
        assert_eq!(host.managed_unit(1).unwrap().published_game_ports, initial);
        host.start(1, false, Duration::from_secs(2)).await.unwrap();
    }
    let before = host.load(1).await.unwrap();
    let cave = "/cluster/shards/cave/settings/master_server_port";
    let forest = "/cluster/shards/forest/settings/master_server_port";
    let changes = [
        (cave.into(), before.get(forest).unwrap()),
        (forest.into(), before.get(cave).unwrap()),
    ];
    let changed = native
        .load(1)
        .unwrap()
        .edited(&changes, &[] as &[String])
        .unwrap();
    native.save(&changed).unwrap();
    assert!(host.status(1, false).await.unwrap()["configuration_error"].is_string());
    assert!(host.start(1, false, Duration::from_secs(2)).await.is_err());
    let after = host.edit_fields(1, &changes, &[]).await.unwrap();
    assert!(
        before
            .deployment
            .ports
            .iter()
            .map(|port| port.host)
            .eq(after.deployment.ports.iter().map(|port| port.host))
    );
    host.start(1, false, Duration::from_secs(2)).await.unwrap();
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
async fn offline_edit_and_store_save_cancel_only_applied_mod_participants() {
    use crate::{mods::UpdateTarget, policy::PolicyState, settings::ClusterConfig};
    let (_temporary, host) = offline_host().await;
    let mut room = host.rooms.load(1).unwrap();
    let mut cluster = room.cluster.clone().into_value();
    let shards: Vec<_> = cluster["shards"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    for shard in &shards {
        cluster["shards"][shard]["mods"] = json!({"entries":{"workshop-42":{"enabled":true}}});
    }
    room.cluster = ClusterConfig::from_value(cluster).unwrap();
    host.edit(&room).await.unwrap();
    let directory = host.rooms.path(1).unwrap();
    let mut lock = RoomLock::try_acquire(&directory).unwrap();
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
    state.save(&mut lock).unwrap();
    drop(lock);
    for (index, shard) in shards.iter().enumerate() {
        room = host.rooms.load(1).unwrap();
        let mut cluster = room.cluster.into_value();
        cluster["shards"][shard]["mods"] = json!({});
        room.cluster = ClusterConfig::from_value(cluster).unwrap();
        if index == 0 {
            host.edit(&room).await.unwrap();
        } else {
            host.rooms.save(&room).unwrap();
        }
        let lock = RoomLock::try_acquire(&directory).unwrap();
        let remaining = PolicyState::load(&lock).unwrap();
        if index + 1 == shards.len() {
            assert_eq!(remaining.mods, Default::default());
        } else {
            assert_eq!(
                remaining.mods.targets[&42].shards,
                shards[index + 1..].iter().cloned().collect()
            );
        }
        assert_eq!(Policy::load(&lock).unwrap(), room.policy);
    }
}

#[tokio::test]
async fn a_closed_schedule_still_requires_a_resident_agent() {
    let (_temporary, host) = offline_host().await;
    host.set_policy(1, &closed_policy()).await.unwrap();
    let error = host
        .start(1, true, Duration::from_secs(2))
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "room Agent service is stopped");
    let status = host.status(1, true).await.unwrap();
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
async fn mismatched_quadlet_cannot_edit_or_start_a_room_or_queue_maintenance() {
    let (_temporary, host) = offline_host().await;
    let edit = host
        .load(1)
        .await
        .unwrap()
        .edit("/cluster/settings/max_players", json!(12), false)
        .unwrap();
    let path = host.quadlet_dir.join("dst-001.container");
    let mut unit = ContainerUnit::load(&path).unwrap();
    unit.cluster = host.rooms.path(2).unwrap();
    let foreign = unit.render().unwrap();
    std::fs::write(&path, &foreign).unwrap();
    let directory = host.rooms.path(1).unwrap();
    let ini = std::fs::read(directory.join("cluster.ini")).unwrap();
    let before = std::fs::read(directory.join(crate::files::STATE_FILE)).unwrap();
    let expected = format!(
        "{}: Container.Volume must mount the selected room directory",
        path.display()
    );
    assert_eq!(host.managed_numbers().unwrap(), [1]);
    assert_eq!(
        host.stop(1, false, Duration::from_secs(2))
            .await
            .unwrap_err()
            .to_string(),
        expected
    );
    assert_eq!(host.load(1).await.unwrap_err().to_string(), expected);
    assert_eq!(host.edit(&edit).await.unwrap_err().to_string(), expected);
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
            host.start(1, false, Duration::from_secs(2))
                .await
                .unwrap_err()
                .to_string(),
            expected
        );
        assert_eq!(
            host.restart(1, false, Duration::from_secs(2))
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
            host.operate(1, &crate::host_operations::HostOperation::Call { request })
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
    assert_eq!(
        std::fs::read(directory.join(crate::files::STATE_FILE)).unwrap(),
        before
    );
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
    let state = std::fs::read(room.join(files::STATE_FILE)).unwrap();
    for result in [
        host.edit(&definition).await,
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
    assert_eq!(std::fs::read(room.join(files::STATE_FILE)).unwrap(), state);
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
        assert!(host.edit(&room).await.is_err());
        assert!(host.start(1, false, Duration::from_secs(2)).await.is_err());
    }
    std::fs::write(
        path,
        format!("[Container]\n{mounts}Volume=/srv/extra:/extra:ro\n"),
    )
    .unwrap();
    host.edit(&room).await.unwrap();
    host.start(1, false, Duration::from_secs(2)).await.unwrap();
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
        assert_eq!(status["running"], false);
        assert!(status["configuration_error"].is_null());
        assert!(status["policy"].is_object());
        assert_eq!(host.load(1).await.unwrap().number, 1);
        assert_eq!(
            host.call(1, Request::Blocklist {}).await.unwrap(),
            json!(["KU_test"])
        );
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
    assert!(host.status(1, false).await.unwrap()["configuration_error"].is_null());
    let view = host.load(1).await.unwrap_err();
    let edit = host
        .edit_fields(1, &[("/cluster/downloads/items".into(), json!([7]))], &[])
        .await
        .unwrap_err();
    for error in [view, edit] {
        assert!(error.to_string().contains("Edit this file directly"));
    }
    assert_eq!(std::fs::read_to_string(&setup).unwrap(), script);

    let overrides = directory.join("forest/modoverrides.lua");
    let original = std::fs::read(&overrides).unwrap();
    std::fs::write(&overrides, "PRIVATE_VALUE has invalid syntax").unwrap();
    assert_eq!(
        host.status(1, false).await.unwrap()["configuration_error"],
        format!("{}: invalid shard mods configuration", overrides.display())
    );
    std::fs::write(&overrides, original).unwrap();
    std::fs::write(&setup, "ServerModSetup('PRIVATE_VALUE'").unwrap();
    assert_eq!(
        host.status(1, false).await.unwrap()["configuration_error"],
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
    assert_eq!(status["running"], true);
    assert!(status["configuration_error"].is_null());
    assert!(status["error"].is_null());
    host.start(1, false, Duration::from_secs(2)).await.unwrap();
}

#[tokio::test]
async fn host_start_and_restart_preserve_the_rollback_budget_for_every_schedule() {
    let (_temporary, host) = offline_host().await;
    let directory = host.rooms.path(1).unwrap();
    let mut lock = RoomLock::try_acquire(&directory).unwrap();
    lock.update_state(|document| {
        document.insert("recovery".into(), json!({"used":true}));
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
        for action in [LifecycleAction::Start, LifecycleAction::Restart] {
            host.transition(
                1,
                action,
                false,
                Duration::from_secs(2),
                host.systemd.reload_for_jobs(),
            )
            .await
            .unwrap();
            assert_eq!(
                RoomLock::try_acquire(&directory)
                    .unwrap()
                    .read_state()
                    .unwrap(),
                before
            );
            assert_eq!(
                host.status(1, false).await.unwrap()["recovery"]["used"],
                true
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
    assert_eq!(status["maintenance"]["phase"]["state"], "failed");
    assert!(status["error"].as_str().unwrap().contains("exhausted"));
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
    assert!(status["configuration_error"].is_string());
    assert!(status["maintenance"].is_null());
    assert!(host.wait_ready(1, Duration::from_secs(1)).await.is_err());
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
    let legacy = json!({"sessions":{"forest":"SURFACE","cave":"CAVES"},"last_active_at":70});
    lock.update_state(|document| {
        document.insert("recovery".into(), json!({"used":true}));
        document.get_mut("policy_state").unwrap()["activity"] = legacy.clone();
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
        error.details,
        json!({"number":1, "stage":"daemon_reload", "applied":true})
    );
    let state: Value = serde_json::from_slice(&std::fs::read(&control).unwrap()).unwrap();
    assert_eq!(state["policy_state"]["activity"], legacy);
    assert_eq!(state["recovery"], json!({"used":true}));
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
                json!({"restarted":false,"verification_pending":false})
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
            error.details,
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
    let before = std::fs::read(&control).unwrap();
    for result in ["exit-code", "start-limit-hit"] {
        write_executable(
            &host.systemd.executable,
            format!(
                "#!/bin/sh\ncase \"$*\" in *show*) printf 'Id=dst-001.service\\nLoadState=loaded\\nActiveState=failed\\nJob=0\\nResult={result}\\n';; *) exit 1;; esac\n"
            ),
        );
        let error = host.update_mods(1, false, None).await.unwrap_err();
        assert!(error.to_string().contains("use host restart"), "{error}");
        assert_eq!(std::fs::read(&control).unwrap(), before);
    }
}

#[tokio::test]
async fn native_permission_metadata_survives_configuration_and_targeted_edits() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("rooms");
    let script = temporary.path().join("systemctl");
    write_executable(
        &script,
        "#!/bin/sh\nprintf 'Id=dst-001.service\\nLoadState=not-found\\nActiveState=inactive\\nSubState=dead\\nJob=0\\nResult=success\\n'\n",
    );
    let mut host = Host::new(&root, temporary.path().join("units"));
    host.systemd.executable = script;
    let mut cluster = crate::rooms::build_template("pure_survival", 1, "token", None, None)
        .unwrap()
        .into_value();
    cluster["blocklist"] = json!("KU_initial_ban\n");
    cluster["adminlist"] = json!("KU_initial_admin\n");
    cluster["whitelist"] = json!("KU_initial_guest\n");
    let definition = Room::new(1, ClusterConfig::from_value(cluster).unwrap()).unwrap();
    let definition = definition
        .edit("/cluster", definition.as_value()["cluster"].take(), false)
        .unwrap()
        .edit("/cluster/settings/max_players", json!(10), false)
        .unwrap();
    host.create(&definition).await.unwrap();
    let room = root.join("001");
    for (name, contents) in [
        ("blocklist.txt", "KU_initial_ban\n"),
        ("adminlist.txt", "KU_initial_admin\n"),
        ("whitelist.txt", "KU_initial_guest\n"),
    ] {
        assert_eq!(std::fs::read_to_string(room.join(name)).unwrap(), contents);
    }
    let first = b"KU_first\xba\xba1790989763\xba\xbaRoom \xff\xba\n";
    let second = b"KU_second\xbaName\xba1790989764\xba\xbaOther room\xba\n";
    let native = [first.as_slice(), second.as_slice()].concat();
    std::fs::write(room.join("blocklist.txt"), &native).unwrap();
    std::fs::write(room.join("adminlist.txt"), b"KU_admin\r\n").unwrap();
    std::fs::write(room.join("whitelist.txt"), b"KU_guest\n").unwrap();
    let loaded = host.load(1).await.unwrap();
    let changed = loaded
        .edit("/cluster/settings/max_players", json!(12), false)
        .unwrap();
    host.edit(&changed).await.unwrap();
    assert_eq!(std::fs::read(room.join("blocklist.txt")).unwrap(), native);
    assert_eq!(
        host.call(1, Request::Blocklist {}).await.unwrap(),
        json!(["KU_first", "KU_second"])
    );
    host.call(
        1,
        Request::Ban {
            userid: "KU_first".into(),
            seconds: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(room.join("blocklist.txt")).unwrap(), native);
    host.call(
        1,
        Request::Ban {
            userid: "KU_new".into(),
            seconds: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read(room.join("blocklist.txt")).unwrap(),
        [&native[..], b"KU_new\n"].concat()
    );
    host.call(
        1,
        Request::Unban {
            userid: "KU_first".into(),
        },
    )
    .await
    .unwrap();
    let remaining = [&second[..], b"KU_new\n"].concat();
    assert_eq!(
        std::fs::read(room.join("blocklist.txt")).unwrap(),
        remaining
    );
    host.call(
        1,
        Request::SetAdmin {
            userid: "KU_newadmin".into(),
            enabled: true,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read(room.join("adminlist.txt")).unwrap(),
        b"KU_admin\r\nKU_newadmin\n"
    );
    assert_eq!(
        std::fs::read(room.join("whitelist.txt")).unwrap(),
        b"KU_guest\n"
    );
    assert_eq!(
        std::fs::read(room.join("blocklist.txt")).unwrap(),
        remaining
    );
}

#[tokio::test]
async fn provisioning_retries_a_rejected_quadlet_and_initializes_permission_lists() {
    let (_temporary, host) = offline_host().await;
    let mut cluster = crate::rooms::build_template("pure_survival", 2, "token", None, None)
        .unwrap()
        .into_value();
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
    assert_eq!(result[0]["result"]["ok"], true, "{result:?}");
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
        let error = host
            .stop(1, true, Duration::from_secs(2))
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(&format!("ActiveState={active}, Result={result}")),
            "{error}"
        );
    }
}

#[tokio::test]
async fn deployment_preflight_and_room_lock_protect_native_edits() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().join("rooms");
    let units = temporary.path().join("units");
    let script = temporary.path().join("systemctl");
    write_executable(
        &script,
        "#!/bin/sh\ncase \"$*\" in *show*) printf 'Id=dst-001.service\\nLoadState=not-found\\nActiveState=inactive\\nSubState=dead\\nJob=0\\nResult=success\\n';; esac\n",
    );
    let mut host = Host::new(&root, &units);
    host.systemd.executable = script;
    host.port_pool = 45000..=45100;
    let cluster =
        crate::rooms::build_template("pure_survival", 1, "test-token", None, None).unwrap();
    let room = host.create(&Room::new(1, cluster).unwrap()).await.unwrap();
    assert_eq!(room.deployment.ports.len(), 4);
    let changed = room
        .edit("/cluster/settings/max_players", json!(12), false)
        .unwrap();
    let guard = RoomLock::try_acquire(root.join("001")).unwrap();
    assert!(host.edit(&changed).await.is_err());
    drop(guard);
    host.edit(&changed).await.unwrap();
    let native = std::fs::read(root.join("001/cluster.ini")).unwrap();
    let dropin = units.join("dst-001.container.d");
    std::fs::create_dir(&dropin).unwrap();
    std::fs::write(
        dropin.join("image.conf"),
        "[Container]\nImage=foreign/image\n",
    )
    .unwrap();
    let changed = changed
        .edit_many(
            &[
                ("/deployment/image", json!("example/new:image")),
                ("/cluster/settings/max_players", json!(13)),
            ],
            &[],
        )
        .unwrap();
    assert!(host.edit(&changed).await.is_err());
    assert_eq!(std::fs::read(root.join("001/cluster.ini")).unwrap(), native);
    std::fs::remove_file(dropin.join("image.conf")).unwrap();
    let unit_path = units.join("dst-001.container");
    let current = std::fs::read_to_string(&unit_path).unwrap();
    let old = current
        .replace("StopSignal=SIGTERM\n", "")
        .replace("StopTimeout=540", "StopTimeout=360")
        .replace("TimeoutStopSec=600", "TimeoutStopSec=420");
    std::fs::write(&unit_path, &old).unwrap();
    assert!(
        host.edit(&changed)
            .await
            .unwrap_err()
            .to_string()
            .contains("unsupported or inconsistent managed Quadlet field: Container.StopSignal")
    );
    assert_eq!(std::fs::read(root.join("001/cluster.ini")).unwrap(), native);
    assert_eq!(std::fs::read_to_string(&unit_path).unwrap(), old);
    std::fs::write(&unit_path, current).unwrap();
    host.edit(&changed).await.unwrap();
    assert!(
        std::fs::read_to_string(unit_path)
            .unwrap()
            .contains("StopSignal=SIGTERM\nStopTimeout=540\n")
    );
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
    assert!(status["configuration_error"].is_string());
    assert_eq!(status["active"], "inactive");
    let dropin = host.quadlet_dir.join("dst-001.container.d");
    std::fs::create_dir(&dropin).unwrap();
    let settings = dropin.join("service.conf");
    std::fs::write(&settings, "[Service]\nRestart=always\n").unwrap();
    host.stop(1, true, Duration::from_secs(2)).await.unwrap();
    let calls = std::fs::read_to_string(&trace).unwrap();
    assert!(calls.contains("--no-block stop -- dst-001.service"));
    assert!(!calls.contains("daemon-reload"));
    assert!(!calls.contains("start --"));
    std::fs::write(settings, "[Container]\nStopSignal=SIGKILL\n").unwrap();
    assert!(
        host.stop(1, false, Duration::from_secs(2))
            .await
            .unwrap_err()
            .to_string()
            .contains("Container.StopSignal")
    );
    assert_eq!(std::fs::read_to_string(trace).unwrap(), calls);
}
