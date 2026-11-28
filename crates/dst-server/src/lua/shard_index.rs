//! Read the fields that identify a native world from Klei's DataDumper format.

use std::collections::HashMap;

use anyhow::{Context, Result, bail, ensure};
use full_moon::{
    ast::{
        Ast, Expression, Field, Index, LastStmt, Prefix, Stmt, Suffix, UnOp, Var,
        punctuated::Punctuated,
    },
    tokenizer::{Symbol, TokenReference, TokenType},
};
use serde_json::Value;

use super::{Grammar, parse_metadata, string, string_bytes, value};

fn index_fields(ast: &Ast) -> Result<HashMap<Value, Literal<'_>>> {
    let Some(LastStmt::Return(statement)) = ast.nodes().last_stmt() else {
        bail!("shard index must return a table");
    };
    let result = one(statement.returns())?;
    let mut statements = ast.nodes().stmts();
    let root = match statements.next() {
        None => Literal::read(result)?,
        Some(Stmt::LocalAssignment(local)) => {
            let name = one(local.names())?;
            ensure!(
                matches!(result, Expression::Var(Var::Name(id)) if id.token_type() == name.token_type()),
                "shard index must return its local table"
            );
            let root = Literal::read(one(local.expressions())?)?;
            for statement in statements {
                let Stmt::Assignment(link) = statement else {
                    bail!("expected a shared table reference in shard index");
                };
                let Expression::Var(source) = one(link.expressions())? else {
                    bail!("expected a shared table reference in shard index");
                };
                let source = reference(name, source)?;
                let destination = reference(name, one(link.variables())?)?;
                // DataDumper records a table at its first occurrence and leaves nil at later
                // occurrences. Both paths resolve in the initial tree, before any assignment.
                ensure!(
                    matches!(root.at(&source)?, Literal::Table(..)),
                    "shared reference must select a literal table"
                );
                ensure!(
                    matches!(root.at(&destination)?, Literal::Nil),
                    "shared reference must fill a nil field"
                );
                ensure!(
                    !matches!(destination.as_slice(), [Value::String(key)] if key == "session_id" || key == "server"),
                    "shared reference replaces a shard index identity field"
                );
            }
            root
        }
        _ => bail!("expected a returned or local shard index table"),
    };
    let Literal::Table(fields, _) = root else {
        bail!("shard index must return a table");
    };
    Ok(fields)
}

/// Mod data may contain shared references or mixed tables. Only the server
/// and index version are needed to inherit missing dedicated-room settings.
pub(crate) fn shard_server_settings(source: &str) -> Result<Value> {
    let ast = parse_metadata(source, Grammar::Script)?;
    let fields = index_fields(&ast)?;
    let mut result = serde_json::Map::new();
    for key in ["version", "server"] {
        if let Some(Literal::Scalar(expression) | Literal::Table(_, expression)) =
            fields.get(&Value::from(key))
        {
            result.insert(key.to_owned(), value(expression, 0)?);
        }
    }
    Ok(Value::Object(result))
}

pub(crate) fn shard_session_id(source: &str) -> Result<Option<String>> {
    let ast = parse_metadata(source, Grammar::Script)?;
    let fields = index_fields(&ast)?;
    ensure!(
        matches!(fields.get(&Value::from("server")), Some(Literal::Table(..))),
        "shard index must contain a server table"
    );
    match fields.get(&Value::from("session_id")) {
        None | Some(Literal::Nil) => Ok(None),
        Some(Literal::Scalar(Expression::String(token))) => Ok(Some(string(token)?)),
        _ => bail!("shard session ID must be a string"),
    }
}

// Keep the original scalar expressions. Mod strings may hold bytes outside UTF-8.
enum Literal<'a> {
    Table(HashMap<Value, Self>, &'a Expression),
    Scalar(&'a Expression),
    Nil,
}

impl<'a> Literal<'a> {
    fn read(expression: &'a Expression) -> Result<Self> {
        match expression {
            Expression::TableConstructor(table) => {
                let mut fields = HashMap::new();
                let mut implicit = 0_u32;
                for field in table.fields() {
                    let (key, child) = match field {
                        Field::NameKey { key, value, .. } => (name_key(key)?, value.as_ref()),
                        Field::ExpressionKey { key, value, .. } => {
                            (scalar_key(key)?, value.as_ref())
                        }
                        Field::NoKey(value) => {
                            implicit += 1;
                            (Value::from(f64::from(implicit)), value)
                        }
                        _ => bail!("unsupported shard index field"),
                    };
                    ensure!(
                        fields.insert(key, Self::read(child)?).is_none(),
                        "duplicate shard index table key"
                    );
                }
                Ok(Self::Table(fields, expression))
            }
            Expression::String(token) => {
                string_bytes(token)?;
                Ok(Self::Scalar(expression))
            }
            Expression::Number(_) => Ok(Self::Scalar(expression)),
            Expression::UnaryOperator {
                unop: UnOp::Minus(_),
                expression: number,
            } if matches!(number.as_ref(), Expression::Number(_)) => Ok(Self::Scalar(expression)),
            Expression::Symbol(token) => match token.token_type() {
                TokenType::Symbol {
                    symbol: Symbol::Nil,
                } => Ok(Self::Nil),
                TokenType::Symbol {
                    symbol: Symbol::True | Symbol::False,
                } => Ok(Self::Scalar(expression)),
                _ => bail!("expected literal shard index data"),
            },
            _ => bail!("expected literal shard index data"),
        }
    }

    fn at(&self, path: &[Value]) -> Result<&Self> {
        path.iter().try_fold(self, |parent, key| {
            let Self::Table(fields, _) = parent else {
                bail!("shared reference crosses a non-table field");
            };
            fields
                .get(key)
                .context("shared reference selects a missing field")
        })
    }
}

fn one<T>(items: &Punctuated<T>) -> Result<&T> {
    ensure!(
        items.len() == 1,
        "expected a single name or value in shard index"
    );
    Ok(items.iter().next().unwrap())
}

fn name_key(name: &TokenReference) -> Result<Value> {
    let TokenType::Identifier { identifier } = name.token_type() else {
        bail!("expected a Lua field name");
    };
    Ok(Value::from(identifier.as_str()))
}

fn scalar_key(expression: &Expression) -> Result<Value> {
    ensure!(
        matches!(
            expression,
            Expression::String(_)
                | Expression::Number(_)
                | Expression::Symbol(_)
                | Expression::UnaryOperator {
                    unop: UnOp::Minus(_),
                    ..
                }
        ),
        "expected a scalar shard index key"
    );
    let key = value(expression, 0)?;
    // Lua 5.1 uses the same numeric key for 1, 1.0 and the first implicit list item.
    Ok(key.as_f64().map(Value::from).unwrap_or(key))
}

fn reference(root: &TokenReference, var: &Var) -> Result<Vec<Value>> {
    match var {
        Var::Name(id) if id.token_type() == root.token_type() => Ok(Vec::new()),
        Var::Expression(path) if matches!(path.prefix(), Prefix::Name(id) if id.token_type() == root.token_type()) => {
            path.suffixes()
                .map(|suffix| match suffix {
                    Suffix::Index(Index::Dot { name, .. }) => name_key(name),
                    Suffix::Index(Index::Brackets { expression, .. }) => scalar_key(expression),
                    _ => bail!("expected a literal field in shard index reference"),
                })
                .collect()
        }
        _ => bail!("shared reference must use the local shard index"),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use crate::{
        configuration::launch_topology, files::RoomReader, lua::parse_return_table,
        saves::read_indexed_session,
    };

    fn saved_room() -> (tempfile::TempDir, RoomReader) {
        let root = tempfile::tempdir().unwrap();
        let shard = root.path().join("Forest");
        let session = shard.join("save/session/0123456789ABCDEF");
        fs::create_dir_all(&session).unwrap();
        fs::write(session.join("0000000001"), "existing world").unwrap();
        fs::write(
            root.path().join("cluster.ini"),
            "[SHARD]\nshard_enabled = false\n",
        )
        .unwrap();
        fs::write(shard.join("server.ini"), "[SHARD]\nis_master = true\n").unwrap();
        let room = RoomReader::open(root.path()).unwrap();
        (root, room)
    }

    #[test]
    fn cold_reads_the_world_selected_by_native_mod_indexes() {
        let (root, room) = saved_room();
        let index = root.path().join("Forest/save/shardindex");
        let mixed = r#"KLEI     1 return {
            enabled_mods={["workshop-123"]={configuration_options={labels={[2]="second",label="power"}}}},
            server={},session_id="0123456789ABCDEF"
        }"#;
        let shared = r#"KLEI     1 local t = {
            enabled_mods={["workshop-123"]={configuration_options={caves={"spring","summer"},forest=nil,mixed={[2]="second",label="power"}},enabled=false}},
            server={},session_id="0123456789ABCDEF",version=5,world={options={}}
        }
        t.enabled_mods["workshop-123"].configuration_options.forest = t.enabled_mods["workshop-123"].configuration_options.caves
        return t"#;
        let indexed_aliases = r#"local t={server={},session_id="0123456789ABCDEF",mods={{enabled=true},nil,parent=nil}};
            t.mods[2]=t.mods[1.0]; t.mods.parent=t; return t"#;
        for source in [mixed, shared, indexed_aliases] {
            fs::write(&index, source).unwrap();
            launch_topology(&room).unwrap();
            assert!(
                parse_return_table(source).is_err(),
                "archive conversion would discard Mod data"
            );
        }
        for source in [
            "return {server={},nested={session_id='OTHER'}}",
            "return {server={},session_id=nil}",
            "return {server={},session_id=''}",
        ] {
            fs::write(&index, source).unwrap();
            assert_eq!(read_indexed_session(&room, "Forest").unwrap(), None);
        }
    }

    #[test]
    fn compressed_index_cannot_exceed_the_lua_source_limit() -> anyhow::Result<()> {
        use crate::saves::{KleiEncoding, encode_klei};

        let mut source = b"return {server={}}".to_vec();
        source.resize(crate::lua::MAX_SOURCE_BYTES + 1, b' ');
        let encoded = encode_klei(&source, KleiEncoding::Klei1D)?;
        let index = std::str::from_utf8(&encoded)?;
        assert!(parse_return_table(index).is_err());
        assert!(super::shard_session_id(index).is_err());
        assert!(super::shard_server_settings(index).is_err());
        Ok(())
    }

    #[test]
    fn uncertain_identity_or_executable_index_reports_the_file() {
        let (root, room) = saved_room();
        let index = root.path().join("Forest/save/shardindex");
        for source in [
            "KLEI 1 KLEI 1 return {server={},session_id='WORLD'}",
            "KLEI 1 -- comment\nreturn {server={},session_id='WORLD'}",
            "return {session_id='WORLD'}",
            "return {server=1,session_id='WORLD'}",
            r#"return {server={},session_id=nil,["\115ession_id"]="WORLD"}"#,
            "return {server={},session_id=16}",
            "return {server={},session_id='../WORLD'}",
            "return {server={},session_id='WORLD',[unknown]='OTHER'}",
            "return {server={},session_id='WORLD',mods={value=compute()}}",
            r#"return {server={},session_id='WORLD',mods={value="\999"}}"#,
            "local t={server={},session_id='WORLD',other={}}; t.server=t.other; return t",
            r#"local t={server={},session_id="WORLD"}; t["\115ession_id"]=t.other; return t"#,
            "local t={server={},session_id='WORLD'}; t.alias=t; t.alias.session_id=t.other; return t",
            "local t={server={},session_id='WORLD'}; t.mods[key]=t.other; return t",
            "local t={server={},session_id='WORLD'}; t.mods=t[lookup()]; return t",
            "local t={server={},session_id='0123456789ABCDEF',enabled_mods={}}; t.enabled_mods.missing.option=t.enabled_mods; return t",
            "local t={server={},session_id='WORLD',mods={target=nil}}; t.mods.target=t.mods.missing; return t",
            "local t={server={},session_id='WORLD',mods={target=nil,source=3}}; t.mods.target=t.mods.source; return t",
            "local t={server={},session_id='WORLD',mods={{},[1.0]=false,target=nil}}; t.mods.target=t.mods[1]; return t",
            "local t={server={},session_id='WORLD'}; return other",
        ] {
            fs::write(&index, source).unwrap();
            let error = read_indexed_session(&room, "Forest").unwrap_err();
            assert!(
                error.to_string().contains(index.to_str().unwrap()),
                "{source}: {error:#}"
            );
            assert!(
                launch_topology(&room)
                    .unwrap_err()
                    .message
                    .contains(index.to_str().unwrap())
            );
        }
    }
}
