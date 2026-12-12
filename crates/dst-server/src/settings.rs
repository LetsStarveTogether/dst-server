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

// An absent file means inherit. Only an explicit clear removes an override on application.
const CLEAR_OVERRIDE: &str = "-- dst-server clear override\n";

pub(crate) fn is_clear_override(source: &str) -> bool {
    source.lines().eq([CLEAR_OVERRIDE.trim_end()])
}

const CLEAR_INI_FIELD: &str = "; dst-server clear ";
const CLEAR_LUA_FIELD: &str = "-- dst-server clear ";
const AUTO_DOWNLOADS: &str = "-- dst-server enabled Mods only\n";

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

pub(crate) fn check_input(value: &Value) -> Result<()> {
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
    redact_field("", "", &mut value);
    value
}

pub(crate) fn redact_field(parent: &str, field: &str, value: &mut Value) {
    const MASK: &str = "**********";
    let proxy = field.eq_ignore_ascii_case("proxy")
        || field.eq_ignore_ascii_case("aws_proxy_url")
        || field
            .rsplit_once('_')
            .is_some_and(|(_, suffix)| suffix.eq_ignore_ascii_case("proxy"));
    let secret = parent == "/deployment/environment"
        || matches!(field, "token" | "cluster_key" | "cluster_password")
        || PERMISSION_FIELDS.contains(&field)
        || field.starts_with("OTEL_EXPORTER_OTLP_") && field.ends_with("_HEADERS")
        || proxy && value.as_str().is_some_and(|url| url.contains('@'));
    if secret && !value.is_null() {
        *value = Value::String(MASK.into());
        return;
    }
    match value {
        Value::Object(vars)
            if field == "environment" && matches!(parent, "" | "deployment" | "/deployment") =>
        {
            for entry in vars.values_mut() {
                *entry = Value::String(MASK.into());
            }
        }
        Value::Object(fields) => {
            for (key, item) in fields {
                redact_field(field, key, item);
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_field(field, "", item);
            }
        }
        _ => {}
    }
}

macro_rules! configuration_models {
    ($($name:ident => $wire:literal $(, $expose:ident)?;)+) => {
        $(
            #[derive(Clone, PartialEq)]
            pub struct $name(types::$name);

            impl types::$name {
                /// Read explicit fields. Cross-field constraints apply after composition.
                pub fn from_value(value: Value) -> crate::Result<Self> {
                    check_input(&value)?;
                    let data: Self = crate::validation::decode(value).map_err(|error| {
                        crate::Error::invalid($wire, format!("invalid {} at {}", $wire, error.path))
                    })?;
                    data.check_fields()?;
                    Ok(data)
                }

                /// Trusted editable data, including credentials. Use Serialize for display.
                pub fn to_value(&self) -> Value {
                    let value = serde_json::to_value(self).expect("serializable configuration");
                    $(let value = self.$expose(value);)?
                    value
                }

                pub fn validate(&self) -> crate::Result<()> {
                    check_data($wire, self, &self.to_value()).map_err(Into::into)
                }
            }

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
                /// Editable configuration, including credentials. Serialize for display.
                pub fn to_value(&self) -> Value { self.0.to_value() }
                pub fn resolved(&self) -> Value { self.0.resolved() }
            }

            impl std::fmt::Debug for $name {
                fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    redact(self.to_value()).fmt(formatter)
                }
            }

            impl Serialize for $name {
                fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
                    redact(self.to_value()).serialize(serializer)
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

        #[doc(hidden)]
        pub fn validate_fields(name: &str, value: &Value) -> crate::Result<()> {
            if name == "ClusterConfig" {
                return crate::config::ClusterConfig::from_value(value.clone()).map(drop);
            }
            match name {
                $($wire => types::$name::from_value(value.clone()).map(drop),)+
                _ => Err(crate::Error::invalid("model", "unknown configuration model")),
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
    ClusterConfig => "ClusterConfig", expose;
    ClusterSettings => "ClusterSettings", expose;
    ShardConfig => "ShardConfig", expose;
    ShardSettings => "ShardSettings", expose;
    RoomPreset => "RoomPreset", expose;
    WorldgenOverride => "WorldgenOverride";
    LevelDataOverride => "LevelDataOverride";
    ModOverride => "ModOverride";
    ModOverrides => "ModOverrides";
    ModSettings => "ModSettings";
    WorkshopDownloads => "WorkshopDownloads";
    WorldOverrides => "WorldOverrides";
    ForestOverrides => "ForestOverrides";
    CaveOverrides => "CaveOverrides";
    QuagmireOverrides => "QuagmireOverrides";
    LavaArenaOverrides => "LavaArenaOverrides";
    CustomWorldOverrides => "CustomWorldOverrides";
    LoadedForestOverrides => "_LoadedForestOverrides";
    LoadedCaveOverrides => "_LoadedCaveOverrides";
}

impl types::ClusterSettings {
    fn expose(&self, mut value: Value) -> Value {
        if let Some(secret) = &self.cluster_key {
            value["cluster_key"] = json!(secret);
        }
        if let Some(secret) = &self.cluster_password {
            value["cluster_password"] = json!(secret);
        }
        value
    }
}

impl types::ShardSettings {
    fn expose(&self, mut value: Value) -> Value {
        if let Some(secret) = &self.cluster_key {
            value["cluster_key"] = json!(secret);
        }
        value
    }
}

impl types::ShardConfig {
    fn expose(&self, mut value: Value) -> Value {
        value["settings"] = self.settings.expose(value["settings"].take());
        value
    }
}

fn expose_settings<'a>(
    mut value: Value,
    settings: Option<&types::ClusterSettings>,
    shards: impl Iterator<Item = (&'a String, &'a types::ShardConfig)>,
) -> Value {
    if let Some(settings) = settings {
        value["settings"] = settings.expose(value["settings"].take());
    }
    for (name, shard) in shards {
        let item = &mut value["shards"][name];
        *item = shard.expose(item.take());
    }
    value
}

impl types::RoomPreset {
    fn expose(&self, value: Value) -> Value {
        expose_settings(value, self.settings.as_ref(), self.shards.iter().flatten())
    }
}

impl types::ClusterConfig {
    fn expose(&self, mut value: Value) -> Value {
        for (name, secret) in [
            ("token", &self.token),
            ("adminlist", &self.adminlist),
            ("whitelist", &self.whitelist),
            ("blocklist", &self.blocklist),
        ] {
            if let Some(secret) = secret {
                value[name] = json!(secret);
            }
        }
        expose_settings(value, self.settings.as_ref(), self.shards.iter())
    }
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

macro_rules! ini_file {
    ($($name:ident => $path:literal);+) => {$(
        impl $name {
            pub fn parse(source: &str) -> Result<Self> {
                let settings = Self::parse_fields(source)?;
                settings.check()?;
                Ok(Self(settings))
            }

            pub(crate) fn parse_fields(source: &str) -> Result<types::$name> {
                let ini = configuration::parse_room_ini(Path::new($path), source)?;
                types::$name::from_ini_fields(ini)?.with_clears(source)
            }
        }

        impl types::$name {
            pub fn parse(source: &str) -> crate::Result<Self> {
                Ok($name::parse_fields(source)?)
            }

            /// Render explicit fields only, before inheriting other settings.
            pub fn render(&self) -> crate::Result<String> {
                crate::validation::check(self).map_err(|e| crate::Error::invalid(stringify!($name), e.to_string()))?;
                Ok(render_ini_fields(Self::SECTIONS, self.to_value())?)
            }

            /// Render a launchable INI, including required native shard defaults.
            pub fn render_with(&self, multi_shard: bool) -> crate::Result<String> {
                self.validate()?;
                Ok($name(self.clone()).render(multi_shard)?)
            }
        }
    )+};
}
ini_file!(ClusterSettings => "cluster.ini"; ShardSettings => "server.ini");

macro_rules! lua_file {
    ($($name:ident),+ $(,)?) => {$(
        impl types::$name {
            pub fn parse(source: &str) -> crate::Result<Self> {
                Ok($name::parse(source)?.into_data())
            }

            pub fn render(&self) -> crate::Result<String> {
                self.validate()?;
                Ok($name(self.clone()).render()?)
            }
        }
    )+};
}
lua_file!(
    WorldgenOverride,
    LevelDataOverride,
    ModOverrides,
    ModSettings,
    WorkshopDownloads
);

pub fn render_ini(model: &str, sparse: &Value, multi: bool) -> Result<String> {
    match model {
        "ClusterSettings" => ClusterSettings::from_ref(sparse)?.render(multi),
        "ShardSettings" => ShardSettings::from_ref(sparse)?.render(multi),
        _ => bail!("unknown INI model"),
    }
}

fn render_ini_fields(spec: &[(&str, &[&str])], value: Value) -> Result<String> {
    let mut source = String::new();
    for (section, fields) in spec {
        let mut first = true;
        for field in *fields {
            let Some(value) = value.get(*field) else {
                continue;
            };
            if first {
                if !source.is_empty() {
                    source.push('\n');
                }
                writeln!(source, "[{section}]")?;
                first = false;
            }
            match value {
                Value::Null => writeln!(source, "{CLEAR_INI_FIELD}{field}")?,
                Value::String(text) => writeln!(source, "{field} = {text}")?,
                value => writeln!(source, "{field} = {value}")?,
            }
        }
    }
    ensure!(
        source.len() <= files::MAX_FILE_BYTES,
        "INI configuration exceeds the byte limit"
    );
    Ok(source)
}

impl ClusterSettings {
    pub fn render(&self, multi: bool) -> Result<String> {
        let settings = Self(self.0.clone().for_shards(multi));
        render_ini_fields(types::ClusterSettings::SECTIONS, settings.to_value())
    }
}
impl ShardSettings {
    pub fn render(&self, multi: bool) -> Result<String> {
        let mut value = self.to_value();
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
        self.0.render_native()
    }
    pub fn workshop_items(&self) -> BTreeSet<u64> {
        self.0.workshop_items().collect()
    }
}

impl types::ModOverrides {
    fn render_native(&self) -> Result<String> {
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
                bail!(lua::unsupported("unsupported Mod settings function"));
            }
        }
        for field in annotations(source, CLEAR_LUA_FIELD) {
            if field == "force_enabled" {
                value[field] = json!([]);
            } else if MOD_FUNCTIONS.iter().any(|(_, flag)| *flag == field) {
                value[field] = json!(false);
            }
        }
        if !enabled.is_empty() {
            value["force_enabled"] = json!(enabled);
        }
        Self::from_value(value)
    }
    pub fn render(&self) -> Result<String> {
        self.render_native(true)
    }

    fn render_native(&self, editable: bool) -> Result<String> {
        let mut output = String::new();
        let names: BTreeSet<_> = self.0.force_enabled.iter().flatten().collect();
        for name in names {
            output.push_str("ForceEnableMod(");
            lua::render_string(name, &mut output)?;
            output.push_str(")\n");
        }
        let fields = self.to_value();
        for (function, field) in MOD_FUNCTIONS {
            if fields[field] == true {
                writeln!(output, "{function}()")?;
            }
        }
        for (field, value) in object(&fields)? {
            if editable && (value == false || value.as_array().is_some_and(Vec::is_empty)) {
                writeln!(output, "{CLEAR_LUA_FIELD}{field}")?;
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
    fn with_enabled(mut extra: types::WorkshopDownloads, mut enabled: BTreeSet<u64>) -> Self {
        enabled.extend(extra.items.take().unwrap_or_default());
        extra.items = Some(enabled.into_iter().collect());
        extra.collections.get_or_insert_default();
        Self(extra)
    }

    pub(crate) fn read_extras(
        source: &str,
        cluster: &types::ClusterConfig,
    ) -> Result<Option<types::WorkshopDownloads>> {
        let list = Self::parse(source).map_err(|error| {
            crate::Error::new(
                crate::Error::from(error).code,
                format!(
                    "{}: cannot read Workshop setup as a download list. Edit this file directly",
                    crate::mods::SETUP
                ),
            )
        })?;
        Ok(list.extras(source, &cluster.enabled_items()))
    }

    // The native file lists each item once, including Mods enabled by this room.
    fn extras(mut self, source: &str, enabled: &BTreeSet<u64>) -> Option<types::WorkshopDownloads> {
        if let Some(items) = &mut self.0.items {
            items.retain(|id| !enabled.contains(id));
        }
        let automatic = source.starts_with(AUTO_DOWNLOADS)
            && self.0.items.as_ref().is_none_or(Vec::is_empty)
            && self.0.collections.as_ref().is_none_or(Vec::is_empty);
        (!automatic).then_some(self.0)
    }

    pub fn parse(source: &str) -> Result<Self> {
        let mut items = BTreeSet::new();
        let mut collections = BTreeSet::new();
        for (function, arguments) in lua::literal_calls(source)? {
            let target = match function.as_str() {
                "ServerModSetup" => &mut items,
                "ServerModCollectionSetup" => &mut collections,
                _ => bail!(lua::unsupported("unsupported Workshop setup function")),
            };
            ensure!(
                arguments.len() == 1,
                "Workshop setup requires one string id"
            );
            let id = arguments[0]
                .as_str()
                .context("Workshop id must be a string")?;
            if function != "ServerModSetup" || !id.is_empty() {
                target.insert(workshop_id(id)?);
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

fn annotations<'a>(source: &'a str, prefix: &'static str) -> impl Iterator<Item = &'a str> {
    source
        .trim_end()
        .trim_end_matches('\0')
        .rsplit(['\r', '\n'])
        .map(str::trim)
        .take_while(|line| line.is_empty() || line.starts_with("--"))
        .filter_map(move |line| line.strip_prefix(prefix))
}

fn saved_override_kind(source: &str) -> Option<&str> {
    annotations(source, OVERRIDE_KIND_COMMENT).next()
}

fn render_override(table: &Value, kind: &str, inferred: &str, clears: &str) -> Result<String> {
    let mut source = files::render_lua_table(table)?;
    if kind != inferred {
        writeln!(source, "{OVERRIDE_KIND_COMMENT}{kind}")?;
    }
    source.push_str(clears);
    ensure!(
        source.len() <= lua::MAX_SOURCE_BYTES,
        "Lua source exceeds the byte limit"
    );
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
    for field in annotations(source, CLEAR_LUA_FIELD) {
        if matches!(field, "worldgen_preset" | "settings_preset") {
            table.entry(field).or_insert(Value::Null);
        }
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
        let mut clears = String::new();
        for (field, preset) in [
            ("worldgen_preset", &self.0.worldgen_preset),
            ("settings_preset", &self.0.settings_preset),
        ] {
            match preset {
                Some(Some(preset)) => table[field] = json!(preset),
                Some(None) => writeln!(clears, "{CLEAR_LUA_FIELD}{field}")?,
                None => {}
            }
        }
        let kind = self.0.overrides.as_ref().map(|overrides| {
            let mut values = overrides.values();
            values
                .as_object_mut()
                .unwrap()
                .retain(|_, value| !value.is_null());
            table["overrides"] = values;
            overrides.kind()
        });
        let inferred = worldgen_kind(object(&table)?, &table["overrides"]);
        render_override(&table, kind.unwrap_or(inferred), inferred, &clears)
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
        let mut table = self.to_value();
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
            "",
        )
    }
}

impl types::ClusterConfig {
    pub(crate) fn validate_fields(&self) -> Result<()> {
        check_input(&self.to_value())?;
        crate::validation::check(self)?;
        self.check_fields()
    }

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
    data: &(impl garde::Validate<Context = ()> + Check),
    value: &Value,
) -> Result<()> {
    check_input(value)?;
    crate::validation::check(data)
        .map_err(|error| anyhow::anyhow!("invalid {name} at {}", error.path))?;
    data.check()
}

impl ClusterConfig {
    pub(crate) fn from_data(data: types::ClusterConfig) -> Result<Self> {
        data.validate()?;
        Ok(Self(data))
    }

    pub(crate) fn copy_permissions_from(&mut self, other: &Self) {
        self.0.adminlist.clone_from(&other.0.adminlist);
        self.0.blocklist.clone_from(&other.0.blocklist);
        self.0.whitelist.clone_from(&other.0.whitelist);
    }

    pub fn files(&self) -> Result<FileChanges> {
        self.render_files(
            self.0.settings(),
            true,
            Some(self.resolved_downloads()?.render()?),
        )
    }

    pub(crate) fn editable_files(&self) -> Result<FileChanges> {
        let setup = self
            .0
            .downloads
            .is_some()
            .then(|| self.resolved_downloads()?.render())
            .transpose()?;
        self.render_files(self.0.settings(), false, setup)
    }

    fn render_files(
        &self,
        settings: types::ClusterSettings,
        complete: bool,
        setup: Option<String>,
    ) -> Result<FileChanges> {
        let sharded = settings.shard_enabled();
        let mut files = FileChanges::from([(
            PathBuf::from("cluster.ini"),
            render_ini_fields(types::ClusterSettings::SECTIONS, settings.to_value())?,
        )]);
        if complete || self.0.token.is_some() {
            let mut token = self.0.token();
            if !token.is_empty() {
                token.push('\n');
            }
            files.insert("cluster_token.txt".into(), token);
        }
        for (field, users) in [
            ("adminlist", &self.0.adminlist),
            ("whitelist", &self.0.whitelist),
            ("blocklist", &self.0.blocklist),
        ] {
            if complete || users.is_some() {
                files.insert(
                    format!("{field}.txt").into(),
                    users.clone().unwrap_or_default(),
                );
            }
        }
        if complete || self.0.mod_settings.is_some() {
            files.insert(
                "mods/modsettings.lua".into(),
                ModSettings(self.0.mod_settings()).render_native(!complete)?,
            );
        }
        if let Some(setup) = setup {
            files.insert(crate::mods::SETUP.into(), setup);
        }
        for (name, shard) in &self.0.shards {
            let directory = Path::new(name);
            let mut settings = shard.settings.clone();
            if sharded {
                settings.is_master.get_or_insert(true);
            }
            if complete {
                settings.encode_user_path = Some(settings.encode_user_path());
            }
            files.insert(directory.join("server.ini"), settings.render()?);
            if complete || shard.mods.is_some() {
                files.insert(
                    directory.join("modoverrides.lua"),
                    shard
                        .mods
                        .as_ref()
                        .unwrap_or(&types::ModOverrides::default())
                        .render_native()?,
                );
            }
            let world_path = directory.join("worldgenoverride.lua");
            if let Some(world) = shard.world() {
                files.insert(world_path, WorldgenOverride(world).render()?);
            } else if !complete && shard.world.is_some() {
                files.insert(world_path, CLEAR_OVERRIDE.into());
            }
            let level_path = directory.join("leveldataoverride.lua");
            if let Some(level) = shard.level() {
                files.insert(level_path, LevelDataOverride(level).render()?);
            } else if !complete && shard.level.is_some() {
                files.insert(level_path, CLEAR_OVERRIDE.into());
            }
        }
        ensure!(
            files.len() <= files::MAX_CONFIG_FILES
                && files
                    .values()
                    .all(|text| text.len() <= files::MAX_FILE_BYTES)
                && files.values().map(String::len).sum::<usize>() <= files::MAX_CONFIG_BYTES,
            "configuration exceeds the file count or byte limit"
        );
        Ok(files)
    }

    pub fn resolved_downloads(&self) -> Result<WorkshopDownloads> {
        Ok(WorkshopDownloads::with_enabled(
            self.0.downloads(),
            self.0.enabled_items(),
        ))
    }

    /// Apply a complete offline configuration while retaining saves and live lists.
    pub fn save(
        &self,
        room: &mut StoppedRoom<'_>,
        permissions: files::PermissionFiles,
    ) -> Result<Vec<PathBuf>> {
        self.save_inner(room, permissions, true)
    }

    pub(crate) fn save_editable(
        &self,
        room: &mut StoppedRoom<'_>,
        permissions: files::PermissionFiles,
    ) -> Result<Vec<PathBuf>> {
        self.save_inner(room, permissions, false)
    }

    fn save_inner(
        &self,
        room: &mut StoppedRoom<'_>,
        permissions: files::PermissionFiles,
        complete: bool,
    ) -> Result<Vec<PathBuf>> {
        for (name, shard) in &self.0.shards {
            if let Some(Some(world)) = &shard.world {
                for path in crate::archive::world_presets(name, world)? {
                    crate::archive::require_preset(room, &path)?;
                }
            }
        }
        let mut active = BTreeSet::new();
        for name in room.shard_directories()? {
            if room.has_file(&Path::new(&name).join("server.ini"))? {
                active.insert(name);
            }
        }
        let mut settings = self.0.settings();
        if (complete || settings.shard_enabled())
            && settings.cluster_key().is_none()
            && self
                .0
                .shards
                .values()
                .all(|s| s.settings.cluster_key().is_none())
        {
            let old = room
                .read_optional_text("cluster.ini")?
                .map(|source| native_key("cluster.ini", &source))
                .transpose()?
                .flatten();
            let mut keys = BTreeSet::new();
            for name in &active {
                let source = room.read_text(Path::new(name).join("server.ini"))?;
                keys.insert(native_key("server.ini", &source)?.or_else(|| old.clone()));
            }
            ensure!(
                keys.len() <= 1,
                "existing shards do not share one cluster_key"
            );
            let key = keys
                .pop_first()
                .unwrap_or(old)
                .filter(|key| !key.is_empty())
                .map(Ok)
                .unwrap_or_else(new_cluster_key)?;
            settings.cluster_key = Some(Some(key));
        }
        let setup = self.download_script(room, &active, complete)?;
        let mut files = self.render_files(settings, complete, setup)?;
        if permissions == files::PermissionFiles::Preserve {
            for field in PERMISSION_FIELDS {
                files.remove(Path::new(&format!("{field}.txt")));
            }
        }
        for (name, omitted) in [
            ("cluster_token.txt", self.0.token.is_none()),
            ("mods/modsettings.lua", self.0.mod_settings.is_none()),
        ] {
            if complete && omitted && room.has_file(Path::new(name))? {
                files.remove(Path::new(name));
            }
        }
        let mut removed: Vec<_> = active
            .into_iter()
            .filter(|name| !self.0.shards.contains_key(name))
            .map(|name| PathBuf::from(name).join("server.ini"))
            .collect();
        for name in self.0.shards.keys() {
            for filename in ["worldgenoverride.lua", "leveldataoverride.lua"] {
                let path = Path::new(name).join(filename);
                if files
                    .get(&path)
                    .map_or(complete, |source| is_clear_override(source))
                {
                    files.remove(&path);
                    if room.has_file(&path)? {
                        removed.push(path);
                    }
                }
            }
        }
        let mut changed = FileChanges::new();
        for (path, contents) in files {
            if let Some(old) = room.read_optional_bytes(&path)? {
                if old == contents.as_bytes() {
                    continue;
                }
                if !complete
                    && path.ends_with("server.ini")
                    && let Ok(previous) = ShardSettings::parse_fields(std::str::from_utf8(&old)?)
                    && previous == ShardSettings::parse_fields(&contents)?
                {
                    continue;
                }
            }
            changed.insert(path, contents);
        }
        room.write_files(changed, removed, permissions)
    }

    // A native setup lists both enabled Mods and extra downloads. Remove the old
    // enabled set before adding the new one so disabling a Mod also stops downloads.
    fn download_script(
        &self,
        room: &files::RoomReader,
        active: &BTreeSet<String>,
        complete: bool,
    ) -> Result<Option<String>> {
        let inherit = self.0.downloads.is_none();
        let previous =
            if inherit && let Some(source) = room.read_optional_text(crate::mods::SETUP)? {
                let Ok(list) = WorkshopDownloads::parse(&source) else {
                    return Ok(None);
                };
                Some((source, list))
            } else {
                None
            };
        let need_old = previous
            .as_ref()
            .and_then(|(_, list)| list.0.items.as_ref())
            .is_some_and(|items| !items.is_empty());
        let mut enabled = self.0.enabled_items();
        let mut old = BTreeSet::new();
        let mut include =
            |path: &Path, keep: bool, parse: fn(&str) -> Result<BTreeSet<u64>>| -> Result<()> {
                if (need_old || keep)
                    && let Some(source) = room.read_optional_text(path)?
                {
                    let items = match parse(&source) {
                        Ok(items) => items,
                        Err(_) if inherit => return Ok(()),
                        Err(error) => return Err(error),
                    };
                    old.extend(&items);
                    if keep {
                        enabled.extend(items);
                    }
                }
                Ok(())
            };
        include(
            Path::new("mods/modsettings.lua"),
            self.0.mod_settings.is_none(),
            |source| Ok(ModSettings::parse(source)?.workshop_items()),
        )
        .context("provide mod_settings with downloads or edit the native setup file")?;
        for name in active {
            let keep = !complete && self.0.shards.get(name).is_some_and(|s| s.mods.is_none());
            include(&Path::new(name).join("modoverrides.lua"), keep, |source| {
                Ok(ModOverrides::parse(source)?.workshop_items())
            })
            .context("cannot resolve inherited shard Mods for downloads")?;
        }
        if !complete && inherit && previous.is_none() && enabled.is_empty() {
            return Ok(None);
        }
        let extras = match previous {
            Some((source, list)) => list.extras(&source, &old),
            None => self.0.downloads.clone(),
        };
        let automatic = !complete && extras.is_none();
        let mut script =
            WorkshopDownloads::with_enabled(extras.unwrap_or_default(), enabled).render()?;
        if automatic {
            script.insert_str(0, AUTO_DOWNLOADS);
        }
        Ok(Some(script))
    }
}

fn native_key(path: &str, source: &str) -> Result<Option<String>> {
    Ok(configuration::parse_ini(Path::new(path), source, None)?
        .get("shard")
        .and_then(|fields| fields.get("cluster_key"))
        .cloned())
}

pub(crate) fn new_cluster_key() -> Result<String> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes)?;
    Ok(hex::encode(bytes))
}

impl types::ModOverrides {
    fn overlay(&mut self, patch: &Self) {
        if patch.client_mods_disabled.is_some() {
            self.client_mods_disabled = patch.client_mods_disabled;
        }
        if let Some(entries) = &patch.entries {
            if entries.is_empty() {
                self.entries = Some(BTreeMap::new());
            } else {
                self.entries.get_or_insert_default().extend(entries.clone());
            }
        }
    }
}

impl types::ShardConfig {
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
        Self::compose_data(parts.iter().map(Self::data))
    }

    pub(crate) fn compose_data<'a>(
        parts: impl IntoIterator<Item = &'a types::RoomPreset>,
    ) -> Result<Self> {
        let mut settings = types::ClusterSettings::default();
        let mut mods: Option<types::ModOverrides> = None;
        let mut shards = BTreeMap::<String, types::ShardConfig>::new();
        for part in parts {
            if let Some(patch) = &part.settings {
                settings.overlay(patch);
            }
            // Later global entries also replace earlier shard-specific entries.
            if let Some(patch) = &part.mods {
                mods.get_or_insert_default().overlay(patch);
                for shard in shards.values_mut() {
                    shard.mods.get_or_insert_default().overlay(patch);
                }
            }
            for (name, patch) in part.shards.iter().flatten() {
                let base = shards
                    .entry(name.clone())
                    .or_insert_with(|| types::ShardConfig {
                        mods: mods.clone(),
                        ..Default::default()
                    });
                // A shard list in the same preset already accounts for its global defaults.
                if let (Some(global), Some(local)) = (&part.mods, &patch.mods)
                    && global.entries.is_some()
                    && local.entries.is_some()
                {
                    base.mods.get_or_insert_default().entries = None;
                }
                base.overlay(patch)?;
            }
        }
        let data = types::RoomPreset {
            settings: Some(settings),
            mods,
            shards: Some(shards),
        };
        check_data("RoomPreset", &data, &data.to_value())?;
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
        token: Option<&str>,
        cluster_key: Option<&str>,
        patch: Option<types::ClusterSettings>,
    ) -> Result<ClusterConfig> {
        Self::build_data(&self.0, token, cluster_key, patch)
    }

    pub(crate) fn build_data(
        data: &types::RoomPreset,
        token: Option<&str>,
        cluster_key: Option<&str>,
        patch: Option<types::ClusterSettings>,
    ) -> Result<ClusterConfig> {
        let mut shards = data.shards.clone().unwrap_or_default();
        if let Some(global) = &data.mods {
            for shard in shards.values_mut() {
                let mods = shard.mods.get_or_insert_default();
                if mods.entries.is_none() {
                    mods.entries.clone_from(&global.entries);
                }
                mods.client_mods_disabled =
                    mods.client_mods_disabled.or(global.client_mods_disabled);
            }
        }
        let mut settings = data.settings.clone().unwrap_or_default();
        if let Some(patch) = patch {
            settings.overlay(&patch);
        }
        if let Some(key) = cluster_key {
            settings.cluster_key = Some(Some(key.to_owned()));
        }
        ClusterConfig::from_data(types::ClusterConfig {
            settings: Some(settings),
            token: token.map(str::to_owned),
            shards,
            ..Default::default()
        })
    }
}

#[cfg(test)]
mod tests;
