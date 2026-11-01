//! Bounded systemctl queries and nonblocking service actions.

use std::collections::BTreeMap;
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::{Output, Stdio};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};

use crate::model::{self, ErrorCode};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LifecycleAction {
    Start,
    Stop,
    Restart,
}

impl LifecycleAction {
    pub fn as_str(self) -> &'static str {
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

    pub(super) fn idle(&self) -> bool {
        self.job_id == 0 && matches!(self.active.as_str(), "active" | "inactive" | "failed")
    }

    pub(crate) fn stopped_cleanly(&self) -> bool {
        self.job_id == 0 && self.active == "inactive" && self.result == "success"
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
            command_timeout: Duration::from_secs_f64(model::COMMAND_TIMEOUT),
        }
    }
}

struct KillGroupOnDrop<'a>(&'a mut Child);

impl Drop for KillGroupOnDrop<'_> {
    fn drop(&mut self) {
        // Tokio clears the PID after reaping the leader, when the ID can be reused.
        if let Some(pid) = self.0.id() {
            let _ = crate::process::signal_group(pid, libc::SIGKILL);
        }
    }
}

async fn read_output(child: &mut Child) -> std::io::Result<Output> {
    let out = child.stdout.as_mut().expect("stdout is piped");
    let err = child.stderr.as_mut().expect("stderr is piped");
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let (mut out_open, mut err_open) = (true, true);
    while out_open || err_open {
        tokio::select! {
            n = out.read_buf(&mut stdout), if out_open => out_open = n? != 0,
            n = err.read_buf(&mut stderr), if err_open => err_open = n? != 0,
        }
        if stdout.len() + stderr.len() > 1024 * 1024 {
            return Err(std::io::Error::other("systemd output exceeded limit"));
        }
    }
    Ok(Output {
        status: child.wait().await?,
        stdout,
        stderr,
    })
}

impl Systemd {
    async fn command(&self, arguments: &[&str]) -> Result<Output> {
        ensure!(
            !self.command_timeout.is_zero(),
            "systemd command timeout must be positive"
        );
        let mut command = Command::new(&self.executable);
        command
            .process_group(0)
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("LC_ALL", "C")
            .arg("--no-pager");
        if self.user {
            command.arg("--user");
        }
        let mut child = command.args(arguments).spawn()?;
        let group = KillGroupOnDrop(&mut child);
        let error = match timeout(self.command_timeout, read_output(group.0)).await {
            Ok(Ok(output)) => {
                if let Some(signal) = output.status.signal() {
                    return Err(model::Error::new(
                        ErrorCode::Transport,
                        format!("systemctl terminated by signal {signal}"),
                    )
                    .into());
                }
                return Ok(output);
            }
            Ok(Err(error)) => model::Error::new(ErrorCode::Transport, error.to_string()),
            Err(_) => model::Error::new(ErrorCode::Timeout, "systemd command timed out"),
        };
        drop(group);
        let _ = child.kill().await;
        Err(error.into())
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

    pub async fn reload(&self) -> Result<()> {
        self.checked(&["daemon-reload"]).await
    }

    pub(super) async fn reload_for_jobs(&self) -> model::Result<()> {
        self.reload().await.map_err(systemd_error)
    }

    pub async fn reset_failed(&self, unit: &str) -> Result<()> {
        validate_service(unit)?;
        self.checked(&["reset-failed", "--", unit]).await
    }

    pub(super) async fn submit(&self, action: LifecycleAction, unit: &str) -> Result<()> {
        validate_service(unit)?;
        self.checked(&["--no-block", action.as_str(), "--", unit])
            .await
    }

    pub async fn wait_idle(&self, unit: &str, duration: Duration) -> Result<UnitStatus> {
        ensure!(!duration.is_zero(), "systemd wait timeout must be positive");
        timeout(duration, async {
            loop {
                let state = self.status(unit).await.map_err(systemd_error)?;
                if state.idle() {
                    return Ok(state);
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{wait_for, write_executable};
    use std::fs;

    #[tokio::test]
    async fn failed_and_cancelled_commands_stop_their_descendants() {
        let short = Duration::from_millis(300);
        let long = Duration::from_secs(5);
        for (script, command_timeout, wait_timeout, expected) in [
            (
                "head -c 1048577 /dev/zero; wait",
                long,
                long,
                "systemd output exceeded limit",
            ),
            ("exit 0", short, long, "systemd command timed out"),
            (
                "wait",
                long,
                short,
                "systemd job did not finish before timeout",
            ),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let systemd = Systemd {
                executable: dir.path().join("systemctl"),
                command_timeout,
                ..Systemd::default()
            };
            write_executable(
                &systemd.executable,
                format!("#!/bin/sh\nsleep 120 &\necho \"$$ $!\" > \"$0.pids\"\n{script}\n"),
            );
            let error = systemd
                .wait_idle("test.service", wait_timeout)
                .await
                .unwrap_err();
            assert_eq!(
                error.downcast_ref::<model::Error>().unwrap().message,
                expected
            );

            let pids = fs::read_to_string(dir.path().join("systemctl.pids")).unwrap();
            let (leader, descendant) = pids.trim().split_once(' ').unwrap();
            for pid in [leader, descendant] {
                wait_for(|| match fs::read_to_string(format!("/proc/{pid}/stat")) {
                    Ok(stat) => stat.rsplit_once(')').unwrap().1.starts_with(" Z"),
                    Err(error) => error.kind() == std::io::ErrorKind::NotFound,
                })
                .await;
            }
        }
    }
}
