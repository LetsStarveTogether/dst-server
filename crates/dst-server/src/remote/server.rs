use std::{cell::Cell, net::SocketAddr, rc::Rc, sync::Arc, time::Duration};

use anyhow::{Result, ensure};
use capnp::message::TypedBuilder;
use tokio::{
    net::{TcpListener, TcpStream},
    sync::oneshot,
    task::JoinSet,
    time::{Instant, timeout, timeout_at},
};
use tokio_rustls::TlsAcceptor;

use super::{
    Command, Credentials, DEFAULT_CONNECT_TIMEOUT, MAX_REPLY, ServerResponse, Service, VERSION,
    command, failure, reply, validate_node,
};
use crate::{
    host_capnp::{self as wire, host},
    model::{self, Error, MAX_REQUEST_BYTES},
    rpc::{self, codec::check_size},
};

const MAX_CONNECTIONS: usize = 32;
pub(super) const SEND_TIMEOUT: Duration = Duration::from_secs(60);
pub(super) const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(1200);

/// A bounded listener for one named node and one client trust domain.
pub struct HostServer {
    listener: TcpListener,
    acceptor: TlsAcceptor,
    service: Arc<Service>,
    node: Arc<str>,
}

impl HostServer {
    pub async fn bind(
        address: SocketAddr,
        node: String,
        credentials: &Credentials,
        service: Service,
    ) -> Result<Self> {
        validate_node(&node)?;
        Ok(Self {
            acceptor: credentials.acceptor()?,
            listener: TcpListener::bind(address).await?,
            service: Arc::new(service),
            node: node.into(),
        })
    }

    pub fn local_addr(&self) -> std::io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    /// Stop accepting new connections on shutdown and drain accepted commands.
    pub async fn serve(self, shutdown: impl Future<Output = ()>) -> Result<()> {
        tokio::pin!(shutdown);
        let mut tasks = JoinSet::new();
        let mut result = loop {
            tokio::select! {
                biased;
                _ = &mut shutdown => break Ok(()),
                Some(outcome) = tasks.join_next(), if !tasks.is_empty() => {
                    if let Err(error) = outcome {
                        break Err(error.into());
                    }
                }
                incoming = self.listener.accept(), if tasks.len() < MAX_CONNECTIONS => {
                    let socket = match incoming {
                        Ok((socket, _)) => socket,
                        Err(error) if matches!(error.raw_os_error(), Some(
                            libc::EMFILE | libc::ENFILE | libc::ENOBUFS | libc::ENOMEM
                            | libc::EINTR | libc::ECONNABORTED | libc::ECONNRESET
                        )) => {
                            tokio::time::sleep(Duration::from_millis(100)).await;
                            continue;
                        }
                        Err(error) => break Err(error.into()),
                    };
                    let (tls, node, service) =
                        (self.acceptor.clone(), self.node.clone(), self.service.clone());
                    tasks.spawn(async move {
                        // A peer can fail authentication or disconnect at any point.
                        // Never log frames or forward parser errors containing input.
                        let _ = handle(socket, tls, node, &service).await;
                    });
                }
            }
        };
        drop(self.listener);
        // Dropping a JoinSet would abort accepted operations on the other rooms.
        while let Some(outcome) = tasks.join_next().await {
            result = result.and(outcome.map_err(Into::into));
        }
        result
    }
}

// The runtime owns accepted work even after a caller disconnects.
struct Work {
    command: Command,
    result: oneshot::Sender<model::Result<ServerResponse>>,
}

struct Endpoint {
    node: Arc<str>,
    ready: Cell<bool>,
    submit: Cell<Option<oneshot::Sender<Work>>>,
}

impl host::Server for Endpoint {
    async fn hello(
        self: Rc<Self>,
        _: host::HelloParams,
        mut results: host::HelloResults,
    ) -> capnp::Result<()> {
        if self.ready.replace(true) {
            return Err(capnp::Error::failed("duplicate handshake".into()));
        }
        let mut out = results.get();
        out.set_node(self.node.as_ref());
        out.set_version(VERSION);
        Ok(())
    }

    async fn execute(
        self: Rc<Self>,
        params: host::ExecuteParams,
        mut results: host::ExecuteResults,
    ) -> capnp::Result<()> {
        if !self.ready.get() {
            return Err(capnp::Error::failed("expected host handshake".into()));
        }
        let submit = self
            .submit
            .take()
            .ok_or_else(|| capnp::Error::failed("command already submitted".into()))?;
        let outcome = match decode(params.get()?) {
            Ok(command) => {
                drop(params);
                let (result, reply) = oneshot::channel();
                let closed = || capnp::Error::disconnected("host closed".into());
                submit
                    .send(Work { command, result })
                    .map_err(|_| closed())?;
                reply.await.map_err(|_| closed())?
            }
            Err(_) => Err(Error::invalid("command", "invalid remote command")),
        };
        let (message, archive) = encode(outcome, MAX_REPLY)
            .map_err(|_| capnp::Error::failed("cannot encode host reply".into()))?;
        let mut out = results.get();
        out.set_response(message.get_root_as_reader()?)?;
        if let Some(archive) = archive {
            out.set_archive(archive);
        }
        Ok(())
    }
}

fn decode(input: host::execute_params::Reader<'_>) -> Result<Command> {
    ensure!(input.has_request(), "missing command");
    let request = input.get_request()?;
    check_size(request.total_size()?, MAX_REQUEST_BYTES)?;
    command::read(request)
}

type Encoded = (
    TypedBuilder<wire::reply::Owned>,
    Option<wire::archive::Client>,
);

fn encode(outcome: model::Result<ServerResponse>, limit: usize) -> Result<Encoded> {
    let mut message = TypedBuilder::<wire::reply::Owned>::new_default();
    let (written, cause) = match outcome {
        Ok(value) => (reply::write(message.init_root(), value), None),
        Err(error) => (
            failure::write_error(message.init_root().init_error(), &error).map(|()| None),
            Some(error),
        ),
    };
    if let Ok(archive) = written
        && check_size(message.get_root_as_reader()?.total_size()?, limit).is_ok()
    {
        return Ok((message, archive));
    }
    // A discarded oversized message must never be part of the outgoing segments.
    let fallback = cause
        .as_ref()
        .map_or_else(rpc::failure::oversized_reply, rpc::failure::compact_error);
    let mut message = TypedBuilder::<wire::reply::Owned>::new_default();
    failure::write_error(message.init_root().init_error(), &fallback)?;
    check_size(message.get_root_as_reader()?.total_size()?, limit)?;
    Ok((message, None))
}

async fn handle(
    socket: TcpStream,
    tls: TlsAcceptor,
    node: Arc<str>,
    service: &Service,
) -> Result<()> {
    let deadline = Instant::now() + DEFAULT_CONNECT_TIMEOUT;
    let stream = timeout_at(deadline, tls.accept(socket)).await??;
    let (submit, pending) = oneshot::channel();
    let rpc = rpc::on_local(move || async move {
        let endpoint: host::Client = capnp_rpc::new_client(Endpoint {
            node,
            ready: Cell::new(false),
            submit: Cell::new(Some(submit)),
        });
        rpc::system(stream, MAX_REQUEST_BYTES, Some(endpoint.client))
            .await
            .map_err(rpc::transport)
    });
    serve_command(service, pending, rpc, deadline).await
}

async fn serve_command(
    service: &Service,
    mut pending: oneshot::Receiver<Work>,
    rpc: impl Future<Output = model::Result<()>>,
    deadline: Instant,
) -> Result<()> {
    tokio::pin!(rpc);
    let (work, finished) = tokio::select! {
        biased;
        work = &mut pending => (work.ok(), None),
        result = timeout_at(deadline, &mut rpc) => {
            // The RPC thread may have submitted work since pending was polled.
            pending.close();
            let work = pending.try_recv().ok();
            if work.is_none() && result.is_err() {
                return Ok(());
            }
            (work, result.ok())
        }
    };
    let mut limit = SEND_TIMEOUT;
    if let Some(work) = work {
        let outcome = service.dispatch(work.command).await;
        if matches!(outcome, Ok(ServerResponse::Archive(_))) {
            limit = DOWNLOAD_TIMEOUT;
        }
        let _ = work.result.send(outcome);
    }
    match finished {
        Some(result) => result?,
        None => timeout(limit, rpc).await??,
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        host::HostReply,
        model::{ErrorCode, Outcome, PublicError, ShardResult},
        room::RoomReply,
    };
    use serde_json::json;

    #[tokio::test]
    async fn submission_racing_disconnect_or_deadline_still_dispatches() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let host = crate::host::Host::new(dir.path(), dir.path().join("units"));
        let service = Service::new(Arc::new(host), Some(vec![]), vec!["list".into()], None)?;
        let (submit, pending) = oneshot::channel();
        let (result, reply) = oneshot::channel();
        let rpc = async move {
            let work = Work {
                command: Command::List,
                result,
            };
            assert!(submit.send(work).is_ok());
            Err(rpc::transport("disconnected"))
        };
        let end = serve_command(
            &service,
            pending,
            rpc,
            Instant::now() + DEFAULT_CONNECT_TIMEOUT,
        )
        .await;
        assert!(end.is_err());
        assert!(matches!(reply.await??, ServerResponse::List(rows) if rows.is_empty()));

        // A submission can also race the deadline while the RPC is still connected.
        let (submit, pending) = oneshot::channel();
        let (result, reply) = oneshot::channel();
        let mut delivered = false;
        let rpc = async {
            let work = Work {
                command: Command::List,
                result,
            };
            assert!(submit.send(work).is_ok());
            delivered = matches!(reply.await, Ok(Ok(ServerResponse::List(_))));
            Ok(())
        };
        serve_command(
            &service,
            pending,
            rpc,
            Instant::now() - DEFAULT_CONNECT_TIMEOUT,
        )
        .await?;
        assert!(delivered);
        Ok(())
    }

    #[tokio::test]
    async fn handshake_gates_a_single_command() -> Result<()> {
        let (submit, pending) = oneshot::channel();
        let client: host::Client = capnp_rpc::new_client(Endpoint {
            node: Arc::from("east"),
            ready: Cell::new(false),
            submit: Cell::new(Some(submit)),
        });
        let list = || {
            let mut call = client.execute_request();
            call.get().init_request().set_list(());
            call.send().promise
        };
        assert!(list().await.is_err());
        let hello = client.hello_request().send().promise.await?;
        assert_eq!(hello.get()?.get_node()?.to_str()?, "east");
        assert_eq!(hello.get()?.get_version(), VERSION);
        assert!(client.hello_request().send().promise.await.is_err());
        let (response, ()) = tokio::join!(list(), async {
            let work = pending.await.unwrap();
            assert!(matches!(work.command, Command::List));
            assert!(list().await.is_err());
            assert!(
                work.result
                    .send(Ok(ServerResponse::List(Vec::new())))
                    .is_ok()
            );
        });
        assert!(response?.get()?.get_response()?.has_list());
        assert!(list().await.is_err());
        Ok(())
    }

    #[test]
    fn oversized_replies_retain_the_operation_outcome() -> Result<()> {
        let compressed = |outcome| -> Result<Error> {
            let (message, _) = encode(outcome, 256)?;
            let wire::reply::Error(error) = message.get_root_as_reader()?.which()? else {
                panic!()
            };
            failure::read_error(error?)
        };
        let reply = RoomReply::Shards(vec![ShardResult {
            shard: "Master".into(),
            result: Outcome::Success {
                value: json!("x".repeat(300)),
            },
        }]);
        let error = compressed(Ok(ServerResponse::Operation(HostReply::Call(reply))))?;
        assert_eq!(error.code, ErrorCode::Overflow);
        assert_eq!(error.details(), json!({"operation_succeeded":true}));
        let oversized = Error::new(ErrorCode::PartialFailure, "x".repeat(300));
        let error = compressed(Err(oversized.clone().with_public(PublicError {
            applied: Some(true),
            submitted: Some(false),
            ..Default::default()
        })))?;
        assert_eq!(error.code, ErrorCode::PartialFailure);
        assert_eq!(error.details(), json!({"applied":true, "submitted":false}));
        let error = compressed(Err(oversized.with_details(json!({
            "applied":true, "submitted":false, "operation_succeeded":true
        }))))?;
        assert!(error.context.is_empty());
        Ok(())
    }
}
