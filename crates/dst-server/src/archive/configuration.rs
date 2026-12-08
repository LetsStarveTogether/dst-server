//! Reconstruct a room from native INI files and client shard indexes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::native::{self, NativeFiles};
use crate::{
    files::RoomReader,
    settings::{
        self, ClusterConfig, ClusterSettings, LevelDataOverride, ModOverrides, ModSettings,
        ShardSettings, WorkshopDownloads, WorldgenOverride, types,
    },
};

// savefileupgrades.lua moves these server modes into the world options at version 5.
fn old_mode(index: &Value) -> Option<&str> {
    match (
        index["version"].as_u64(),
        index["server"]["game_mode"].as_str(),
    ) {
        (Some(2..=4), Some(mode @ ("wilderness" | "endless"))) => Some(mode),
        _ => None,
    }
}

fn indexed_level(index: &Value) -> Result<LevelDataOverride> {
    let mut level = index["world"]["options"].clone();
    ensure!(level.is_object(), "shard index has no world options");
    let version = index["version"].as_u64();
    if version == Some(2)
        && let Some(suffix) = level["id"]
            .as_str()
            .and_then(|id| id.strip_prefix("CUSTOM_PRESET_"))
        && let Some(location @ ("forest" | "cave")) = level["location"].as_str()
    {
        let custom = format!("CUSTOM_CUSTOM PRESET {suffix}");
        level["id"] = if location == "forest" {
            "SURVIVAL_TOGETHER"
        } else {
            "DST_CAVE"
        }
        .into();
        for category in ["settings", "worldgen"] {
            level[format!("custom_{category}_id")] = json!(custom);
            level[format!("custom_{category}_name")] = level["name"].clone();
            level[format!("custom_{category}_desc")] = level["desc"].clone();
        }
    }
    if let Some(mode) = old_mode(index) {
        let overrides = &mut level["overrides"];
        ensure!(overrides.is_object(), "shard index has no world overrides");
        overrides["basicresource_regrowth"] = "always".into();
        overrides["ghostsanitydrain"] = "none".into();
        overrides["resettime"] = "none".into();
        if mode == "wilderness" {
            overrides["spawnmode"] = "scatter".into();
            overrides["ghostenabled"] = "none".into();
        } else {
            overrides["portalresurection"] = "always".into();
        }
    }
    LevelDataOverride::from_native_table(level, None)
}

fn indexed_mods(mods: Option<&Value>) -> Result<ModOverrides> {
    let mut mods = mods.cloned().unwrap_or_else(|| json!({}));
    let entries = mods.as_object_mut().context("invalid enabled_mods table")?;
    for entry in entries.values_mut().filter_map(Value::as_object_mut) {
        let key = native::mod_options_key(entry);
        if let Some(options) = entry.remove("config_data")
            && key == Some("config_data")
        {
            entry.insert("configuration_options".into(), options);
        } else if key.is_none() {
            entry.remove("configuration_options");
        }
    }
    ModOverrides::from_native_table(mods)
}

fn inherit<T: serde::de::DeserializeOwned>(
    server: &Value,
    key: &str,
    field: &mut Option<T>,
) -> Result<()> {
    if field.is_none()
        && let Some(value) = server.get(key)
    {
        *field =
            Some(T::deserialize(value).map_err(|_| anyhow::anyhow!("invalid shard server.{key}"))?);
    }
    Ok(())
}

impl NativeFiles {
    fn parse_optional<T>(
        &self,
        path: impl AsRef<Path>,
        parse: impl FnOnce(&str) -> Result<T>,
    ) -> Result<Option<T>> {
        let path = path.as_ref();
        self.entries
            .contains_key(path)
            .then(|| parse(self.text(path)?))
            .transpose()
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum Master {
    Explicit,
    Named,
    Active,
    Indexed,
    Legacy,
    Other,
}

pub(super) fn import(
    mut files: NativeFiles,
    names: &BTreeSet<String>,
    local: Option<&RoomReader>,
    read_presets: impl FnOnce(&mut NativeFiles, BTreeSet<PathBuf>) -> Result<()>,
) -> Result<NativeFiles> {
    let mut worlds = BTreeMap::new();
    let mut paths = BTreeSet::new();
    for name in names {
        let path = Path::new(name).join("worldgenoverride.lua");
        if let Some((world, enabled)) =
            files.parse_optional(path, |s| WorldgenOverride::parse_native(s, None))?
        {
            paths.extend(native::world_presets(name, world.data())?);
            worlds.insert(name.as_str(), (world, enabled));
        }
    }
    read_presets(&mut files, paths)?;
    let config = configuration(&files, names, worlds)?;
    files.normalize(config, None, native::Conversion::Import, local)
}

fn configuration(
    files: &NativeFiles,
    names: &BTreeSet<String>,
    mut worlds: BTreeMap<&str, (WorldgenOverride, Option<bool>)>,
) -> Result<ClusterConfig> {
    let names: Vec<_> = names.iter().map(String::as_str).collect();
    ensure!(!names.is_empty(), "import contains no shards");
    // Shard selection uses server.ini for dedicated rooms and shardindex for client slots.
    let dedicated = names.iter().any(|name| {
        files
            .entries
            .contains_key(&Path::new(name).join("server.ini"))
    });
    let mut shards = BTreeMap::new();
    let indexes = &files.indexes;
    let mut candidates = BTreeMap::<_, Vec<_>>::new();
    let mut active_kinds = BTreeSet::new();
    for &name in &names {
        let base = Path::new(name);
        // ClusterConfig checks field relationships after we infer roles and inherit settings.
        let settings = if dedicated {
            ShardSettings::parse_fields(files.text(&base.join("server.ini"))?)?
        } else {
            types::ShardSettings::default()
        };
        let index = indexes.get(name);
        ensure!(
            dedicated || index.is_some(),
            "shard {name} has neither server.ini nor shardindex"
        );
        let (world, enabled, presets) = if let Some((world, enabled)) = worlds.remove(name) {
            let kinds = files.preset_kinds(name, world.data())?;
            (Some(world.into_data()), enabled, kinds)
        } else {
            (None, None, [None, None])
        };
        let mut level =
            files.parse_optional(base.join("leveldataoverride.lua"), LevelDataOverride::parse)?;
        let mods = files.parse_optional(base.join("modoverrides.lua"), ModOverrides::parse)?;
        let options = index.map_or(&Value::Null, |index| &index["world"]["options"]);
        // Dedicated saves may have just a session or a location in the index.
        let minimal = options.is_null()
            || options
                .as_object()
                .is_some_and(|fields| fields.keys().all(|key| key == "location"));
        let preset = presets.into_iter().flatten().next();
        let active = preset
            .filter(|_| enabled == Some(true))
            .or_else(|| level.as_ref().map(|level| level.data().location.as_str()));
        let hint = preset.or_else(|| {
            world
                .as_ref()?
                .overrides
                .as_ref()
                .map(|overrides| overrides.kind().trim_start_matches("loaded_"))
        });
        let role = match (settings.is_master, active) {
            (Some(true), _) => Some(Master::Explicit),
            (Some(false), _) => None,
            _ if name.eq_ignore_ascii_case("Master") => Some(Master::Named),
            (_, Some("forest")) => Some(Master::Active),
            (_, None) if options["location"] == "forest" => Some(Master::Indexed),
            (_, None) if minimal && enabled != Some(false) && hint == Some("forest") => {
                Some(Master::Legacy)
            }
            _ => Some(Master::Other),
        };
        if let Some(role) = role {
            candidates.entry(role).or_default().push(name);
        }
        if enabled == Some(true) {
            active_kinds.extend(preset);
        }
        // Event servers need a base level before GetWorldgenOverride runs.
        let replaces = enabled == Some(true)
            && presets.iter().all(Option::is_some)
            && matches!(preset, Some("forest" | "cave"));
        if level.is_none()
            && !replaces
            && !(dedicated && minimal)
            && let Some(index) = index
        {
            level =
                Some(indexed_level(index).with_context(|| format!("read {name}/save/shardindex"))?);
        }
        shards.insert(
            name.to_owned(),
            types::ShardConfig {
                settings,
                world: world.map(Some),
                level: level.map(|level| Some(level.into_data())),
                mods: mods.map(ModOverrides::into_data),
            },
        );
    }
    let mut settings = files
        .parse_optional("cluster.ini", ClusterSettings::parse_fields)?
        .unwrap_or_default();
    if dedicated && let Some(enabled) = settings.shard_enabled {
        crate::configuration::check_native_roles(
            enabled,
            shards.values().map(|shard| shard.settings.is_master),
        )?;
    }
    let (role, best) = candidates
        .first_key_value()
        .context("import has no master candidate")?;
    ensure!(
        *role != Master::Explicit || best.len() == 1,
        "import has multiple master shards"
    );
    let [master] = best.as_slice() else {
        anyhow::bail!(
            "cannot identify exactly one master shard; provide SHARD.is_master in server.ini"
        );
    };
    let master = *master;
    if let Some(index) = indexes.get(master) {
        let server = &index["server"];
        if old_mode(index).is_some() {
            settings.game_mode.get_or_insert_with(|| "survival".into());
        }
        inherit(server, "name", &mut settings.cluster_name)?;
        inherit(server, "description", &mut settings.cluster_description)?;
        inherit(server, "game_mode", &mut settings.game_mode)?;
        inherit(server, "server_language", &mut settings.cluster_language)?;
        inherit(server, "pvp", &mut settings.pvp)?;
        inherit(server, "max_players", &mut settings.max_players)?;
        if settings.offline_cluster.is_none()
            && let Some(value) = server.get("online_mode")
        {
            let online = value
                .as_bool()
                .context("shard online_mode must be boolean")?;
            settings.offline_cluster = Some(!online);
        }
        if settings.lan_only_cluster.is_none()
            && let Some(value) = server.get("privacy_type")
        {
            let privacy = value
                .as_u64()
                .context("shard privacy_type must be an integer")?;
            settings.lan_only_cluster = Some(privacy == 2);
        }
    }
    if let Some(event) = settings
        .game_mode
        .as_deref()
        .and_then(settings::event_game_mode)
    {
        ensure!(
            active_kinds.iter().all(|kind| *kind == event),
            "world preset conflicts with {event}"
        );
    }
    settings
        .master_ip
        .get_or_insert_with(|| Some("127.0.0.1".into()));
    settings.cluster_key = None;
    let cluster_port = settings.master_port();
    let mut ports: BTreeSet<u64> = shards
        .values()
        .flat_map(|shard| {
            let settings = &shard.settings;
            [
                settings.server_port,
                settings.master_server_port,
                Some(settings.master_port().unwrap_or(cluster_port)),
            ]
            .into_iter()
            .flatten()
        })
        .collect();
    let defaults = types::ShardSettings::default();
    let mut order = names;
    order.sort_by_key(|name| *name != master);
    let enabled_mods = |name: &str| {
        indexes
            .get(name)
            .and_then(|index| index.get("enabled_mods"))
    };
    for name in order {
        let shard = shards.get_mut(name).unwrap();
        let settings = &mut shard.settings;
        settings.is_master = Some(name == master);
        settings.name.get_or_insert_with(|| Some(name.to_owned()));
        for (field, start) in [
            (&mut settings.server_port, defaults.server_port()),
            (
                &mut settings.master_server_port,
                defaults.master_server_port(),
            ),
        ] {
            if field.is_none() {
                let port = (start..=u16::MAX as u64)
                    .find(|port| ports.insert(*port))
                    .context("no available shard port")?;
                *field = Some(port);
            }
        }
        // Import detects player names directly; stale index/INI encoding flags are irrelevant.
        settings.encode_user_path = Some(false);
        settings.cluster_key = None;
        if shard.mods.is_none() {
            let mut mods = enabled_mods(name);
            if !dedicated && mods.is_none_or(|mods| mods.as_object().is_some_and(|m| m.is_empty()))
            {
                mods = enabled_mods(master);
            }
            shard.mods = Some(indexed_mods(mods)?.into_data());
        }
    }
    ClusterConfig::from_data(types::ClusterConfig {
        settings: Some(settings),
        shards,
        mod_settings: files
            .parse_optional("mods/modsettings.lua", ModSettings::parse)?
            .map(ModSettings::into_data),
        downloads: files
            .parse_optional(crate::mods::SETUP, WorkshopDownloads::parse)?
            .map(WorkshopDownloads::into_data),
        adminlist: None,
        blocklist: None,
        token: None,
        whitelist: None,
    })
}
