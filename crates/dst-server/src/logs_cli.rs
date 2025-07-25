//! CLI adapters for the shared local log readers.

use crate::logs::{JournalQuery, NetdataLogQuery};
use clap::{Args, Subcommand};
use std::path::PathBuf;

#[derive(Args)]
pub struct Arguments {
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct Limits {
    /// Maximum size of an individual native log record.
    #[arg(long, default_value_t = 4 * 1024 * 1024)]
    max_record_bytes: usize,
    /// Maximum total output of a finite query.
    #[arg(long, default_value_t = 64 * 1024 * 1024)]
    max_output_bytes: usize,
    /// Completion timeout in seconds for finite queries.
    #[arg(long, default_value_t = 120.0)]
    timeout: f64,
}

#[derive(Subcommand)]
enum Command {
    /// Query or follow journalctl records, retaining native fields and cursors.
    Journal {
        /// Repeat for additional systemd unit patterns; omitted means all units.
        #[arg(long = "unit")]
        units: Vec<String>,
        /// JournalQuery JSON object, @filename, or - for stdin.
        #[arg(long, default_value = "{}")]
        query: String,
        #[arg(long)]
        follow: bool,
        #[arg(long, default_value = "journalctl")]
        executable: PathBuf,
        #[command(flatten)]
        limits: Limits,
    },
    /// Query Netdata's local otel-plugin with all native filters and fields.
    #[command(alias = "netdata")]
    Telemetry {
        /// NetdataLogQuery JSON object, @filename, or - for stdin; since is required.
        query: String,
        #[arg(long, default_value = "/usr/lib/netdata/plugins.d/otel-plugin")]
        executable: PathBuf,
        #[arg(long, default_value = "/usr/lib/netdata/conf.d/otel.yaml")]
        stock_config: PathBuf,
        #[arg(long, default_value = "/etc/netdata/otel.yaml")]
        config: PathBuf,
        #[arg(long, default_value_t = 1)]
        max_concurrency: usize,
        #[command(flatten)]
        limits: Limits,
    },
}
