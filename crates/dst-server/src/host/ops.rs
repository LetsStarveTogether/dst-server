//! Shared host operations for the CLI and Python SDK.

use std::{
    collections::BTreeSet,
    future::{pending, ready},
    sync::atomic::AtomicBool,
    time::Duration,
};

use anyhow::{Result, ensure};
use serde::{Deserialize, Deserializer, Serialize, de};
use serde_json::{Map, Value};
use tokio::{sync::OnceCell, time::Instant};

use super::{
    BatchOptions, DEFAULT_LIFECYCLE_TIMEOUT, Diagnosis, Host, HostStatus, LifecycleAction,
    ModUpdate, RoomOutcome, applied_error, batch::Batch,
};
use crate::{
    model::{self, Countdown, Envelope, Request, Target, positive_duration},
    policy::Policy,
    room::RoomReply,
    rooms::{Room, RoomInfo, online_field},
};

fn yes() -> bool {
    true
}
fn timeout() -> f64 {
    DEFAULT_LIFECYCLE_TIMEOUT.as_secs_f64()
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, clap::Args)]
#[serde(deny_unknown_fields)]
pub struct LifecycleOptions {
    #[arg(long = "no-wait", action = clap::ArgAction::SetFalse)]
    #[serde(default = "yes")]
    pub wait: bool,
    #[arg(long, default_value_t = timeout())]
    #[serde(default = "timeout")]
    pub timeout: f64,
}

// Serde's internal tag buffer rejects integers wider than 64 bits. Decode the
// same variants with an external tag so Request and Countdown see the original numbers.
macro_rules! host_operations {
    ($($variants:tt)*) => {
        #[derive(Clone, Serialize)]
        #[serde(tag = "operation", rename_all = "snake_case")]
        pub enum HostOperation { $($variants)* }

        #[derive(Deserialize)]
        #[serde(remote = "HostOperation", rename_all = "snake_case", deny_unknown_fields)]
        enum TaggedOperation { $($variants)* }
    };
}

host_operations! {
    Status {
        #[serde(default = "yes")]
        game: bool,
    },
    PublicInfo {
        address: Option<String>,
    },
    Diagnose,
    Start(LifecycleOptions),
    Stop(LifecycleOptions),
    GentlemanShutdown {
        #[serde(default = "model::gentleman_message")]
        message: String,
        #[serde(default = "model::gentleman_interval")]
        interval: f64,
        #[serde(default = "model::gentleman_delay")]
        delay: f64,
    },
    Restart(LifecycleOptions),
    WaitReady {
        #[serde(default = "timeout")]
        timeout: f64,
    },
    UpdateMods {
        #[serde(default)]
        restart: bool,
        #[serde(default)]
        notice: Option<Countdown>,
    },
    SetPolicy {
        policy: Policy,
    },
    Edit {
        #[serde(default, serialize_with = "model::serialize_changes")]
        changes: Vec<(String, Value)>,
        #[serde(default)]
        unset: Vec<String>,
    },
    Call {
        request: Request,
    },
}

impl std::fmt::Debug for HostOperation {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        serde_json::json!(self).fmt(formatter)
    }
}

impl<'de> Deserialize<'de> for HostOperation {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Operation;
        impl<'de> de::Visitor<'de> for Operation {
            type Value = HostOperation;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a host operation object")
            }

            fn visit_map<A: de::MapAccess<'de>>(
                self,
                mut input: A,
            ) -> Result<Self::Value, A::Error> {
                let mut fields = Map::new();
                while let Some((key, value)) = input.next_entry()? {
                    if fields.insert(key, value).is_some() {
                        return Err(de::Error::custom("duplicate host operation field"));
                    }
                }
                let Some(Value::String(name)) = fields.remove("operation") else {
                    return Err(de::Error::custom("expected a host operation name"));
                };
                if name == "diagnose" && fields.is_empty() {
                    return Ok(HostOperation::Diagnose);
                }
                let tagged = Map::from_iter([(name, Value::Object(fields))]);
                TaggedOperation::deserialize(Value::Object(tagged)).map_err(de::Error::custom)
            }
        }
        deserializer.deserialize_map(Operation)
    }
}

impl HostOperation {
    /// Shut empty rooms down immediately and give occupied rooms two minutes' notice.
    pub fn gentleman_shutdown() -> Self {
        Self::GentlemanShutdown {
            message: model::gentleman_message(),
            interval: model::gentleman_interval(),
            delay: model::gentleman_delay(),
        }
    }

    pub fn mutating(&self) -> bool {
        match self {
            Self::Status { .. }
            | Self::PublicInfo { .. }
            | Self::Diagnose
            | Self::WaitReady { .. } => false,
            Self::Call { request } => request.mutating(),
            _ => true,
        }
    }

    pub(crate) fn agent_request(&self) -> Option<Request> {
        match self {
            Self::GentlemanShutdown {
                message,
                interval,
                delay,
            } => Some(Request::GentlemanShutdown {
                message: message.clone(),
                interval: *interval,
                delay: *delay,
            }),
            Self::UpdateMods { restart, notice } => Some(Request::UpdateMods {
                restart: *restart,
                notice: notice.clone(),
            }),
            Self::SetPolicy { policy } => Some(Request::SetPolicy {
                policy: policy.clone(),
            }),
            Self::Edit { changes, unset } => {
                let mut paths = changes.iter().map(|(path, _)| path).chain(unset);
                let online =
                    paths.all(|path| jsonptr::Pointer::parse(path).is_ok_and(online_field));
                online.then(|| Request::EditConfiguration {
                    changes: changes.clone(),
                    unset: unset.clone(),
                })
            }
            Self::Call { request } => Some(request.clone()),
            _ => None,
        }
    }

    pub fn validate(&self) -> Result<()> {
        match self {
            Self::PublicInfo {
                address: Some(host),
            } => crate::configuration::validate_host(host)?,
            Self::Start(LifecycleOptions { timeout, .. })
            | Self::Stop(LifecycleOptions { timeout, .. })
            | Self::Restart(LifecycleOptions { timeout, .. })
            | Self::WaitReady { timeout } => {
                positive_duration("timeout", *timeout)?;
            }
            Self::Edit { changes, unset } => super::validate_edits(changes, unset)?,
            _ => {}
        }
        if let Some(request) = self.agent_request() {
            // The same request can reach an online Agent on any selected room.
            crate::rpc::codec::encode_envelope(&Envelope {
                target: Target::Room,
                request,
                timeout: None,
            })?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Submission {
    pub number: u16,
    pub action: LifecycleAction,
    pub waiting: bool,
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum HostReply {
    Status(Box<HostStatus>),
    PublicInfo(RoomInfo),
    Submitted(Submission),
    Mods(ModUpdate),
    Done,
    Call(RoomReply),
    Diagnosis(Box<Diagnosis>),
}

impl Host {
    pub async fn operate(&self, number: u16, operation: &HostOperation) -> Result<HostReply> {
        self.operate_tracked(number, operation, &OnceCell::new(), &AtomicBool::default())
            .await
    }

    pub async fn operate_tracked(
        &self,
        number: u16,
        operation: &HostOperation,
        reload: &OnceCell<model::Result<()>>,
        submitted: &AtomicBool,
    ) -> Result<HostReply> {
        operation.validate()?;
        self.rooms.path(number)?;
        self.dispatch(number, operation, reload, submitted).await
    }

    pub(crate) async fn dispatch(
        &self,
        number: u16,
        operation: &HostOperation,
        reload: &OnceCell<model::Result<()>>,
        submitted: &AtomicBool,
    ) -> Result<HostReply> {
        // A batch reloads once per node, only after a room passes start checks.
        let reload = async {
            reload
                .get_or_init(|| self.systemd.reload_for_jobs())
                .await
                .clone()
        };
        let transition =
            |action, options| self.transition(number, action, options, reload, submitted);
        Ok(match operation {
            HostOperation::Status { game } => {
                HostReply::Status(Box::new(self.status(number, *game).await?))
            }
            HostOperation::PublicInfo { address } => {
                HostReply::PublicInfo(self.load(number).await?.public_info(address.as_deref())?)
            }
            HostOperation::Diagnose => HostReply::Diagnosis(Box::new(self.diagnose(number).await?)),
            HostOperation::Start(options) => transition(LifecycleAction::Start, *options).await?,
            HostOperation::Stop(options) => transition(LifecycleAction::Stop, *options).await?,
            HostOperation::Restart(options) => {
                transition(LifecycleAction::Restart, *options).await?
            }
            HostOperation::GentlemanShutdown {
                message,
                interval,
                delay,
            } => HostReply::Status(Box::new(
                self.gentleman_shutdown_tracked(number, message, *interval, *delay, submitted)
                    .await?,
            )),
            HostOperation::WaitReady { timeout } => HostReply::Status(Box::new(
                self.wait_ready(number, Duration::from_secs_f64(*timeout))
                    .await?,
            )),
            HostOperation::UpdateMods { restart, notice } => HostReply::Mods(
                self.update_mods_tracked(number, *restart, notice.clone(), submitted)
                    .await?,
            ),
            HostOperation::SetPolicy { policy } => {
                self.set_policy(number, policy).await?;
                HostReply::Done
            }
            HostOperation::Edit { changes, unset } => {
                self.edit_fields_tracked(number, changes, unset, submitted)
                    .await?;
                HostReply::Done
            }
            HostOperation::Call { request } => {
                HostReply::Call(self.call(number, request.clone()).await?)
            }
        })
    }

    fn validate_batch(&self, numbers: impl ExactSizeIterator<Item = u16>) -> Result<BTreeSet<u16>> {
        ensure!(numbers.len() <= 1024, "at most 1024 rooms are allowed");
        let mut unique = BTreeSet::new();
        for number in numbers {
            self.rooms.path(number)?;
            ensure!(unique.insert(number), "duplicate room number {number}");
        }
        Ok(unique)
    }

    pub async fn list(&self) -> Result<Vec<RoomOutcome>> {
        self.batch_matching(
            None,
            &HostOperation::Status { game: false },
            None,
            BatchOptions::default(),
            pending(),
        )
        .await
    }

    pub async fn batch(
        &self,
        numbers: &[u16],
        operation: &HostOperation,
    ) -> Result<Vec<RoomOutcome>> {
        self.batch_with(numbers, operation, BatchOptions::default())
            .await
    }

    pub async fn batch_with(
        &self,
        numbers: &[u16],
        operation: &HostOperation,
        options: BatchOptions,
    ) -> Result<Vec<RoomOutcome>> {
        self.batch_matching(Some(numbers), operation, None, options, pending())
            .await
    }

    pub(crate) async fn batch_matching(
        &self,
        numbers: Option<&[u16]>,
        operation: &HostOperation,
        template: Option<&str>,
        options: BatchOptions,
        cancel: impl Future<Output = ()>,
    ) -> Result<Vec<RoomOutcome>> {
        let batch = Batch::new(Instant::now(), options, operation.mutating())?;
        operation.validate()?;
        let managed;
        let numbers = match numbers {
            Some(numbers) => numbers,
            None => {
                managed = self.managed_numbers()?;
                &managed
            }
        };
        self.validate_batch(numbers.iter().copied())?;
        let selected = numbers.iter().copied().filter_map(|number| {
            if let Some(template) = template {
                match self.rooms.template(number) {
                    Ok(saved) if saved.as_deref() != Some(template) => return None,
                    Err(error) => return Some((number, ready(Err(error)))),
                    Ok(_) => {}
                }
            }
            Some((number, ready(Ok(number))))
        });
        let reload = &OnceCell::new();
        Ok(batch
            .run(
                selected,
                cancel,
                matches!(operation, HostOperation::Edit { .. }),
                |target, submitted| async move {
                    Ok(self
                        .dispatch(target?, operation, reload, &submitted)
                        .await?)
                },
            )
            .await)
    }

    pub async fn provision(&self, definitions: &[Room]) -> Result<Vec<RoomOutcome<Room>>> {
        self.provision_with(definitions, BatchOptions::default())
            .await
    }

    pub async fn provision_with(
        &self,
        definitions: &[Room],
        options: BatchOptions,
    ) -> Result<Vec<RoomOutcome<Room>>> {
        self.provision_cancellable(definitions, options, pending())
            .await
    }

    pub async fn provision_cancellable(
        &self,
        definitions: &[Room],
        options: BatchOptions,
        cancel: impl Future<Output = ()>,
    ) -> Result<Vec<RoomOutcome<Room>>> {
        let batch = Batch::new(Instant::now(), options, true)?;
        let (_, ports) = self.validate_provision(definitions)?;
        Ok(self
            .provision_validated(definitions, &ports, batch, cancel)
            .await)
    }

    pub(crate) fn validate_provision(
        &self,
        definitions: &[Room],
    ) -> Result<(BTreeSet<u16>, BTreeSet<u16>)> {
        let numbers = self.validate_batch(definitions.iter().map(|room| room.number))?;
        let ports = super::PortAllocation::batch_ports(definitions, &self.port_pool)?;
        Ok((numbers, ports))
    }

    pub(crate) async fn provision_validated(
        &self,
        definitions: &[Room],
        ports: &BTreeSet<u16>,
        batch: Batch,
        cancel: impl Future<Output = ()>,
    ) -> Vec<RoomOutcome<Room>> {
        let rows = batch
            .run(
                definitions.iter().map(|room| (room.number, ready(room))),
                cancel,
                false,
                |definition, _| async move { Ok(self.create_files(definition, ports).await?) },
            )
            .await;

        // Once a Quadlet is published, cancellation must not skip the shared reload.
        let reload = if rows.iter().any(|row| row.submitted == Some(true)) {
            self.systemd.reload().await
        } else {
            Ok(())
        };
        rows.into_iter()
            .map(|row| {
                let number = row.number;
                row.and_then(|()| {
                    let saved = self.rooms.load(number);
                    if let Err(error) = &reload {
                        return Err(applied_error(number, "daemon_reload", error).into());
                    }
                    saved.map_err(|error| applied_error(number, "readback", error).into())
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::ErrorCode;
    use serde_json::json;
    use std::fs;

    #[test]
    fn lifecycle_json_keeps_flat_options_and_defaults() {
        for action in ["start", "stop", "restart"] {
            let operation: HostOperation =
                serde_json::from_value(json!({"operation":action})).unwrap();
            assert_eq!(
                serde_json::to_value(operation).unwrap(),
                json!({"operation":action,"wait":true,"timeout":900.0})
            );
        }
    }

    #[test]
    fn host_requests_preserve_wide_countdown_parameters_and_edits() -> Result<()> {
        let seed = (1_u128 << 100) + 1;
        let notice = json!({
            "template":"{seed}", "parameters":{"seed":seed}, "delay":60.0, "interval":30.0
        });
        for input in [
            json!({"operation":"update_mods","restart":false,"notice":notice}),
            json!({"operation":"call","request":{"method":"stop","arguments":{"notice":notice}}}),
            json!({"operation":"edit","changes":[["/cluster/seed",seed]],"unset":[]}),
        ] {
            let operation: HostOperation = serde_json::from_value(input.clone())?;
            operation.validate()?;
            assert_eq!(serde_json::to_value(operation)?, input);
        }
        Ok(())
    }

    #[test]
    fn edits_redact_secrets_without_altering_the_agent_request() {
        let operation = HostOperation::Edit {
            changes: vec![("/cluster/token".into(), json!("fixture-token"))],
            unset: vec![],
        };
        assert!(!json!(operation).to_string().contains("fixture-token"));
        assert!(!format!("{operation:?}").contains("fixture-token"));
        assert!(matches!(operation.agent_request(),
            Some(Request::EditConfiguration { changes, .. }) if changes[0].1 == "fixture-token"
        ));
        let deployment = HostOperation::Edit {
            changes: vec![(
                "/deployment/environment/API_KEY".into(),
                json!("fixture-secret"),
            )],
            unset: vec![],
        };
        assert!(!json!(deployment).to_string().contains("fixture-secret"));
    }

    #[test]
    fn host_operations_require_one_string_tag_and_matching_fields() {
        assert!(matches!(
            serde_json::from_str(r#"{"operation":"diagnose"}"#),
            Ok(HostOperation::Diagnose)
        ));
        for input in [
            r#"{"operation":"diagnose","unexpected":true}"#,
            r#"{"operation":{"start":null}}"#,
            r#"{"operation":"status","operation":"start"}"#,
            r#"{"operation":"start","wait":false,"wait":true}"#,
        ] {
            assert!(
                serde_json::from_str::<HostOperation>(input).is_err(),
                "{input}"
            );
        }
    }

    #[test]
    fn set_policy_requires_objects_for_policy_and_daily_windows() {
        let decode = |policy: Value| {
            serde_json::from_value::<HostOperation>(
                json!({"operation":"set_policy","policy":policy}),
            )
        };
        let HostOperation::SetPolicy { policy } = decode(json!({})).unwrap() else {
            panic!("expected set_policy");
        };
        assert_eq!(policy, Policy::default());
        for invalid in [
            json!([]),
            json!(["UTC"]),
            json!({"schedule":[["20:00", "02:00"]]}),
        ] {
            assert!(decode(invalid).is_err());
        }
    }

    #[tokio::test]
    async fn provisioning_reloads_after_all_writes_and_preserves_per_room_failures() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let directory = temporary.path();
        let mut host = Host::new(directory.join("rooms"), directory.join("units"));
        host.systemd.executable = directory.join("systemctl");
        crate::test_support::write_executable(
            &host.systemd.executable,
            include_str!("../../tests/fixtures/fleet_systemctl.py"),
        );
        let counts_path = directory.join("systemd-counts.json");
        let empty_counts = r#"{"active":0,"peak":0,"started":0,"finished":0}"#;
        fs::write(&counts_path, empty_counts)?;
        let counts =
            || -> Value { serde_json::from_slice(&fs::read(&counts_path).unwrap()).unwrap() };
        let cluster = crate::rooms::Catalog::lst().validated_template(
            "pure_survival",
            1,
            Some("fixture-token"),
            None,
            None,
        )?;
        let definition = |number| Room::new(number, cluster.clone()).unwrap();
        let default_pool = host.port_pool.clone();
        host.port_pool = 51400..=51403;
        let rooms = [definition(7), definition(8)];
        let error = host.provision(&rooms).await.unwrap_err();
        assert!(error.to_string().contains("UDP port pool"));
        assert_eq!(counts()["started"], 0);
        assert!(!host.rooms.root().exists());
        host.port_pool = default_pool;
        host.create(&definition(1)).await?;
        assert_eq!(counts()["reloads"], 1);
        fs::write(&counts_path, empty_counts)?;

        let mut second = definition(2);
        let mut third = definition(3);
        let preview = crate::deployment::PortAllocation::reserve(
            &host.quadlet_dir,
            2,
            &second.cluster,
            &[],
            host.port_pool.clone(),
        )?;
        // Each room needs the host port that the other would take automatically.
        second.deployment.ports.push(preview.mappings[0].clone());
        third.deployment.ports.push(preview.mappings[1].clone());
        drop(preview);
        let mut invalid = definition(4);
        invalid.deployment.image.clear();
        assert!(host.provision(&[second.clone(), invalid]).await.is_err());
        assert_eq!(counts()["started"], 0);
        assert!(!host.rooms.path(2)?.exists());
        let results = host
            .provision_with(
                &[second, definition(1), third],
                BatchOptions {
                    concurrency: Some(2),
                    stop_on_error: Some(false),
                    ..Default::default()
                },
            )
            .await?;
        assert!(results.iter().map(|row| row.number).eq([2, 1, 3]));
        assert_eq!(results[0].result.as_ref().unwrap().number, 2);
        assert_eq!(
            results[1].result.as_ref().unwrap_err().code,
            ErrorCode::Invalid
        );
        assert_eq!(results[2].result.as_ref().unwrap().number, 3);
        assert_eq!(
            json!(results[1]),
            json!({
                "number": 1, "state":"failed", "submitted":false,
                "result": {"ok": false, "error": {
                    "code":"invalid", "message":"room already exists",
                    "details":{"number":1, "stage":"prepare", "submitted":false}
                }}
            })
        );
        assert_eq!(counts()["reloads"], 1);
        assert_eq!(counts()["last_reload_units"], 3);

        assert!(host.provision(&[]).await?.is_empty());
        assert!(
            host.provision(&[definition(1), definition(2)])
                .await?
                .iter()
                .all(|row| row.result.is_err())
        );
        assert_eq!(counts()["reloads"], 1);

        fs::write(directory.join("fail-reload"), "")?;
        let results = host.provision(&[definition(4), definition(1)]).await?;
        let error = results[0].result.as_ref().unwrap_err();
        assert_eq!(error.code, ErrorCode::PartialFailure);
        assert_eq!(
            error.details(),
            json!({"applied":true, "number":4, "stage":"daemon_reload"})
        );
        assert!(error.message.contains("fixture reload failure"));
        assert_eq!(json!(results[0])["result"]["error"], json!(error));
        assert_eq!(
            results[1].result.as_ref().unwrap_err().message,
            "room already exists"
        );
        assert_eq!(host.rooms.load(4)?.number, 4);
        assert_eq!(counts()["reloads"], 2);
        assert_eq!(counts()["last_reload_units"], 4);
        assert_eq!(counts()["active"], 0);

        fs::remove_file(directory.join("fail-reload"))?;
        let host = std::sync::Arc::new(host);
        let local = crate::LocalHost::from(host.clone());
        let restart = crate::management::RestartOptions {
            wait: false,
            ..Default::default()
        };
        let rows = local.batch(&[1, 2, 3], restart).await?;
        assert!(rows.iter().all(|row| row.result.is_ok()));
        assert_eq!(counts()["reloads"], 3);

        let root = host.rooms.root();
        std::os::unix::fs::symlink("001", root.join("latest"))?;
        fs::write(
            root.join("001/.dst-server.json"),
            r#"{"template":"chosen"}"#,
        )?;
        fs::write(root.join("002/cluster.ini"), "broken INI")?;
        fs::write(root.join("003/.dst-server.json"), "invalid state")?;
        let results = host
            .batch_matching(
                None,
                &HostOperation::Status { game: false },
                Some("chosen"),
                BatchOptions::default(),
                pending(),
            )
            .await?;
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].number, 1);
        assert!(matches!(results[0].result, Ok(HostReply::Status(_))));
        assert_eq!(results[1].number, 3);
        assert!(results[1].result.is_err());
        Ok(())
    }

    #[tokio::test]
    async fn invalid_batches_do_not_contact_systemd_and_failures_are_per_room() {
        let temporary = tempfile::tempdir().unwrap();
        let mut host = Host::new(temporary.path(), temporary.path().join("units"));
        host.systemd.executable = temporary.path().join("missing-systemctl");
        let status = HostOperation::Status { game: false };
        assert!(host.batch(&[1, 1], &status).await.is_err());
        assert!(host.batch(&[300], &status).await.is_err());
        let invalid = HostOperation::Start(LifecycleOptions {
            wait: false,
            timeout: f64::NAN,
        });
        assert!(host.batch(&[1], &invalid).await.is_err());
        let error = host.operate(1, &invalid).await.unwrap_err();
        let error = error.downcast_ref::<model::Error>().unwrap();
        assert_eq!(error.public().unwrap().field.as_deref(), Some("timeout"));
        let results = host.batch(&[2, 1], &status).await.unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].number, 2);
        assert_eq!(results[1].number, 1);
        assert!(
            results
                .iter()
                .all(|row| row.result.as_ref().unwrap_err().code == ErrorCode::NotFound)
        );
        assert!(
            serde_json::from_value::<HostOperation>(json!({"operation":"stop","unexpected":true}))
                .is_err()
        );
    }
}
