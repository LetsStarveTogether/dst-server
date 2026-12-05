//! Host lifecycle and configuration access through one room Agent and one service.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::process::Command;
use tokio::time::{Instant, sleep, timeout, timeout_at};

use crate::{
    deployment::{ContainerUnit, PortAllocation, ServiceCheck},
    files::{self, PermissionFiles, RoomLock, RoomReader},
    logs::{JournalLogs, JournalQuery, JournalResult, JournalStream, JournalUnits},
    model::{self, Envelope, ErrorCode, Request, Target},
    permissions::OfflinePermission,
    policy::{ModMaintenance, ModPhase, Policy},
    rooms::{Room, RoomStore},
    rpc::Client,
    settings::ClusterConfig,
};

mod status;

pub const DEFAULT_LIFECYCLE_TIMEOUT: Duration = Duration::from_secs(900);
pub const AGENT_SOCKET: &str = ".dst-agent.sock";

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct UnitStatus {
    pub name: String,
    pub load: String,
    pub active: String,
    pub sub: String,
    pub job_id: u32,
    pub result: String,
    pub exec_main_code: Option<i32>,
    pub exec_main_status: Option<i32>,
    pub restart: Option<String>,
    pub restart_usec: Option<String>,
    pub start_limit_interval_usec: Option<String>,
    pub start_limit_burst: Option<u32>,
    pub restart_prevent_exit_status: Option<String>,
}
impl UnitStatus {
    pub fn running(&self) -> bool {
        self.job_id != 0 || !matches!(self.active.as_str(), "inactive" | "failed")
    }

    fn require_startable(&self) -> Result<()> {
        ensure!(
            self.active != "failed",
            "{} failed ({}). Repair the room and use host restart",
            self.name,
            self.result
        );
        Ok(())
    }
}

#[derive(Clone, Debug)]
pub struct Systemd {
    pub executable: PathBuf,
    pub user: bool,
    pub command_timeout: Duration,
}
impl Default for Systemd {
    fn default() -> Self {
        Self {
            executable: "systemctl".into(),
            user: false,
            command_timeout: Duration::from_secs(30),
        }
    }
}
impl Systemd {
    async fn command(&self, arguments: &[&str]) -> Result<std::process::Output> {
        ensure!(
            !self.command_timeout.is_zero(),
            "systemd command timeout must be positive"
        );
        let mut command = Command::new(&self.executable);
        command
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("LC_ALL", "C")
            .arg("--no-pager");
        if self.user {
            command.arg("--user");
        }
        let child = command.args(arguments).spawn()?;
        let output = timeout(self.command_timeout, child.wait_with_output())
            .await
            .map_err(|_| model::Error::new(ErrorCode::Timeout, "systemd command timed out"))?
            .map_err(|error| model::Error::new(ErrorCode::Transport, error.to_string()))?;
        ensure!(
            output.stdout.len() + output.stderr.len() <= 1024 * 1024,
            "systemd output exceeded limit"
        );
        Ok(output)
    }
    async fn checked(&self, arguments: &[&str]) -> Result<()> {
        let output = self.command(arguments).await?;
        ensure!(
            output.status.success(),
            "systemd command failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        Ok(())
    }
    pub async fn status(&self, unit: &str) -> Result<UnitStatus> {
        validate_service(unit)?;
        let output = self
            .command(&[
                "show",
                "--property=Id,LoadState,ActiveState,SubState,Job,Result,ExecMainCode,ExecMainStatus,Restart,RestartUSec,StartLimitIntervalUSec,StartLimitBurst,RestartPreventExitStatus",
                "--",
                unit,
            ])
            .await?;
        let text = std::str::from_utf8(&output.stdout).context("invalid systemd output")?;
        let fields: BTreeMap<_, _> = text
            .lines()
            .filter_map(|line| line.split_once('='))
            .collect();
        ensure!(
            output.status.success() || fields.get("LoadState") == Some(&"not-found"),
            "systemd status failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        let load = fields
            .get("LoadState")
            .context("systemd omitted LoadState")?
            .to_string();
        let active = fields
            .get("ActiveState")
            .context("systemd omitted ActiveState")?
            .to_string();
        let sub = fields.get("SubState").unwrap_or(&"dead").to_string();
        let job_id = fields
            .get("Job")
            .and_then(|value| value.split_whitespace().next())
            .unwrap_or("0")
            .parse()
            .context("invalid systemd Job")?;
        Ok(UnitStatus {
            name: fields
                .get("Id")
                .copied()
                .filter(|name| !name.is_empty())
                .unwrap_or(unit)
                .into(),
            load,
            active,
            sub,
            job_id,
            result: fields.get("Result").unwrap_or(&"").to_string(),
            exec_main_code: fields.get("ExecMainCode").map(|v| v.parse()).transpose()?,
            exec_main_status: fields
                .get("ExecMainStatus")
                .map(|v| v.parse())
                .transpose()?,
            restart: fields.get("Restart").map(ToString::to_string),
            restart_usec: fields.get("RestartUSec").map(ToString::to_string),
            start_limit_interval_usec: fields
                .get("StartLimitIntervalUSec")
                .map(ToString::to_string),
            start_limit_burst: fields
                .get("StartLimitBurst")
                .map(|v| v.parse())
                .transpose()?,
            restart_prevent_exit_status: fields
                .get("RestartPreventExitStatus")
                .map(ToString::to_string),
        })
    }
    pub async fn list_units(&self, units: &[String]) -> Result<BTreeMap<String, UnitStatus>> {
        let mut result = BTreeMap::new();
        for unit in units {
            result.insert(unit.clone(), self.status(unit).await?);
        }
        Ok(result)
    }
    pub async fn reload(&self) -> Result<()> {
        self.checked(&["daemon-reload"]).await
    }
    pub(crate) async fn reload_for_jobs(&self) -> model::Result<()> {
        self.reload().await.map_err(systemd_error)
    }
    pub async fn reset_failed(&self, unit: &str) -> Result<()> {
        validate_service(unit)?;
        self.checked(&["reset-failed", "--", unit]).await
    }
    pub async fn start(&self, unit: &str) -> Result<()> {
        self.submit("start", unit).await
    }
    pub async fn stop(&self, unit: &str) -> Result<()> {
        self.submit("stop", unit).await
    }
    pub async fn restart(&self, unit: &str) -> Result<()> {
        self.submit("restart", unit).await
    }
    async fn submit(&self, action: &str, unit: &str) -> Result<()> {
        validate_service(unit)?;
        self.checked(&["--no-block", action, "--", unit]).await
    }
    pub async fn wait_idle(
        &self,
        units: &[String],
        duration: Duration,
    ) -> Result<BTreeMap<String, UnitStatus>> {
        ensure!(!duration.is_zero(), "systemd wait timeout must be positive");
        timeout(duration, async {
            loop {
                let states = self.list_units(units).await.map_err(systemd_error)?;
                if states.values().all(|state| {
                    state.job_id == 0
                        && !matches!(
                            state.active.as_str(),
                            "activating" | "deactivating" | "reloading"
                        )
                }) {
                    return Ok(states);
                }
                sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .map_err(|_| {
            model::Error::new(
                ErrorCode::Timeout,
                "systemd job did not finish before timeout",
            )
        })?
    }
}
fn systemd_error(error: anyhow::Error) -> model::Error {
    error
        .downcast::<model::Error>()
        .unwrap_or_else(|error| model::Error::new(ErrorCode::Transport, error.to_string()))
}
fn validate_service(unit: &str) -> Result<()> {
    ensure!(
        unit.ends_with(".service")
            && !unit.starts_with('-')
            && unit
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"._:@\\-".contains(&byte)),
        "invalid systemd service name"
    );
    Ok(())
}

pub(crate) fn applied_error(
    number: u16,
    stage: &str,
    cause: impl std::fmt::Display,
) -> anyhow::Error {
    crate::model::Error::new(
        crate::model::ErrorCode::PartialFailure,
        format!("room {number:03} change was applied, {stage} failed: {cause}"),
    )
    .with_details(json!({"number":number, "applied":true, "stage":stage}))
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
            && matches!(cause.code, ErrorCode::Timeout | ErrorCode::Transport)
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
        let mut details = json!({"number":number,"action":action,"stage":stage});
        if let Some(submitted) = submitted {
            details["submitted"] = submitted.into();
        }
        model::Error::new(
            code,
            format!("room {number:03} {action} {message}: {cause}"),
        )
        .with_details(details)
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
        Ok(Client::connect(self.rooms.path(number)?.join(AGENT_SOCKET)).await?)
    }
    pub async fn call(&self, number: u16, request: Request) -> Result<Value> {
        request.validate()?;
        if let Some(permission) = OfflinePermission::from_request(&request)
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
        self.call_agent(number, request).await
    }

    async fn call_agent(&self, number: u16, request: Request) -> Result<Value> {
        let client = self.connect_agent(number).await?;
        let result = client.call(Envelope::new(Target::Room, request)?).await;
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
        let mut configuration = self.call(number, Request::ReadConfiguration {}).await?;
        let mut room = Room::new(
            number,
            ClusterConfig::from_value(configuration["cluster"].take())?,
        )?;
        room.policy = serde_json::from_value(
            configuration
                .get_mut("policy")
                .context("missing configuration.policy")?
                .take(),
        )
        .context("invalid configuration.policy")?;
        room.template = serde_json::from_value(configuration["template"].take())?;
        unit.check_ports(crate::deployment::configured_ports(&room.cluster)?)?;
        room.deployment = unit.options.clone();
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
    pub async fn diagnose(&self, number: u16) -> Result<Value> {
        let mut status = self.status(number, true).await?;
        let query = JournalQuery {
            limit: Some(50),
            ..Default::default()
        };
        match self.journal(&[number], &query).await {
            Ok(logs) => status["logs"] = serde_json::to_value(logs)?,
            Err(error) => status["logs_error"] = Value::String(error.to_string()),
        }
        Ok(status)
    }
    pub async fn create(&self, definition: &Room) -> Result<Room> {
        definition.validate()?;
        self.create_files(definition, &BTreeSet::new()).await?;
        self.reload_after_write(definition.number).await?;
        self.rooms
            .load(definition.number)
            .map_err(|e| applied_error(definition.number, "readback", e))
    }
    pub(crate) async fn create_files(
        &self,
        definition: &Room,
        batch_ports: &BTreeSet<u16>,
    ) -> Result<()> {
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
        let room = self.lock_inactive(number).await?;
        let unit = room.deployment()?;
        let definition =
            Room::read(number, &room.lock, unit.options.clone())?.edited(changes, unset)?;
        let explicit_ports = changes
            .iter()
            .map(|(path, _)| path)
            .chain(unset)
            .any(|path| {
                matches!(path.as_str(), "/deployment" | "/deployment/ports")
                    || path.starts_with("/deployment/ports/")
            });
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
        self.call_agent(number, Request::EditConfiguration { changes, unset })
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
    pub async fn start(&self, number: u16, wait: bool, duration: Duration) -> Result<Value> {
        let reload = self.systemd.reload_for_jobs();
        self.transition(number, "start", wait, duration, reload)
            .await
    }
    pub async fn stop(&self, number: u16, wait: bool, duration: Duration) -> Result<Value> {
        self.transition(number, "stop", wait, duration, async { Ok(()) })
            .await
    }
    pub async fn restart(&self, number: u16, wait: bool, duration: Duration) -> Result<Value> {
        let reload = self.systemd.reload_for_jobs();
        self.transition(number, "restart", wait, duration, reload)
            .await
    }
    pub(crate) async fn transition(
        &self,
        number: u16,
        action: &str,
        wait: bool,
        duration: Duration,
        reload: impl Future<Output = model::Result<()>>,
    ) -> Result<Value> {
        self.rooms.path(number)?;
        ensure!(!duration.is_zero(), "lifecycle timeout must be positive");
        let deadline = Instant::now()
            .checked_add(duration)
            .context("lifecycle timeout is out of range")?;
        let mut stage = JobStage::Preparing;
        let timed_out = || model::Error::new(ErrorCode::Timeout, "lifecycle deadline exceeded");
        let result = timeout_at(deadline, async {
            let unit = Self::unit(number);
            if action == "stop" {
                self.check_service(number, ServiceCheck::Stop)?;
            } else {
                self.managed_unit(number)?.check_native_ports()?;
                reload.await?;
                let state = self.systemd.status(&unit).await?;
                if action == "start" {
                    state.require_startable()?;
                } else if state.active == "failed" {
                    self.systemd.reset_failed(&unit).await?;
                }
            }
            if Instant::now() >= deadline {
                return Err(timed_out().into());
            }
            stage = JobStage::Submitting;
            self.systemd.submit(action, &unit).await?;
            stage = JobStage::Submitted;
            if !wait {
                return Ok(json!({"number":number,"action":action,"waiting":true}));
            }
            let mut states = self
                .systemd
                .wait_idle(std::slice::from_ref(&unit), duration)
                .await?;
            let state = states.remove(&unit).expect("one requested service");
            if action == "stop" {
                ensure!(
                    state.active == "inactive" && state.result == "success",
                    "{unit} did not stop cleanly: ActiveState={}, Result={}",
                    state.active,
                    state.result
                );
                let status = self.observe_service(number, false, state).await?;
                return Ok(self.report_status(status));
            }
            self.wait_agent_ready(number, duration, Some(state)).await
        })
        .await
        .unwrap_or_else(|_| Err(timed_out().into()));
        result.map_err(|error| stage.classify(number, action, error))
    }
    pub async fn wait_ready(&self, number: u16, duration: Duration) -> Result<Value> {
        ensure!(!duration.is_zero(), "readiness timeout must be positive");
        self.check_service(number, ServiceCheck::Binding)?;
        self.wait_agent_ready(number, duration, None).await
    }

    async fn wait_agent_ready(
        &self,
        number: u16,
        duration: Duration,
        initial: Option<UnitStatus>,
    ) -> Result<Value> {
        timeout(
            duration,
            self.wait_for_status(number, initial, |status| {
                Ok(status.ready()?.then(|| status.report()))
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

    async fn wait_for_status(
        &self,
        number: u16,
        mut initial: Option<UnitStatus>,
        completed: impl Fn(&status::HostStatus) -> Result<Option<Value>>,
    ) -> Result<Value> {
        loop {
            let status = match initial.take() {
                Some(service) => self.observe_service(number, true, service).await,
                None => self.observe(number, true).await,
            }
            .map_err(systemd_error)?;
            if let Some(value) = completed(&status)? {
                return Ok(value);
            }
            sleep(Duration::from_millis(200)).await;
        }
    }
    pub async fn announce(
        &self,
        number: u16,
        message: String,
        count: u64,
        interval: f64,
    ) -> Result<Value> {
        self.call(
            number,
            Request::Announce {
                message,
                count,
                interval,
            },
        )
        .await
    }
    pub async fn update_mods(
        &self,
        number: u16,
        restart: bool,
        notice: Option<crate::model::Countdown>,
    ) -> Result<Value> {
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
                    .start(&unit)
                    .await
                    .map_err(|e| applied_error(number, "start", e))?;
            }
            self.wait_for_status(number, None, |status| status.completed_mod_update(restart))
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
                    policy: serde_json::to_value(policy)?,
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
mod tests;
