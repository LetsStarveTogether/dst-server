use std::{
    borrow::Cow,
    collections::BTreeSet,
    ffi::OsString,
    io::{BufRead, Read, Write},
    num::NonZeroUsize,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use clap::{Args, CommandFactory, Parser, Subcommand, ValueEnum};
use clap_complete::Generator;
use serde_json::json;

use crate::{
    AgentClient, driver::Recording, model, room::RoomReply, rooms::Catalog, rpc::StreamKind,
    settings,
};

mod archive;
mod assets;
mod host;
mod logs;
mod maps;
mod saves;
use crate::output::{Output, diagnostic, emit, send_json};

pub(in crate::cli) fn parse_enum<T: serde::de::DeserializeOwned>(
    raw: &str,
) -> std::result::Result<T, serde::de::value::Error> {
    use serde::de::IntoDeserializer;
    T::deserialize(raw.into_deserializer())
}

const DEFAULT_CLUSTER: &str = "/cluster";

fn default_socket() -> PathBuf {
    Path::new(DEFAULT_CLUSTER).join(crate::files::AGENT_SOCKET)
}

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
        #[arg(long, default_value = DEFAULT_CLUSTER)]
        cluster: PathBuf,
        #[arg(
            long,
            default_value = "/install/bin64/dontstarve_dedicated_server_nullrenderer_x64"
        )]
        executable: PathBuf,
        #[arg(long)]
        socket: Option<PathBuf>,
        /// Record player activity (DST_SERVER_STATISTICS, default true).
        #[arg(long)]
        statistics: Option<bool>,
        /// Publish structured events to logs and streams (DST_SERVER_GAME_LOGS, default true).
        #[arg(long)]
        game_logs: Option<bool>,
        #[arg(long)]
        offline: bool,
    },
    Host(host::Arguments),
    Archive(archive::Arguments),
    /// Inspect, extract, render, or convert DST game assets and Lua scripts.
    Assets(assets::Arguments),
    Logs(logs::Arguments),
    /// Inspect, render, compare or generate DST world maps.
    Map(maps::Arguments),
    /// Inspect, query, or decode DST world and player saves offline.
    Save(saves::Arguments),
    /// Call any room or player operation; describe lists methods and arguments.
    Call {
        method: String,
        /// JSON object, @filename, or - for stdin.
        #[arg(default_value = "{}")]
        arguments: String,
        #[arg(long, default_values_os_t = [default_socket()])]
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
        #[arg(long, default_value_os_t = default_socket())]
        socket: PathBuf,
    },
    /// Run trusted Lua on a shard, or read one command per line interactively.
    Console {
        #[arg(long, default_value_os_t = default_socket())]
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
    /// Extract clean vanilla DST Lua scripts (stripping any SDK bundle injections).
    Extract {
        source: PathBuf,
        #[arg(long)]
        output: PathBuf,
        #[arg(long)]
        overwrite: bool,
        #[arg(long)]
        keep_sdk: bool,
        #[arg(long)]
        lua_only: bool,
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
    /// Render trusted native files, including any explicitly provided credentials.
    Files { value: String },
}

#[derive(Subcommand)]
enum Template {
    List(TemplateCatalog),
    Build {
        name: String,
        #[command(flatten)]
        source: TemplateCatalog,
        #[arg(long, default_value_t = 0)]
        number: u16,
        #[arg(long)]
        token_file: Option<PathBuf>,
        #[arg(long)]
        cluster_key: Option<String>,
        #[arg(long)]
        settings: Option<String>,
        #[arg(long)]
        secrets: bool,
    },
}

#[derive(Args)]
struct TemplateCatalog {
    /// Load gameplay templates from a JSON catalog.
    #[arg(long, conflicts_with = "lst")]
    catalog: Option<PathBuf>,
    /// Use bundled LST templates, including the LST Steam group.
    #[arg(long)]
    lst: bool,
}

fn catalog(path: Option<&Path>, lst: bool) -> Result<Cow<'static, Catalog>> {
    match path {
        None if lst => Ok(Cow::Borrowed(Catalog::lst())),
        None => Ok(Cow::Borrowed(Catalog::native())),
        Some(path) => {
            let value = read_json(std::fs::File::open(path).context("open template catalog")?)?;
            Ok(Cow::Owned(Catalog::from_value(value)?))
        }
    }
}

fn numbers(values: &[String]) -> Result<Vec<u16>> {
    let numbers = expand_numbers(values)?;
    let mut seen = BTreeSet::new();
    for &number in &numbers {
        ensure!(seen.insert(number), "duplicate room number {number}");
    }
    Ok(numbers)
}

fn expand_numbers(values: &[String]) -> Result<Vec<u16>> {
    let mut result = Vec::new();
    for value in values.iter().flat_map(|value| value.split(',')) {
        let (start, end) = value.split_once('-').unwrap_or((value, value));
        ensure!(
            [start, end]
                .iter()
                .all(|bound| (1..=3).contains(&bound.len())
                    && bound.bytes().all(|byte| byte.is_ascii_digit())),
            "invalid room selection"
        );
        let start: u16 = start.parse()?;
        let end: u16 = end.parse()?;
        ensure!(
            start <= end && end <= crate::rooms::MAX_ROOM_SLOT,
            "room numbers must be between 000 and 299 in ascending ranges"
        );
        result.extend(start..=end);
    }
    Ok(result)
}

fn read_json<T: serde::de::DeserializeOwned>(source: impl Read) -> Result<T> {
    let mut data = Vec::new();
    source
        .take(model::MAX_REQUEST_BYTES as u64 + 1)
        .read_to_end(&mut data)?;
    model::parse_json(&data).context("invalid JSON input")
}

fn read_probe_targets(source: impl Read) -> Result<crate::recovery::SavedRoom> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Target {
        #[serde(default = "apply")]
        mode: String,
        #[serde(flatten)]
        saved: crate::recovery::SavedShard,
    }
    fn apply() -> String {
        "apply".into()
    }
    let targets: std::collections::BTreeMap<String, Target> = read_json(source)?;
    targets
        .into_iter()
        .map(|(name, target)| {
            ensure!(target.mode == "apply", "recovery target mode must be apply");
            Ok((name, target.saved))
        })
        .collect()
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

// Check paths echoed in JSON before the command can modify anything.
fn json_path(path: &Path) -> Result<&str> {
    path.to_str().context("path must be valid UTF-8")
}

fn write_text(output: Option<&Path>, content: &str) -> Result<()> {
    if let Some(path) = output {
        std::fs::write(path, content)?;
    } else {
        std::io::stdout().lock().write_all(content.as_bytes())?;
    }
    Ok(())
}

struct ShutdownSignal {
    interrupt: tokio::signal::unix::Signal,
    terminate: tokio::signal::unix::Signal,
}

impl ShutdownSignal {
    fn install() -> Result<Self> {
        Ok(Self {
            interrupt: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::interrupt())?,
            terminate: tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?,
        })
    }

    async fn wait(&mut self) -> &'static str {
        tokio::select! {
            _ = self.interrupt.recv() => "interrupted",
            _ = self.terminate.recv() => "terminated",
        }
    }

    async fn cancelled(&mut self) {
        self.wait().await;
    }

    async fn send(
        &mut self,
        value: impl serde::Serialize + Send + 'static,
        compact: bool,
    ) -> Result<()> {
        tokio::select! {
            reason = self.wait() => anyhow::bail!("output {reason}"),
            result = send_json(value, compact) => result,
        }
    }
}

async fn until_signal<T>(label: &str, job: impl Future<Output = Result<T>>) -> Result<T> {
    let mut stop = ShutdownSignal::install()?;
    tokio::select! {
        biased;
        reason = stop.wait() => anyhow::bail!("{label} {reason}"),
        result = job => result,
    }
}

async fn remote(socket: &Path, envelope: model::Envelope) -> model::Result<RoomReply> {
    let client = AgentClient::connect(socket).await?;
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
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            crate::output::progress(format_args!("{error}"));
            return 1;
        }
    };
    match runtime.block_on(run(arguments)) {
        Ok(status) => status,
        Err(error) => {
            let error = model::Error::from(error);
            let line = if compact {
                format!("{}\n", json!({"error":error}))
            } else {
                format!("{error}\n")
            };
            runtime.block_on(diagnostic(line));
            if agent && error.requires_repair() {
                crate::agent::CONFIG_EXIT_STATUS
            } else {
                1
            }
        }
    }
}

// Configuration errors must stop service restarts, unlike command-line usage errors.
fn recording_option(value: Option<bool>, key: &str) -> model::Result<bool> {
    match (value, std::env::var_os(key)) {
        (Some(value), _) => Ok(value),
        (None, None) => Ok(true),
        (None, Some(raw)) => raw.to_str().and_then(|s| s.parse().ok()).ok_or_else(|| {
            model::Error::configuration(key, format!("{key} must be true or false"))
        }),
    }
}

async fn run(arguments: Arguments) -> Result<u8> {
    let compact = arguments.json;
    match arguments.command {
        Command::Agent {
            cluster,
            executable,
            socket,
            statistics,
            game_logs,
            offline,
        } => {
            if std::env::var_os("DST_SERVER_TELEMETRY_PROFILE").is_some() {
                return Err(model::Error::configuration("recording", "replace DST_SERVER_TELEMETRY_PROFILE with DST_SERVER_STATISTICS and DST_SERVER_GAME_LOGS").into());
            }
            let mut driver = crate::driver::DriverOptions {
                recording: Recording {
                    statistics: recording_option(statistics, "DST_SERVER_STATISTICS")?,
                    game_logs: recording_option(game_logs, "DST_SERVER_GAME_LOGS")?,
                },
                ..Default::default()
            };
            if offline {
                driver.extra_args.push("-offline".into());
            }
            return crate::agent::run(crate::agent::Options {
                cluster,
                executable,
                socket,
                driver,
            })
            .await;
        }
        Command::Host(arguments) => {
            return host::run(arguments, compact)
                .await
                .map(|success| if success { 0 } else { 1 });
        }
        Command::Archive(arguments) => {
            archive::run(arguments, compact).await?;
            return Ok(0);
        }
        Command::Assets(arguments) => {
            assets::run(arguments, compact).await?;
            return Ok(0);
        }
        Command::Logs(arguments) => {
            return logs::run(arguments, compact)
                .await
                .map(|success| if success { 0 } else { 1 });
        }
        Command::Map(arguments) => {
            maps::run(arguments, compact).await?;
            return Ok(0);
        }
        Command::Save(arguments) => {
            saves::run(arguments, compact).await?;
            return Ok(0);
        }
        Command::Call {
            method,
            arguments,
            socket,
            shard,
            timeout,
        } => {
            let request = model::Request::from_arguments(&method, input(&arguments)?)?;
            let envelope = model::Envelope {
                target: shard.map_or(model::Target::Room, model::Target::Shard),
                request,
                timeout,
            };
            crate::rpc::codec::encode_envelope(&envelope)?;
            ensure!(
                socket.len() <= 1024,
                "at most 1024 target sockets are allowed"
            );
            let mut targets = BTreeSet::new();
            for path in &socket {
                json_path(path)?;
                if let Ok(file) = path.metadata() {
                    ensure!(
                        targets.insert((file.dev(), file.ino())),
                        "duplicate target socket"
                    );
                }
            }
            let results = crate::batch::collect_in_order(
                socket.into_iter().map(|socket| {
                    let envelope = envelope.clone();
                    async move {
                        let result = remote(&socket, envelope).await;
                        (socket, result)
                    }
                }),
                NonZeroUsize::new(8).unwrap(),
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
            let mut stop = ShutdownSignal::install()?;
            let run = async {
                let client = AgentClient::connect(socket).await?;
                let subscription = client.subscribe(kind).await?;
                let mut out = Output::stdout()?;
                loop {
                    let batch = subscription.next().await?;
                    let closed = batch.closed;
                    out.send(batch, compact).await?;
                    if closed {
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
            let client = AgentClient::connect(socket).await?;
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
                emit(&crate::scripts::build_bundle(source, output)?, compact)?
            }
            Scripts::Verify { path, source } => emit(
                &crate::scripts::verify_bundle(path, source.as_deref())?,
                compact,
            )?,
            Scripts::Extract {
                source,
                output,
                overwrite,
                keep_sdk,
                lua_only,
            } => {
                json_path(&output)?;
                let report = tokio::task::spawn_blocking(move || {
                    crate::assets::extract_scripts(
                        &source,
                        &output,
                        &crate::assets::ExtractScriptsOptions {
                            overwrite,
                            strip_sdk_bundle: !keep_sdk,
                            include_non_lua: !lua_only,
                        },
                    )
                })
                .await??;
                emit(&report, compact)?;
            }
        },
        Command::Annotations(command) => match command {
            Annotations::Components { source, output } => write_text(
                output.as_deref(),
                &crate::annotations::generate_components(source)?,
            )?,
            Annotations::Modutil { source, output } => write_text(
                output.as_deref(),
                &crate::annotations::generate_modutil(source)?,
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
                    let room = crate::rooms::Room::from_value(value)?;
                    if resolved {
                        room.resolved()
                    } else {
                        room.to_value()
                    }
                } else if model == "ClusterConfig" {
                    let cluster = crate::ClusterConfig::from_value(value)?.validated()?;
                    if resolved {
                        cluster.resolved()
                    } else {
                        cluster.to_value()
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
                &input::<crate::ClusterConfig>(&value)?
                    .validated()?
                    .editable_files()?,
                compact,
            )?,
        },
        Command::Template(command) => match command {
            Template::List(source) => emit(
                &catalog(source.catalog.as_deref(), source.lst)?.template_names(),
                compact,
            )?,
            Template::Build {
                name,
                source,
                number,
                token_file,
                cluster_key,
                settings,
                secrets,
            } => {
                let token = token_file.map(std::fs::read_to_string).transpose()?;
                let cluster_key = cluster_key.as_deref();
                let settings = settings
                    .as_deref()
                    .map(|source| settings::RoomPreset::settings_patch(input(source)?, cluster_key))
                    .transpose()?;
                let configuration = catalog(source.catalog.as_deref(), source.lst)?
                    .build_template_with(
                        &name,
                        crate::rooms::TemplateOptions {
                            number,
                            token: token.as_deref().map(str::trim),
                            cluster_key,
                            settings,
                        },
                    )?;
                if secrets {
                    emit(&configuration.to_value(), compact)?;
                } else {
                    emit(&configuration, compact)?;
                }
            }
        },
        Command::Completion { shell } => {
            let mut command = Arguments::command().bin_name("dst-server");
            command.build();
            shell.try_generate(&command, &mut std::io::stdout().lock())?;
        }
        Command::Inspect { directory } => {
            emit(&crate::configuration::discover(directory)?, compact)?
        }
        Command::Probe {
            target,
            timeout,
            rounds,
        } => {
            let mut stop = ShutdownSignal::install()?;
            let report = crate::probe::run(
                &target.cluster,
                &target.executable,
                timeout,
                rounds,
                stop.cancelled(),
            )
            .await?;
            stop.send(report, compact).await?;
        }
        Command::ProbeRecovery {
            target,
            timeout,
            targets,
        } => {
            let targets = targets
                .map(|path| read_probe_targets(std::fs::File::open(path)?))
                .transpose()?;
            let mut stop = ShutdownSignal::install()?;
            let report = crate::probe::recovery(
                &target.cluster,
                &target.executable,
                timeout,
                targets.as_ref(),
                stop.cancelled(),
            )
            .await?;
            stop.send(report, compact).await?;
        }
        Command::ProbePlayer {
            target,
            timeout,
            health,
        } => {
            let mut stop = ShutdownSignal::install()?;
            let report = crate::probe::player_fixture(
                &target.cluster,
                &target.executable,
                timeout,
                health,
                stop.cancelled(),
            )
            .await?;
            stop.send(report, compact).await?;
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::numbers;

    #[test]
    fn recovery_targets_allow_only_the_optional_apply_mode() {
        let input = |fields: &str| {
            let json = format!(
                r#"{{"Master":{{"session_id":"S","snapshot_id":1,"world_file":"session/S/0000000001"{fields}}}}}"#
            );
            super::read_probe_targets(json.as_bytes())
        };
        assert_eq!(input("").unwrap(), input(r#","mode":"apply""#).unwrap());
        for invalid in [
            r#","mode":"catalog""#,
            r#","mode":null"#,
            r#","mode":{"apply":null}"#,
            r#","original_id":2,"original_file":"session/S/0000000002""#,
            r#","unknown":true"#,
            r#","snapshot_id":2"#,
        ] {
            assert!(input(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn explicit_selections_keep_order_and_reject_repeats() {
        assert_eq!(
            numbers(&["9,7,12-14".into(), "000,299".into()]).unwrap(),
            [9, 7, 12, 13, 14, 0, 299]
        );
        assert!(numbers(&["7".into(), "007".into()]).is_err());
        assert!(numbers(&["2-4,4-6".into()]).is_err());
        for input in [
            "", "-1", "1-", "4-2", "1-300", "1-2-3", "1,a", "0001", "1,", "+1",
        ] {
            assert!(numbers(&[input.into()]).is_err(), "{input}");
        }
    }
}
