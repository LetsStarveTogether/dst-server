//! RFC 6901 JSON Pointer lookup and sparse field editing for Room values.

use anyhow::{Context, Result, bail, ensure};
use jsonptr::{Pointer, Token};
use serde_json::{Value, json};

use crate::settings::{self, types::Resolve};

pub(super) fn parse(path: &str) -> Result<&Pointer> {
    Pointer::parse(path).context("invalid JSON Pointer")
}

pub(crate) fn pointer_within(path: &str, prefix: &'static str) -> bool {
    Pointer::parse(path).is_ok_and(|path| path.starts_with(Pointer::from_static(prefix)))
}

pub(crate) fn online_field(path: &Pointer) -> bool {
    path.starts_with(Pointer::from_static("/cluster"))
        || path.starts_with(Pointer::from_static("/policy"))
}

pub(crate) fn edit_fields<S: AsRef<str>>(
    mut value: Value,
    mut defaults: Value,
    changes: &[(S, Value)],
    unset: &[S],
) -> Result<Value> {
    if let Some(cluster) = defaults.get_mut("cluster").and_then(Value::as_object_mut) {
        // A field edit can supply part of a previously inherited native file.
        cluster
            .entry("mod_settings")
            .or_insert_with(|| settings::types::ModSettings::default().resolved());
        cluster
            .entry("downloads")
            .or_insert_with(|| settings::types::WorkshopDownloads::default().resolved());
    }
    for (pointer, change) in changes {
        edit_pointer(&mut value, &defaults, pointer.as_ref(), Some(change))?;
    }
    for pointer in unset {
        edit_pointer(&mut value, &defaults, pointer.as_ref(), None)?;
    }
    Ok(value)
}

fn array_index(token: &Token<'_>, len: usize) -> Result<usize> {
    token
        .to_index()
        .context("invalid JSON Pointer array index")?
        .for_len(len)
        .context("JSON Pointer array index is out of range")
}

pub(crate) fn edit_path<'a>(path: &'a str, value: Option<&Value>) -> Result<&'a Pointer> {
    let path = parse(path)?;
    let (root, tail) = path
        .split_front()
        .context("room identity cannot be changed through a configuration field")?;
    ensure!(
        root.encoded() != "number",
        "room identity cannot be changed through a configuration field"
    );
    ensure!(
        matches!(root.encoded(), "cluster" | "policy" | "deployment")
            || path.as_str() == "/template",
        "edits must target /cluster, /policy, /deployment or the /template label"
    );
    if root.encoded() == "cluster" {
        let permission = if let Some(field) = tail.first() {
            settings::PERMISSION_FIELDS.contains(&field.encoded())
        } else {
            value.and_then(Value::as_object).is_some_and(|fields| {
                settings::PERMISSION_FIELDS
                    .iter()
                    .any(|field| fields.contains_key(*field))
            })
        };
        ensure!(
            !permission,
            "permission lists are managed through player commands"
        );
    }
    Ok(path)
}

fn edit_pointer(
    data: &mut Value,
    defaults: &Value,
    pointer: &str,
    value: Option<&Value>,
) -> Result<()> {
    let (parent, key) = edit_path(pointer, value)?
        .split_back()
        .expect("validated nonempty edit path");
    let mut target = data;
    let mut fallback = defaults;
    for part in parent.tokens() {
        match target {
            Value::Object(object) => {
                let field = part.decoded();
                fallback = &fallback[field.as_ref()];
                // Only inherit the container shape. A prior edit may have cleared the old entries.
                target = object.entry(field).or_insert_with(|| match fallback {
                    Value::Object(_) => json!({}),
                    Value::Array(_) => json!([]),
                    _ => Value::Null,
                });
            }
            Value::Array(array) => {
                let index = array_index(&part, array.len())?;
                fallback = &fallback[index];
                target = &mut array[index];
            }
            _ => bail!("JSON Pointer cannot traverse a scalar"),
        }
    }
    match (target, value) {
        (Value::Object(object), Some(value)) => {
            object.insert(key.decoded().into_owned(), value.clone());
        }
        (Value::Object(object), None) => {
            ensure!(
                object.remove(key.decoded().as_ref()).is_some(),
                "JSON Pointer field is absent"
            );
        }
        (Value::Array(array), Some(value)) if key.is_next() => array.push(value.clone()),
        (Value::Array(array), value) => {
            let index = array_index(&key, array.len())?;
            if let Some(value) = value {
                array[index] = value.clone();
            } else {
                array.remove(index);
            }
        }
        _ => bail!("JSON Pointer parent is not an object or array"),
    }
    Ok(())
}
