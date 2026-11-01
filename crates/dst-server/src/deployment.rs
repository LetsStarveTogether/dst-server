//! Single-container Quadlets and UDP publication allocation.

mod ports;
mod quadlet;

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;

use crate::settings::ClusterConfig;
pub use ports::{PortAllocation, PortMapping, validate_port_pool};
pub(crate) use ports::{configured_ports, same_shard_ports};
pub use quadlet::escape_unit_name;
use quadlet::{
    Fields, changed_environment, check_room_directory, dropins, escape, literal, managed_fields,
    parse_sections, quote, room_mounts, token, unit_environment, unquote, valid_environment_name,
    validate_dropin_environment, validate_room_volumes, validate_unit_name, volume_escape,
};
pub(crate) use quadlet::{
    has_owner_marker, read_regular, validate_directory_path, validate_real_directory,
};

pub const DEFAULT_IMAGE: &str = "quay.io/wh2099/dst-server:latest";
pub(crate) const BETA_IMAGE: &str = "quay.io/wh2099/dst-server:beta";
pub const PUBLISHED_PORTS_ENV: &str = "DST_SERVER_PUBLISHED_PORTS";
pub(crate) const SYSTEMD_UNIT_ENV: &str = "PODMAN_SYSTEMD_UNIT";
pub(crate) const OWNER: &str = "# Managed by dst-server: room container v1";
const LIMIT: u64 = 1024 * 1024;
const STOP_SIGNAL: &str = "SIGTERM";
const STOP_TIMEOUT: &str = "540";
const SERVICE_STOP_TIMEOUT: &str = "600";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ServiceCheck {
    Binding,
    Stop,
}

crate::validation::object! {
    #[derive(Clone, PartialEq, Serialize)]
    #[serde(default)]
    pub struct DeploymentOptions {
        pub image: String,
        #[serde(skip_serializing)]
        pub environment: BTreeMap<String, String>,
        pub volume_idmap: Option<String>,
        pub userns: Option<String>,
        pub start_on_boot: bool,
        pub ports: Vec<PortMapping>,
    }
}

impl Default for DeploymentOptions {
    fn default() -> Self {
        Self {
            image: DEFAULT_IMAGE.into(),
            environment: BTreeMap::new(),
            volume_idmap: None,
            userns: None,
            start_on_boot: true,
            ports: Vec::new(),
        }
    }
}

impl std::fmt::Debug for DeploymentOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        serde_json::json!(self).fmt(f)
    }
}

impl DeploymentOptions {
    /// Editable configuration, including all environment variables.
    pub fn as_value(&self) -> serde_json::Value {
        let mut value = serde_json::json!(self);
        value["environment"] = serde_json::json!(self.environment);
        value
    }

    pub fn validate(&self) -> crate::Result<()> {
        self.check()
            .map_err(|e| crate::Error::invalid("deployment", e.to_string()))
    }

    fn check(&self) -> Result<()> {
        token(&self.image)?;
        ensure!(
            !self.image.ends_with(".image"),
            "image must be an image reference, not another Quadlet"
        );
        for (name, value) in &self.environment {
            ensure!(valid_environment_name(name), "invalid environment name");
            literal(value)?;
            ensure!(
                name != PUBLISHED_PORTS_ENV && name != SYSTEMD_UNIT_ENV,
                "{name} is managed by the deployment"
            );
        }
        if let Some(value) = &self.userns {
            token(value)?;
        }
        if let Some(value) = &self.volume_idmap {
            static VOLUME_IDMAP: LazyLock<regex::Regex> = LazyLock::new(|| {
                regex::Regex::new(r"^(?:uids=\d+-\d+-[1-9]\d*(?:#\d+-\d+-[1-9]\d*)*(?:;gids=\d+-\d+-[1-9]\d*(?:#\d+-\d+-[1-9]\d*)*)?|gids=\d+-\d+-[1-9]\d*(?:#\d+-\d+-[1-9]\d*)*(?:;uids=\d+-\d+-[1-9]\d*(?:#\d+-\d+-[1-9]\d*)*)?)$")
                    .expect("valid volume_idmap regex")
            });
            ensure!(VOLUME_IDMAP.is_match(value), "invalid volume idmap");
        }
        let mut hosts = BTreeSet::new();
        let mut containers = BTreeSet::new();
        for mapping in &self.ports {
            mapping.validate()?;
            ensure!(hosts.insert(mapping.host), "duplicate host port");
            ensure!(
                containers.insert(mapping.container),
                "duplicate container port"
            );
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ContainerUnit {
    pub name: String,
    pub cluster: PathBuf,
    pub options: DeploymentOptions,
    pub published_game_ports: BTreeMap<String, u16>,
}

#[derive(Debug, thiserror::Error)]
#[error(
    "native shard game or query ports differ from the managed Quadlet; stop the service and use host edit to reconcile the ports"
)]
pub(crate) struct PublishedPortMismatch;

impl ContainerUnit {
    pub fn for_cluster(
        name: &str,
        cluster: impl AsRef<Path>,
        configuration: &ClusterConfig,
        mut options: DeploymentOptions,
    ) -> Result<Self> {
        let name = escape_unit_name(name)?;
        let shards = configured_ports(configuration)?;
        ensure!(
            options.ports.len() == shards.len() * 2,
            "publish two ports per shard"
        );
        let hosts: BTreeMap<_, _> = options
            .ports
            .into_iter()
            .map(|mapping| (mapping.container, mapping.host))
            .collect();
        // Each shard's game mapping precedes its query mapping in shard-name order.
        options.ports = shards
            .values()
            .flatten()
            .map(|&container| {
                let host = *hosts.get(&container)?;
                Some(PortMapping { host, container })
            })
            .collect::<Option<_>>()
            .context("publish exactly the game and query ports for every shard")?;
        let published_game_ports = shards
            .keys()
            .zip(options.ports.as_chunks::<2>().0)
            .map(|(&name, [game, _])| (name.to_owned(), game.host))
            .collect();
        let unit = Self {
            name,
            cluster: cluster.as_ref().to_owned(),
            published_game_ports,
            options,
        };
        unit.validate()?;
        Ok(unit)
    }

    pub fn service(&self) -> String {
        format!("{}.service", self.name)
    }

    pub(crate) fn check_native_ports(&self) -> Result<()> {
        self.check_ports(ports::native_ports(&crate::configuration::discover(
            &self.cluster,
        )?))
    }

    pub(crate) fn check_ports(&self, shards: BTreeMap<&str, [u16; 2]>) -> Result<()> {
        ensure!(
            shards
                .keys()
                .copied()
                .eq(self.published_game_ports.keys().map(String::as_str))
                && shards.values().flatten().copied().eq(self
                    .options
                    .ports
                    .iter()
                    .map(|mapping| mapping.container)),
            PublishedPortMismatch
        );
        Ok(())
    }

    pub fn filename(&self) -> String {
        format!("{}.container", self.name)
    }

    pub fn validate(&self) -> Result<()> {
        validate_unit_name(&self.name)?;
        validate_directory_path(&self.cluster)?;
        ensure!(
            !self.cluster.as_os_str().as_encoded_bytes().contains(&b':'),
            "volume path cannot contain a colon"
        );
        self.options.validate()?;
        ensure!(
            !self.published_game_ports.is_empty(),
            "deployment requires at least one shard"
        );
        ensure!(
            self.options.ports.len() == self.published_game_ports.len() * 2,
            "publish two ports per shard"
        );
        for ((name, host), pair) in self
            .published_game_ports
            .iter()
            .zip(self.options.ports.as_chunks::<2>().0)
        {
            crate::configuration::validate_shard_name(name)?;
            ensure!(
                pair[0].host == *host,
                "the game mapping must precede the query mapping for shard {name}"
            );
        }
        Ok(())
    }

    pub fn render(&self) -> Result<String> {
        self.validate()?;
        let mut source = format!(
            "{OWNER}\n[Unit]\nDescription=Don't Starve Together {}\nStartLimitIntervalSec=30min\nStartLimitBurst=4\n\n[Container]\nImage={}\nPull=never\nRunInit=true\nTimezone=local\nLogDriver=passthrough\nExec=/usr/local/bin/dst-server agent\nStopSignal={STOP_SIGNAL}\nStopTimeout={STOP_TIMEOUT}\n",
            escape(&self.name),
            quote(&self.options.image)
        );
        if matches!(self.options.image.as_str(), DEFAULT_IMAGE | BETA_IMAGE) {
            source.push_str("AutoUpdate=registry\n");
        }
        let suffix = self
            .options
            .volume_idmap
            .as_ref()
            .map(|value| format!(":idmap={value}"))
            .unwrap_or_default();
        source.push_str(&format!(
            "Volume={}\n",
            volume_escape(&format!("{}:/cluster{suffix}", self.cluster.display()))
        ));
        source.push_str(&format!(
            "Volume={}\n",
            volume_escape(&format!(
                "{}/mods:/install/mods{suffix}",
                self.cluster.display()
            ))
        ));
        if let Some(userns) = &self.options.userns {
            source.push_str(&format!("UserNS={}\n", quote(userns)));
        }
        for mapping in &self.options.ports {
            source.push_str(&format!("PublishPort={}\n", mapping.render()));
        }
        let published = serde_json::to_string(&self.published_game_ports)?;
        source.push_str(&format!(
            "Environment={SYSTEMD_UNIT_ENV}\nEnvironment={}\n",
            quote(&format!("{PUBLISHED_PORTS_ENV}={published}"))
        ));
        for (name, value) in &self.options.environment {
            source.push_str(&format!(
                "Environment={}\n",
                quote(&format!("{name}={value}"))
            ));
        }
        source.push_str(&format!(
            "\n[Service]\nRestart=on-failure\nRestartPreventExitStatus={}\nRestartSec=30\nTimeoutStartSec=900\nTimeoutStopSec={SERVICE_STOP_TIMEOUT}\n",
            crate::agent::CONFIG_EXIT_STATUS
        ));
        if self.options.start_on_boot {
            source.push_str("\n[Install]\nWantedBy=default.target\n");
        }
        Ok(source)
    }

    pub(crate) fn load_for_room(path: impl AsRef<Path>, directory: &Path) -> Result<Self> {
        let path = path.as_ref();
        let unit = Self::load(path)?;
        check_room_directory(&unit.cluster, directory, path)?;
        Ok(unit)
    }

    pub(crate) fn check_service(path: &Path, directory: &Path, check: ServiceCheck) -> Result<()> {
        let source = read_regular(path)?;
        let (name, fields) = managed_fields(path, &source)?;
        let (cluster, _) =
            room_mounts(&fields).map_err(|error| anyhow::anyhow!("{}: {error}", path.display()))?;
        check_room_directory(&cluster, directory, path)?;
        Self::validate_dropins(&name, path, Some(&fields), &fields, Some(check))
    }

    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let source = read_regular(path)?;
        let (unit, fields) = Self::load_source(path, &source)
            .map_err(|error| anyhow::anyhow!("{}: {error}", path.display()))?;
        Self::validate_dropins(&unit.name, path, Some(&fields), &fields, None)?;
        Ok(unit)
    }

    fn load_source(path: &Path, source: &str) -> Result<(Self, Fields)> {
        let (name, fields) = managed_fields(path, source)?;
        let get = |section: &str, key: &str| -> Result<String> {
            let values = fields
                .get(&(section.into(), key.into()))
                .with_context(|| format!("missing {section}.{key}"))?;
            ensure!(values.len() == 1, "duplicate {section}.{key}");
            Ok(values[0].clone())
        };
        let mut options = DeploymentOptions {
            image: unquote(&get("Container", "Image")?)?,
            start_on_boot: fields.contains_key(&("Install".into(), "WantedBy".into())),
            ..Default::default()
        };
        if fields.contains_key(&("Container".into(), "UserNS".into())) {
            options.userns = Some(unquote(&get("Container", "UserNS")?)?);
        }
        let (cluster, volume_idmap) = room_mounts(&fields)?;
        options.volume_idmap = volume_idmap;
        for value in fields
            .get(&("Container".into(), "PublishPort".into()))
            .into_iter()
            .flatten()
        {
            options
                .ports
                .push(PortMapping::parse(value).context("invalid Container.PublishPort")?);
        }
        options.environment = unit_environment(&fields)?;
        let published = options
            .environment
            .remove(PUBLISHED_PORTS_ENV)
            .context("missing published game ports")?;
        let unit = Self {
            name,
            cluster,
            options,
            published_game_ports: serde_json::from_str(&published)
                .context("invalid Container.Environment DST_SERVER_PUBLISHED_PORTS")?,
        };
        let mut expected = parse_sections(
            &unit
                .render()
                .context("invalid managed container or port configuration")?,
        )?;
        let prevent = ("Service".into(), "RestartPreventExitStatus".into());
        // Units generated before configuration errors had their own exit status omit this setting.
        if !fields.contains_key(&prevent) {
            expected.remove(&prevent);
        }
        for name in ["StartLimitIntervalSec", "StartLimitBurst"] {
            let key = ("Unit".into(), name.into());
            if !fields.contains_key(&key) {
                expected.remove(&key);
            }
        }
        let delay = ("Service".into(), "RestartSec".into());
        if fields.get(&delay).is_some_and(|v| v == &["5"]) {
            expected.insert(delay, vec!["5".into()]);
        }
        if let Some((section, key)) = expected
            .keys()
            .chain(fields.keys())
            .find(|key| fields.get(*key) != expected.get(*key))
        {
            bail!("unsupported or inconsistent managed Quadlet field: {section}.{key}");
        }
        Ok((unit, fields))
    }

    pub fn validate_update(&self, directory: impl AsRef<Path>) -> Result<()> {
        let directory = directory.as_ref();
        validate_real_directory(directory)?;
        self.validate_update_source(directory, &self.render()?)
            .map(drop)
    }

    fn validate_update_source(&self, directory: &Path, source: &str) -> Result<PathBuf> {
        let path = directory.join(self.filename());
        let updated = parse_sections(source)?;
        let old = if path.try_exists()? {
            let source = read_regular(&path)?;
            let (unit, fields) = Self::load_source(&path, &source)?;
            check_room_directory(&unit.cluster, &self.cluster, &path)?;
            Some(fields)
        } else {
            None
        };
        Self::validate_dropins(&self.name, &path, old.as_ref(), &updated, None)?;
        Ok(path)
    }

    fn validate_dropins(
        name: &str,
        main: &Path,
        old: Option<&Fields>,
        updated: &Fields,
        check: Option<ServiceCheck>,
    ) -> Result<()> {
        let volume = ("Container".into(), "Volume".into());
        let required = &updated[&volume];
        let mut volume_reset = main.to_owned();
        let mut volumes: Vec<_> = required
            .iter()
            .cloned()
            .map(|v| (v, main.to_owned()))
            .collect();
        let mut fixed = BTreeMap::new();
        let mut require = |section: &str, field: &str, expected: &str, default: &str| {
            let key = (section.to_owned(), field.to_owned());
            let actual = updated.get(&key).and_then(|values| values.last());
            fixed.insert(
                key,
                (
                    actual.map_or(default, String::as_str).to_owned(),
                    main.to_owned(),
                    expected.to_owned(),
                ),
            );
        };
        require("Container", "ServiceName", name, name);
        if check != Some(ServiceCheck::Binding) {
            require("Container", "StopSignal", STOP_SIGNAL, "");
            require("Container", "StopTimeout", STOP_TIMEOUT, "");
            require("Service", "TimeoutStopSec", SERVICE_STOP_TIMEOUT, "");
        }
        if check.is_none() {
            require("Service", "Restart", "on-failure", "");
        }
        let mut exits = BTreeMap::new();
        for path in dropins(
            main.parent().context("unit needs parent")?,
            name,
            "container",
        )? {
            let fields = parse_sections(&read_regular(&path)?)
                .with_context(|| format!("invalid Quadlet syntax in {}", path.display()))?;
            for (key, mut values) in fields {
                if key == volume {
                    for value in values {
                        if value.is_empty() {
                            volumes.clear();
                            volume_reset = path.clone();
                        } else {
                            volumes.push((value, path.clone()));
                        }
                    }
                    continue;
                }
                if let Some((actual, source, _)) = fixed.get_mut(&key) {
                    *actual = values.pop().expect("parsed assignment");
                    source.clone_from(&path);
                    continue;
                }
                if check.is_some() {
                    continue;
                }
                if key.0 == "Service"
                    && matches!(
                        key.1.as_str(),
                        "RestartPreventExitStatus" | "RestartForceExitStatus" | "SuccessExitStatus"
                    )
                {
                    let (seen, reset) = exits.entry(key.1.clone()).or_insert_with(|| {
                        let codes = updated
                            .get(&key)
                            .into_iter()
                            .flatten()
                            .flat_map(|v| v.split_whitespace())
                            .map(|code| (code.to_owned(), main.to_owned()))
                            .collect::<BTreeMap<_, _>>();
                        (codes, main.to_owned())
                    });
                    for value in values {
                        if value.is_empty() {
                            seen.clear();
                            *reset = path.clone();
                        } else {
                            for code in value.split_whitespace() {
                                seen.entry(code.to_owned()).or_insert_with(|| path.clone());
                            }
                        }
                    }
                    continue;
                }
                if (key.0 == "Unit"
                    && matches!(key.1.as_str(), "StartLimitIntervalSec" | "StartLimitBurst"))
                    || (key.0 == "Service" && key.1 == "RestartSec")
                {
                    continue;
                }
                if key.0 == "Container" && key.1 == "PublishPort" {
                    bail!(
                        "drop-in overrides managed ports (Container.PublishPort): {}",
                        path.display()
                    );
                }
                if key.0 == "Container" && key.1 == "Environment" {
                    let changed = changed_environment(old, updated)?;
                    for value in values {
                        validate_dropin_environment(&value, &changed).with_context(|| {
                            format!(
                                "drop-in overrides Container.Environment: {}",
                                path.display()
                            )
                        })?;
                    }
                } else if old.and_then(|fields| fields.get(&key)) != updated.get(&key) {
                    bail!("drop-in overrides {}.{}: {}", key.0, key.1, path.display());
                }
            }
        }
        for (key, (mut codes, reset)) in exits {
            let missing = key == "RestartPreventExitStatus"
                && codes
                    .remove(&crate::agent::CONFIG_EXIT_STATUS.to_string())
                    .is_none();
            if let Some(path) = codes.values().next() {
                bail!("drop-in overrides Service.{key}: {}", path.display());
            }
            if missing {
                bail!("drop-in overrides Service.{key}: {}", reset.display());
            }
        }
        for (key, (actual, path, required)) in fixed {
            let value = if key.1 == "ServiceName" {
                actual
                    .strip_prefix('"')
                    .and_then(|v| v.strip_suffix('"'))
                    .unwrap_or(&actual)
            } else {
                &actual
            };
            ensure!(
                value == required,
                "{} overrides {}.{}: {}",
                if path == main { "Quadlet" } else { "drop-in" },
                key.0,
                key.1,
                path.display()
            );
        }
        validate_room_volumes(required, &volumes, &volume_reset)
    }

    pub fn save(&self, directory: impl AsRef<Path>) -> Result<PathBuf> {
        self.prepare_save(directory.as_ref())?.publish()
    }

    pub(crate) fn prepare_save(&self, directory: &Path) -> Result<PreparedUnit> {
        let source = self.render()?;
        ensure!(source.len() as u64 <= LIMIT, "host file exceeds limit");
        validate_real_directory(directory)?;
        let path = self.validate_update_source(directory, &source)?;
        let replace = match fs::symlink_metadata(&path) {
            Ok(metadata) => {
                ensure!(metadata.is_file(), "refusing to replace a non-regular file");
                true
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        };
        let mut temporary = tempfile::NamedTempFile::new_in(directory)?;
        temporary.write_all(source.as_bytes())?;
        temporary.as_file().sync_all()?;
        Ok(PreparedUnit {
            temporary,
            path,
            replace,
        })
    }

    pub(crate) fn retained_ports(&self, next: &ClusterConfig) -> Result<Vec<PortMapping>> {
        let mut ports = Vec::new();
        let next = configured_ports(next)?;
        for (name, pair) in self
            .published_game_ports
            .keys()
            .zip(self.options.ports.as_chunks::<2>().0)
        {
            if let Some(containers) = next.get(name.as_str()) {
                for (&container, mapping) in containers.iter().zip(pair) {
                    ports.push(PortMapping {
                        host: mapping.host,
                        container,
                    });
                }
            }
        }
        Ok(ports)
    }
}

pub(crate) struct PreparedUnit {
    temporary: tempfile::NamedTempFile,
    path: PathBuf,
    replace: bool,
}

impl PreparedUnit {
    pub(crate) fn publish(self) -> Result<PathBuf> {
        if self.replace {
            self.temporary.persist(&self.path)
        } else {
            self.temporary.persist_noclobber(&self.path)
        }
        .map_err(|error| error.error)?;
        File::open(self.path.parent().context("file needs parent")?)?.sync_all()?;
        Ok(self.path)
    }
}

#[cfg(test)]
mod tests;
