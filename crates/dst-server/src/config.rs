//! Editable game settings. Missing fields inherit, while an explicit empty
//! file (or an inner `None` for nullable fields) clears the corresponding value.

mod native;

use std::{collections::BTreeMap, path::PathBuf};

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::{Result, settings};
pub use crate::{
    deployment::{DeploymentOptions, PortMapping},
    files::PermissionFiles,
    policy::{DailyWindow, Policy},
    settings::types::*,
};

impl ClusterSettings {
    pub(crate) fn edits(&self) -> Result<Vec<(String, Value)>> {
        crate::validation::check(self)
            .map_err(|e| crate::Error::invalid(&e.path, e.to_string()))?;
        let Value::Object(fields) = self.to_value() else {
            return Err(crate::Error::invalid(
                "settings",
                "cluster settings must be an object",
            ));
        };
        Ok(fields
            .into_iter()
            .map(|(name, value)| (format!("/cluster/settings/{name}"), value))
            .collect())
    }
}

/// Native configuration files indexed by paths relative to the cluster root.
/// These can include credentials. Do not use this representation for display.
pub type ConfigFiles = BTreeMap<PathBuf, Vec<u8>>;

/// A cluster can be edited before validating the final combination of fields.
#[derive(Clone, PartialEq)]
pub struct ClusterConfig {
    pub settings: ClusterSettings,
    pub shards: BTreeMap<String, ShardConfig>,
    pub token: Option<String>,
    pub mod_settings: Option<ModSettings>,
    pub downloads: Option<WorkshopDownloads>,
    pub adminlist: Option<String>,
    pub whitelist: Option<String>,
    pub blocklist: Option<String>,
}

impl Default for ClusterConfig {
    fn default() -> Self {
        let preset = crate::rooms::Catalog::native()
            .preset("FOREST_CAVES")
            .expect("bundled survival preset");
        let mut shards = preset.shards.expect("bundled survival shards");
        // Existing catalog templates retain their directory names on disk.
        for (old, name, id) in [("forest", "Master", 1), ("cave", "Caves", 2)] {
            let mut shard = shards.remove(old).expect("bundled survival shard");
            shard.settings.name = Some(Some(name.into()));
            shard.settings.is_master = Some(id == 1);
            shard.settings.id = Some(Some(id));
            shard.mods = None;
            if let Some(Some(world)) = &mut shard.world {
                world.enabled = Some(true);
            }
            shards.insert(name.into(), shard);
        }
        Self::from_data(settings::types::ClusterConfig {
            settings: preset.settings,
            shards,
            ..Default::default()
        })
    }
}

impl From<settings::ClusterConfig> for ClusterConfig {
    fn from(cluster: settings::ClusterConfig) -> Self {
        Self::from_data(cluster.into_data())
    }
}

impl ClusterConfig {
    fn from_data(data: settings::types::ClusterConfig) -> Self {
        Self {
            settings: data.settings.unwrap_or_default(),
            shards: data.shards,
            token: data.token,
            mod_settings: data.mod_settings,
            downloads: data.downloads,
            adminlist: data.adminlist,
            whitelist: data.whitelist,
            blocklist: data.blocklist,
        }
    }

    fn data(&self) -> settings::types::ClusterConfig {
        settings::types::ClusterConfig {
            settings: Some(self.settings.clone()),
            shards: self.shards.clone(),
            token: self.token.clone(),
            mod_settings: self.mod_settings.clone(),
            downloads: self.downloads.clone(),
            adminlist: self.adminlist.clone(),
            whitelist: self.whitelist.clone(),
            blocklist: self.blocklist.clone(),
        }
    }

    /// A validated snapshot for internal operations that must not see partial edits.
    #[doc(hidden)]
    pub fn validated(&self) -> Result<settings::ClusterConfig> {
        Ok(settings::ClusterConfig::from_data(self.data())?)
    }

    pub(crate) fn validate_fields(&self) -> Result<()> {
        Ok(self.data().validate_fields()?)
    }

    pub fn validate(&self) -> Result<()> {
        self.validated().map(drop)
    }

    pub fn resolve(&self) -> Result<Self> {
        Self::from_value(self.validated()?.resolved())
    }

    /// Parse an explicit cluster object. Omitted shards select the client defaults.
    pub fn from_value(mut value: Value) -> Result<Self> {
        if let Some(fields) = value.as_object_mut()
            && !fields.contains_key("shards")
        {
            let defaults = Self::default();
            fields.insert("shards".into(), serde_json::json!(defaults.shards));
            if let Some(settings) = fields
                .entry("settings")
                .or_insert_with(|| serde_json::json!({}))
                .as_object_mut()
            {
                for (key, value) in defaults.settings.to_value().as_object().unwrap() {
                    settings.entry(key).or_insert_with(|| value.clone());
                }
            }
        }
        Ok(Self::from_data(settings::types::ClusterConfig::from_value(
            value,
        )?))
    }

    /// Trusted configuration data with credentials. Ordinary serialization masks them.
    pub fn to_value(&self) -> Value {
        self.data().to_value()
    }

    /// Render trusted, editable JSON with credentials.
    pub fn render(&self) -> Result<String> {
        Ok(self.validated()?.to_value().to_string())
    }
}

impl std::fmt::Debug for ClusterConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        settings::redact(self.to_value()).fmt(formatter)
    }
}

impl Serialize for ClusterConfig {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        settings::redact(self.to_value()).serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for ClusterConfig {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        Self::from_value(Value::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

impl RoomPreset {
    /// Compose patches in order, deferring relationships until build.
    /// A shard's Mod list takes precedence over a global list in the same part.
    /// Later patches add or replace entries. An empty list clears them.
    pub fn compose(parts: &[Self]) -> Result<Self> {
        for part in parts {
            part.validate()?;
        }
        Ok(settings::RoomPreset::compose_data(parts)?.into_data())
    }

    pub fn build(&self) -> Result<ClusterConfig> {
        self.build_with(None, None, None)
    }

    pub fn build_with(
        &self,
        token: Option<&str>,
        cluster_key: Option<&str>,
        settings: Option<ClusterSettings>,
    ) -> Result<ClusterConfig> {
        self.validate()?;
        Ok(settings::RoomPreset::build_data(self, token, cluster_key, settings)?.into())
    }
}
