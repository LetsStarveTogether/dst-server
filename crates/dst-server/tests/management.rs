//! End-to-end management with isolated room files and a disposable service manager.

use std::{fs, path::Path, process::Command, sync::Arc, time::Duration};

use dst_server::{
    ClusterConfig, ErrorCode, LocalHost, Manager, RemoteHost, RoomId, RoomSpec,
    config::ClusterSettings,
    management::{
        BatchOptions, Credentials, Diagnose, GetStatus, HostStatus, LifecycleResult,
        LocalHostOptions, OutcomeState, RestartOptions, RoomOutcome, Stop, StopOptions, Systemd,
    },
    saves::Save,
};
use tokio::time::{sleep, timeout};

#[path = "fixtures/script.rs"]
mod script;

fn local(root: &Path) -> LocalHost {
    let executable = root.join("systemctl");
    script::write_executable(
        &executable,
        r#"#!/bin/sh
base=${0%/*}
for action in "$@"; do
    case "$action" in daemon-reload|show|start|stop|restart) break;; esac
done
for unit in "$@"; do :; done
echo "$action $unit" >> "$base/trace"
case "$action" in
    stop)
        if [ "$unit" = dst-009.service ] && [ -f "$base/reject" ]; then exit 1; fi
        : > "$base/$unit.submitted"
        ;;
    show)
        printf 'Id=%s\nLoadState=loaded\nActiveState=inactive\nJob=0\nResult=success\n' "$unit"
        ;;
esac
if [ "$action" != daemon-reload ]; then
    [ "$unit" = dst-002.service ] && [ -f "$base/$unit.submitted" ] || exit 0
fi
if [ -f "$base/hold-$action" ]; then
    : > "$base/pending"
    while [ -f "$base/hold-$action" ]; do sleep 0.01; done
fi
"#,
    );
    LocalHost::new_with(
        root.join("rooms"),
        LocalHostOptions {
            quadlet_dir: Some(root.join("units")),
            systemd: Systemd {
                executable,
                command_timeout: Duration::from_secs(5),
                ..Default::default()
            },
            ..Default::default()
        },
    )
    .unwrap()
}

fn id(number: u16) -> RoomId {
    RoomId::new("local", number).unwrap()
}

async fn wait_for_pending(path: &Path) {
    while !path.exists() {
        sleep(Duration::from_millis(2)).await;
    }
}

#[tokio::test]
async fn cancelled_create_retains_the_room_until_reload_finishes() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let host = local(root.path());
    let hold = root.path().join("hold-daemon-reload");
    fs::write(&hold, "")?;
    let task = tokio::spawn({
        let host = host.clone();
        async move { host.create(7, RoomSpec::default()).await }
    });
    timeout(
        Duration::from_secs(3),
        wait_for_pending(&root.path().join("pending")),
    )
    .await?;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let short = Duration::from_millis(10);
    assert!(timeout(short, host.wait()).await.is_err());
    assert!(timeout(short, host.get_config(7)).await.is_err());
    let now = chrono::Utc::now();
    let selection =
        dst_server::history::HistorySelection::new([7], now - Duration::from_secs(60), now);
    assert!(timeout(short, host.read_history(selection)).await.is_err());
    fs::remove_file(hold)?;
    timeout(Duration::from_secs(3), host.wait()).await?;
    host.get_config(7).await?;
    Ok(())
}

#[tokio::test]
async fn create_uses_only_configuration_and_patch_preserves_native_files() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let local = local(root.path());
    let source = root.path().join("source");
    let mut config = ClusterConfig {
        token: Some("fixture-token".into()),
        ..Default::default()
    };
    config.settings.max_players = Some(21);
    config.save(&source)?;
    fs::create_dir_all(source.join("Master/save"))?;
    fs::write(source.join("Master/save/player"), "do not import")?;
    let created = local.create(7, &source).await?;
    let save = Save::open(&source).await?;
    assert_eq!(local.create(8, &save).await?.cluster, created.cluster);
    assert_eq!(created.cluster.settings.max_players, Some(21));
    assert!(!serde_json::to_string(&created)?.contains("fixture-token"));
    assert!(!format!("{created:?}").contains("fixture-token"));
    let room = root.path().join("rooms/007");
    assert!(!room.join("Master/save/player").exists());
    assert!(!root.path().join("rooms/008/Master/save/player").exists());
    let key = created.cluster.settings.cluster_key;
    let replacement = local.replace_config(7, ClusterConfig::default()).await?;
    assert_eq!(replacement.token.as_deref(), Some("fixture-token"));
    assert_eq!(replacement.settings.cluster_key, key);

    let lua = room.join("Master/worldgenoverride.lua");
    let script = "local p = 'CUSTOM_FROST'\nreturn { override_enabled=true, preset=p }\n";
    fs::write(&lua, script)?;
    local
        .patch_config(
            7,
            &ClusterSettings {
                max_players: Some(17),
                pvp: Some(false),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(fs::read_to_string(lua)?, script);
    assert_eq!(
        ClusterSettings::from_file(room.join("cluster.ini"))?.max_players,
        Some(17)
    );
    assert_eq!(
        fs::read_to_string(room.join("cluster_token.txt"))?.trim(),
        "fixture-token"
    );
    Ok(())
}

#[tokio::test]
async fn replacement_validates_limits_after_inheriting_the_room() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let local = local(root.path());
    let mut config = ClusterConfig::default();
    config.settings.max_players = Some(32);
    local.create(7, &config).await?;

    config.settings.max_players = None;
    config.settings.whitelist_slots = Some(20);
    let saved = local.replace_config(7, &config).await?;
    assert_eq!(saved.settings.max_players, Some(32));
    assert_eq!(saved.settings.whitelist_slots, Some(20));

    let ini = root.path().join("rooms/007/cluster.ini");
    let before = fs::read(&ini)?;
    config.settings.max_players = Some(16);
    assert!(local.replace_config(7, config).await.is_err());
    assert_eq!(fs::read(ini)?, before);
    Ok(())
}

#[tokio::test]
async fn ordered_changes_stop_after_failure_and_read_failures_stay_per_room() -> anyhow::Result<()>
{
    let root = tempfile::tempdir()?;
    let mut local = local(root.path());
    local.create(7, ClusterConfig::default()).await?;
    local.create(9, RoomSpec::default()).await?;
    fs::write(root.path().join("reject"), "")?;
    let trace = root.path().join("trace");
    fs::write(&trace, "")?;
    let rows = local.batch(&[9, 7], Stop).await?;
    assert_eq!(rows[0].state, OutcomeState::Failed);
    assert_eq!(rows[1].state, OutcomeState::NotStarted);
    assert_eq!(rows[1].submitted, Some(false));
    assert_eq!(fs::read_to_string(&trace)?, "stop dst-009.service\n");

    local.defaults.batch.stop_on_error = Some(true);
    let rows: Vec<RoomOutcome<HostStatus>> = local
        .batch_with(
            &[6, 5],
            GetStatus::default(),
            BatchOptions {
                stop_on_error: Some(false),
                ..Default::default()
            },
        )
        .await?;
    assert!(rows.iter().map(|row| row.room_id.number).eq([6, 5]));
    assert!(
        rows.iter()
            .all(|row| row.result.as_ref().unwrap_err().code == ErrorCode::NotFound)
    );
    local.defaults.lifecycle_timeout = Some(Duration::ZERO);
    assert_eq!(local.stop(7).await.unwrap_err().code, ErrorCode::Invalid);
    let submission = local
        .stop_with(
            7,
            StopOptions {
                wait: false,
                timeout: Some(Duration::from_secs(2)),
            },
        )
        .await?;
    assert!(matches!(submission, LifecycleResult::Submitted(job) if job.number == 7));
    Ok(())
}

#[tokio::test]
async fn list_rooms_keeps_other_nodes_after_a_failed_query() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let broken_root = tempfile::tempdir()?;
    let host = local(root.path());
    host.create(7, RoomSpec::default()).await?;
    let broken = local(broken_root.path()).with_node("broken")?;
    fs::write(broken_root.path().join("units"), "")?;
    let mut manager = Manager::new([host.into(), broken.into()])?;
    manager.defaults.batch.concurrency = Some(1);
    let listings = manager.list_rooms().await?;
    assert!(listings["broken"].is_err());
    let rows = listings["local"].as_ref().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].room_id, id(7));
    assert!(rows[0].result.is_ok());

    manager.defaults.batch.concurrency = Some(0);
    assert_eq!(
        manager.list_rooms().await.unwrap_err().code,
        ErrorCode::Invalid
    );
    Ok(())
}

#[tokio::test]
async fn provision_reloads_only_the_successful_prefix() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let local = local(root.path());
    local.create(8, RoomSpec::default()).await?;
    let trace = root.path().join("trace");
    fs::write(&trace, "")?;
    let manager = Manager::new([local.into()])?;
    let rooms = [7, 8, 9].map(|n| (n, RoomSpec::default()));
    let rows = manager.provision("local", &rooms).await?;
    assert!(rows[0].result.is_ok());
    assert_eq!(rows[1].state, OutcomeState::Failed);
    assert_eq!(rows[2].state, OutcomeState::NotStarted);
    assert_eq!(
        fs::read_to_string(trace)?
            .lines()
            .filter(|line| line.starts_with("daemon-reload"))
            .count(),
        1
    );
    assert!(!root.path().join("rooms/009").exists());
    Ok(())
}

#[tokio::test]
async fn mixed_batches_are_validated_before_any_dispatch() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let mut local = local(root.path());
    local.create(7, ClusterConfig::default()).await?;
    let trace = root.path().join("trace");
    fs::write(&trace, "")?;
    let cert = root.path().join("cert.pem");
    let key = root.path().join("key.pem");
    let output = Command::new("openssl")
        .args([
            "req",
            "-x509",
            "-newkey",
            "ec",
            "-pkeyopt",
            "ec_paramgen_curve:prime256v1",
            "-nodes",
            "-subj",
            "/CN=localhost",
            "-keyout",
        ])
        .arg(&key)
        .arg("-out")
        .arg(&cert)
        .output()?;
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let remote = RemoteHost::new(
        "east",
        "127.0.0.1",
        listener.local_addr()?.port(),
        &Credentials {
            ca: cert.clone(),
            cert,
            key,
        },
    )?;
    let targets = [id(7), RoomId::new("east", 7)?];
    local.defaults.lifecycle_timeout = Some(Duration::from_secs(300));
    let manager = Manager::new([local.into(), remote.into()])?;
    let restart = RestartOptions {
        timeout: Some(Duration::from_secs(1201)),
        ..Default::default()
    };
    assert_eq!(
        manager.batch(&targets, restart).await.unwrap_err().code,
        ErrorCode::Invalid
    );
    assert_eq!(
        manager.batch(&targets, Diagnose).await.unwrap_err().code,
        ErrorCode::Unsupported
    );
    assert!(manager.batch(&[id(7), id(7)], Stop).await.is_err());
    assert!(
        manager
            .batch(&[id(7), RoomId::new("absent", 8)?], Stop)
            .await
            .is_err()
    );
    assert!(RoomId::new(" local", 0).is_err());
    assert!(RoomId::new("local", 300).is_err());
    assert!(
        manager
            .create(&targets[1], RoomSpec::default())
            .await
            .is_err()
    );
    let rows = manager
        .batch_with(
            &targets,
            Stop,
            BatchOptions {
                timeout: Some(Duration::ZERO),
                ..Default::default()
            },
        )
        .await?;
    assert!(
        rows.iter()
            .all(|row| row.state == OutcomeState::NotStarted && row.submitted == Some(false))
    );
    assert!(fs::read(&trace)?.is_empty());
    assert!(
        timeout(Duration::from_millis(5), listener.accept())
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn cancellation_retains_receipts_and_in_flight_jobs_hold_their_room() -> anyhow::Result<()> {
    let root = tempfile::tempdir()?;
    let local = local(root.path());
    for number in [1, 2] {
        local.create(number, ClusterConfig::default()).await?;
    }
    let manager = Arc::new(Manager::new([local.into()])?);
    let waiting = root.path().join("pending");
    let trace = root.path().join("trace");
    for (stage, submitted) in [("stop", None), ("show", Some(true))] {
        let hold = root.path().join(format!("hold-{stage}"));
        fs::write(&hold, "")?;
        fs::write(&trace, "")?;
        let batch = tokio::spawn({
            let manager = manager.clone();
            let waiting = waiting.clone();
            async move {
                let targets: Vec<_> = (1..=121).map(id).collect();
                let cancel = wait_for_pending(&waiting);
                manager
                    .batch_cancellable(&targets, Stop, BatchOptions::default(), cancel)
                    .await
            }
        });
        let completed = timeout(Duration::from_secs(3), batch).await?;
        let rows = completed??;
        assert!(rows[0].result.is_ok());
        assert_eq!(rows[1].state, OutcomeState::Unknown);
        assert_eq!(rows[1].submitted, submitted);
        assert!(
            rows[2..]
                .iter()
                .all(|row| row.state == OutcomeState::NotStarted && row.submitted == Some(false))
        );

        let calls = fs::read_to_string(&trace)?;
        assert_eq!(calls.matches("stop dst-002.service").count(), 1);
        let queued = manager
            .batch_with(
                &[id(2)],
                GetStatus::default(),
                BatchOptions {
                    timeout: Some(Duration::from_millis(15)),
                    ..Default::default()
                },
            )
            .await?;
        assert_eq!(queued[0].state, OutcomeState::NotStarted);
        assert_eq!(
            queued[0].result.as_ref().unwrap_err().code,
            ErrorCode::Timeout
        );
        assert_eq!(fs::read_to_string(&trace)?, calls);
        assert!(
            timeout(Duration::from_millis(5), manager.wait())
                .await
                .is_err()
        );
        fs::remove_file(hold)?;
        timeout(Duration::from_secs(3), manager.wait()).await?;
        fs::remove_file(&waiting)?;
        assert_eq!(manager.get_status(&id(2)).await?.number, 2);
        assert_eq!(
            fs::read_to_string(&trace)?
                .matches("stop dst-002.service")
                .count(),
            1
        );
    }
    Ok(())
}
