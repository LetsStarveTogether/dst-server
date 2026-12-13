//! Compare original generation records, retaining typed Lua keys and file-local references.
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;

use super::{
    WorldSections as Sections, WorldValue as Literal, lua, sections,
    world::{key, take_budget},
};
use lua::Key;

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
pub struct GenerationDifference {
    /// Changed top-level records, including presence or absence of the whole `ents` table.
    pub sections: Vec<String>,
    /// Changed, added, or removed groups in `ents`.
    pub prefabs: Vec<String>,
}

impl GenerationDifference {
    pub fn is_equal(&self) -> bool {
        self.sections.is_empty() && self.prefabs.is_empty()
    }
}

/// Compare two initial vanilla world files, including their gameplay state and entity data.
/// The caller identifies the generation stage when collecting both files.
/// The native generator allocates a new `meta.session_identifier` for each independent world.
/// Its value may be ignored only when no other string in either file refers to it.
/// Tables compare by key. Entity indices within each prefab, IDs and references must match.
/// This does not check the companion `.meta` file or try loading the room.
pub fn compare_generated(left: &[u8], right: &[u8]) -> Result<GenerationDifference> {
    compare(left, right, lua::MAX_VALUES)
}

pub(super) fn compare(left: &[u8], right: &[u8], limit: usize) -> Result<GenerationDifference> {
    let mut budgets = [limit; 2];
    let (a, left_session) =
        generation_sections(left, &mut budgets[0]).context("left generated world")?;
    let (b, right_session) =
        generation_sections(right, &mut budgets[1]).context("right generated world")?;
    let normalize = match (left_session, right_session) {
        (Some(a), Some(b)) if a != b => {
            lua::unique_session(left, [&a, &b])? && lua::unique_session(right, [&a, &b])?
        }
        _ => false,
    };
    let mut changes = differences(&a.groups, &b.groups, &mut budgets, |name, raw, budget| {
        world_record(name, raw, normalize, budget)
    })?;
    if a.entities.is_some() != b.entities.is_some() {
        changes.push("ents".into());
        changes.sort_unstable();
    }
    let empty = BTreeMap::new();
    Ok(GenerationDifference {
        sections: changes,
        prefabs: differences(
            a.entities.as_ref().unwrap_or(&empty),
            b.entities.as_ref().unwrap_or(&empty),
            &mut budgets,
            |_, raw, budget| Literal::read(raw, budget),
        )?,
    })
}

fn generation_sections<'a>(
    bytes: &'a [u8],
    budget: &mut usize,
) -> Result<(Sections<'a>, Option<Cow<'a, str>>)> {
    let sections = sections(bytes, None, budget)?;
    ensure!(sections.groups.contains_key("map"), "world is missing map");
    let mut session = None;
    if let Some(meta) = sections.groups.get("meta") {
        lua::table(meta, |key, raw| {
            if matches!(key, Key::Name(name) if name == "session_identifier") {
                let id = lua::string(raw)?;
                ensure!(
                    id.len() == 16 && id.bytes().all(|b| b.is_ascii_hexdigit()),
                    "malformed meta.session_identifier"
                );
                ensure!(
                    session.replace(id).is_none(),
                    "duplicate meta.session_identifier"
                );
            }
            Ok(())
        })?;
    }
    Ok((sections, session))
}

fn differences(
    left: &BTreeMap<String, &[u8]>,
    right: &BTreeMap<String, &[u8]>,
    [left_budget, right_budget]: &mut [usize; 2],
    read: impl for<'a> Fn(&str, &'a [u8], &mut usize) -> Result<Literal<'a>>,
) -> Result<Vec<String>> {
    let mut changes = Vec::new();
    for name in left.keys().chain(right.keys()).collect::<BTreeSet<_>>() {
        let left_raw = left.get(name);
        let right_raw = right.get(name);
        let before = *left_budget;
        let a = left_raw
            .map(|raw| read(name, raw, left_budget))
            .transpose()
            .with_context(|| format!("left {name} record"))?;
        let right_context = || format!("right {name} record");
        if left_raw == right_raw {
            take_budget(right_budget, before - *left_budget).with_context(right_context)?;
            continue;
        }
        let b = right_raw
            .map(|raw| read(name, raw, right_budget))
            .transpose()
            .with_context(right_context)?;
        if a != b {
            changes.push(name.clone());
        }
    }
    Ok(changes)
}

fn world_record<'a>(
    name: &str,
    raw: &'a [u8],
    normalize: bool,
    budget: &mut usize,
) -> Result<Literal<'a>> {
    let mut literal = Literal::read(raw, budget)?;
    match (name, &mut literal) {
        ("map", Literal::Table(map)) => {
            for field in ["width", "height", "tiles"] {
                ensure!(map.contains_key(&key(field)), "missing map.{field}");
            }
        }
        ("map", _) => bail!("expected a map table"),
        ("meta", Literal::Table(meta)) if normalize => {
            meta.remove(&key("session_identifier"));
        }
        _ => {}
    }
    Ok(literal)
}
