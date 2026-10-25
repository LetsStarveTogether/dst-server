//! Sparse configuration models. Defaults and field constraints live with each field.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail, ensure};
use garde::Validate;
use serde::{Deserialize, Serialize};
use serde_json::{Number, Value};

use crate::{lua, validation};

pub trait Resolve {
    fn resolved(&self) -> Value;
}

fn masked<T: Serialize, S: serde::Serializer>(value: &T, serializer: S) -> Result<S::Ok, S::Error> {
    if serde_json::to_value(value)
        .map_err(serde::ser::Error::custom)?
        .is_null()
    {
        serializer.serialize_none()
    } else {
        serializer.serialize_str("**********")
    }
}

macro_rules! scalar_resolve {
    ($($ty:ty),* $(,)?) => {$(
        impl Resolve for $ty {
            fn resolved(&self) -> Value {
                serde_json::to_value(self).expect("serializable configuration value")
            }
        }
    )*};
}

scalar_resolve!(
    String,
    bool,
    u64,
    i64,
    Number,
    Value,
    crate::validation::FiniteNumber
);

impl<T: Resolve> Resolve for Option<T> {
    fn resolved(&self) -> Value {
        self.as_ref().map_or(Value::Null, Resolve::resolved)
    }
}

impl<T: Resolve> Resolve for Box<T> {
    fn resolved(&self) -> Value {
        self.as_ref().resolved()
    }
}

impl<T: Resolve> Resolve for Vec<T> {
    fn resolved(&self) -> Value {
        Value::Array(self.iter().map(Resolve::resolved).collect())
    }
}

impl<T: Resolve, const N: usize> Resolve for [T; N] {
    fn resolved(&self) -> Value {
        Value::Array(self.iter().map(Resolve::resolved).collect())
    }
}

impl<T: Resolve> Resolve for BTreeMap<String, T> {
    fn resolved(&self) -> Value {
        Value::Object(
            self.iter()
                .map(|(key, value)| (key.clone(), value.resolved()))
                .collect(),
        )
    }
}

macro_rules! field_default {
    ($ty:ty) => {
        <$ty as Default>::default()
    };
    ($ty:ty, $default:expr) => {
        $default
    };
}

// The outer Option records presence, including an explicit null in the inner Option.
macro_rules! overlay_fields {
    ($base:ident, $patch:ident, $($field:ident),+ $(,)?) => {
        $(if $patch.$field.is_some() {
            $base.$field.clone_from(&$patch.$field);
        })+
    };
}

macro_rules! sparse_model {
    (
        fields $(#[$meta:meta])* $name:ident {
            required { $($(#[$required_meta:meta])* $required:ident: $required_ty:ty,)* }
            optional { $($(#[$field_meta:meta])* $field:ident: $ty:ty,)* }
        }
    ) => {
        $(#[$meta])*
        #[derive(Clone, PartialEq, Serialize, Validate)]
        #[garde(allow_unvalidated)]
        pub struct $name {
            $($(#[$required_meta])* pub $required: $required_ty,)*
            $(
                $(#[$field_meta])*
                #[serde(skip_serializing_if = "Option::is_none")]
                pub $field: Option<$ty>,
            )*
        }

        validation::object! {
            @deserialize
            #[serde(deny_unknown_fields)]
            struct $name {
                $($required: $required_ty,)*
                $(
                    #[serde(default, deserialize_with = "validation::present")]
                    $field: Option<$ty>,
                )*
            }
        }
    };
    (patch $name:ident { $($(#[$meta:meta])* $field:ident: $ty:ty $(= $default:expr)?,)* }
        $(when_present { $($present:ident),+ })?) => {
        sparse_model! {
            #[derive(Default)]
            $name {
                required {}
                optional { $($(#[$meta])* $field: $ty $(= $default)?,)* }
                $(when_present { $($present),+ })?
            }
        }

        impl $name {
            pub(super) fn overlay(&mut self, patch: &Self) {
                overlay_fields!(self, patch, $($field,)*);
            }
        }
    };
    (
        $(#[$meta:meta])* $name:ident {
            required { $($(#[$required_meta:meta])* $required:ident: $required_ty:ty,)* }
            optional { $($(#[$field_meta:meta])* $field:ident: $ty:ty $(= $default:expr)? $(=> $adjust:ident)?,)* }
            $(when_present { $($present:ident),+ })?
        }
    ) => {
        sparse_model! {
            fields $(#[$meta])* $name {
                required { $($(#[$required_meta])* $required: $required_ty,)* }
                optional { $($(#[$field_meta])* $field: $ty,)* }
            }
        }

        impl $name {
            $(pub fn $field(&self) -> $ty {
                self.$field.clone().unwrap_or_else(|| field_default!($ty $(, $default)?))$(.$adjust(self))?
            })*
        }

        impl Resolve for $name {
            fn resolved(&self) -> Value {
                let fields = [
                    $((stringify!($required).trim_start_matches("r#").into(), self.$required.resolved()),)*
                    $((stringify!($field).trim_start_matches("r#").into(), self.$field().resolved()),)*
                ].into_iter().collect();
                $(
                    let mut fields: serde_json::Map<_, _> = fields;
                    $(if self.$present.is_none() { fields.remove(stringify!($present)); })+
                )?
                Value::Object(fields)
            }
        }

        impl std::fmt::Debug for $name {
            fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                super::redact(serde_json::to_value(self).expect("serializable configuration")).fmt(formatter)
            }
        }
    };
}

macro_rules! choices {
    ($(
        $(#[$meta:meta])*
        $name:ident { $($(#[$variant_meta:meta])* $variant:ident,)+ }
    )+) => {$(
        $(#[$meta])*
        #[derive(Clone, Debug, PartialEq, Serialize)]
        #[serde(rename_all = "snake_case")]
        pub enum $name {
            $($(#[$variant_meta])* $variant,)+
        }
        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                use serde::de::IntoDeserializer;

                type Remote = $name;
                $(#[$meta])*
                #[derive(Deserialize)]
                #[serde(remote = "Remote", rename_all = "snake_case")]
                enum Choice {
                    $($(#[$variant_meta])* $variant,)+
                }
                Choice::deserialize(String::deserialize(deserializer)?.into_deserializer())
            }
        }
        scalar_resolve!($name);
    )+};
}

macro_rules! world_model {
    ($name:ident, $loaded:ident {
        $($(#[$meta:meta])* $field:ident: $ty:ty $(= $default:expr)?,)*
    } loaded {
        $($(#[$extra_meta:meta])* $extra:ident: $extra_ty:ty $(= $extra_default:expr)?,)*
    }) => {
        sparse_model! { patch $name {
            $($(#[$meta])* $field: $ty $(= $default)?,)*
        } }

        impl $name {
            fn loaded(&self) -> $loaded {
                $loaded { $($field: self.$field.clone(),)* ..Default::default() }
            }
        }

        impl $loaded {
            fn overlay(&mut self, patch: &Self) {
                overlay_fields!(self, patch, $($field,)* $($extra,)*);
                self.custom.extend(patch.custom.clone());
            }
        }

        #[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Validate)]
        #[garde(allow_unvalidated)]
        pub struct $loaded {
            $(
                $(#[$meta])*
                #[serde(default, deserialize_with = "validation::present", skip_serializing_if = "Option::is_none")]
                pub $field: Option<$ty>,
            )*
            $(
                $(#[$extra_meta])*
                #[serde(default, deserialize_with = "validation::present", skip_serializing_if = "Option::is_none")]
                pub $extra: Option<$extra_ty>,
            )*
            #[serde(flatten)]
            #[garde(dive)]
            pub custom: BTreeMap<String, LuaScalar>,
        }

        impl Resolve for $loaded {
            fn resolved(&self) -> Value {
                let mut value = Value::Object([
                    $((stringify!($field).trim_start_matches("r#").into(), self.$field.clone().unwrap_or_else(|| field_default!($ty $(, $default)?)).resolved()),)*
                    $((stringify!($extra).trim_start_matches("r#").into(), self.$extra.clone().unwrap_or_else(|| field_default!($extra_ty $(, $extra_default)?)).resolved()),)*
                ].into_iter().collect());
                value.as_object_mut().expect("world fields").extend(
                    self.custom.iter().map(|(key, value)| (key.clone(), value.resolved()))
                );
                value
            }
        }
    };
}

trait IniValue: Sized + Resolve {
    fn parse(text: String) -> Result<Self>;

    fn literal(text: &str) -> Result<Value> {
        Ok(Self::parse(text.into())?.resolved())
    }
}

impl IniValue for bool {
    fn parse(text: String) -> Result<Self> {
        if text.eq_ignore_ascii_case("true") {
            return Ok(true);
        }
        ensure!(
            text.eq_ignore_ascii_case("false"),
            "INI boolean must be true or false"
        );
        Ok(false)
    }
}

impl IniValue for u64 {
    fn parse(text: String) -> Result<Self> {
        ensure!(
            !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()),
            "INI integer must be unsigned decimal"
        );
        text.parse().context("INI integer exceeds uint64")
    }
}

impl IniValue for String {
    fn parse(text: String) -> Result<Self> {
        Ok(text)
    }
}

impl<T: IniValue> IniValue for Option<T> {
    fn parse(text: String) -> Result<Self> {
        T::parse(text).map(Some)
    }
}

impl IniValue for ClusterLanguage {
    fn parse(text: String) -> Result<Self> {
        use serde::de::value::{Error, StringDeserializer};
        Self::deserialize(StringDeserializer::<Error>::new(text))
            .map_err(|_| anyhow::anyhow!("invalid cluster language"))
    }

    // The single-field API reads a string literal before model validation.
    fn literal(text: &str) -> Result<Value> {
        Ok(text.into())
    }
}

macro_rules! ini_model {
    ($name:ident { $($section:literal { $($(#[$meta:meta])* $field:ident: $ty:ty $(= $default:expr)?,)* })* }
        when_present { $($present:ident),+ }) => {
        sparse_model! { patch $name {
            $($($(#[$meta])* $field: $ty $(= $default)?,)*)*
        } when_present { $($present),+ } }

        impl $name {
            pub const SECTIONS: &'static [(&'static str, &'static [&'static str])] = &[
                $(($section, &[$(stringify!($field)),*])),*
            ];

            pub fn parse_field(section: &str, name: &str, text: &str) -> Result<Value> {
                match name {
                    $($(stringify!($field) if section.eq_ignore_ascii_case($section) => <$ty as IniValue>::literal(text),)*)*
                    _ => bail!("unknown INI option"),
                }
            }

            pub(crate) fn from_ini(document: crate::files::IniDocument) -> Result<Self> {
                use super::checks::Check;
                let settings = Self::from_ini_fields(document)?;
                settings.check()?;
                Ok(settings)
            }

            pub(super) fn with_clears(mut self, source: &str) -> Result<Self> {
                for field in source.lines().filter_map(|line| line.trim().strip_prefix(super::CLEAR_INI_FIELD)) {
                    match field {
                        $(stringify!($present) => ensure!(self.$present.replace(None).is_none(), "duplicate INI option"),)+
                        _ => bail!("invalid nullable INI option"),
                    }
                }
                Ok(self)
            }

            pub(super) fn from_ini_fields(document: crate::files::IniDocument) -> Result<Self> {
                let mut settings = Self::default();
                for (section, fields) in document {
                    match section.as_str() {
                        $(s if s.eq_ignore_ascii_case($section) => {
                            for (name, text) in fields {
                                match name.as_str() {
                                    $(stringify!($field) => {
                                        settings.$field = Some(<$ty as IniValue>::parse(text)
                                            .with_context(|| format!("invalid {section}.{name}"))?);
                                    })*
                                    _ => bail!("unknown INI option"),
                                }
                            }
                        })*
                        _ => bail!("unknown INI section"),
                    }
                }
                Validate::validate(&settings)?;
                Ok(settings)
            }
        }
    };
}

fn lua_value(value: &Value, _: &()) -> garde::Result {
    lua::render_literal(value)
        .map(|_| ())
        .map_err(|_| garde::Error::new("invalid literal Lua value"))
}

fn lua_scalar(value: &Value, context: &()) -> garde::Result {
    if !matches!(value, Value::String(_) | Value::Bool(_) | Value::Number(_)) {
        return Err(garde::Error::new(
            "world overrides require scalar Lua values",
        ));
    }
    lua_value(value, context)
}

fn unit_interval(value: &Number, _: &()) -> garde::Result {
    if value
        .as_f64()
        .is_some_and(|value| value.is_finite() && (0.0..=1.0).contains(&value))
    {
        Ok(())
    } else {
        Err(garde::Error::new("number must be between zero and one"))
    }
}

fn master_host(value: &str, _: &()) -> garde::Result {
    crate::configuration::validate_host(value).map_err(|error| garde::Error::new(error.to_string()))
}

fn unique<T: Ord>(value: &Option<Vec<T>>, _: &()) -> garde::Result {
    if value
        .as_ref()
        .is_none_or(|items| items.iter().collect::<BTreeSet<_>>().len() == items.len())
    {
        Ok(())
    } else {
        Err(garde::Error::new("items must be unique"))
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(transparent)]
#[garde(transparent)]
pub struct LuaValue(#[garde(custom(lua_value))] pub Value);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(transparent)]
#[garde(transparent)]
pub struct LuaScalar(#[garde(custom(lua_scalar))] pub Value);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(transparent)]
#[garde(transparent)]
pub struct UnitInterval(#[garde(custom(unit_interval))] pub Number);

scalar_resolve!(LuaValue, LuaScalar, UnitInterval);

include!("models.rs");
include!("world.rs");
