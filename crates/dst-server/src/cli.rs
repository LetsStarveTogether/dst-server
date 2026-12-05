use crate as dst_server;
use std::{
    ffi::OsString,
    io::{BufRead, BufWriter, Read, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};
use dst_server::{driver::TelemetryProfile, rpc::StreamKind};
use dst_server::{model, rpc, settings};
use serde_json::{Value, json};

#[path = "archive_cli.rs"]
mod archive_cli;
#[path = "host_cli.rs"]
mod host_cli;
#[path = "logs_cli.rs"]
mod logs_cli;
#[path = "maps_cli.rs"]
mod maps_cli;

#[derive(Parser)]
#[command(version, about = "Manage Don't Starve Together rooms")]
struct Arguments {
    /// Print compact JSON, including errors.
    #[arg(long, global = true)]
    json: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Supervise every shard of one room and serve its local SDK socket.
    Agent {
        #[arg(long, default_value = "/cluster")]
        cluster: PathBuf,
        #[arg(
            long,
            default_value = "/install/bin64/dontstarve_dedicated_server_nullrenderer_x64"
        )]
        executable: PathBuf,
        #[arg(long)]
        socket: Option<PathBuf>,
        /// Select which game events each shard records (defaults to DST_SERVER_TELEMETRY_PROFILE or play).
        #[arg(long, value_enum)]
        profile: Option<TelemetryProfile>,
        #[arg(long)]
        offline: bool,
    },
    Host(host_cli::Arguments),
    Archive(archive_cli::Arguments),
    Logs(logs_cli::Arguments),
    /// Inspect, render, compare or generate DST world maps.
    Map(maps_cli::Arguments),
    /// Call any room or player operation; describe lists methods and arguments.
    Call {
        method: String,
        /// JSON object, @filename, or - for stdin.
        #[arg(default_value = "{}")]
        arguments: String,
        #[arg(long, default_value = "/cluster/.dst-agent.sock")]
        socket: Vec<PathBuf>,
        #[arg(long)]
        shard: Option<String>,
        #[arg(long)]
        timeout: Option<f64>,
    },
    /// Describe the shared Rust, Python and RPC operation schema.
    Describe {
        #[arg(long)]
        shard: bool,
    },
    /// Follow bounded event batches; each batch includes its discarded count.
    Subscribe {
        #[arg(value_enum)]
        kind: StreamKind,
        #[arg(long, default_value = "/cluster/.dst-agent.sock")]
        socket: PathBuf,
    },
    /// Run trusted Lua on a shard, or read one command per line interactively.
    Console {
        #[arg(long, default_value = "/cluster/.dst-agent.sock")]
        socket: PathBuf,
        #[arg(long)]
        shard: String,
        #[arg(long, conflicts_with = "file")]
        source: Option<String>,
        #[arg(long)]
        file: Option<PathBuf>,
    },
    #[command(subcommand)]
    Scripts(Scripts),
    #[command(subcommand)]
    Annotations(Annotations),
    #[command(subcommand)]
    Config(Config),
    #[command(subcommand)]
    Template(Template),
    Completion {
        shell: clap_complete::Shell,
    },
    /// Validate native INI topology without starting or modifying a room.
    Inspect {
        directory: PathBuf,
    },
    /// Exercise a disposable room inside the P0 test container.
    Probe {
        #[command(flatten)]
        target: ProbeTarget,
        #[arg(long, default_value_t = 300)]
        timeout: u64,
        #[arg(long, default_value_t = 2)]
        rounds: usize,
    },
    /// Enumerate or apply fixed native snapshots before loading a disposable world.
    ProbeRecovery {
        #[command(flatten)]
        target: ProbeTarget,
        #[arg(long, default_value_t = 120)]
        timeout: u64,
        #[arg(long)]
        targets: Option<PathBuf>,
    },
    /// Save or inspect a synthetic native player in a disposable test room.
    ProbePlayer {
        #[command(flatten)]
        target: ProbeTarget,
        #[arg(long, default_value_t = 300)]
        timeout: u64,
        #[arg(long)]
        health: Option<u32>,
    },
}

#[derive(Args)]
struct ProbeTarget {
    #[arg(long)]
    cluster: PathBuf,
    #[arg(
        long,
        default_value = "/install/bin64/dontstarve_dedicated_server_nullrenderer_x64"
    )]
    executable: PathBuf,
}

impl ValueEnum for StreamKind {
    fn value_variants<'a>() -> &'a [Self] {
        &Self::ALL
    }

    fn to_possible_value(&self) -> Option<clap::builder::PossibleValue> {
        Some(self.as_str().into())
    }
}

#[derive(Subcommand)]
enum Scripts {
    Build {
        source: PathBuf,
        #[arg(long)]
        output: PathBuf,
    },
    Verify {
        path: PathBuf,
        #[arg(long)]
        source: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum Annotations {
    Components {
        source: PathBuf,
        #[arg(long)]
        output: Option<PathBuf>,
    },
    Modutil {
        source: PathBuf,
        #[arg(long)]
        output: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum Config {
    Validate {
        model: String,
        value: String,
        #[arg(long)]
        resolved: bool,
        #[arg(long)]
        secrets: bool,
    },
    Files {
        value: String,
    },
}

#[derive(Subcommand)]
enum Template {
    List,
    Build {
        name: String,
        #[arg(long, default_value_t = 1)]
        number: u16,
        #[arg(long)]
        token_file: PathBuf,
        #[arg(long)]
        cluster_key: Option<String>,
        #[arg(long)]
        settings: Option<String>,
        #[arg(long)]
        secrets: bool,
    },
}

fn read_json<T: serde::de::DeserializeOwned>(source: impl Read) -> Result<T> {
    let mut data = Vec::new();
    source
        .take(model::MAX_REQUEST_BYTES as u64 + 1)
        .read_to_end(&mut data)?;
    model::parse_json(&data).context("invalid JSON input")
}

fn input<T: serde::de::DeserializeOwned>(source: &str) -> Result<T> {
    read_input(source, |reader| read_json(reader))
}

fn read_input<T>(source: &str, parse: impl FnOnce(&mut dyn Read) -> Result<T>) -> Result<T> {
    if source == "-" {
        parse(&mut std::io::stdin().lock())
    } else if let Some(path) = source.strip_prefix('@') {
        parse(&mut std::fs::File::open(path)?)
    } else {
        parse(&mut source.as_bytes())
    }
}

fn emit(value: &impl serde::Serialize, compact: bool) -> Result<()> {
    let mut out = BufWriter::new(std::io::stdout().lock());
    if compact {
        serde_json::to_writer(&mut out, value)?;
    } else {
        serde_json::to_writer_pretty(&mut out, value)?;
    }
    writeln!(out)?;
    out.flush()?;
    Ok(())
}

fn write_text(output: Option<&Path>, content: &str) -> Result<()> {
    if let Some(path) = output {
        std::fs::write(path, content)?;
    } else {
        std::io::stdout().lock().write_all(content.as_bytes())?;
    }
    Ok(())
}

pub(crate) struct ShutdownSignal {
    interrupt: tokio::signal::unix::Signal,
    terminate: tokio::signal::unix::Signal,
}

impl ShutdownSignal {
    pub(crate) fn install() -> Result<Self> {
        Ok(Self {
            interrupt: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?,
            terminate: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?,
        })
    }

    pub(crate) async fn wait(mut self) -> &'static str {
        tokio::select! {
            _ = self.interrupt.recv() => "interrupted",
            _ = self.terminate.recv() => "terminated",
        }
    }
}

async fn remote(socket: &Path, envelope: model::Envelope) -> model::Result<Value> {
    let client = rpc::Client::connect(socket).await?;
    let result = client.call(envelope).await;
    let _ = client.close().await;
    result
}

pub fn main(arguments: impl IntoIterator<Item = OsString>) -> u8 {
    let arguments = match Arguments::try_parse_from(arguments) {
        Ok(arguments) => arguments,
        Err(error) => {
            let _ = error.print();
            return error.exit_code() as u8;
        }
    };
    let compact = arguments.json;
    let agent = matches!(arguments.command, Command::Agent { .. });
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(anyhow::Error::from)
        .and_then(|runtime| runtime.block_on(run(arguments)));
    match result {
        Ok(status) => status,
        Err(error) => {
            if compact {
                let value = error
                    .downcast_ref::<model::Error>()
                    .and_then(|error| serde_json::to_value(error).ok())
                    .unwrap_or_else(|| json!({"code":"invalid","message":format!("{error:#}")}));
                eprintln!("{}", json!({"error":value}));
            } else {
                eprintln!("{error:#}");
            }
            if agent
                && error
                    .downcast_ref::<model::Error>()
                    .is_some_and(model::Error::requires_repair)
            {
                dst_server::agent::CONFIG_EXIT_STATUS
            } else {
                1
            }
        }
    }
}

async fn run(arguments: Arguments) -> Result<u8> {
    let compact = arguments.json;
    match arguments.command {
        Command::Agent {
            cluster,
            executable,
            socket,
            profile,
            offline,
        } => {
            let profile = match (profile, std::env::var_os("DST_SERVER_TELEMETRY_PROFILE")) {
                (Some(profile), _) => profile,
                (None, Some(value)) => value
                    .to_str()
                    .and_then(|value| TelemetryProfile::from_str(value, false).ok())
                    .ok_or_else(|| {
                        model::Error::configuration(
                            "profile",
                            "DST_SERVER_TELEMETRY_PROFILE must be off, timeline or play",
                        )
                    })?,
                (None, None) => TelemetryProfile::default(),
            };
            let mut driver = dst_server::driver::DriverOptions {
                profile,
                ..Default::default()
            };
            if offline {
                driver.extra_args.push("-offline".into());
            }
            return tokio::task::LocalSet::new()
                .run_until(dst_server::agent::run(dst_server::agent::Options {
                    cluster,
                    executable,
                    socket,
                    driver,
                }))
                .await;
        }
        Command::Host(arguments) => {
            return host_cli::run(arguments, compact)
                .await
                .map(|success| if success { 0 } else { 1 });
        }
        Command::Archive(arguments) => {
            archive_cli::run(arguments, compact).await?;
            return Ok(0);
        }
        Command::Logs(arguments) => {
            return logs_cli::run(arguments, compact)
                .await
                .map(|success| if success { 0 } else { 1 });
        }
        Command::Map(arguments) => {
            maps_cli::run(arguments, compact).await?;
            return Ok(0);
        }
        Command::Call {
            method,
            arguments,
            socket,
            shard,
            timeout,
        } => {
            let request = serde_json::from_value::<model::Request>(
                json!({"method":method,"arguments":input::<Value>(&arguments)?}),
            )?;
            let envelope = model::Envelope {
                target: shard.map_or(model::Target::Room, model::Target::Shard),
                request,
                timeout,
            };
            envelope.validate()?;
            ensure!(
                socket.len() <= 1024,
                "at most 1024 target sockets are allowed"
            );
            let results = crate::batch::collect(
                socket.into_iter().map(|socket| {
                    let envelope = envelope.clone();
                    async move {
                        let result = remote(&socket, envelope).await;
                        (socket, result)
                    }
                }),
                8,
            )
            .await;
            let success = results.iter().all(|(_, result)| result.is_ok());
            let values: Vec<_> = results
                .into_iter()
                .map(|(socket, result)| match result {
                    Ok(value) => json!({"socket":socket,"result":{"ok":true,"value":value}}),
                    Err(error) => json!({"socket":socket,"result":{"ok":false,"error":error}}),
                })
                .collect();
            emit(&values, compact)?;
            return Ok(if success { 0 } else { 1 });
        }
        Command::Describe { shard } => emit(
            &model::describe(if shard {
                model::Scope::Shard
            } else {
                model::Scope::Room
            }),
            compact,
        )?,
        Command::Subscribe { kind, socket } => {
            let stop = ShutdownSignal::install()?;
            let run = async {
                let client = rpc::Client::connect(socket).await?;
                let subscription = client.subscribe(kind).await?;
                loop {
                    let batch = subscription.next(512).await?;
                    emit(&batch, compact)?;
                    if batch.closed {
                        break;
                    }
                }
                subscription.close().await?;
                client.close().await?;
                anyhow::Ok(())
            };
            tokio::select! {
                result = run => result?,
                _ = stop.wait() => (),
            }
        }
        Command::Console {
            socket,
            shard,
            source,
            file,
        } => {
            let source = source.or(file.map(std::fs::read_to_string).transpose()?);
            let client = rpc::Client::connect(socket).await?;
            let lines: Box<dyn Iterator<Item = std::io::Result<String>>> =
                if let Some(source) = source {
                    Box::new(std::iter::once(Ok(source)))
                } else {
                    Box::new(std::io::stdin().lock().lines())
                };
            let mut success = true;
            for source in lines {
                let envelope = model::Envelope::new(
                    model::Target::Shard(shard.clone()),
                    model::Request::Execute { source: source? },
                )?;
                match client.call(envelope).await {
                    Ok(value) => emit(&value, compact)?,
                    Err(error) => {
                        emit(&json!({"error":error}), compact)?;
                        success = false;
                    }
                }
            }
            client.close().await?;
            return Ok(if success { 0 } else { 1 });
        }
        Command::Scripts(command) => match command {
            Scripts::Build { source, output } => {
                emit(&dst_server::scripts::build_bundle(source, output)?, compact)?
            }
            Scripts::Verify { path, source } => emit(
                &dst_server::scripts::verify_bundle(path, source.as_deref())?,
                compact,
            )?,
        },
        Command::Annotations(command) => match command {
            Annotations::Components { source, output } => write_text(
                output.as_deref(),
                &dst_server::annotations::generate_components(source)?,
            )?,
            Annotations::Modutil { source, output } => write_text(
                output.as_deref(),
                &dst_server::annotations::generate_modutil(source)?,
            )?,
        },
        Command::Config(command) => match command {
            Config::Validate {
                model,
                value,
                resolved,
                secrets,
            } => {
                let value = input(&value)?;
                let value = if model == "Room" {
                    let room = dst_server::rooms::Room::from_value(value)?;
                    if resolved {
                        room.resolved()
                    } else {
                        room.as_value()
                    }
                } else if resolved {
                    settings::resolved(&model, &value)?
                } else {
                    settings::validate(&model, &value)?;
                    value
                };
                emit(
                    &if secrets {
                        value
                    } else {
                        settings::redact(value)
                    },
                    compact,
                )?;
            }
            Config::Files { value } => emit(
                &settings::ClusterConfig::from_value(input(&value)?)?.files()?,
                compact,
            )?,
        },
        Command::Template(command) => match command {
            Template::List => emit(&dst_server::rooms::template_names(), compact)?,
            Template::Build {
                name,
                number,
                token_file,
                cluster_key,
                settings,
                secrets,
            } => {
                let token = std::fs::read_to_string(token_file)?;
                let settings = settings.as_deref().map(input).transpose()?;
                let configuration = dst_server::rooms::build_template(
                    &name,
                    number,
                    token.trim(),
                    cluster_key.as_deref(),
                    settings,
                )?;
                if secrets {
                    emit(&configuration.as_value(), compact)?;
                } else {
                    emit(&configuration, compact)?;
                }
            }
        },
        Command::Completion { shell } => clap_complete::generate(
            shell,
            &mut Arguments::command(),
            "dst-server",
            &mut std::io::stdout(),
        ),
        Command::Inspect { directory } => {
            emit(&dst_server::configuration::discover(directory)?, compact)?
        }
        Command::Probe {
            target,
            timeout,
            rounds,
        } => {
            let report =
                dst_server::probe::run(&target.cluster, &target.executable, timeout, rounds)
                    .await?;
            emit(&report, compact)?;
        }
        Command::ProbeRecovery {
            target,
            timeout,
            targets,
        } => {
            let targets = targets
                .map(|path| read_json(std::fs::File::open(path)?))
                .transpose()?;
            let report = dst_server::probe::recovery(
                &target.cluster,
                &target.executable,
                timeout,
                targets.as_ref(),
            )
            .await?;
            emit(&report, compact)?;
        }
        Command::ProbePlayer {
            target,
            timeout,
            health,
        } => {
            let report = dst_server::probe::player_fixture(
                &target.cluster,
                &target.executable,
                timeout,
                health,
            )
            .await?;
            emit(&report, compact)?;
        }
    }
    Ok(0)
}
