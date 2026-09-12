//! Cached metadata readers, atlas lookup, localization, and ranked catalog search.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

use super::{
    AssetStore, BEEFALO_CLOTHING_PATH, BundlePool, CHINESE_S_PO_PATH, CHINESE_T_PO_PATH,
    CLOTHING_PATH, CONSTANTS_PATH, ListFilter, MISC_ITEMS_PATH, RECIPES_PATH, SCRAPBOOK_PATH,
    SKIN_PREFABS_PATH, STRINGS_POT_PATH, TUNING_PATH, cached_optional, optional, visit_entries,
};
use crate::{
    Error, Result,
    atlas::{AtlasMatch, TEXTURE_EXTENSIONS, parse_atlas_source, sprite_stem},
    io::MAX_EXTRACT_TOTAL_BYTES,
    lua_meta::{
        LoadingScreen, LootTable, Recipe, ScrapbookEntry, Skin, TechTree, merge_loot_tables,
        parse_characters, parse_loading_screens, parse_loot_tables, parse_recipes, parse_scrapbook,
        parse_skin_tables, parse_skins, parse_tech_tree,
    },
    po::PoCatalog,
};

pub(super) const MAX_ATLAS_INDEX_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CatalogKind {
    Character,
    Scrapbook,
    Skin,
    LoadingScreen,
}

impl CatalogKind {
    fn search_priority(self) -> u8 {
        match self {
            Self::Character => 0,
            Self::Scrapbook => 1,
            Self::Skin => 2,
            Self::LoadingScreen => 3,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CatalogEntry {
    pub key: String,
    pub kind: CatalogKind,
    pub category: Option<String>,
    pub subcategory: Option<String>,
    pub name_en: Option<String>,
    pub name_zh: Option<String>,
    pub portrait_path: Option<String>,
    pub icon_tex: Option<String>,
    pub loading_path: Option<String>,
    pub build: Option<String>,
    pub bank: Option<String>,
    pub anim: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssetCatalog {
    pub build_version: Option<String>,
    pub entries: Vec<CatalogEntry>,
}

impl AssetStore {
    /// Find an atlas element (e.g. `"abigail.tex"` or `"abigail"`) across all `.xml` atlases.
    pub fn find_atlas_element(&self, element_name: &str) -> Result<Option<AtlasMatch>> {
        Ok(self.atlas_match(element_name, false)?.cloned())
    }

    pub(super) fn atlas_match(&self, name: &str, inventory: bool) -> Result<Option<&AtlasMatch>> {
        let index = self
            .caches
            .atlas_index
            .get_or_try_init(|| self.index_atlases())?;
        let lower = name.to_ascii_lowercase();
        let stem = sprite_stem(&lower);
        let Some(matches) = index.get(&lower).or_else(|| index.get(stem)).or_else(|| {
            TEXTURE_EXTENSIONS
                .into_iter()
                .find_map(|ext| index.get(&format!("{stem}.{ext}")))
        }) else {
            return Ok(None);
        };
        Ok(matches.iter().min_by_key(|m| {
            let path = m.xml_path.to_ascii_lowercase();
            let rank = if path == "images/inventoryimages.xml" {
                3 // Legacy mod atlas.
            } else if path.starts_with("images/inventoryimages") {
                u8::from(!inventory)
            } else if path.starts_with("images/scrapbook_icons") {
                u8::from(inventory)
            } else {
                2
            };
            (!self.contains(&m.tex_path), rank)
        }))
    }

    pub(super) fn skin_icon<'a>(
        &'a self,
        skins: &'a BTreeMap<String, Skin>,
        skin: &'a Skin,
        preferred: &'a str,
    ) -> Result<(&'a str, Option<&'a AtlasMatch>)> {
        let granted = skin.granted_items.iter().filter_map(|key| {
            let item = skins.get(key)?;
            (item.kind == "item" && item.build == skin.build).then_some(key.as_str())
        });
        let build = (skin.build != preferred).then_some(skin.build.as_str());
        let mut missing = None;
        for name in std::iter::once(preferred).chain(build).chain(granted) {
            if let Some(hit) = self.atlas_match(name, true)? {
                if self.contains(&hit.tex_path) {
                    return Ok((name, Some(hit)));
                }
                missing.get_or_insert((name, Some(hit)));
            }
        }
        Ok(missing.unwrap_or((preferred, None)))
    }

    fn index_atlases(&self) -> Result<HashMap<String, Vec<AtlasMatch>>> {
        let filter = ListFilter {
            extension: Some("xml".into()),
            ..ListFilter::default()
        };
        let mut map = HashMap::new();
        visit_entries(
            self.matching(&filter),
            MAX_ATLAS_INDEX_BYTES,
            |xml_path, raw| {
                let Some((atlas, _)) = parse_atlas_source(&raw)? else {
                    return Ok(());
                };
                let tex_path = self.atlas_texture_path(xml_path, &atlas.texture);
                for (name, element) in atlas.sprite_names().into_iter().zip(atlas.elements) {
                    map.entry(name.to_ascii_lowercase())
                        .or_insert_with(Vec::new)
                        .push(AtlasMatch {
                            xml_path: xml_path.to_owned(),
                            tex_path: tex_path.clone(),
                            element,
                        });
                }
                Ok(())
            },
        )?;
        Ok(map)
    }

    /// Load a `.po` or `.pot` localization catalog by locale alias (`"chinese_s"`, `"zh"`, `"en"`, `"pot"`)
    /// or explicit logical path.
    pub fn read_po(&self, locale: &str) -> Result<PoCatalog> {
        self.read_po_with(&mut BundlePool::new(), locale)
    }

    fn read_po_with<'a>(&'a self, bundles: &mut BundlePool<'a>, locale: &str) -> Result<PoCatalog> {
        let candidates: Vec<String> = match locale.to_ascii_lowercase().as_str() {
            "zh" | "zh_cn" | "zh-cn" | "zh-hans" | "chinese_s" => {
                vec![CHINESE_S_PO_PATH.to_string()]
            }
            "zh_tw" | "zh-tw" | "zh-hant" | "chinese_t" => {
                vec![CHINESE_T_PO_PATH.to_string()]
            }
            "en" | "pot" | "strings" => vec![STRINGS_POT_PATH.to_string()],
            other => {
                if other.contains('/') {
                    vec![locale.to_string()]
                } else {
                    vec![
                        format!("scripts/languages/{other}.po"),
                        format!("scripts/languages/{other}.pot"),
                    ]
                }
            }
        };
        for path in &candidates {
            if self.contains(path) {
                return PoCatalog::parse(&self.read_text_with(bundles, path)?);
            }
        }
        Err(Error::not_found(format!(
            "localization catalog for locale {locale:?} (tried {candidates:?})"
        )))
    }

    pub(super) fn cached_scrapbook(&self) -> Result<Option<&BTreeMap<String, ScrapbookEntry>>> {
        cached_optional(&self.caches.scrapbook, || {
            parse_scrapbook(&self.read_text(SCRAPBOOK_PATH)?)
        })
    }

    pub(super) fn cached_characters(&self) -> Result<Option<&[String]>> {
        Ok(cached_optional(&self.caches.characters, || {
            parse_characters(&self.read_text(CONSTANTS_PATH)?)
        })?
        .map(Vec::as_slice))
    }

    fn cached_loading_screens(&self) -> Result<Option<&BTreeMap<String, LoadingScreen>>> {
        cached_optional(&self.caches.loading_screens, || {
            parse_loading_screens(&self.read_text(MISC_ITEMS_PATH)?)
        })
    }

    pub(super) fn cached_skins(&self) -> Result<Option<&BTreeMap<String, Skin>>> {
        cached_optional(&self.caches.skins, || {
            let mut bundles = BundlePool::new();
            let mut found = self.contains(SKIN_PREFABS_PATH);
            let mut skins = if found {
                parse_skins(&self.read_text_with(&mut bundles, SKIN_PREFABS_PATH)?, "")?
            } else {
                BTreeMap::new()
            };
            for path in [
                CLOTHING_PATH,
                BEEFALO_CLOTHING_PATH,
                MISC_ITEMS_PATH,
                CONSTANTS_PATH,
            ] {
                if self.contains(path) {
                    found |=
                        parse_skin_tables(&self.read_text_with(&mut bundles, path)?, &mut skins)?;
                }
            }
            found
                .then_some(skins)
                .ok_or_else(|| Error::not_found(SKIN_PREFABS_PATH))
        })
    }

    pub fn read_scrapbook(&self) -> Result<&BTreeMap<String, ScrapbookEntry>> {
        self.cached_scrapbook()?
            .ok_or_else(|| Error::not_found(SCRAPBOOK_PATH))
    }

    pub fn read_characters(&self) -> Result<&[String]> {
        self.cached_characters()?
            .ok_or_else(|| Error::not_found(CONSTANTS_PATH))
    }

    pub fn read_loading_screens(&self) -> Result<&BTreeMap<String, LoadingScreen>> {
        self.cached_loading_screens()?
            .ok_or_else(|| Error::not_found(MISC_ITEMS_PATH))
    }

    pub fn read_recipes(&self) -> Result<&BTreeMap<String, Recipe>> {
        cached_optional(&self.caches.recipes, || {
            parse_recipes(&self.read_text(RECIPES_PATH)?)
        })?
        .ok_or_else(|| Error::not_found(RECIPES_PATH))
    }

    pub fn read_tech_tree(&self) -> Result<&TechTree> {
        cached_optional(&self.caches.tech_tree, || {
            let mut bundles = BundlePool::new();
            parse_tech_tree(
                &self.read_text_with(&mut bundles, CONSTANTS_PATH)?,
                &self.read_text_with(&mut bundles, TUNING_PATH)?,
            )
        })?
        .ok_or_else(|| Error::not_found(format!("{CONSTANTS_PATH} or {TUNING_PATH}")))
    }

    pub fn read_loot_tables(&self) -> Result<&BTreeMap<String, LootTable>> {
        cached_optional(&self.caches.loot_tables, || {
            let filter = ListFilter {
                prefix: Some("scripts/prefabs/".into()),
                extension: Some("lua".into()),
                ..ListFilter::default()
            };
            let selected: Vec<_> = self.matching(&filter).collect();
            if selected.is_empty() {
                return Err(Error::not_found("scripts/prefabs/*.lua"));
            }
            let mut tables = BTreeMap::new();
            visit_entries(selected, MAX_EXTRACT_TOTAL_BYTES, |path, bytes| {
                merge_loot_tables(
                    &mut tables,
                    parse_loot_tables(path, &String::from_utf8_lossy(&bytes))?,
                );
                Ok(())
            })?;
            Ok(tables)
        })?
        .ok_or_else(|| Error::not_found("scripts/prefabs/*.lua"))
    }

    pub fn read_skins(&self) -> Result<&BTreeMap<String, Skin>> {
        self.cached_skins()?
            .ok_or_else(|| Error::not_found(SKIN_PREFABS_PATH))
    }

    /// Lazily build the catalog from the metadata available in this source.
    pub fn catalog(&self) -> Result<&AssetCatalog> {
        self.caches.catalog.get_or_try_init(|| {
            let mut bundles = BundlePool::new();
            let names = match optional(self.read_po_with(&mut bundles, "zh"))? {
                Some(names) => names,
                None => optional(self.read_po_with(&mut bundles, "pot"))?.unwrap_or_default(),
            };
            let names_for = |ctx: &str| {
                let entry = names.get(ctx);
                (
                    entry.map(|e| e.msgid.clone()),
                    entry
                        .filter(|e| !e.msgstr.is_empty())
                        .map(|e| e.msgstr.clone()),
                )
            };

            let mut entries = Vec::new();
            if let Some(characters) = self.cached_characters()? {
                for ch in characters {
                    // Prefer the concise STRINGS.NAMES.<UPPER> (e.g. "Wilson" / "威尔逊") over
                    // full titles ("Wilson P. Higgsbury"), falling back to CHARACTER_NAMES.
                    let (mut name_en, mut name_zh) =
                        names_for(&format!("STRINGS.NAMES.{}", ch.to_ascii_uppercase()));
                    if name_en.is_none() && name_zh.is_none() {
                        (name_en, name_zh) = names_for(&format!("STRINGS.CHARACTER_NAMES.{ch}"));
                    }
                    let portrait_path = [
                        format!("bigportraits/{ch}.xml"),
                        format!("bigportraits/{ch}_none.xml"),
                    ]
                    .into_iter()
                    .find(|p| self.contains(p));
                    entries.push(CatalogEntry {
                        key: ch.clone(),
                        kind: CatalogKind::Character,
                        category: Some("character".to_string()),
                        subcategory: None,
                        name_en,
                        name_zh,
                        portrait_path,
                        icon_tex: Some(format!("avatar_{ch}.tex")),
                        loading_path: None,
                        build: Some(ch.clone()),
                        bank: Some("wilson".to_string()),
                        anim: Some("idle_loop".to_string()),
                    });
                }
            }

            if let Some(scrapbook) = self.cached_scrapbook()? {
                for item in scrapbook.values() {
                    let upper = item.name.to_ascii_uppercase();
                    let (name_en, name_zh) = names_for(&format!("STRINGS.NAMES.{upper}"));
                    entries.push(CatalogEntry {
                        key: item.key.clone(),
                        kind: CatalogKind::Scrapbook,
                        category: item.kind.clone(),
                        subcategory: item.subcat.clone(),
                        name_en,
                        name_zh,
                        portrait_path: None,
                        icon_tex: item.tex.clone(),
                        loading_path: None,
                        build: item.build.clone(),
                        bank: item.bank.clone(),
                        anim: item.anim.clone(),
                    });
                }
            }

            if let Some(skins) = self.cached_skins()? {
                for skin in skins.values() {
                    let (name_en, name_zh) =
                        names_for(&format!("STRINGS.SKIN_NAMES.{}", skin.name_key()));
                    entries.push(CatalogEntry {
                        key: skin.key.clone(),
                        kind: CatalogKind::Skin,
                        category: Some(skin.kind.clone()),
                        subcategory: skin.base_prefab.clone(),
                        name_en,
                        name_zh,
                        portrait_path: skin.portrait_path.clone(),
                        icon_tex: skin.icon_name().map(|name| format!("{name}.tex")),
                        loading_path: None,
                        build: Some(skin.build.clone()),
                        bank: None,
                        anim: None,
                    });
                }
            }

            if let Some(screens) = self.cached_loading_screens()? {
                for screen in screens.values() {
                    let (name_en, name_zh) =
                        names_for(&format!("STRINGS.SKIN_NAMES.{}", screen.key));
                    entries.push(CatalogEntry {
                        key: screen.key.clone(),
                        kind: CatalogKind::LoadingScreen,
                        category: Some("loading".to_string()),
                        subcategory: screen.rarity.clone(),
                        name_en,
                        name_zh,
                        portrait_path: None,
                        icon_tex: None,
                        loading_path: Some(screen.atlas_path.clone()),
                        build: None,
                        bank: None,
                        anim: None,
                    });
                }
            }

            Ok(AssetCatalog {
                build_version: self.build_version.clone(),
                entries,
            })
        })
    }

    /// Ranked search across catalog keys, English names, and Chinese names.
    pub fn search(
        &self,
        query: &str,
        kind: Option<CatalogKind>,
        limit: usize,
    ) -> Result<Vec<CatalogEntry>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let catalog = self.catalog()?;
        let q = query.trim().to_lowercase();
        let mut scored: Vec<(u8, &CatalogEntry)> = Vec::new();
        for entry in &catalog.entries {
            if let Some(k) = kind
                && entry.kind != k
            {
                continue;
            }
            if q.is_empty() {
                scored.push((0, entry));
                continue;
            }
            let names = [
                entry.key.to_lowercase(),
                entry.name_en.as_deref().unwrap_or_default().to_lowercase(),
                entry.name_zh.as_deref().unwrap_or_default().to_lowercase(),
            ];
            let rank = if names[0] == q {
                0
            } else if names.contains(&q) {
                1
            } else if names.iter().any(|name| name.starts_with(&q)) {
                2
            } else if names.iter().any(|name| name.contains(&q)) {
                3
            } else {
                continue;
            };
            scored.push((rank, entry));
        }
        scored.sort_by_key(|(rank, e)| (*rank, e.kind.search_priority(), &e.key));
        let mut hits = Vec::with_capacity(limit.min(scored.len()));
        for (_, entry) in scored.into_iter().take(limit) {
            let mut hit = entry.clone();
            // Keep the metadata catalog independent of image files.
            if entry.kind == CatalogKind::Skin
                && let Some(icon) = &mut hit.icon_tex
            {
                let skins = self.read_skins()?;
                let skin = &skins[&entry.key];
                let preferred = sprite_stem(icon);
                if skin.build != preferred || !skin.granted_items.is_empty() {
                    let (name, _) = self.skin_icon(skins, skin, preferred)?;
                    *icon = format!("{name}.tex");
                }
            }
            hits.push(hit);
        }
        Ok(hits)
    }
}
