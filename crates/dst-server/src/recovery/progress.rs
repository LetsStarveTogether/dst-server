//! Fingerprint the latest retained save and everything native truncation can remove.
use std::{
    fs::{File, FileType},
    io::{BufReader, Read},
    path::Path,
};

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

use crate::{
    files::RoomReader,
    saves::{checked_snapshot_id, snapshot_id},
};

pub(super) struct Progress {
    pub before: String,
    pub after: String,
    pub highest: u64,
    pub world: u64,
}

impl Progress {
    pub fn read(room: &RoomReader, shard: &str, session: &str, target: u64) -> Result<Self> {
        super::require_session(room, shard, session)?;
        let directory = Path::new(shard).join("save/session").join(session);
        let entries = room.list_directory(&directory)?;
        let mut before = Sha256::new();
        let mut after = Sha256::new();
        let mut measure = |owner: &Path, entries: &[(String, FileType)]| -> Result<u64> {
            let retained = entries
                .iter()
                .filter_map(|(name, _)| snapshot_id(name))
                .filter(|id| *id <= target)
                .max();
            let mut highest = 0;
            for (name, kind) in entries {
                let base = name.strip_suffix(".meta").unwrap_or(name);
                let Some(id) = checked_snapshot_id(base).with_context(|| {
                    format!("inspect {}", directory.join(owner).join(name).display())
                })?
                else {
                    continue;
                };
                ensure!(
                    kind.is_file(),
                    "snapshot {} is not a regular file",
                    owner.join(name).display()
                );
                if base == name {
                    highest = highest.max(id);
                }
                if id <= target && Some(id) != retained {
                    continue;
                }
                let path = owner.join(name);
                let fingerprint = file_digest(
                    room.open_regular(directory.join(&path))?,
                    path_digest(&path),
                )
                .with_context(|| format!("read snapshot {}", path.display()))?
                .finalize();
                before.update(fingerprint);
                if id <= target {
                    after.update(fingerprint);
                }
            }
            if !owner.as_os_str().is_empty()
                && entries.iter().any(|(name, _)| name == "savelocation")
            {
                let path = owner.join("savelocation");
                let (latest, original, projected) =
                    location_digests(room, &directory, &path, target).with_context(|| {
                        format!(
                            "read player location {}",
                            room.directory().join(&directory).join(path).display()
                        )
                    })?;
                highest = highest.max(latest);
                before.update(original);
                after.update(projected);
            }
            Ok(highest)
        };
        let world = measure(Path::new(""), &entries)?;
        let mut highest = world;
        // The game stores one numbered timeline per player under the session.
        for (name, kind) in &entries {
            ensure!(
                !kind.is_symlink(),
                "symlink in native session directory on {shard}"
            );
            if kind.is_dir() {
                let files = room.list_directory(directory.join(name))?;
                highest = highest.max(measure(Path::new(name), &files)?);
            }
        }
        Ok(Self {
            before: hex(before),
            after: hex(after),
            highest,
            world,
        })
    }
}

fn path_digest(path: &Path) -> Sha256 {
    Sha256::new()
        .chain_update(path.as_os_str().as_encoded_bytes())
        .chain_update([0])
}

/// Native truncation keeps the location header and moves through the target snapshot.
fn location_digests(
    room: &RoomReader,
    directory: &Path,
    path: &Path,
    target: u64,
) -> Result<(u64, [u8; 32], [u8; 32])> {
    let file = room.open_regular(directory.join(path))?;
    let size = file.metadata()?.len();
    ensure!(size % 8 == 1, "invalid player location record length");
    let mut file = BufReader::new(file);
    let mut header = [0];
    file.read_exact(&mut header)?;
    ensure!(header == [0x81], "unknown player location format");
    let mut before = path_digest(path).chain_update(header);
    let mut after = before.clone();
    let mut latest = 0;
    for _ in 0..size / 8 {
        // Each move stores a big-endian snapshot number followed by a shard ID.
        let mut record = [0; 8];
        file.read_exact(&mut record)?;
        let id = u64::from(u32::from_be_bytes(record[..4].try_into().unwrap()));
        ensure!(id > latest, "unordered player location snapshots");
        before.update(record);
        if id <= target {
            after.update(record);
        }
        latest = id;
    }
    Ok((latest, before.finalize().into(), after.finalize().into()))
}

pub(super) fn world_digest(room: &RoomReader, path: &Path) -> Result<String> {
    let file = room.open_regular(path)?;
    let digest = file_digest(file, Sha256::new())
        .with_context(|| format!("read {}", room.directory().join(path).display()))?;
    Ok(hex(digest))
}

fn hex(digest: Sha256) -> String {
    digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn file_digest(mut file: File, mut digest: Sha256) -> Result<Sha256> {
    let mut buffer = [0; 32768];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        digest.update(&buffer[..n]);
    }
    Ok(digest)
}
