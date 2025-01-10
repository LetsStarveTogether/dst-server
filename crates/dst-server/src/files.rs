//! Native configuration I/O, room ownership, and durable offline replacement.
//!
//! A published configuration manifest is always completed by rolling forward.
//! The caller must recover it with the game stopped before starting any shard.

use crate::configuration;
use anyhow::Result;
use std::collections::BTreeMap;
use std::fs::File;
use std::path::{Path, PathBuf};

pub const ROOM_LOCK_FILE: &str = ".dst-room.lock";

pub const CONTROL_FILE: &str = ".dst-control.json";

pub const MAX_FILE_BYTES: usize = 1024 * 1024;

pub const MAX_TRANSACTION_FILES: usize = 1024;

pub const MAX_TRANSACTION_BYTES: usize = 16 * 1024 * 1024;

pub type IniDocument = BTreeMap<String, BTreeMap<String, String>>;

pub type FileChanges = BTreeMap<PathBuf, String>;

/// Hold this lock for the Agent's complete lifetime, including running games.
/// Host operations use the same lock and fail immediately while the Agent owns it.
/// The lock file must never be removed or replaced while the room exists.
pub struct RoomLock {
    directory: PathBuf,
    root: Directory,
    _lock: File,
    owner_pid: u32,
}

impl RoomLock {
    pub fn try_acquire(directory: impl AsRef<Path>) -> Result<Self> {
        todo!()
    }

    pub fn while_stopped(&mut self) -> StoppedRoom<'_> {
        todo!()
    }

    pub fn read_text(&self, relative: impl AsRef<Path>) -> Result<String> {
        todo!()
    }

    pub fn read_ini(&self, relative: impl AsRef<Path>) -> Result<IniDocument> {
        todo!()
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum PermissionFiles {
    /// General configuration must preserve game-written permission lists.
    #[default]
    Preserve,
    /// The caller explicitly requested these replacements with all games stopped.
    ReplaceOffline,
}

/// Mutably borrowing the room prevents the owner from accessing the same guard
/// while an offline configuration operation is in progress.
pub struct StoppedRoom<'a> {
    room: &'a mut RoomLock,
}

impl StoppedRoom<'_> {
    pub fn read_text(&self, relative: impl AsRef<Path>) -> Result<String> {
        todo!()
    }

    pub fn read_ini(&self, relative: impl AsRef<Path>) -> Result<IniDocument> {
        todo!()
    }
}

/// Operations are relative to open directory descriptors. O_NOFOLLOW applies to
/// every traversed component, including existing targets and temporary files.
struct Directory(File);
