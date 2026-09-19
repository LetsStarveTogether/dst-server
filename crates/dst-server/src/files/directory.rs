//! Directory-descriptor-relative file operations that refuse symlinks.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::{CString, OsStr};
use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use super::{AGENT_SOCKET, RoomReader, WRITE_TEMPORARY, relative_components};

/// Operations are relative to open directory descriptors. O_NOFOLLOW applies to
/// every traversed component, including existing targets and temporary files.
pub(super) struct Directory(pub(super) File);

pub(crate) struct StagedDirectory {
    // TempDir removes through /proc/self/fd, so it must drop before the parent descriptor.
    temporary: tempfile::TempDir,
    parent: Directory,
    name: CString,
    pub(crate) reader: RoomReader,
}

impl StagedDirectory {
    pub(crate) fn new(destination: &Path) -> Result<Self> {
        let name = destination
            .file_name()
            .context("destination must name a new directory")?;
        let parent = Directory::open_with_creation(
            destination
                .parent()
                .filter(|path| !path.as_os_str().is_empty())
                .unwrap_or(Path::new(".")),
            true,
        )?;
        let temporary = parent.import_directory()?;
        let directory = temporary.path().to_owned();
        let root = parent.child_os(directory.file_name().unwrap(), false, 0o700)?;
        Ok(Self {
            temporary,
            parent,
            name: CString::new(name.as_bytes())?,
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
        let source = CString::new(self.temporary.path().file_name().unwrap().as_bytes())?;
        let fd = self.parent.0.as_raw_fd();
        // SAFETY: both names are NUL terminated and parent owns the directory descriptor.
        if unsafe {
            libc::renameat2(
                fd,
                source.as_ptr(),
                fd,
                self.name.as_ptr(),
                libc::RENAME_NOREPLACE,
            )
        } != 0
        {
            return Err(std::io::Error::last_os_error())
                .context("publish imported directory (must not already exist)");
        }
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
                self.child_os(&entry.file_name(), false, 0)?
                    .allow_removal()?;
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
        let mut parts = relative_components(path)?;
        let name = parts.pop().expect("validated path");
        let mut directory = self.duplicate()?;
        for part in parts {
            directory = directory.child(part, true, 0o755)?;
            set_owner(&directory.0, owner)?;
        }
        let mut file =
            directory.open_file(name, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL, 0o600)?;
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
                match std::os::unix::net::UnixStream::connect(format!(
                    "/proc/self/fd/{}/{name}",
                    self.0.as_raw_fd()
                )) {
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
                self.child(&name, false, 0)?.preserve_import(
                    &destination.child(&name, true, 0o700)?,
                    &path,
                    replaced,
                )?;
            } else {
                let name = CString::new(name)?;
                // SAFETY: both directories are owned, and the name is NUL terminated.
                if unsafe {
                    libc::linkat(
                        self.0.as_raw_fd(),
                        name.as_ptr(),
                        destination.0.as_raw_fd(),
                        name.as_ptr(),
                        0,
                    )
                } != 0
                {
                    return Err(std::io::Error::last_os_error())
                        .context("preserve existing room file");
                }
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
            // SAFETY: owned descriptors and a writable buffer remain live during the call.
            let size = unsafe {
                libc::fgetxattr(
                    self.0.as_raw_fd(),
                    name.as_ptr(),
                    value.as_mut_ptr().cast(),
                    value.len(),
                )
            };
            if size < 0 {
                let error = std::io::Error::last_os_error();
                if !matches!(error.raw_os_error(), Some(libc::ENODATA | libc::ENOTSUP)) {
                    return Err(error).context("read room directory ACL");
                }
                // SAFETY: the descriptor and attribute name remain live during the call.
                if unsafe { libc::fremovexattr(destination.0.as_raw_fd(), name.as_ptr()) } != 0 {
                    let error = std::io::Error::last_os_error();
                    if !matches!(error.raw_os_error(), Some(libc::ENODATA | libc::ENOTSUP)) {
                        return Err(error).context("remove inherited directory ACL");
                    }
                }
            } else {
                // SAFETY: fgetxattr initialized size bytes, and both arguments remain live.
                if unsafe {
                    libc::fsetxattr(
                        destination.0.as_raw_fd(),
                        name.as_ptr(),
                        value.as_ptr().cast(),
                        size as usize,
                        0,
                    )
                } != 0
                {
                    return Err(std::io::Error::last_os_error())
                        .context("preserve room directory ACL");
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
                Component::Normal(name) => current = current.child_os(name, create, 0o755)?,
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

    pub(super) fn existing_parent(&self, relative: &Path) -> Result<Option<(Self, String)>> {
        let mut parts = relative_components(relative)?;
        let name = parts.pop().expect("validated path").to_owned();
        let mut directory = self.duplicate()?;
        for part in parts {
            if directory.kind(part)?.is_none() {
                return Ok(None);
            }
            directory = directory.child(part, false, 0o755)?;
        }
        Ok(Some((directory, name)))
    }

    pub(super) fn child(&self, name: &str, create: bool, mode: libc::mode_t) -> Result<Self> {
        self.child_os(OsStr::new(name), create, mode)
    }

    pub(super) fn child_os(&self, name: &OsStr, create: bool, mode: libc::mode_t) -> Result<Self> {
        let name = CString::new(name.as_bytes()).context("directory name contains NUL")?;
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: name is NUL-terminated and self owns a directory descriptor.
        let mut descriptor = unsafe { libc::openat(self.0.as_raw_fd(), name.as_ptr(), flags) };
        if descriptor < 0
            && std::io::Error::last_os_error().kind() == std::io::ErrorKind::NotFound
            && create
        {
            // SAFETY: same descriptor and name validity as openat above.
            if unsafe { libc::mkdirat(self.0.as_raw_fd(), name.as_ptr(), mode) } != 0 {
                let error = std::io::Error::last_os_error();
                if error.kind() != std::io::ErrorKind::AlreadyExists {
                    return Err(error).context("create configuration directory");
                }
            }
            self.sync()?;
            // SAFETY: same descriptor and name validity as openat above.
            descriptor = unsafe { libc::openat(self.0.as_raw_fd(), name.as_ptr(), flags) };
        }
        if descriptor < 0 {
            return Err(std::io::Error::last_os_error())
                .context("cannot open configuration directory without following symlinks");
        }
        // SAFETY: successful openat returns a newly owned descriptor.
        Ok(Self(unsafe { File::from_raw_fd(descriptor) }))
    }

    pub(super) fn parent(&self, relative: &Path, create: bool) -> Result<(Self, String)> {
        let mut parts = relative_components(relative)?;
        let name = parts.pop().expect("validated non-empty path").to_owned();
        let mut directory = self.duplicate()?;
        for part in parts {
            directory = directory.child(part, create, 0o755)?;
        }
        Ok((directory, name))
    }

    pub(super) fn check_target(&self, relative: &Path) -> Result<()> {
        let mut parts = relative_components(relative)?;
        let name = parts.pop().expect("validated non-empty path");
        let mut directory = self.duplicate()?;
        for part in parts {
            match directory.kind(part)? {
                None => return Ok(()),
                Some(kind) => ensure!(
                    kind == libc::S_IFDIR,
                    "configuration parent must be a directory without symlinks"
                ),
            }
            directory = directory.child(part, false, 0o755)?;
        }
        directory.require_regular_or_absent(name)
    }

    pub(super) fn kind(&self, name: &str) -> Result<Option<libc::mode_t>> {
        let name = CString::new(name).context("file name contains NUL")?;
        let mut metadata = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: stat writes to the provided properly sized output buffer.
        let result = unsafe {
            libc::fstatat(
                self.0.as_raw_fd(),
                name.as_ptr(),
                metadata.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if result < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == std::io::ErrorKind::NotFound {
                return Ok(None);
            }
            return Err(error).context("inspect configuration path");
        }
        // SAFETY: fstatat initialized the output on success.
        Ok(Some(
            unsafe { metadata.assume_init() }.st_mode & libc::S_IFMT,
        ))
    }

    fn require_regular_or_absent(&self, name: &str) -> Result<()> {
        if let Some(kind) = self.kind(name)? {
            ensure!(
                kind == libc::S_IFREG,
                "configuration target must be a regular file without symlinks"
            );
        }
        Ok(())
    }

    pub(super) fn open_file(
        &self,
        name: &str,
        flags: libc::c_int,
        mode: libc::mode_t,
    ) -> Result<File> {
        self.require_regular_or_absent(name)?;
        let name = CString::new(name).context("file name contains NUL")?;
        // SAFETY: the descriptor, name and flags are valid; mode is provided for O_CREAT.
        let descriptor = unsafe {
            libc::openat(
                self.0.as_raw_fd(),
                name.as_ptr(),
                flags | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
                mode,
            )
        };
        if descriptor < 0 {
            return Err(std::io::Error::last_os_error())
                .context("cannot open configuration file without following symlinks");
        }
        // SAFETY: successful openat returns a newly owned descriptor.
        let file = unsafe { File::from_raw_fd(descriptor) };
        ensure!(
            file.metadata()?.is_file(),
            "configuration must be a regular file"
        );
        Ok(file)
    }

    pub(super) fn replace(&self, name: &str, contents: &[u8], mode: u32) -> Result<()> {
        self.require_regular_or_absent(name)?;
        self.remove_regular_if_present(WRITE_TEMPORARY)?;
        let mut temporary = self.open_file(
            WRITE_TEMPORARY,
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
            0o600,
        )?;
        temporary
            .write_all(contents)
            .context("write configuration replacement")?;
        temporary.set_permissions(std::fs::Permissions::from_mode(mode))?;
        temporary
            .sync_all()
            .context("sync configuration replacement")?;
        self.require_regular_or_absent(name)?;
        self.rename(WRITE_TEMPORARY, name)?;
        self.sync()
    }

    fn rename(&self, from: &str, to: &str) -> Result<()> {
        let from = CString::new(from)?;
        let to = CString::new(to)?;
        // SAFETY: both names and directory descriptors remain live for the call.
        if unsafe {
            libc::renameat(
                self.0.as_raw_fd(),
                from.as_ptr(),
                self.0.as_raw_fd(),
                to.as_ptr(),
            )
        } != 0
        {
            return Err(std::io::Error::last_os_error())
                .context("publish configuration replacement");
        }
        Ok(())
    }

    pub(super) fn remove_regular_if_present(&self, name: &str) -> Result<()> {
        if self.kind(name)?.is_none() {
            return Ok(());
        }
        self.require_regular_or_absent(name)?;
        let name = CString::new(name)?;
        // SAFETY: name and the owned directory descriptor are valid.
        if unsafe { libc::unlinkat(self.0.as_raw_fd(), name.as_ptr(), 0) } != 0 {
            return Err(std::io::Error::last_os_error()).context("remove configuration file");
        }
        Ok(())
    }

    pub(super) fn sync(&self) -> Result<()> {
        self.0.sync_all().context("sync configuration directory")
    }
}

pub(super) fn set_owner(file: &File, owner: &std::fs::Metadata) -> Result<()> {
    let current = file.metadata()?;
    if (current.uid(), current.gid()) != (owner.uid(), owner.gid()) {
        // SAFETY: file owns the descriptor, and uid/gid come from existing metadata.
        if unsafe { libc::fchown(file.as_raw_fd(), owner.uid(), owner.gid()) } != 0 {
            return Err(std::io::Error::last_os_error()).context("preserve room ownership");
        }
    }
    Ok(())
}

#[test]
fn directory_stays_published_when_parent_sync_fails() -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;

    let root = tempfile::tempdir()?;
    let output = root.path().join("room");
    let mut staged = StagedDirectory::new(&output)?;
    staged.write(Path::new("save"), &b"contents"[..])?;
    // O_PATH permits renameat2 but rejects fsync.
    let parent = File::options()
        .read(true)
        .custom_flags(libc::O_PATH)
        .open(root.path())?;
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
