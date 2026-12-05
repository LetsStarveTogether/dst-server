//! Directory-descriptor-relative file operations that refuse symlinks.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt, fchown};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use rustix::fs::{self, AtFlags, FileType, Mode, OFlags, RenameFlags, XattrFlags};
use rustix::io::Errno;

use super::{
    AGENT_SOCKET, DIRECTORY_MODE, RoomReader, WRITE_TEMPORARY, optional, relative_components,
};

/// Operations are relative to open directory descriptors. O_NOFOLLOW applies to
/// every traversed component, including existing targets and temporary files.
pub(super) struct Directory(pub(super) File);

impl AsFd for Directory {
    fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

pub(crate) struct StagedDirectory {
    // TempDir removes through /proc/self/fd, so it must drop before the parent descriptor.
    temporary: tempfile::TempDir,
    parent: Directory,
    name: OsString,
    pub(crate) reader: RoomReader,
}

impl StagedDirectory {
    pub(crate) fn new(destination: &Path) -> Result<Self> {
        let name = destination
            .file_name()
            .context("destination must name a new directory")?;
        ensure!(
            !name.as_encoded_bytes().contains(&0),
            "destination name contains NUL"
        );
        let parent = Directory::open_with_creation(
            destination
                .parent()
                .filter(|path| !path.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
            true,
        )?;
        let temporary = parent.import_directory()?;
        let directory = temporary.path().to_owned();
        let root = parent.child(directory.file_name().unwrap(), None)?;
        Ok(Self {
            temporary,
            parent,
            name: name.to_owned(),
            reader: RoomReader { directory, root },
        })
    }

    pub(crate) fn write(&self, path: &Path, source: impl Read) -> Result<u64> {
        let root = &self.reader.root;
        let written = root.import_file(path, source, &root.0.metadata()?)?;
        root.sync()?;
        Ok(written)
    }

    pub(crate) fn publish(&self) -> Result<()> {
        let source = self.temporary.path().file_name().unwrap();
        fs::renameat_with(
            &self.parent,
            source,
            &self.parent,
            &self.name,
            RenameFlags::NOREPLACE,
        )
        .map_err(io::Error::from)
        .context("publish imported directory (must not already exist)")?;
        self.parent.sync().context(
            "directory published but durability is unconfirmed because parent directory sync failed",
        )
    }
}

impl Directory {
    pub(super) fn fd_path(&self) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.0.as_raw_fd()))
    }

    pub(super) fn import_directory(&self) -> Result<tempfile::TempDir> {
        tempfile::Builder::new()
            .prefix(".dst-import-")
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(self.fd_path())
            .context("create private import directory")
    }

    pub(super) fn allow_removal(&self) -> Result<()> {
        let mode = self.0.metadata()?.permissions().mode();
        self.0
            .set_permissions(std::fs::Permissions::from_mode(mode | 0o700))?;
        for entry in self.fd_path().read_dir()? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                self.child(entry.file_name(), None)?.allow_removal()?;
            }
        }
        Ok(())
    }

    pub(super) fn write_imported(&self, files: &BTreeMap<PathBuf, impl AsRef<[u8]>>) -> Result<()> {
        let owner = self.0.metadata()?;
        for (path, bytes) in files {
            self.import_file(path, bytes.as_ref(), &owner)?;
        }
        self.sync()
    }

    fn import_file(
        &self,
        path: &Path,
        mut source: impl Read,
        owner: &std::fs::Metadata,
    ) -> Result<u64> {
        let (directory, name) = self.parent(path, true)?;
        let mut file = directory.open_file(
            name,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
            Mode::from(0o600),
        )?;
        let written =
            std::io::copy(&mut source, &mut file).context("write imported native file")?;
        set_owner(&file, owner)?;
        file.sync_all()?;
        directory.sync()?;
        Ok(written)
    }

    pub(super) fn preserve_import(
        &self,
        destination: &Self,
        relative: &Path,
        replaced: &BTreeSet<PathBuf>,
    ) -> Result<()> {
        let replacing_save = replaced.contains(relative);
        for (name, kind) in self.entries()? {
            // Presets are local configuration stored alongside replaceable save data.
            if replacing_save && name != "world_presets" {
                continue;
            }
            let path = relative.join(&name);
            if relative.as_os_str().is_empty() && name == AGENT_SOCKET && kind.is_socket() {
                match std::os::unix::net::UnixStream::connect(self.fd_path().join(&name)) {
                    Ok(_) => bail!("room Agent socket is still active"),
                    Err(error) if error.kind() == std::io::ErrorKind::ConnectionRefused => continue,
                    Err(error) => return Err(error).context("inspect room Agent socket"),
                }
            }
            ensure!(
                kind.is_dir() || kind.is_file(),
                "room contains a symlink or special file: {}",
                path.display()
            );
            if replaced.contains(&path) {
                ensure!(
                    kind.is_dir() == (path.file_name().unwrap() == "save"),
                    "unexpected type for imported path: {}",
                    path.display()
                );
                if !kind.is_dir() {
                    continue;
                }
            }
            if kind.is_dir() {
                self.child(&name, None)?.preserve_import(
                    &destination.child(&name, Some(Mode::RWXU))?,
                    &path,
                    replaced,
                )?;
            } else {
                fs::linkat(self, &name, destination, &name, AtFlags::empty())
                    .map_err(io::Error::from)
                    .context("preserve existing room file")?;
            }
        }
        let metadata = self.0.metadata()?;
        set_owner(&destination.0, &metadata)?;
        self.copy_acl(destination)?;
        destination.0.set_permissions(metadata.permissions())?;
        destination.sync()
    }

    fn copy_acl(&self, destination: &Self) -> Result<()> {
        // Restore ACLs before chmod can expose the copied files through group permissions.
        let mut value = vec![0_u8; 64 * 1024];
        for name in [c"system.posix_acl_access", c"system.posix_acl_default"] {
            match fs::fgetxattr(self, name, &mut value) {
                Ok(size) => fs::fsetxattr(destination, name, &value[..size], XattrFlags::empty())
                    .map_err(io::Error::from)
                    .context("preserve room directory ACL")?,
                Err(Errno::NODATA | Errno::NOTSUP) => match fs::fremovexattr(destination, name) {
                    Ok(()) | Err(Errno::NODATA | Errno::NOTSUP) => {}
                    Err(error) => {
                        return Err(io::Error::from(error))
                            .context("remove inherited directory ACL");
                    }
                },
                Err(error) => {
                    return Err(io::Error::from(error)).context("read room directory ACL");
                }
            }
        }
        Ok(())
    }

    pub(super) fn open(path: &Path) -> Result<Self> {
        Self::open_with_creation(path, false)
    }

    pub(super) fn open_with_creation(path: &Path, create: bool) -> Result<Self> {
        let absolute = if path.is_absolute() {
            path.to_owned()
        } else {
            std::env::current_dir()?.join(path)
        };
        let root = File::open("/").context("open filesystem root")?;
        let mut current = Self(root);
        for component in absolute.components() {
            match component {
                Component::RootDir | Component::CurDir => {}
                Component::Normal(name) => {
                    current = current
                        .open_child(name, create.then_some(DIRECTORY_MODE))?
                        .0
                }
                _ => bail!("room directory cannot contain parent traversal"),
            }
        }
        Ok(current)
    }

    pub(super) fn duplicate(&self) -> Result<Self> {
        Ok(Self(self.0.try_clone()?))
    }

    pub(super) fn entries(&self) -> Result<Vec<(String, std::fs::FileType)>> {
        // procfs resolves our owned descriptor, not an untrusted filesystem path.
        let mut entries = Vec::new();
        for entry in self.fd_path().read_dir()? {
            let entry = entry?;
            let name = entry
                .file_name()
                .into_string()
                .map_err(|_| anyhow::anyhow!("directory name must be UTF-8"))?;
            let kind = entry.file_type()?;
            entries.push((name, kind));
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(entries)
    }

    pub(super) fn child(&self, name: impl AsRef<OsStr>, create: Option<Mode>) -> Result<Self> {
        let (child, created) = self.open_child(name.as_ref(), create)?;
        if created {
            set_owner(&child.0, &self.0.metadata()?)?;
        }
        Ok(child)
    }

    fn open_child(&self, name: &OsStr, create: Option<Mode>) -> Result<(Self, bool)> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let open = || fs::openat(self, name, flags, Mode::empty());
        let mut created = false;
        let descriptor = match (open(), create) {
            (Err(Errno::NOENT), Some(mode)) => {
                match fs::mkdirat(self, name, mode) {
                    Ok(()) => created = true,
                    Err(Errno::EXIST) => {}
                    Err(error) => {
                        return Err(io::Error::from(error))
                            .context("create configuration directory");
                    }
                }
                self.sync()?;
                open()
            }
            (result, _) => result,
        }
        .map_err(io::Error::from)
        .context("cannot open configuration directory without following symlinks")?;
        Ok((Self(descriptor.into()), created))
    }

    pub(super) fn parent<'a>(&self, relative: &'a Path, create: bool) -> Result<(Self, &'a str)> {
        let mut parts = relative_components(relative)?;
        let name = parts.pop().expect("validated non-empty path");
        let mut directory = self.duplicate()?;
        for part in parts {
            directory = directory.child(part, create.then_some(DIRECTORY_MODE))?;
        }
        Ok((directory, name))
    }

    pub(super) fn check_target(&self, relative: &Path) -> Result<()> {
        if let Some((parent, name)) = optional(self.parent(relative, false))? {
            parent.require_regular_or_absent(name)?;
        }
        Ok(())
    }

    pub(super) fn kind(&self, name: &str) -> Result<Option<FileType>> {
        match fs::statat(self, name, AtFlags::SYMLINK_NOFOLLOW) {
            Ok(metadata) => Ok(Some(FileType::from_raw_mode(metadata.st_mode))),
            Err(Errno::NOENT) => Ok(None),
            Err(error) => Err(io::Error::from(error)).context("inspect configuration path"),
        }
    }

    fn require_regular_or_absent(&self, name: &str) -> Result<bool> {
        match self.kind(name)? {
            None => Ok(false),
            Some(FileType::RegularFile) => Ok(true),
            Some(_) => bail!("configuration target must be a regular file without symlinks"),
        }
    }

    pub(super) fn open_file(&self, name: &str, flags: OFlags, mode: Mode) -> Result<File> {
        self.require_regular_or_absent(name)?;
        let flags = flags | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let file = File::from(
            fs::openat(self, name, flags, mode)
                .map_err(io::Error::from)
                .context("cannot open configuration file without following symlinks")?,
        );
        ensure!(
            file.metadata()?.is_file(),
            "configuration must be a regular file"
        );
        Ok(file)
    }

    pub(super) fn open_lock(&self) -> Result<File> {
        let name = super::ROOM_LOCK_FILE;
        match self.open_file(
            name,
            OFlags::RDWR | OFlags::CREATE | OFlags::EXCL,
            Mode::from(0o600),
        ) {
            Ok(file) => {
                set_owner(&file, &self.0.metadata()?)?;
                Ok(file)
            }
            Err(error)
                if error
                    .downcast_ref::<io::Error>()
                    .is_some_and(|e| e.kind() == io::ErrorKind::AlreadyExists) =>
            {
                self.open_file(name, OFlags::RDWR, Mode::empty())
            }
            Err(error) => Err(error),
        }
    }

    pub(super) fn replace(&self, name: &str, contents: &[u8], mode: u32) -> Result<()> {
        self.require_regular_or_absent(name)?;
        self.remove_regular_if_present(WRITE_TEMPORARY)?;
        let mut temporary = self.open_file(
            WRITE_TEMPORARY,
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL,
            Mode::from(0o600),
        )?;
        temporary
            .write_all(contents)
            .context("write configuration replacement")?;
        set_owner(&temporary, &self.0.metadata()?)?;
        temporary.set_permissions(std::fs::Permissions::from_mode(mode))?;
        temporary
            .sync_all()
            .context("sync configuration replacement")?;
        self.require_regular_or_absent(name)?;
        fs::renameat(self, WRITE_TEMPORARY, self, name)
            .map_err(io::Error::from)
            .context("publish configuration replacement")?;
        self.sync()
    }

    pub(super) fn remove_regular_if_present(&self, name: &str) -> Result<()> {
        if self.require_regular_or_absent(name)? {
            fs::unlinkat(self, name, AtFlags::empty())
                .map_err(io::Error::from)
                .context("remove configuration file")?;
        }
        Ok(())
    }

    pub(super) fn sync(&self) -> Result<()> {
        self.0.sync_all().context("sync configuration directory")
    }
}

pub(crate) fn set_owner(file: &File, owner: &std::fs::Metadata) -> Result<()> {
    let current = file.metadata()?;
    if (current.uid(), current.gid()) != (owner.uid(), owner.gid()) {
        fchown(file, Some(owner.uid()), Some(owner.gid())).context("preserve room ownership")?;
    }
    Ok(())
}

#[test]
fn publish_rejects_a_destination_created_after_staging() -> Result<()> {
    let root = tempfile::tempdir()?;
    let output = root.path().join("room");
    let staged = StagedDirectory::new(&output)?;
    staged.write(Path::new("save"), &b"new"[..])?;
    std::fs::create_dir(&output)?;
    let error = crate::Error::from(staged.publish().unwrap_err());
    assert_eq!(error.code, crate::ErrorCode::Conflict);
    assert_eq!(error.details()["errno"], Errno::EXIST.raw_os_error());
    drop(staged);
    assert_eq!(std::fs::read_dir(root.path())?.count(), 1);
    assert!(std::fs::read_dir(output)?.next().is_none());
    Ok(())
}

#[test]
fn directory_stays_published_when_parent_sync_fails() -> Result<()> {
    let root = tempfile::tempdir()?;
    let output = root.path().join("room");
    let mut staged = StagedDirectory::new(&output)?;
    staged.write(Path::new("save"), &b"contents"[..])?;
    // O_PATH permits renameat2 but rejects fsync.
    let parent = File::from(fs::open(
        root.path(),
        OFlags::PATH | OFlags::CLOEXEC,
        Mode::empty(),
    )?);
    let _original = std::mem::replace(&mut staged.parent.0, parent);
    let error = staged.publish().unwrap_err();
    drop(staged);
    assert!(
        error
            .to_string()
            .contains("published but durability is unconfirmed")
    );
    assert_eq!(std::fs::read(output.join("save"))?, b"contents");
    Ok(())
}
