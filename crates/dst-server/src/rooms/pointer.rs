//! RFC 6901 JSON Pointer lookup and sparse field editing for Room values.

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use crate::settings::{self, types::Resolve};

pub(crate) fn pointer_within(pointer: &str, prefix: &str) -> bool {
    pointer == prefix
        || pointer
            .strip_prefix(prefix)
            .is_some_and(|rest| rest.starts_with('/'))
}

pub(super) fn check_pointer(pointer: &str) -> Result<()> {
    ensure!(
        pointer.is_empty() || pointer.starts_with('/'),
        "invalid JSON Pointer"
    );
    ensure!(
        pointer
            .split('~')
            .skip(1)
            .all(|tail| tail.starts_with(['0', '1'])),
        "invalid JSON Pointer escape"
    );
    Ok(())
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
        edit_pointer(&mut value, &defaults, pointer.as_ref(), change, false)?;
    }
    for pointer in unset {
        edit_pointer(&mut value, &defaults, pointer.as_ref(), &Value::Null, true)?;
    }
    Ok(value)
}

fn pointer_index(part: &str, length: usize) -> Result<usize> {
    ensure!(
        !part.is_empty()
            && part.bytes().all(|byte| byte.is_ascii_digit())
            && (part == "0" || !part.starts_with('0')),
        "invalid JSON Pointer array index"
    );
    let index = part
        .parse::<usize>()
        .context("invalid JSON Pointer array index")?;
    ensure!(index < length, "JSON Pointer array index is out of range");
    Ok(index)
}

pub(crate) fn edit_parts(pointer: &str, value: &Value) -> Result<Vec<String>> {
    check_pointer(pointer)?;
    let parts: Vec<_> = pointer
        .split('/')
        .skip(1)
        .map(|part| part.replace("~1", "/").replace("~0", "~"))
        .collect();
    ensure!(
        !parts.is_empty() && parts[0] != "number",
        "room identity cannot be changed through a configuration field"
    );
    ensure!(
        matches!(parts[0].as_str(), "cluster" | "policy" | "deployment") || pointer == "/template",
        "edits must target /cluster, /policy, /deployment or the /template label"
    );
    if parts[0] == "cluster" {
        let permission = if let Some(field) = parts.get(1) {
            settings::PERMISSION_FIELDS.contains(&field.as_str())
        } else {
            value.as_object().is_some_and(|fields| {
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
    Ok(parts)
}

fn edit_pointer(
    data: &mut Value,
    defaults: &Value,
    pointer: &str,
    value: &Value,
    unset: bool,
) -> Result<()> {
    let mut parts = edit_parts(pointer, value)?;
    let key = parts.pop().expect("nonempty pointer");
    let mut target = data;
    let mut fallback = defaults;
    for part in parts {
        match target {
            Value::Object(object) => {
                fallback = &fallback[&part];
                target = object.entry(part).or_insert_with(|| match fallback {
                    Value::Object(_) => json!({}),
                    Value::Array(_) => fallback.clone(),
                    _ => Value::Null,
                });
            }
            Value::Array(array) => {
                let index = pointer_index(&part, array.len())?;
                fallback = &fallback[index];
                target = &mut array[index];
            }
            _ => bail!("JSON Pointer cannot traverse a scalar"),
        }
    }
    match target {
        Value::Object(object) => {
            if unset {
                ensure!(
                    object.remove(&key).is_some(),
                    "JSON Pointer field is absent"
                );
            } else {
                object.insert(key, value.clone());
            }
        }
        Value::Array(array) if key == "-" && !unset => array.push(value.clone()),
        Value::Array(array) => {
            let index = pointer_index(&key, array.len())?;
            if unset {
                array.remove(index);
            } else {
                array[index] = value.clone();
            }
        }
        _ => bail!("JSON Pointer parent is not an object or array"),
    }
    Ok(())
}
