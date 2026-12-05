//! Reconstruct a room from native INI files and client shard indexes.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::native::{self, NativeFiles};
use crate::{
    files::RoomReader,
    maps::Location,
    settings::{
        self, ClusterConfig, ClusterSettings, LevelDataOverride, ModOverrides, ModSettings,
        ShardSettings, WorkshopDownloads, WorldgenOverride, types,
    },
};

fn base_preset(location: &Value) -> Option<&'static str> {
    match location.as_str()? {
        "forest" => Some(Location::Surface.preset()),
        "cave" => Some(Location::Cave.preset()),
        _ => None,
    }
}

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

fn indexed_level(index: &Value, kind: Option<&str>) -> Result<LevelDataOverride> {
    let mut level = index["world"]["options"].clone();
    ensure!(level.is_object(), "shard index has no world options");
    let version = index["version"].as_u64();
    if version == Some(2)
        && let Some(suffix) = level["id"]
            .as_str()
            .and_then(|id| id.strip_prefix("CUSTOM_PRESET_"))
        && let Some(preset) = base_preset(&level["location"])
    {
        let custom = format!("CUSTOM_CUSTOM PRESET {suffix}");
        level["id"] = preset.into();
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
    LevelDataOverride::from_native_table(level, kind)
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

pub(crate) fn inherit_server(
    settings: &mut types::ClusterSettings,
    index: &Value,
    include_access: bool,
) -> Result<()> {
    let server = &index["server"];
    if old_mode(index).is_some() {
        settings.game_mode.get_or_insert_with(|| "survival".into());
    }
    // Old dedicated saves can have placeholders instead of lobby text.
    if include_access || server["name"].is_string() {
        inherit(server, "name", &mut settings.cluster_name)?;
    }
    if include_access || server["description"].is_string() {
        inherit(server, "description", &mut settings.cluster_description)?;
    }
    inherit(server, "game_mode", &mut settings.game_mode)?;
    inherit(server, "server_language", &mut settings.cluster_language)?;
    inherit(server, "pvp", &mut settings.pvp)?;
    inherit(server, "max_players", &mut settings.max_players)?;
    if include_access {
        inherit(server, "password", &mut settings.cluster_password)?;
        inherit(server, "cluster_key", &mut settings.cluster_key)?;
        if server["privacy_type"] == 3 {
            let clan = &server["clan"];
            inherit(clan, "only", &mut settings.steam_group_only)?;
            inherit(clan, "admin", &mut settings.steam_group_admins)?;
            if settings.steam_group_id.is_none()
                && let Some(id) = clan.get("id")
            {
                settings.steam_group_id = Some(
                    id.as_u64()
                        .or_else(|| id.as_str()?.parse().ok())
                        .context("invalid Steam group ID")?,
                );
            }
        }
    }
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
    Ok(())
}

// A restored index must supply the same fallbacks without copying local credentials.
pub(super) fn retained_server(settings: &types::ClusterSettings) -> Value {
    let mut server = json!({
        "name": settings.cluster_name,
        "description": settings.cluster_description,
        "game_mode": settings.game_mode,
        "server_language": settings.cluster_language,
        "pvp": settings.pvp,
        "max_players": settings.max_players,
        "online_mode": settings.offline_cluster.map(|offline| !offline),
        "privacy_type": settings.lan_only_cluster.map(|lan| if lan { 2 } else { 0 }),
    });
    server.as_object_mut().unwrap().retain(|_, v| !v.is_null());
    server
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
    let config = configuration(
        &mut files,
        names,
        read_presets,
        true,
        &BTreeMap::new(),
        &BTreeMap::new(),
    )?;
    files.normalize(config, None, native::Conversion::Import, local)
}

/// Client save slots have no server.ini. Infer the room from their shard indexes.
pub(crate) fn read_config(
    entries: crate::config::ConfigFiles,
    world_kinds: &BTreeMap<String, String>,
    level_kinds: &BTreeMap<String, String>,
    mut add: impl FnMut(&mut crate::config::ConfigFiles, PathBuf) -> Result<()>,
) -> Result<ClusterConfig> {
    let names = native::memory_shards(&entries)?;
    let mut files = NativeFiles::from_config(entries, &names)?;
    configuration(
        &mut files,
        &names,
        |files, paths| {
            paths
                .into_iter()
                .try_for_each(|path| add(&mut files.entries, path))
        },
        false,
        world_kinds,
        level_kinds,
    )
}

pub(super) fn world_override(
    name: &str,
    source: &str,
    kind: Option<&str>,
    presets: &mut BTreeSet<PathBuf>,
) -> Result<(Option<types::WorldgenOverride>, Option<bool>)> {
    if settings::is_clear_override(source) {
        return Ok((None, None));
    }
    let (world, enabled) = WorldgenOverride::parse_native(source, kind)?;
    presets.extend(native::world_presets(name, world.data())?);
    Ok((Some(world.into_data()), enabled))
}

fn configuration(
    files: &mut NativeFiles,
    names: &BTreeSet<String>,
    read_presets: impl FnOnce(&mut NativeFiles, BTreeSet<PathBuf>) -> Result<()>,
    importing: bool,
    world_kinds: &BTreeMap<String, String>,
    level_kinds: &BTreeMap<String, String>,
) -> Result<ClusterConfig> {
    let mut worlds = Vec::new();
    let mut paths = BTreeSet::new();
    for name in names {
        let path = Path::new(name).join("worldgenoverride.lua");
        let kind = world_kinds.get(name).map(String::as_str);
        let mut enabled = None;
        let world = files.parse_optional(path, |s| {
            let (world, switch) = world_override(name, s, kind, &mut paths)?;
            enabled = switch;
            Ok(world)
        })?;
        worlds.push((name.as_str(), world, enabled));
    }
    read_presets(files, paths)?;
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
    for (name, mut world, enabled) in worlds {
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
        let declared = world.as_ref().and_then(Option::as_ref);
        let presets = match declared {
            Some(world) => files.preset_kinds(name, world)?,
            None => [None, None],
        };
        let level_kind = level_kinds.get(name).map(String::as_str);
        let mut level = files.parse_optional(base.join("leveldataoverride.lua"), |s| {
            (!settings::is_clear_override(s))
                .then(|| {
                    LevelDataOverride::parse_with_kind(s, level_kind)
                        .map(LevelDataOverride::into_data)
                })
                .transpose()
        })?;
        let mods = files.parse_optional(base.join("modoverrides.lua"), ModOverrides::parse)?;
        let options = index.map_or(&Value::Null, |index| &index["world"]["options"]);
        // Dedicated saves may have just a session or a location in the index.
        let minimal = options.is_null()
            || options
                .as_object()
                .is_some_and(|fields| fields.keys().all(|key| key == "location"));
        let preset = presets.into_iter().flatten().next();
        let active = preset.filter(|_| enabled == Some(true)).or(match &level {
            Some(Some(level)) => Some(level.location.as_str()),
            _ => None,
        });
        let hint = preset.or_else(|| {
            declared?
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
            && let Some(index) = index
        {
            if minimal && !dedicated && world.is_none() && !options["location"].is_null() {
                let preset = base_preset(&options["location"])
                    .with_context(|| format!("unknown world location in {name}/save/shardindex"))?;
                world = Some(Some(types::WorldgenOverride {
                    worldgen_preset: Some(Some(preset.into())),
                    settings_preset: Some(Some(preset.into())),
                    ..Default::default()
                }));
            } else if !minimal || (importing && !dedicated) {
                let saved = indexed_level(index, level_kind)
                    .with_context(|| format!("read {name}/save/shardindex"))?;
                level = Some(Some(saved.into_data()));
            }
        }
        shards.insert(
            name.to_owned(),
            types::ShardConfig {
                settings,
                world,
                level,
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
        inherit_server(&mut settings, index, !importing && !dedicated)?;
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
    if importing {
        settings.cluster_key = None;
    }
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
    let mut order: Vec<_> = shards.iter_mut().collect();
    order.sort_by_key(|(name, _)| name.as_str() != master);
    for (name, shard) in order {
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
        if importing {
            // Import detects player names directly, independent of stale encoding flags.
            settings.encode_user_path = Some(false);
            settings.cluster_key = None;
        } else if let Some(index) = indexes.get(name) {
            inherit(
                &index["server"],
                "encode_user_path",
                &mut settings.encode_user_path,
            )?;
            // shardsaveindex.lua opens client player paths with encode_user_path == true.
            settings.encode_user_path.get_or_insert(false);
        }
        if shard.mods.is_none() {
            // Only client slots load Mods from the saved index.
            let enabled = |name: &str| indexes.get(name)?.get("enabled_mods");
            let mods = if dedicated {
                None
            } else {
                enabled(name)
                    .filter(|value| !value.as_object().is_some_and(|m| m.is_empty()))
                    .or_else(|| enabled(master))
            };
            if importing || mods.is_some() {
                shard.mods = Some(indexed_mods(mods)?.into_data());
            }
        }
    }
    let mut config = types::ClusterConfig {
        settings: Some(settings),
        shards,
        mod_settings: files
            .parse_optional("mods/modsettings.lua", ModSettings::parse)?
            .map(ModSettings::into_data),
        ..Default::default()
    };
    if importing {
        config.downloads = files
            .parse_optional(crate::mods::SETUP, WorkshopDownloads::parse)?
            .map(WorkshopDownloads::into_data);
    } else {
        config.downloads = files
            .parse_optional(crate::mods::SETUP, |s| {
                WorkshopDownloads::read_extras(s, &config)
            })?
            .flatten();
        ClusterConfig::read_access(&files.entries, &mut config)?;
    }
    ClusterConfig::from_data(config)
}
