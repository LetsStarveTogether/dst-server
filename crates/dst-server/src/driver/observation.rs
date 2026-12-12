//! Project the native replies used for control without retaining game-specific extensions.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{events::coverage::CaptureHealth, model, saves};

fn valid_shard_id(id: &str) -> bool {
    !id.trim().is_empty() && model::identifier("shard_id", id).is_ok()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Runtime {
    pub session_id: String,
    pub seed: Option<i64>,
    pub app_version: Option<String>,
    #[serde(default)]
    pub seeded_regeneration: bool,
    pub snapshot: u64,
    pub shard_id: String,
    pub is_master_shard: bool,
}

impl Runtime {
    pub(crate) fn parse(value: &Value) -> Option<Self> {
        value.as_object()?;
        let runtime = Self::deserialize(value).ok()?;
        saves::checked_session(Some(&runtime.session_id)).ok()??;
        (!runtime.session_id.trim().is_empty()
            && valid_shard_id(&runtime.shard_id)
            && runtime.snapshot <= model::MAX_SAFE_INTEGER)
            .then_some(runtime)
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Health {
    pub generation: u64,
    pub control_ready: bool,
    #[serde(flatten)]
    pub capture: Option<CaptureHealth>,
}

impl Health {
    pub(crate) fn parse(value: &Value) -> Option<Self> {
        Some(Self {
            generation: super::safe_integer(value.get("generation")?)?,
            control_ready: value.get("control_ready")?.as_bool()?,
            capture: CaptureHealth::from_game(value),
        })
    }
}

#[derive(Deserialize, Serialize)]
pub(crate) struct Peer<'a> {
    pub id: &'a str,
    #[serde(default)]
    name: &'a str,
    is_current: bool,
    pub ready: bool,
}

impl<'a> Peer<'a> {
    pub(crate) fn parse(value: &'a Value, name: &str) -> Option<(&'a str, Vec<Self>)> {
        let mut ids = BTreeSet::new();
        let mut current = None;
        let mut peers = Vec::new();
        for value in value.as_array()? {
            value.as_object()?;
            let peer = Self::deserialize(value).ok()?;
            if !valid_shard_id(peer.id) || !ids.insert(peer.id) {
                return None;
            }
            if peer.is_current {
                if peer.name != name || current.is_some() {
                    return None;
                }
                current = Some(peer.id);
            }
            peers.push(peer);
        }
        Some((current?, peers))
    }
}
