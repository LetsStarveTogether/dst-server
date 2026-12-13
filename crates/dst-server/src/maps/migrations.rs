use std::collections::{HashMap, HashSet};

use serde_json::Value;

use super::{Link, Point};
use crate::{Error, ErrorCode, Result, model, saves::SavedEntity};

/// Match directed worldmigrator bindings in two selections made with `include_data`.
/// Pass native shard IDs. Saved bindings say nothing about live portal availability.
pub fn migrations(
    source_id: &str,
    source: &[SavedEntity],
    target_id: &str,
    target: &[SavedEntity],
) -> Result<Vec<Link>> {
    for (field, id) in [("source_id", source_id), ("target_id", target_id)] {
        model::identifier(field, id)?;
        if id.trim().is_empty() || id == "0" {
            return Err(Error::invalid(field, "expected a valid shard ID"));
        }
    }
    if source_id == target_id {
        return Err(Error::invalid("target_id", "shard IDs must differ"));
    }

    // Activate sends the source ID. Only the receiving portal checks receivedPortal.
    let departures = bindings(source, target_id, "source", |m| &m["id"])?;
    let arrivals: HashMap<_, _> = bindings(
        target,
        source_id,
        "target",
        |m| match &m["receivedPortal"] {
            Value::Null | Value::Bool(false) => &m["recievedPortal"],
            id => id,
        },
    )?
    .into_iter()
    .collect();
    let mut pairs = Vec::new();
    for (id, entry) in departures {
        if let Some(exit) = arrivals.get(id) {
            pairs.push([position(entry)?, position(exit)?]);
        }
    }
    Ok(pairs)
}

fn bindings<'a>(
    records: &'a [SavedEntity],
    peer: &str,
    side: &str,
    portal_id: fn(&Value) -> &Value,
) -> Result<Vec<(&'a Value, &'a SavedEntity)>> {
    let mut known = false;
    let mut seen = HashSet::new();
    let mut selected = Vec::new();
    for entity in records {
        let Some(m) = entity.data.as_ref().and_then(|d| d.get("worldmigrator")) else {
            continue;
        };
        let Some(world) = m["linkedWorld"].as_str() else {
            continue;
        };
        let id = portal_id(m);
        if world.trim().is_empty()
            || world == "0"
            || !(id.is_u64() || id.as_str().is_some_and(|s| !s.is_empty()))
        {
            continue;
        }
        known = true;
        if world == peer {
            if !seen.insert(id) {
                return Err(Error::new(
                    ErrorCode::Conflict,
                    format!("ambiguous {side} portal {id}"),
                ));
            }
            selected.push((id, entity));
        }
    }
    if !known {
        return Err(Error::invalid(
            side,
            format!("{side} worldmigrator bindings are unavailable, query with include_data"),
        ));
    }
    Ok(selected)
}

fn position(entity: &SavedEntity) -> Result<Point> {
    match (entity.x, entity.z) {
        (Some(x), Some(z)) if x.is_finite() && z.is_finite() => Ok([x, z]),
        _ => Err(Error::invalid(
            "position",
            "expected finite portal coordinates",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn portal(x: f64, binding: Value) -> SavedEntity {
        SavedEntity {
            prefab: "portal".into(),
            id: Some(71),
            x: Some(x),
            y: None,
            z: Some(-x),
            data: Some(json!({"worldmigrator": binding})),
        }
    }

    #[test]
    fn matches_the_sending_portal_and_both_shard_ids() -> Result<()> {
        let source = [
            portal(1., json!({"linkedWorld":"2","id":7,"receivedPortal":4})),
            portal(2., json!({"linkedWorld":"3","id":71})),
            portal(3., json!({"linkedWorld":"2","id":"7"})),
        ];
        let target = [
            portal(4., json!({"linkedWorld":"1","id":8,"receivedPortal":"7"})),
            portal(5., json!({"linkedWorld":"1","id":9,"recievedPortal":7})),
            portal(6., json!({"linkedWorld":"3","id":10,"receivedPortal":7})),
            portal(7., json!({"linkedWorld":"1","id":11,"receivedPortal":71})),
        ];
        assert_eq!(
            migrations("1", &source, "2", &target)?,
            [[[1., -1.], [5., -5.]], [[3., -3.], [4., -4.]],]
        );
        assert!(migrations("2", &target, "1", &source)?.is_empty());
        Ok(())
    }

    #[test]
    fn missing_evidence_ambiguous_portals_and_bad_coordinates_are_errors() {
        let entry = portal(1., json!({"linkedWorld":"2","id":7}));
        let exit = portal(2., json!({"linkedWorld":"1","receivedPortal":7}));
        let source = std::slice::from_ref(&entry);
        let target = std::slice::from_ref(&exit);
        let missing = [portal(3., json!({"id":7}))];
        assert!(migrations("1", &missing, "2", target).is_err());
        assert!(migrations("1", source, "2", &missing).is_err());
        assert!(migrations("1", source, "1", target).is_err());
        let duplicate = [entry.clone(), entry.clone()];
        assert_eq!(
            migrations("1", &duplicate, "2", target).unwrap_err().code,
            ErrorCode::Conflict
        );
        let duplicate = [exit.clone(), exit.clone()];
        assert_eq!(
            migrations("1", source, "2", &duplicate).unwrap_err().code,
            ErrorCode::Conflict
        );
        let invalid = [SavedEntity { z: None, ..exit }];
        assert!(migrations("1", source, "2", &invalid).is_err());
    }
}
