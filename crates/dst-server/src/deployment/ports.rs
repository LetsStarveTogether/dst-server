//! UDP publication mappings and exclusive host port allocation.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::net::{Ipv4Addr, UdpSocket};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use serde::Serialize;

use super::{
    ContainerUnit,
    quadlet::{dropins, read_regular, unquote, validate_real_directory, visit_fields},
};
use crate::files::ProcessFileLock;
use crate::settings::ClusterConfig;

crate::validation::object! {
    #[derive(Clone, Debug, Eq, PartialEq, Serialize)]
    pub struct PortMapping {
        pub host: u16,
        pub container: u16,
    }
}

impl PortMapping {
    pub fn parse(value: &str) -> Result<Self> {
        let ports = value
            .strip_suffix("/udp")
            .context("DST publication requires UDP")?;
        let (host, container) = ports.split_once(':').context("missing host port")?;
        let mapping = Self {
            host: host.parse()?,
            container: container.parse()?,
        };
        mapping.validate()?;
        Ok(mapping)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.host >= 1024 && self.container >= 1024,
            "ports must be between 1024 and 65535"
        );
        Ok(())
    }

    pub fn render(&self) -> String {
        format!("{}:{}/udp", self.host, self.container)
    }
}

pub(crate) fn configured_ports(configuration: &ClusterConfig) -> Result<BTreeMap<&str, [u16; 2]>> {
    configuration
        .data()
        .shards
        .iter()
        .map(|(name, shard)| {
            Ok((
                name.as_str(),
                [
                    shard.settings.server_port().try_into()?,
                    shard.settings.master_server_port().try_into()?,
                ],
            ))
        })
        .collect()
}

pub(super) fn native_ports(cluster: &crate::configuration::Cluster) -> BTreeMap<&str, [u16; 2]> {
    cluster
        .shards
        .iter()
        .map(|shard| {
            (
                shard.name.as_str(),
                [shard.server_port, shard.master_server_port],
            )
        })
        .collect()
}

pub(crate) fn same_shard_ports(
    previous: &crate::configuration::Cluster,
    next: &ClusterConfig,
) -> Result<bool> {
    Ok(native_ports(previous) == configured_ports(next)?)
}

/// Hold the Quadlet directory's allocation lock until the unit has been published.
pub struct PortAllocation {
    pub(super) _lock: ProcessFileLock,
    pub mappings: Vec<PortMapping>,
}

pub fn validate_port_pool(pool: &std::ops::RangeInclusive<u16>) -> Result<()> {
    ensure!(
        *pool.start() >= 1024 && !pool.is_empty(),
        "port pool must be a nonempty range from 1024 to 65535"
    );
    Ok(())
}

fn explicit_ports(
    requested: &[PortMapping],
    container_ports: &BTreeSet<u16>,
    reserved: &mut BTreeSet<u16>,
) -> Result<BTreeMap<u16, u16>> {
    let mut preferred = BTreeMap::new();
    for mapping in requested {
        mapping.validate()?;
        ensure!(
            container_ports.contains(&mapping.container),
            "explicit mapping must refer to a shard game or query port"
        );
        ensure!(
            preferred.insert(mapping.container, mapping.host).is_none(),
            "duplicate explicit container port"
        );
        ensure!(
            reserved.insert(mapping.host),
            "duplicate explicit host port {}",
            mapping.host
        );
    }
    Ok(preferred)
}

impl PortAllocation {
    /// Reserve explicit mappings across the batch, leaving room for every automatic port.
    pub(crate) fn batch_ports(
        definitions: &[crate::rooms::Room],
        pool: &std::ops::RangeInclusive<u16>,
    ) -> Result<BTreeSet<u16>> {
        validate_port_pool(pool)?;
        let mut reserved = BTreeSet::new();
        let mut automatic = 0;
        for room in definitions {
            room.validate_creation()?;
            let shards = configured_ports(&room.cluster)?;
            let ports = shards.values().flatten().copied().collect();
            let explicit = explicit_ports(&room.deployment.ports, &ports, &mut reserved)?;
            automatic += ports.len() - explicit.len();
        }
        ensure!(
            automatic + reserved.range(pool.clone()).count() <= pool.clone().count(),
            "UDP port pool is too small for the batch"
        );
        Ok(reserved)
    }

    pub fn reserve(
        quadlets: impl AsRef<Path>,
        room: u16,
        configuration: &ClusterConfig,
        requested: &[PortMapping],
        pool: std::ops::RangeInclusive<u16>,
    ) -> Result<Self> {
        Self::reserve_for_batch(
            quadlets,
            room,
            configuration,
            requested,
            pool,
            &BTreeSet::new(),
        )
    }

    pub(crate) fn reserve_for_batch(
        quadlets: impl AsRef<Path>,
        room: u16,
        configuration: &ClusterConfig,
        requested: &[PortMapping],
        pool: std::ops::RangeInclusive<u16>,
        batch_ports: &BTreeSet<u16>,
    ) -> Result<Self> {
        let quadlets = quadlets.as_ref();
        validate_real_directory(quadlets)?;
        validate_port_pool(&pool)?;
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
            .mode(0o600)
            .open(quadlets.join(".dst-host.lock"))?;
        ensure!(
            lock.metadata()?.is_file(),
            "host lock is not a regular file"
        );
        let lock = ProcessFileLock::try_lock(lock, "host deployment is busy or cannot be locked")?;
        let mut allocation = Self {
            _lock: lock,
            mappings: Vec::new(),
        };
        let mut occupied = BTreeSet::new();
        let mut old = BTreeMap::new();
        let current = format!("dst-{room:03}.container");
        for entry in fs::read_dir(quadlets)? {
            let path = entry?.path();
            let (extension, group) = match path.extension().and_then(|value| value.to_str()) {
                Some("container") => ("container", "Container"),
                Some("pod") => ("pod", "Pod"),
                _ => continue,
            };
            let name = path
                .file_stem()
                .and_then(|value| value.to_str())
                .context("invalid Quadlet name")?;
            if path
                .file_name()
                .is_some_and(|name| name == current.as_str())
            {
                let unit = ContainerUnit::load(&path)?;
                old.extend(
                    unit.options
                        .ports
                        .into_iter()
                        .map(|mapping| (mapping.container, mapping.host)),
                );
            } else {
                let mut ports = Vec::new();
                let overrides = dropins(quadlets, name, extension)?;
                for file in std::iter::once(path).chain(overrides) {
                    visit_fields(&read_regular(&file)?, |section, key, value| {
                        if section == group && key == "PublishPort" {
                            if value.is_empty() {
                                ports.clear();
                            } else {
                                ports.push(value.to_owned());
                            }
                        }
                    })?;
                }
                for value in ports {
                    let value = if value.starts_with('"') {
                        unquote(&value)?
                    } else {
                        value
                    };
                    occupied.extend(existing_udp_ports(&value)?);
                }
            }
        }
        let shards = configured_ports(configuration)?;
        let container_ports: BTreeSet<_> = shards.values().flatten().copied().collect();
        let mut reserved = BTreeSet::new();
        let mut preferred = explicit_ports(requested, &container_ports, &mut reserved)?;
        let owned: BTreeSet<_> = old.values().copied().collect();
        for (container, host) in old {
            if container_ports.contains(&container)
                && !preferred.contains_key(&container)
                && reserved.insert(host)
            {
                preferred.insert(container, host);
            }
        }
        let mut mappings = Vec::new();
        let mut available = pool;
        for &container in shards.values().flatten() {
            let host = if let Some(&host) = preferred.get(&container) {
                ensure!(
                    !occupied.contains(&host),
                    "UDP host port {host} is allocated to another endpoint"
                );
                ensure!(
                    owned.contains(&host) || udp_available(host),
                    "UDP host port {host} is already in use"
                );
                host
            } else {
                available
                    .find(|candidate| {
                        !occupied.contains(candidate)
                            && !reserved.contains(candidate)
                            && !batch_ports.contains(candidate)
                            && (owned.contains(candidate) || udp_available(*candidate))
                    })
                    .context("UDP port pool is exhausted")?
            };
            occupied.insert(host);
            mappings.push(PortMapping { host, container });
        }
        allocation.mappings = mappings;
        Ok(allocation)
    }
}

fn existing_udp_ports(value: &str) -> Result<BTreeSet<u16>> {
    let Some(ports) = value.strip_suffix("/udp") else {
        return Ok(BTreeSet::new());
    };
    let mut parts = ports.rsplit(':');
    let container = parts.next().unwrap_or_default();
    let host = parts.next().unwrap_or_default();
    let range = if host.is_empty() { container } else { host };
    let (first, last) = range.split_once('-').unwrap_or((range, range));
    let first: u16 = first.parse().context("invalid existing UDP port")?;
    let last: u16 = last.parse().context("invalid existing UDP port range")?;
    ensure!(
        first > 0 && first <= last,
        "invalid existing UDP port range"
    );
    if host.is_empty() {
        return Ok(BTreeSet::new());
    }
    Ok((first..=last).collect())
}

fn udp_available(port: u16) -> bool {
    UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)).is_ok()
}
