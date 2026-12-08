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

pub(super) fn get_pointer<'a>(mut current: &'a Value, pointer: &str) -> Result<&'a Value> {
    for part in pointer_parts(pointer)? {
        current = pointer_item(current, &part)?;
    }
    Ok(current)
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

fn pointer_parts(pointer: &str) -> Result<Vec<String>> {
    if pointer.is_empty() {
        return Ok(Vec::new());
    }
    ensure!(pointer.starts_with('/'), "invalid JSON Pointer");
    pointer[1..]
        .split('/')
        .map(|part| {
            let mut decoded = String::with_capacity(part.len());
            let mut characters = part.chars();
            while let Some(character) = characters.next() {
                decoded.push(if character == '~' {
                    match characters.next() {
                        Some('0') => '~',
                        Some('1') => '/',
                        _ => bail!("invalid JSON Pointer escape"),
                    }
                } else {
                    character
                });
            }
            Ok(decoded)
        })
        .collect()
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

fn pointer_item<'a>(value: &'a Value, part: &str) -> Result<&'a Value> {
    match value {
        Value::Object(object) => object.get(part).context("JSON Pointer field is absent"),
        Value::Array(array) => Ok(&array[pointer_index(part, array.len())?]),
        _ => bail!("JSON Pointer cannot traverse a scalar"),
    }
}

fn pointer_item_mut<'a>(value: &'a mut Value, part: &str) -> Result<&'a mut Value> {
    match value {
        Value::Object(object) => object.get_mut(part).context("JSON Pointer field is absent"),
        Value::Array(array) => {
            let index = pointer_index(part, array.len())?;
            Ok(&mut array[index])
        }
        _ => bail!("JSON Pointer cannot traverse a scalar"),
    }
}

pub(crate) fn edit_parts(pointer: &str, value: &Value) -> Result<Vec<String>> {
    let parts = pointer_parts(pointer)?;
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
    let parts = edit_parts(pointer, value)?;
    let mut target = data;
    let mut fallback = Some(defaults);
    for part in &parts[..parts.len() - 1] {
        fallback = fallback.and_then(|parent| pointer_item(parent, part).ok());
        if let Value::Object(object) = target
            && !object.contains_key(part)
        {
            match fallback {
                Some(Value::Object(_)) => {
                    object.insert(part.clone(), json!({}));
                }
                Some(Value::Array(array)) => {
                    object.insert(part.clone(), Value::Array(array.clone()));
                }
                _ => {}
            }
        }
        target = pointer_item_mut(target, part)?;
    }
    let key = parts.last().expect("nonempty pointer");
    match target {
        Value::Object(object) => {
            if unset {
                ensure!(object.remove(key).is_some(), "JSON Pointer field is absent");
            } else {
                object.insert(key.clone(), value.clone());
            }
        }
        Value::Array(array) if key == "-" && !unset => array.push(value.clone()),
        Value::Array(array) => {
            let index = pointer_index(key, array.len())?;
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
