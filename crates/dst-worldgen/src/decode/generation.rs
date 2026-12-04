//! Compare original generation records, retaining typed Lua keys and file-local references.
use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;

use super::{Sections, WorldValue as Literal, lua, sections};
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
/// All other fields, including prefab order, IDs and references, participate in equality.
pub fn compare_generated(left: &[u8], right: &[u8]) -> Result<GenerationDifference> {
    let (a, left_session) = generation_sections(left).context("left generated world")?;
    let (b, right_session) = generation_sections(right).context("right generated world")?;
    let normalize = match (left_session, right_session) {
        (Some(a), Some(b)) if a != b => {
            lua::unique_string_containing(left, &a)? && lua::unique_string_containing(right, &b)?
        }
        _ => false,
    };
    let mut changes = differences(&a.groups, &b.groups, |name, raw| {
        world_record(name, raw, normalize)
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
            |_, raw| Literal::read(raw),
        )?,
    })
}

fn generation_sections(bytes: &[u8]) -> Result<(Sections<'_>, Option<Cow<'_, str>>)> {
    let sections = sections(bytes, None)?;
    ensure!(sections.groups.contains_key("map"), "world is missing map");
    let mut session = None;
    if let Some(meta) = sections.groups.get("meta") {
        lua::named(meta, |name, raw| {
            if name == "session_identifier" {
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
    read: impl for<'a> Fn(&str, &'a [u8]) -> Result<Literal<'a>>,
) -> Result<Vec<String>> {
    let mut changes = Vec::new();
    for name in left.keys().chain(right.keys()).collect::<BTreeSet<_>>() {
        let parse = |raw| read(name, raw);
        let a = left
            .get(name)
            .copied()
            .map(parse)
            .transpose()
            .with_context(|| format!("left {name} record"))?;
        let b = right
            .get(name)
            .copied()
            .map(parse)
            .transpose()
            .with_context(|| format!("right {name} record"))?;
        if a != b {
            changes.push(name.clone());
        }
    }
    Ok(changes)
}

fn key(name: &'static str) -> Key<'static> {
    Key::Name(Cow::Borrowed(name))
}

fn world_record<'a>(name: &str, raw: &'a [u8], normalize: bool) -> Result<Literal<'a>> {
    let mut literal = Literal::read(raw)?;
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
