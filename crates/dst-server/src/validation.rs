//! Typed input validation with bounded, value-free diagnostics.

use garde::Validate;
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{DeserializeOwned, DeserializeSeed, IntoDeserializer, MapAccess},
};
use serde_json::Number;

// Serde's derived struct and adjacently tagged enum visitors also accept positional arrays.
// Require a map first, then let the derive handle field names, defaults and nested diagnostics.
macro_rules! object {
    (#[derive($($derive:path),+)] $(#[$($attr:tt)*])* $vis:vis $kind:ident $name:ident $fields:tt) => {
        #[derive($($derive),+)]
        $(#[$($attr)*])*
        $vis $kind $name $fields

        $crate::validation::object!(@deserialize $(#[$($attr)*])* #[serde(deny_unknown_fields)] $kind $name $fields);
    };
    (@deserialize #[serde(tag = $tag:literal, $($args:tt)*)] $(#[$attr:meta])* enum $name:ident $fields:tt) => {
        $crate::validation::object!(@deserialize $tag #[serde(tag = $tag, $($args)*)] $(#[$attr])* enum $name $fields);
    };
    (@deserialize $($tag:literal)? $(#[$attr:meta])* $kind:ident $name:ident $fields:tt) => {
        impl<'de> serde::Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
                use serde::de::{MapAccess, Visitor, value::MapAccessDeserializer};

                struct Object;
                impl<'de> Visitor<'de> for Object {
                    type Value = $name;

                    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        formatter.write_str(concat!("a ", stringify!($name), " object"))
                    }

                    fn visit_map<A: MapAccess<'de>>(self, map: A) -> std::result::Result<$name, A::Error> {
                        type Remote = $name;
                        #[derive(serde::Deserialize)]
                        #[serde(remote = "Remote", bound = "")]
                        $(#[$attr])*
                        $kind Fields $fields

                        $(let map = $crate::validation::string_tag(map, $tag);)?
                        Fields::deserialize(MapAccessDeserializer::new(map))
                    }
                }
                deserializer.deserialize_map(Object)
            }
        }
    };
}
pub(crate) use object;

// Serde also accepts {"variant": null} for enum tags. Only intercept the tag so
// payloads keep their original number representation and nested error paths.
pub(crate) fn string_tag<'de, A: MapAccess<'de>>(
    map: A,
    tag: &'static str,
) -> impl MapAccess<'de, Error = A::Error> {
    struct Tagged<A> {
        map: A,
        tag: &'static str,
        at_tag: bool,
    }

    impl<'de, A: MapAccess<'de>> MapAccess<'de> for Tagged<A> {
        type Error = A::Error;

        fn next_key_seed<K: DeserializeSeed<'de>>(
            &mut self,
            seed: K,
        ) -> Result<Option<K::Value>, Self::Error> {
            let Some(key) = self.map.next_key::<String>()? else {
                return Ok(None);
            };
            self.at_tag = key == self.tag;
            seed.deserialize(key.into_deserializer()).map(Some)
        }

        fn next_value_seed<V: DeserializeSeed<'de>>(
            &mut self,
            seed: V,
        ) -> Result<V::Value, Self::Error> {
            if self.at_tag {
                seed.deserialize(self.map.next_value::<String>()?.into_deserializer())
            } else {
                self.map.next_value_seed(seed)
            }
        }
    }
    Tagged {
        map,
        tag,
        at_tag: false,
    }
}

#[derive(Debug, thiserror::Error)]
#[error("invalid value at {path}")]
pub struct Invalid {
    pub path: String,
}

pub fn decode<'de, T>(value: impl Deserializer<'de>) -> Result<T, Invalid>
where
    T: DeserializeOwned + Validate<Context = ()>,
{
    let parsed: T = serde_path_to_error::deserialize(value).map_err(|error| Invalid {
        path: error.path().to_string(),
    })?;
    check(&parsed)?;
    Ok(parsed)
}

pub fn check<T: Validate<Context = ()>>(value: &T) -> Result<(), Invalid> {
    value.validate().map_err(|report| Invalid {
        path: report
            .iter()
            .next()
            .map(|(path, _)| path.to_string())
            .unwrap_or_default(),
    })
}

/// An absent field stays None; an explicit null is parsed by T.
pub fn present<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

pub fn finite(value: &Number, _: &()) -> garde::Result {
    if value.as_f64().is_some_and(f64::is_finite) {
        Ok(())
    } else {
        Err(garde::Error::new("number must be finite"))
    }
}

pub fn is_true(value: &bool, _: &()) -> garde::Result {
    if *value {
        Ok(())
    } else {
        Err(garde::Error::new("must be true"))
    }
}

/// Retain the producer's integer or floating-point representation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Validate)]
#[serde(transparent)]
#[garde(transparent)]
pub struct FiniteNumber(#[garde(custom(finite))] pub Number);
