use super::*;
use crate::{
    files::{PermissionFiles, StoppedRoom},
    policy::Policy,
    settings::ClusterConfig,
};

/// Ordinary serialization masks secrets. The local Agent transfers editable data explicitly.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RoomConfiguration {
    pub cluster: ClusterConfig,
    pub policy: Policy,
    pub template: Option<String>,
}

impl Room {
    pub(super) fn read_configuration(&self) -> Result<RoomConfiguration> {
        let cluster = ClusterConfig::load(self.reader()).map_err(file_error)?;
        let state = self.reader().read_state().map_err(file_error)?;
        Ok(RoomConfiguration {
            cluster,
            policy: Policy::from_document(&state).map_err(file_error)?,
            template: crate::rooms::saved_template(&state).map_err(file_error)?,
        })
    }

    pub(super) fn edit_configuration(
        &self,
        changes: &[(String, Value)],
        unset: &[String],
    ) -> Result<RoomReply> {
        if crate::rooms::settings_only(changes, unset) {
            self.require_stopped()?;
            return Ok(RoomReply::Configured {
                changed: self.write_configuration(|room| {
                    ClusterConfig::edit_settings(room, changes, unset)
                })?,
                policy_changed: false,
            });
        }
        let edit = crate::rooms::RoomEdit::read(self.reader(), None, changes, unset)?;
        let changed = match edit.cluster {
            Some(cluster) => {
                self.apply_configuration(&cluster, PermissionFiles::Preserve, edit.replace)?
            }
            None => Vec::new(),
        };
        if edit.policy_changed {
            self.with_lock(|lock| edit.policy.save(lock))?;
        }
        Ok(RoomReply::Configured {
            changed,
            policy_changed: edit.policy_changed,
        })
    }

    pub(super) fn configure(
        &self,
        configuration: &crate::config::ClusterConfig,
        replace_permissions: bool,
    ) -> Result<Vec<PathBuf>> {
        let permissions = if replace_permissions {
            PermissionFiles::ReplaceOffline
        } else {
            PermissionFiles::Preserve
        };
        let cluster = configuration.inherited(self.reader()).map_err(file_error)?;
        self.apply_configuration(&cluster, permissions, true)
    }

    fn apply_configuration(
        &self,
        configuration: &ClusterConfig,
        permissions: PermissionFiles,
        replace: bool,
    ) -> Result<Vec<PathBuf>> {
        self.require_stopped()?;
        crate::telemetry::validate_context(
            &self.telemetry.local.resource,
            &self.cluster_name,
            configuration.data().shards.keys().map(String::as_str),
        )?;
        if !self.ports.lock().unwrap().is_empty()
            && !crate::deployment::same_shard_ports(&self.cluster.lock().unwrap(), configuration)
                .map_err(Error::internal)?
        {
            return Err(Error::internal(
                "changing shard names or published game or query ports requires an inactive room service",
            ));
        }
        self.write_configuration(|room| {
            if replace {
                configuration.save_editable(room, permissions)
            } else {
                configuration.save(room, permissions)
            }
        })
    }

    fn write_configuration(
        &self,
        write: impl FnOnce(&mut StoppedRoom<'_>) -> anyhow::Result<Vec<PathBuf>>,
    ) -> Result<Vec<PathBuf>> {
        let (changed, cluster) = self.with_lock(|lock| {
            let changed = write(&mut lock.while_stopped())?;
            let cluster = configuration::read_topology(lock, configuration::ClusterKey::Required)?;
            Ok((changed, cluster))
        })?;
        self.status.send_modify(|status| {
            status.master = cluster.master().name.clone();
            status.shards = shard_statuses(&cluster, Phase::Stopped);
        });
        *self.cluster.lock().unwrap() = cluster;
        self.drivers.lock().unwrap().clear();
        Ok(changed)
    }
}
