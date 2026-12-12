//! Read native INI topology without evaluating world or Mod configuration.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::net::{IpAddr, Ipv4Addr};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;

use crate::files::{self, IniDocument, RoomReader};
use crate::settings::types::{ClusterSettings, ShardSettings};

/// Native INI readers strip surrounding Unicode whitespace and cannot store line breaks or NUL.
pub(crate) static INI_VALUE: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(r"\A(?:[^\s\x00](?:[^\x00\r\n]*[^\s\x00])?)?\z")
        .expect("valid INI value pattern")
});

/// A validated room topology. Credentials are deliberately not retained.
#[derive(Clone, Debug, Serialize)]
pub struct Cluster {
    pub directory: PathBuf,
    /// The master comes first; other shards are sorted by directory name.
    pub shards: Vec<Shard>,
    pub shard_enabled: bool,
    pub master_port: u16,
}

impl Cluster {
    pub fn master(&self) -> &Shard {
        &self.shards[0]
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct Shard {
    pub name: String,
    /// The name this shard announces to its peers, configured independently of its directory.
    pub advertised_name: Option<String>,
    pub master: bool,
    /// An omitted secondary ID is assigned by the native game.
    pub id: Option<u32>,
    pub server_port: u16,
    pub master_server_port: u16,
    pub master_ip: Option<String>,
    pub bind_ip: Ipv4Addr,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClusterKey {
    Required,
    GenerateOnSave,
}

/// Discover every immediate shard directory containing `server.ini`.
///
/// Discovery never loads tokens, saves, world overrides or Lua programs.
/// INI diagnostics identify a file and line without echoing configuration values.
pub fn discover(directory: impl AsRef<Path>) -> Result<Cluster> {
    read_topology(&open_cluster(directory.as_ref())?, ClusterKey::Required)
}

pub(crate) fn lock_for_launch(directory: &Path) -> crate::model::Result<files::RoomLock> {
    let path = std::path::absolute(directory).map_err(|error| launch_error(error.into()))?;
    files::RoomLock::try_acquire(&path)
        .with_context(|| format!("lock room {}", path.display()))
        .map_err(launch_error)
}

pub(crate) fn launch_topology(room: &RoomReader) -> crate::model::Result<Cluster> {
    let inspect = || -> Result<Cluster> {
        room.check_current_directory()?;
        ensure!(
            room.directory().parent().is_some(),
            "a filesystem root cannot be a room storage directory"
        );
        let cluster = read_topology(room, ClusterKey::Required)?;
        room.check_game_storage_access()?;
        crate::saves::check_worlds(room, &cluster)?;
        Ok(cluster)
    };
    inspect()
        .with_context(|| format!("inspect room {}", room.directory().display()))
        .map_err(launch_error)
}

pub(crate) fn launch_error(error: anyhow::Error) -> crate::model::Error {
    use std::io::ErrorKind;
    if let Some(cause) = error.downcast_ref::<crate::model::Error>() {
        return cause.clone();
    }
    let requires_repair = error.downcast_ref::<std::io::Error>().is_none_or(|cause| {
        matches!(
            cause.kind(),
            ErrorKind::InvalidInput
                | ErrorKind::PermissionDenied
                | ErrorKind::ReadOnlyFilesystem
                | ErrorKind::NotADirectory
                | ErrorKind::IsADirectory
                | ErrorKind::NotFound
        ) || matches!(
            cause.raw_os_error(),
            Some(libc::ELOOP | libc::ENOEXEC | libc::ENAMETOOLONG)
        )
    });
    if requires_repair {
        crate::model::Error::configuration("cluster", format!("{error:#}"))
    } else {
        crate::model::Error::new(crate::model::ErrorCode::Internal, format!("{error:#}"))
    }
}

fn open_cluster(directory: &Path) -> Result<RoomReader> {
    reject_symlink_components(directory)?;
    ensure!(
        directory.is_dir(),
        "{} must be a cluster directory",
        directory.display()
    );
    let directory = directory
        .canonicalize()
        .with_context(|| format!("resolve cluster directory {}", directory.display()))?;
    RoomReader::open(&directory)
}

pub(crate) fn read_topology(reader: &RoomReader, key: ClusterKey) -> Result<Cluster> {
    RoomInis::read(reader)?.topology(reader.directory(), key)
}

/// Read each native configuration file once for consumers that also need its gameplay settings.
#[derive(Clone, Debug)]
pub(crate) struct RoomInis {
    pub cluster: IniDocument,
    pub shards: BTreeMap<String, IniDocument>,
}

impl RoomInis {
    pub(crate) fn read(reader: &RoomReader) -> Result<Self> {
        Self::with_cluster(reader, reader.read_ini("cluster.ini")?)
    }

    pub(crate) fn with_cluster(reader: &RoomReader, cluster: IniDocument) -> Result<Self> {
        let mut shards = BTreeMap::new();
        for name in reader.shard_directories()? {
            let relative = Path::new(&name).join("server.ini");
            if let Some(text) = reader.read_optional_text(&relative)? {
                let path = reader.directory().join(relative);
                shards.insert(name, Ini::parse(&path, &text, Some(true))?.into_sections());
            }
        }
        Ok(Self { cluster, shards })
    }

    pub(crate) fn topology(&self, directory: &Path, key: ClusterKey) -> Result<Cluster> {
        let cluster_ini = self
            .cluster
            .get("shard")
            .map(|shard| ("shard".to_owned(), shard.clone()))
            .into_iter()
            .collect();
        let settings = ClusterSettings::from_ini(cluster_ini)
            .with_context(|| directory.join("cluster.ini").display().to_string())?;
        let mut shard_settings = BTreeMap::new();
        for (name, ini) in &self.shards {
            let mut ini = ini.clone();
            ini.remove("account");
            let shard = ShardSettings::from_ini(ini).with_context(|| {
                directory
                    .join(name)
                    .join("server.ini")
                    .display()
                    .to_string()
            })?;
            shard_settings.insert(name.clone(), shard);
        }
        ensure!(!shard_settings.is_empty(), "no DST shard directories found");
        let shard_enabled = settings.shard_enabled();
        check_native_roles(
            shard_enabled,
            shard_settings.values().map(|shard| shard.is_master),
        )?;
        let master_port = settings.check_topology(shard_settings.iter(), key)?;
        let mut shards = Vec::with_capacity(shard_settings.len());
        for (name, shard) in shard_settings {
            shards.push(Shard {
                name,
                advertised_name: shard.name(),
                master: shard.is_master(),
                id: shard.id().map(u32::try_from).transpose()?,
                server_port: shard.server_port().try_into()?,
                master_server_port: shard.master_server_port().try_into()?,
                master_ip: shard.master_ip().or_else(|| settings.master_ip()),
                bind_ip: shard
                    .bind_ip()
                    .unwrap_or_else(|| settings.bind_ip())
                    .parse()?,
            });
        }
        shards.sort_by_cached_key(|shard| (!shard.master, shard.name.to_lowercase()));
        Ok(Cluster {
            directory: directory.to_owned(),
            shards,
            shard_enabled,
            master_port,
        })
    }
}

pub(crate) fn check_native_roles(
    shard_enabled: bool,
    mut roles: impl ExactSizeIterator<Item = Option<bool>>,
) -> Result<()> {
    ensure!(
        roles.len() <= 1 || shard_enabled,
        "shard_enabled must be true for multiple shards"
    );
    ensure!(
        !shard_enabled || roles.all(|role| role.is_some()),
        "is_master is required for each enabled shard"
    );
    Ok(())
}

pub(crate) fn validate_shard_name(name: &str) -> Result<()> {
    ensure!(
        !name.trim().is_empty()
            && name.len() <= 255
            && !name.starts_with('.')
            && !name.contains(['\0', '/', '\\', '\r', '\n'])
            && ![
                "console",
                "mods",
                "cluster.ini",
                "cluster_token.txt",
                "adminlist.txt",
                "whitelist.txt",
                "blocklist.txt"
            ]
            .contains(&name.to_lowercase().as_str()),
        "unsafe shard directory name"
    );
    Ok(())
}

pub(crate) fn is_game_storage_directory(name: &str) -> bool {
    name.eq_ignore_ascii_case("trash") || name.eq_ignore_ascii_case("Agreements")
}

pub(crate) fn reserved_game_storage(name: &str) -> bool {
    is_game_storage_directory(name) || name.eq_ignore_ascii_case("banned_mods.txt")
}

pub(crate) fn validate_configured_shard_name(name: &str) -> Result<()> {
    ensure!(
        !reserved_game_storage(name),
        "{name}/server.ini defines a shard at a reserved game storage path. Choose a different shard directory"
    );
    validate_shard_name(name)
}

fn reject_symlink_components(path: &Path) -> Result<()> {
    let absolute = if path.is_absolute() {
        path.to_owned()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut checked = PathBuf::new();
    for component in absolute.components() {
        checked.push(component.as_os_str());
        let metadata = fs::symlink_metadata(&checked)
            .with_context(|| format!("inspect {}", checked.display()))?;
        ensure!(
            !metadata.file_type().is_symlink(),
            "configuration path cannot contain a symlink at {}",
            checked.display()
        );
    }
    Ok(())
}

pub(crate) fn validate_host(host: &str) -> Result<()> {
    if let Ok(ip) = host.parse::<IpAddr>() {
        ensure!(
            !ip.is_unspecified() && !ip.is_multicast() && ip != IpAddr::V4(Ipv4Addr::BROADCAST),
            "master_ip must identify a unicast destination"
        );
        return Ok(());
    }
    let name = host.strip_suffix('.').unwrap_or(host);
    ensure!(
        !name.is_empty()
            && name.len() <= 253
            && !name
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'.')
            && name.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            }),
        "master_ip must be an IP address or host name"
    );
    Ok(())
}

// Raw values may contain credentials; never derive Debug or Serialize.
pub(crate) struct Ini {
    values: files::IniDocument,
}

impl Ini {
    pub(crate) fn parse(path: &Path, source: &str, shard: Option<bool>) -> Result<Self> {
        ensure!(
            source.len() <= files::MAX_FILE_BYTES,
            "INI configuration exceeds size limit: {}",
            path.display()
        );
        let mut values = BTreeMap::<String, BTreeMap<String, String>>::new();
        let mut sections = BTreeSet::new();
        let mut section = String::new();
        for (index, line) in source.lines().enumerate() {
            let line = line.trim();
            let invalid = || {
                format!(
                    "invalid DST INI configuration: {} at line {}",
                    path.display(),
                    index + 1
                )
            };
            ensure!(!line.contains(['\0', '\r']), "{}", invalid());
            if line.is_empty() || line.starts_with([';', '#']) {
                continue;
            }
            if line.starts_with('[') {
                let Some(end) = line.find(']') else {
                    bail!("{}", invalid());
                };
                let rest = line[end + 1..].trim();
                ensure!(
                    rest.is_empty() || rest.starts_with([';', '#']),
                    "{}",
                    invalid()
                );
                section = line[1..end].trim().to_ascii_lowercase();
                ensure!(
                    !section.is_empty() && section != "default" && sections.insert(section.clone()),
                    "{}",
                    invalid()
                );
                if shard == Some(true) {
                    ensure!(
                        ShardSettings::SECTIONS
                            .iter()
                            .any(|(name, _)| name.eq_ignore_ascii_case(&section)),
                        "{} (unknown section)",
                        invalid()
                    );
                }
                continue;
            }
            let Some((key, value)) = line.split_once(['=', ':']) else {
                bail!("{}", invalid());
            };
            let key = key.trim().to_ascii_lowercase();
            ensure!(!section.is_empty() && !key.is_empty(), "{}", invalid());
            ensure!(
                values
                    .entry(section.clone())
                    .or_default()
                    .insert(key.clone(), value.trim().to_owned())
                    .is_none(),
                "{} (duplicate option)",
                invalid()
            );
            let schema = match shard {
                Some(true) => ShardSettings::SECTIONS,
                Some(false) if section == "shard" => ClusterSettings::SECTIONS,
                _ => continue,
            };
            let allowed = schema
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(&section));
            ensure!(
                allowed.is_some_and(|(_, fields)| fields.contains(&key.as_str())),
                "{} (unknown topology option)",
                invalid()
            );
        }
        Ok(Self { values })
    }

    pub(crate) fn into_sections(self) -> files::IniDocument {
        self.values
    }
}

#[cfg(test)]
mod tests;
