//! Host lifecycle and configuration access through one room Agent and one service.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use tokio::time::{Instant, sleep, timeout, timeout_at};

use crate::{
    archive::{self, ClusterArchive, ExportOptions},
    deployment::{ContainerUnit, PortAllocation, ServiceCheck},
    files::{self, PermissionFiles, RoomLock, RoomReader},
    logs::{JournalLogs, JournalQuery, JournalResult, JournalStream, JournalUnits},
    model::{self, Envelope, ErrorCode, PublicError, Request, Target},
    permissions::OfflinePermission,
    policy::{ModMaintenance, ModPhase, Policy},
    room::RoomReply,
    rooms::{Room, RoomStore, edit_parts, pointer_within},
    rpc::Client,
    settings::ClusterConfig,
};

mod ops;
mod status;
mod systemd;

pub use ops::{HostOperation, HostReply, LifecycleOptions, RoomOutcome, Submission};
use status::GameQuery;
pub use status::{Diagnosis, HostStatus, ModUpdate};
use systemd::systemd_error;
pub use systemd::{LifecycleAction, Systemd, UnitStatus};

pub const DEFAULT_LIFECYCLE_TIMEOUT: Duration = Duration::from_secs(900);

fn validate_edits(changes: &[(String, Value)], unset: &[String]) -> Result<()> {
    ensure!(
        !changes.is_empty() || !unset.is_empty(),
        "provide changes or unset fields"
    );
    for (pointer, value) in changes {
        edit_parts(pointer, value)?;
    }
    for pointer in unset {
        edit_parts(pointer, &Value::Null)?;
    }
    Ok(())
}

fn applied_error(number: u16, stage: &str, cause: impl std::fmt::Display) -> anyhow::Error {
    model::Error::new(
        ErrorCode::PartialFailure,
        format!("room {number:03} change was applied, {stage} failed: {cause}"),
    )
    .with_public(PublicError {
        number: Some(number),
        stage: Some(stage.into()),
        applied: Some(true),
        ..Default::default()
    })
    .into()
}

#[derive(Clone, Copy)]
enum JobStage {
    Preparing,
    Submitting,
    Submitted,
}

impl JobStage {
    fn classify(self, number: u16, action: &str, error: anyhow::Error) -> anyhow::Error {
        if let Some(cause) = error.downcast_ref::<model::Error>()
            && matches!(
                cause.code,
                ErrorCode::Timeout | ErrorCode::Transport | ErrorCode::Protocol
            )
        {
            return self.unconfirmed(number, action, cause).into();
        }
        error
    }

    fn unconfirmed(self, number: u16, action: &str, cause: &model::Error) -> model::Error {
        let (code, stage, submitted, message) = match self {
            Self::Preparing => (cause.code, "prepare", Some(false), "was not submitted"),
            Self::Submitting => (
                ErrorCode::Unknown,
                "submit",
                None,
                "could not confirm whether the request was accepted",
            ),
            Self::Submitted => (
                ErrorCode::Unknown,
                "wait",
                Some(true),
                "was accepted, but its final state could not be confirmed",
            ),
        };
        model::Error::new(
            code,
            format!("room {number:03} {action} {message}: {cause}"),
        )
        .with_public(PublicError {
            number: Some(number),
            action: Some(action.into()),
            stage: Some(stage.into()),
            submitted,
            ..Default::default()
        })
    }
}

struct InactiveRoom {
    lock: RoomLock,
    unit_path: PathBuf,
    service: UnitStatus,
}

impl InactiveRoom {
    fn deployment(&self) -> Result<ContainerUnit> {
        ContainerUnit::load_for_room(&self.unit_path, self.lock.directory())
    }

    fn check_binding(&self) -> Result<()> {
        ContainerUnit::check_service(
            &self.unit_path,
            self.lock.directory(),
            ServiceCheck::Binding,
        )
    }
}

pub struct Host {
    pub rooms: RoomStore,
    pub quadlet_dir: PathBuf,
    pub systemd: Systemd,
    pub journals: JournalLogs,
    pub port_pool: std::ops::RangeInclusive<u16>,
}
impl Host {
    pub fn new(root: impl Into<PathBuf>, quadlet_dir: impl Into<PathBuf>) -> Self {
        let quadlet_dir = quadlet_dir.into();
        Self {
            rooms: RoomStore::new(root).with_quadlet_dir(&quadlet_dir),
            quadlet_dir,
            systemd: Systemd::default(),
            journals: JournalLogs::default(),
            port_pool: 30000..=65535,
        }
    }
    pub fn unit(number: u16) -> String {
        format!("dst-{number:03}.service")
    }
    /// Look up this room's ownership marker independently of its native configuration.
    pub fn is_managed(&self, number: u16) -> Result<bool> {
        self.rooms.path(number)?;
        crate::deployment::has_owner_marker(
            &self.quadlet_dir.join(format!("dst-{number:03}.container")),
        )
    }

    /// Discover managed services even when their native room files need repair.
    pub fn managed_numbers(&self) -> Result<Vec<u16>> {
        if !self.quadlet_dir.try_exists()? {
            return Ok(Vec::new());
        }
        crate::deployment::validate_real_directory(&self.quadlet_dir)?;
        let mut numbers = Vec::new();
        for entry in std::fs::read_dir(&self.quadlet_dir)? {
            let name = entry?.file_name();
            let Some(digits) = name
                .to_str()
                .and_then(|name| name.strip_prefix("dst-"))
                .and_then(|name| name.strip_suffix(".container"))
            else {
                continue;
            };
            if digits.len() != 3 || !digits.bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let number: u16 = digits.parse()?;
            if number <= crate::rooms::MAX_ROOM_SLOT && self.is_managed(number)? {
                numbers.push(number);
            }
        }
        numbers.sort_unstable();
        Ok(numbers)
    }

    pub fn units(&self, number: u16) -> Result<Vec<String>> {
        self.units_for(&[number])
    }
    pub async fn connect(&self, number: u16) -> Result<Client> {
        self.check_service(number, ServiceCheck::Binding)?;
        self.connect_agent(number).await
    }
    async fn connect_agent(&self, number: u16) -> Result<Client> {
        let room = RoomReader::open(self.rooms.path(number)?).map_err(crate::rpc::transport)?;
        Ok(Client::connect_room(&room).await?)
    }
    pub async fn call(&self, number: u16, request: Request) -> Result<RoomReply> {
        let envelope = Envelope::new(Target::Room, request)?;
        let request = &envelope.request;
        if let Some(permission) = OfflinePermission::from_request(request)
            && !self.systemd.status(&Self::unit(number)).await?.running()
        {
            return match permission {
                OfflinePermission::Read(query) => {
                    let reader = RoomReader::open(self.rooms.path(number)?)?;
                    query.read(&reader)
                }
                OfflinePermission::Edit(edit) => {
                    let mut room = self.lock_inactive(number).await?;
                    room.check_binding()?;
                    edit.apply(&mut room.lock.while_stopped())
                }
            };
        }
        if matches!(
            request,
            Request::Start {} | Request::Restart { .. } | Request::UpdateMods { .. }
        ) {
            self.managed_unit(number)?.check_native_ports()?;
        } else if request.mutating() {
            self.check_service(number, ServiceCheck::Binding)?;
        }
        self.call_agent(number, envelope).await
    }

    async fn call_agent(&self, number: u16, envelope: Envelope) -> Result<RoomReply> {
        let client = self.connect_agent(number).await?;
        let result = client.call(envelope).await;
        let _ = client.close().await;
        Ok(result?)
    }
    pub async fn load(&self, number: u16) -> Result<Room> {
        let state = self.systemd.status(&Self::unit(number)).await?;
        if !state.running() {
            return self.rooms.load(number);
        }
        self.load_online(number, &self.managed_unit(number)?).await
    }

    /// Capture the current files. With `stopped`, require an inactive managed
    /// service and hold its room lock until the files are in memory.
    pub async fn export(
        &self,
        number: u16,
        stopped: bool,
        client_compatible: bool,
        compression_level: u32,
    ) -> Result<ClusterArchive> {
        let options = ExportOptions {
            client_compatible,
            ..Default::default()
        };
        if !stopped {
            return archive::export_room(&self.rooms, number, options, compression_level).await;
        }
        let compressor = archive::Compressor::reserve(compression_level).await?;
        let room = self.lock_inactive(number).await?;
        compressor
            .capture(move || {
                room.check_binding()?;
                archive::prepare(&room.lock, number, &options)
            })
            .await
    }

    fn managed_path(&self, number: u16) -> Result<PathBuf> {
        let path = self.quadlet_dir.join(format!("dst-{number:03}.container"));
        if !path.try_exists()? {
            return Err(self.missing_unit(number).into());
        }
        Ok(path)
    }

    fn missing_unit(&self, number: u16) -> model::Error {
        model::Error::new(
            ErrorCode::NotFound,
            format!(
                "no managed Quadlet for room {number:03} in {}",
                self.quadlet_dir.display()
            ),
        )
    }

    fn managed_unit(&self, number: u16) -> Result<ContainerUnit> {
        let directory = self.rooms.path(number)?;
        ContainerUnit::load_for_room(self.managed_path(number)?, &directory)
    }

    fn check_service(&self, number: u16, check: ServiceCheck) -> Result<()> {
        let directory = self.rooms.path(number)?;
        ContainerUnit::check_service(&self.managed_path(number)?, &directory, check)
    }

    async fn load_online(&self, number: u16, unit: &ContainerUnit) -> Result<Room> {
        let RoomReply::Configuration(config) =
            self.call(number, Request::ReadConfiguration {}).await?
        else {
            return Err(
                model::Error::new(ErrorCode::Protocol, "invalid Agent configuration").into(),
            );
        };
        unit.check_ports(crate::deployment::configured_ports(&config.cluster)?)?;
        let room = Room {
            number,
            cluster: config.cluster,
            policy: config.policy,
            template: config.template,
            deployment: unit.options.clone(),
        };
        room.validate()?;
        Ok(room)
    }
    fn units_for(&self, numbers: &[u16]) -> Result<Vec<String>> {
        numbers
            .iter()
            .map(|&number| {
                self.rooms.path(number)?;
                Ok(Self::unit(number))
            })
            .collect()
    }
    fn journal_scope<'a>(&self, units: &'a [String]) -> JournalUnits<'a> {
        JournalUnits::for_manager(self.systemd.user, Some(units))
    }
    pub async fn journal(&self, numbers: &[u16], query: &JournalQuery) -> Result<JournalResult> {
        let units = self.units_for(numbers)?;
        self.journals
            .query(
                Some(self.journal_scope(&units)),
                query,
                Duration::from_secs(30),
            )
            .await
    }
    /// The service owner determines which journal to read, including on remote calls.
    pub async fn history_page(
        &self,
        mut query: crate::logs::history::HistoryQuery,
    ) -> Result<crate::logs::history::HistoryPage> {
        query.selection.user = self.systemd.user;
        query
            .read(
                &self.journals,
                Duration::from_secs(30),
                std::future::pending(),
            )
            .await
    }
    pub async fn follow_journal(
        &self,
        numbers: &[u16],
        query: &JournalQuery,
    ) -> Result<JournalStream> {
        let units = self.units_for(numbers)?;
        self.journals
            .follow(Some(self.journal_scope(&units)), query)
            .await
    }
    pub async fn diagnose(&self, number: u16) -> Result<Diagnosis> {
        let status = self.status(number, true).await?;
        let query = JournalQuery {
            limit: Some(50),
            ..Default::default()
        };
        let logs = self
            .journal(&[number], &query)
            .await
            .map_err(|e| e.to_string());
        Ok(Diagnosis { status, logs })
    }
    pub async fn create(&self, definition: &Room) -> Result<Room> {
        definition.validate()?;
        self.create_files(definition, &BTreeSet::new()).await?;
        self.reload_after_write(definition.number).await?;
        self.rooms
            .load(definition.number)
            .map_err(|e| applied_error(definition.number, "readback", e))
    }
    async fn create_files(&self, definition: &Room, batch_ports: &BTreeSet<u16>) -> Result<()> {
        let directory = self.rooms.path(definition.number)?;
        files::create_directory(self.rooms.root())?;
        files::create_directory(&self.quadlet_dir)?;
        files::create_directory(&directory)?;
        let mut lock = RoomLock::try_acquire(&directory)?;
        ensure!(
            std::fs::read_dir(&directory)?
                .all(|entry| entry.is_ok_and(|entry| entry.file_name() == files::ROOM_LOCK_FILE)),
            "room already exists"
        );
        ensure!(
            !self
                .quadlet_dir
                .join(format!("dst-{:03}.container", definition.number))
                .try_exists()?,
            "deployment already exists"
        );
        self.require_inactive(definition.number).await?;
        self.save_locked(
            definition,
            &mut lock,
            PermissionFiles::ReplaceOffline,
            batch_ports,
        )
    }
    pub async fn edit(&self, definition: &Room) -> Result<Room> {
        definition.validate()?;
        let number = definition.number;
        let state = self.systemd.status(&Self::unit(number)).await?;
        if state.running() {
            let unit = self.managed_unit(number)?;
            let current = self.load_online(number, &unit).await?;
            ensure!(
                current.deployment == definition.deployment,
                "deployment changes require an inactive room service"
            );
            ensure!(
                current.template == definition.template,
                "template changes require an inactive room service"
            );
            let mut changes = Vec::new();
            let cluster = crate::rooms::without_permissions(definition.cluster.as_value());
            if crate::rooms::without_permissions(current.cluster.as_value()) != cluster {
                changes.push(("/cluster".into(), cluster));
            }
            if current.policy != definition.policy {
                changes.push(("/policy".into(), serde_json::to_value(&definition.policy)?));
            }
            if changes.is_empty() {
                return Ok(current);
            }
            return self.edit_online(number, &unit, changes, Vec::new()).await;
        }
        let room = self.lock_inactive(number).await?;
        let unit = room.deployment()?;
        ensure!(
            room.lock.read_optional_text("cluster.ini")?.is_some(),
            "room does not exist"
        );
        self.finish_offline_edit(definition.clone(), room.lock, &unit, false)
            .await
    }
    pub async fn edit_fields(
        &self,
        number: u16,
        changes: &[(String, Value)],
        unset: &[String],
    ) -> Result<Room> {
        validate_edits(changes, unset)?;
        self.rooms.path(number)?;
        if self.systemd.status(&Self::unit(number)).await?.running() {
            return self
                .edit_online(
                    number,
                    &self.managed_unit(number)?,
                    changes.to_vec(),
                    unset.to_vec(),
                )
                .await;
        }
        let mut room = self.lock_inactive(number).await?;
        let unit = room.deployment()?;
        let definition =
            Room::read(number, &room.lock, unit.options.clone())?.edit_many(changes, unset)?;
        let mut paths = changes.iter().map(|(path, _)| path).chain(unset);
        if paths
            .clone()
            .all(|path| path == "/template" || pointer_within(path, "/policy"))
        {
            unit.check_ports(crate::deployment::configured_ports(&definition.cluster)?)?;
            crate::rooms::save_definition_fields(&mut room.lock, &definition)?;
            return Ok(definition);
        }
        let explicit_ports =
            paths.any(|path| path == "/deployment" || pointer_within(path, "/deployment/ports"));
        self.finish_offline_edit(definition, room.lock, &unit, explicit_ports)
            .await
    }

    async fn edit_online(
        &self,
        number: u16,
        unit: &ContainerUnit,
        changes: Vec<(String, Value)>,
        unset: Vec<String>,
    ) -> Result<Room> {
        let request = Request::EditConfiguration { changes, unset };
        self.call_agent(number, Envelope::new(Target::Room, request)?)
            .await?;
        self.load_online(number, unit)
            .await
            .map_err(|e| applied_error(number, "readback", e))
    }

    async fn finish_offline_edit(
        &self,
        mut definition: Room,
        mut lock: RoomLock,
        unit: &ContainerUnit,
        explicit_ports: bool,
    ) -> Result<Room> {
        if !explicit_ports
            && (definition.deployment.ports.is_empty()
                || definition.deployment.ports == unit.options.ports)
        {
            definition.deployment.ports = unit.retained_ports(&definition.cluster)?;
        }
        self.save_locked(
            &definition,
            &mut lock,
            PermissionFiles::Preserve,
            &BTreeSet::new(),
        )?;
        let saved = self
            .rooms
            .load_from(definition.number, &lock)
            .map_err(|e| applied_error(definition.number, "readback", e));
        drop(lock);
        self.reload_after_write(definition.number).await?;
        saved
    }

    async fn reload_after_write(&self, number: u16) -> Result<()> {
        self.systemd
            .reload()
            .await
            .map_err(|e| applied_error(number, "daemon_reload", e))
    }

    fn save_locked(
        &self,
        definition: &Room,
        lock: &mut RoomLock,
        permissions: PermissionFiles,
        batch_ports: &BTreeSet<u16>,
    ) -> Result<()> {
        let allocation = PortAllocation::reserve_for_batch(
            &self.quadlet_dir,
            definition.number,
            &definition.cluster,
            &definition.deployment.ports,
            self.port_pool.clone(),
            batch_ports,
        )?;
        let mut options = definition.deployment.clone();
        options.ports = allocation.mappings.clone();
        let unit = ContainerUnit::for_cluster(
            &format!("dst-{:03}", definition.number),
            lock.directory(),
            &definition.cluster,
            options,
        )?;
        let prepared = unit.prepare_save(&self.quadlet_dir)?;
        lock.read_state()?;
        definition
            .cluster
            .save(&mut lock.while_stopped(), permissions)?;
        crate::rooms::save_definition_fields(lock, definition)?;
        prepared.publish().map_err(|error| {
            applied_error(
                definition.number,
                "quadlet_publish",
                format_args!("native configuration and policy are on disk. Check the Quadlet before starting the room. {error}"),
            )
        })?;
        drop(allocation);
        Ok(())
    }
    async fn lock_inactive(&self, number: u16) -> Result<InactiveRoom> {
        let unit_path = self.managed_path(number)?;
        let lock = RoomLock::try_acquire(self.rooms.path(number)?)?;
        let service = self.require_inactive(number).await?;
        Ok(InactiveRoom {
            lock,
            unit_path,
            service,
        })
    }
    async fn require_inactive(&self, number: u16) -> Result<UnitStatus> {
        let state = self.systemd.status(&Self::unit(number)).await?;
        ensure!(
            !state.running(),
            "offline changes require an inactive room service"
        );
        Ok(state)
    }
    async fn transition(
        &self,
        number: u16,
        action: LifecycleAction,
        options: LifecycleOptions,
        reload: impl Future<Output = model::Result<()>>,
    ) -> Result<HostReply> {
        let duration = Duration::from_secs_f64(options.timeout);
        let deadline = Instant::now()
            .checked_add(duration)
            .context("lifecycle timeout is out of range")?;
        let mut stage = JobStage::Preparing;
        let timed_out = || model::Error::new(ErrorCode::Timeout, "lifecycle deadline exceeded");
        let result = timeout_at(deadline, async {
            let unit = Self::unit(number);
            if action == LifecycleAction::Stop {
                self.check_service(number, ServiceCheck::Stop)?;
            } else {
                self.managed_unit(number)?.check_native_ports()?;
                reload.await?;
                let state = self.systemd.status(&unit).await?;
                match action {
                    LifecycleAction::Start => state.require_startable()?,
                    LifecycleAction::Restart if state.active == "failed" => {
                        self.systemd.reset_failed(&unit).await?;
                    }
                    LifecycleAction::Restart | LifecycleAction::Stop => {}
                }
            }
            if Instant::now() >= deadline {
                return Err(timed_out().into());
            }
            stage = JobStage::Submitting;
            self.systemd.submit(action, &unit).await?;
            stage = JobStage::Submitted;
            if !options.wait {
                return Ok(HostReply::Submitted(Submission {
                    number,
                    action,
                    waiting: true,
                }));
            }
            let state = self.systemd.wait_idle(&unit, duration).await?;
            let status = if action == LifecycleAction::Stop {
                ensure!(
                    state.stopped_cleanly(),
                    "{unit} did not stop cleanly: ActiveState={}, Result={}",
                    state.active,
                    state.result
                );
                let status = self.observe_service(number, GameQuery::Skip, state).await?;
                self.report_status(status)
            } else {
                self.wait_agent_ready(number, duration, Some(state)).await?
            };
            Ok(HostReply::Status(Box::new(status)))
        })
        .await
        .unwrap_or_else(|_| Err(timed_out().into()));
        result.map_err(|error| stage.classify(number, action.as_str(), error))
    }
    /// Ask the Agent to check occupancy under its room lock, then confirm service exit.
    pub async fn gentleman_shutdown(
        &self,
        number: u16,
        message: &str,
        interval: f64,
        delay: f64,
    ) -> Result<HostStatus> {
        let envelope = Envelope::new(
            Target::Room,
            Request::GentlemanShutdown {
                message: message.to_owned(),
                interval,
                delay,
            },
        )?;
        self.check_service(number, ServiceCheck::Binding)?;
        let state = self.systemd.status(&Self::unit(number)).await?;
        let action = envelope.request.method();
        // A queued restart can leave the previous Agent answering requests.
        ensure!(
            state.idle(),
            JobStage::Preparing.unconfirmed(
                number,
                action,
                &model::Error::new(ErrorCode::Busy, "room service is changing state"),
            )
        );
        let initial = if state.running() {
            self.call_agent(number, envelope).await?;
            None
        } else {
            Some(state)
        };
        let status = timeout(
            DEFAULT_LIFECYCLE_TIMEOUT,
            self.wait_for_status(number, initial, GameQuery::Skip, |status| {
                if status.service.running() {
                    return Ok(None);
                }
                ensure!(
                    status.service.stopped_cleanly(),
                    "room {number:03} did not stop cleanly"
                );
                Ok(Some(status))
            }),
        )
        .await
        .unwrap_or_else(|_| {
            Err(model::Error::new(ErrorCode::Timeout, "room service did not exit").into())
        })
        .map_err(|error| JobStage::Submitted.classify(number, action, error))?;
        Ok(self.report_status(status))
    }

    pub async fn wait_ready(&self, number: u16, duration: Duration) -> Result<HostStatus> {
        ensure!(!duration.is_zero(), "readiness timeout must be positive");
        self.check_service(number, ServiceCheck::Binding)?;
        self.wait_agent_ready(number, duration, None).await
    }

    async fn wait_agent_ready(
        &self,
        number: u16,
        duration: Duration,
        initial: Option<UnitStatus>,
    ) -> Result<HostStatus> {
        timeout(
            duration,
            self.wait_for_status(number, initial, GameQuery::Poll, |status| {
                Ok(status.ready()?.then_some(status))
            }),
        )
        .await
        .map_err(|_| {
            model::Error::new(
                ErrorCode::Timeout,
                "room Agent did not become available before timeout",
            )
        })?
    }

    async fn wait_for_status<T>(
        &self,
        number: u16,
        mut initial: Option<UnitStatus>,
        query: GameQuery,
        completed: impl Fn(HostStatus) -> Result<Option<T>>,
    ) -> Result<T> {
        loop {
            let status = match initial.take() {
                Some(service) => self.observe_service(number, query, service).await,
                None => self.observe(number, query).await,
            }
            .map_err(systemd_error)?;
            if let Some(value) = completed(status)? {
                return Ok(value);
            }
            sleep(Duration::from_millis(200)).await;
        }
    }
    pub async fn update_mods(
        &self,
        number: u16,
        restart: bool,
        notice: Option<crate::model::Countdown>,
    ) -> Result<ModUpdate> {
        self.rooms.path(number)?;
        let request = Request::UpdateMods { restart, notice };
        request.validate()?;
        let action = request.method();
        let mut stage = JobStage::Preparing;
        timeout(request.completion_timeout()?, async {
            let unit = Self::unit(number);
            let state = self.systemd.status(&unit).await?;
            if state.running() {
                state.require_startable()?;
                stage = JobStage::Submitting;
                self.call(number, request).await?;
                stage = JobStage::Submitted;
            } else {
                {
                    let mut room = self.lock_inactive(number).await?;
                    room.service.require_startable()?;
                    room.deployment()?.check_native_ports()?;
                    ModMaintenance::queue_offline(&mut room.lock, restart)?;
                }
                stage = JobStage::Submitted;
                self.reload_after_write(number).await?;
                self.systemd
                    .submit(LifecycleAction::Start, &unit)
                    .await
                    .map_err(|e| applied_error(number, "start", e))?;
            }
            self.wait_for_status(number, None, GameQuery::Poll, |status| {
                status.completed_mod_update(restart)
            })
            .await
            .map_err(|error| stage.classify(number, action, error))
        })
        .await
        .map_err(|_| {
            stage.unconfirmed(
                number,
                action,
                &model::Error::new(ErrorCode::Timeout, "Mod maintenance deadline exceeded"),
            )
        })?
    }
    pub async fn set_policy(&self, number: u16, policy: &Policy) -> Result<()> {
        policy.validate()?;
        if self.systemd.status(&Self::unit(number)).await?.running() {
            self.call(
                number,
                Request::SetPolicy {
                    policy: policy.clone(),
                },
            )
            .await?;
        } else {
            let mut room = self.lock_inactive(number).await?;
            room.check_binding()?;
            policy.save(&mut room.lock)?;
        }
        Ok(())
    }
}

#[cfg(test)]
pub(crate) use status::tests::status as test_status;
#[cfg(test)]
mod tests;
