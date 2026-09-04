//! Static loot table parser for `SetSharedLootTable` and `lootdropper` declarations.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use full_moon::{
    ast::{
        Assignment, Block, Call, FunctionArgs, FunctionCall, FunctionDeclaration, Index,
        LocalAssignment, LocalFunction, Prefix, Suffix, TableConstructor, Var,
    },
    visitors::Visitor,
};

use serde::{Deserialize, Serialize};

use super::{
    Expr, assigned_value, count, direct_call, field, fields, identifier, items, number, parse,
    string, table, text,
};
use crate::Result;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LootDrop {
    pub item: String,
    pub chance: f64,
    pub rolls: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LootPool {
    pub function: Option<String>,
    pub drops: Vec<LootDrop>,
    /// Items dropped if all direct and shared rolls with a base chance below 1 fail.
    pub fallback_items: Vec<String>,
    pub random_weights: BTreeMap<String, f64>,
    pub random_rolls: Option<u32>,
    /// Explicit chance of running the entire weighted draw, before any rolls.
    pub random_chance: Option<f64>,
}

impl LootPool {
    fn add(&mut self, item: String, chance: f64) {
        if let Some(drop) = self
            .drops
            .iter_mut()
            .find(|d| d.item == item && d.chance == chance)
        {
            drop.rolls += 1;
        } else {
            self.drops.push(LootDrop {
                item,
                chance,
                rolls: 1,
            });
        }
    }

    fn has_items(&self) -> bool {
        !self.drops.is_empty() || !self.fallback_items.is_empty() || !self.random_weights.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LootTable {
    pub key: String,
    pub source_path: String,
    /// Separate declarations may be conditional. Do not sum across pools.
    pub pools: Vec<LootPool>,
}

fn pair<'a>(mut args: impl Iterator<Item = &'a Expr>) -> Option<(String, f64)> {
    Some((string(args.next()?)?, number(args.next()?)?.as_f64()?))
}

fn literal_pool(data: &TableConstructor) -> LootPool {
    let mut pool = LootPool::default();
    for value in items(data) {
        if let Some(item) = string(value) {
            pool.add(item, 1.0);
        } else if let Some((item, chance)) = table(value).and_then(|row| pair(items(row))) {
            pool.add(item, chance);
        }
    }
    pool
}

fn file_stem(path: &str) -> &str {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && ext.eq_ignore_ascii_case("lua") => stem,
        _ => name,
    }
}

#[derive(Default)]
struct FunctionLoot {
    prefab: Option<String>,
    chance_tables: BTreeSet<String>,
    caller: Option<String>,
    rolls: Option<u32>,
    chance: Option<f64>,
}

impl FunctionLoot {
    fn key(&self) -> Option<&str> {
        if self.chance_tables.len() == 1 {
            return self.chance_tables.first().map(String::as_str);
        }
        self.prefab.as_deref()
    }
}

#[derive(Default)]
struct Loot {
    functions: HashMap<String, FunctionLoot>,
    scopes: Vec<HashMap<String, LootPool>>,
    names: Vec<String>,
    prefabs: BTreeSet<String>,
    dynamic_prefab: bool,
    named: Vec<(String, LootPool)>,
    pools: Vec<LootPool>,
    current: LootPool,
    // ClearChanceLoot can still remove these without affecting SetLoot items.
    chance_drops: Vec<(String, f64)>,
}

impl Loot {
    fn tree_pools(&mut self, group: &str, name: &str, data: &TableConstructor) {
        // MakeAncientTree registers the two pools stored in ancienttree_defs.lua.
        if group == "TREE_DEFS"
            && let Some(loot) = field(data, "LOOT").and_then(table)
        {
            for (part, suffix) in [("full", ""), ("stump", "_stump")] {
                if let Some(row) = field(loot, part).and_then(table) {
                    self.named
                        .push((format!("ancienttree_{name}{suffix}"), literal_pool(row)));
                }
            }
        }
        // Evergreens and deciduous trees select a build before applying each growth stage.
        if group == "builds"
            && let Some(prefab) = field(data, "prefab_name").and_then(string)
        {
            for (key, function) in [
                ("short_loot", "SetShort"),
                ("normal_loot", "SetNormal"),
                ("tall_loot", "SetTall"),
            ] {
                if let Some(row) = field(data, key).and_then(table) {
                    let mut pool = literal_pool(row);
                    pool.function = Some(function.to_owned());
                    self.named.push((prefab.clone(), pool));
                }
            }
        }
    }

    fn bind(&mut self, name: String, expr: &Expr) {
        let Some(data) = assigned_value(&name, expr) else {
            return;
        };
        // Both LOOT_DATA = { SMALL = {...} } and fns.rabbit_loot = {...} occur in prefabs.
        for (key, value) in fields(data) {
            if let Some(row) = table(value) {
                self.tree_pools(&name, key, row);
                self.scopes
                    .last_mut()
                    .unwrap()
                    .insert(format!("{name}.{key}"), literal_pool(row));
            }
        }
        self.scopes
            .last_mut()
            .unwrap()
            .insert(name, literal_pool(data));
    }

    fn pool(&self, expr: &Expr) -> Option<LootPool> {
        match expr {
            Expr::TableConstructor(data) => Some(literal_pool(data)),
            Expr::Var(var) => {
                let name = text(var);
                self.scopes
                    .iter()
                    .rev()
                    .find_map(|scope| scope.get(&name))
                    .cloned()
            }
            _ => None,
        }
    }

    // Only the running game knows which conditional branches are active.
    fn finish_pool(&mut self) {
        let mut pool = std::mem::take(&mut self.current);
        for (item, chance) in self.chance_drops.drain(..) {
            pool.add(item, chance);
        }
        if pool.has_items() {
            pool.function = self.names.last().cloned();
            self.pools.push(pool);
        } else if let Some(name) = self.names.last()
            && (pool.random_chance.is_some() || pool.random_rolls.is_some())
        {
            let f = self.functions.entry(name.clone()).or_default();
            f.rolls = pool.random_rolls.or(f.rolls);
            f.chance = pool.random_chance.or(f.chance);
        }
    }

    fn prefab(&mut self, name: &Expr, ctor: Option<&Expr>) {
        let Some(key) = string(name) else {
            self.dynamic_prefab = true;
            return;
        };
        if let Some(Expr::Var(Var::Name(ctor))) = ctor {
            self.functions
                .entry(identifier(ctor).to_owned())
                .or_default()
                .prefab
                .get_or_insert_with(|| key.clone());
        }
        self.prefabs.insert(key);
    }
}

impl Visitor for Loot {
    fn visit_local_function(&mut self, f: &LocalFunction) {
        self.finish_pool();
        self.names.push(identifier(f.name()).to_owned());
    }

    fn visit_local_function_end(&mut self, _: &LocalFunction) {
        self.names.pop();
    }

    fn visit_function_declaration(&mut self, f: &FunctionDeclaration) {
        self.finish_pool();
        let name = f
            .name()
            .method_name()
            .unwrap_or_else(|| f.name().names().last().unwrap().value());
        self.names.push(identifier(name).to_owned());
    }

    fn visit_function_declaration_end(&mut self, _: &FunctionDeclaration) {
        self.names.pop();
    }

    fn visit_block(&mut self, _: &Block) {
        self.finish_pool();
        self.scopes.push(HashMap::new());
    }

    fn visit_block_end(&mut self, _: &Block) {
        self.finish_pool();
        self.scopes.pop();
    }

    fn visit_local_assignment(&mut self, a: &LocalAssignment) {
        for (name, expr) in a.names().iter().zip(a.expressions()) {
            self.bind(identifier(name).to_owned(), expr);
        }
    }

    fn visit_assignment(&mut self, assignment: &Assignment) {
        for (var, expr) in assignment.variables().iter().zip(assignment.expressions()) {
            let path = text(var);
            let mut parts = path.rsplit('.');
            let field = parts.next();
            if parts.next() != Some("lootdropper") {
                self.bind(path, expr);
                continue;
            }
            match field {
                Some("numrandomloot") => self.current.random_rolls = count(expr),
                Some("chancerandomloot") => {
                    self.current.random_chance = number(expr).and_then(|n| n.as_f64())
                }
                _ => {}
            }
        }
    }

    fn visit_function_call(&mut self, call: &FunctionCall) {
        if let Some((name, args)) = direct_call(call) {
            let mut args = args.iter();
            let Some(first) = args.next() else { return };
            match name {
                "Prefab" => self.prefab(first, args.next()),
                "SetSharedLootTable" => {
                    if let Some(key) = string(first)
                        && let Some(pool) = args.next().and_then(|arg| self.pool(arg))
                    {
                        self.named.push((key, pool));
                    }
                }
                _ => {}
            }
            return;
        }

        let suffixes: Vec<_> = call.suffixes().collect();
        let Some((Suffix::Call(Call::MethodCall(method)), receiver)) = suffixes.split_last() else {
            return;
        };
        let receiver = match (call.prefix(), receiver) {
            (Prefix::Name(name), []) | (_, [.., Suffix::Index(Index::Dot { name, .. })]) => {
                identifier(name)
            }
            _ => return,
        };
        if receiver != "lootdropper" {
            return;
        }
        let FunctionArgs::Parentheses { arguments, .. } = method.args() else {
            return;
        };
        let first = arguments.iter().next();
        match identifier(method.name()) {
            "SetLoot" => {
                self.chance_drops.clear();
                self.current = LootPool {
                    fallback_items: std::mem::take(&mut self.current.fallback_items),
                    ..first.and_then(|arg| self.pool(arg)).unwrap_or_default()
                };
            }
            "AddChanceLoot" => self.chance_drops.extend(pair(arguments.iter())),
            "AddIfNotChanceLoot" => self.current.fallback_items.extend(first.and_then(string)),
            "ClearChanceLoot" => {
                self.chance_drops.clear();
                self.current.fallback_items.clear();
            }
            "AddRandomLoot" => {
                if let Some((item, weight)) = pair(arguments.iter()) {
                    *self.current.random_weights.entry(item).or_default() += weight;
                }
            }
            "SetChanceLootTable" => {
                if let Some(name) = self.names.last()
                    && let Some(key) = first.and_then(string)
                {
                    self.functions
                        .entry(name.clone())
                        .or_default()
                        .chance_tables
                        .insert(key);
                }
            }
            "SetLootSetupFn" => {
                if let Some(name) = self.names.last()
                    && let Some(Expr::Var(Var::Name(target))) = first
                {
                    self.functions
                        .entry(identifier(target).to_owned())
                        .or_default()
                        .caller
                        .get_or_insert_with(|| name.clone());
                }
            }
            _ => {}
        }
    }
}

pub(crate) fn merge_loot_tables(
    dst: &mut BTreeMap<String, LootTable>,
    src: BTreeMap<String, LootTable>,
) {
    for (key, table) in src {
        if let Some(existing) = dst.get_mut(&key) {
            for pool in table.pools {
                if !existing.pools.contains(&pool) {
                    existing.pools.push(pool);
                }
            }
        } else {
            dst.insert(key, table);
        }
    }
}

/// Shared tables use their Lua name. Direct `lootdropper` declarations resolve via
/// `SetLootSetupFn`, `SetChanceLootTable`, `Prefab(...)`, or the script filename stem.
pub fn parse_loot_tables(source_path: &str, source: &str) -> Result<BTreeMap<String, LootTable>> {
    let mut tables = BTreeMap::new();
    if ![
        "TREE_DEFS",
        "SetSharedLootTable",
        "SetLoot",
        "AddChanceLoot",
        "AddIfNotChanceLoot",
        "AddRandomLoot",
    ]
    .iter()
    .any(|s| source.contains(s))
    {
        return Ok(tables);
    }
    let mut loot = Loot::default();
    loot.visit_ast(&parse(source)?);
    let mut insert = |key: String, pool: LootPool| {
        if !pool.has_items() {
            return;
        }
        let table = tables.entry(key.clone()).or_insert_with(|| LootTable {
            key,
            source_path: source_path.to_owned(),
            pools: Vec::new(),
        });
        if !table.pools.contains(&pool) {
            table.pools.push(pool);
        }
    };

    for (key, pool) in loot.named {
        insert(key, pool);
    }

    let default_key = if !loot.dynamic_prefab && loot.prefabs.len() == 1 {
        loot.prefabs.first().unwrap().as_str()
    } else {
        file_stem(source_path)
    };
    for mut pool in loot.pools {
        let function = pool
            .function
            .as_ref()
            .and_then(|name| loot.functions.get(name));
        if let Some(f) = function
            && !pool.random_weights.is_empty()
        {
            pool.random_rolls = pool.random_rolls.or(f.rolls);
            pool.random_chance = pool.random_chance.or(f.chance);
        }
        let key = function
            .and_then(|f| {
                f.key()
                    .or_else(|| loot.functions.get(f.caller.as_ref()?)?.key())
            })
            .unwrap_or(default_key);
        insert(key.to_owned(), pool);
    }

    Ok(tables)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_items_survive_set_loot_and_can_stand_alone() {
        let tables =
            parse_loot_tables("shell.lua", r#"lootdropper:AddIfNotChanceLoot("shard")"#).unwrap();
        let pool = &tables["shell"].pools[0];
        assert_eq!(pool.fallback_items, ["shard"]);
        assert!(pool.drops.is_empty());

        let tables = parse_loot_tables(
            "shell.lua",
            r#"
            lootdropper:AddIfNotChanceLoot("shard")
            lootdropper:AddIfNotChanceLoot("shard")
            lootdropper:SetLoot({"slime"})
            "#,
        )
        .unwrap();
        assert_eq!(tables["shell"].pools[0].fallback_items, ["shard", "shard"]);
    }

    #[test]
    fn clear_chance_loot_preserves_fixed_drops() {
        let tables = parse_loot_tables(
            "shell.lua",
            r#"
            lootdropper:SetLoot({"slime"})
            lootdropper:AddChanceLoot("hat", .1)
            lootdropper:AddIfNotChanceLoot("shard")
            lootdropper:ClearChanceLoot()
            "#,
        )
        .unwrap();
        let pool = &tables["shell"].pools[0];
        assert!(pool.fallback_items.is_empty());
        assert_eq!(pool.drops.len(), 1);
        assert_eq!(pool.drops[0].item, "slime");
    }

    #[test]
    fn tree_loot_keeps_stumps_builds_and_growth_stages_separate() {
        let trees = parse_loot_tables(
            "ancienttree_defs.lua",
            r#"
            local TREE_DEFS = { gem = { LOOT = {
                full = {{"flint", 0.5}}, stump = {{"rocks", 1}, {"rocks", 1}}
            } } }
        "#,
        )
        .unwrap();
        assert_eq!(trees["ancienttree_gem"].pools[0].drops[0].chance, 0.5);
        assert_eq!(trees["ancienttree_gem_stump"].pools[0].drops[0].rolls, 2);
        let trees = parse_loot_tables("evergreens.lua", r#"
            local builds = {
                sparse = {prefab_name="evergreen_sparse", short_loot={"log"}, tall_loot={"log","log"}},
                twiggy = {prefab_name="twiggytree", short_loot={"twigs"}}
            }
            inst.components.lootdropper:SetLoot(GetBuild(inst).short_loot)
        "#).unwrap();
        assert_eq!(trees["evergreen_sparse"].pools.len(), 2);
        assert_eq!(trees["twiggytree"].pools[0].drops[0].item, "twigs");
    }

    #[test]
    fn resolves_function_local_tables_and_ignores_computed_chances() {
        let tables = parse_loot_tables(
            "pigman.lua",
            r#"
            local loot
            local function MakeFrankenPig(inst)
                loot = loot or {"monstermeat", "monstermeat", "pigskin"}
                inst.components.lootdropper:SetLoot(loot)
                inst.components.lootdropper:AddRandomLoot("meat", 1)
                inst.components.lootdropper.chancerandomloot = 1 / 4
            end
            local function MakeHat()
                local fns = {}
                fns.rabbit_loot = {"smallmeat"}
                fns.ondeath = function(inst)
                    inst.components.lootdropper:SetLoot(fns.rabbit_loot)
                end
            end
        "#,
        )
        .unwrap();
        let pools = &tables["pigman"].pools;
        assert_eq!(pools[0].drops[0].rolls, 2);
        assert_eq!(pools[0].random_chance, None);
        assert_eq!(pools[1].drops[0].item, "smallmeat");
    }

    #[test]
    fn keeps_drops_for_different_forms_separate() {
        let tables = parse_loot_tables(
            "scripts/prefabs/pig.lua",
            r#"
            local forms = { transformed = { "meat", "meat", "skin" } }
            function Normal()
                lootdropper:AddRandomLoot("meat", 3)
                lootdropper:AddRandomLoot("skin", 1)
                lootdropper.numrandomloot = 1
                lootdropper.chancerandomloot = 0.05
            end
            function Transformed()
                lootdropper:SetLoot(forms.transformed)
                lootdropper:AddChanceLoot("skin", .25)
            end
        "#,
        )
        .unwrap();
        let pools = &tables["pig"].pools;
        assert_eq!(pools.len(), 2);
        assert_eq!(pools[0].random_rolls, Some(1));
        assert_eq!(pools[0].random_chance, Some(0.05));
        assert_eq!(pools[0].random_weights["meat"], 3.0);
        assert_eq!(pools[1].function.as_deref(), Some("Transformed"));
        assert_eq!(pools[1].drops[0].rolls, 2);
        assert_eq!(pools[1].drops[2].chance, 0.25);
    }

    #[test]
    fn resolves_lazy_tables_post_end_rolls_dotted_tables_and_prefab_attribution() {
        let src = r#"
            SetSharedLootTable("knight", {{"gears", 1}})
            SetSharedLootTable("knight_gilded", {{"goldnugget", 1}})
            local fns = {}
            fns.bonus = { "gem" }
            local function YOTH_LootSetupFn(lootdropper)
                local x = function() return 1 end
                if cond then
                    lootdropper:SetLoot(fns.bonus)
                else
                    lootdropper:AddRandomLoot("wagpunkbits_kit", 1)
                end
                lootdropper.numrandomloot = 1
                if lootdropper.numrandomloot == 0 then end
            end
            local function gilded_fn()
                inst.components.lootdropper:SetLootSetupFn(YOTH_LootSetupFn)
                inst.components.lootdropper:SetChanceLootTable("knight_gilded")
            end
        "#;
        let tables = parse_loot_tables(r"scripts\prefabs\knight.LUA", src).unwrap();
        assert_eq!(tables["knight"].pools.len(), 1);
        let gilded = &tables["knight_gilded"];
        assert!(
            gilded
                .pools
                .iter()
                .any(|p| p.drops.iter().any(|d| d.item == "gem"))
        );
        let rand = gilded
            .pools
            .iter()
            .find(|p| p.random_weights.contains_key("wagpunkbits_kit"))
            .unwrap();
        assert_eq!(rand.random_rolls, Some(1));
        assert_eq!(rand.function.as_deref(), Some("YOTH_LootSetupFn"));

        let chest = parse_loot_tables(
            "scripts/prefabs/dragonfly_chest.lua",
            r#"
            local loot
            loot = loot or { "shard" }
            local function fn()
                inst.components.lootdropper:SetLoot(loot)
            end
            return Prefab("dragonflychest", fn)
        "#,
        )
        .unwrap();
        assert!(chest.contains_key("dragonflychest"));
        assert!(!chest.contains_key("dragonfly_chest"));
        assert_eq!(chest["dragonflychest"].pools[0].drops[0].item, "shard");

        // Dynamic Prefab(name, ...) + lone literal FX prefab must keep file stem.
        let dynamic = parse_loot_tables(
            "scripts/prefabs/treasurechest.lua",
            r#"
            local function MakeChest(name)
                return Prefab(name, function()
                    inst.components.lootdropper:SetLoot({ "boards" })
                end)
            end
            return MakeChest("treasurechest"), Prefab("terrariumchest_fx", fxfn)
        "#,
        )
        .unwrap();
        assert!(dynamic.contains_key("treasurechest"));
        assert!(!dynamic.contains_key("terrariumchest_fx"));
    }
}
