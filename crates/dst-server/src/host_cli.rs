//! Command line adapter for native host operations.

use crate::{
    host_operations::HostOperation,
    rooms::{self, Room},
};
use clap::{Args, Subcommand};
use std::path::PathBuf;

#[derive(Args)]
pub struct Arguments {
    #[arg(long, default_value = "/srv/dst", global = true)]
    root: PathBuf,
    #[arg(long, default_value = "/etc/containers/systemd", global = true)]
    quadlet_dir: PathBuf,
    #[arg(long, default_value = "systemctl", global = true)]
    systemctl: PathBuf,
    #[arg(long, global = true)]
    user: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct Selection {
    /// Room numbers, comma-separated lists or ascending ranges (000-099).
    #[arg(long = "room", conflicts_with = "all")]
    rooms: Vec<String>,
    #[arg(long)]
    all: bool,
    #[arg(long)]
    template: Option<String>,
}

#[derive(Args)]
struct Lifecycle {
    #[command(flatten)]
    selection: Selection,
    #[arg(long)]
    no_wait: bool,
    #[arg(long, default_value_t = 900.0)]
    timeout: f64,
}

#[derive(Subcommand)]
enum Command {
    /// List discovered room services, preserving individual failures.
    List,
    /// Show a room or a value addressed by JSON Pointer; secrets are redacted.
    Show {
        number: u16,
        #[arg(long)]
        field: Option<String>,
    },
    Schema,
    /// Create one room from its complete JSON definition, @file, or stdin (-).
    Create {
        value: String,
    },
    /// Create rooms from a JSON array of complete room definitions.
    Provision {
        value: String,
    },
    /// Create packaged LST fleet rooms without overwriting existing rooms.
    Fleet {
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
        #[arg(long, default_value_t = 900.0)]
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
