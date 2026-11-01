//! Player-facing fields selected from room configuration, independent of runtime state.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Context;
use serde::Serialize;

use super::Room;
use crate::{configuration::validate_host, policy::DailyWindow, settings::preset_kind};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RoomInfo {
    pub number: u16,
    pub name: Option<String>,
    pub template: Option<String>,
    pub game_mode: String,
    pub max_players: u64,
    pub pvp: bool,
    pub pause_when_empty: bool,
    pub password_required: bool,
    pub timezone: String,
    pub schedule: Vec<DailyWindow>,
    pub idle_regeneration: bool,
    pub workshop_ids: BTreeSet<u64>,
    /// Keyed by shard directory, even when the in-game name is absent.
    pub shards: BTreeMap<String, ShardInfo>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ShardInfo {
    pub name: Option<String>,
    pub is_master: bool,
    pub world_kind: Option<String>,
    pub settings_preset: Option<String>,
    pub worldgen_preset: Option<String>,
    /// Host UDP port mapped to this shard's game port.
    pub game_port: Option<u16>,
    pub connect_code: Option<String>,
}

impl Room {
    /// Join codes use only the supplied host and published game ports.
    pub fn public_info(&self, address: Option<&str>) -> crate::Result<RoomInfo> {
        self.validate()?;
        if let Some(address) = address {
            validate_host(address).context("invalid connection address")?;
        }
        let cluster = self.cluster.data();
        let settings = cluster.settings();
        let ports: BTreeMap<_, _> = self
            .deployment
            .ports
            .iter()
            .map(|port| (u64::from(port.container), port.host))
            .collect();
        let mut shards = BTreeMap::new();
        for (directory, shard) in &cluster.shards {
            let game_port = ports.get(&shard.settings.server_port()).copied();
            let world = shard
                .world
                .as_ref()
                .and_then(Option::as_ref)
                .filter(|world| world.enabled());
            let settings_preset = world.and_then(|world| world.settings_preset());
            let worldgen_preset = world.and_then(|world| world.worldgen_preset());
            let level = shard.level.as_ref().and_then(Option::as_ref);
            let overrides = world.and_then(|world| world.overrides.as_ref());
            let world_kind = worldgen_preset
                .as_deref()
                .and_then(preset_kind)
                .or_else(|| settings_preset.as_deref().and_then(preset_kind))
                .or_else(|| level.map(|level| level.location.as_str()))
                .or_else(|| overrides.map(|values| values.kind().trim_start_matches("loaded_")))
                .or_else(|| world.map(|_| "world"))
                .map(str::to_owned);
            shards.insert(
                directory.clone(),
                ShardInfo {
                    name: shard.settings.name(),
                    is_master: shard.settings.is_master(),
                    world_kind,
                    settings_preset,
                    worldgen_preset,
                    game_port,
                    connect_code: address
                        .zip(game_port)
                        .map(|(host, port)| format!("c_connect('{host}', {port})")),
                },
            );
        }
        Ok(RoomInfo {
            number: self.number,
            name: settings.cluster_name(),
            template: self.template.clone(),
            game_mode: settings.game_mode(),
            max_players: settings.max_players(),
            pvp: settings.pvp(),
            pause_when_empty: settings.pause_when_empty(),
            password_required: settings
                .cluster_password()
                .is_some_and(|value| !value.is_empty()),
            timezone: self.policy.timezone.clone(),
            schedule: self.policy.schedule.clone(),
            idle_regeneration: self.policy.idle_regeneration,
            workshop_ids: if settings.mods_enabled() {
                cluster.enabled_items()
            } else {
                BTreeSet::new()
            },
            shards,
        })
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use crate::rooms::{Catalog, Room, RoomStore};

    #[test]
    fn world_kind_survives_native_round_trip() -> anyhow::Result<()> {
        let directory = tempfile::tempdir()?;
        let store = RoomStore::new(directory.path());
        for (world, kind) in [
            (json!({"worldgen_preset": "MOD_SKY"}), Some("world")),
            (json!({"settings_preset": "MOD_SKY"}), Some("world")),
            (json!({}), Some("world")),
            (json!({"worldgen_preset": "DST_CAVE"}), Some("cave")),
            (
                json!({"overrides": {"kind": "custom", "values": {}}}),
                Some("custom"),
            ),
            (json!({"enabled": false}), None),
            (json!(null), None),
        ] {
            let room = Room::from_value(json!({
                "number": 7, "cluster": {"shards": {"main": {"settings": {}, "world": world}}}
            }))?;
            let before = room.public_info(None)?;
            assert_eq!(before.shards["main"].world_kind.as_deref(), kind, "{world}");
            store.save(&room)?;
            assert_eq!(store.load(7)?.public_info(None)?, before, "{world}");
        }
        Ok(())
    }

    #[test]
    fn public_info_selects_only_player_fields_and_matches_published_game_ports() {
        let room = Room::from_value(json!({
            "number": 299, "template": "custom",
            "cluster": {
                "settings": {
                    "cluster_name": "Friends", "max_players": 8, "pvp": true,
                    "cluster_password": "secret", "cluster_key": "shared",
                    "master_ip": "10.0.0.4", "steam_group_id": 987
                },
                "adminlist": "KU_private", "token": "private-token",
                "downloads": {"items": [44]},
                "mod_settings": {"force_enabled": ["33", "local"]},
                "shards": {
                    "Home": {
                        "settings": {},
                        "world": {"settings_preset": "ENDLESS"},
                        "mods": {"entries": {
                            "workshop-22": {
                                "enabled": true, "configuration_options": {"key": "private"}
                            },
                            "workshop-55": {"enabled": false}
                        }}
                    },
                    "Below": {
                        "settings": {
                            "name": "Lower", "is_master": false,
                            "server_port": 11000, "master_server_port": 27017
                        },
                        "world": {"enabled": false, "worldgen_preset": "DST_CAVE"}
                    }
                }
            },
            "deployment": {
                "environment": {"API_KEY": "private"},
                "ports": [{"container": 27017, "host": 31001}, {"container": 10999, "host": 31002}]
            },
            "policy": {
                "timezone": "UTC", "schedule": [{"start": "23:45", "end": "04:30"}],
                "idle_regeneration": true
            }
        }))
        .unwrap();
        let info = room.public_info(Some("play.example.org")).unwrap();
        assert_eq!(
            serde_json::to_value(info).unwrap(),
            json!({
                "number": 299, "name": "Friends", "template": "custom", "game_mode": "survival",
                "max_players": 8, "pvp": true, "pause_when_empty": false, "password_required": true,
                "timezone": "UTC", "schedule": [{"start": "23:45", "end": "04:30"}],
                "idle_regeneration": true,
                "workshop_ids": [22, 33],
                "shards": {
                    "Home": {
                        "name": null, "is_master": true, "world_kind": "forest",
                        "settings_preset": "ENDLESS", "worldgen_preset": null,
                        "game_port": 31002, "connect_code": "c_connect('play.example.org', 31002)"
                    },
                    "Below": {
                        "name": "Lower", "is_master": false, "world_kind": null,
                        "settings_preset": null, "worldgen_preset": null,
                        "game_port": null, "connect_code": null
                    }
                }
            })
        );
        let disabled = room
            .edit("/cluster/settings/mods_enabled", json!(false), false)
            .unwrap();
        assert!(disabled.public_info(None).unwrap().workshop_ids.is_empty());
    }

    #[test]
    fn connect_codes_require_an_explicit_safe_host() {
        let room = Catalog::lst().fleet_room(16, None, None).unwrap();
        let info = room.public_info(None).unwrap();
        assert_eq!(info.shards["forest"].game_port, Some(30160));
        assert_eq!(info.shards["cave"].game_port, Some(30162));
        assert!(
            info.shards
                .values()
                .all(|shard| shard.connect_code.is_none())
        );
        for address in [
            "",
            "host:31000",
            "host'); quit() --",
            "host\nother",
            "https://host",
        ] {
            assert!(room.public_info(Some(address)).is_err());
        }
    }
}
