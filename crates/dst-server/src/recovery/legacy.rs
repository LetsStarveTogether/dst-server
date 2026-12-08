//! Recovery documents written before the current mutually exclusive phases.

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{ClosedReason, FailedFiles, RecoveryState, SavedRoom};

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct ServiceTarget {
    snapshot_id: u64,
    shards: SavedRoom,
    phase: String,
}

impl ServiceTarget {
    fn completed(&self) -> bool {
        self.phase == "ready"
            && self.snapshot_id > 0
            && !self.shards.is_empty()
            && self
                .shards
                .values()
                .all(|shard| shard.snapshot_id == self.snapshot_id)
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Legacy {
    Service {
        restarts_used: u8,
        last_open_window_ms: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        closed: Option<ClosedReason>,
        retry: Option<Value>,
        target: Option<ServiceTarget>,
        last_failure: Option<Value>,
    },
    Candidate {
        #[serde(default)]
        failed: FailedFiles,
        #[serde(default)]
        confirmed: bool,
        target: Option<Value>,
        #[serde(default)]
        used: bool,
    },
}

impl Legacy {
    fn read(value: &Value) -> Result<Self> {
        Self::deserialize(value).map_err(|_| anyhow::anyhow!("invalid legacy recovery record"))
    }
}

/// The closure reason is common to both current and historical status reports.
pub(crate) fn legacy_status(value: &Value) -> Result<(Option<ClosedReason>, Legacy)> {
    let mut record = Legacy::read(value)?;
    let reason = match &mut record {
        Legacy::Service { closed, .. } => closed.take(),
        Legacy::Candidate { .. } => None,
    };
    Ok((reason, record))
}

pub(super) fn decode(value: &Value) -> Result<RecoveryState> {
    match Legacy::read(value)? {
        Legacy::Service {
            closed,
            retry,
            target,
            ..
        } => {
            ensure!(
                closed.is_none()
                    && retry.is_none()
                    && target.as_ref().is_none_or(ServiceTarget::completed),
                "unfinished 0.6 recovery requires the previous Agent or operator review"
            );
            Ok(if let Some(target) = target {
                RecoveryState::Used {
                    shards: target.shards.into_keys().collect(),
                }
            } else {
                RecoveryState::Clear {}
            })
        }
        Legacy::Candidate {
            failed,
            confirmed,
            target,
            used,
        } => {
            ensure!(
                target.is_none(),
                "fixed rollback target lacks the original player progress fingerprints and requires operator review"
            );
            ensure!(
                (!confirmed || !failed.is_empty()) && (!used || failed.is_empty()),
                "inconsistent legacy recovery evidence"
            );
            Ok(if used {
                RecoveryState::Used {
                    shards: Default::default(),
                }
            } else if failed.is_empty() {
                RecoveryState::Clear {}
            } else if confirmed && failed.len() == 1 {
                RecoveryState::Confirmed {
                    files: failed,
                    rollback_before: None,
                }
            } else {
                // The candidate only recorded whether any shard repeated its failed load.
                RecoveryState::Observed { files: failed }
            })
        }
    }
}

/// Called by the new Agent under the exclusive room lock, before its first start.
pub(crate) fn upgrade(document: &mut Map<String, Value>) -> Result<()> {
    super::decode(document)?.write_to(document)?;
    document.remove("agent_run");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn old_confirmation_names_a_repeated_file_only_when_one_shard_failed() {
        let file = json!({"session_id":"D6BBA545D6BBA545","world_file":"session/D6BBA545D6BBA545/0000000054"});
        for (files, phase) in [
            (json!({"Master":file}), "confirmed"),
            (json!({"Master":file,"Caves":file}), "observed"),
        ] {
            let old = json!({"failed":files,"confirmed":true});
            let mut document = Map::from_iter([("recovery".into(), old)]);
            upgrade(&mut document).unwrap();
            assert_eq!(document["recovery"], json!({"phase":phase,"files":files}));
        }
    }
}
