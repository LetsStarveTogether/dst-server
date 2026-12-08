//! Shared host operations for the CLI and Python SDK.

use std::{collections::BTreeSet, time::Duration};

use anyhow::{Result, ensure};
use futures::FutureExt;
use serde::{Deserialize, Deserializer, Serialize, Serializer, de, ser::SerializeStruct};
use serde_json::{Map, Value, json};

use super::{
    DEFAULT_LIFECYCLE_TIMEOUT, Diagnosis, Host, HostStatus, LifecycleAction, ModUpdate,
    applied_error,
};
use crate::{
    model::{self, Countdown, ErrorCode, Request, Target, positive_duration},
    policy::Policy,
    room::RoomReply,
    rooms::{Room, RoomInfo},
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
        #[derive(Clone, Debug, Serialize)]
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
        #[serde(default)]
        changes: Vec<(String, Value)>,
        #[serde(default)]
        unset: Vec<String>,
    },
    Call {
        request: Request,
    },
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
            Self::GentlemanShutdown {
                message,
                interval,
                delay,
            } => Request::GentlemanShutdown {
                message: message.clone(),
                interval: *interval,
                delay: *delay,
            }
            .validate_for(&Target::Room)?,
            Self::UpdateMods {
                notice: Some(notice),
                ..
            } => notice.validate()?,
            Self::SetPolicy { policy } => policy.validate()?,
            Self::Edit { changes, unset } => super::validate_edits(changes, unset)?,
            Self::Call { request } => request.validate_for(&Target::Room)?,
            _ => {}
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
    Edited(Box<Room>),
    Diagnosis(Box<Diagnosis>),
}

#[derive(Debug, Serialize)]
pub struct RoomOutcome<T = HostReply> {
    pub number: u16,
    #[serde(serialize_with = "serialize_result", bound(serialize = "T: Serialize"))]
    pub result: model::Result<T>,
}

impl<T> RoomOutcome<T> {
    fn new(number: u16, result: Result<T>) -> Self {
        Self {
            number,
            result: result.map_err(|error| {
                error.downcast::<model::Error>().unwrap_or_else(|error| {
                    model::Error::new(ErrorCode::Invalid, error.to_string())
                })
            }),
        }
    }
}

fn serialize_result<T: Serialize, S: Serializer>(
    result: &model::Result<T>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let mut row = serializer.serialize_struct("Result", 2)?;
    row.serialize_field("ok", &result.is_ok())?;
    match result {
        Ok(value) => row.serialize_field("value", value)?,
        Err(error) if error.code == ErrorCode::Invalid && error.context.is_empty() => {
            row.serialize_field("error", &json!({"code":error.code,"message":error.message}))?;
        }
        Err(error) => row.serialize_field("error", error)?,
    }
    row.end()
}

impl Host {
    pub async fn operate(&self, number: u16, operation: &HostOperation) -> Result<HostReply> {
        operation.validate()?;
        self.rooms.path(number)?;
        self.dispatch(number, operation, self.systemd.reload_for_jobs())
            .await
    }

    async fn dispatch(
        &self,
        number: u16,
        operation: &HostOperation,
        reload: impl Future<Output = model::Result<()>>,
    ) -> Result<HostReply> {
        Ok(match operation {
            HostOperation::Status { game } => {
                HostReply::Status(Box::new(self.status(number, *game).await?))
            }
            HostOperation::PublicInfo { address } => {
                HostReply::PublicInfo(self.load(number).await?.public_info(address.as_deref())?)
            }
            HostOperation::Diagnose => HostReply::Diagnosis(Box::new(self.diagnose(number).await?)),
            HostOperation::Start(options) => {
                self.transition(number, LifecycleAction::Start, *options, reload)
                    .await?
            }
            HostOperation::Stop(options) => {
                self.transition(number, LifecycleAction::Stop, *options, reload)
                    .await?
            }
            HostOperation::GentlemanShutdown {
                message,
                interval,
                delay,
            } => HostReply::Status(Box::new(
                self.gentleman_shutdown(number, message, *interval, *delay)
                    .await?,
            )),
            HostOperation::Restart(options) => {
                self.transition(number, LifecycleAction::Restart, *options, reload)
                    .await?
            }
            HostOperation::WaitReady { timeout } => HostReply::Status(Box::new(
                self.wait_ready(number, Duration::from_secs_f64(*timeout))
                    .await?,
            )),
            HostOperation::UpdateMods { restart, notice } => {
                HostReply::Mods(self.update_mods(number, *restart, notice.clone()).await?)
            }
            HostOperation::SetPolicy { policy } => {
                self.set_policy(number, policy).await?;
                HostReply::Done
            }
            HostOperation::Edit { changes, unset } => {
                HostReply::Edited(Box::new(self.edit_fields(number, changes, unset).await?))
            }
            HostOperation::Call { request } => {
                HostReply::Call(self.call(number, request.clone()).await?)
            }
        })
    }

    fn validate_batch(&self, numbers: &[u16]) -> Result<()> {
        ensure!(numbers.len() <= 1024, "at most 1024 rooms are allowed");
        let mut unique = BTreeSet::new();
        for number in numbers {
            self.rooms.path(*number)?;
            ensure!(unique.insert(*number), "duplicate room number {number}");
        }
        Ok(())
    }

    pub async fn list(&self) -> Result<Vec<RoomOutcome>> {
        self.batch_matching(None, &HostOperation::Status { game: false }, None)
            .await
    }

    pub async fn batch(
        &self,
        numbers: &[u16],
        operation: &HostOperation,
    ) -> Result<Vec<RoomOutcome>> {
        self.batch_matching(Some(numbers), operation, None).await
    }

    pub(crate) async fn batch_matching(
        &self,
        numbers: Option<&[u16]>,
        operation: &HostOperation,
        template: Option<&str>,
    ) -> Result<Vec<RoomOutcome>> {
        operation.validate()?;
        let managed;
        let numbers = match numbers {
            Some(numbers) => numbers,
            None => {
                managed = self.managed_numbers()?;
                &managed
            }
        };
        self.validate_batch(numbers)?;
        // Only rooms that pass their own start checks poll this shared reload.
        let reload = self.systemd.reload_for_jobs().shared();
        Ok(crate::batch::collect(
            numbers.iter().copied().map(|number| {
                let reload = reload.clone();
                async move {
                    if let Some(template) = template {
                        match self.rooms.template(number) {
                            Ok(saved) if saved.as_deref() != Some(template) => return None,
                            Err(error) => return Some(RoomOutcome::new(number, Err(error))),
                            Ok(_) => {}
                        }
                    }
                    Some(RoomOutcome::new(
                        number,
                        self.dispatch(number, operation, reload).await,
                    ))
                }
            }),
            8,
        )
        .await
        .into_iter()
        .flatten()
        .collect())
    }

    pub async fn provision(&self, definitions: &[Room]) -> Result<Vec<RoomOutcome<Room>>> {
        self.validate_batch(
            &definitions
                .iter()
                .map(|room| room.number)
                .collect::<Vec<_>>(),
        )?;
        let mut batch_ports = BTreeSet::new();
        let validated: Vec<Result<&Room>> = definitions
            .iter()
            .map(|definition| {
                definition.validate()?;
                batch_ports.extend(definition.deployment.ports.iter().map(|port| port.host));
                Ok(definition)
            })
            .collect();
        let results = crate::batch::collect(
            validated
                .into_iter()
                .map(|definition| async { self.create_files(definition?, &batch_ports).await }),
            8,
        )
        .await;
        let reload = if results.iter().any(Result::is_ok) {
            self.systemd.reload().await
        } else {
            Ok(())
        };
        Ok(definitions
            .iter()
            .zip(results)
            .map(|(definition, result)| {
                let number = definition.number;
                let result = result.and_then(|()| {
                    if let Err(error) = &reload {
                        return Err(applied_error(number, "daemon_reload", error));
                    }
                    self.rooms
                        .load(number)
                        .map_err(|e| applied_error(number, "readback", e))
                });
                RoomOutcome::new(number, result)
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
    async fn provisioning_reloads_after_all_writes_and_preserves_per_room_failures() {
        let temporary = tempfile::tempdir().unwrap();
        let directory = temporary.path();
        let mut host = Host::new(directory.join("rooms"), directory.join("units"));
        host.systemd.executable = directory.join("systemctl");
        crate::test_support::write_executable(
            &host.systemd.executable,
            include_str!("../../tests/fixtures/fleet_systemctl.py"),
        );
        let counts_path = directory.join("systemd-counts.json");
        let empty_counts = r#"{"active":0,"peak":0,"started":0,"finished":0}"#;
        fs::write(&counts_path, empty_counts).unwrap();
        let counts =
            || -> Value { serde_json::from_slice(&fs::read(&counts_path).unwrap()).unwrap() };
        let definition = |number| {
            Room::new(
                number,
                crate::rooms::build_template("pure_survival", number, "fixture-token", None, None)
                    .unwrap(),
            )
            .unwrap()
        };
        host.create(&definition(1)).await.unwrap();
        assert_eq!(counts()["reloads"], 1);
        fs::write(&counts_path, empty_counts).unwrap();

        let mut second = definition(2);
        let mut third = definition(3);
        let preview = crate::deployment::PortAllocation::reserve(
            &host.quadlet_dir,
            2,
            &second.cluster,
            &[],
            host.port_pool.clone(),
        )
        .unwrap();
        // Each room needs the host port that the other would take automatically.
        second.deployment.ports.push(preview.mappings[0].clone());
        third.deployment.ports.push(preview.mappings[1].clone());
        drop(preview);
        let mut invalid = definition(4);
        invalid.deployment.image.clear();
        let results = host
            .provision(&[second, definition(1), third, invalid])
            .await
            .unwrap();
        assert!(results.iter().map(|row| row.number).eq([2, 1, 3, 4]));
        assert_eq!(results[0].result.as_ref().unwrap().number, 2);
        assert_eq!(
            results[1].result.as_ref().unwrap_err().code,
            ErrorCode::Invalid
        );
        assert_eq!(results[2].result.as_ref().unwrap().number, 3);
        assert!(results[3].result.is_err());
        assert_eq!(
            json!(results[1]),
            json!({
                "number": 1,
                "result": {"ok": false, "error": {"code":"invalid", "message":"room already exists"}}
            })
        );
        assert_eq!(counts()["reloads"], 1);
        assert_eq!(counts()["last_reload_units"], 3);

        assert!(host.provision(&[]).await.unwrap().is_empty());
        assert!(
            host.provision(&[definition(1), definition(2)])
                .await
                .unwrap()
                .iter()
                .all(|row| row.result.is_err())
        );
        assert_eq!(counts()["reloads"], 1);

        fs::write(directory.join("fail-reload"), "").unwrap();
        let results = host
            .provision(&[definition(4), definition(1)])
            .await
            .unwrap();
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
        assert_eq!(host.rooms.load(4).unwrap().number, 4);
        assert_eq!(counts()["reloads"], 2);
        assert_eq!(counts()["last_reload_units"], 4);
        assert_eq!(counts()["active"], 0);

        let root = host.rooms.root();
        std::os::unix::fs::symlink("001", root.join("latest")).unwrap();
        fs::write(
            root.join("001/.dst-server.json"),
            r#"{"template":"chosen"}"#,
        )
        .unwrap();
        fs::write(root.join("002/cluster.ini"), "broken INI").unwrap();
        fs::write(root.join("003/.dst-server.json"), "invalid state").unwrap();
        let results = host
            .batch_matching(None, &HostOperation::Status { game: false }, Some("chosen"))
            .await
            .unwrap();
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].number, 1);
        assert!(matches!(results[0].result, Ok(HostReply::Status(_))));
        assert_eq!(results[1].number, 3);
        assert!(results[1].result.is_err());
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
