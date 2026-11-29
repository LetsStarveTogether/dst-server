//! Offline native DST save inspection, entity querying, and KLEI 1 / KLEI 1D decoding.

use std::{io::Write, path::PathBuf};

use anyhow::{Context, Result, ensure};
use clap::{Args, Subcommand};
use serde_json::json;

use dst_assets::io::{read_bounded_file, write_atomic};

use crate::{
    output::emit,
    saves::{
        self, EntityFilter, decode_klei,
        inspect::{Source, read_file},
        parse_player, parse_world,
    },
};

#[derive(Args)]
pub(super) struct Arguments {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Inspect saved world progress (clock, season, mods, entity counts) in a room, archive, or world file.
    Inspect {
        source: PathBuf,
        #[arg(long)]
        shard: Option<String>,
        #[arg(long, requires = "shard")]
        snapshot: Option<u64>,
    },
    /// List saved players in a room/archive, or parse a standalone player snapshot file.
    Players {
        source: PathBuf,
        #[arg(long)]
        shard: Option<String>,
        /// Filter to one Klei user ID (e.g. KU_xxxxxxxx).
        #[arg(long)]
        userid: Option<String>,
        /// Include raw parsed Lua data tables.
        #[arg(long)]
        raw: bool,
    },
    /// Query entities and prefab counts from a world file, room (--shard), or archive (--shard).
    Entities {
        source: PathBuf,
        #[arg(long)]
        shard: Option<String>,
        #[arg(long, requires = "shard")]
        snapshot: Option<u64>,
        /// Filter to one or more exact prefab names.
        #[arg(long = "prefab")]
        prefabs: Vec<String>,
        /// Filter to prefabs starting with this prefix.
        #[arg(long)]
        prefix: Option<String>,
        /// Maximum entity records returned (default 100; use --counts-only for 0).
        #[arg(long, default_value_t = 100)]
        limit: usize,
        /// Return only per-prefab counts without individual entity records.
        #[arg(long, conflicts_with = "limit")]
        counts_only: bool,
        /// Include each entity's full `data` table.
        #[arg(long)]
        data: bool,
    },
    /// Unwrap KLEI 1 / KLEI 1D persistent containers (profile, modindex, shardindex) to plain bytes.
    Decode {
        input: PathBuf,
        #[arg(long)]
        output: Option<PathBuf>,
        #[arg(long)]
        overwrite: bool,
    },
}

pub(super) async fn run(arguments: Arguments, compact: bool) -> Result<()> {
    match arguments.command {
        Command::Inspect {
            source,
            shard,
            snapshot,
        } => match Source::open(source, shard.as_deref(), snapshot).await? {
            Source::File { file, .. } => emit(&read_file(file, parse_world).await?, compact)?,
            save => {
                emit(&save.inspect_selected(shard, snapshot).await?, compact)?;
            }
        },
        Command::Players {
            source,
            shard,
            userid,
            raw,
        } => match Source::open(source, shard.as_deref(), None).await? {
            Source::File { file, .. } => {
                ensure!(
                    userid.is_none(),
                    "a standalone player snapshot has no user ID selection"
                );
                emit(
                    &read_file(file, move |bytes| parse_player(bytes, raw)).await?,
                    compact,
                )?;
            }
            save => emit(&save.players(shard, userid, raw).await?, compact)?,
        },
        Command::Entities {
            source,
            shard,
            snapshot,
            prefabs,
            prefix,
            limit,
            counts_only,
            data,
        } => {
            let filter = EntityFilter {
                prefabs: prefabs.into_iter().collect(),
                prefix,
                limit: Some(if counts_only { 0 } else { limit }),
                include_data: data,
            };
            let result = saves::query_entities(source, shard, snapshot, filter).await?;
            emit(&result, compact)?;
        }
        Command::Decode {
            input,
            output,
            overwrite,
        } => {
            let decoded = tokio::task::spawn_blocking(move || -> Result<_> {
                let bytes = read_bounded_file(&input, dst_worldgen::MAX_SAVE_BYTES as u64)?;
                Ok(decode_klei(&bytes)?)
            })
            .await
            .context("KLEI decoder stopped")??;
            if let Some(dest) = output {
                super::json_path(&dest)?;
                write_atomic(&dest, &decoded.payload, overwrite)?;
                emit(
                    &json!({
                        "output": dest,
                        "encoding": decoded.encoding,
                        "bytes": decoded.payload.len(),
                    }),
                    compact,
                )?;
            } else {
                std::io::stdout().lock().write_all(&decoded.payload)?;
            }
        }
    }
    Ok(())
}
