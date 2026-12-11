//! Node-local authorization, room queues and dispatch to the existing host.

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use anyhow::{Result, ensure};
use tokio::{
    sync::{Mutex, MutexGuard},
    time::timeout,
};

use super::{Command, Response, ServerResponse};
use crate::{
    history::CheckpointMismatch,
    host::{Host, HostOperation},
    logs::JournalCursorError,
    model::{self, Error, ErrorCode, PublicError, Request},
    rooms::{Catalog, MAX_ROOM_SLOT},
};

pub struct Deployment {
    pub catalog: Cow<'static, Catalog>,
    pub token: String,
    pub cluster_key: Option<String>,
}

pub struct Service {
    host: Arc<Host>,
    rooms: BTreeMap<u16, Mutex<()>>,
    allow: BTreeSet<String>,
    deployment: Option<Deployment>,
}

pub(crate) const OPERATIONS: &[&str] = &[
    "list",
    "status",
    "public_info",
    "start",
    "stop",
    "gentleman_shutdown",
    "restart",
    "wait_ready",
    "update_mods",
    "set_policy",
    "deploy",
    "history",
    "player_stats",
    "activity",
    "backup_activity",
    "export",
    "call.save",
    "call.rollback",
    "call.rollback_to_day",
    "call.rollback_to_snapshot",
    "call.regenerate",
    "call.list_snapshots",
    "call.announce",
    "call.pause",
    "call.reset",
    "call.health",
    "call.presence",
    "call.list_players",
];

fn call_name(request: &Request) -> model::Result<&'static str> {
    let method = request.method();
    OPERATIONS
        .iter()
        .copied()
        .find(|operation| operation.strip_prefix("call.") == Some(method))
        .ok_or_else(denied)
}

impl HostOperation {
    fn remote_name(&self) -> model::Result<&'static str> {
        Ok(match self {
            Self::Status { .. } => "status",
            Self::PublicInfo { .. } => "public_info",
            Self::Start(_) => "start",
            Self::Stop(_) => "stop",
            Self::GentlemanShutdown { .. } => "gentleman_shutdown",
            Self::Restart(_) => "restart",
            Self::WaitReady { .. } => "wait_ready",
            Self::UpdateMods { .. } => "update_mods",
            Self::SetPolicy { .. } => "set_policy",
            Self::Call { request } => call_name(request)?,
            Self::Edit { .. } | Self::Diagnose => return Err(denied()),
        })
    }

    pub(super) fn validate_remote_arguments(&self) -> Result<()> {
        self.remote_name()?;
        self.validate()?;
        check_wait(self).map_err(Into::into)
    }
}

fn denied() -> Error {
    Error::new(
        ErrorCode::Unsupported,
        "room or operation not allowed on this node",
    )
    .with_public(PublicError {
        submitted: Some(false),
        ..Default::default()
    })
}

fn check_wait(operation: &HostOperation) -> model::Result<()> {
    let (field, seconds) = match operation {
        HostOperation::Start(options)
        | HostOperation::Stop(options)
        | HostOperation::Restart(options) => ("timeout", options.timeout),
        HostOperation::WaitReady { timeout } => ("timeout", *timeout),
        HostOperation::GentlemanShutdown { delay, .. } => ("delay", *delay),
        HostOperation::Call {
            request: request @ Request::Announce { .. },
        } => (
            "completion_timeout",
            request.completion_timeout()?.as_secs_f64(),
        ),
        // Mod maintenance has its own longer deadline. Only the notice is client-controlled.
        HostOperation::UpdateMods {
            notice: Some(notice),
            ..
        } => ("notice.delay", notice.delay),
        _ => return Ok(()),
    };
    if seconds <= 1200.0 {
        Ok(())
    } else {
        Err(Error::invalid(field, "remote wait exceeds 1200 seconds"))
    }
}

// Host errors can include paths and subprocess output, even after a successful write.
const HOST_FAILURE: &str = "host operation failed";

fn host_error(error: impl Into<anyhow::Error>) -> Error {
    match error.into().downcast::<Error>() {
        Ok(mut error) => {
            error.message = HOST_FAILURE.into();
            error
        }
        Err(error) if error.is::<JournalCursorError>() => {
            Error::new(ErrorCode::StaleReference, HOST_FAILURE)
        }
        Err(error) if error.is::<CheckpointMismatch>() => {
            Error::new(ErrorCode::Invalid, HOST_FAILURE)
        }
        Err(_) => Error::new(ErrorCode::Internal, HOST_FAILURE),
    }
}

impl Service {
    pub fn new(
        host: Arc<Host>,
        rooms: Option<Vec<u16>>,
        allow: Vec<String>,
        deployment: Option<Deployment>,
    ) -> Result<Self> {
        ensure!(
            !allow.is_empty(),
            Error::new(ErrorCode::Unsupported, "specify allowed remote operations")
        );
        if let Some(deployment) = &deployment {
            ensure!(
                !deployment.token.trim().is_empty(),
                "empty deployment token"
            );
        }
        for name in &allow {
            ensure!(
                OPERATIONS.contains(&name.as_str()),
                Error::new(
                    ErrorCode::Unsupported,
                    format!("unsupported remote operation {name}")
                )
            );
            ensure!(
                name != "deploy" || deployment.is_some(),
                "deploy requires node deployment settings"
            );
        }
        let mut queues = BTreeMap::new();
        for number in rooms.unwrap_or_else(|| (0..=MAX_ROOM_SLOT).collect()) {
            host.rooms.path(number)?;
            queues.entry(number).or_insert_with(|| Mutex::new(()));
        }
        Ok(Self {
            host,
            rooms: queues,
            allow: allow.into_iter().collect(),
            deployment,
        })
    }

    fn require(&self, operation: &str) -> model::Result<()> {
        if self.allow.contains(operation) {
            Ok(())
        } else {
            Err(denied())
        }
    }

    fn room(&self, number: u16) -> model::Result<&Mutex<()>> {
        self.rooms.get(&number).ok_or_else(denied)
    }

    async fn lock(&self, number: u16) -> model::Result<MutexGuard<'_, ()>> {
        timeout(super::QUEUE_TIMEOUT, self.room(number)?.lock())
            .await
            .map_err(|_| {
                Error::new(ErrorCode::Busy, "room queue timed out before submission").with_public(
                    PublicError {
                        number: Some(number),
                        submitted: Some(false),
                        ..Default::default()
                    },
                )
            })
    }

    pub(super) async fn dispatch(&self, command: Command) -> model::Result<ServerResponse> {
        Ok(match command {
            Command::List => {
                self.require("list")?;
                let numbers: Vec<_> = self.rooms.keys().copied().collect();
                let mut rows = self
                    .host
                    .batch(&numbers, &HostOperation::Status { game: false })
                    .await
                    .map_err(host_error)?;
                // Status checks the ownership marker before contacting systemd.
                rows.retain_mut(|row| match &mut row.result {
                    Ok(_) => true,
                    Err(error) if error.code == ErrorCode::NotFound => false,
                    Err(error) => {
                        error.message = HOST_FAILURE.into();
                        true
                    }
                });
                Response::List(rows)
            }
            Command::Operate { number, request } => {
                self.require(request.remote_name()?)?;
                check_wait(&request)?;
                let _guard = self.lock(number).await?;
                let reply = self
                    .host
                    .operate(number, &request)
                    .await
                    .map_err(host_error)?;
                Response::Operation(reply)
            }
            Command::Deploy { number } => {
                self.require("deploy")?;
                let _guard = self.lock(number).await?;
                let deployment = self.deployment.as_ref().ok_or_else(denied)?;
                let room = deployment
                    .catalog
                    .fleet_room(
                        number,
                        Some(&deployment.token),
                        deployment.cluster_key.as_deref(),
                    )
                    .map_err(host_error)?;
                let room = self.host.create(&room).await.map_err(host_error)?;
                Response::Deployed(room.public_info(None).map_err(host_error)?)
            }
            Command::Stats { query } => {
                self.require("player_stats")?;
                let mut stats = self
                    .host
                    .player_stats_for(query, |n| self.room(n).map(|_| ()))
                    .await
                    .map_err(host_error)?;
                stats.redact();
                Response::Stats(stats)
            }
            Command::Activity { number, options } => {
                self.require("activity")?;
                self.room(number)?;
                Response::Activity(
                    self.host
                        .activity_page(number, *options)
                        .await
                        .map_err(host_error)?,
                )
            }
            Command::BackupActivity { number } => {
                self.require("backup_activity")?;
                self.room(number)?;
                let slot = super::transfer_slot()?;
                Response::Archive((
                    self.host
                        .backup_activity(number)
                        .await
                        .map_err(host_error)?,
                    slot,
                ))
            }
            Command::History { query } => {
                self.require("history")?;
                for &number in &query.selection.rooms {
                    self.room(number)?;
                }
                let mut page = self.host.history_page(*query).await.map_err(host_error)?;
                page.reader.executable = "journalctl".into();
                if !page.diagnostics.is_empty() {
                    page.diagnostics = "journal diagnostics withheld by host".into();
                }
                Response::History(Box::new(page))
            }
            Command::Export { number, options } => {
                self.require("export")?;
                let _guard = self.lock(number).await?;
                let transfer = super::transfer_slot()?;
                let archive = self
                    .host
                    .export(number, options)
                    .await
                    .map_err(host_error)?;
                Response::Archive((archive, transfer))
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::HostReply;
    use futures::{FutureExt, poll};
    use serde_json::json;
    use std::{fs, pin::pin};

    fn rejection(result: model::Result<ServerResponse>) -> Error {
        result.err().expect("expected rejection")
    }

    fn operate(number: u16, request: HostOperation) -> Command {
        Command::Operate {
            number,
            request: Box::new(request),
        }
    }

    #[test]
    fn requires_explicit_supported_permissions() {
        let host = Arc::new(Host::new("rooms", "units"));
        let service = |names: &[&str]| {
            Service::new(
                host.clone(),
                None,
                names.iter().map(|s| s.to_string()).collect(),
                None,
            )
        };
        let unsupported = |names: &[&str]| {
            let error = service(names).err().unwrap().downcast::<Error>().unwrap();
            assert_eq!(error.code, ErrorCode::Unsupported);
        };
        unsupported(&[]);
        for name in [
            "*",
            "call",
            "call.execute_all",
            "call.gentleman_shutdown",
            "call.read_configuration",
            "call.configure",
            "call.edit_configuration",
            "edit",
            "diagnose",
        ] {
            unsupported(&["status", name]);
        }
        assert!(service(&["deploy"]).is_err());
        let deployment = Deployment {
            catalog: Cow::Owned(Catalog::default()),
            token: "  ".into(),
            cluster_key: None,
        };
        assert!(Service::new(host.clone(), None, vec!["deploy".into()], Some(deployment)).is_err());
        assert!(Service::new(host, Some(vec![300]), vec!["status".into()], None).is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn remote_wait_limits_apply_before_joining_the_room_queue() -> Result<()> {
        let service = Service::new(
            Arc::new(Host::new("rooms", "units")),
            Some(vec![1]),
            [
                "start",
                "gentleman_shutdown",
                "wait_ready",
                "update_mods",
                "call.announce",
            ]
            .map(String::from)
            .into(),
            None,
        )?;
        let _held = service.lock(1).await?;
        let request = HostOperation::WaitReady { timeout: f64::NAN };
        let error = rejection(service.dispatch(operate(1, request)).await);
        assert_eq!(error.code, ErrorCode::Invalid);
        for seconds in [1200.0, 1200.5] {
            for request in [
                json!({"operation": "start", "timeout": seconds}),
                json!({"operation": "gentleman_shutdown", "message": "soon", "delay": seconds}),
                json!({"operation": "wait_ready", "timeout": seconds}),
                json!({"operation": "update_mods", "notice": {"template": "soon", "delay": seconds}}),
                json!({"operation": "call", "request": {"method": "announce", "arguments": {
                    "message": "hello", "count": 2, "interval": seconds - 120.0
                }}}),
            ] {
                let request: HostOperation = serde_json::from_value(request)?;
                request.validate()?;
                assert_eq!(request.validate_remote().is_ok(), seconds == 1200.0);
                let start = tokio::time::Instant::now();
                let error = rejection(service.dispatch(operate(1, request)).await);
                if seconds == 1200.0 {
                    assert_eq!(error.code, ErrorCode::Busy);
                    assert_eq!(error.public().unwrap().submitted, Some(false));
                    assert_eq!(start.elapsed().as_secs(), 30);
                } else {
                    assert_eq!(error.code, ErrorCode::Invalid);
                    assert!(start.elapsed().is_zero());
                }
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn checks_nested_calls_and_every_selected_room_before_dispatch() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let service = Service::new(
            Arc::new(Host::new(temp.path(), temp.path().join("units"))),
            Some(vec![1]),
            ["stop", "call.save", "history", "export"]
                .map(String::from)
                .into(),
            None,
        )?;
        let call = |number, request| operate(number, HostOperation::Call { request });
        // A permitted save reaches the host, where the unit is missing.
        assert_eq!(
            rejection(service.dispatch(call(1, Request::Save {})).await).code,
            ErrorCode::NotFound
        );
        for command in [
            Command::List,
            operate(1, HostOperation::Diagnose),
            operate(
                1,
                HostOperation::GentlemanShutdown {
                    message: "soon".into(),
                    interval: 5.0,
                    delay: 10.0,
                },
            ),
            operate(
                1,
                HostOperation::Edit {
                    changes: vec![],
                    unset: vec!["/template".into()],
                },
            ),
            call(2, Request::Save {}),
            call(1, Request::Rollback { count: 1 }),
            call(1, Request::ReadConfiguration {}),
            call(
                1,
                Request::ExecuteAll {
                    source: String::new(),
                },
            ),
            Command::History {
                query: serde_json::from_value(json!({
                    "selection":{"rooms":[1,2], "since":"2026-01-01T00:00:00Z", "until":"2026-01-02T00:00:00Z"},
                    "checkpoint": {"scope":"other-reader"},
                    "page_size": 1
                }))?,
            },
            Command::Export {
                number: 2,
                options: Default::default(),
            },
        ] {
            assert_eq!(
                rejection(service.dispatch(command).await).code,
                ErrorCode::Unsupported
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn history_distinguishes_unavailable_cursors_from_mismatched_checkpoints() -> Result<()> {
        let mut host = Host::new("rooms", "units");
        host.journals.executable = "/bin/true".into();
        let service = Service::new(Arc::new(host), Some(vec![1]), vec!["history".into()], None)?;
        let selection =
            json!({"rooms":[1], "since":"2026-01-01T00:00:00Z", "until":"2026-01-02T00:00:00Z"});
        let first = service
            .host
            .history_page(serde_json::from_value(json!({
                "selection": selection, "page_size": 1
            }))?)
            .await?;
        for (scope, expected) in [
            (first.checkpoint.scope.as_str(), ErrorCode::StaleReference),
            ("other-reader", ErrorCode::Invalid),
        ] {
            let query = serde_json::from_value(json!({
                "selection": selection, "page_size": 1,
                "checkpoint": {"scope": scope, "cursor": "expired"},
            }))?;
            let error = rejection(service.dispatch(Command::History { query }).await);
            assert_eq!(error, Error::new(expected, HOST_FAILURE));
        }
        Ok(())
    }

    #[tokio::test]
    async fn deploy_orders_its_room_and_list_isolates_authorized_failures() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let mut host = Host::new(root.join("rooms"), root.join("units"));
        host.systemd.executable = root.join("systemctl");
        crate::test_support::write_executable(
            &host.systemd.executable,
            include_str!("../../tests/fixtures/fleet_systemctl.py"),
        );
        fs::write(
            root.join("systemd-counts.json"),
            r#"{"active":0,"peak":0,"started":0,"finished":0}"#,
        )?;
        let service = Service::new(
            Arc::new(host),
            Some(vec![2, 1, 0]),
            ["deploy", "list", "status"].map(String::from).into(),
            Some(Deployment {
                catalog: Cow::Owned(Catalog::from_value(json!({
                    "templates":[{"name":"custom","parts":["FOREST"],"rooms":[[1,3]]}]
                }))?),
                token: "private-token".into(),
                cluster_key: Some("private-key".into()),
            }),
        )?;
        assert_eq!(
            rejection(service.dispatch(Command::Deploy { number: 3 }).await).code,
            ErrorCode::Unsupported
        );
        let status =
            |number| service.dispatch(operate(number, HostOperation::Status { game: false }));
        let mut deploy = pin!(service.dispatch(Command::Deploy { number: 1 }));
        assert!(poll!(&mut deploy).is_pending());
        let mut queued = pin!(status(1));
        assert!(poll!(&mut queued).is_pending());
        let mut repeated = pin!(service.dispatch(Command::Deploy { number: 1 }));
        assert!(poll!(&mut repeated).is_pending());
        assert_eq!(
            rejection(status(2).now_or_never().unwrap()).code,
            ErrorCode::NotFound
        );
        let Response::Deployed(info) = deploy.await? else {
            panic!()
        };
        // Poll the last arrival first. It must still wait for the older status request.
        assert!(poll!(&mut repeated).is_pending());
        assert_eq!(info.template.as_deref(), Some("custom"));
        let saved = service.host.rooms.load(1)?;
        assert_eq!(info, saved.public_info(None)?);
        let Response::Operation(HostReply::Status(status)) = queued.await? else {
            panic!()
        };
        assert_eq!(status.number, 1);
        assert!(repeated.await.is_err());

        fs::create_dir(root.join("units/dst-000.container"))?;
        fs::create_dir(root.join("units/dst-003.container"))?;
        let Response::List(rows) = service.dispatch(Command::List).await? else {
            panic!()
        };
        assert!(rows.iter().map(|row| row.number).eq([0, 1]));
        let error = rows[0].result.as_ref().unwrap_err();
        assert_eq!(error.message, HOST_FAILURE);
        assert!(error.context.is_empty());
        let Ok(HostReply::Status(listed)) = &rows[1].result else {
            panic!()
        };
        assert_eq!(listed.number, status.number);
        assert_eq!(listed.service, status.service);

        fs::remove_dir(root.join("units/dst-000.container"))?;
        fs::remove_dir(root.join("units/dst-003.container"))?;
        fs::write(root.join("fail-reload"), "")?;
        let error = rejection(service.dispatch(Command::Deploy { number: 2 }).await);
        assert_eq!(error.code, ErrorCode::PartialFailure);
        assert_eq!(
            error.details(),
            json!({"applied":true, "number":2, "stage":"daemon_reload"})
        );
        assert!(!error.message.contains("fixture reload failure"));

        fs::write(
            service.host.rooms.path(1)?.join(crate::files::STATE_FILE),
            "{",
        )?;
        let Response::List(rows) = service.dispatch(Command::List).await? else {
            panic!()
        };
        let Ok(HostReply::Status(broken)) = &rows[0].result else {
            panic!()
        };
        assert!(broken.configuration_error.is_some());

        fs::remove_file(&service.host.systemd.executable)?;
        let Response::List(rows) = service.dispatch(Command::List).await? else {
            panic!()
        };
        assert!(rows.iter().map(|row| row.number).eq([1, 2]));
        assert!(rows.iter().all(|row| matches!(
            &row.result, Err(error) if error.code == ErrorCode::Transport && error.message == HOST_FAILURE
        )));
        Ok(())
    }
}
