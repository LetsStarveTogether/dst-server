//! CLI access to native room imports, exports and multipart uploads.

use std::{path::PathBuf, time::Duration};

use anyhow::{Context, Result, anyhow};
use clap::{Args, Subcommand};
use futures::FutureExt;
use serde_json::json;

use crate::{
    archive::{self, ClusterArchive, ExportOptions, ImportLevel, ImportSource, S3Options},
    rooms::{self, RoomStore},
    settings::ClusterConfig,
};

#[derive(Args)]
pub struct Arguments {
    #[arg(long, default_value = "/srv/dst", global = true)]
    root: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Args)]
struct Source {
    number: u16,
    #[arg(long, conflicts_with = "client_compatible")]
    room_id: Option<String>,
    /// Adapt exactly one master and one secondary for a client save slot.
    #[arg(long)]
    client_compatible: bool,
    /// Replacement export configuration as JSON, @file, or stdin (-).
    #[arg(long)]
    configuration: Option<String>,
    /// LZMA2 compression preset (1-9).
    #[arg(long, default_value_t = archive::DEFAULT_COMPRESSION_LEVEL, value_parser = clap::value_parser!(u32).range(1..=9))]
    compression_level: u32,
}

impl Source {
    async fn export(&self, rooms: &RoomStore) -> Result<ClusterArchive> {
        let options = ExportOptions {
            room_id: self.room_id.clone(),
            client_compatible: self.client_compatible,
            configuration: self
                .configuration
                .as_deref()
                .map(|source| ClusterConfig::from_value(super::input(source)?))
                .transpose()?,
        };
        archive::export_room(rooms, self.number, options, self.compression_level).await
    }
}

#[derive(Subcommand)]
enum Command {
    /// Parse one room from a directory or archive, optionally saving its native files.
    Import {
        source: PathBuf,
        /// A new directory for the imported room.
        #[arg(long, conflicts_with = "into")]
        output: Option<PathBuf>,
        /// Replace saves and reset runtime state in an existing room. Stop its Agent and games first.
        #[arg(long)]
        into: Option<PathBuf>,
        /// Choose how much configuration to restore along with the saves (default runtime).
        #[arg(long, value_enum, requires = "into")]
        level: Option<ImportLevel>,
    },
    /// Export one room to an explicit local archive path.
    Export {
        #[command(flatten)]
        source: Source,
        #[arg(long)]
        output: PathBuf,
    },
    /// Export and upload one room; explicit S3 values override AWS environment settings.
    Upload {
        #[command(flatten)]
        source: Source,
        #[command(flatten)]
        s3: S3Options,
        #[arg(long, default_value = "")]
        object_prefix: String,
        #[arg(long)]
        url_prefix: Option<String>,
    },
}

pub async fn run(arguments: Arguments, compact: bool) -> Result<()> {
    let rooms = RoomStore::new(arguments.root);
    match arguments.command {
        Command::Import {
            source,
            output,
            into,
            level,
        } => {
            for path in output.iter().chain(into.iter()) {
                super::json_path(path)?;
            }
            let imported = archive::import_cluster(ImportSource::Path(source)).await?;
            let result = if let Some(path) = into {
                let level = level.unwrap_or_default();
                let configuration = imported.apply(&path, level)?;
                let configuration = rooms::without_permissions(json!(configuration));
                json!({"path": path, "level": level, "configuration": configuration})
            } else {
                if let Some(path) = &output {
                    imported.save(path)?;
                }
                json!({"path": output, "configuration": imported.configuration(), "files": imported.files().keys().collect::<Vec<_>>()})
            };
            super::emit(&result, compact)?;
        }
        Command::Export { source, output } => {
            let output = super::json_path(&output)?;
            let archive = source.export(&rooms).await?;
            archive.save(output)?;
            super::emit(
                &json!({"number": source.number, "filename": archive.filename, "path": output}),
                compact,
            )?;
        }
        Command::Upload {
            source,
            s3,
            object_prefix,
            url_prefix,
        } => {
            let store = s3.build()?;
            let archive = source.export(&rooms).await?;
            let mut stop = super::ShutdownSignal::install()?;
            let task = archive.start_upload(store, &object_prefix, url_prefix.as_deref())?;
            let cancelled = stop.cancelled().shared();
            let result = task.wait_until_cancelled(cancelled.clone()).await?;
            let key = result.key.clone();
            // A signal during multipart completion also bounds the single receipt write.
            tokio::select! {
                sent = super::send_json(result, compact) => sent,
                _ = async {
                    cancelled.await;
                    tokio::time::sleep(Duration::from_millis(250)).await;
                } => Err(anyhow!("timed out after shutdown signal")),
            }
            .with_context(|| {
                format!("archive upload committed as {key:?} but receipt write failed")
            })?;
        }
    }
    Ok(())
}
