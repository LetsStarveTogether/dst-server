//! Generate discovery metadata from the same field types and defaults used to decode requests.
use super::{
    Countdown, Error, MAX_SAFE_INTEGER, MAX_SOURCE_BYTES, Method, MethodDescription, Result,
    finite, identifier, integer, nonnegative, positive_duration, text,
};
use crate::{ClusterConfig, policy::Policy};
use serde_json::{Map, Value, json};

#[derive(Clone, Copy, Debug)]
pub(super) struct Argument {
    pub name: &'static str,
    pub describe: fn(&str, &str) -> Value,
    pub optional: bool,
    pub default: Option<fn() -> Value>,
}

impl Method {
    pub(super) fn apply_defaults(
        &self,
        input: &mut Value,
    ) -> std::result::Result<(), &'static str> {
        let fields = input.as_object_mut().ok_or("arguments must be an object")?;
        for argument in self.arguments {
            if let Some(default) = argument.default {
                fields.entry(argument.name).or_insert_with(default);
            }
        }
        Ok(())
    }

    pub fn description(self) -> MethodDescription {
        let mut properties = Map::new();
        let mut required = Vec::new();
        for field in self.arguments {
            let mut property = (field.describe)(self.name, field.name);
            if let Some(default) = field.default {
                property["default"] = default();
            } else if !field.optional {
                required.push(field.name);
            }
            properties.insert(field.name.into(), property);
        }
        let mut arguments_schema = json!({
            "type": "object", "properties": properties, "required": required, "additionalProperties": false,
        });
        if !self.alternatives.is_empty() {
            arguments_schema["anyOf"] = self
                .alternatives
                .iter()
                .map(|&field| {
                    json!({
                        "required": [field], "properties": {field: {"not": {"enum": [null, []]}}},
                    })
                })
                .collect();
        }
        MethodDescription {
            name: self.name.into(),
            mutation: self.mutation,
            scopes: self.scopes.to_vec(),
            default_timeout: self.default_timeout,
            arguments_schema,
        }
    }
}

pub(super) trait ArgumentType {
    const OPTIONAL: bool = false;
    fn schema(method: &str, field: &str) -> Value;
    fn check(&self, method: &str, field: &str) -> Result<()>;
}

impl<T: ArgumentType> ArgumentType for Option<T> {
    const OPTIONAL: bool = true;
    fn schema(method: &str, field: &str) -> Value {
        json!({"anyOf": [T::schema(method, field), {"type": "null"}]})
    }
    fn check(&self, method: &str, field: &str) -> Result<()> {
        if let Some(value) = self {
            value.check(method, field)?;
        }
        Ok(())
    }
}

fn identifier_field(field: &str) -> bool {
    matches!(
        field,
        "userid"
            | "shard_id"
            | "session_id"
            | "expected_session_id"
            | "command"
            | "starter_userid"
            | "target_userid"
    )
}

impl ArgumentType for String {
    fn schema(method: &str, field: &str) -> Value {
        let mut schema = if identifier_field(field) {
            json!({"type":"string","minLength":1,"maxLength":128,"not":{"pattern":r"[\u0000-\u001f\u007f-\u009f]"}})
        } else {
            json!({"type":"string","minLength":1,"maxLength":MAX_SOURCE_BYTES,"not":{"pattern":r"\u0000"},
                "description":format!("At most {MAX_SOURCE_BYTES} UTF-8 bytes.")})
        };
        if method == "gentleman_shutdown" {
            schema["pattern"] = json!(r"\S");
            schema["description"] = json!(format!(
                "Countdown template with {{remaining}}, {{minutes}} and {{when}}. At most {MAX_SOURCE_BYTES} UTF-8 bytes."
            ));
        }
        schema
    }
    fn check(&self, method: &str, field: &str) -> Result<()> {
        if identifier_field(field) {
            return identifier(field, self);
        }
        text(field, self, MAX_SOURCE_BYTES)?;
        if method == "gentleman_shutdown" && self.trim().is_empty() {
            return Err(Error::invalid(field, "shutdown message cannot be blank"));
        }
        Ok(())
    }
}

fn integer_bounds(method: &str, field: &str) -> (u64, u64) {
    match (method, field) {
        (_, "limit") => (1, super::SNAPSHOT_LIMIT),
        ("give", "count") => (1, 64),
        (_, "before") | ("rollback", "count") => (0, MAX_SAFE_INTEGER),
        _ => (1, MAX_SAFE_INTEGER),
    }
}

impl ArgumentType for u32 {
    fn schema(_: &str, _: &str) -> Value {
        json!({"type":"integer","minimum":0,"maximum":u32::MAX})
    }
    fn check(&self, _: &str, _: &str) -> Result<()> {
        Ok(())
    }
}

impl ArgumentType for super::BTreeMap<String, u32> {
    fn schema(method: &str, field: &str) -> Value {
        json!({"type":"object","additionalProperties":u32::schema(method, field)})
    }
    fn check(&self, _: &str, field: &str) -> Result<()> {
        for name in self.keys() {
            crate::configuration::validate_configured_shard_name(name)
                .map_err(|error| Error::invalid(field, error.to_string()))?;
        }
        Ok(())
    }
}

impl ArgumentType for u64 {
    fn schema(method: &str, field: &str) -> Value {
        let (min, max) = integer_bounds(method, field);
        json!({"type":"integer","minimum":min,"maximum":max})
    }
    fn check(&self, method: &str, field: &str) -> Result<()> {
        let (min, max) = integer_bounds(method, field);
        integer(field, *self, min, max)
    }
}

fn is_fraction(field: &str) -> bool {
    matches!(field, "health" | "hunger" | "sanity" | "moisture")
}

impl ArgumentType for f64 {
    fn schema(_: &str, field: &str) -> Value {
        if is_fraction(field) {
            json!({"type":"number","minimum":0,"maximum":1})
        } else if field == "interval" {
            json!({"type":"number","exclusiveMinimum":0})
        } else if field == "delay" {
            json!({"type":"number","minimum":0})
        } else {
            json!({"type":"number"})
        }
    }
    fn check(&self, _: &str, field: &str) -> Result<()> {
        if is_fraction(field) && !(0.0..=1.0).contains(self) {
            return Err(Error::invalid(
                field,
                "player vital must be finite and between 0 and 1",
            ));
        }
        if field == "interval" {
            positive_duration(field, *self).map(|_| ())
        } else if field == "delay" {
            nonnegative(field, *self)
        } else {
            finite(field, *self)
        }
    }
}

impl ArgumentType for bool {
    fn schema(_: &str, _: &str) -> Value {
        json!({"type":"boolean"})
    }
    fn check(&self, _: &str, _: &str) -> Result<()> {
        Ok(())
    }
}
impl ArgumentType for Box<ClusterConfig> {
    fn schema(_: &str, _: &str) -> Value {
        json!({
            "type":"object","title":"ClusterConfig","required":["shards"],"additionalProperties":false,
            "properties":{
                "shards":{"type":"object","minProperties":1,"additionalProperties":{
                    "type":"object","required":["settings"],"additionalProperties":false,
                    "properties":{
                        "settings":{"type":"object"},"mods":{"type":"object"},
                        "level":{"type":["object","null"]},"world":{"type":["object","null"]}
                    }
                }},
                "settings":{"type":"object"},"downloads":{"type":"object"},"mod_settings":{"type":"object"},
                "token":{"type":"string"},"adminlist":{"type":"string"},
                "blocklist":{"type":"string"},"whitelist":{"type":"string"}
            }
        })
    }
    fn check(&self, _: &str, _: &str) -> Result<()> {
        self.validate_fields()
    }
}
impl ArgumentType for Countdown {
    fn schema(_: &str, _: &str) -> Value {
        json!({
            "type":"object","required":["template"],"additionalProperties":false,
            "properties":{
                "template":String::schema("", "template"),
                "delay":{"type":"number","minimum":0,"default":super::notice_delay()},
                "interval":{"type":"number","exclusiveMinimum":0,"default":super::notice_interval()},
                "parameters":{"type":"object","propertyNames":{"not":{"enum":["remaining","minutes","when"]}},
                    "additionalProperties":{"type":["string","number"]}}
            }
        })
    }
    fn check(&self, _: &str, _: &str) -> Result<()> {
        self.validate()
    }
}

impl ArgumentType for Policy {
    fn schema(_: &str, _: &str) -> Value {
        let defaults = Self::default();
        let minute = json!({"type":"string","description":"HH:MM"});
        json!({
            "type":"object","additionalProperties":false,
            "properties":{
                "timezone":{"type":"string","default":defaults.timezone,"description":"local or an IANA time zone name"},
                "schedule":{"type":"array","default":defaults.schedule,"maxItems":Self::MAX_WINDOWS,
                    "items":{"type":"object","required":["start","end"],"additionalProperties":false,
                        "properties":{"start":minute,"end":minute}}},
                "mod_auto_update":{"type":"boolean","default":defaults.mod_auto_update},
                "idle_regeneration":{"type":"boolean","default":defaults.idle_regeneration}
            }
        })
    }
    fn check(&self, _: &str, field: &str) -> Result<()> {
        self.validate()
            .map_err(|error| Error::invalid(field, error.to_string()))
    }
}

fn edit_pointer() -> Value {
    json!({"type":"string","pattern":"^/(cluster|policy)(/|$)"})
}

fn check_pointer(pointer: &str, value: Option<&Value>) -> Result<()> {
    let path = crate::rooms::edit_path(pointer, value)
        .map_err(|error| Error::invalid("pointer", error.to_string()))?;
    if !crate::rooms::online_field(path) {
        return Err(Error::invalid(
            "pointer",
            "online edits only support cluster and policy fields; deployment and template changes require an inactive room service",
        ));
    }
    Ok(())
}

impl ArgumentType for Vec<(String, Value)> {
    fn schema(_: &str, _: &str) -> Value {
        json!({"type":"array","items":{"type":"array","prefixItems":[edit_pointer(),{}],"minItems":2,"maxItems":2}})
    }
    fn check(&self, _: &str, _: &str) -> Result<()> {
        self.iter()
            .try_for_each(|(path, value)| check_pointer(path, Some(value)))
    }
}
impl ArgumentType for Vec<String> {
    fn schema(_: &str, _: &str) -> Value {
        json!({"type":"array","items":edit_pointer()})
    }
    fn check(&self, _: &str, _: &str) -> Result<()> {
        self.iter().try_for_each(|path| check_pointer(path, None))
    }
}

pub(super) trait Supplied {
    fn supplied(&self) -> bool;
}
impl<T> Supplied for Option<T> {
    fn supplied(&self) -> bool {
        self.is_some()
    }
}
impl<T> Supplied for Vec<T> {
    fn supplied(&self) -> bool {
        !self.is_empty()
    }
}
