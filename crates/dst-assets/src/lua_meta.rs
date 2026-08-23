//! Static Lua metadata parsers for DST scripts (never executes Lua).

mod loot;
mod recipes;
mod scrapbook;
mod skins;

pub(crate) use loot::merge_loot_tables;
pub use loot::{LootDrop, LootPool, LootTable, parse_loot_tables};
pub use recipes::{Ingredient, IngredientAmount, Recipe, TechTree, parse_recipes, parse_tech_tree};
pub use scrapbook::{
    LoadingScreen, ScrapbookEntry, parse_characters, parse_loading_screens, parse_scrapbook,
};
pub(crate) use skins::parse_skin_tables;
pub use skins::{Skin, parse_skins};

use full_moon::{
    LuaVersion,
    ast::{
        Ast, BinOp, Block, Call, Expression as Expr, Field, FunctionArgs, FunctionCall, Prefix,
        Stmt, Suffix, TableConstructor, punctuated::Punctuated,
    },
    node::Node,
    tokenizer::{StringLiteralQuoteType, Symbol, TokenReference, TokenType},
    visitors::Visitor,
};

use crate::{Error, Result};

fn parse(source: &str) -> Result<Ast> {
    let source = source.strip_prefix('\u{feff}').unwrap_or(source);
    full_moon::parse_fallible(source, LuaVersion::lua51())
        .into_result()
        .map_err(|errors| Error::invalid_format(format!("invalid Lua 5.1: {}", errors[0])))
}

fn identifier(token: &TokenReference) -> &str {
    let TokenType::Identifier { identifier } = token.token_type() else {
        unreachable!("identifier from a parsed Lua name")
    };
    identifier.as_str()
}

/// Keep symbolic costs and qualified names without whitespace or comments.
fn text(node: &impl Node) -> String {
    node.tokens()
        .map(|token| token.token().to_string())
        .collect()
}

fn table(expr: &Expr) -> Option<&TableConstructor> {
    match expr {
        Expr::TableConstructor(table) => Some(table),
        _ => None,
    }
}

fn fields(table: &TableConstructor) -> impl Iterator<Item = (&str, &Expr)> {
    table.fields().iter().filter_map(|field| match field {
        Field::NameKey { key, value, .. } => Some((identifier(key), value.as_ref())),
        _ => None,
    })
}

fn field<'a>(data: &'a TableConstructor, name: &str) -> Option<&'a Expr> {
    fields(data).find_map(|(key, value)| (key == name).then_some(value))
}

fn table_fields(expr: Option<&Expr>) -> impl Iterator<Item = (&str, &Expr)> {
    expr.and_then(table).into_iter().flat_map(fields)
}

fn is_true(expr: &Expr) -> bool {
    matches!(expr, Expr::Symbol(token) if token.is_symbol(Symbol::True))
}

fn items(table: &TableConstructor) -> impl Iterator<Item = &Expr> {
    table.fields().iter().filter_map(|field| match field {
        Field::NoKey(value) => Some(value),
        _ => None,
    })
}

fn bindings(block: &Block) -> impl Iterator<Item = (String, &Expr)> {
    let mut pairs = Vec::new();
    for stmt in block.stmts() {
        match stmt {
            Stmt::Assignment(a) => {
                pairs.extend(a.variables().iter().map(text).zip(a.expressions()))
            }
            Stmt::LocalAssignment(a) => {
                pairs.extend(a.names().iter().map(text).zip(a.expressions()))
            }
            _ => {}
        }
    }
    pairs.into_iter()
}

fn assigned<'a>(block: &'a Block, name: &str) -> Option<&'a TableConstructor> {
    bindings(block)
        .filter(|(key, _)| key == name)
        .find_map(|(_, expr)| assigned_value(name, expr))
}

fn assigned_value<'a>(name: &str, expr: &'a Expr) -> Option<&'a TableConstructor> {
    match expr {
        Expr::BinaryOperator {
            lhs,
            binop: BinOp::Or(_),
            rhs,
        } if text(lhs) == name => table(rhs),
        _ => table(expr),
    }
}

fn direct_call(call: &FunctionCall) -> Option<(&str, &Punctuated<Expr>)> {
    let mut suffixes = call.suffixes();
    let (Prefix::Name(name), Some(Suffix::Call(Call::AnonymousCall(args))), None) =
        (call.prefix(), suffixes.next(), suffixes.next())
    else {
        return None;
    };
    let FunctionArgs::Parentheses { arguments, .. } = args.as_ref() else {
        return None;
    };
    Some((identifier(name), arguments))
}

fn visit_calls(
    ast: &Ast,
    on_call: impl FnMut(&str, &Punctuated<Expr>) -> Result<()>,
) -> Result<()> {
    struct Calls<F> {
        on_call: F,
        result: Result<()>,
    }

    impl<F: FnMut(&str, &Punctuated<Expr>) -> Result<()>> Visitor for Calls<F> {
        fn visit_function_call(&mut self, call: &FunctionCall) {
            if self.result.is_ok()
                && let Some((name, args)) = direct_call(call)
            {
                self.result = (self.on_call)(name, args);
            }
        }
    }

    let mut calls = Calls {
        on_call,
        result: Ok(()),
    };
    calls.visit_ast(ast);
    calls.result
}

fn number(expr: &Expr) -> Option<serde_json::Number> {
    use full_moon::ast::UnOp;
    use serde_json::Number;

    let (token, negative) = match expr {
        Expr::Number(token) => (token, false),
        Expr::UnaryOperator {
            unop: UnOp::Minus(_),
            expression,
        } => {
            let Expr::Number(token) = expression.as_ref() else {
                return None;
            };
            (token, true)
        }
        _ => return None,
    };
    let TokenType::Number { text } = token.token_type() else {
        return None;
    };
    let integer = if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        i64::from_str_radix(hex, 16).ok()
    } else {
        text.parse::<i64>().ok()
    };
    if let Some(n) = integer {
        return Some(Number::from(if negative { -n } else { n }));
    }
    let n = text.parse::<f64>().ok()?;
    Number::from_f64(if negative { -n } else { n })
}

fn count(expr: &Expr) -> Option<u32> {
    u32::try_from(number(expr)?.as_u64()?).ok()
}

fn string(expr: &Expr) -> Option<String> {
    let Expr::String(token) = expr else {
        return None;
    };
    decode_string(token).ok()
}

// full_moon preserves escape sequences. Lua 5.1 decimal escapes represent bytes.
fn decode_string(token: &TokenReference) -> Result<String> {
    let TokenType::StringLiteral {
        literal,
        quote_type,
        ..
    } = token.token_type()
    else {
        return Err(Error::invalid_format("expected a Lua string"));
    };
    if *quote_type == StringLiteralQuoteType::Brackets {
        return Ok(literal.strip_prefix('\n').unwrap_or(literal).to_owned());
    }
    let mut bytes = literal.bytes().peekable();
    let mut decoded = Vec::with_capacity(literal.len());
    while let Some(b) = bytes.next() {
        if b != b'\\' {
            decoded.push(b);
            continue;
        }
        let escape = bytes
            .next()
            .ok_or_else(|| Error::invalid_format("incomplete Lua escape"))?;
        decoded.push(match escape {
            b'a' => 7,
            b'b' => 8,
            b'f' => 12,
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'v' => 11,
            b'0'..=b'9' => {
                let mut n = u16::from(escape - b'0');
                for _ in 0..2 {
                    let Some(digit) = bytes.next_if(u8::is_ascii_digit) else {
                        break;
                    };
                    n = n * 10 + u16::from(digit - b'0');
                }
                u8::try_from(n).map_err(|_| Error::invalid_format("Lua escape exceeds one byte"))?
            }
            other => other,
        });
    }
    String::from_utf8(decoded).map_err(|_| Error::invalid_format("invalid UTF-8 in Lua string"))
}
