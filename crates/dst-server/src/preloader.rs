//! Native snapshot inspection and fixed-target recovery while the whole room is stopped.

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use anyhow::ensure;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::time::{Instant, timeout_at};

use crate::operation::OperationContext;

use crate::configuration::{self, Cluster};
use crate::driver::{DriverOptions, DriverState, TelemetryProfile};
use crate::files::RoomReader;
use crate::model::{Error, ErrorCode, Result};
use crate::recovery::{
    self, Catalog, Catalogs, FixedTarget, RecoveryErrorReason as Reason, Snapshot,
};
use crate::room::{Room, StoppedOperation, file_error};

/// The worker keeps the room stopped until every native child has been reaped,
/// including when its caller drops the future.
async fn while_stopped<T: Send + 'static, F: Future<Output = Result<T>> + Send + 'static>(
    room: Arc<Room>,
    work: impl FnOnce(StoppedOperation, oneshot::Receiver<()>) -> F,
) -> Result<T> {
    let stopped = room.while_stopped().await?;
    let (_cancel, cancelled) = oneshot::channel();
    tokio::spawn(work(stopped, cancelled))
        .await
        .map_err(|error| {
            Error::new(
                ErrorCode::Internal,
                format!("native preloader worker stopped: {error}"),
            )
        })?
}

pub async fn catalog(room: Arc<Room>, duration: Duration) -> Result<Catalogs> {
    while_stopped(room, move |stopped, mut cancelled| async move {
        let cluster = configuration::launch_topology(stopped.reader())?;
        catalog_stopped(&stopped, &cluster, duration, &mut cancelled).await
    })
    .await
}

pub(crate) async fn recover(
    room: Arc<Room>,
    duration: Duration,
    context: Option<OperationContext>,
) -> Result<()> {
    while_stopped(room, move |stopped, mut cancelled| async move {
        let cluster = configuration::launch_topology(stopped.reader())?;
        let required: BTreeSet<_> = cluster
            .shards
            .iter()
            .map(|shard| shard.name.clone())
            .collect();
        let pinned = match stopped
            .with_lock(|lock| Ok(recovery::for_start(lock).map_err(configuration::launch_error)?))?
        {
            recovery::RecoveryState::Pinned { target } => Some(target),
            recovery::RecoveryState::Confirmed { .. } => None,
            _ => return Ok(()),
        };
        let catalogs = catalog_stopped(&stopped, &cluster, duration, &mut cancelled).await?;
        stopped.check_interrupted()?;
        let (target, pending) = match pinned {
            Some(target) => {
                let pending = recovery::replay_shards(stopped.reader(), &target, &catalogs)
                    .map_err(configuration::launch_error)?;
                (target, pending)
            }
            None => {
                let Some(target) = stopped.with_lock(|lock| {
                    Ok(recovery::select_target(lock, &required, &catalogs)
                        .map_err(configuration::launch_error)?)
                })?
                else {
                    return Ok(());
                };
                // The room stayed stopped since both signatures were measured.
                let pending = target
                    .shards
                    .iter()
                    .filter(|(_, shard)| {
                        shard.original.snapshot_id != target.snapshot_id
                            || shard.before != shard.after
                    })
                    .map(|(name, _)| name.clone())
                    .collect();
                (target, pending)
            }
        };
        stopped.record_target(&target, context.as_ref());
        apply_stopped(
            &stopped,
            &cluster,
            target,
            pending,
            duration,
            &mut cancelled,
        )
        .await
    })
    .await
}

async fn catalog_stopped(
    stopped: &StoppedOperation,
    cluster: &Cluster,
    duration: Duration,
    cancelled: &mut oneshot::Receiver<()>,
) -> Result<Catalogs> {
    let mut catalogs = Catalogs::new();
    for shard in &cluster.shards {
        let record = native(
            stopped,
            cluster,
            &shard.name,
            json!({"mode":"catalog"}),
            duration,
            cancelled,
        )
        .await?;
        let catalog = parse_catalog(stopped.reader(), &shard.name, &record).map_err(file_error)?;
        catalogs.insert(shard.name.clone(), catalog);
    }
    Ok(catalogs)
}

async fn apply_stopped(
    stopped: &StoppedOperation,
    cluster: &Cluster,
    target: FixedTarget,
    pending: BTreeSet<String>,
    duration: Duration,
    cancelled: &mut oneshot::Receiver<()>,
) -> Result<()> {
    for shard in cluster
        .shards
        .iter()
        .filter(|shard| pending.contains(&shard.name))
    {
        let plan = &target.shards[&shard.name];
        let saved = &plan.target;
        let record = native(
            stopped,
            cluster,
            &shard.name,
            json!({
                "mode":"apply", "session_id":saved.session_id,
                "snapshot_id":saved.snapshot_id, "world_file":saved.world_file,
                "original_id":plan.original.snapshot_id, "original_file":plan.original.world_file,
            }),
            duration,
            cancelled,
        )
        .await?;
        let file_id = record["world_file"].as_str().and_then(|file| {
            crate::saves::snapshot_file(&shard.name, &saved.session_id, file)
                .ok()
                .map(|(id, _)| id)
        });
        if record["event"] != "recovery_applied"
            || record["session_id"].as_str() != Some(&saved.session_id)
            || record["snapshot_id"].as_u64() != Some(saved.snapshot_id)
            || file_id != Some(saved.snapshot_id)
            || !record["changed"].is_boolean()
        {
            return Err(Error::new(
                ErrorCode::Protocol,
                "native recovery receipt differs from the persisted target",
            )
            .with_details(json!({"shard":shard.name, "reason":Reason::InvalidEvidence})));
        }
        recovery::verify_applied(stopped.reader(), &shard.name, plan)
            .map_err(configuration::launch_error)?;
    }
    stopped.record_prepared(&target)
}

async fn native(
    stopped: &StoppedOperation,
    cluster: &Cluster,
    shard: &str,
    request: Value,
    duration: Duration,
    cancelled: &mut oneshot::Receiver<()>,
) -> Result<Value> {
    stopped.check_interrupted()?;
    if !matches!(
        cancelled.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ) {
        return Err(Error::shutdown(ErrorCode::Unknown));
    }
    if duration.is_zero() {
        return Err(Error::invalid(
            "timeout",
            "preloader timeout must be positive",
        ));
    }
    let deadline = Instant::now()
        .checked_add(duration)
        .ok_or_else(|| Error::invalid("timeout", "preloader timeout is too large"))?;
    let options = DriverOptions {
        profile: TelemetryProfile::Off,
        control: json!({"recovery":request}),
        extra_args: vec!["-skip_update_server_mods".into(), "-offline".into()],
    };
    let command = request["mode"].clone();
    let nonce = stopped.with_lock(|lock| options.save(lock, [shard]))?;
    let driver = stopped.spawn_driver(cluster, shard, &nonce, options.extra_args)?;
    let outcome = tokio::select! {
        result = timeout_at(deadline, driver.wait()) => match result {
            Ok(Ok(exit)) => {
                if exit.status.success() && !exit.forced && exit.output_drained && exit.protocol_error.is_none() {
                    validate_result(&driver.snapshot())
                } else {
                    Err(Error::new(ErrorCode::Transport, "native preloader did not exit cleanly").with_details(json!({"shard":shard,"reason":Reason::UncleanExit,"returncode":exit.returncode(),"forced":exit.forced,"output_drained":exit.output_drained})))
                }
            },
            Ok(Err(error)) => Err(Error::new(ErrorCode::Transport, error.to_string())),
            Err(_) => Err(Error::new(ErrorCode::Timeout, "native preloader deadline expired")),
        },
        _ = cancelled => Err(Error::shutdown(ErrorCode::Unknown)),
        _ = stopped.interrupted() => Err(Error::shutdown(ErrorCode::Unknown)),
    };
    // Driver owns its process supervisor. Always await it here before releasing the
    // stopped-operation guard, including on timeout or cancellation.
    let cleanup = driver.kill().await;
    if let Err(error) = &outcome {
        let state = driver.snapshot();
        stopped.record_native_error(shard, &command, error, state.exit.as_ref());
    }
    match (outcome, cleanup) {
        (result, Ok(_)) => result,
        (Ok(_), Err(cleanup)) => Err(Error::new(
            ErrorCode::Transport,
            format!("native preloader cleanup failed: {cleanup}"),
        )),
        (Err(mut error), Err(cleanup)) => {
            error.message = format!(
                "{}; native preloader cleanup failed: {cleanup}",
                error.message
            );
            error.details["cleanup_failed"] = Value::Bool(true);
            Err(error)
        }
    }
}

fn validate_result(state: &DriverState) -> Result<Value> {
    let valid = state.failure.is_none()
        && !state.native_ready
        && !state.ready
        && state.health.is_none()
        && state.last_native_save.is_none()
        && state.generation_changes == 0
        && state.control_count == 1;
    let Some(record) = state.last_control.as_ref().filter(|_| valid) else {
        return Err(Error::new(
            ErrorCode::Protocol,
            "native preloader loaded a world, changed generation, or produced invalid evidence",
        )
        .with_details(json!({"shard":state.shard, "reason":Reason::InvalidEvidence})));
    };
    if record["event"] == "recovery_failed" {
        let reason: Reason =
            serde_json::from_value(record["error"].clone()).unwrap_or(Reason::NativeRecoveryFailed);
        return Err(native_error(
            ErrorCode::Conflict,
            "native recovery refused the request",
            &state.shard,
            reason,
        ));
    }
    if !matches!(
        record["event"].as_str(),
        Some("recovery_catalog" | "recovery_applied")
    ) || record["nonce"] != state.nonce
        || record["generation"].as_u64() != state.generation
    {
        return Err(Error::new(
            ErrorCode::Protocol,
            "native preloader returned invalid control evidence",
        )
        .with_details(json!({"shard":state.shard, "reason":Reason::InvalidEvidence})));
    }
    Ok(record.clone())
}

fn native_error(code: ErrorCode, message: &str, shard: &str, reason: Reason) -> Error {
    let error = Error::new(code, message).with_details(json!({"shard":shard,"reason":reason}));
    if reason.requires_repair() {
        error.requiring_repair()
    } else {
        error
    }
}

fn parse_catalog(room: &RoomReader, shard: &str, record: &Value) -> anyhow::Result<Catalog> {
    let invalid =
        |reason: Reason, message: &str| native_error(ErrorCode::Protocol, message, shard, reason);
    ensure!(
        record["event"] == "recovery_catalog" && record["has_more"].is_boolean(),
        invalid(
            Reason::InvalidCatalog,
            "native preloader did not return a snapshot catalog"
        )
    );
    let session = record["session_id"]
        .as_str()
        .filter(|value| valid_text(value, 128))
        .ok_or_else(|| {
            invalid(
                Reason::MissingSession,
                "native catalog has no valid session",
            )
        })?;
    let latest = record["latest_world_file"].as_str().ok_or_else(|| {
        invalid(
            Reason::MissingLatest,
            "native catalog has no latest world file",
        )
    })?;
    let path = |file: &str| {
        crate::saves::snapshot_file(shard, session, file)
            .map_err(|error| invalid(Reason::InvalidPath, &error.to_string()))
    };
    let (latest_id, _) = path(latest)?;
    let mut has_latest = false;
    let mut snapshots: Vec<Snapshot> = serde_json::from_value(record["snapshots"].clone())
        .map_err(|_| invalid(Reason::InvalidCatalog, "invalid native snapshot entries"))?;
    let mut ids = BTreeSet::new();
    for snapshot in &mut snapshots {
        ensure!(
            snapshot.snapshot_id > 0
                && snapshot.snapshot_id <= crate::model::MAX_SAFE_INTEGER
                && ids.insert(snapshot.snapshot_id),
            invalid(
                Reason::InvalidCatalog,
                "invalid or duplicate native snapshot identity"
            )
        );
        if let Some(file) = &snapshot.world_file {
            let (id, world) = path(file)?;
            ensure!(
                id == snapshot.snapshot_id,
                invalid(
                    Reason::InvalidCatalog,
                    "native world file and snapshot number disagree"
                )
            );
            let usable = recovery::nonempty_world_file(room, &world);
            if id == latest_id {
                ensure!(
                    usable,
                    invalid(
                        Reason::MissingWorldFile,
                        "latest native world file is missing, unreadable or empty"
                    )
                );
                has_latest = true;
            } else if !usable {
                snapshot.world_file = None;
            } else {
                ensure!(
                    id < latest_id,
                    invalid(
                        Reason::InvalidCatalog,
                        "native catalog has world files newer than the selected snapshot"
                    )
                );
            }
        }
    }
    ensure!(
        has_latest,
        invalid(
            Reason::MissingLatest,
            "native latest world file is absent from its catalog"
        )
    );
    Ok(Catalog {
        session_id: session.into(),
        latest_world_file: latest.into(),
        snapshots,
    })
}

fn valid_text(value: &str, limit: usize) -> bool {
    !value.is_empty() && value.len() <= limit && !value.chars().any(char::is_control)
}

#[cfg(test)]
mod tests;
