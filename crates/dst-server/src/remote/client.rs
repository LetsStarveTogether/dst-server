use std::time::Duration;

use anyhow::{Result, ensure};
use capnp::message::TypedBuilder;
use capnp_rpc::rpc_twoparty_capnp::Side;
use tokio::{
    net::TcpStream,
    time::{Instant, timeout_at},
};
use tokio_rustls::{TlsConnector, rustls::pki_types::ServerName};
use tokio_util::task::AbortOnDropHandle;

use super::{
    Command, Credentials, MAX_REPLY, QUEUE_TIMEOUT, Response, VERSION, command, reply, server,
    validate_node,
};
use crate::{
    archive::ClusterArchive,
    history::{HistoryPage, HistoryQuery},
    host::{
        DEFAULT_LIFECYCLE_TIMEOUT, ExportOptions, HostOperation, HostReply, LifecycleAction,
        RoomOutcome,
    },
    host_capnp::{self as wire, host},
    model::{self, Error, ErrorCode, PublicError},
    rooms::RoomInfo,
    rpc::{self, codec::check_size},
};

/// A connection factory. Each request uses its own TLS session and is never retried.
#[derive(Clone)]
pub struct HostClient {
    node: String,
    host: String,
    port: u16,
    server_name: ServerName<'static>,
    connector: TlsConnector,
    connect_timeout: Duration,
    operation_timeout: Option<Duration>,
}

fn unconfirmed() -> Error {
    Error::new(
        ErrorCode::Unknown,
        "remote result unconfirmed, check the room before retrying",
    )
}

fn connection_error(code: ErrorCode) -> Error {
    let message = if code == ErrorCode::Timeout {
        "remote host timed out"
    } else {
        "remote host connection failed"
    };
    Error::new(code, message)
}

impl HostClient {
    pub fn new(
        node: String,
        host: String,
        port: u16,
        server_name: Option<String>,
        credentials: &Credentials,
        connect_timeout: Duration,
    ) -> Result<Self> {
        validate_node(&node)?;
        ensure!(
            port != 0 && !host.trim().is_empty(),
            "invalid remote endpoint"
        );
        validate_timeout("connect_timeout", connect_timeout)?;
        let server_name = ServerName::try_from(server_name.unwrap_or_else(|| host.clone()))?;
        Ok(Self {
            node,
            host,
            port,
            server_name,
            connector: credentials.connector()?,
            connect_timeout,
            operation_timeout: None,
        })
    }

    /// Setting an explicit operation timeout replaces the per-command response budget.
    pub fn with_timeout(&self, operation: Option<Duration>) -> model::Result<Self> {
        if let Some(timeout) = operation {
            validate_timeout("timeout", timeout)?;
        }
        Ok(Self {
            operation_timeout: operation,
            ..self.clone()
        })
    }

    pub fn node(&self) -> &str {
        &self.node
    }

    pub async fn list(&self) -> model::Result<Vec<RoomOutcome>> {
        match self.exchange(Command::List).await? {
            Response::List(rows) => Ok(rows),
            _ => Err(protocol()),
        }
    }

    pub async fn deploy(&self, number: u16) -> model::Result<RoomInfo> {
        match self.exchange(Command::Deploy { number }).await? {
            Response::Deployed(info) if info.number == number => Ok(info),
            _ => Err(unconfirmed()),
        }
    }

    pub async fn operate(&self, number: u16, request: &HostOperation) -> model::Result<HostReply> {
        let outcome = self
            .exchange(Command::Operate {
                number,
                request: Box::new(request.clone()),
            })
            .await?;
        match outcome {
            Response::Operation(value) if matches_operation(number, request, &value) => Ok(value),
            _ if request.mutating() => Err(unconfirmed()),
            _ => Err(protocol()),
        }
    }

    pub(crate) async fn player_stats(
        &self,
        query: crate::activity::StatsQuery,
    ) -> model::Result<crate::activity::HostStats> {
        match self.exchange(Command::Stats { query }).await? {
            Response::Stats(stats) => Ok(stats),
            _ => Err(protocol()),
        }
    }
    pub async fn activity_page(
        &self,
        number: u16,
        options: crate::activity::ActivityOptions,
    ) -> model::Result<crate::activity::ActivityPage> {
        match self
            .exchange(Command::Activity {
                number,
                options: Box::new(options),
            })
            .await?
        {
            Response::Activity(page) => Ok(page),
            _ => Err(protocol()),
        }
    }
    pub async fn backup_activity(&self, number: u16) -> model::Result<ClusterArchive> {
        match self.exchange(Command::BackupActivity { number }).await? {
            Response::Archive(archive) => Ok(archive),
            _ => Err(protocol()),
        }
    }

    pub async fn history_page(&self, query: HistoryQuery) -> model::Result<HistoryPage> {
        match self
            .exchange(Command::History {
                query: Box::new(query),
            })
            .await?
        {
            Response::History(page) => Ok(*page),
            _ => Err(protocol()),
        }
    }

    pub async fn export(
        &self,
        number: u16,
        options: ExportOptions,
    ) -> model::Result<ClusterArchive> {
        if !(1..=9).contains(&options.compression_level) {
            return Err(Error::invalid(
                "compression_level",
                "compression level must be in 1-9",
            ));
        }
        match self.exchange(Command::Export { number, options }).await? {
            Response::Archive(archive) => Ok(archive),
            _ => Err(protocol()),
        }
    }

    async fn exchange(&self, command: Command) -> model::Result<Response> {
        let client = self.clone();
        rpc::on_local(move || client.session(command)).await
    }

    async fn session(self, command: Command) -> model::Result<Response> {
        let mut message = TypedBuilder::<wire::command::Owned>::new_default();
        command::write(message.init_root(), &command).map_err(command::invalid)?;
        let input = command::checked_reader(&message)?;
        let budget = match self.operation_timeout {
            Some(timeout) => timeout,
            None => command.response_budget()?,
        };
        let connect_deadline = Instant::now()
            .checked_add(self.connect_timeout)
            .ok_or_else(|| {
                Error::invalid("connect_timeout", "connection timeout is out of range")
            })?;
        let before_send = |code| {
            connection_error(code).with_public(PublicError {
                submitted: Some(false),
                ..Default::default()
            })
        };
        let (endpoint, _running, verified) = timeout_at(connect_deadline, async {
            let socket = TcpStream::connect((self.host.as_str(), self.port)).await?;
            let stream = self.connector.connect(self.server_name, socket).await?;
            let mut rpc = rpc::system(stream, MAX_REPLY, None);
            let endpoint: host::Client = rpc.bootstrap(Side::Server);
            let running = AbortOnDropHandle::new(tokio::task::spawn_local(rpc));
            let response = endpoint.hello_request().send().promise.await?;
            let hello = response.get()?;
            let verified =
                hello.get_version() == VERSION && hello.get_node()?.to_str()? == self.node;
            Ok::<_, anyhow::Error>((endpoint, running, verified))
        })
        .await
        .map_err(|_| before_send(ErrorCode::Timeout))?
        .map_err(|_| before_send(ErrorCode::Transport))?;
        if !verified {
            return Err(Error::new(
                ErrorCode::Protocol,
                "wrong node or unsupported host protocol",
            ));
        }
        let mut call = endpoint.execute_request();
        call.get().set_request(input).map_err(rpc::transport)?;
        drop(message);
        let deadline = Instant::now()
            .checked_add(budget)
            .ok_or_else(|| Error::invalid("timeout", "remote operation timeout is out of range"))?;
        let response = call.send().promise;
        timeout_at(deadline, async {
            let response = response.await?;
            let result = response.get()?;
            ensure!(result.has_response(), "missing host response");
            let reply = result.get_response()?;
            check_size(reply.total_size()?, MAX_REPLY)?;
            let archive = result
                .has_archive()
                .then(|| result.get_archive())
                .transpose()?;
            reply::read(&command, reply, archive).await
        })
        .await
        .map_err(|_| command.response_error(ErrorCode::Timeout))?
        .map_err(|error| {
            let disconnected = error
                .downcast_ref::<capnp::Error>()
                .is_some_and(|e| e.kind == capnp::ErrorKind::Disconnected);
            command.response_error(if disconnected {
                ErrorCode::Transport
            } else {
                ErrorCode::Protocol
            })
        })?
    }
}

fn protocol() -> Error {
    Error::new(ErrorCode::Protocol, "unexpected host reply")
}

fn validate_timeout(field: &str, duration: Duration) -> model::Result<()> {
    if duration.is_zero() || Instant::now().checked_add(duration).is_none() {
        return Err(Error::invalid(
            field,
            "timeout must be positive and in range",
        ));
    }
    Ok(())
}

impl Command {
    fn response_error(&self, code: ErrorCode) -> Error {
        let mutating = match self {
            Self::Deploy { .. } => true,
            Self::Operate { request, .. } => request.mutating(),
            _ => false,
        };
        if mutating {
            unconfirmed()
        } else if code == ErrorCode::Protocol {
            protocol()
        } else {
            connection_error(code)
        }
    }

    fn response_budget(&self) -> model::Result<Duration> {
        let ordinary = Duration::from_secs_f64(model::COMMAND_TIMEOUT);
        // Give the node time to report its own deadline and acceptance evidence.
        let work = match self {
            Self::List | Self::Stats { .. } | Self::Activity { .. } => ordinary,
            Self::History { .. } => crate::logs::DEFAULT_TIMEOUT,
            Self::Deploy { .. } => QUEUE_TIMEOUT + ordinary,
            Self::Export { .. } | Self::BackupActivity { .. } => {
                return Ok(QUEUE_TIMEOUT + ordinary + server::DOWNLOAD_TIMEOUT);
            }
            Self::Operate { request, .. } => {
                let wait = match request.as_ref() {
                    HostOperation::Start(options)
                    | HostOperation::Stop(options)
                    | HostOperation::Restart(options) => {
                        model::positive_duration("timeout", options.timeout)?
                    }
                    HostOperation::WaitReady { timeout } => {
                        model::positive_duration("timeout", *timeout)?
                    }
                    _ => match request.agent_request() {
                        Some(request) => request.completion_timeout()?,
                        None => ordinary,
                    },
                };
                let exit = if matches!(request.as_ref(), HostOperation::GentlemanShutdown { .. }) {
                    DEFAULT_LIFECYCLE_TIMEOUT
                } else {
                    Duration::ZERO
                };
                QUEUE_TIMEOUT + wait + exit
            }
        };
        Ok(work + server::SEND_TIMEOUT)
    }
}

fn matches_operation(number: u16, request: &HostOperation, reply: &HostReply) -> bool {
    use HostOperation::*;
    let status = match reply {
        HostReply::Status(status) if status.number == number => Some(status),
        _ => None,
    };
    let ready = || status.is_some_and(|s| matches!(s.ready(), Ok(true)));
    let transition = |wait, action| match (wait, action) {
        (false, _) => matches!(reply, HostReply::Submitted(job)
            if job.waiting && job.number == number && job.action == action),
        (true, LifecycleAction::Stop) => {
            status.is_some_and(|s| s.service.stopped_cleanly() && s.game.is_none())
        }
        (true, LifecycleAction::Start | LifecycleAction::Restart) => ready(),
    };
    match request {
        Start(opts) => transition(opts.wait, LifecycleAction::Start),
        Stop(opts) => transition(opts.wait, LifecycleAction::Stop),
        GentlemanShutdown { .. } => transition(true, LifecycleAction::Stop),
        Restart(opts) => transition(opts.wait, LifecycleAction::Restart),
        Status { .. } => status.is_some(),
        WaitReady { .. } => ready(),
        PublicInfo { .. } => matches!(reply, HostReply::PublicInfo(info) if info.number == number),
        UpdateMods { restart, .. } => matches!(reply, HostReply::Mods(update)
            if !update.restarted || *restart && !update.verification_pending),
        SetPolicy { .. } => matches!(reply, HostReply::Done),
        Call { request } => matches!(
            reply,
            HostReply::Call(value) if value.matches_agent(request, &model::Target::Room)
        ),
        Edit { .. } | Diagnose => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{model::Request, room::RoomReply};

    #[test]
    fn response_budget_allows_the_node_to_finish_long_operations() {
        let budget = |request| {
            Command::Operate {
                number: 7,
                request: Box::new(request),
            }
            .response_budget()
            .unwrap()
        };
        let ordinary = budget(HostOperation::Status { game: false });
        let restart = budget(HostOperation::Restart(crate::host::LifecycleOptions {
            wait: true,
            timeout: 1200.0,
        }));
        assert!(restart > Duration::from_secs(1200) && restart > ordinary);
        let update = budget(HostOperation::UpdateMods {
            restart: true,
            notice: None,
        });
        assert!(update > Duration::from_secs(7000));
        let announce = budget(HostOperation::Call {
            request: Request::Announce {
                message: "fixture".into(),
                count: 3,
                interval: 30.0,
            },
        });
        assert_eq!(announce - ordinary, Duration::from_secs(60));
    }

    #[test]
    fn lifecycle_replies_require_the_requested_terminal_state() {
        use crate::{
            host::{HostOperation::*, LifecycleOptions, test_status},
            policy::ModPhase,
        };

        let wait = LifecycleOptions {
            wait: true,
            timeout: 10.0,
        };
        let shutdown = GentlemanShutdown {
            message: "soon".into(),
            interval: 5.0,
            delay: 10.0,
        };
        let pending = HostReply::Submitted(crate::host::Submission {
            number: 1,
            action: LifecycleAction::Stop,
            waiting: true,
        });
        assert!(!matches_operation(1, &shutdown, &pending));
        for (open, running, ready) in [
            (true, true, true),
            (false, false, true),
            (true, false, false),
            (false, true, false),
        ] {
            let status = test_status(ModPhase::Idle, open, true, running);
            let reply = HostReply::Status(Box::new(status));
            for request in [Start(wait), Restart(wait), WaitReady { timeout: 10.0 }] {
                assert_eq!(matches_operation(1, &request, &reply), ready);
                assert!(!matches_operation(2, &request, &reply));
            }
            assert!(!matches_operation(1, &Stop(wait), &reply));
            assert!(!matches_operation(1, &shutdown, &reply));
        }
        for (active, result, job, stopped) in [
            ("active", "success", 0, false),
            ("inactive", "success", 1, false),
            ("inactive", "exit-code", 0, false),
            ("inactive", "success", 0, true),
        ] {
            let mut status = test_status(ModPhase::Idle, false, false, false);
            status.service.active = active.into();
            status.service.result = result.into();
            status.service.job_id = job;
            let reply = HostReply::Status(Box::new(status));
            assert_eq!(matches_operation(1, &Stop(wait), &reply), stopped);
            assert_eq!(matches_operation(1, &shutdown, &reply), stopped);
            assert!(!matches_operation(1, &Start(wait), &reply));
            assert!(matches_operation(1, &Status { game: false }, &reply));
        }
    }

    #[test]
    fn a_mod_restart_requires_permission_and_completed_verification() {
        for (restart, restarted, verification_pending, valid) in [
            (false, true, false, false),
            (true, true, true, false),
            (true, false, true, true),
            (true, true, false, true),
        ] {
            let request = HostOperation::UpdateMods {
                restart,
                notice: None,
            };
            let reply = HostReply::Mods(crate::host::ModUpdate {
                restarted,
                verification_pending,
            });
            assert_eq!(matches_operation(1, &request, &reply), valid);
        }
    }

    #[test]
    fn call_results_must_match_the_requested_room_method() {
        let matches =
            |request, reply| matches_operation(7, &HostOperation::Call { request }, &reply);
        let saved = || HostReply::Call(RoomReply::Bool(true));
        assert!(matches(Request::Save {}, saved()));
        assert!(!matches(Request::Rollback { count: 1 }, saved()));
        assert!(!matches(Request::Pause { paused: true }, saved()));
        assert!(!matches(Request::Save {}, HostReply::Done));
    }
}
