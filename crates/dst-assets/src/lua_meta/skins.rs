//! Static parser for DST prefab skins, clothing, and beards.

use std::collections::{BTreeMap, HashMap};

use full_moon::ast::TableConstructor;
use serde::{Deserialize, Serialize};

use super::{
    Expr, bindings, count, field, fields, is_true, items, parse, string, table, table_fields,
    visit_calls,
};
use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skin {
    pub key: String,
    pub kind: String,
    pub base_prefab: Option<String>,
    pub rarity: Option<String>,
    pub rarity_modifier: Option<String>,
    pub release_group: Option<u32>,
    pub skin_tags: Vec<String>,
    pub build: String,
    pub states: BTreeMap<String, String>,
    pub portrait_path: Option<String>,
    pub symbol_overrides: Vec<String>,
    pub is_default: bool,
    pub linked_beard: Option<String>,
    #[serde(skip)]
    inventory_icon: Option<String>,
    #[serde(skip)]
    pub(crate) granted_items: Vec<String>,
    #[serde(skip)]
    pub(crate) symbol_hides: Vec<String>,
    #[serde(skip)]
    pub(crate) default_symbol_overrides: BTreeMap<String, String>,
}

impl Skin {
    pub(crate) fn name_key(&self) -> &str {
        self.key.strip_suffix("_builder").unwrap_or(&self.key)
    }

    pub(crate) fn icon_name(&self) -> Option<&str> {
        (self.kind == "item").then(|| {
            self.inventory_icon
                .as_deref()
                .unwrap_or_else(|| self.name_key())
        })
    }
}

// Match the corresponding inventory form once per item, by prefab, build and edition.
fn link_inventory_forms(skins: &mut BTreeMap<String, Skin>) {
    let mut forms = HashMap::new();
    for skin in skins.values().filter(|s| s.kind == "item") {
        let Some(base) = skin.base_prefab.as_deref() else {
            continue;
        };
        if let Some(base) = base
            .strip_suffix("_item")
            .or_else(|| base.strip_suffix("_kit"))
        {
            forms
                .entry((base, &skin.build, &skin.rarity))
                .or_insert(&skin.key);
        }
    }
    let links: Vec<_> = skins
        .values()
        .filter(|s| s.kind == "item")
        .filter_map(|skin| {
            let base = skin.base_prefab.as_deref()?;
            let &key = forms.get(&(base, &skin.build, &skin.rarity))?;
            Some((skin.key.clone(), key.clone()))
        })
        .collect();
    for (key, icon) in links {
        skins.get_mut(&key).unwrap().inventory_icon = Some(icon);
    }
}

fn skin(key: String, data: &TableConstructor) -> Result<Skin> {
    let fields_by_name: BTreeMap<_, _> = fields(data).collect();
    let get = |name| fields_by_name.get(name).copied();
    let value = |name| get(name).and_then(string);
    let list = |name| {
        get(name)
            .and_then(table)
            .into_iter()
            .flat_map(items)
            .filter_map(string)
            .collect()
    };
    let states: BTreeMap<_, _> = table_fields(get("skins"))
        .filter_map(|(name, v)| Some((name.to_owned(), string(v)?)))
        .collect();
    let build = states
        .get("normal_skin")
        .cloned()
        .or_else(|| value("build_name_override"))
        .unwrap_or_else(|| key.clone());
    let kind = value("type")
        .ok_or_else(|| Error::invalid_format(format!("missing skin type for {key}")))?;
    // GetPortraitNameForItem keeps the default skin's own oval portrait.
    let portrait_path = get("bigportrait_anim")
        .and_then(table)
        .and_then(|data| field(data, "build"))
        .and_then(string)
        .or_else(|| {
            let shared = value("share_bigportrait_name");
            let name = if key.ends_with("_none") {
                &key
            } else {
                shared.as_ref().unwrap_or(&build)
            };
            (kind == "base" && !get("is_npc_base").is_some_and(is_true))
                .then(|| format!("bigportraits/{name}.xml"))
        });
    let default_symbol_overrides = table_fields(
        get("symbol_overrides_by_character")
            .and_then(table)
            .and_then(|t| field(t, "default")),
    )
    .filter_map(|(target, source)| Some((target.to_owned(), string(source)?)))
    .collect();
    Ok(Skin {
        kind,
        base_prefab: value("base_prefab"),
        rarity: value("rarity"),
        rarity_modifier: value("rarity_modifier"),
        release_group: get("release_group").and_then(count),
        skin_tags: list("skin_tags"),
        build,
        states,
        portrait_path,
        symbol_overrides: list("symbol_overrides"),
        is_default: get("is_default").is_some_and(is_true),
        linked_beard: value("linked_beard"),
        inventory_icon: None,
        granted_items: list("granted_items"),
        symbol_hides: list("symbol_hides"),
        default_symbol_overrides,
        key,
    })
}

pub(crate) fn parse_skin_tables(source: &str, skins: &mut BTreeMap<String, Skin>) -> Result<bool> {
    let ast = parse(source)?;
    let mut found = false;
    for (path, value) in bindings(ast.nodes()) {
        let mut parts = path.split('.');
        let Some(group @ ("CLOTHING" | "BEEFALO_CLOTHING" | "MISC_ITEMS")) = parts.next() else {
            continue;
        };
        let Some(data) = table(value) else { continue };
        let misc = group == "MISC_ITEMS";
        found |= !misc;
        let mut add = |key: &str, expr: &Expr| -> Result<()> {
            let entry = table(expr);
            if misc {
                let kind = entry.and_then(|t| field(t, "type")).and_then(string);
                if kind.as_deref() != Some("beard") {
                    return Ok(());
                }
            }
            let entry =
                entry.ok_or_else(|| Error::invalid_format(format!("invalid skin {key}")))?;
            skins.insert(key.to_owned(), skin(key.to_owned(), entry)?);
            found = true;
            Ok(())
        };
        // constants.lua assigns the default appearance to each slot individually.
        if let Some(key) = parts.next() {
            add(key, value)?;
        } else {
            fields(data).try_for_each(|(key, expr)| add(key, expr))?;
        }
    }
    Ok(found)
}

/// Parse generated prefab skins and clothing or beard declarations. Either input may be empty.
pub fn parse_skins(prefabs: &str, clothing: &str) -> Result<BTreeMap<String, Skin>> {
    let mut skins = BTreeMap::new();
    visit_calls(&parse(prefabs)?, |name, args| {
        if name == "CreatePrefabSkin" {
            let mut args = args.iter();
            if let Some(key) = args.next().and_then(string)
                && let Some(data) = args.next().and_then(table)
            {
                skins.insert(key.clone(), skin(key, data)?);
            }
        }
        Ok(())
    })?;
    if !clothing.is_empty() && !parse_skin_tables(clothing, &mut skins)? {
        return Err(Error::not_found("Lua clothing or beard table"));
    }
    link_inventory_forms(&mut skins);
    Ok(skins)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn includes_default_slots_and_linked_beards_but_not_other_misc_items() {
        let skins = parse_skins(
            r#"CreatePrefabSkin("wilson_ice", {type="base", linked_beard="wilson_beard_ice"})"#,
            r#"
                MISC_ITEMS = { wilson_beard_ice = {type="beard"}, smile = {type="emoji"} }
                CLOTHING.body_default1 = {type="body", is_default=true}
            "#,
        )
        .unwrap();
        let beard = skins["wilson_ice"].linked_beard.as_ref().unwrap();
        assert_eq!(skins[beard].kind, "beard");
        assert!(skins["body_default1"].is_default);
        assert!(!skins.contains_key("smile"));
    }

    #[test]
    fn parses_beefalo_clothing_and_preserves_non_inventory_granted_items() {
        let prefabs = r#"
            CreatePrefabSkin("winona_catapult_fancy", {
                base_prefab = "winona_catapult",
                type = "item",
                rarity = "Elegant",
                skin_tags = { "WINONA_CATAPULT" },
                granted_items = { "winona_catapult_item_fancy" },
            })
            CreatePrefabSkin("winona_catapult_item_fancy", {
                base_prefab = "winona_catapult_item",
                type = "item",
                rarity = "Elegant",
                build_name_override = "winona_catapult_fancy",
                skin_tags = { "WINONA_CATAPULT" },
            })
            CreatePrefabSkin("spear_rose", {
                base_prefab = "spear",
                type = "item",
                rarity = "Elegant",
                granted_items = { "firestaff_rose" },
            })
            CreatePrefabSkin("firestaff_rose", {
                base_prefab = "firestaff",
                type = "item",
                rarity = "Elegant",
            })
        "#;
        let beefalo = r#"
            BEEFALO_CLOTHING = {
                beefalo_body_beast = { type = "beef_body", rarity = "Complimentary" }
            }
        "#;
        let skins = parse_skins(prefabs, beefalo).unwrap();
        assert_eq!(skins["beefalo_body_beast"].kind, "beef_body");
        assert_eq!(
            skins["winona_catapult_fancy"].icon_name(),
            Some("winona_catapult_item_fancy")
        );
        assert_eq!(skins["spear_rose"].icon_name(), Some("spear_rose"));

        let clothing = parse_skins(
            "",
            r#"CLOTHING = {
                body_coat = {
                    type = "body",
                    symbol_hides = { "arm_upper_skin" },
                    symbol_overrides_by_character = {
                        default = { torso = "torso_wilson", leg = "leg_wilson" },
                        walter = { torso = "torso_walter" },
                    },
                }
            }"#,
        )
        .unwrap();
        assert_eq!(clothing["body_coat"].symbol_hides, vec!["arm_upper_skin"]);
        assert_eq!(
            clothing["body_coat"].default_symbol_overrides["torso"],
            "torso_wilson"
        );
    }
}
