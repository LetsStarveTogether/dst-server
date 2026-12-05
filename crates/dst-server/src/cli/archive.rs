//! CLI access to native room imports, exports and multipart uploads.

use std::{path::PathBuf, time::Duration};

use anyhow::{Context, Result, anyhow};
use clap::{Args, Subcommand};
use futures::FutureExt;
use serde_json::json;

use crate::{
    archive::{self, ClusterArchive, ExportOptions, ImportLevel, S3Options},
    config::ClusterConfig,
    rooms::{self, RoomStore},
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
    /// Top-level directory inside the archive.
    #[arg(long, conflicts_with = "client_compatible")]
    archive_root: Option<String>,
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
            archive_root: self.archive_root.clone(),
            compression_level: self.compression_level,
            client_compatible: self.client_compatible,
            configuration: self
                .configuration
                .as_deref()
                .map(|source| -> Result<_> {
                    Ok(ClusterConfig::from_value(super::input(source)?)?)
                })
                .transpose()?,
        };
        Ok(archive::export_with(rooms, self.number, options).await?)
    }
}

#[derive(Subcommand)]
enum Command {
    /// Parse one room from a directory or archive, optionally saving its native files.
    Import {
        source: PathBuf,
        /// A new directory for the imported room.
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Restore an existing room. Stop its Agent and games first.
    Restore {
        source: PathBuf,
        destination: PathBuf,
        /// Every level keeps the password, Steam restrictions, token and permission lists.
        #[arg(long, value_enum, default_value_t)]
        level: ImportLevel,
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
        Command::Import { source, output } => {
            if let Some(path) = &output {
                super::json_path(path)?;
            }
            let imported = archive::import_cluster(source).await?;
            if let Some(path) = &output {
                imported.save(path)?;
            }
            let result = json!({"path": output, "configuration": imported.config(), "files": imported.files().keys().collect::<Vec<_>>()});
            super::emit(&result, compact)?;
        }
        Command::Restore {
            source,
            destination,
            level,
        } => {
            super::json_path(&destination)?;
            let configuration = archive::restore_with(source, &destination, level).await?;
            let configuration = rooms::without_permissions(json!(configuration));
            super::emit(
                &json!({"path": destination, "level": level, "configuration": configuration}),
                compact,
            )?;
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
