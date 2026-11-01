//! Observe the service and room once per poll. Only public results need the combined JSON view.
use super::*;
use crate::{
    model::Phase,
    status::{ControlStatus, GameStatus},
};
use anyhow::bail;
use serde::{Serialize, Serializer, ser::SerializeStruct};
use std::collections::BTreeMap;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum GameQuery {
    Skip,
    Report,
    Poll,
}

#[derive(Debug)]
pub struct HostStatus {
    pub number: u16,
    pub service: UnitStatus,
    pub saved: Option<ControlStatus>,
    pub game: Option<GameStatus>,
    pub configuration_error: Option<String>,
    pub error: Option<String>,
}

impl Serialize for HostStatus {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let control = self.control();
        let units = BTreeMap::from([(Host::unit(self.number), &self.service)]);
        let mut status = serializer.serialize_struct("HostStatus", 15)?;
        status.serialize_field("number", &self.number)?;
        status.serialize_field("desired", &control.map(|c| c.schedule.open))?;
        status.serialize_field("running", &self.service.running())?;
        status.serialize_field("load", &self.service.load)?;
        status.serialize_field("active", &self.service.active)?;
        status.serialize_field("sub", &self.service.sub)?;
        status.serialize_field("job_id", &self.service.job_id)?;
        status.serialize_field("units", &units)?;
        status.serialize_field("game", &self.game)?;
        status.serialize_field("policy", &control.map(|c| &c.policy))?;
        status.serialize_field("schedule", &control.map(|c| &c.schedule))?;
        status.serialize_field("maintenance", &control.map(|c| &c.maintenance))?;
        status.serialize_field("recovery", &control.map(|c| &c.recovery))?;
        status.serialize_field(
            "error",
            &self.configuration_error.as_ref().or(self.error.as_ref()),
        )?;
        status.serialize_field("configuration_error", &self.configuration_error)?;
        status.end()
    }
}

#[derive(Debug, Serialize)]
pub struct Diagnosis {
    #[serde(flatten)]
    pub status: HostStatus,
    #[serde(flatten, serialize_with = "serialize_logs")]
    pub logs: Result<JournalResult, String>,
}

fn serialize_logs<S: Serializer>(
    logs: &Result<JournalResult, String>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut report = serializer.serialize_struct("Logs", 1)?;
    match logs {
        Ok(logs) => report.serialize_field("logs", logs)?,
        Err(error) => report.serialize_field("logs_error", error)?,
    }
    report.end()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ModUpdate {
    pub restarted: bool,
    pub verification_pending: bool,
}

impl Host {
    pub async fn status(&self, number: u16, game: bool) -> Result<HostStatus> {
        if !self.is_managed(number)? {
            return Err(self.missing_unit(number).into());
        }
        let query = if game {
            GameQuery::Report
        } else {
            GameQuery::Skip
        };
        let status = self.observe(number, query).await.map_err(systemd_error)?;
        Ok(self.report_status(status))
    }

    pub(super) fn report_status(&self, mut status: HostStatus) -> HostStatus {
        match self.managed_unit(status.number) {
            Err(error) => status.configuration_error = Some(error.to_string()),
            Ok(unit) => {
                if let Err(error) = unit.check_native_ports() {
                    status.configuration_error =
                        Some(format!("{}: {error:#}", unit.cluster.display()));
                }
            }
        }
        status
    }

    pub(super) async fn observe(&self, number: u16, query: GameQuery) -> Result<HostStatus> {
        let unit = Self::unit(number);
        let service = self.systemd.status(&unit).await?;
        let status = self.observe_service(number, query, service).await?;
        if !status.service.running() && status.configuration_error.is_some() {
            let current = self.systemd.status(&unit).await?;
            if current.running() {
                return self.observe_service(number, query, current).await;
            }
        }
        Ok(status)
    }

    async fn game_status(&self, number: u16) -> Result<GameStatus> {
        let client = self.connect_agent(number).await?;
        let result = client.get_status().await;
        let _ = client.close().await;
        Ok(result?)
    }

    pub(super) async fn observe_service(
        &self,
        number: u16,
        query: GameQuery,
        service: UnitStatus,
    ) -> Result<HostStatus> {
        let directory = self.rooms.path(number)?;
        let unit = Self::unit(number);
        let mut status = HostStatus {
            number,
            service,
            saved: None,
            game: None,
            configuration_error: None,
            error: None,
        };
        // A queued restart can leave the previous Agent answering requests.
        if query == GameQuery::Poll && !status.service.idle() {
            return Ok(status);
        }
        if !status.service.running() {
            let diagnostic = |error: anyhow::Error, fallback: String| {
                error
                    .downcast_ref::<crate::settings::NativeFileIssue>()
                    .map_or(fallback, |issue| {
                        format!(
                            "{}: {}",
                            directory.join(&issue.path).display(),
                            issue.message
                        )
                    })
            };
            let saved = (|| -> Result<ControlStatus> {
                let reader = RoomReader::open(&directory)?;
                let state = reader.read_state()?;
                let configuration = crate::rooms::saved_template(&state)
                    .and_then(|_| ClusterConfig::check_native_files(&reader));
                if let Err(error) = configuration {
                    status.configuration_error = Some(diagnostic(
                        error,
                        format!(
                            "room configuration could not be loaded from {}",
                            directory.display()
                        ),
                    ));
                }
                ControlStatus::from_document(&state, chrono::Utc::now())
            })();
            match saved {
                Ok(control) => status.saved = Some(control),
                Err(error) if status.configuration_error.is_none() => {
                    status.configuration_error = Some(diagnostic(
                        error,
                        format!(
                            "room control state could not be loaded from {}",
                            directory.join(crate::files::STATE_FILE).display()
                        ),
                    ));
                }
                Err(_) => {}
            }
        }
        if query != GameQuery::Skip && status.service.running() {
            match timeout(Duration::from_secs(5), self.game_status(number)).await {
                Ok(Ok(game)) => status.game = Some(game),
                Ok(Err(error))
                    if query == GameQuery::Poll
                        && error
                            .downcast_ref::<model::Error>()
                            .is_some_and(|e| e.code == ErrorCode::Protocol) =>
                {
                    return Err(error);
                }
                Ok(Err(error)) => status.error = Some(error.to_string()),
                Err(_) => status.error = Some("Agent status timed out".into()),
            }
        } else if let Some(control) = &status.saved {
            if let Some(reason) = control.recovery.closed {
                status.error = Some(format!(
                    "room recovery is exhausted or unsafe: {}",
                    json!(reason)
                ));
            } else if control.maintenance.phase == ModPhase::Failed {
                status.error = Some("Mod maintenance exhausted three attempts".into());
            }
        }
        if !directory.is_dir() {
            status.configuration_error = Some(format!(
                "room directory is missing: {}",
                directory.display()
            ));
        }
        if status.service.active == "failed" {
            let service = &status.service;
            let exit = match (service.exec_main_code, service.exec_main_status) {
                (Some(1), Some(code)) => format!(", exit status {code}"),
                (Some(2 | 3), Some(signal)) => format!(", signal {signal}"),
                _ => String::new(),
            };
            status.error = Some(format!("{unit}: {}{exit}", service.result));
        }
        Ok(status)
    }
}

impl HostStatus {
    pub fn control(&self) -> Option<&ControlStatus> {
        self.game
            .as_ref()
            .map(|game| &game.agent.control)
            .or(self.saved.as_ref())
    }

    fn check_failures(&self) -> Result<()> {
        ensure!(
            self.service.active != "failed",
            "{}",
            self.error.as_deref().unwrap_or("room service failed")
        );
        ensure!(
            self.control()
                .is_none_or(|c| c.maintenance.phase != ModPhase::Failed),
            "Mod maintenance exhausted three attempts"
        );
        Ok(())
    }

    pub(crate) fn ready(&self) -> Result<bool> {
        if !self.service.idle() {
            return Ok(false);
        }
        if let Some(error) = &self.configuration_error {
            bail!("{error}");
        }
        self.check_failures()?;
        if let Some(reason) = self.control().and_then(|c| c.recovery.closed) {
            bail!("room recovery is exhausted or unsafe: {}", json!(reason));
        }
        ensure!(
            self.service.active == "active",
            "room Agent service is stopped"
        );
        let Some(game) = &self.game else {
            return Ok(false);
        };
        ensure!(
            game.room.phase != Phase::Failed,
            "room games failed to start"
        );
        Ok(game.ready_for_schedule())
    }

    pub(super) fn completed_mod_update(&self, restart: bool) -> Result<Option<ModUpdate>> {
        if !self.service.idle() {
            return Ok(None);
        }
        self.check_failures()?;
        if let Some(error) = &self.configuration_error {
            let cause = model::Error::new(ErrorCode::Invalid, error);
            return Err(JobStage::Submitted
                .unconfirmed(self.number, "update_mods", &cause)
                .into());
        }
        let Some(control) = self.control() else {
            return Ok(None);
        };
        let running = self.service.active == "active";
        let pending = match control.maintenance.phase {
            ModPhase::Idle => false,
            ModPhase::Verifying => true,
            ModPhase::Pending | ModPhase::Retry { .. } if !running => {
                bail!("room Agent service stopped during Mod maintenance");
            }
            _ => return Ok(None),
        };
        if restart && control.schedule.open {
            if let Some(reason) = control.recovery.closed {
                bail!(
                    "room recovery remains closed after Mod maintenance: {}",
                    json!(reason)
                );
            }
            if pending && running {
                return Ok(None);
            }
        }
        let restarted = if running {
            if !restart
                || !self
                    .game
                    .as_ref()
                    .is_some_and(GameStatus::ready_for_schedule)
            {
                return Ok(None);
            }
            control.schedule.open
        } else {
            ensure!(!restart, "room Agent service stopped after Mod maintenance");
            false
        };
        Ok(Some(ModUpdate {
            restarted,
            verification_pending: pending,
        }))
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::{
        model::{Readiness, RoomStatus, ShardStatus},
        recovery::ClosedReason,
        status::AgentStatus,
    };

    pub(crate) fn status(
        maintenance: ModPhase,
        open: bool,
        agent: bool,
        games: bool,
        closed: bool,
    ) -> HostStatus {
        let mut control =
            ControlStatus::from_document(&Default::default(), chrono::Utc::now()).unwrap();
        control.schedule.open = open;
        control.maintenance.phase = maintenance;
        control.recovery.closed = closed.then_some(ClosedReason::UnknownFailure);
        let phase = if games {
            Phase::Running
        } else {
            Phase::Stopped
        };
        let mut status = HostStatus {
            number: 1,
            service: UnitStatus {
                active: if agent { "active" } else { "inactive" }.into(),
                ..Default::default()
            },
            game: None,
            saved: None,
            configuration_error: None,
            error: None,
        };
        if agent {
            let shard = ShardStatus {
                name: "Master".into(),
                is_master: true,
                phase,
                pid: None,
                identity: None,
                readiness: Readiness {
                    process_running: games,
                    world_loaded: games,
                    control_ready: games,
                    ..Default::default()
                },
                error: None,
            };
            status.game = Some(GameStatus {
                room: RoomStatus {
                    phase,
                    master: shard.name.clone(),
                    shards: vec![shard],
                    operations: Default::default(),
                    error: None,
                },
                agent: AgentStatus {
                    control,
                    ready: true,
                    requires_container_restart: false,
                    error: None,
                    mod_check: Default::default(),
                    telemetry: Default::default(),
                },
            });
        } else {
            status.saved = Some(control);
        }
        status
    }

    #[test]
    fn a_ready_agent_cannot_confirm_a_restart_until_systemd_finishes() {
        let mut status = status(ModPhase::Idle, true, true, true, false);
        for (active, job_id, ready) in [
            ("active", 1, false),
            ("deactivating", 0, false),
            ("inactive", 1, false),
            ("activating", 0, false),
            ("reloading", 0, false),
            ("active", 0, true),
        ] {
            status.service.active = active.into();
            status.service.job_id = job_id;
            assert!(status.service.running());
            assert_eq!(status.ready().unwrap(), ready);
            assert_eq!(status.completed_mod_update(true).unwrap().is_some(), ready);
        }
    }

    #[test]
    fn mod_update_completion_requires_requested_game_state_and_verification() {
        use ModPhase::{Idle, Updating, Verifying};
        for (phase, restart, open, agent, games, expected) in [
            (Idle, false, true, false, false, Some((false, false))),
            (Verifying, false, true, false, false, Some((false, true))),
            (Idle, true, true, true, true, Some((true, false))),
            (Verifying, true, true, true, true, None),
            (Verifying, true, false, true, true, None),
            (Verifying, true, false, true, false, Some((false, true))),
            (Idle, true, false, true, false, Some((false, false))),
            (Verifying, false, false, true, false, None),
            (Updating, false, false, false, false, None),
        ] {
            let status = status(phase, open, agent, games, false);
            assert_eq!(
                status.completed_mod_update(restart).unwrap(),
                expected.map(|(restarted, verification_pending)| ModUpdate {
                    restarted,
                    verification_pending,
                })
            );
        }
    }

    #[test]
    fn unfinished_mod_updates_require_a_running_or_starting_agent() {
        for phase in [
            ModPhase::Pending,
            ModPhase::Retry {
                not_before: chrono::Utc::now(),
            },
            ModPhase::Verifying,
        ] {
            let mut status = status(phase, true, false, false, false);
            let error = status.completed_mod_update(true).unwrap_err();
            assert!(error.to_string().contains("service stopped"));
            status.service.job_id = 1;
            assert!(status.completed_mod_update(true).unwrap().is_none());
            status.service.job_id = 0;
            status.service.active = "activating".into();
            status.service.sub = "auto-restart".into();
            assert!(status.completed_mod_update(true).unwrap().is_none());
        }
    }

    #[test]
    fn completed_maintenance_reports_closed_recovery_before_waiting_for_verification() {
        for phase in [
            ModPhase::Idle,
            ModPhase::Verifying,
            ModPhase::Updating,
            ModPhase::Retry {
                not_before: chrono::Utc::now(),
            },
        ] {
            for restart in [false, true] {
                for open in [false, true] {
                    let result = status(phase.clone(), open, true, false, true)
                        .completed_mod_update(restart);
                    let closed =
                        matches!(phase, ModPhase::Idle | ModPhase::Verifying) && restart && open;
                    assert_eq!(
                        result.is_err(),
                        closed,
                        "{phase:?} restart={restart} open={open}"
                    );
                    if closed {
                        assert!(result.unwrap_err().to_string().contains("unknown_failure"));
                        let stopped = status(phase.clone(), open, false, false, true);
                        let error = stopped.completed_mod_update(restart).unwrap_err();
                        assert!(error.to_string().contains("unknown_failure"));
                    }
                }
            }
        }
    }
}
