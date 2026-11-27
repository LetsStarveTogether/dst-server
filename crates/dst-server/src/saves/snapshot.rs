//! Snapshot identity, native framing, and selection shared by inspection and map readers.

use std::{
    fs::File,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use super::{KleiEncoding, checked_session, checked_snapshot_id, klei, snapshot_file};
use crate::{configuration::validate_configured_shard_name, files::RoomReader};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotRef {
    pub shard: String,
    pub session: String,
    pub snapshot_id: u64,
}

impl SnapshotRef {
    pub fn world_file(&self) -> crate::Result<PathBuf> {
        validate_configured_shard_name(&self.shard)?;
        let file = format!("session/{}/{:010}", self.session, self.snapshot_id);
        Ok(snapshot_file(&self.shard, &self.session, &file)?.1)
    }

    pub(crate) fn validate_world(&self, bytes: &[u8]) -> Result<Option<f64>> {
        dst_worldgen::validate_save(&klei::payload(bytes)?, &self.session)
    }

    pub(crate) fn check_generated(&self, room: &RoomReader) -> Result<()> {
        let path = self.world_file()?;
        let check = || -> Result<()> {
            let bytes = world_bytes(&room.open_regular(&path)?)?;
            self.validate_world(&bytes)?
                .context("missing meta.saveversion")?;
            Ok(())
        };
        check().with_context(|| format!("validate stopped world {}", path.display()))
    }

    pub(crate) fn check_session(&self, stored: Option<&str>) -> Result<()> {
        ensure!(
            stored.is_none_or(|session| session == self.session),
            "world metadata disagrees with {} session {} snapshot {:010}",
            self.shard,
            self.session,
            self.snapshot_id
        );
        Ok(())
    }
}

pub(crate) fn world_bytes(file: &File) -> Result<Vec<u8>> {
    let limit = dst_worldgen::MAX_SAVE_BYTES;
    crate::files::read_bounded_file(
        file,
        limit as u64,
        &format!("world file exceeds {limit} bytes"),
    )
}

pub fn read_world_bytes(path: &Path) -> Result<Vec<u8>> {
    crate::files::open_regular(path)
        .and_then(|file| world_bytes(&file))
        .with_context(|| format!("read world file {}", path.display()))
}

pub(crate) fn parse_complete<T>(
    bytes: &[u8],
    parse: impl FnOnce(&[u8], KleiEncoding) -> Result<T>,
) -> Result<Option<T>> {
    let (encoding, payload) = match klei::decode(bytes) {
        Err(error) if is_truncated(&error) => return Ok(None),
        result => result?,
    };
    // A complete compressed frame cannot acquire more Lua as the file grows.
    if encoding == KleiEncoding::Klei1D {
        return parse(&payload, encoding).map(Some);
    }
    let start = payload.trim_ascii_start();
    if b"local".starts_with(start)
        || b"return".starts_with(start)
        || (starts_local_statement(start) && !has_native_footer(&payload, false))
    {
        return Ok(None);
    }
    match parse(&payload, encoding) {
        Err(error) if start.starts_with(b"return") && is_truncated(&error) => Ok(None),
        result => result.map(Some),
    }
}

fn is_truncated(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<std::io::Error>()
        .is_some_and(|e| e.kind() == ErrorKind::UnexpectedEof)
}

pub(crate) fn starts_local_statement(start: &[u8]) -> bool {
    matches!(start.strip_prefix(b"local"), Some([next, ..]) if next.is_ascii_whitespace())
}

pub(crate) fn has_native_footer(bytes: &[u8], sampled: bool) -> bool {
    let mut tail = bytes.trim_suffix(&[0]).trim_ascii_end().trim_suffix(b";");
    for word in [b"savedata".as_slice(), b"return"] {
        tail = tail.trim_ascii_end();
        let Some(before) = tail.strip_suffix(word) else {
            // Whitespace can push part or all of the token outside the sample.
            return sampled && word.ends_with(tail);
        };
        tail = before;
    }
    true
}

/// The shard index identifies one session. Only an implicit snapshot may fall back while DST writes.
pub(crate) fn select<T>(
    shard: &str,
    session: String,
    snapshot: Option<u64>,
    list: impl FnOnce(&Path) -> Result<Vec<String>>,
    load: impl FnMut(&SnapshotRef) -> Result<Option<T>>,
) -> Result<T> {
    validate_configured_shard_name(shard)?;
    let session = checked_session(Some(session))?.context("missing world session")?;
    let directory = Path::new(shard).join("save/session").join(&session);
    let ids = if snapshot.is_some() {
        Vec::new()
    } else {
        ids(list(&directory)
            .with_context(|| format!("list world snapshots in {}", directory.display()))?)?
    };
    select_from(shard, &session, snapshot, &ids, load)
}

pub(crate) fn ids(names: Vec<String>) -> Result<Vec<u64>> {
    let mut ids = Vec::new();
    for name in names {
        if let Some(id) = checked_snapshot_id(&name)? {
            ids.push(id);
        }
    }
    ids.sort_unstable_by_key(|id| std::cmp::Reverse(*id));
    Ok(ids)
}

pub(crate) fn select_from<T>(
    shard: &str,
    session: &str,
    snapshot: Option<u64>,
    ids: &[u64],
    mut load: impl FnMut(&SnapshotRef) -> Result<Option<T>>,
) -> Result<T> {
    let directory = Path::new(shard).join("save/session").join(session);
    let mut read = |id| {
        load(&SnapshotRef {
            shard: shard.into(),
            session: session.to_owned(),
            snapshot_id: id,
        })
    };
    if let Some(id) = snapshot {
        let name = format!("{id:010}");
        ensure!(
            checked_snapshot_id(&name)?.is_some(),
            "invalid world snapshot number {id}"
        );
        return read(id)?.with_context(|| {
            format!(
                "missing or incomplete world snapshot {}",
                directory.join(name).display()
            )
        });
    }

    for &id in ids {
        if let Some(value) = read(id)? {
            return Ok(value);
        }
    }
    bail!("no complete world snapshot in {}", directory.display())
}
