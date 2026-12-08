//! Typed, sparse configuration and native file adapters.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::{Map, Value, json};

use crate::{
    configuration,
    files::{self, FileChanges, StoppedRoom},
    lua,
};

mod checks;
mod native;
pub mod types;

use checks::Check;
use types::Resolve;

pub const PERMISSION_FIELDS: [&str; 3] = ["adminlist", "whitelist", "blocklist"];

/// A file and a diagnostic that can be shown without exposing native configuration values.
#[derive(Debug, thiserror::Error)]
#[error("{path}: {message}")]
pub(crate) struct NativeFileIssue {
    pub path: PathBuf,
    pub message: String,
}

impl NativeFileIssue {
    pub(crate) fn new(path: impl Into<PathBuf>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            message: message.into(),
        }
    }
}

/// Forge and Gorge each use distinct world and inventory rules.
pub(crate) fn event_game_mode(mode: &str) -> Option<&str> {
    matches!(mode, "lavaarena" | "quagmire").then_some(mode)
}

fn object(value: &Value) -> Result<&Map<String, Value>> {
    value.as_object().context("configuration must be an object")
}

fn check_input(value: &Value) -> Result<()> {
    let mut stack = vec![(value, 0)];
    let mut nodes = 0;
    while let Some((value, depth)) = stack.pop() {
        nodes += 1;
        ensure!(
            depth <= lua::MAX_NESTING && nodes <= lua::MAX_TOKENS,
            "configuration exceeds its complexity limit"
        );
        match value {
            Value::Object(fields) => stack.extend(fields.values().map(|value| (value, depth + 1))),
            Value::Array(items) => stack.extend(items.iter().map(|value| (value, depth + 1))),
            _ => {}
        }
    }
    ensure!(
        serde_json::to_vec(value)?.len() <= files::MAX_CONFIG_BYTES,
        "configuration exceeds the byte limit"
    );
    Ok(())
}

pub fn redact(mut value: Value) -> Value {
    fn walk(value: &mut Value) {
        match value {
            Value::Object(fields) => {
                for (key, value) in fields {
                    let secret =
                        matches!(key.as_str(), "token" | "cluster_key" | "cluster_password")
                            || key.starts_with("OTEL_EXPORTER_OTLP_") && key.ends_with("_HEADERS")
                            || key
                                .rsplit_once('_')
                                .is_some_and(|(_, suffix)| suffix.eq_ignore_ascii_case("proxy"))
                                && value.as_str().is_some_and(|proxy| proxy.contains('@'));
                    if secret && !value.is_null() {
                        *value = Value::String("**********".into());
                    } else {
                        walk(value);
                    }
                }
            }
            Value::Array(items) => {
                for value in items {
                    walk(value);
                }
            }
            _ => {}
        }
    }
    walk(&mut value);
    value
}

macro_rules! configuration_models {
    ($($name:ident => $wire:literal),+ $(,)?) => {
        $(
            #[derive(Clone, PartialEq)]
            pub struct $name(types::$name);

            impl $name {
                pub fn from_value(value: Value) -> Result<Self> {
                    Self::from_ref(&value)
                }

                pub fn from_ref(value: &Value) -> Result<Self> {
                    check_input(value)?;
                    let data: types::$name = crate::validation::decode(value)
                        .map_err(|error| anyhow::anyhow!("invalid {} at {}", $wire, error.path))?;
                    data.check()?;
                    Ok(Self(data))
                }

                pub fn data(&self) -> &types::$name { &self.0 }
                pub fn into_data(self) -> types::$name { self.0 }
                pub fn as_value(&self) -> Value {
                    serde_json::to_value(&self.0).expect("serializable configuration")
                }
                pub fn into_value(self) -> Value {
                    serde_json::to_value(self.0).expect("serializable configuration")
                }
                pub fn resolved(&self) -> Value { self.0.resolved() }
            }

            impl std::fmt::Debug for $name {
                fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    redact(self.as_value()).fmt(formatter)
                }
            }

            impl Serialize for $name {
                fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
                    redact(self.as_value()).serialize(serializer)
                }
            }

            impl<'de> Deserialize<'de> for $name {
                fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
                    Self::from_value(Value::deserialize(deserializer)?).map_err(serde::de::Error::custom)
                }
            }
        )+

        pub fn validate(name: &str, value: &Value) -> Result<()> {
            match name {
                $($wire => $name::from_ref(value).map(|_| ()),)+
                _ => bail!("unknown configuration model"),
            }
        }

        /// Apply model defaults. A preset keeps its explicit fields until it is built.
        pub fn resolved(name: &str, value: &Value) -> Result<Value> {
            match name {
                $($wire => $name::from_ref(value).map(|model| model.resolved()),)+
                _ => bail!("unknown configuration model"),
            }
        }
    };
}

configuration_models! {
    ClusterConfig => "ClusterConfig",
    ClusterSettings => "ClusterSettings",
    ShardConfig => "ShardConfig",
    ShardSettings => "ShardSettings",
    RoomPreset => "RoomPreset",
    WorldgenOverride => "WorldgenOverride",
    LevelDataOverride => "LevelDataOverride",
    ModOverride => "ModOverride",
    ModOverrides => "ModOverrides",
    ModSettings => "ModSettings",
    WorkshopDownloads => "WorkshopDownloads",
    WorldOverrides => "WorldOverrides",
    ForestOverrides => "ForestOverrides",
    CaveOverrides => "CaveOverrides",
    QuagmireOverrides => "QuagmireOverrides",
    LavaArenaOverrides => "LavaArenaOverrides",
    CustomWorldOverrides => "CustomWorldOverrides",
    LoadedForestOverrides => "_LoadedForestOverrides",
    LoadedCaveOverrides => "_LoadedCaveOverrides",
}

pub(crate) fn preset_kind(preset: &str) -> Option<&'static str> {
    match preset.to_ascii_uppercase().as_str() {
        "SURVIVAL_TOGETHER"
        | "RELAXED"
        | "ENDLESS"
        | "WILDERNESS"
        | "LIGHTS_OUT"
        | "COMPLETE_DARKNESS"
        | "TERRARIA"
        | "SURVIVAL_TOGETHER_CLASSIC"
        | "SURVIVAL_DEFAULT_PLUS"
        | "MOD_MISSING" => Some("forest"),
        "DST_CAVE" | "DST_CAVE_PLUS" | "TERRARIA_CAVE" => Some("cave"),
        "QUAGMIRE" => Some("quagmire"),
        "LAVAARENA" => Some("lavaarena"),
        _ => None,
    }
}

fn validate_world_values(values: &Value) -> Result<()> {
    for value in object(values)?.values() {
        ensure!(
            !value.is_array() && !value.is_object(),
            "world overrides require scalar values"
        );
    }
    let mut values = object(values)?.clone();
    values.retain(|_, value| !value.is_null());
    lua::render_literal(&Value::Object(values))?;
    Ok(())
}

pub(crate) fn validate_mod_name(name: &str) -> Result<()> {
    ensure!(
        !name.is_empty()
            && name.len() <= 255
            && !matches!(name, "." | "..")
            && !name.eq_ignore_ascii_case("client_mods_disabled")
            && !name.contains(['\0', '/', '\\', '\r', '\n']),
        "unsafe Mod name"
    );
    if let Some(id) = name.strip_prefix("workshop-") {
        workshop_id(id)?;
    }
    Ok(())
}

pub(crate) fn workshop_id(value: &str) -> Result<u64> {
    ensure!(
        !value.is_empty()
            && !value.starts_with('0')
            && value.bytes().all(|byte| byte.is_ascii_digit()),
        "Workshop id must be a positive decimal uint64"
    );
    value.parse().context("Workshop id exceeds uint64")
}

pub fn parse_ini(model: &str, source: &str) -> Result<Value> {
    match model {
        "ClusterSettings" => Ok(ClusterSettings::parse(source)?.into_value()),
        "ShardSettings" => Ok(ShardSettings::parse(source)?.into_value()),
        _ => bail!("unknown INI model"),
    }
}

pub fn render_ini(model: &str, sparse: &Value, multi: bool) -> Result<String> {
    match model {
        "ClusterSettings" => ClusterSettings::from_ref(sparse)?.render(multi),
        "ShardSettings" => ShardSettings::from_ref(sparse)?.render(multi),
        _ => bail!("unknown INI model"),
    }
}

fn render_ini_fields(spec: &[(&str, &[&str])], value: Value) -> Result<String> {
    let mut sections = Vec::new();
    for (section, fields) in spec {
        let mut lines = Vec::new();
        for field in *fields {
            if let Some(value) = value.get(*field).filter(|value| !value.is_null()) {
                let text = value
                    .as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| value.to_string());
                lines.push(format!("{field} = {text}"));
            }
        }
        if !lines.is_empty() {
            sections.push(format!("[{section}]\n{}", lines.join("\n")));
        }
    }
    let source = sections.join("\n\n");
    ensure!(
        source.len() < files::MAX_FILE_BYTES,
        "INI configuration exceeds the byte limit"
    );
    Ok(if source.is_empty() {
        source
    } else {
        format!("{source}\n")
    })
}

impl ClusterSettings {
    pub fn parse(source: &str) -> Result<Self> {
        let settings = Self::parse_fields(source)?;
        settings.check()?;
        Ok(Self(settings))
    }

    pub(crate) fn parse_fields(source: &str) -> Result<types::ClusterSettings> {
        types::ClusterSettings::from_ini_fields(
            configuration::Ini::parse(Path::new("cluster.ini"), source, Some(false))?
                .into_sections(),
        )
    }

    pub fn render(&self, multi: bool) -> Result<String> {
        let settings = Self(self.0.clone().for_shards(multi));
        render_ini_fields(types::ClusterSettings::SECTIONS, settings.into_value())
    }
}
impl ShardSettings {
    pub fn parse(source: &str) -> Result<Self> {
        let settings = Self::parse_fields(source)?;
        settings.check()?;
        Ok(Self(settings))
    }

    pub(crate) fn parse_fields(source: &str) -> Result<types::ShardSettings> {
        types::ShardSettings::from_ini_fields(
            configuration::Ini::parse(Path::new("server.ini"), source, Some(true))?.into_sections(),
        )
    }

    pub fn render(&self, multi: bool) -> Result<String> {
        let mut value = self.as_value();
        value["encode_user_path"] = json!(self.0.encode_user_path());
        if multi {
            value["is_master"] = json!(self.0.is_master());
        }
        render_ini_fields(types::ShardSettings::SECTIONS, value)
    }
}

impl ModOverrides {
    pub fn parse(source: &str) -> Result<Self> {
        Self::from_native_table(lua::parse_return_table(source)?)
    }
    pub(crate) fn from_native_table(value: Value) -> Result<Self> {
        let Value::Object(mut table) = value else {
            bail!("configuration must be an object");
        };
        let client = table.remove("client_mods_disabled");
        let mut value = Value::from_iter([("entries", Value::Object(table))]);
        if let Some(client) = client {
            value["client_mods_disabled"] = client;
        }
        Self::from_value(value)
    }
    pub fn render(&self) -> Result<String> {
        self.0.render()
    }
    pub fn workshop_items(&self) -> BTreeSet<u64> {
        self.0.workshop_items().collect()
    }
}

impl types::ModOverrides {
    fn render(&self) -> Result<String> {
        let mut entries = Map::new();
        for (name, entry) in self.entries.iter().flatten() {
            let mut entry = serde_json::to_value(entry)?;
            entry
                .as_object_mut()
                .expect("validated Mod entry")
                .retain(|key, value| {
                    !value.is_null()
                        && !(key == "configuration_options"
                            && value.as_object().is_some_and(Map::is_empty))
                });
            entries.insert(name.clone(), entry);
        }
        if let Some(disabled) = self.client_mods_disabled() {
            entries.insert("client_mods_disabled".into(), json!(disabled));
        }
        files::render_lua_table(&Value::Object(entries))
    }
    fn workshop_items(&self) -> impl Iterator<Item = u64> {
        self.entries
            .iter()
            .flatten()
            .filter(|(_, value)| value.enabled() == Some(true))
            .filter_map(|(name, _)| {
                name.strip_prefix("workshop-")
                    .and_then(|id| id.parse().ok())
            })
    }
}

const MOD_FUNCTIONS: [(&str, &str); 4] = [
    ("EnableModDebugPrint", "debug_print"),
    ("EnableModError", "mod_errors"),
    ("DisableModDisabling", "disable_mod_disabling"),
    ("DisableLocalModWarning", "disable_local_mod_warning"),
];

impl ModSettings {
    pub fn parse(source: &str) -> Result<Self> {
        let mut value = json!({});
        let mut enabled = BTreeSet::new();
        for (function, arguments) in lua::literal_calls(source)? {
            if function == "ForceEnableMod" {
                ensure!(arguments.len() == 1, "ForceEnableMod requires one string");
                enabled.insert(
                    arguments[0]
                        .as_str()
                        .context("ForceEnableMod requires one string")?
                        .to_owned(),
                );
            } else if let Some((_, field)) =
                MOD_FUNCTIONS.iter().find(|(name, _)| *name == function)
            {
                ensure!(
                    arguments.is_empty(),
                    "Mod flag functions accept no arguments"
                );
                value[*field] = json!(true);
            } else {
                bail!("unsupported Mod settings function");
            }
        }
        if !enabled.is_empty() {
            value["force_enabled"] = json!(enabled);
        }
        Self::from_value(value)
    }
    pub fn render(&self) -> Result<String> {
        let mut output = String::new();
        let names: BTreeSet<_> = self.0.force_enabled.iter().flatten().collect();
        for name in names {
            output.push_str("ForceEnableMod(");
            lua::render_string(name, &mut output)?;
            output.push_str(")\n");
        }
        for (function, enabled) in [
            ("EnableModDebugPrint", self.0.debug_print()),
            ("EnableModError", self.0.mod_errors()),
            ("DisableModDisabling", self.0.disable_mod_disabling()),
            ("DisableLocalModWarning", self.0.disable_local_mod_warning()),
        ] {
            if enabled {
                writeln!(output, "{function}()")?;
            }
        }
        lua::literal_calls(&output)?;
        Ok(output)
    }
    pub fn workshop_items(&self) -> BTreeSet<u64> {
        self.0
            .force_enabled
            .iter()
            .flatten()
            .filter_map(|name| workshop_id(name.strip_prefix("workshop-").unwrap_or(name)).ok())
            .collect()
    }
}

impl WorkshopDownloads {
    // The native file lists each item once, including Mods enabled by this room.
    fn exclude_enabled(&mut self, enabled: &BTreeSet<u64>) {
        if let Some(items) = &mut self.0.items {
            items.retain(|id| !enabled.contains(id));
        }
    }

    pub fn parse(source: &str) -> Result<Self> {
        let mut items = BTreeSet::new();
        let mut collections = BTreeSet::new();
        for (function, arguments) in lua::literal_calls(source)? {
            ensure!(
                arguments.len() == 1,
                "Workshop setup requires one string id"
            );
            let id = arguments[0]
                .as_str()
                .context("Workshop id must be a string")?;
            match function.as_str() {
                "ServerModSetup" if id.is_empty() => {}
                "ServerModSetup" => {
                    items.insert(workshop_id(id)?);
                }
                "ServerModCollectionSetup" => {
                    collections.insert(workshop_id(id)?);
                }
                _ => bail!("unsupported Workshop setup function"),
            }
        }
        Self::from_value(json!({"items":items,"collections":collections}))
    }
    pub fn render(&self) -> Result<String> {
        let mut output = String::new();
        for (ids, function) in [
            (&self.0.items, "ServerModSetup"),
            (&self.0.collections, "ServerModCollectionSetup"),
        ] {
            let ids: BTreeSet<_> = ids.iter().flatten().collect();
            for id in ids {
                writeln!(output, "{function}(\"{id}\")")?;
            }
        }
        lua::literal_calls(&output)?;
        Ok(output)
    }
}

fn worldgen_kind(table: &Map<String, Value>, overrides: &Value) -> &'static str {
    let presets = ["worldgen_preset", "settings_preset"]
        .map(|field| table.get(field).and_then(Value::as_str));
    if let Some(kind) = presets.into_iter().flatten().find_map(preset_kind) {
        return match kind {
            "forest" if ForestOverrides::from_ref(overrides).is_err() => "loaded_forest",
            "cave" if CaveOverrides::from_ref(overrides).is_err() => "loaded_cave",
            kind => kind,
        };
    }
    if overrides.as_object().is_some_and(Map::is_empty) {
        return "world";
    }
    if presets.iter().any(Option::is_some) {
        return "custom";
    }
    let mut candidates = [
        ("forest", ForestOverrides::from_ref(overrides).is_ok()),
        ("cave", CaveOverrides::from_ref(overrides).is_ok()),
        ("quagmire", QuagmireOverrides::from_ref(overrides).is_ok()),
        ("lavaarena", LavaArenaOverrides::from_ref(overrides).is_ok()),
    ]
    .into_iter()
    .filter_map(|(kind, valid)| valid.then_some(kind));
    match (candidates.next(), candidates.next()) {
        (Some(only), None) => only,
        _ => "custom",
    }
}

fn level_kind(location: &str) -> &'static str {
    match location {
        "forest" => "loaded_forest",
        "cave" => "loaded_cave",
        "quagmire" => "quagmire",
        "lavaarena" => "lavaarena",
        _ => "custom",
    }
}

// The game reads only the returned table. Some SDK models share the same native fields.
const OVERRIDE_KIND_COMMENT: &str = "-- dst-server overrides.kind = ";

fn saved_override_kind(source: &str) -> Option<&str> {
    source
        .trim_end()
        .trim_end_matches('\0')
        .rsplit(['\r', '\n'])
        .map(str::trim)
        .take_while(|line| line.is_empty() || line.starts_with("--"))
        .find_map(|line| line.strip_prefix(OVERRIDE_KIND_COMMENT))
}

fn render_override(table: &Value, kind: &str, inferred: &str) -> Result<String> {
    let mut source = files::render_lua_table(table)?;
    if kind != inferred {
        source.push_str(OVERRIDE_KIND_COMMENT);
        source.push_str(kind);
        source.push('\n');
        ensure!(
            source.len() <= lua::MAX_SOURCE_BYTES,
            "Lua source exceeds the byte limit"
        );
    }
    Ok(source)
}

pub(crate) fn native_worldgen_table(source: &str) -> Result<Map<String, Value>> {
    let Value::Object(mut table) = lua::parse_return_table(source)? else {
        bail!("worldgenoverride.lua must return a table of settings");
    };
    let known = [
        "override_enabled",
        "preset",
        "worldgen_preset",
        "settings_preset",
        "overrides",
    ];
    if let Some(name) = table.keys().find(|name| !known.contains(&name.as_str())) {
        bail!("unknown world override field {name}");
    }
    if let Some(preset) = table.remove("preset") {
        table
            .entry("worldgen_preset")
            .or_insert_with(|| preset.clone());
        table.entry("settings_preset").or_insert(preset);
    }
    Ok(table)
}

impl WorldgenOverride {
    pub fn parse(source: &str) -> Result<Self> {
        Self::parse_with_kind(source, None)
    }

    pub fn parse_with_kind(source: &str, kind: Option<&str>) -> Result<Self> {
        Self::parse_native(source, kind).map(|(world, _)| world)
    }

    pub(crate) fn parse_native(source: &str, kind: Option<&str>) -> Result<(Self, Option<bool>)> {
        let mut table = native_worldgen_table(source)?;
        let switch = table.get("override_enabled").and_then(Value::as_bool);
        let overrides = table.remove("overrides").unwrap_or_else(|| json!({}));
        object(&overrides)?;
        let kind = kind
            .or_else(|| saved_override_kind(source))
            .unwrap_or_else(|| worldgen_kind(&table, &overrides));
        let enabled = table.remove("override_enabled").unwrap_or(json!(false));
        table.insert("enabled".into(), enabled);
        table.insert("overrides".into(), json!({"kind":kind,"values":overrides}));
        Ok((Self::from_value(Value::Object(table))?, switch))
    }

    pub fn render(&self) -> Result<String> {
        let mut table = json!({"override_enabled":self.0.enabled(), "overrides":{}});
        for (field, preset) in [
            ("worldgen_preset", self.0.worldgen_preset()),
            ("settings_preset", self.0.settings_preset()),
        ] {
            if let Some(preset) = preset {
                table[field] = json!(preset);
            }
        }
        let Some(overrides) = &self.0.overrides else {
            return files::render_lua_table(&table);
        };
        let mut values = overrides.values();
        values
            .as_object_mut()
            .context("overrides must be an object")?
            .retain(|_, value| !value.is_null());
        table["overrides"] = values;
        let inferred = worldgen_kind(object(&table)?, &table["overrides"]);
        render_override(&table, overrides.kind(), inferred)
    }
}

pub(crate) fn level_integer(value: &Value) -> Option<i64> {
    let number = value.as_f64()?;
    (number.fract() == 0.0 && number.abs() <= lua::MAX_SAFE_INTEGER as f64).then_some(number as i64)
}

impl LevelDataOverride {
    pub fn parse(source: &str) -> Result<Self> {
        Self::parse_with_kind(source, None)
    }
    pub fn parse_with_kind(source: &str, kind: Option<&str>) -> Result<Self> {
        let value = lua::parse_return_table(source)?;
        Self::from_native_table(value, kind.or_else(|| saved_override_kind(source)))
    }
    pub(crate) fn from_native_table(mut value: Value, kind: Option<&str>) -> Result<Self> {
        object(&value["overrides"])?;
        let kind =
            kind.unwrap_or_else(|| level_kind(value["location"].as_str().unwrap_or_default()));
        value["overrides"] = json!({"kind":kind, "values":value["overrides"]});
        if let Some(count) = level_integer(&value["numrandom_set_pieces"]) {
            value["numrandom_set_pieces"] = count.into();
        }
        if let Some(Value::Array(range)) = value.get_mut("background_node_range") {
            for item in range {
                *item = level_integer(item)
                    .context("invalid background_node_range")?
                    .into();
            }
        }
        for field in [
            "ordered_story_setpieces",
            "random_set_pieces",
            "required_prefabs",
            "required_setpieces",
        ] {
            if value[field] == json!({}) {
                value[field] = json!([]);
            }
        }
        Self::from_value(value)
    }
    pub fn render(&self) -> Result<String> {
        let mut table = self.as_value();
        table
            .as_object_mut()
            .context("configuration must be an object")?
            .retain(|_, value| !value.is_null());
        table["overrides"] = table["overrides"]["values"].take();
        table["overrides"]
            .as_object_mut()
            .context("overrides must be an object")?
            .retain(|_, value| !value.is_null());
        render_override(
            &table,
            self.0.overrides.kind(),
            level_kind(&self.0.location),
        )
    }
}

impl types::ClusterConfig {
    pub(crate) fn enabled_items(&self) -> BTreeSet<u64> {
        let mut items = ModSettings(self.mod_settings()).workshop_items();
        for mods in self.shards.values().filter_map(|shard| shard.mods.as_ref()) {
            items.extend(mods.workshop_items());
        }
        items
    }
}

fn check_data(
    name: &str,
    data: &(impl Serialize + garde::Validate<Context = ()> + Check),
) -> Result<()> {
    check_input(&serde_json::to_value(data)?)?;
    crate::validation::check(data)
        .map_err(|error| anyhow::anyhow!("invalid {name} at {}", error.path))?;
    data.check()
}

impl ClusterConfig {
    /// Trusted configuration reads and writes must preserve sparse fields and secrets.
    pub(crate) fn serialize_editable<S: Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }

    pub(crate) fn from_data(data: types::ClusterConfig) -> Result<Self> {
        check_data("ClusterConfig", &data)?;
        Ok(Self(data))
    }

    pub(crate) fn copy_permissions_from(&mut self, other: &Self) {
        self.0.adminlist.clone_from(&other.0.adminlist);
        self.0.blocklist.clone_from(&other.0.blocklist);
        self.0.whitelist.clone_from(&other.0.whitelist);
    }

    pub fn files(&self) -> Result<FileChanges> {
        let settings = self.0.settings();
        let sharded = settings.shard_enabled();
        let mut files = FileChanges::new();
        files.insert(
            PathBuf::from("cluster.ini"),
            render_ini_fields(
                types::ClusterSettings::SECTIONS,
                ClusterSettings(settings).into_value(),
            )?,
        );
        let token = self.0.token();
        files.insert(
            PathBuf::from("cluster_token.txt"),
            if token.is_empty() {
                String::new()
            } else {
                format!("{token}\n")
            },
        );
        for (field, users) in [
            ("adminlist", self.0.adminlist()),
            ("whitelist", self.0.whitelist()),
            ("blocklist", self.0.blocklist()),
        ] {
            files.insert(PathBuf::from(format!("{field}.txt")), users);
        }
        files.insert(
            PathBuf::from("mods/modsettings.lua"),
            ModSettings(self.0.mod_settings()).render()?,
        );
        files.insert(
            PathBuf::from("mods/dedicated_server_mods_setup.lua"),
            self.resolved_downloads()?.render()?,
        );
        for (name, shard) in &self.0.shards {
            files.insert(
                PathBuf::from(name).join("server.ini"),
                ShardSettings(shard.settings.clone()).render(sharded)?,
            );
            files.insert(
                PathBuf::from(name).join("modoverrides.lua"),
                shard
                    .mods
                    .as_ref()
                    .unwrap_or(&types::ModOverrides::default())
                    .render()?,
            );
            if let Some(world) = shard.world() {
                files.insert(
                    PathBuf::from(name).join("worldgenoverride.lua"),
                    WorldgenOverride(world).render()?,
                );
            }
            if let Some(level) = shard.level() {
                files.insert(
                    PathBuf::from(name).join("leveldataoverride.lua"),
                    LevelDataOverride(level).render()?,
                );
            }
        }
        Ok(files)
    }

    pub fn resolved_downloads(&self) -> Result<WorkshopDownloads> {
        let downloads = self.0.downloads();
        let mut items = self.0.enabled_items();
        items.extend(downloads.items());
        Ok(WorkshopDownloads(types::WorkshopDownloads {
            items: Some(items.into_iter().collect()),
            collections: Some(downloads.collections()),
        }))
    }

    /// Apply a complete offline configuration while retaining saves and live lists.
    pub fn save(
        &self,
        room: &mut StoppedRoom<'_>,
        permissions: files::PermissionFiles,
    ) -> Result<Vec<PathBuf>> {
        let mut configuration = self.0.clone();
        let directories = room.shard_directories()?;
        let has_key = self.0.settings().cluster_key().is_some()
            || self
                .0
                .shards
                .values()
                .any(|shard| shard.settings.cluster_key().is_some());
        if !has_key {
            let old_cluster_key = room
                .read_optional_text("cluster.ini")?
                .map(|source| native_key("cluster.ini", &source))
                .transpose()?
                .flatten();
            let mut keys = BTreeSet::new();
            for name in &directories {
                if let Some(source) = room.read_optional_text(Path::new(name).join("server.ini"))? {
                    keys.insert(
                        native_key("server.ini", &source)?.or_else(|| old_cluster_key.clone()),
                    );
                }
            }
            if keys.is_empty() {
                keys.insert(old_cluster_key);
            }
            ensure!(
                keys.len() == 1,
                "existing shards do not share one cluster_key"
            );
            let key = keys
                .into_iter()
                .next()
                .flatten()
                .filter(|key| !key.is_empty())
                .map(Ok)
                .unwrap_or_else(new_cluster_key)?;
            configuration
                .settings
                .get_or_insert_with(Default::default)
                .cluster_key = Some(Some(key));
        }
        let existing_mod_settings =
            if configuration.mod_settings.is_none() || configuration.downloads.is_none() {
                room.read_optional_bytes("mods/modsettings.lua")?
                    .map(|source| ModSettings::parse(&String::from_utf8_lossy(&source)))
            } else {
                None
            };
        let inherited_settings = existing_mod_settings
            .as_ref()
            .filter(|_| configuration.mod_settings.is_none());
        if let Some(settings) = inherited_settings {
            match settings {
                Ok(settings) => configuration.mod_settings = Some(settings.0.clone()),
                Err(_) if configuration.downloads.is_some() => bail!(
                    "provide mod_settings with downloads or edit the native setup file because enabled Mods cannot be determined from mods/modsettings.lua"
                ),
                Err(_) => {}
            }
        }
        let mut preserve_download_script = false;
        if configuration.downloads.is_none()
            && let Some(source) =
                room.read_optional_bytes("mods/dedicated_server_mods_setup.lua")?
        {
            match WorkshopDownloads::parse(&String::from_utf8_lossy(&source)) {
                Ok(mut downloads) => {
                    if downloads
                        .0
                        .items
                        .as_ref()
                        .is_some_and(|items| !items.is_empty())
                        && let Some(enabled) = existing_enabled_items(
                            room,
                            &directories,
                            existing_mod_settings.as_ref(),
                        )?
                    {
                        downloads.exclude_enabled(&enabled);
                    }
                    configuration.downloads = Some(downloads.0);
                }
                Err(_) => preserve_download_script = true,
            }
        }
        let target = Self::from_data(configuration)?;
        let mut files = target.files()?;
        if permissions == files::PermissionFiles::Preserve {
            for field in PERMISSION_FIELDS {
                files.remove(Path::new(&format!("{field}.txt")));
            }
        }
        if self.0.token.is_none() && room.read_optional_text("cluster_token.txt")?.is_some() {
            files.remove(Path::new("cluster_token.txt"));
        }
        if inherited_settings.is_some() {
            files.remove(Path::new("mods/modsettings.lua"));
        }
        if preserve_download_script {
            files.remove(Path::new("mods/dedicated_server_mods_setup.lua"));
        }
        let mut removed = Vec::new();
        for name in directories {
            if !target.0.shards.contains_key(&name)
                && room
                    .read_optional_text(Path::new(&name).join("server.ini"))?
                    .is_some()
            {
                removed.push(PathBuf::from(name).join("server.ini"));
            }
        }
        for name in target.0.shards.keys() {
            for filename in ["worldgenoverride.lua", "leveldataoverride.lua"] {
                let path = PathBuf::from(name).join(filename);
                if !files.contains_key(&path) && room.read_optional_text(&path)?.is_some() {
                    removed.push(path);
                }
            }
        }
        let mut changed = FileChanges::new();
        for (path, contents) in files {
            if room.read_optional_bytes(&path)?.as_deref() != Some(contents.as_bytes()) {
                changed.insert(path, contents);
            }
        }
        room.write_files(changed, removed, permissions)
    }
}

fn existing_enabled_items(
    room: &files::RoomReader,
    directories: &[String],
    mod_settings: Option<&Result<ModSettings>>,
) -> Result<Option<BTreeSet<u64>>> {
    let mut enabled = match mod_settings {
        Some(Ok(settings)) => settings.workshop_items(),
        Some(Err(_)) => return Ok(None),
        None => BTreeSet::new(),
    };
    for name in directories {
        let directory = Path::new(name);
        if room
            .read_optional_bytes(directory.join("server.ini"))?
            .is_none()
        {
            continue;
        }
        if let Some(source) = room.read_optional_bytes(directory.join("modoverrides.lua"))? {
            let Ok(mods) = ModOverrides::parse(&String::from_utf8_lossy(&source)) else {
                return Ok(None);
            };
            enabled.extend(mods.workshop_items());
        }
    }
    Ok(Some(enabled))
}

fn native_key(path: &str, source: &str) -> Result<Option<String>> {
    Ok(configuration::Ini::parse(Path::new(path), source, None)?
        .into_sections()
        .get("shard")
        .and_then(|fields| fields.get("cluster_key"))
        .cloned())
}

pub(crate) fn new_cluster_key() -> Result<String> {
    use std::io::Read;
    let mut bytes = [0_u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(crate::hex_lower(&bytes))
}

impl types::ModOverrides {
    fn overlay(&mut self, patch: &Self) {
        if patch.client_mods_disabled.is_some() {
            self.client_mods_disabled = patch.client_mods_disabled;
        }
        if let Some(entries) = &patch.entries {
            self.entries.get_or_insert_default().extend(entries.clone());
        }
    }
}

impl types::ShardConfig {
    fn with_mods(&self, global: &types::ModOverrides) -> Self {
        let mut mods = global.clone();
        if let Some(patch) = &self.mods {
            mods.overlay(patch);
        }
        Self {
            settings: self.settings.clone(),
            world: self.world.clone(),
            level: self.level.clone(),
            mods: Some(mods),
        }
    }

    fn overlay(&mut self, patch: &Self) -> Result<()> {
        self.settings.overlay(&patch.settings);
        if let Some(mods) = &patch.mods {
            self.mods.get_or_insert_default().overlay(mods);
        }
        if patch.level.is_some() {
            self.level.clone_from(&patch.level);
        }
        if let (Some(Some(base)), Some(Some(world))) = (&mut self.world, &patch.world) {
            base.overlay(world)?;
        } else if patch.world.is_some() {
            self.world.clone_from(&patch.world);
        }
        Ok(())
    }
}

impl RoomPreset {
    pub fn compose(parts: &[Self]) -> Result<Self> {
        let mut settings = types::ClusterSettings::default();
        let mut mods = types::ModOverrides::default();
        let mut shards = BTreeMap::<String, types::ShardConfig>::new();
        for Self(part) in parts {
            if let Some(patch) = &part.settings {
                settings.overlay(patch);
            }
            // Later global entries also replace earlier shard-specific entries.
            if let Some(patch) = &part.mods {
                mods.overlay(patch);
                for shard in shards.values_mut() {
                    shard.mods.get_or_insert_default().overlay(patch);
                }
            }
            for (name, patch) in part.shards.iter().flatten() {
                if let Some(base) = shards.get_mut(name) {
                    base.overlay(patch)?;
                } else {
                    shards.insert(name.clone(), patch.with_mods(&mods));
                }
            }
        }
        let data = types::RoomPreset {
            settings: Some(settings),
            mods: Some(mods),
            shards: Some(shards),
        };
        check_data("RoomPreset", &data)?;
        Ok(Self(data))
    }

    /// Decode only the fields that will apply. Build checks relationships after inheritance.
    pub fn settings_patch(
        mut fields: Map<String, Value>,
        cluster_key: Option<&str>,
    ) -> Result<types::ClusterSettings> {
        if cluster_key.is_some() {
            fields.remove("cluster_key");
        }
        let patch = Value::Object(fields);
        check_input(&patch)?;
        serde_path_to_error::deserialize(patch)
            .map_err(|error| anyhow::anyhow!("invalid ClusterConfig at settings.{}", error.path()))
    }

    pub fn build(
        &self,
        token: &str,
        cluster_key: Option<&str>,
        patch: Option<types::ClusterSettings>,
    ) -> Result<ClusterConfig> {
        let mut settings = self.0.settings.clone().unwrap_or_default();
        if let Some(patch) = patch {
            settings.overlay(&patch);
        }
        if let Some(key) = cluster_key {
            settings.cluster_key = Some(Some(key.to_owned()));
        }
        let defaults = types::ModOverrides::default();
        let mods = self.0.mods.as_ref().unwrap_or(&defaults);
        let shards = self
            .0
            .shards
            .iter()
            .flatten()
            .map(|(name, shard)| (name.clone(), shard.with_mods(mods)))
            .collect();
        ClusterConfig::from_data(types::ClusterConfig {
            settings: Some(settings),
            token: Some(token.to_owned()),
            shards,
            adminlist: None,
            blocklist: None,
            whitelist: None,
            downloads: None,
            mod_settings: None,
        })
    }
}

#[cfg(test)]
mod tests;
