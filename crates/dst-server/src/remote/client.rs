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
    Command, Credentials, HANDSHAKE, MAX_REPLY, Response, VERSION, command, reply, validate_node,
};
use crate::{
    archive::ClusterArchive,
    host::{HostOperation, HostReply, LifecycleAction, RoomOutcome},
    host_capnp::{self as wire, host},
    logs::history::{HistoryPage, HistoryQuery},
    model::{self, Error, ErrorCode, PublicError},
    rooms::RoomInfo,
    rpc::{self, codec::check_size},
};

/// A connection factory. Each request uses its own TLS session and is never retried.
#[derive(Clone)]
pub struct RemoteHost {
    node: String,
    host: String,
    port: u16,
    server_name: ServerName<'static>,
    connector: TlsConnector,
    timeout: Duration,
}

fn transport(submitted: bool, timed_out: bool) -> Error {
    if submitted {
        return Error::new(
            ErrorCode::Unknown,
            "remote change unconfirmed, check the room before retrying",
        );
    }
    let (code, message) = if timed_out {
        (ErrorCode::Timeout, "remote host timed out")
    } else {
        (ErrorCode::Transport, "remote host connection failed")
    };
    Error::new(code, message).with_public(PublicError {
        submitted: Some(false),
        ..Default::default()
    })
}

impl RemoteHost {
    pub fn new(
        node: String,
        host: String,
        port: u16,
        server_name: Option<String>,
        credentials: &Credentials,
        timeout: Duration,
    ) -> Result<Self> {
        validate_node(&node)?;
        ensure!(
            port != 0 && !host.trim().is_empty(),
            "invalid remote endpoint"
        );
        ensure!(
            !timeout.is_zero() && Instant::now().checked_add(timeout).is_some(),
            "invalid timeout"
        );
        let server_name = ServerName::try_from(server_name.unwrap_or_else(|| host.clone()))?;
        Ok(Self {
            node,
            host,
            port,
            server_name,
            connector: credentials.connector()?,
            timeout,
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
            _ => Err(transport(true, false)),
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
            _ if mutating(request) => Err(transport(true, false)),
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
        stopped: bool,
        client_compatible: bool,
        compression_level: u32,
    ) -> model::Result<ClusterArchive> {
        if !(1..=9).contains(&compression_level) {
            return Err(Error::invalid(
                "compression_level",
                "compression level must be in 1-9",
            ));
        }
        match self
            .exchange(Command::Export {
                number,
                stopped,
                client_compatible,
                compression_level,
            })
            .await?
        {
            Response::Archive(archive) => Ok(archive),
            _ => Err(protocol()),
        }
    }

    async fn exchange(&self, command: Command) -> model::Result<Response> {
        let deadline = Instant::now() + self.timeout;
        let client = self.clone();
        rpc::on_local(move || client.session(command, deadline)).await
    }

    async fn session(self, command: Command, deadline: Instant) -> model::Result<Response> {
        let mutation = match &command {
            Command::Deploy { .. } => true,
            Command::Operate { request, .. } => mutating(request),
            _ => false,
        };
        let mut message = TypedBuilder::<wire::command::Owned>::new_default();
        command::write(message.init_root(), &command).map_err(command::invalid)?;
        let input = command::checked_reader(&message)?;

        let (endpoint, _running, verified) =
            timeout_at(deadline.min(Instant::now() + HANDSHAKE), async {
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
            .map_err(|_| transport(false, true))?
            .map_err(|_| transport(false, false))?;
        if !verified {
            return Err(Error::new(
                ErrorCode::Protocol,
                "wrong node or unsupported host protocol",
            ));
        }
        let mut call = endpoint.execute_request();
        call.get().set_request(input).map_err(rpc::transport)?;
        drop(message);
        if Instant::now() >= deadline {
            return Err(transport(false, true));
        }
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
        .map_err(|_| transport(mutation, true))?
        .map_err(|_| transport(mutation, false))?
    }
}

fn protocol() -> Error {
    Error::new(ErrorCode::Protocol, "unexpected host reply")
}

fn mutating(request: &HostOperation) -> bool {
    match request {
        HostOperation::Status { .. }
        | HostOperation::PublicInfo { .. }
        | HostOperation::Diagnose
        | HostOperation::WaitReady { .. } => false,
        HostOperation::Call { request } => request.mutating(),
        _ => true,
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
    fn lost_confirmation_does_not_claim_the_change_was_never_submitted() {
        for timed_out in [true, false] {
            let error = transport(true, timed_out);
            assert_eq!(error.code, ErrorCode::Unknown);
            assert!(error.context.is_empty());
            let failed = transport(false, timed_out);
            assert_eq!(failed.public().unwrap().submitted, Some(false));
        }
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
            let status = test_status(ModPhase::Idle, open, true, running, false);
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
            let mut status = test_status(ModPhase::Idle, false, false, false, false);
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
