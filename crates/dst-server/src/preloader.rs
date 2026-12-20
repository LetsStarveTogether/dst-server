//! Native snapshot inspection and fixed-target recovery while the whole room is stopped.

use std::collections::BTreeSet;
use std::os::unix::process::ExitStatusExt;
use std::sync::Arc;
use std::time::Duration;

use anyhow::ensure;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::time::{Instant, timeout_at};

use crate::configuration::{self, Cluster};
use crate::driver::{
    ControlEvent, DriverControl, DriverOptions, DriverState, OriginalSnapshot, Recording,
    RecoveryRequest,
};
use crate::files::RoomReader;
use crate::model::{Error, ErrorCode, Result};
use crate::operation::OperationContext;
use crate::process::ExitReport;
use crate::recovery::{
    self, Catalog, Catalogs, FixedTarget, RecoveryErrorReason as Reason, SavedShard, Snapshot,
};
use crate::room::{Room, StoppedOperation, file_error};

pub(crate) struct Receipt {
    nonce: String,
    generation: u64,
    result: std::result::Result<Output, Reason>,
}

pub(crate) enum Output {
    Catalog {
        has_more: Option<bool>,
        session_id: Option<String>,
        latest_world_file: Option<String>,
        snapshots: Option<Vec<Snapshot>>,
    },
    Applied(SavedShard, bool),
}

impl Receipt {
    pub(crate) fn parse(event: ControlEvent, record: &Value) -> Option<Self> {
        let result = match event {
            // Keep malformed fields distinct so catalog validation can report the repair reason.
            ControlEvent::RecoveryCatalog => Ok(Output::Catalog {
                has_more: record["has_more"].as_bool(),
                session_id: record["session_id"].as_str().map(str::to_owned),
                latest_world_file: record["latest_world_file"].as_str().map(str::to_owned),
                snapshots: Vec::<Snapshot>::deserialize(&record["snapshots"]).ok(),
            }),
            ControlEvent::RecoveryApplied => Ok(Output::Applied(
                SavedShard {
                    session_id: record["session_id"].as_str()?.into(),
                    snapshot_id: record["snapshot_id"].as_u64()?,
                    world_file: record["world_file"].as_str()?.into(),
                },
                record["changed"].as_bool()?,
            )),
            ControlEvent::RecoveryFailed => {
                Err(Reason::deserialize(&record["error"]).unwrap_or(Reason::NativeRecoveryFailed))
            }
            _ => return None,
        };
        Some(Self {
            nonce: record["nonce"].as_str()?.into(),
            generation: record["generation"].as_u64()?,
            result,
        })
    }

    pub(crate) fn into_output(self, shard: &str) -> Result<Output> {
        self.result.map_err(|reason| {
            native_error(
                ErrorCode::Conflict,
                "native recovery refused the request",
                shard,
                reason,
            )
        })
    }
}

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

#[cfg(test)]
pub(crate) async fn catalog(room: Arc<Room>, duration: Duration) -> Result<Catalogs> {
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
            RecoveryRequest::Catalog { session_id: None },
            duration,
            cancelled,
        )
        .await?;
        let (catalog, _) =
            parse_catalog(stopped.reader(), &shard.name, record).map_err(file_error)?;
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
            RecoveryRequest::Apply {
                target: saved.clone(),
                original: Some(OriginalSnapshot {
                    snapshot_id: plan.original.snapshot_id,
                    world_file: plan.original.world_file.clone(),
                }),
            },
            duration,
            cancelled,
        )
        .await?;
        parse_applied(&shard.name, saved, record)?;
        recovery::verify_applied(stopped.reader(), &shard.name, plan)
            .map_err(configuration::launch_error)?;
    }
    stopped.record_prepared(&target)
}

async fn native(
    stopped: &StoppedOperation,
    cluster: &Cluster,
    shard: &str,
    request: RecoveryRequest,
    duration: Duration,
    cancelled: &mut oneshot::Receiver<()>,
) -> Result<Output> {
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
    let command = request.mode();
    let options = DriverOptions {
        recording: Recording::OFF,
        control: DriverControl::Recovery(request),
        extra_args: vec!["-skip_update_server_mods".into(), "-offline".into()],
    };
    let nonce = stopped.with_lock(|lock| options.save(lock, [shard]))?;
    let driver = stopped.spawn_driver(cluster, shard, &nonce, options.extra_args)?;
    let outcome = tokio::select! {
        result = timeout_at(deadline, driver.wait()) => match result {
            Ok(Ok(exit)) => {
                if exit_allows_receipt(&exit) {
                    validate_result(driver.snapshot(), driver.take_recovery())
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
        stopped.record_native_error(shard, command, error, state.exit.as_ref());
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
            error.context = crate::model::ErrorContext::Local(Box::new(
                crate::model::LocalDiagnostic::PreloadCleanup {
                    cause: error.context,
                    cleanup_failed: true,
                },
            ));
            Err(error)
        }
    }
}

pub(crate) fn exit_allows_receipt(exit: &ExitReport) -> bool {
    // The offline game can segfault in Shutdown() after publishing a complete receipt.
    (exit.status.success() || exit.status.signal() == Some(libc::SIGSEGV))
        && !exit.forced
        && exit.output_drained
        && exit.protocol_error.is_none()
}

fn validate_result(state: DriverState, receipt: Option<Receipt>) -> Result<Output> {
    let valid = state.failure.is_none()
        && !state.native_ready
        && !state.ready
        && state.health.is_none()
        && !state.has_saved
        && state.generation_changes == 0
        && state.control_count == 1;
    let Some(receipt) = receipt.filter(|_| valid) else {
        return Err(Error::new(
            ErrorCode::Protocol,
            "native preloader loaded a world, changed generation, or produced invalid evidence",
        )
        .recovery(state.shard, Reason::InvalidEvidence));
    };
    if receipt.nonce != state.nonce || Some(receipt.generation) != state.generation {
        return Err(Error::new(
            ErrorCode::Protocol,
            "native preloader returned invalid control evidence",
        )
        .recovery(state.shard, Reason::InvalidEvidence));
    }
    receipt.into_output(&state.shard)
}

fn native_error(code: ErrorCode, message: &str, shard: &str, reason: Reason) -> Error {
    let error = Error::new(code, message).recovery(shard, reason);
    if reason.requires_repair() {
        error.requiring_repair()
    } else {
        error
    }
}

pub(crate) fn parse_applied(
    shard: &str,
    target: &SavedShard,
    record: Output,
) -> Result<(SavedShard, bool)> {
    if let Output::Applied(actual, changed) = record
        && actual.session_id == target.session_id
        && actual.snapshot_id == target.snapshot_id
        && crate::saves::snapshot_file(shard, &target.session_id, &actual.world_file)
            .is_ok_and(|(id, _)| id == target.snapshot_id)
    {
        return Ok((actual, changed));
    }
    Err(Error::new(
        ErrorCode::Protocol,
        "native recovery applied the wrong target",
    )
    .recovery(shard, Reason::InvalidEvidence))
}

pub(crate) fn parse_catalog(
    room: &RoomReader,
    shard: &str,
    record: Output,
) -> anyhow::Result<(Catalog, bool)> {
    let invalid =
        |reason: Reason, message: &str| native_error(ErrorCode::Protocol, message, shard, reason);
    let Output::Catalog {
        has_more: Some(has_more),
        session_id,
        latest_world_file,
        snapshots,
    } = record
    else {
        return Err(invalid(
            Reason::InvalidCatalog,
            "native preloader did not return a snapshot catalog",
        )
        .into());
    };
    let session = session_id
        .filter(|value| recovery::valid_text(value, 128))
        .ok_or_else(|| {
            invalid(
                Reason::MissingSession,
                "native catalog has no valid session",
            )
        })?;
    let latest = latest_world_file.ok_or_else(|| {
        invalid(
            Reason::MissingLatest,
            "native catalog has no latest world file",
        )
    })?;
    let path = |file: &str| {
        crate::saves::snapshot_file(shard, &session, file)
            .map_err(|error| invalid(Reason::InvalidPath, &error.to_string()))
    };
    let (latest_id, _) = path(&latest)?;
    let mut has_latest = false;
    let mut snapshots = snapshots
        .ok_or_else(|| invalid(Reason::InvalidCatalog, "invalid native snapshot entries"))?;
    let mut ids = BTreeSet::new();
    for snapshot in &mut snapshots {
        ensure!(
            snapshot.snapshot_id <= crate::model::MAX_SAFE_INTEGER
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
    Ok((
        Catalog {
            session_id: session,
            latest_world_file: latest,
            snapshots,
        },
        has_more,
    ))
}

#[cfg(test)]
mod tests;
