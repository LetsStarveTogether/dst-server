//! Bounded systemctl queries and nonblocking service actions.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use tokio::process::Command;
use tokio::time::{sleep, timeout};

use crate::model::{self, ErrorCode};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LifecycleAction {
    Start,
    Stop,
    Restart,
}

impl LifecycleAction {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Stop => "stop",
            Self::Restart => "restart",
        }
    }
}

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

    pub(super) fn require_startable(&self) -> Result<()> {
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
        self.submit(LifecycleAction::Start, unit).await
    }

    pub async fn stop(&self, unit: &str) -> Result<()> {
        self.submit(LifecycleAction::Stop, unit).await
    }

    pub async fn restart(&self, unit: &str) -> Result<()> {
        self.submit(LifecycleAction::Restart, unit).await
    }

    pub(super) async fn submit(&self, action: LifecycleAction, unit: &str) -> Result<()> {
        validate_service(unit)?;
        self.checked(&["--no-block", action.as_str(), "--", unit])
            .await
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

pub(super) fn systemd_error(error: anyhow::Error) -> model::Error {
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
