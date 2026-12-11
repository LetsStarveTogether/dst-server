//! Single-host and multi-node management. Remote operations use the node's
//! existing allowlist and never transfer a room definition or arbitrary Lua.

use std::{
    ops::RangeInclusive,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

use serde::Serialize;

use crate::{
    Error, ErrorCode, Result,
    activity::{ActivityOptions, ActivityPage, PlayerReport, StatsOptions, StatsQuery},
    archive::ClusterArchive,
    client::AgentClient,
    config::{ClusterConfig, ClusterSettings},
    deployment,
    history::{HistoryPage, HistoryQuery, HistorySelection},
    host::{self, Host},
    logs::JournalLogs,
    policy::Policy,
    remote,
    rooms::{self, Room},
    saves::Save,
};

pub use crate::{
    deployment::DeploymentOptions,
    history::HistoryOptions,
    host::{
        BatchOptions, Diagnosis, ExportOptions, HostOperation, HostReply, HostStatus,
        LifecycleAction, LifecycleOptions, ModUpdate, OutcomeState, Submission, Systemd,
        UnitStatus,
    },
    mods::monitor::Check as ModCheck,
    remote::{Credentials, Deployment, HostServer, Service},
    rooms::RoomInfo,
};

mod manager;
mod operations;
pub use manager::{Manager, RoomOutcome};
pub use operations::*;

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomId {
    pub node: String,
    pub number: u16,
}

impl RoomId {
    pub fn new(node: impl Into<String>, number: u16) -> Result<Self> {
        let id = Self {
            node: node.into(),
            number,
        };
        id.validate()?;
        Ok(id)
    }

    pub fn validate(&self) -> Result<()> {
        remote::validate_node(&self.node)?;
        remote::room(self.number)?;
        Ok(())
    }
}

/// A reusable room definition. The destination supplies its own room number.
#[derive(Clone, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomSpec {
    pub cluster: ClusterConfig,
    #[serde(default)]
    pub deployment: DeploymentOptions,
    #[serde(default)]
    pub policy: Policy,
    pub template: Option<String>,
}

impl RoomSpec {
    pub fn into_room(self, number: u16) -> Result<Room> {
        let room = Room {
            number,
            cluster: self.cluster.validated()?,
            deployment: self.deployment,
            policy: self.policy,
            template: self.template,
        };
        room.validate()?;
        Ok(room)
    }
}

impl From<Room> for RoomSpec {
    fn from(room: Room) -> Self {
        Self {
            cluster: room.cluster.into(),
            deployment: room.deployment,
            policy: room.policy,
            template: room.template,
        }
    }
}

impl From<ClusterConfig> for RoomSpec {
    fn from(cluster: ClusterConfig) -> Self {
        Self {
            cluster,
            deployment: DeploymentOptions::default(),
            policy: Policy::default(),
            template: None,
        }
    }
}

impl Serialize for RoomSpec {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        crate::settings::redact(serde_json::json!({
            "cluster": rooms::without_permissions(self.cluster.to_value()),
            "deployment": self.deployment.to_value(),
            "policy": self.policy,
            "template": self.template,
        }))
        .serialize(serializer)
    }
}

impl std::fmt::Debug for RoomSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        serde_json::json!(self).fmt(f)
    }
}

/// A cluster in memory, a save, a configuration directory or a JSON file.
pub trait ConfigSource {
    fn cluster_config(self) -> Result<ClusterConfig>;
}

impl ConfigSource for ClusterConfig {
    fn cluster_config(self) -> Result<ClusterConfig> {
        Ok(self)
    }
}

impl ConfigSource for &ClusterConfig {
    fn cluster_config(self) -> Result<ClusterConfig> {
        Ok(self.clone())
    }
}

impl ConfigSource for Save {
    fn cluster_config(self) -> Result<ClusterConfig> {
        self.config()
    }
}

impl ConfigSource for &Save {
    fn cluster_config(self) -> Result<ClusterConfig> {
        self.config()
    }
}

impl<P: AsRef<Path>> ConfigSource for P {
    fn cluster_config(self) -> Result<ClusterConfig> {
        let path = self.as_ref();
        if path.is_dir() {
            ClusterConfig::from_dir(path)
        } else {
            ClusterConfig::from_file(path)
        }
    }
}

/// Creating a room may also set policy and deployment. It never imports game progress.
pub trait RoomSource {
    fn room_spec(self) -> Result<RoomSpec>;
}

impl<S: ConfigSource> RoomSource for S {
    fn room_spec(self) -> Result<RoomSpec> {
        self.cluster_config().map(RoomSpec::from)
    }
}

impl RoomSource for RoomSpec {
    fn room_spec(self) -> Result<RoomSpec> {
        Ok(self)
    }
}

impl RoomSource for &RoomSpec {
    fn room_spec(self) -> Result<RoomSpec> {
        Ok(self.clone())
    }
}

/// Per-host or per-manager defaults. A call's explicit options take priority.
#[derive(Clone, Copy, Debug, Default)]
pub struct Defaults {
    pub lifecycle_timeout: Option<Duration>,
    pub history_page_size: Option<usize>,
    pub history_timeout: Option<Duration>,
    pub batch: BatchOptions,
}

impl Defaults {
    fn batch(self, options: BatchOptions) -> BatchOptions {
        BatchOptions {
            concurrency: options.concurrency.or(self.batch.concurrency),
            stop_on_error: options.stop_on_error.or(self.batch.stop_on_error),
            timeout: options.timeout.or(self.batch.timeout),
        }
    }

    fn lifecycle(self) -> Duration {
        self.lifecycle_timeout
            .unwrap_or(host::DEFAULT_LIFECYCLE_TIMEOUT)
    }
}

#[derive(Default)]
pub struct LocalHostOptions {
    pub node: Option<String>,
    pub quadlet_dir: Option<PathBuf>,
    pub systemd: Systemd,
    pub journals: JournalLogs,
    pub port_pool: Option<RangeInclusive<u16>>,
    pub deployment: Option<Deployment>,
    pub defaults: Defaults,
}

const SYSTEM_QUADLET_DIR: &str = "/etc/containers/systemd";

pub fn default_quadlet_dir(user: bool) -> Result<PathBuf> {
    if !user {
        return Ok(SYSTEM_QUADLET_DIR.into());
    }
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::home_dir().map(|home| home.join(".config")))
        .map(|path| path.join("containers/systemd"))
        .ok_or_else(|| Error::invalid("quadlet_dir", "cannot locate the user Quadlet directory"))
}

#[derive(Clone)]
pub struct LocalHost {
    node: String,
    inner: Arc<Host>,
    queue: manager::Queue,
    deployment: Option<Arc<Deployment>>,
    pub defaults: Defaults,
}

impl From<Arc<Host>> for LocalHost {
    fn from(inner: Arc<Host>) -> Self {
        Self {
            node: "local".into(),
            queue: manager::Queue::default(),
            inner,
            deployment: None,
            defaults: Defaults::default(),
        }
    }
}

impl LocalHost {
    /// Replace statistics only while the room Agent is stopped.
    pub async fn restore_activity(&self, number: u16, source: impl AsRef<Path>) -> Result<()> {
        let host = self.inner.clone();
        let source = source.as_ref().to_owned();
        self.queue
            .run(&self.room_id(number)?, async move {
                host.restore_activity(number, source).await
            })
            .await
    }

    pub fn with_node(mut self, node: impl Into<String>) -> Result<Self> {
        let node = node.into();
        remote::validate_node(&node)?;
        self.node = node;
        Ok(self)
    }

    pub fn new(root: impl Into<PathBuf>) -> Self {
        Arc::new(Host::new(root, SYSTEM_QUADLET_DIR)).into()
    }

    pub fn new_with(root: impl Into<PathBuf>, options: LocalHostOptions) -> Result<Self> {
        crate::model::positive_duration(
            "command_timeout",
            options.systemd.command_timeout.as_secs_f64(),
        )?;
        crate::model::positive_duration("log_timeout", options.journals.timeout.as_secs_f64())?;
        let directory = match options.quadlet_dir {
            Some(directory) => directory,
            None => default_quadlet_dir(options.systemd.user)?,
        };
        let mut host = Host::new(root, directory);
        if let Some(ports) = options.port_pool {
            deployment::validate_port_pool(&ports)?;
            host.port_pool = ports;
        }
        host.systemd = options.systemd;
        host.journals = options.journals;
        let mut local = Self::from(Arc::new(host));
        if let Some(node) = options.node {
            local = local.with_node(node)?;
        }
        local.defaults = options.defaults;
        local.deployment = options.deployment.map(Arc::new);
        Ok(local)
    }

    pub fn node(&self) -> &str {
        &self.node
    }

    pub async fn connect(&self, number: u16) -> Result<AgentClient> {
        Ok(self.inner.connect(number).await?)
    }

    pub async fn get_config(&self, number: u16) -> Result<ClusterConfig> {
        self.manager().get_config(&self.room_id(number)?).await
    }

    pub async fn replace_config(
        &self,
        number: u16,
        source: impl ConfigSource,
    ) -> Result<ClusterConfig> {
        self.manager()
            .replace_config(&self.room_id(number)?, source)
            .await
    }

    /// Patch only explicit cluster INI fields, leaving unrelated native files intact.
    pub async fn patch_config(&self, number: u16, settings: &ClusterSettings) -> Result<()> {
        self.manager()
            .patch_config(&self.room_id(number)?, settings)
            .await
    }

    pub async fn create(&self, number: u16, source: impl RoomSource) -> Result<RoomSpec> {
        self.manager().create(&self.room_id(number)?, source).await
    }

    async fn deploy_inner(&self, number: u16) -> Result<RoomInfo> {
        let deployment = self.deployment.as_ref().ok_or_else(|| {
            Error::invalid("deployment", "no deployment configured for this node")
        })?;
        let definition = deployment.catalog.fleet_room(
            number,
            Some(&deployment.token),
            deployment.cluster_key.as_deref(),
        )?;
        self.inner.create(&definition).await?.public_info(None)
    }

    pub async fn provision<S: RoomSource + Clone>(
        &self,
        rooms: &[(u16, S)],
    ) -> Result<Vec<RoomOutcome<RoomSpec>>> {
        self.provision_with(rooms, BatchOptions::default()).await
    }

    pub async fn provision_with<S: RoomSource + Clone>(
        &self,
        rooms: &[(u16, S)],
        options: BatchOptions,
    ) -> Result<Vec<RoomOutcome<RoomSpec>>> {
        self.manager()
            .provision_with(self.node(), rooms, options)
            .await
    }
}

fn definitions<S: RoomSource + Clone>(rooms: &[(u16, S)]) -> Result<Vec<Room>> {
    rooms
        .iter()
        .map(|(number, source)| source.clone().room_spec()?.into_room(*number))
        .collect()
}

#[derive(Default)]
pub struct RemoteHostOptions {
    pub server_name: Option<String>,
    /// Establish TCP, TLS and the peer identity before starting the response timer.
    pub connect_timeout: Option<Duration>,
    /// Override the automatic response budget, including the peer's queue and send time.
    pub command_timeout: Option<Duration>,
    pub defaults: Defaults,
}

#[derive(Clone)]
pub struct RemoteHost {
    inner: remote::HostClient,
    queue: manager::Queue,
    pub defaults: Defaults,
}

impl From<remote::HostClient> for RemoteHost {
    fn from(inner: remote::HostClient) -> Self {
        Self {
            inner,
            queue: manager::Queue::default(),
            defaults: Defaults::default(),
        }
    }
}

impl RemoteHost {
    pub fn new(
        node: impl Into<String>,
        host: impl Into<String>,
        port: u16,
        credentials: &Credentials,
    ) -> Result<Self> {
        Self::new_with(node, host, port, credentials, RemoteHostOptions::default())
    }

    pub fn new_with(
        node: impl Into<String>,
        host: impl Into<String>,
        port: u16,
        credentials: &Credentials,
        options: RemoteHostOptions,
    ) -> Result<Self> {
        let connect_timeout = options
            .connect_timeout
            .unwrap_or(remote::DEFAULT_CONNECT_TIMEOUT);
        let client = remote::HostClient::new(
            node.into(),
            host.into(),
            port,
            options.server_name,
            credentials,
            connect_timeout,
        )?
        .with_timeout(options.command_timeout)?;
        Ok(Self {
            defaults: options.defaults,
            ..client.into()
        })
    }

    pub fn node(&self) -> &str {
        self.inner.node()
    }
}

#[derive(Clone)]
pub enum Node {
    Local(LocalHost),
    Remote(RemoteHost),
}

impl Node {
    pub fn node(&self) -> &str {
        match self {
            Self::Local(host) => host.node(),
            Self::Remote(host) => host.node(),
        }
    }

    fn defaults(&self) -> Defaults {
        match self {
            Self::Local(host) => host.defaults,
            Self::Remote(host) => host.defaults,
        }
    }

    fn prepare(&self, operation: &impl Operation, defaults: Defaults) -> Result<HostOperation> {
        let request = operation.request(
            defaults
                .lifecycle_timeout
                .unwrap_or_else(|| self.defaults().lifecycle()),
        );
        match self {
            Self::Local(_) => request.validate()?,
            Self::Remote(_) => request.validate_remote()?,
        }
        Ok(request)
    }

    async fn dispatch(
        &self,
        number: u16,
        request: &HostOperation,
        submitted: &AtomicBool,
        reload: &tokio::sync::OnceCell<Result<()>>,
    ) -> Result<HostReply> {
        match self {
            Self::Local(host) => Ok(host
                .inner
                .dispatch(number, request, reload, submitted)
                .await?),
            Self::Remote(host) => host.inner.operate(number, request).await,
        }
    }

    async fn list(&self) -> Result<Vec<RoomOutcome<HostStatus>>> {
        let rows = match self {
            Self::Local(host) => host.inner.list().await?,
            Self::Remote(host) => host.inner.list().await?,
        };
        Ok(rows
            .into_iter()
            .map(|row| RoomOutcome::map(self.node(), row, GetStatus::decode))
            .collect())
    }

    async fn export(&self, number: u16, options: ExportOptions) -> Result<ClusterArchive> {
        match self {
            Self::Local(host) => Ok(host.inner.export(number, options).await?),
            Self::Remote(host) => host.inner.export(number, options).await,
        }
    }

    async fn history(
        &self,
        selection: HistorySelection,
        options: HistoryOptions,
    ) -> Result<HistoryPage> {
        let defaults = self.defaults();
        let mut query = HistoryQuery::new(selection);
        query.checkpoint = options.checkpoint;
        if let Some(size) = options.page_size.or(defaults.history_page_size) {
            query.page_size = size;
        }
        let timeout = options.timeout.or(defaults.history_timeout);
        match self {
            Self::Local(host) => match timeout {
                Some(timeout) => Ok(host.inner.history_page_with(query, timeout).await?),
                None => Ok(host.inner.history_page(query).await?),
            },
            Self::Remote(host) => match timeout {
                Some(timeout) => {
                    host.inner
                        .with_timeout(Some(timeout))?
                        .history_page(query)
                        .await
                }
                None => host.inner.history_page(query).await,
            },
        }
    }
}

macro_rules! single_host {
    ($ty:ident, $variant:ident) => {
        impl From<$ty> for Node {
            fn from(host: $ty) -> Self {
                Self::$variant(host)
            }
        }

        impl $ty {
            fn manager(&self) -> Manager {
                Manager::single(self.clone().into(), &self.queue)
            }

            pub async fn wait(&self) {
                self.queue.wait().await;
            }

            fn room_id(&self, number: u16) -> Result<RoomId> {
                RoomId::new(self.node(), number)
            }

            pub async fn deploy(&self, number: u16) -> Result<RoomInfo> {
                self.manager().deploy(&self.room_id(number)?).await
            }

            pub async fn operate<O: Operation>(
                &self,
                number: u16,
                operation: O,
            ) -> Result<O::Output> {
                self.manager()
                    .operate(&self.room_id(number)?, operation)
                    .await
            }

            pub async fn list_rooms(&self) -> Result<Vec<RoomOutcome<HostStatus>>> {
                self.queue.list(&Node::from(self.clone())).await
            }

            fn room_ids(&self, numbers: &[u16]) -> Result<Vec<RoomId>> {
                numbers.iter().map(|&n| self.room_id(n)).collect()
            }

            pub async fn batch<O: Operation>(
                &self,
                numbers: &[u16],
                operation: O,
            ) -> Result<Vec<RoomOutcome<O::Output>>> {
                self.batch_with(numbers, operation, BatchOptions::default())
                    .await
            }

            pub async fn batch_with<O: Operation>(
                &self,
                numbers: &[u16],
                operation: O,
                options: BatchOptions,
            ) -> Result<Vec<RoomOutcome<O::Output>>> {
                self.batch_cancellable(numbers, operation, options, std::future::pending())
                    .await
            }

            pub async fn batch_cancellable<O: Operation>(
                &self,
                numbers: &[u16],
                operation: O,
                options: BatchOptions,
                cancel: impl Future<Output = ()>,
            ) -> Result<Vec<RoomOutcome<O::Output>>> {
                let ids = self.room_ids(numbers)?;
                self.manager()
                    .batch_cancellable(&ids, operation, options, cancel)
                    .await
            }

            pub async fn get_player_stats(&self, survivor_id: &str) -> Result<PlayerReport> {
                self.get_player_stats_with(survivor_id, StatsOptions::default())
                    .await
            }
            pub async fn get_player_stats_with(
                &self,
                survivor_id: &str,
                options: StatsOptions<u16>,
            ) -> Result<PlayerReport> {
                let options = StatsOptions {
                    rooms: options
                        .rooms
                        .as_deref()
                        .map(|n| self.room_ids(n))
                        .transpose()?,
                    since: options.since,
                    until: options.until,
                };
                self.manager()
                    .get_player_stats_with(survivor_id, options)
                    .await
            }
            pub async fn read_activity(&self, number: u16) -> Result<ActivityPage> {
                self.read_activity_with(number, ActivityOptions::default())
                    .await
            }
            pub async fn read_activity_with(
                &self,
                number: u16,
                options: ActivityOptions,
            ) -> Result<ActivityPage> {
                self.manager()
                    .read_activity_with(&self.room_id(number)?, options)
                    .await
            }
            pub async fn backup_activity(
                &self,
                number: u16,
                destination: impl AsRef<Path>,
            ) -> Result<()> {
                self.manager()
                    .backup_activity(&self.room_id(number)?, destination)
                    .await
            }

            pub async fn export(&self, number: u16) -> Result<ClusterArchive> {
                self.export_with(number, ExportOptions::default()).await
            }

            pub async fn export_with(
                &self,
                number: u16,
                options: ExportOptions,
            ) -> Result<ClusterArchive> {
                self.manager()
                    .export_with(&self.room_id(number)?, options)
                    .await
            }

            pub async fn read_history(&self, selection: HistorySelection) -> Result<HistoryPage> {
                self.read_history_with(selection, HistoryOptions::default())
                    .await
            }

            pub async fn read_history_with(
                &self,
                selection: HistorySelection,
                options: HistoryOptions,
            ) -> Result<HistoryPage> {
                self.manager()
                    .read_history_with(self.node(), selection, options)
                    .await
            }
        }
    };
}

single_host!(LocalHost, Local);
single_host!(RemoteHost, Remote);
