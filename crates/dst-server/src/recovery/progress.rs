//! Fingerprint the latest retained save and everything native truncation can remove.
use std::{fs::FileType, io::Read, path::Path};

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};

use crate::{
    files::RoomLock,
    saves::{checked_snapshot_id, snapshot_id},
};

pub(super) struct Progress {
    pub before: String,
    pub after: String,
    pub highest: u64,
    pub world: u64,
}

impl Progress {
    pub fn read(room: &RoomLock, shard: &str, session: &str, target: u64) -> Result<Self> {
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
                let fingerprint = file_digest(room, &directory, &path)
                    .with_context(|| format!("read snapshot {}", path.display()))?;
                before.update(fingerprint);
                if id <= target {
                    after.update(fingerprint);
                }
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
        let hex = |digest: Sha256| {
            digest
                .finalize()
                .iter()
                .map(|v| format!("{v:02x}"))
                .collect()
        };
        Ok(Self {
            before: hex(before),
            after: hex(after),
            highest,
            world,
        })
    }
}

fn file_digest(room: &RoomLock, directory: &Path, path: &Path) -> Result<[u8; 32]> {
    let mut file = room.open_regular(directory.join(path))?;
    let mut digest = Sha256::new();
    digest.update(path.as_os_str().as_encoded_bytes());
    digest.update([0]);
    let mut buffer = [0; 32768];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        digest.update(&buffer[..n]);
    }
    Ok(digest.finalize().into())
}
