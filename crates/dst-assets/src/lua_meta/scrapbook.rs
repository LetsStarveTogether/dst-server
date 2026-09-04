//! Parsers for `scrapbookdata.lua`, `misc_items.lua`, and `DST_CHARACTERLIST`.

use std::collections::BTreeMap;

use full_moon::{
    ast::{Field, LastStmt, TableConstructor, Var},
    tokenizer::Symbol,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::{Expr, assigned, decode_string, identifier, number, parse, table};
use crate::{Error, Result, anim::SymbolOverride};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScrapbookEntry {
    pub key: String,
    pub name: String,
    pub prefab: String,
    pub tex: Option<String>,
    pub kind: Option<String>,
    pub subcat: Option<String>,
    pub build: Option<String>,
    pub bank: Option<String>,
    pub anim: Option<String>,
    pub facing: Option<u32>,
    pub scale: Option<f32>,
    pub override_builds: Vec<String>,
    pub hide_layers: Vec<String>,
    pub hide_symbols: Vec<String>,
    pub symbol_overrides: Vec<SymbolOverride>,
    pub mult_colour: Option<[f32; 4]>,
    pub symbol_colours: Vec<(String, [f32; 4])>,
    pub deps: Vec<String>,
    pub raw: BTreeMap<String, Value>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadingScreen {
    pub key: String,
    pub skin_tags: Vec<String>,
    pub rarity: Option<String>,
    pub release_group: Option<i64>,
    pub atlas_path: String,
    pub tex_path: String,
}

fn literal(expr: &Expr) -> Result<Value> {
    match expr {
        Expr::String(token) => decode_string(token).map(Value::String),
        Expr::Symbol(token) if token.is_symbol(Symbol::True) => Ok(Value::Bool(true)),
        Expr::Symbol(token) if token.is_symbol(Symbol::False) => Ok(Value::Bool(false)),
        Expr::Symbol(token) if token.is_symbol(Symbol::Nil) => Ok(Value::Null),
        Expr::Var(Var::Name(name)) => Ok(Value::String(identifier(name).to_owned())),
        Expr::TableConstructor(table) => table_value(table),
        _ => number(expr)
            .map(Value::Number)
            .ok_or_else(|| Error::invalid_format("expected a Lua data literal")),
    }
}

fn table_value(table: &TableConstructor) -> Result<Value> {
    let mut list = Vec::new();
    let mut object = Map::new();
    for field in table.fields() {
        match field {
            Field::NoKey(value) => list.push(literal(value)?),
            Field::NameKey { key, value, .. } => {
                object.insert(identifier(key).to_owned(), literal(value)?);
            }
            Field::ExpressionKey { key, value, .. } => {
                let key = match literal(key)? {
                    Value::String(key) => key,
                    other => other.to_string(),
                };
                object.insert(key, literal(value)?);
            }
            _ => return Err(Error::invalid_format("invalid Lua table field")),
        }
    }
    if object.is_empty() {
        return Ok(Value::Array(list));
    }
    for (index, value) in list.into_iter().enumerate() {
        object.insert((index + 1).to_string(), value);
    }
    Ok(Value::Object(object))
}

fn keyed(table: &TableConstructor) -> Result<Map<String, Value>> {
    match table_value(table)? {
        Value::Object(map) => Ok(map),
        Value::Array(items) if items.is_empty() => Ok(Map::new()),
        _ => Err(Error::invalid_format("expected a keyed Lua table")),
    }
}

fn assigned_table<'a>(ast: &'a full_moon::ast::Ast, name: &str) -> Result<&'a TableConstructor> {
    assigned(ast.nodes(), name).ok_or_else(|| Error::not_found(format!("Lua table {name}")))
}

/// Parse `scripts/screens/redux/scrapbookdata.lua` (`return { ... }`).
pub fn parse_scrapbook(source: &str) -> Result<BTreeMap<String, ScrapbookEntry>> {
    let ast = parse(source)?;
    let Some(LastStmt::Return(ret)) = ast.nodes().last_stmt() else {
        return Err(Error::invalid_format("expected a scrapbook return table"));
    };
    let root = ret
        .returns()
        .iter()
        .next()
        .and_then(table)
        .ok_or_else(|| Error::invalid_format("scrapbookdata.lua did not return a table"))?;
    let map = keyed(root)?;
    let mut out = BTreeMap::new();
    for (key, value) in map {
        let Value::Object(fields) = value else {
            continue;
        };
        let name = get_str(&fields, "name").unwrap_or_else(|| key.clone());
        let prefab = get_str(&fields, "prefab").unwrap_or_else(|| key.clone());
        let mut mult_colour = fields.get("multcolour").and_then(parse_rgba_list);
        if let Some(alpha) = fields.get("alpha").and_then(as_f32_lossy) {
            let mut rgba = mult_colour.unwrap_or([1.0, 1.0, 1.0, 1.0]);
            rgba[3] *= alpha;
            mult_colour = Some(rgba);
        }
        let entry = ScrapbookEntry {
            key: key.clone(),
            name,
            prefab,
            tex: get_str(&fields, "tex"),
            kind: get_str(&fields, "type"),
            subcat: get_str(&fields, "subcat"),
            build: get_str(&fields, "build"),
            bank: get_str(&fields, "bank"),
            anim: get_str(&fields, "anim"),
            facing: fields
                .get("facing")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok()),
            scale: fields.get("scale").and_then(as_f32_lossy),
            override_builds: parse_str_or_list(fields.get("overridebuild")),
            hide_layers: parse_str_or_list(fields.get("hide")),
            hide_symbols: parse_str_or_list(fields.get("hidesymbol")),
            symbol_overrides: parse_symbol_overrides(fields.get("overridesymbol")),
            mult_colour,
            symbol_colours: parse_symbol_colours(fields.get("symbolcolours")),
            deps: parse_str_or_list(fields.get("deps")),
            raw: fields.into_iter().collect(),
        };
        out.insert(key, entry);
    }
    Ok(out)
}

/// Parse loading screens (`type == "loading"`) from `scripts/misc_items.lua` (`MISC_ITEMS = { ... }`).
pub fn parse_loading_screens(source: &str) -> Result<BTreeMap<String, LoadingScreen>> {
    let map = keyed(assigned_table(&parse(source)?, "MISC_ITEMS")?)?;
    let mut out = BTreeMap::new();
    for (key, value) in map {
        let Value::Object(fields) = value else {
            continue;
        };
        if get_str(&fields, "type").as_deref() != Some("loading") {
            continue;
        }
        // DST `skinsutils.lua` formats `LOADER_ATLAS_FMT = "images/bg_loading_%s.%s"`
        // (`skin_assets.lua`: `images/bg_loading_loading_<name>.{xml,tex}`).
        let atlas_path = format!("images/bg_loading_{key}.xml");
        let tex_path = format!("images/bg_loading_{key}.tex");
        out.insert(
            key.clone(),
            LoadingScreen {
                key,
                skin_tags: parse_str_or_list(fields.get("skin_tags")),
                rarity: get_str(&fields, "rarity"),
                release_group: fields.get("release_group").and_then(Value::as_i64),
                atlas_path,
                tex_path,
            },
        );
    }
    Ok(out)
}

/// Parse `DST_CHARACTERLIST = { ... }` from `scripts/constants.lua`.
pub fn parse_characters(source: &str) -> Result<Vec<String>> {
    let table = table_value(assigned_table(&parse(source)?, "DST_CHARACTERLIST")?)?;
    let list = parse_str_or_list(Some(&table));
    if list.is_empty() {
        return Err(Error::invalid_format(
            "DST_CHARACTERLIST table was empty or invalid",
        ));
    }
    Ok(list)
}

fn get_str(map: &Map<String, Value>, key: &str) -> Option<String> {
    map.get(key).and_then(Value::as_str).map(ToOwned::to_owned)
}

fn as_f32_lossy(val: &Value) -> Option<f32> {
    let parsed = match val {
        Value::Number(n) => n.as_f64().map(|v| v as f32)?,
        Value::String(s) => s.trim().parse::<f32>().ok()?,
        _ => return None,
    };
    parsed.is_finite().then_some(parsed)
}

fn parse_str_or_list(val: Option<&Value>) -> Vec<String> {
    match val {
        Some(Value::String(s)) => vec![s.clone()],
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(Value::as_str)
            .map(ToOwned::to_owned)
            .collect(),
        _ => Vec::new(),
    }
}

fn parse_one_override(arr: &[Value]) -> Option<SymbolOverride> {
    if arr.len() < 3 {
        return None;
    }
    Some(SymbolOverride {
        target_symbol: arr[0].as_str()?.to_owned(),
        source_build: arr[1].as_str()?.to_owned(),
        source_symbol: arr[2].as_str()?.to_owned(),
        alpha: arr.get(3).and_then(as_f32_lossy),
    })
}

fn parse_symbol_overrides(val: Option<&Value>) -> Vec<SymbolOverride> {
    let Some(Value::Array(items)) = val else {
        return Vec::new();
    };
    if items.first().is_some_and(Value::is_string) {
        return parse_one_override(items).into_iter().collect();
    }
    items
        .iter()
        .filter_map(|item| item.as_array().and_then(|arr| parse_one_override(arr)))
        .collect()
}

fn parse_rgba_list(val: &Value) -> Option<[f32; 4]> {
    let arr = val.as_array()?;
    if arr.len() < 3 {
        return None;
    }
    Some([
        as_f32_lossy(&arr[0])?,
        as_f32_lossy(&arr[1])?,
        as_f32_lossy(&arr[2])?,
        arr.get(3).and_then(as_f32_lossy).unwrap_or(1.0),
    ])
}

fn parse_symbol_colours(val: Option<&Value>) -> Vec<(String, [f32; 4])> {
    let Some(Value::Array(items)) = val else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in items {
        let Some(arr) = item.as_array() else {
            continue;
        };
        if arr.len() >= 4
            && let (Some(sym), Some(r), Some(g), Some(b)) = (
                arr[0].as_str(),
                as_f32_lossy(&arr[1]),
                as_f32_lossy(&arr[2]),
                as_f32_lossy(&arr[3]),
            )
        {
            let a = arr.get(4).and_then(as_f32_lossy).unwrap_or(1.0);
            out.push((sym.to_owned(), [r, g, b, a]));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_polymorphic_scrapbook_alpha_empty_and_utf8_escapes() {
        assert!(parse_scrapbook("\u{feff}return {}").unwrap().is_empty());
        assert!(parse_loading_screens("MISC_ITEMS = {}").unwrap().is_empty());

        let src = r#"
        -- comment with UTF-8 escape test
        return {
            abigail = {name="abigail\中", tex="abigail.tex", type="creature", prefab="abigail", alpha=0.4},
            daywalker2 = {name="daywalker2", tex="daywalker2.tex", type="giant", prefab="daywalker2", overridebuild="daywalker_phase3", hide={"follow_eye"}, hidesymbol={"ww_armlower_red"}, build="daywalker_build", bank="daywalker", anim="scrapbook", overridesymbol={{"a","b","c"}, {"d","e","f", 0.5}}, multcolour={"0","0","0"}, symbolcolours={{"glow","1","1","1","0.375"}}},
            asparagussoup = {name="asparagussoup", tex="asparagussoup.tex", type="food", prefab="asparagussoup", build="cook_pot_food", bank="cook_pot_food", anim="idle", overridesymbol={"swap_food", "cook_pot_food", "asparagussoup"}},
        }
        "#;
        let map = parse_scrapbook(src).unwrap();
        assert_eq!(map.len(), 3);
        assert_eq!(map["abigail"].name, "abigail中");
        assert_eq!(map["abigail"].mult_colour, Some([1.0, 1.0, 1.0, 0.4]));
        assert_eq!(map["daywalker2"].override_builds, vec!["daywalker_phase3"]);
        assert_eq!(map["daywalker2"].symbol_overrides.len(), 2);
        assert_eq!(map["daywalker2"].symbol_overrides[1].alpha, Some(0.5));
        assert_eq!(map["daywalker2"].mult_colour, Some([0.0, 0.0, 0.0, 1.0]));
        assert_eq!(map["daywalker2"].symbol_colours[0].1[3], 0.375);
        assert_eq!(map["asparagussoup"].symbol_overrides.len(), 1);
    }

    #[test]
    fn parses_escaped_names_with_utf8_and_decimal_escapes() {
        let list = parse_characters(r#"DST_CHARACTERLIST = { "a\\b\"\'\中\065", "\228\184\173" }"#)
            .unwrap();
        assert_eq!(list, ["a\\b\"'中A", "中"]);
        assert!(parse_characters(r#"DST_CHARACTERLIST = { "\256" }"#).is_err());
    }

    #[test]
    fn parses_characters_and_loading_screens_ignoring_comments() {
        let constants = r#"
            -- DST_CHARACTERLIST = { "fake" }
            local s = "DST_CHARACTERLIST = { 'fake2' }"
            foo.DST_CHARACTERLIST = { "fake3" }
            local function decoy() local DST_CHARACTERLIST = { "fake4" } end
            DST_CHARACTERLIST = { "wilson", "wendy", "wonkey", --hidden
            }
        "#;
        assert_eq!(
            parse_characters(constants).unwrap(),
            vec!["wilson", "wendy", "wonkey"]
        );

        let misc = r#"
            --[[ MISC_ITEMS = { loading_bad = { type = "loading" } } ]]
            MISC_ITEMS = {
                emoji_abigail = { type = "emoji", skin_tags = { "EMOJI", }, },
                loading_catcoon = { type = "loading", skin_tags = { "LOADING", }, rarity = "Classy", release_group = 42, },
            }
        "#;
        let loading = parse_loading_screens(misc).unwrap();
        assert_eq!(loading.len(), 1);
        assert_eq!(
            loading["loading_catcoon"].atlas_path,
            "images/bg_loading_loading_catcoon.xml"
        );
    }

    #[test]
    #[ignore = "requires a local dst-scripts checkout"]
    fn parses_real_dst_scripts_metadata() {
        let root =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../dst-scripts/scripts");
        let scrapbook = parse_scrapbook(
            &std::fs::read_to_string(root.join("screens/redux/scrapbookdata.lua")).unwrap(),
        )
        .unwrap();
        assert!(scrapbook.len() >= 1900, "got {} entries", scrapbook.len());
        assert_eq!(
            scrapbook["abigail"].build.as_deref(),
            Some("ghost_abigail_build")
        );
        assert_eq!(
            scrapbook["daywalker2"].override_builds,
            vec!["daywalker_phase3"]
        );

        let chars = parse_characters(&std::fs::read_to_string(root.join("constants.lua")).unwrap())
            .unwrap();
        assert!(chars.len() >= 19);
        assert!(chars.contains(&"wendy".to_string()));
        assert!(chars.contains(&"wonkey".to_string()));

        let loading =
            parse_loading_screens(&std::fs::read_to_string(root.join("misc_items.lua")).unwrap())
                .unwrap();
        assert!(loading.len() >= 50, "got {} loading screens", loading.len());
    }
}
