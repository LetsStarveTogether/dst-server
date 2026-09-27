//! Native control evidence retained after the original event has been published.

use serde::Serialize;
use serde_json::Value;

use super::{DriverState, safe_integer};
use crate::{recovery::FailedLoad, saves};

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum LoadFailure {
    #[serde(rename = "world_load_failed")]
    Decode {
        nonce: String,
        generation: u64,
        #[serde(flatten)]
        file: FailedLoad,
    },
    #[serde(rename = "world_file_missing")]
    Missing {
        nonce: String,
        generation: u64,
        session_id: String,
    },
    /// Even incomplete load evidence rules out an ordinary runtime retry.
    Unverified,
}

impl LoadFailure {
    pub(crate) fn parse(record: &Value) -> Self {
        let (Some(nonce), Some(generation), Ok(Some(session_id))) = (
            record["nonce"].as_str().filter(|id| !id.is_empty()),
            safe_integer(&record["generation"]),
            saves::checked_session(record["session_id"].as_str()),
        ) else {
            return Self::Unverified;
        };
        if record["event"] == "world_file_missing" {
            return Self::Missing {
                nonce: nonce.into(),
                generation,
                session_id: session_id.into(),
            };
        }
        if record["event"] == "world_load_failed"
            && record["phase"] == "decode"
            && record["read_succeeded"] == true
            && record["callback_entered"] == false
            && record["decoder_unchanged"] == true
            && record["source_bytes"]
                .as_u64()
                .is_some_and(|bytes| bytes > 0)
            && matches!(
                record["reason"].as_str(),
                Some("parse_failed" | "decoded_nil" | "decoded_empty")
            )
            && let Some(world_file) = record["world_file"].as_str()
            && saves::snapshot_file("", session_id, world_file).is_ok()
        {
            return Self::Decode {
                nonce: nonce.into(),
                generation,
                file: FailedLoad {
                    session_id: session_id.into(),
                    world_file: world_file.into(),
                },
            };
        }
        Self::Unverified
    }
}

impl DriverState {
    pub(crate) fn current_load_failure(&self) -> Option<&LoadFailure> {
        let failure = self.load_failure.as_ref()?;
        match failure {
            LoadFailure::Decode {
                nonce, generation, ..
            }
            | LoadFailure::Missing {
                nonce, generation, ..
            } if nonce == &self.nonce && Some(*generation) == self.generation => Some(failure),
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) struct GeneratedWorld {
    pub session_id: Option<String>,
    pub world_file: Option<String>,
}

impl GeneratedWorld {
    pub(super) fn parse(record: &Value) -> Self {
        Self {
            session_id: record["session_id"].as_str().map(str::to_owned),
            world_file: record["world_file"].as_str().map(str::to_owned),
        }
    }
}
