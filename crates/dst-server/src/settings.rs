//! Sparse, validated native configuration. The bundled schemas contain data only.

use anyhow::Result;
use serde_json::Value;

pub const PERMISSION_FIELDS: [&str; 3] = ["adminlist", "whitelist", "blocklist"];

/// Configuration schemas are embedded and self-contained; input cannot supply references.
pub fn schema(name: &str) -> Result<&'static Value> {
    todo!()
}

pub fn validate(name: &str, value: &Value) -> Result<()> {
    todo!()
}

macro_rules! configuration_value {
    ($($name:ident),+ $(,)?) => {$(
        #[derive(Clone, PartialEq)]
        pub struct $name(Value);
    )+};
}

configuration_value!(
    ClusterConfig,
    ClusterSettings,
    ShardConfig,
    ShardSettings,
    RoomPreset,
    WorldgenOverride,
    LevelDataOverride,
    ModOverrides,
    ModSettings,
    WorkshopDownloads
);

pub fn parse_ini(model: &str, source: &str) -> Result<Value> {
    todo!()
}

pub fn render_ini(model: &str, sparse: &Value, multi: bool) -> Result<String> {
    todo!()
}
