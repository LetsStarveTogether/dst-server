//! Native configuration I/O and room ownership.
//! Offline edits validate their inputs, then replace each file independently.

mod directory;

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CString, OsStr};
use std::fs::{File, TryLockError};
use std::io::{ErrorKind, Read};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value};

use crate::{configuration, lua, policy};
pub(crate) use directory::StagedDirectory;
use directory::{Directory, set_owner};

pub const AGENT_SOCKET: &str = ".dst-agent.sock";
pub const ROOM_LOCK_FILE: &str = ".dst-room.lock";
pub const STATE_FILE: &str = ".dst-server.json";
pub const MAX_FILE_BYTES: usize = 1024 * 1024;
pub const MAX_CONFIG_FILES: usize = 1024;
pub const MAX_CONFIG_BYTES: usize = 16 * 1024 * 1024;
const WRITE_TEMPORARY: &str = ".dst-config-write.tmp";
const PERMISSION_FILES: [&str; 3] = ["adminlist.txt", "whitelist.txt", "blocklist.txt"];

pub type IniDocument = BTreeMap<String, BTreeMap<String, String>>;
pub type FileChanges = BTreeMap<PathBuf, String>;

pub(crate) fn encode_state(state: &Map<String, Value>) -> Result<Vec<u8>> {
    let encoded = serde_json::to_vec(state)?;
    ensure!(
        encoded.len() <= MAX_FILE_BYTES,
        "room state JSON exceeds the byte limit"
    );
    Ok(encoded)
}

pub(crate) fn put_section(document: &mut Map<String, Value>, key: &str, value: Value) {
    if value.is_null() || value.as_object().is_some_and(Map::is_empty) {
        document.remove(key);
    } else {
        document.insert(key.into(), value);
    }
}

/// A new room or an imported world may still be missing its runtime state.
pub(crate) fn state_section<T: serde::de::DeserializeOwned + Default>(
    document: &Map<String, Value>,
    section: &str,
) -> Result<T> {
    let Some(value) = document.get(section) else {
        return Ok(T::default());
    };
    serde_path_to_error::deserialize(value).map_err(|error| {
        let path = error.path();
        let reason = error.inner().to_string();
        // Missing fields name schema keys. Other serde errors can include the stored value.
        if reason.starts_with("missing field ") {
            anyhow::anyhow!("{section} at {path}: {reason}")
        } else {
            anyhow::anyhow!("invalid {section} at {path}")
        }
    })
}

/// Native blocklist records separate their user ID and metadata with byte 0xBA.
/// The remaining fields can contain arbitrary bytes and are never text decoded.
fn permission_userid(record: &[u8]) -> Option<&str> {
    let userid = record
        .split(|byte| matches!(byte, b'\n' | b'\r' | 0xba))
        .next()?;
    std::str::from_utf8(userid)
        .ok()
        .filter(|userid| !userid.is_empty())
}

pub(crate) fn permission_users(source: &[u8]) -> Vec<String> {
    source
        .split(|byte| *byte == b'\n')
        .filter_map(permission_userid)
        .map(str::to_owned)
        .collect()
}

/// Preserve every unrelated record, including native ban timestamps and names.
pub(crate) fn edit_permission(source: &[u8], userid: &str, remove: bool) -> Vec<u8> {
    let mut found = false;
    let mut output = Vec::with_capacity(source.len() + userid.len() + 1);
    for record in source.split_inclusive(|byte| *byte == b'\n') {
        if permission_userid(record) == Some(userid) {
            found = true;
            if remove {
                continue;
            }
        }
        output.extend_from_slice(record);
    }
    if !remove && !found {
        if !output.is_empty() && !output.ends_with(b"\n") {
            output.push(b'\n');
        }
        output.extend_from_slice(userid.as_bytes());
        output.push(b'\n');
    }
    output
}

/// Read native files without taking ownership of the room or following symlinks.
pub struct RoomReader {
    directory: PathBuf,
    root: Directory,
}

pub(crate) fn optional<T>(opened: Result<T>) -> Result<Option<T>> {
    match opened {
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|cause| cause.kind() == ErrorKind::NotFound) =>
        {
            Ok(None)
        }
        result => result.map(Some),
    }
}

fn read_config(file: &File) -> Result<Vec<u8>> {
    read_bounded_file(
        file,
        MAX_FILE_BYTES as u64,
        "configuration file exceeds the byte limit",
    )
}

impl RoomReader {
    pub fn open(directory: impl AsRef<Path>) -> Result<Self> {
        let directory = directory.as_ref();
        Ok(Self {
            directory: directory.to_owned(),
            root: Directory::open(directory)?,
        })
    }

    pub fn directory(&self) -> &Path {
        &self.directory
    }

    /// Resolves to the opened directory only while this reader is alive.
    pub(crate) fn fd_path(&self) -> PathBuf {
        self.root.fd_path()
    }

    pub(crate) fn open_agent_socket(&self) -> Result<File> {
        let socket = File::options()
            .read(true)
            .custom_flags(libc::O_PATH | libc::O_NOFOLLOW)
            .open(self.fd_path().join(AGENT_SOCKET))?;
        let metadata = socket.metadata()?;
        ensure!(
            metadata.file_type().is_socket() && metadata.nlink() == 1,
            "room Agent socket must be a Unix socket with a single link"
        );
        Ok(socket)
    }

    pub(crate) fn try_clone(&self) -> Result<Self> {
        Ok(Self {
            directory: self.directory.clone(),
            root: self.root.duplicate()?,
        })
    }

    pub(crate) fn check_current_directory(&self) -> Result<()> {
        let opened = self.root.0.metadata()?;
        let current = optional(Directory::open(self.directory()))?
            .map(|dir| dir.0.metadata())
            .transpose()?;
        ensure!(
            current.is_some_and(
                |current| (current.dev(), current.ino()) == (opened.dev(), opened.ino())
            ),
            std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "room directory changed since it was opened"
            )
        );
        Ok(())
    }

    pub(crate) fn check_game_storage_access(&self) -> Result<()> {
        for name in [c".", c"trash", c"Agreements"] {
            // SAFETY: the room owns the directory descriptor and each name is NUL-terminated.
            if unsafe {
                libc::faccessat(
                    self.root.0.as_raw_fd(),
                    name.as_ptr(),
                    libc::W_OK | libc::X_OK,
                    libc::AT_EACCESS,
                )
            } == 0
            {
                continue;
            }
            let error = std::io::Error::last_os_error();
            if name != c"." && error.kind() == ErrorKind::NotFound {
                continue;
            }
            let path = self.directory.join(name.to_str()?);
            return Err(error).with_context(|| {
                format!(
                    "game storage directory {} must be writable and searchable",
                    path.display()
                )
            });
        }
        Ok(())
    }

    pub fn read_text(&self, relative: impl AsRef<Path>) -> Result<String> {
        String::from_utf8(read_config(&self.open_regular(relative)?)?)
            .context("read UTF-8 configuration text")
    }

    pub fn read_optional_text(&self, relative: impl AsRef<Path>) -> Result<Option<String>> {
        let relative = relative.as_ref();
        self.read_optional_bytes(relative)
            .and_then(|bytes| {
                bytes
                    .map(String::from_utf8)
                    .transpose()
                    .context("read UTF-8 configuration text")
            })
            .with_context(|| format!("read {}", self.directory.join(relative).display()))
    }

    pub fn read_optional_bytes(&self, relative: impl AsRef<Path>) -> Result<Option<Vec<u8>>> {
        optional(self.open_regular(relative))?
            .as_ref()
            .map(read_config)
            .transpose()
    }

    pub(crate) fn open_regular(&self, relative: impl AsRef<Path>) -> Result<File> {
        let (parent, name) = self.root.parent(relative.as_ref(), false)?;
        parent.open_file(&name, libc::O_RDONLY, 0)
    }

    pub(crate) fn entry_type(&self, relative: &Path) -> Result<Option<libc::mode_t>> {
        let Some((parent, name)) = self.root.existing_parent(relative)? else {
            return Ok(None);
        };
        parent.kind(&name)
    }

    pub(crate) fn has_file(&self, relative: &Path) -> Result<bool> {
        match self.entry_type(relative)? {
            None => Ok(false),
            Some(libc::S_IFREG) => Ok(true),
            Some(_) => bail!("{} must be a regular file", relative.display()),
        }
    }

    pub(crate) fn list_directory(
        &self,
        relative: impl AsRef<Path>,
    ) -> Result<Vec<(String, std::fs::FileType)>> {
        let relative = relative.as_ref();
        if relative.as_os_str().is_empty() {
            return self.root.entries();
        }
        let (parent, name) = self.root.parent(relative, false)?;
        parent.child(&name, false, 0o755)?.entries()
    }

    /// Immediate directory names, excluding controller and shared Mod directories.
    pub fn shard_directories(&self) -> Result<Vec<String>> {
        let mut names = Vec::new();
        for (name, kind) in self.root.entries()? {
            if name.starts_with('.') || name == "mods" {
                continue;
            }
            let storage_directory = configuration::is_game_storage_directory(&name);
            if configuration::reserved_game_storage(&name) {
                let marker = Path::new(&name).join("server.ini");
                if kind.is_dir()
                    && self
                        .entry_type(&marker)
                        .with_context(|| {
                            format!(
                                "inspect game storage at {}",
                                self.directory.join(&marker).display()
                            )
                        })?
                        .is_some()
                {
                    bail!(
                        "{} defines a shard at a reserved game storage path",
                        self.directory.join(&marker).display()
                    );
                }
                if storage_directory {
                    ensure!(
                        kind.is_dir(),
                        "{} must be a directory for game storage",
                        self.directory.join(&name).display()
                    );
                } else {
                    ensure!(
                        kind.is_file(),
                        "{} must be a regular file for the game's Mod ban list",
                        self.directory.join(&name).display()
                    );
                }
                continue;
            }
            ensure!(
                !kind.is_symlink(),
                "managed directory entries cannot be symlinks: {}",
                self.directory.join(&name).display()
            );
            if kind.is_dir() {
                names.push(name);
            }
        }
        Ok(names)
    }

    pub fn read_state(&self) -> Result<Map<String, Value>> {
        Ok(self.state_file()?.unwrap_or_default())
    }

    fn state_file(&self) -> Result<Option<Map<String, Value>>> {
        let Some(file) = optional(self.root.open_file(STATE_FILE, libc::O_RDONLY, 0))? else {
            return Ok(None);
        };
        let value: Value = crate::model::parse_unique_json(&read_config(&file)?)
            .map_err(|_| anyhow::anyhow!("invalid room state JSON"))?;
        match value {
            Value::Object(object) => Ok(Some(object)),
            _ => bail!("room state JSON must be an object"),
        }
    }

    pub fn read_ini(&self, relative: impl AsRef<Path>) -> Result<IniDocument> {
        let relative = relative.as_ref();
        let path = self.directory.join(relative);
        let source = self
            .read_text(relative)
            .with_context(|| format!("read {}", path.display()))?;
        Ok(configuration::Ini::parse(&path, &source, ini_kind(relative))?.into_sections())
    }

    /// Static data only: executable Lua produces an error here without affecting
    /// topology discovery or the game's native loading of the same file.
    pub fn read_lua_table(&self, relative: impl AsRef<Path>) -> Result<Value> {
        lua::parse_return_table(&self.read_text(relative)?)
    }
}

/// Exclusive advisory file lock that only unlocks in the acquiring process.
/// Forked children inherit this descriptor until exec; only the owner may unlock it.
pub(crate) struct ProcessFileLock {
    file: File,
    owner_pid: u32,
}

impl ProcessFileLock {
    pub(crate) fn try_lock(file: File, busy_context: &'static str) -> Result<Self> {
        file.try_lock()
            .map_err(|error| match error {
                TryLockError::WouldBlock => std::io::Error::from_raw_os_error(libc::EWOULDBLOCK),
                TryLockError::Error(error) => error,
            })
            .context(busy_context)?;
        Ok(Self {
            file,
            owner_pid: std::process::id(),
        })
    }

    #[cfg(test)]
    pub(crate) fn raw_parts(&self) -> (std::os::fd::RawFd, u32) {
        (self.file.as_raw_fd(), self.owner_pid)
    }

    #[cfg(test)]
    pub(crate) unsafe fn from_raw_parts(fd: std::os::fd::RawFd, owner_pid: u32) -> Self {
        use std::os::fd::FromRawFd;
        // SAFETY: caller transfers a newly owned descriptor (for example from dup).
        Self {
            file: unsafe { File::from_raw_fd(fd) },
            owner_pid,
        }
    }
}

impl Drop for ProcessFileLock {
    fn drop(&mut self) {
        if self.owner_pid == std::process::id() {
            let _ = self.file.unlock();
        }
    }
}

/// Read up to `limit` bytes from a stream, failing if more data follows.
pub(crate) fn read_bounded(mut reader: impl Read, limit: u64, too_large: &str) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .by_ref()
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit, "{too_large}");
    Ok(bytes)
}

/// Read an open regular file up to `limit` bytes, checking both metadata and actual bytes read.
pub(crate) fn read_bounded_file(file: &File, limit: u64, too_large: &str) -> Result<Vec<u8>> {
    let size = file.metadata()?.len();
    ensure!(size <= limit, "{too_large}");
    let mut bytes = Vec::with_capacity(size as usize);
    file.take(limit.saturating_add(1)).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit, "{too_large}");
    Ok(bytes)
}

/// Hold this lock for the Agent's complete lifetime, including running games.
/// Mutating Host operations use the same lock and fail while the Agent owns it.
/// The lock file must never be removed or replaced while the room exists.
pub struct RoomLock {
    // Drop lock before the directory descriptor so unlocking precedes close.
    _lock: ProcessFileLock,
    reader: RoomReader,
}

impl std::ops::Deref for RoomLock {
    type Target = RoomReader;
    fn deref(&self) -> &RoomReader {
        &self.reader
    }
}

impl RoomLock {
    pub fn try_acquire(directory: impl AsRef<Path>) -> Result<Self> {
        Self::from_reader(RoomReader::open(directory)?)
    }

    pub(crate) fn from_reader(reader: RoomReader) -> Result<Self> {
        let lock = match reader
            .root
            .open_file(ROOM_LOCK_FILE, libc::O_RDWR | libc::O_CREAT, 0o600)
        {
            Ok(lock) => lock,
            Err(error) => {
                // Import may have exchanged and already removed our opened directory.
                reader.check_current_directory()?;
                return Err(error);
            }
        };
        let lock = ProcessFileLock::try_lock(lock, "room is busy or cannot be locked")?;
        let room = Self {
            _lock: lock,
            reader,
        };
        room.check_current_directory()?;
        Ok(room)
    }

    /// The caller must ensure every game process has exited and its output has
    /// drained before creating this handle, and keep games stopped until it drops.
    /// This is an ownership contract, not process detection or a stop operation.
    pub fn while_stopped(&mut self) -> StoppedRoom<'_> {
        StoppedRoom { room: self }
    }

    /// Admin lists have no native mutation API; the Agent reloads permissions
    /// after this replacement while holding its operation and room locks.
    pub(crate) fn replace_adminlist(&mut self, contents: &[u8]) -> Result<()> {
        self.replace_permission("adminlist.txt", contents)
    }

    fn replace_permission(&mut self, name: &str, contents: &[u8]) -> Result<()> {
        ensure!(
            PERMISSION_FILES.contains(&name),
            "invalid permission filename"
        );
        ensure!(
            contents.len() <= MAX_FILE_BYTES,
            "permission file exceeds the byte limit"
        );
        self.root.replace(name, contents, 0o600)
    }

    pub(crate) fn write_driver_options(&self, shard: &str, encoded: &[u8]) -> Result<()> {
        configuration::validate_configured_shard_name(shard)?;
        let directory = self.root.child(shard, false, 0o755)?;
        ensure!(
            directory.kind("server.ini")? == Some(libc::S_IFREG),
            "{shard} has no regular server.ini"
        );
        directory.replace("dst_server_driver.json", encoded, 0o600)
    }

    pub(crate) fn sync_directory(&self) -> Result<()> {
        self.root.sync()
    }

    /// Re-read the SDK state file before changing one part of it so recovery,
    /// policy and activity updates preserve each other's fields.
    pub fn update_state<T>(
        &mut self,
        update: impl FnOnce(&mut Map<String, Value>) -> Result<T>,
    ) -> Result<T> {
        let original = self.state_file()?;
        let mut value = original.clone().unwrap_or_default();
        let result = update(&mut value)?;
        if !value.is_empty() && original.as_ref() != Some(&value) {
            let encoded = encode_state(&value)?;
            self.root.replace(STATE_FILE, &encoded, 0o600)?;
        } else if value.is_empty() && original.is_some() {
            self.root.remove_regular_if_present(STATE_FILE)?;
            self.root.sync()?;
        }
        Ok(result)
    }

    /// Validate the complete room before exchanging it, retaining the lock inode.
    pub(crate) fn replace_import<T>(
        self,
        changes: &BTreeMap<PathBuf, impl AsRef<[u8]>>,
        replaced: &BTreeSet<PathBuf>,
        validate: impl FnOnce(&RoomReader) -> Result<T>,
    ) -> Result<T> {
        let destination = std::path::absolute(self.directory())?;
        let opened = self.root.0.metadata()?;
        for ancestor in std::env::current_dir()?.ancestors() {
            let current = std::fs::metadata(ancestor)?;
            ensure!(
                (current.dev(), current.ino()) != (opened.dev(), opened.ino()),
                "import destination contains the current working directory; run the import from outside the room"
            );
        }
        let parent = Directory::open(destination.parent().context("room must have a parent")?)?;
        let name = destination.file_name().context("room must have a name")?;
        let temporary = parent.import_directory()?;
        let temporary_name = temporary.path().file_name().unwrap().to_owned();
        let discarded = destination.with_file_name(&temporary_name);
        let mut published = false;
        let result = (|| -> Result<T> {
            let root = parent.child_os(&temporary_name, false, 0o700)?;
            set_owner(&root.0, &self.root.0.metadata()?)?;
            root.write_imported(changes)?;
            self.root.preserve_import(&root, Path::new(""), replaced)?;
            let validated = validate(&RoomReader {
                directory: discarded.clone(),
                root,
            })?;
            let current = parent.child_os(name, false, 0)?.0.metadata()?;
            ensure!(
                (current.dev(), current.ino()) == (opened.dev(), opened.ino()),
                "room directory changed during import"
            );
            let source = CString::new(temporary_name.as_bytes())?;
            let destination = CString::new(name.as_bytes())?;
            // SAFETY: both names and their owned parent descriptor remain live.
            if unsafe {
                libc::renameat2(
                    parent.0.as_raw_fd(),
                    source.as_ptr(),
                    parent.0.as_raw_fd(),
                    destination.as_ptr(),
                    libc::RENAME_EXCHANGE,
                )
            } != 0
            {
                return Err(std::io::Error::last_os_error()).context("publish imported room");
            }
            published = true;
            parent.sync()?;
            Ok(validated)
        })();
        let temporary_path = temporary.keep();
        if published && result.is_err() {
            return result.with_context(|| {
                format!(
                    "import applied but durability is unconfirmed; previous room retained at {}",
                    discarded.display()
                )
            });
        }
        let cleanup = (|| -> Result<()> {
            parent
                .child_os(&temporary_name, false, 0)?
                .allow_removal()?;
            std::fs::remove_dir_all(&temporary_path)?;
            parent.sync()
        })();
        match (result, cleanup) {
            (Err(error), Err(cleanup)) => Err(error.context(format!(
                "import rejected; cleanup failed at {}: {cleanup:#}",
                discarded.display()
            ))),
            (Err(error), Ok(())) => Err(error),
            (Ok(validated), cleanup) => {
                cleanup.with_context(|| {
                    format!("import applied; cleanup failed at {}", discarded.display())
                })?;
                Ok(validated)
            }
        }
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

impl std::ops::Deref for StoppedRoom<'_> {
    type Target = RoomReader;
    fn deref(&self) -> &RoomReader {
        self.room
    }
}

impl StoppedRoom<'_> {
    pub(crate) fn create_directory(&mut self, relative: &Path) -> Result<()> {
        let (parent, name) = self.root.parent(relative, true)?;
        parent.child(&name, true, 0o755)?;
        Ok(())
    }

    pub(crate) fn replace_permission(&mut self, name: &str, contents: &[u8]) -> Result<()> {
        self.room.replace_permission(name, contents)
    }

    /// Replace files in order, stopping at the first I/O error.
    /// Earlier writes remain applied; re-read configuration and maintenance after an error.
    pub fn write_files(
        &mut self,
        files: FileChanges,
        removed: Vec<PathBuf>,
        permissions: PermissionFiles,
    ) -> Result<Vec<PathBuf>> {
        validate_changes(&files, &removed, permissions)?;
        for path in files.keys().chain(&removed) {
            self.room.root.check_target(path)?;
        }
        let before = if files.keys().chain(&removed).any(|path| {
            path == Path::new("mods/modsettings.lua")
                || path.components().count() == 2
                    && matches!(
                        path.file_name().and_then(OsStr::to_str),
                        Some("server.ini" | "modoverrides.lua")
                    )
        }) {
            let mods = policy::PolicyState::load(self.room)?.mods;
            (!mods.targets.is_empty() && mods.phase != policy::ModPhase::Updating)
                .then(|| configured_mods(self.room))
                .transpose()?
        } else {
            None
        };
        let result: Result<_> = (|| {
            let mut written = Vec::with_capacity(files.len() + removed.len());
            for (path, contents) in files {
                let (parent, name) = self.room.root.parent(&path, true)?;
                let private = ["cluster.ini", "cluster_token.txt", "server.ini"]
                    .contains(&name.as_str())
                    || PERMISSION_FILES.contains(&name.as_str());
                parent
                    .replace(
                        &name,
                        contents.as_bytes(),
                        if private { 0o600 } else { 0o644 },
                    )
                    .with_context(|| format!("write configuration {}", path.display()))?;
                written.push(path);
            }
            for path in removed {
                if let Some((parent, name)) = self.room.root.existing_parent(&path)? {
                    parent.remove_regular_if_present(&name)?;
                    parent.sync()?;
                }
                written.push(path);
            }
            Ok(written)
        })();
        // shortcut: config and maintenance save separately; durable before evidence is needed for automatic recovery across failures.
        let reconciled = before.map_or(Ok(()), |before| {
            reconcile_mod_configuration(self.room, &before)
        });
        match (result, reconciled) {
            (Err(error), Err(reconcile)) => {
                let message =
                    format!("{error:#}; Mod maintenance reconciliation failed: {reconcile:#}");
                Err(error.context(message))
            }
            (Err(error), Ok(())) => Err(error),
            (Ok(written), result) => {
                result
                    .context("configuration applied, but Mod maintenance reconciliation failed")?;
                Ok(written)
            }
        }
    }
}

struct ConfiguredMods {
    certain: BTreeSet<u64>,
    possible: BTreeSet<u64>,
}

// Undecodable or dynamic Lua leaves maintenance targets uncertain.
fn read_mod_config<T>(
    room: &RoomReader,
    path: impl AsRef<Path>,
    parse: fn(&str) -> Result<T>,
) -> Result<Option<T>> {
    let bytes = room.read_optional_bytes(path)?;
    Ok(bytes
        .as_deref()
        .and_then(|source| std::str::from_utf8(source).ok())
        .and_then(|source| parse(source).ok()))
}

// Each active shard has an entry even when its Lua cannot prove Mod participation.
fn configured_mods(room: &RoomReader) -> Result<BTreeMap<String, Option<ConfiguredMods>>> {
    let forced = read_mod_config(
        room,
        "mods/modsettings.lua",
        crate::settings::ModSettings::parse,
    )?
    .map(|shared| shared.workshop_items());
    let mut configured = BTreeMap::new();
    for shard in room.shard_directories()? {
        if room
            .read_optional_bytes(format!("{shard}/server.ini"))?
            .is_none()
        {
            continue;
        }
        let path = format!("{shard}/modoverrides.lua");
        let entry = configured.entry(shard).or_default();
        let Some(forced) = &forced else { continue };
        let Some(overrides) = read_mod_config(room, path, crate::settings::ModOverrides::parse)?
        else {
            continue;
        };
        let mut possible = overrides.workshop_items();
        let mut certain = possible.clone();
        // Numeric names may resolve to local Mods, so they cannot prove Workshop participation.
        for (name, entry) in overrides.data().entries.iter().flatten() {
            let Ok(id) = crate::settings::workshop_id(name) else {
                continue;
            };
            match entry.enabled() {
                Some(true) => {
                    possible.insert(id);
                }
                Some(false) => {
                    certain.remove(&id);
                }
                None => {}
            }
        }
        certain.extend(forced);
        possible.extend(forced);
        *entry = Some(ConfiguredMods { certain, possible });
    }
    Ok(configured)
}

fn reconcile_mod_configuration(
    room: &mut RoomLock,
    before: &BTreeMap<String, Option<ConfiguredMods>>,
) -> Result<()> {
    let after = configured_mods(room)?;
    policy::ModMaintenance::update_offline(room, |mods| {
        reconcile_mod_targets(mods, before, &after);
        Ok(())
    })
}

fn reconcile_mod_targets(
    mods: &mut policy::ModMaintenance,
    before: &BTreeMap<String, Option<ConfiguredMods>>,
    after: &BTreeMap<String, Option<ConfiguredMods>>,
) {
    for (id, target) in &mut mods.targets {
        target
            .shards
            .retain(|shard| match (before.get(shard), after.get(shard)) {
                (Some(_), None) => false,
                (Some(Some(before)), Some(Some(after))) => {
                    !before.certain.contains(id) || after.possible.contains(id)
                }
                _ => true,
            });
        for (shard, current) in after {
            let Some(current) = current else { continue };
            let newly_enabled = match before.get(shard) {
                None => true,
                Some(Some(previous)) => !previous.certain.contains(id),
                Some(None) => false,
            };
            if current.certain.contains(id) && newly_enabled {
                target.shards.insert(shard.clone());
            }
        }
    }
    mods.targets.retain(|_, target| !target.shards.is_empty());
    if mods.targets.is_empty() {
        *mods = Default::default();
    }
}

fn validate_changes(
    files: &FileChanges,
    removed: &[PathBuf],
    permissions: PermissionFiles,
) -> Result<()> {
    ensure!(
        files.len() + removed.len() <= MAX_CONFIG_FILES,
        "configuration update file count is outside its limit"
    );
    let mut paths: BTreeSet<_> = files.keys().cloned().collect();
    let mut bytes = 0_usize;
    for (path, contents) in files {
        let components = relative_components(path)?;
        ensure!(
            !components.iter().any(|name| name.starts_with(".dst-")),
            "configuration update cannot replace controller files"
        );
        ensure!(
            contents.len() <= MAX_FILE_BYTES,
            "configuration file exceeds the byte limit"
        );
        ensure!(
            !contents.contains('\0'),
            "configuration text cannot contain NUL"
        );
        bytes = bytes
            .checked_add(contents.len())
            .context("configuration update size overflow")?;
        ensure!(
            bytes <= MAX_CONFIG_BYTES,
            "configuration update exceeds the byte limit"
        );
        if components.len() == 1 && PERMISSION_FILES.contains(&components[0]) {
            ensure!(
                permissions == PermissionFiles::ReplaceOffline,
                "permission files require an explicit offline replacement"
            );
            ensure!(
                !contents.contains('\r'),
                "permission files cannot contain CR"
            );
        }
        if path.extension().is_some_and(|extension| extension == "ini") {
            configuration::Ini::parse(path, contents, ini_kind(path))?;
        }
    }
    for path in removed {
        let parts = relative_components(path)?;
        ensure!(
            parts.len() == 2
                && !parts[0].starts_with('.')
                && parts[0] != "mods"
                && [
                    "server.ini",
                    "worldgenoverride.lua",
                    "leveldataoverride.lua"
                ]
                .contains(&parts[1]),
            "only shard configuration files can be removed"
        );
        ensure!(
            paths.insert(path.clone()),
            "duplicate configuration update path"
        );
    }
    for path in &paths {
        ensure!(
            !path
                .ancestors()
                .skip(1)
                .any(|ancestor| paths.contains(ancestor)),
            "a configuration file cannot be another file's parent directory"
        );
    }
    Ok(())
}

pub fn render_ini(document: &IniDocument) -> Result<String> {
    let mut source = String::new();
    for (section, fields) in document {
        ensure!(identifier(section), "invalid INI section name");
        source.push_str(&format!("[{section}]\n"));
        for (key, value) in fields {
            ensure!(identifier(key), "invalid INI option name");
            ensure!(
                configuration::INI_VALUE.is_match(value),
                "INI value contains unsupported control or surrounding whitespace"
            );
            source.push_str(&format!("{key} = {value}\n"));
            ensure!(
                source.len() <= MAX_FILE_BYTES,
                "INI configuration exceeds the byte limit"
            );
        }
        source.push('\n');
    }
    configuration::Ini::parse(Path::new("configuration.ini"), &source, None)?;
    Ok(source)
}

pub fn render_lua_table(value: &Value) -> Result<String> {
    ensure!(value.is_object(), "Lua configuration must be an object");
    let source = format!("return {}\n", lua::render_literal(value)?);
    lua::parse_return_table(&source)?;
    Ok(source)
}

fn ini_kind(path: &Path) -> Option<bool> {
    match path.file_name().and_then(OsStr::to_str) {
        Some("cluster.ini") => Some(false),
        Some("server.ini") => Some(true),
        _ => None,
    }
}

fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

pub(crate) fn relative_components(path: &Path) -> Result<Vec<&str>> {
    let text = path.to_str().context("configuration path must be UTF-8")?;
    ensure!(
        !text.is_empty() && text.len() <= 4096 && !text.contains(['\0', '\r', '\n', '\\']),
        "unsafe relative configuration path"
    );
    let parts: Vec<_> = text.split('/').collect();
    ensure!(
        parts.len() <= 16
            && parts
                .iter()
                .all(|part| !part.is_empty() && *part != "." && *part != ".." && part.len() <= 255),
        "unsafe relative configuration path"
    );
    Ok(parts)
}

/// Create a room path while refusing symlinks in every existing component.
pub fn create_directory(path: impl AsRef<Path>) -> Result<()> {
    Directory::open_with_creation(path.as_ref(), true).map(|_| ())
}

/// Write a new native tree once and publish it without replacing any existing path.
pub(crate) fn write_new_directory(
    destination: &Path,
    files: &BTreeMap<PathBuf, Vec<u8>>,
) -> Result<()> {
    let staged = StagedDirectory::new(destination)?;
    staged.reader.root.write_imported(files)?;
    staged.publish()
}

pub(crate) fn publish_new_tree(
    destination: &Path,
    write: impl FnOnce(&Path) -> Result<()>,
) -> Result<()> {
    let staged = StagedDirectory::new(destination)?;
    write(staged.reader.directory())?;
    staged.publish()
}

#[cfg(test)]
mod tests;
