use clap::{Parser, Subcommand, ValueEnum};
use dst_server::{model, settings};
use serde_json::json;
use std::{ffi::OsString, path::PathBuf};

#[path = "archive_cli.rs"]
mod archive_cli;

#[path = "host_cli.rs"]
mod host_cli;

#[path = "logs_cli.rs"]
mod logs_cli;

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
        #[arg(long, default_value = "history")]
        profile: String,
        #[arg(long)]
        offline: bool,
    },
    Host(host_cli::Arguments),
    Archive(archive_cli::Arguments),
    Logs(logs_cli::Arguments),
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
        #[arg(long)]
        cluster: PathBuf,
        #[arg(
            long,
            default_value = "/install/bin64/dontstarve_dedicated_server_nullrenderer_x64"
        )]
        executable: PathBuf,
        #[arg(long, default_value_t = 300)]
        timeout: u64,
        #[arg(long, default_value_t = 2)]
        rounds: usize,
    },
    /// Enumerate or apply fixed native snapshots before loading a disposable world.
    ProbeRecovery {
        #[arg(long)]
        cluster: PathBuf,
        #[arg(
            long,
            default_value = "/install/bin64/dontstarve_dedicated_server_nullrenderer_x64"
        )]
        executable: PathBuf,
        #[arg(long, default_value_t = 120)]
        timeout: u64,
        #[arg(long)]
        targets: Option<PathBuf>,
    },
    /// Save or inspect a synthetic native player in a disposable test room.
    ProbePlayer {
        #[arg(long)]
        cluster: PathBuf,
        #[arg(
            long,
            default_value = "/install/bin64/dontstarve_dedicated_server_nullrenderer_x64"
        )]
        executable: PathBuf,
        #[arg(long, default_value_t = 300)]
        timeout: u64,
        #[arg(long)]
        health: Option<u32>,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum StreamKind {
    Logs,
    Lifecycle,
    Events,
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
    Schema {
        #[arg(default_value = "ClusterConfig")]
        model: String,
    },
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

pub fn main(arguments: impl IntoIterator<Item = OsString>) -> u8 {
    todo!()
}
