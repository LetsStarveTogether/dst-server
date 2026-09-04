//! Static `Recipe` / `Recipe2` and `TECH` / `PROTOTYPER_TREES` parsers.

use std::collections::BTreeMap;

use full_moon::{
    ast::{
        BinOp, Block, Call, FunctionArgs, Index, NumericFor, Prefix, Stmt, Suffix,
        TableConstructor, Var, punctuated::Punctuated,
    },
    tokenizer::Symbol,
};
use serde::{Deserialize, Serialize};

use super::{
    Expr, assigned, bindings, count, direct_call, field, fields, identifier, is_true, items, parse,
    string, table, table_fields, text, visit_calls,
};
use crate::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum IngredientAmount {
    Count(u32),
    Expression(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ingredient {
    pub item: String,
    pub amount: IngredientAmount,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Recipe {
    pub key: String,
    pub product: String,
    pub num_to_give: u32,
    pub variable_yield: bool,
    pub ingredients: Vec<Ingredient>,
    pub tech: String,
    pub builder_tag: Option<String>,
    pub builder_skill: Option<String>,
    pub no_builder_tag: Option<String>,
    pub no_builder_skill: Option<String>,
    pub station_tag: Option<String>,
    /// The station handles production and may override the declared product and yield.
    pub manufactured: bool,
    pub no_unlock: bool,
    pub unlocks_from_skin: bool,
}

fn indexed(expr: &Expr) -> Option<(&str, &Index)> {
    let Expr::Var(Var::Expression(var)) = expr else {
        return None;
    };
    let mut suffixes = var.suffixes();
    let (Prefix::Name(base), Some(Suffix::Index(index)), None) =
        (var.prefix(), suffixes.next(), suffixes.next())
    else {
        return None;
    };
    Some((identifier(base), index))
}

fn member(expr: &Expr) -> Option<(&str, &str)> {
    let (base, Index::Dot { name, .. }) = indexed(expr)? else {
        return None;
    };
    Some((base, identifier(name)))
}

fn ingredient(expr: &Expr) -> Option<Ingredient> {
    let Expr::FunctionCall(call) = expr else {
        return None;
    };
    let ("Ingredient", args) = direct_call(call)? else {
        return None;
    };
    let mut args = args.iter();
    let item = args.next()?;
    let item = match member(item) {
        Some(("CHARACTER_INGREDIENT" | "TECH_INGREDIENT", _)) => text(item),
        _ => string(item)?,
    };
    let amount = args.next()?;
    Some(Ingredient {
        item,
        amount: count(amount)
            .map(IngredientAmount::Count)
            .unwrap_or_else(|| IngredientAmount::Expression(text(amount))),
    })
}

fn recipe(key: String, args: &Punctuated<Expr>) -> Option<Recipe> {
    let mut args = args.iter().skip(1);
    let ingredients = items(table(args.next()?)?)
        .map(ingredient)
        .collect::<Option<Vec<_>>>()?;
    let third = args.next()?;
    let (tech, options) = if let Some(("TECH", tech)) = member(third) {
        let options = table_fields(args.next()).collect::<BTreeMap<_, _>>();
        (tech, options)
    } else {
        // A nil tab makes an old-style Recipe deconstruction-only (recipe.lua).
        if matches!(third, Expr::Symbol(token) if token.is_symbol(Symbol::Nil)) {
            return None;
        }
        let ("TECH", tech) = member(args.next()?)? else {
            return None;
        };
        let rest: Vec<_> = args.collect();
        let mut options = BTreeMap::new();
        for (i, field) in [
            (2, "nounlock"),
            (3, "numtogive"),
            (4, "builder_tag"),
            (8, "product"),
        ] {
            if let Some(&value) = rest.get(i) {
                options.insert(field, value);
            }
        }
        (tech, options)
    };
    let value = |name| options.get(name).copied().and_then(string);
    let enabled = |name| options.get(name).copied().is_some_and(is_true);
    let unlocks_from_skin = enabled("unlocks_from_skin");
    Some(Recipe {
        product: value("product").unwrap_or_else(|| key.clone()),
        num_to_give: options
            .get("numtogive")
            .copied()
            .and_then(count)
            .unwrap_or(1),
        variable_yield: options.contains_key("override_numtogive_fn"),
        ingredients,
        tech: tech.to_owned(),
        builder_tag: value("builder_tag"),
        builder_skill: value("builder_skill"),
        no_builder_tag: value("no_builder_tag"),
        no_builder_skill: value("no_builder_skill"),
        station_tag: value("station_tag"),
        manufactured: enabled("manufactured"),
        no_unlock: unlocks_from_skin || enabled("nounlock"),
        unlocks_from_skin,
        key,
    })
}

// Pearl's tea shop declares one recipe per level, using a local cost = costs[i].
fn level_recipes(block: &Block, levels: &NumericFor, recipes: &mut BTreeMap<String, Recipe>) {
    if count(levels.start()) != Some(1) || levels.step().is_some() {
        return;
    }
    let constants: BTreeMap<_, _> = bindings(block).collect();
    let Some(n) = count(levels.end()).or_else(|| count(constants.get(&text(levels.end()))?)) else {
        return;
    };
    let index = identifier(levels.index_variable());
    let costs: BTreeMap<_, _> = bindings(levels.block())
        .filter_map(|(name, expr)| {
            let (array, Index::Brackets { expression, .. }) = indexed(expr)? else {
                return None;
            };
            if text(expression.as_ref()) != index {
                return None;
            }
            let data = table(constants.get(array)?)?;
            let values = items(data).map(count).collect::<Option<Vec<_>>>()?;
            (values.len() == n as usize).then_some((name, values))
        })
        .collect();
    // Only expand levels backed by an actual array in the script.
    if costs.is_empty() {
        return;
    }
    for stmt in levels.block().stmts() {
        if let Stmt::FunctionCall(call) = stmt
            && let Some(("Recipe2", args)) = direct_call(call)
            && let Some(Expr::BinaryOperator {
                lhs,
                binop: BinOp::TwoDots(_),
                rhs,
            }) = args.iter().next()
            && text(rhs.as_ref()) == index
            && let Some(prefix) = string(lhs)
        {
            for i in 0..n as usize {
                let Some(mut recipe) = recipe(format!("{prefix}{}", i + 1), args) else {
                    continue;
                };
                for ingredient in &mut recipe.ingredients {
                    if let IngredientAmount::Expression(name) = &ingredient.amount
                        && let Some(values) = costs.get(name)
                    {
                        ingredient.amount = IngredientAmount::Count(values[i]);
                    }
                }
                recipes.insert(recipe.key.clone(), recipe);
            }
        }
    }
}

/// Read Recipe and Recipe2 declarations. Keep symbolic costs such as TUNING.* intact.
pub fn parse_recipes(source: &str) -> Result<BTreeMap<String, Recipe>> {
    let ast = parse(source)?;
    let mut recipes = BTreeMap::new();
    visit_calls(&ast, |name, args| {
        if matches!(name, "Recipe" | "Recipe2")
            && let Some(key) = args.iter().next().and_then(string)
            && let Some(recipe) = recipe(key, args)
        {
            recipes.insert(recipe.key.clone(), recipe);
        }
        Ok(())
    })?;
    for stmt in ast.nodes().stmts() {
        if let Stmt::NumericFor(levels) = stmt {
            level_recipes(ast.nodes(), levels, &mut recipes);
        }
    }
    Ok(recipes)
}

type TechLevels = BTreeMap<String, BTreeMap<String, u32>>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TechTree {
    pub requirements: TechLevels,
    pub stations: TechLevels,
}

impl TechTree {
    /// Stations satisfying the numeric levels alone. Free recipes need no station.
    pub fn stations_for(&self, tech: &str) -> Result<Vec<&str>> {
        let required = self
            .requirements
            .get(tech)
            .or_else(|| self.requirements.get(&tech.trim().to_ascii_uppercase()))
            .ok_or_else(|| Error::not_found(format!("tech {tech}")))?;
        Ok(self
            .stations
            .iter()
            .filter(|(_, levels)| {
                !required.is_empty()
                    && required
                        .iter()
                        .all(|(name, min)| levels.get(name).unwrap_or(&0) >= min)
            })
            .map(|(name, _)| name.as_str())
            .collect())
    }
}

fn tech_table(expr: &Expr) -> Option<&TableConstructor> {
    let Expr::FunctionCall(call) = expr else {
        return table(expr);
    };
    let mut suffixes = call.suffixes();
    if let Prefix::Name(base) = call.prefix()
        && identifier(base) == "TechTree"
        && let Some(Suffix::Index(Index::Dot { name, .. })) = suffixes.next()
        && identifier(name) == "Create"
        && let Some(Suffix::Call(Call::AnonymousCall(args))) = suffixes.next()
        && let FunctionArgs::Parentheses { arguments, .. } = args.as_ref()
    {
        return arguments.iter().next().and_then(table);
    }
    None
}

fn tech_root<'a>(block: &'a Block, name: &str) -> Option<&'a TableConstructor> {
    assigned(block, name).or_else(|| table(field(assigned(block, "TUNING")?, name)?))
}

fn tech_levels(block: &Block, name: &str) -> Result<TechLevels> {
    // Vanilla tuning.lua builds TUNING inside Tune(), including PROTOTYPER_TREES.
    let root = tech_root(block, name)
        .or_else(|| {
            block.stmts().find_map(|stmt| match stmt {
                Stmt::FunctionDeclaration(f) if text(f.name()) == "Tune" => {
                    tech_root(f.body().block(), name)
                }
                _ => None,
            })
        })
        .ok_or_else(|| Error::not_found(format!("Lua table {name}")))?;
    fields(root)
        .map(|(key, expr)| {
            let levels = tech_table(expr)
                .into_iter()
                .flat_map(fields)
                .map(|(kind, level)| {
                    let value = count(level).ok_or_else(|| {
                        Error::invalid_format(format!("invalid {name}.{key}.{kind} level"))
                    })?;
                    Ok((kind.to_owned(), value))
                })
                .collect::<Result<_>>()?;
            Ok((key.to_owned(), levels))
        })
        .collect()
}

pub fn parse_tech_tree(constants: &str, tuning: &str) -> Result<TechTree> {
    let constants = parse(constants)?;
    let mut requirements = tech_levels(constants.nodes(), "TECH")?;
    // simutil.ApplyEvent clears the active event's SCIENCE lock in a default world.
    if let Some((_, expr)) = bindings(constants.nodes()).find(|(k, _)| k == "WORLD_SPECIAL_EVENT")
        && let Some(("SPECIAL_EVENTS", event)) = member(expr)
        && event != "NONE"
        && let Some(levels) = requirements.get_mut(event)
    {
        levels.remove("SCIENCE");
    }
    Ok(TechTree {
        requirements,
        stations: tech_levels(parse(tuning)?.nodes(), "PROTOTYPER_TREES")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_shop_levels_and_applies_only_the_default_event() {
        let recipes = parse_recipes(
            r#"
            local levels = 2
            local prices = { 8, 6 }
            for i = 1, levels do
                local price = prices[i]
                Recipe2("tea_"..i, {Ingredient("petals", price)}, TECH.LOST, {product="tea"})
            end
        "#,
        )
        .unwrap();
        assert_eq!(recipes.len(), 2);
        assert_eq!(recipes["tea_1"].product, "tea");
        assert_eq!(
            recipes["tea_2"].ingredients[0].amount,
            IngredientAmount::Count(6)
        );
        let tech = parse_tech_tree(
            "WORLD_SPECIAL_EVENT = SPECIAL_EVENTS.FEAST\nTECH = {FEAST={SCIENCE=10}, LOST={SCIENCE=10}}",
            "PROTOTYPER_TREES = {}",
        ).unwrap();
        assert!(tech.requirements["FEAST"].is_empty());
        assert_eq!(tech.requirements["LOST"]["SCIENCE"], 10);
    }

    #[test]
    fn joins_both_recipe_forms_to_static_tech_levels() {
        let recipes = parse_recipes(
            r#"
            --[[Recipe2("removed", {}, TECH.LOST)]]
            other.Recipe2("unrelated", {}, TECH.LOST)
            Recipe("salvage", {}, nil, TECH.LOST)
            Recipe("old", {Ingredient("papyrus", 1)}, RECIPETABS.SEA, TECH.SEA_TWO)
            Recipe2("effigy", {
                Ingredient(CHARACTER_INGREDIENT.HEALTH, TUNING.PENALTY)
            }, TECH.NONE, {override_numtogive_fn=function() return 1, 2 end, unlocks_from_skin=true})
            Recipe2("dynamic"..i, {}, TECH.NONE)
        "#,
        )
        .unwrap();
        let tech = parse_tech_tree(
            "TECH={NONE=TechTree.Create(), SEA_TWO={SEA=2}}",
            "PROTOTYPER_TREES={RAFT=TechTree.Create({SEA=1}), BOAT=TechTree.Create({SEA=2})}",
        )
        .unwrap();
        assert_eq!(recipes.len(), 2);
        assert_eq!(tech.stations_for(&recipes["old"].tech).unwrap(), ["BOAT"]);
        assert_eq!(tech.stations_for("sea_two").unwrap(), ["BOAT"]);
        let free = &recipes["effigy"];
        assert!(tech.stations_for(&free.tech).unwrap().is_empty());
        assert!(free.no_unlock);
        assert!(free.variable_yield);
        assert!(parse_recipes("Recipe2('broken', {}, TECH.ONE").is_err());
        assert_eq!(
            free.ingredients[0].amount,
            IngredientAmount::Expression("TUNING.PENALTY".to_string())
        );
    }
}
