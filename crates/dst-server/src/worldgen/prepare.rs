use super::{NativeJob, NativeStage};
use crate::{
    archive::{sdk_entry, world_presets},
    configuration,
    files::{IniDocument, RoomReader, StagedDirectory, read_bounded_file, render_ini},
    mods::EXECUTABLE,
    scripts::{BundleSource, MAX_ARCHIVE_BYTES, ScriptBundle},
    settings::WorldgenOverride,
};
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, ErrorKind, Read},
    net::UdpSocket,
    os::unix::fs::{OpenOptionsExt, symlink},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};
use tempfile::TempDir;

const SCRIPTS: &str = "data/databundles/scripts.zip";

pub(super) struct Prepared {
    pub selected: Option<Arc<StagedDirectory>>,
    pub cluster: configuration::Cluster,
    pub executables: BTreeMap<String, PathBuf>,
    pub ports: Ports,
    restore_pause: bool,
}

pub(crate) struct FrozenSource {
    temporary: TempDir,
    install: PathBuf,
    pub(super) template: PathBuf,
    pub(super) updater: PathBuf,
    scripts: BundleSource,
    natural: Mutex<Option<ScriptBundle>>,
    pub(super) build: String,
    pub(super) required_mods: Option<super::mods::RequiredMods>,
}

fn open_regular(path: &Path, flags: i32) -> Result<(fs::File, fs::Metadata)> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | flags)
        .open(path)
        .with_context(|| format!("open {}", path.display()))?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file(),
        "{} must be a regular file",
        path.display()
    );
    Ok((file, metadata))
}

fn copy_regular(source: &Path, target: &Path, flags: i32, limit: u64) -> Result<()> {
    let (file, metadata) = open_regular(source, flags)?;
    ensure!(
        metadata.len() <= limit,
        "{} exceeds the size limit",
        source.display()
    );
    copy_contents(&file, metadata, source, target)
}

fn copy_contents(
    file: &fs::File,
    metadata: fs::Metadata,
    source: &Path,
    target: &Path,
) -> Result<()> {
    let size = metadata.len();
    let mut output = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(target)?;
    ensure!(
        output.metadata()?.is_file(),
        "{} must be a regular file",
        target.display()
    );
    ensure!(
        io::copy(&mut file.take(size), &mut output)? == size,
        "{} was truncated during copy",
        source.display()
    );
    output.set_permissions(metadata.permissions())?;
    Ok(())
}

fn copy_tree(source: &Path, target: &Path, include: &impl Fn(&Path) -> Result<bool>) -> Result<()> {
    let kind = fs::symlink_metadata(source)?.file_type();
    if kind.is_file() {
        copy_regular(source, target, libc::O_NOFOLLOW, u64::MAX)?;
    } else if kind.is_dir() {
        fs::create_dir_all(target)?;
        for entry in source.read_dir()? {
            let entry = entry?;
            let path = entry.path();
            if include(&path)? {
                copy_tree(&path, &target.join(entry.file_name()), include)?;
            }
        }
    } else {
        bail!(
            "expected a regular file or directory at {}",
            source.display()
        );
    }
    Ok(())
}

pub(super) fn copy_optional(source: &Path, target: &Path) -> Result<()> {
    match fs::symlink_metadata(source) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
        Ok(_) => copy_tree(source, target, &|_| Ok(true))
            .with_context(|| format!("copy {}", source.display())),
    }
}

fn set(ini: &mut IniDocument, section: &str, key: &str, value: impl ToString) {
    ini.entry(section.into())
        .or_default()
        .insert(key.into(), value.to_string());
}

fn write_ini(path: &Path, ini: IniDocument) -> Result<()> {
    let ini = ini
        .into_iter()
        .map(|(key, values)| (key.to_ascii_uppercase(), values))
        .collect();
    Ok(fs::write(path, render_ini(&ini)?)?)
}

fn empty_pause(ini: &IniDocument) -> Option<&str> {
    ini.get("gameplay")?
        .get("pause_when_empty")
        .map(String::as_str)
}

fn set_empty_pause(room: &Path, value: Option<&str>) -> Result<bool> {
    let mut ini = RoomReader::open(room)?.read_ini("cluster.ini")?;
    match (empty_pause(&ini), value) {
        (None, None) => return Ok(false),
        (Some(a), Some(b)) if a.eq_ignore_ascii_case(b) => return Ok(false),
        (_, Some(value)) => set(&mut ini, "gameplay", "pause_when_empty", value),
        (Some(_), None) => {
            let fields = ini.get_mut("gameplay").unwrap();
            fields.remove("pause_when_empty");
            if fields.is_empty() {
                ini.remove("gameplay");
            }
        }
    }
    write_ini(&room.join("cluster.ini"), ini)?;
    Ok(true)
}

// The native server starts binding after the SDK releases its reservation sockets.
// Keep the LAN port numbers assigned until that job's children have exited.
static LAN_IN_USE: Mutex<BTreeSet<u16>> = Mutex::new(BTreeSet::new());

#[derive(Default)]
pub(super) struct Ports {
    pub(super) sockets: Vec<UdpSocket>,
    lan: Vec<u16>,
}

impl Drop for Ports {
    fn drop(&mut self) {
        let mut occupied = LAN_IN_USE.lock().unwrap();
        for port in &self.lan {
            occupied.remove(port);
        }
    }
}

fn port(lease: &mut Ports) -> Result<u16> {
    let socket = UdpSocket::bind(("0.0.0.0", 0))?;
    let port = socket.local_addr()?.port();
    lease.sockets.push(socket);
    Ok(port)
}

fn lan_port(lease: &mut Ports) -> Result<u16> {
    // Other values make DST silently fall back to 10999, even for different shards.
    let mut ports = (10998_u16..=11018).collect::<Vec<_>>();
    fastrand::shuffle(&mut ports);
    reserve_lan(lease, ports)
}

fn reserve_lan(lease: &mut Ports, ports: impl IntoIterator<Item = u16>) -> Result<u16> {
    let mut occupied = LAN_IN_USE.lock().unwrap();
    for port in ports {
        if occupied.contains(&port) {
            continue;
        }
        match UdpSocket::bind(("0.0.0.0", port)) {
            Ok(socket) => {
                lease.sockets.push(socket);
                occupied.insert(port);
                lease.lan.push(port);
                return Ok(port);
            }
            Err(error) if error.kind() == ErrorKind::AddrInUse => {}
            Err(error) => return Err(error.into()),
        }
    }
    bail!("all DST LAN ports 10998–11018 are in use in the worker network namespace")
}

#[cfg(test)]
#[test]
fn released_socket_keeps_its_lan_port_until_the_job_finishes() -> Result<()> {
    let mut first = Ports::default();
    // Parallel room starts compete for the game's 21 fixed ports.
    let chosen = UdpSocket::bind(("0.0.0.0", 0))?.local_addr()?.port();
    reserve_lan(&mut first, [chosen])?;
    first.sockets.clear();
    let mut next = Ports::default();
    assert!(reserve_lan(&mut next, [chosen]).is_err());
    drop(first);
    assert_eq!(reserve_lan(&mut next, [chosen])?, chosen);
    Ok(())
}

/// Gameplay INIs with source credentials removed. Each export gets fresh secrets and endpoints.
#[derive(Clone, Debug)]
pub(super) struct IsolatedInis(configuration::RoomInis);

impl IsolatedInis {
    pub(super) fn new(mut config: configuration::RoomInis) -> Self {
        for ini in std::iter::once(&mut config.cluster).chain(config.shards.values_mut()) {
            crate::archive::sanitize_ini(ini);
            if let Some(fields) = ini.get_mut("shard") {
                for key in ["bind_ip", "master_ip", "master_port"] {
                    fields.remove(key);
                }
            }
        }
        Self(config)
    }

    pub(super) fn encode_user_path(&self, shard: &str) -> bool {
        self.0.shards[shard]
            .get("account")
            .and_then(|fields| fields.get("encode_user_path"))
            .is_none_or(|value| value.eq_ignore_ascii_case("true"))
    }

    pub(super) fn write<'a>(
        &self,
        room: &Path,
        shards: impl ExactSizeIterator<Item = &'a str>,
        mut sockets: Option<&mut Ports>,
    ) -> Result<()> {
        ensure!(
            shards.len() <= 21,
            "an offline job supports up to 21 DST LAN ports per network namespace"
        );
        let mut cluster = self.0.cluster.clone();
        set(&mut cluster, "shard", "cluster_key", ulid::Ulid::generate());
        set(&mut cluster, "shard", "bind_ip", "127.0.0.1");
        set(&mut cluster, "shard", "master_ip", "127.0.0.1");
        let master_port = sockets
            .as_deref_mut()
            .map(port)
            .transpose()?
            .unwrap_or(10888);
        set(&mut cluster, "shard", "master_port", master_port);
        set(&mut cluster, "network", "offline_cluster", true);
        set(&mut cluster, "network", "lan_only_cluster", true);
        set(
            &mut cluster,
            "network",
            "internet_broadcasting_enabled",
            false,
        );
        set(
            &mut cluster,
            "network",
            "cluster_password",
            ulid::Ulid::generate(),
        );
        write_ini(&room.join("cluster.ini"), cluster)?;
        fs::write(room.join("cluster_token.txt"), [])?;
        for (index, shard) in shards.enumerate() {
            let name = Path::new(shard);
            fs::create_dir_all(room.join(name))?;
            let file = name.join("server.ini");
            let mut ini = self
                .0
                .shards
                .get(shard)
                .with_context(|| format!("missing configuration for shard {shard:?}"))?
                .clone();
            let (game, steam) = if let Some(sockets) = sockets.as_deref_mut() {
                (lan_port(sockets)?, port(sockets)?)
            } else {
                (10998 + index as u16, 27016 + index as u16)
            };
            set(&mut ini, "network", "server_port", game);
            set(&mut ini, "steam", "master_server_port", steam);
            write_ini(&room.join(file), ini)?;
        }
        Ok(())
    }
}

pub(super) fn install_view(
    source: &Path,
    target: &Path,
    mods: &Path,
    bundle: &Path,
) -> Result<PathBuf> {
    fn siblings(source: &Path, target: &Path, except: &[&str]) -> Result<()> {
        fs::create_dir_all(target)?;
        for entry in source.read_dir()? {
            let entry = entry?;
            if except.iter().all(|&name| entry.file_name() != name) {
                symlink(entry.path(), target.join(entry.file_name()))?;
            }
        }
        Ok(())
    }
    siblings(source, target, &["mods", "bin64", "data", "steamapps"])?;
    fs::create_dir(target.join("steamapps"))?;
    symlink(mods, target.join("mods"))?;
    let binary = Path::new(EXECUTABLE);
    siblings(
        &source.join("bin64"),
        &target.join("bin64"),
        &[binary.file_name().unwrap().to_str().unwrap()],
    )?;
    // The driver canonicalizes the executable before choosing its working directory.
    // A regular private file keeps the game in the matching shard installation.
    copy_regular(&source.join(binary), &target.join(binary), 0, u64::MAX)?;
    siblings(
        &source.join("data"),
        &target.join("data"),
        &["databundles", "unsafedata"],
    )?;
    fs::create_dir(target.join("data/unsafedata"))?;
    siblings(
        &source.join("data/databundles"),
        &target.join("data/databundles"),
        &["scripts.zip"],
    )?;
    symlink(bundle, target.join(SCRIPTS))?;
    Ok(target.join(binary))
}

fn copy_inputs(
    source: &RoomReader,
    room: &Path,
    ports: Option<&mut Ports>,
) -> Result<configuration::Cluster> {
    let inis = configuration::RoomInis::read(source)?;
    let original = inis.topology(
        source.directory(),
        configuration::ClusterKey::GenerateOnSave,
    )?;
    let mods = room.join("mods");
    fs::create_dir_all(&mods)?;
    copy_optional(&source.fd_path().join("mods"), &mods)?;
    IsolatedInis::new(inis).write(room, original.shards.iter().map(|s| s.name.as_str()), ports)?;
    for shard in &original.shards {
        let base = Path::new(&shard.name);
        for name in [
            "leveldataoverride.lua",
            "worldgenoverride.lua",
            "modoverrides.lua",
        ] {
            let path = base.join(name);
            if source.has_file(&path)? {
                let file = source.open_regular(&path)?;
                copy_contents(&file, file.metadata()?, &path, &room.join(&path))?;
            }
        }
    }
    configuration::discover(room)
}

#[cfg(test)]
#[test]
fn native_inputs_use_the_open_room_after_directory_replacement() -> Result<()> {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};

    let tmp = tempfile::tempdir()?;
    let (job, _) = super::tests::sleeping_game(&tmp)?;
    let lua = Path::new("Master/worldgenoverride.lua");
    let asset = Path::new("mods/local").join(OsStr::from_bytes(b"asset-\xff"));
    let write = |contents: &str| -> Result<()> {
        fs::create_dir_all(job.source.join("Master"))?;
        fs::create_dir_all(job.source.join("mods/local"))?;
        fs::write(job.source.join(lua), contents)?;
        fs::write(job.source.join(&asset), contents)?;
        Ok(())
    };
    write("A")?;
    let source = RoomReader::open(&job.source)?;
    fs::rename(&job.source, tmp.path().join("old"))?;
    write("B")?;
    let room = tmp.path().join("copy");
    copy_inputs(&source, &room, None)?;
    assert_eq!(
        [
            fs::read_to_string(room.join(lua))?,
            fs::read_to_string(room.join(asset))?
        ],
        ["A", "A"]
    );
    Ok(())
}

pub(super) fn copy_presets(
    source: &RoomReader,
    template: &RoomReader,
    shard: &str,
    modded: bool,
) -> Result<()> {
    let base = Path::new(shard);
    let dir = base.join("save/world_presets");
    let text = template.read_optional_text(base.join("worldgenoverride.lua"))?;
    let paths = match text.as_deref().map(WorldgenOverride::parse) {
        None if !modded => return Ok(()),
        Some(Ok(world)) if !modded => world_presets(shard, world.data())?,
        // Mods and executable overrides can choose a preset at runtime.
        _ if source.entry_type(&dir)?.is_some() => source
            .list_directory(&dir)?
            .into_iter()
            .filter(|(name, _)| {
                name.starts_with("CUSTOM_") && (name.ends_with(".wgp") || name.ends_with(".wsp"))
            })
            .map(|(name, _)| dir.join(name))
            .collect(),
        _ => return Ok(()),
    };
    if !paths.is_empty() {
        fs::create_dir_all(template.directory().join(dir))?;
    }
    for path in paths {
        let bytes = source
            .read_optional_bytes(&path)?
            .with_context(|| format!("missing world preset {}", path.display()))?;
        fs::write(template.directory().join(path), bytes)?;
    }
    Ok(())
}

pub(super) fn freeze(job: &NativeJob) -> Result<FrozenSource> {
    let install = job
        .install
        .canonicalize()
        .context("resolve dedicated server installation")?;
    let (version, _) = open_regular(&install.join("version.txt"), 0)?;
    let bytes = read_bounded_file(&version, 128, "game version.txt exceeds 128 bytes")?;
    let build = std::str::from_utf8(&bytes)?.trim().to_owned();
    ensure!(!build.is_empty(), "empty game version.txt");
    let temporary = tempfile::Builder::new()
        .prefix("dst-worldgen-source-")
        .tempdir()?;
    let root = temporary.path();
    let template = root.join("template");
    let source = RoomReader::open(&job.source)?;
    let cluster = copy_inputs(&source, &template, None)?;
    let required_mods = super::mods::stage(&install, &source, &cluster)?;
    let native = root.join("native.zip");
    copy_regular(&install.join(SCRIPTS), &native, 0, MAX_ARCHIVE_BYTES)?;
    let scripts = BundleSource::open(&native)?;
    let updater = install_view(
        &install,
        &root.join("updater"),
        &template.join("mods"),
        &native,
    )?;
    source.check_current_directory()?;
    Ok(FrozenSource {
        temporary,
        install,
        template,
        updater,
        scripts,
        natural: Mutex::new(None),
        build,
        required_mods,
    })
}

#[cfg(test)]
#[test]
fn native_install_links_must_resolve_to_regular_files() -> Result<()> {
    use std::{os::unix::fs::PermissionsExt, time::Duration};

    for name in [SCRIPTS, EXECUTABLE] {
        let tmp = tempfile::tempdir()?;
        let (job, _) = super::tests::sleeping_game(&tmp)?;
        let original = job.install.join(name);
        let target = tmp.path().join("target");
        fs::rename(&original, &target)?;
        symlink(&target, &original)?;
        let frozen = freeze(&job)?;
        let executable = frozen.updater.symlink_metadata()?;
        assert!(executable.is_file());
        assert_ne!(executable.permissions().mode() & 0o100, 0);
        fs::remove_file(&target)?;
        let fifo = std::ffi::CString::new(target.as_os_str().as_encoded_bytes())?;
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = send.send(freeze(&job).err());
        });
        let error = receive
            .recv_timeout(Duration::from_secs(5))?
            .expect("accepted an installation FIFO");
        assert!(format!("{error:#}").contains("regular file"));
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn native_copy_rejects_room_links_and_oversized_script_archives() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let (job, _) = super::tests::sleeping_game(&tmp)?;
    let mods = job.source.join("mods/local");
    fs::create_dir_all(&mods)?;
    let link = mods.join("modmain.lua");
    symlink(job.install.join("version.txt"), &link)?;
    assert!(freeze(&job).is_err());
    fs::remove_file(link)?;
    let lua = job.source.join("Master/leveldataoverride.lua");
    fs::create_dir(&lua)?;
    assert!(freeze(&job).is_err());
    fs::remove_dir(lua)?;
    fs::File::create(job.install.join(SCRIPTS))?.set_len(MAX_ARCHIVE_BYTES + 1)?;
    let error = freeze(&job).err().expect("accepted an oversized archive");
    assert!(
        error
            .to_string()
            .contains("scripts.zip exceeds the size limit")
    );
    Ok(())
}

pub(super) fn prepare(source: &FrozenSource, job: &NativeJob) -> Result<(TempDir, Prepared)> {
    let temporary = tempfile::Builder::new().prefix("dst-worldgen-").tempdir()?;
    let root = temporary.path();
    let room = root.join("room");
    let mut ports = Ports::default();
    let template = RoomReader::open(&source.template)?;
    let cluster = copy_inputs(&template, &room, Some(&mut ports))?;
    for shard in &cluster.shards {
        let path = Path::new(&shard.name).join("save/world_presets");
        copy_optional(&template.fd_path().join(&path), &room.join(&path))?;
    }
    let restore_pause =
        job.stage == NativeStage::AfterStartup && set_empty_pause(&room, Some("false"))?;
    let mods = room.join("mods");
    ensure!(
        job.seeds
            .keys()
            .all(|name| cluster.shards.iter().any(|s| &s.name == name)),
        "seed names a shard outside the source configuration"
    );
    let variants: BTreeSet<_> = cluster
        .shards
        .iter()
        .map(|s| job.seeds.get(&s.name).copied())
        .collect();
    let mut views = BTreeMap::new();
    for seed in variants {
        let name = seed.map_or_else(|| "natural".to_string(), |v| v.to_string());
        let bundle = if seed.is_some() {
            source
                .scripts
                .for_seed(&root.join(format!("{name}.zip")), seed)?
        } else {
            let mut cached = source.natural.lock().unwrap();
            if cached.is_none() {
                *cached = Some(
                    source
                        .scripts
                        .for_seed(&source.temporary.path().join("natural.zip"), None)?,
                );
            }
            cached.as_ref().unwrap().clone()
        };
        views.insert(
            seed,
            install_view(&source.install, &root.join(name), &mods, &bundle.path)?,
        );
    }
    let selected = match &job.snapshots {
        Some(destination) => Some(StagedDirectory::new(destination)?),
        None if job.stage == NativeStage::AtGeneration => {
            Some(StagedDirectory::new(&root.join("selected"))?)
        }
        None => None,
    };
    let executables = cluster
        .shards
        .iter()
        .map(|s| {
            (
                s.name.clone(),
                views[&job.seeds.get(&s.name).copied()].clone(),
            )
        })
        .collect();
    Ok((
        temporary,
        Prepared {
            selected: selected.map(Arc::new),
            cluster,
            executables,
            ports,
            restore_pause,
        },
    ))
}

pub(super) fn stage_room(
    prepared: &Prepared,
    frozen: &FrozenSource,
    destination: &Path,
    check: impl Fn() -> Result<()>,
) -> Result<StagedDirectory> {
    let source = &prepared.cluster.directory;
    if prepared.restore_pause {
        let original = RoomReader::open(&frozen.template)?.read_ini("cluster.ini")?;
        set_empty_pause(source, empty_pause(&original))?;
    }
    let output = StagedDirectory::new(destination)?;
    let staging = output.reader.directory();
    copy_tree(source, staging, &|path| {
        check()?;
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            return Ok(true);
        };
        let relative = path.strip_prefix(source).expect("entry of private room");
        if relative.starts_with("mods") {
            return Ok(true);
        }
        if sdk_entry(name) {
            return Ok(false);
        }
        Ok(!(relative.components().count() == 2
            && matches!(name, "server_log.txt" | "server_chat_log.txt")))
    })?;
    // An imported room gets independent secrets and endpoints even when a job was taken offline.
    let inis = configuration::RoomInis::read(&RoomReader::open(source)?)?;
    IsolatedInis::new(inis).write(
        staging,
        prepared.cluster.shards.iter().map(|s| s.name.as_str()),
        None,
    )?;
    Ok(output)
}
