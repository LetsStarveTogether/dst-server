//! Command line adapter for native host operations.

use std::{net::SocketAddr, path::PathBuf, sync::Arc};

use crate::{
    host::{
        BatchOptions, DEFAULT_LIFECYCLE_TIMEOUT, Host, HostOperation, LifecycleOptions, RoomOutcome,
    },
    remote::{Credentials, Deployment, HostServer, Service},
    rooms::Room,
};
use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use serde::Serialize;

#[derive(Args)]
pub struct Arguments {
    #[arg(long, default_value = "/srv/dst", global = true)]
    root: PathBuf,
    /// Quadlet directory for the selected systemd manager.
    #[arg(long, global = true)]
    quadlet_dir: Option<PathBuf>,
    #[arg(long, default_value = "systemctl", global = true)]
    systemctl: PathBuf,
    #[arg(long, default_value = "journalctl", global = true)]
    journalctl: PathBuf,
    /// Timeout for one systemctl command in seconds.
    #[arg(long, global = true)]
    command_timeout: Option<f64>,
    /// Timeout for a finite journal query in seconds.
    #[arg(long, global = true)]
    log_timeout: Option<f64>,
    #[arg(long, global = true)]
    user: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct Selection {
    /// A single room number.
    #[arg(conflicts_with_all = ["all", "rooms"])]
    number: Option<u16>,
    /// Room numbers, comma-separated lists or ascending ranges (000-299).
    #[arg(long = "room", conflicts_with = "all")]
    rooms: Vec<String>,
    #[arg(long)]
    all: bool,
    #[arg(long)]
    template: Option<String>,
    #[command(flatten)]
    batch: BatchOptions,
}

#[derive(Args)]
struct Lifecycle {
    #[command(flatten)]
    selection: Selection,
    #[command(flatten)]
    options: LifecycleOptions,
}

#[derive(Args)]
struct Serve {
    /// Advertised administrative identity, checked by each RemoteHost.
    #[arg(long)]
    node: String,
    /// Explicit IP address and port. Port zero selects an available port.
    #[arg(long)]
    bind: SocketAddr,
    #[command(flatten)]
    credentials: Credentials,
    /// Comma-separated permissions such as list,call.save. Deploy requires --token-file and either --catalog or --lst.
    #[arg(
        long,
        required = true,
        value_parser = clap::builder::PossibleValuesParser::new(crate::remote::OPERATIONS.iter().copied()),
        value_delimiter = ',',
        requires_if("deploy", "token_file")
    )]
    allow: Vec<String>,
    #[arg(long = "room", conflicts_with = "all", required_unless_present = "all")]
    rooms: Vec<String>,
    #[arg(long)]
    all: bool,
    /// Deploy rooms from this JSON catalog.
    #[arg(long, value_name = "PATH", group = "plan", requires = "token_file")]
    catalog: Option<PathBuf>,
    /// Use the bundled LST fleet, including its Steam group, port plan and private telemetry endpoint.
    #[arg(long, group = "plan", requires = "token_file")]
    lst: bool,
    /// The deployment token and optional cluster key stay on this machine.
    #[arg(long, requires = "plan")]
    token_file: Option<PathBuf>,
    #[arg(long, requires = "token_file")]
    cluster_key_file: Option<PathBuf>,
}

fn secret(path: PathBuf) -> Result<String> {
    let value = std::fs::read_to_string(path).context("read deployment secret")?;
    ensure!(!value.trim().is_empty(), "empty deployment secret");
    Ok(value.trim().to_owned())
}

impl Serve {
    async fn run(self, host: Host) -> Result<bool> {
        let rooms = if self.all {
            None
        } else {
            Some(super::expand_numbers(&self.rooms)?)
        };
        let deployment = match self.token_file {
            Some(path) => Some(Deployment {
                catalog: super::catalog(self.catalog.as_deref(), self.lst)?,
                token: secret(path)?,
                cluster_key: self.cluster_key_file.map(secret).transpose()?,
            }),
            None => None,
        };
        let service = Service::new(Arc::new(host), rooms, self.allow, deployment)?;
        let server =
            HostServer::bind(self.bind, self.node.clone(), &self.credentials, service).await?;
        let mut shutdown = super::ShutdownSignal::install()?;
        shutdown
            .send(
                serde_json::json!({"node": self.node, "address": server.local_addr()?}),
                true,
            )
            .await?;
        server.serve(shutdown.cancelled()).await?;
        Ok(true)
    }
}

#[derive(Subcommand)]
enum Command {
    /// Serve only explicitly permitted Host operations over mutually authenticated TLS.
    Serve(Serve),
    /// List discovered room services, preserving individual failures.
    List(BatchOptions),
    /// Show a room or a value addressed by JSON Pointer; secrets are redacted.
    Show {
        number: u16,
        #[arg(long)]
        field: Option<String>,
    },
    /// Create one room from its complete JSON definition, @file, or stdin (-).
    Create {
        value: String,
    },
    /// Create rooms from a JSON array of complete room definitions.
    Provision {
        value: String,
        #[command(flatten)]
        batch: BatchOptions,
    },
    /// Create rooms from a catalog without overwriting existing rooms.
    Fleet {
        /// Load deployment settings from this JSON catalog.
        #[arg(long, conflicts_with = "lst", required_unless_present = "lst")]
        catalog: Option<PathBuf>,
        /// Use the bundled LST Steam group, port plan and private telemetry endpoint.
        #[arg(long)]
        lst: bool,
        #[command(flatten)]
        batch: BatchOptions,
        #[arg(long = "room", conflicts_with = "all")]
        rooms: Vec<String>,
        #[arg(long)]
        all: bool,
        #[arg(long)]
        token_file: PathBuf,
        #[arg(long)]
        cluster_key: Option<String>,
        #[arg(long)]
        image: Option<String>,
        #[arg(long)]
        userns: Option<String>,
        #[arg(long)]
        volume_idmap: Option<String>,
    },
    Edit {
        #[command(flatten)]
        selection: Selection,
        /// Assignment in the form /json/pointer=JSON.
        #[arg(long = "set")]
        changes: Vec<String>,
        #[arg(long = "unset")]
        unset: Vec<String>,
    },
    Start(Lifecycle),
    Stop(Lifecycle),
    Restart(Lifecycle),
    Wait {
        #[command(flatten)]
        selection: Selection,
        #[arg(long, default_value_t = DEFAULT_LIFECYCLE_TIMEOUT.as_secs_f64())]
        timeout: f64,
    },
    Status {
        #[command(flatten)]
        selection: Selection,
        #[arg(long)]
        service_only: bool,
    },
    Diagnose(Selection),
    /// Run a shared HostOperation JSON request against selected rooms.
    Run {
        request: String,
        #[command(flatten)]
        selection: Selection,
    },
}

fn select(selection: &Selection) -> Result<Option<Vec<u16>>> {
    if let Some(number) = selection.number {
        return Ok(Some(vec![number]));
    }
    ensure!(
        selection.all || !selection.rooms.is_empty() || selection.template.is_some(),
        "select --room, --template or --all explicitly"
    );
    if selection.rooms.is_empty() {
        Ok(None)
    } else {
        super::numbers(&selection.rooms).map(Some)
    }
}

const HOST_OPERATION: &str =
    "host operation (check room status before retrying because changes may already be applied)";

async fn run_room(
    job: impl Future<Output = Result<Room>>,
    field: Option<String>,
    compact: bool,
) -> Result<bool> {
    super::until_signal(HOST_OPERATION, async {
        let room = job.await?;
        if let Some(pointer) = field {
            super::send_json(room.get(&pointer)?, compact).await?;
        } else {
            super::send_json(room, compact).await?;
        }
        Ok(true)
    })
    .await
}

async fn send_batch<T: Serialize + Send + 'static>(
    outcomes: Vec<RoomOutcome<T>>,
    compact: bool,
    shutdown: &mut super::ShutdownSignal,
) -> Result<bool> {
    let success = outcomes.iter().all(|outcome| outcome.result.is_ok());
    shutdown.send(outcomes, compact).await?;
    Ok(success)
}

async fn provision(
    host: &Host,
    definitions: &[Room],
    batch: BatchOptions,
    compact: bool,
) -> Result<bool> {
    let mut shutdown = super::ShutdownSignal::install()?;
    let results = host
        .provision_cancellable(definitions, batch, shutdown.cancelled())
        .await?;
    send_batch(results, compact, &mut shutdown).await
}

pub async fn run(arguments: Arguments, compact: bool) -> Result<bool> {
    let quadlet_dir = match arguments.quadlet_dir {
        Some(directory) => directory,
        None => crate::management::default_quadlet_dir(arguments.user)?,
    };
    let mut host = Host::new(arguments.root, quadlet_dir);
    host.systemd.executable = arguments.systemctl;
    host.journals.executable = arguments.journalctl;
    host.systemd.user = arguments.user;
    if let Some(timeout) = arguments.command_timeout {
        host.systemd.command_timeout = crate::model::positive_duration("command_timeout", timeout)?;
    }
    if let Some(timeout) = arguments.log_timeout {
        host.journals.timeout = crate::model::positive_duration("log_timeout", timeout)?;
    }
    let (selection, operation) = match arguments.command {
        Command::Serve(serve) => return serve.run(host).await,
        Command::List(batch) => {
            let mut shutdown = super::ShutdownSignal::install()?;
            let results = host
                .batch_matching(
                    None,
                    &HostOperation::Status { game: false },
                    None,
                    batch,
                    shutdown.cancelled(),
                )
                .await?;
            return send_batch(results, compact, &mut shutdown).await;
        }
        Command::Show { number, field } => {
            return run_room(host.load(number), field, compact).await;
        }
        Command::Create { value } => {
            let room = Room::from_value(super::input(&value)?)?;
            return run_room(host.create(&room), None, compact).await;
        }
        Command::Provision { value, batch } => {
            let definitions: Vec<Room> = serde_json::from_value(super::input(&value)?)?;
            ensure!(
                !definitions.is_empty(),
                "provide at least one room definition"
            );
            return provision(&host, &definitions, batch, compact).await;
        }
        Command::Fleet {
            catalog,
            lst,
            batch,
            rooms: selected,
            all,
            token_file,
            cluster_key,
            image,
            userns,
            volume_idmap,
        } => {
            let token = std::fs::read_to_string(token_file).context("reading token file")?;
            ensure!(!token.trim().is_empty(), "token file is empty");
            let catalog = super::catalog(catalog.as_deref(), lst)?;
            let selected = if all {
                catalog.room_numbers()
            } else {
                super::numbers(&selected)?
            };
            ensure!(!selected.is_empty(), "select --room or --all explicitly");
            let mut definitions = Vec::new();
            for number in selected {
                let mut definition =
                    catalog.fleet_room(number, Some(token.trim()), cluster_key.as_deref())?;
                if let Some(image) = &image {
                    definition.deployment.image = image.clone();
                }
                if let Some(value) = &userns {
                    definition.deployment.userns = Some(value.clone());
                }
                if let Some(value) = &volume_idmap {
                    definition.deployment.volume_idmap = Some(value.clone());
                }
                definitions.push(definition);
            }
            return provision(&host, &definitions, batch, compact).await;
        }
        Command::Edit {
            selection,
            changes,
            unset,
        } => {
            let changes = changes
                .iter()
                .map(|assignment| {
                    let (pointer, value) = assignment
                        .split_once('=')
                        .context("--set requires /json/pointer=JSON")?;
                    Ok((
                        pointer.to_owned(),
                        crate::model::parse_json(value.as_bytes())
                            .context("invalid JSON in --set")?,
                    ))
                })
                .collect::<Result<Vec<_>>>()?;
            (selection, HostOperation::Edit { changes, unset })
        }
        Command::Start(args) => (args.selection, HostOperation::Start(args.options)),
        Command::Stop(args) => (args.selection, HostOperation::Stop(args.options)),
        Command::Restart(args) => (args.selection, HostOperation::Restart(args.options)),
        Command::Wait { selection, timeout } => (selection, HostOperation::WaitReady { timeout }),
        Command::Status {
            selection,
            service_only,
        } => (
            selection,
            HostOperation::Status {
                game: !service_only,
            },
        ),
        Command::Diagnose(selection) => (selection, HostOperation::Diagnose),
        Command::Run { request, selection } => {
            (selection, serde_json::from_value(super::input(&request)?)?)
        }
    };
    let selected = select(&selection)?;
    let mut shutdown = super::ShutdownSignal::install()?;
    let results = host
        .batch_matching(
            selected.as_deref(),
            &operation,
            selection.template.as_deref(),
            selection.batch,
            shutdown.cancelled(),
        )
        .await?;
    ensure!(!results.is_empty(), "no rooms matched the selection");
    send_batch(results, compact, &mut shutdown).await
}
