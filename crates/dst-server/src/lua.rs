//! Read the static Lua 5.1 data subset used by DST configuration and metadata.

use std::{borrow::Cow, collections::BTreeMap, fmt::Write};

use anyhow::{Context, Result, bail, ensure};
use full_moon::{
    LuaVersion,
    ast::{
        Ast, BinOp, Call, Expression, Field, FunctionArgs, FunctionCall, LastStmt, Prefix, Stmt,
        Suffix, UnOp,
    },
    tokenizer::{Lexer, LexerResult, StringLiteralQuoteType, Symbol, TokenReference, TokenType},
};
use serde_json::{Map, Number, Value};

mod shard_index;
pub(crate) use shard_index::shard_session_id;

pub const MAX_SOURCE_BYTES: usize = 1024 * 1024;
pub const MAX_NESTING: usize = 64;
pub const MAX_TOKENS: usize = 65_536;
pub const MAX_SAFE_INTEGER: i64 = (1_i64 << 53) - 1;

/// Parse one literal; Lua's empty table is represented as a JSON object.
pub fn parse_literal(source: &str) -> Result<Value> {
    ensure!(
        source.len() <= MAX_SOURCE_BYTES - 7,
        "Lua source exceeds the byte limit"
    );
    returned_value(&parse(&format!("return {source}"), false)?)
}

/// Read a returned object, an empty configuration, or KLEI 1 metadata.
/// A single terminal NUL is accepted for native snapshot metadata.
pub fn parse_return_table(source: &str) -> Result<Value> {
    let ast = parse(metadata_source(source)?, false)?;
    if ast.nodes().stmts().next().is_none() && ast.nodes().last_stmt().is_none() {
        return Ok(Value::Object(Map::new()));
    }
    let value = returned_value(&ast)?;
    ensure!(
        value.is_object(),
        "Lua return value must be a table with string keys"
    );
    Ok(value)
}

fn metadata_source(source: &str) -> Result<&str> {
    ensure!(
        source.len() <= MAX_SOURCE_BYTES,
        "Lua source exceeds the byte limit"
    );
    let source = source.trim();
    let source = source.strip_suffix('\0').unwrap_or(source).trim_end();
    if let Some(header) = source.strip_prefix("KLEI") {
        ensure!(header.starts_with([' ', '\t']), "invalid KLEI header");
        let header = header.trim_start_matches([' ', '\t']);
        let header = header
            .strip_prefix('1')
            .context("unsupported KLEI version")?;
        ensure!(header.starts_with([' ', '\t']), "invalid KLEI header");
        let payload = header.trim_start_matches([' ', '\t']);
        ensure!(
            payload.starts_with("return") || payload.starts_with("local"),
            "KLEI metadata requires a return table"
        );
        Ok(payload)
    } else {
        Ok(source)
    }
}

pub(crate) fn normalize_line_endings(source: &str) -> Cow<'_, str> {
    // Lua treats CR, LF, CRLF and LFCR as one newline. Normalize pairs once;
    // full_moon's 5.1 lexer otherwise rejects escaped CRLF/LFCR in short strings.
    if source.contains('\r') {
        let mut normalized = String::with_capacity(source.len());
        let mut characters = source.chars().peekable();
        while let Some(character) = characters.next() {
            if matches!(character, '\r' | '\n') {
                characters.next_if(|next| *next == if character == '\r' { '\n' } else { '\r' });
                normalized.push('\n');
            } else {
                normalized.push(character);
            }
        }
        Cow::Owned(normalized)
    } else {
        Cow::Borrowed(source)
    }
}

/// Literal calls used by native Mod setup files. No Lua is executed.
pub fn literal_calls(source: &str) -> Result<Vec<(String, Vec<Value>)>> {
    let ast = parse(source, true)?;
    let mut calls = Vec::new();
    for statement in ast.nodes().stmts() {
        let Stmt::FunctionCall(call) = statement else {
            bail!("expected literal function calls");
        };
        calls.push(literal_call(call)?);
    }
    if let Some(last) = ast.nodes().last_stmt() {
        let LastStmt::Return(statement) = last else {
            bail!("expected literal function calls");
        };
        for expression in statement.returns() {
            let Expression::FunctionCall(call) = expression else {
                bail!("expected a returned literal function call");
            };
            calls.push(literal_call(call)?);
        }
    }
    Ok(calls)
}

fn direct_call(call: &FunctionCall) -> Option<(&str, &FunctionArgs)> {
    let Prefix::Name(name) = call.prefix() else {
        return None;
    };
    let TokenType::Identifier { identifier } = name.token_type() else {
        return None;
    };
    let mut suffixes = call.suffixes();
    match (suffixes.next(), suffixes.next()) {
        (Some(Suffix::Call(Call::AnonymousCall(args))), None) => Some((identifier.as_str(), args)),
        _ => None,
    }
}

pub(crate) fn unparenthesized(mut value: &Expression) -> &Expression {
    while let Expression::Parentheses { expression, .. } = value {
        value = expression;
    }
    value
}

/// Recognize a named call taking one literal string without evaluating any Lua.
pub(crate) fn string_call(call: &FunctionCall) -> Option<(&str, String)> {
    let (name, arguments) = direct_call(call)?;
    let token = match arguments {
        FunctionArgs::String(token) => token,
        FunctionArgs::Parentheses { arguments, .. } if arguments.len() == 1 => {
            let Expression::String(token) = unparenthesized(arguments.iter().next()?) else {
                return None;
            };
            token
        }
        _ => return None,
    };
    Some((name, string(token).ok()?))
}

fn literal_call(call: &FunctionCall) -> Result<(String, Vec<Value>)> {
    let (name, arguments) =
        direct_call(call).context("expected one direct call to a named function")?;
    let arguments = match arguments {
        FunctionArgs::Parentheses { arguments, .. } => arguments
            .iter()
            .map(|argument| value(argument, 0))
            .collect::<Result<Vec<_>>>()?,
        FunctionArgs::String(string_token) => vec![Value::String(string(string_token)?)],
        _ => bail!("unsupported literal function arguments"),
    };
    Ok((name.to_owned(), arguments))
}

fn parse(source: &str, calls: bool) -> Result<Ast> {
    ensure!(
        source.len() <= MAX_SOURCE_BYTES,
        "Lua source exceeds the byte limit"
    );
    ensure!(
        !source.contains('\0'),
        "Lua source contains an embedded NUL"
    );
    let source = normalize_line_endings(source);
    // Bound nesting before full_moon builds its recursive AST. Rejecting operators
    // also prevents long unary/binary chains from bypassing the nesting limit.
    let mut lexer = Lexer::new(&source, LuaVersion::lua51());
    let mut depth = 0_usize;
    let mut tokens = 0;
    let mut minus = false;
    let mut can_negate = true;
    while let Some(token) = lexer.consume() {
        let LexerResult::Ok(token) = token else {
            bail!("invalid Lua 5.1 syntax");
        };
        tokens += 1;
        ensure!(tokens <= MAX_TOKENS, "Lua source exceeds the token limit");
        let kind = token.token_type();
        ensure!(
            !minus || matches!(kind, TokenType::Number { .. }),
            "minus requires a literal number"
        );
        minus = matches!(
            kind,
            TokenType::Symbol {
                symbol: Symbol::Minus
            }
        );
        ensure!(!minus || can_negate, "only literal Lua data is supported");
        can_negate = matches!(
            kind,
            TokenType::Symbol {
                symbol: Symbol::Return
                    | Symbol::Equal
                    | Symbol::Comma
                    | Symbol::Semicolon
                    | Symbol::LeftBrace
                    | Symbol::LeftBracket
                    | Symbol::LeftParen
            }
        );
        match kind {
            TokenType::Symbol {
                symbol: Symbol::LeftBrace | Symbol::LeftBracket,
            } => {
                depth += 1;
                ensure!(depth <= MAX_NESTING, "Lua nesting exceeds the limit");
            }
            TokenType::Symbol {
                symbol: Symbol::LeftParen,
            } if calls => {
                depth += 1;
                ensure!(depth <= MAX_NESTING, "Lua nesting exceeds the limit");
            }
            TokenType::Symbol {
                symbol: Symbol::RightParen,
            } if calls => {
                depth = depth.checked_sub(1).context("unbalanced Lua call")?;
            }
            TokenType::Symbol {
                symbol: Symbol::RightBrace | Symbol::RightBracket,
            } => {
                depth = depth.checked_sub(1).context("unbalanced Lua table")?;
            }
            TokenType::Symbol {
                symbol:
                    Symbol::Return
                    | Symbol::True
                    | Symbol::False
                    | Symbol::Minus
                    | Symbol::Equal
                    | Symbol::Comma
                    | Symbol::Semicolon,
            }
            | TokenType::Identifier { .. }
            | TokenType::Number { .. }
            | TokenType::Eof => {}
            TokenType::StringLiteral {
                quote_type: StringLiteralQuoteType::Single | StringLiteralQuoteType::Double,
                ..
            } => {}
            _ => bail!("only literal Lua data is supported"),
        }
    }
    parse_script(&source)
}

fn returned_value(ast: &Ast) -> Result<Value> {
    ensure!(
        ast.nodes().stmts().next().is_none(),
        "expected one literal Lua return value"
    );
    let Some(LastStmt::Return(statement)) = ast.nodes().last_stmt() else {
        bail!("expected one literal Lua return value");
    };
    ensure!(
        statement.returns().len() == 1,
        "expected one literal Lua return value"
    );
    value(statement.returns().iter().next().unwrap(), 0)
}

fn value(expression: &Expression, depth: usize) -> Result<Value> {
    ensure!(depth <= MAX_NESTING, "Lua nesting exceeds the limit");
    match expression {
        Expression::String(token) => Ok(Value::String(string(token)?)),
        Expression::Number(token) => number(token, false),
        Expression::UnaryOperator {
            unop: UnOp::Minus(_),
            expression,
        } => {
            let Expression::Number(token) = expression.as_ref() else {
                bail!("minus requires a literal number");
            };
            number(token, true)
        }
        Expression::Symbol(token) => match token.token_type() {
            TokenType::Symbol {
                symbol: Symbol::True,
            } => Ok(Value::Bool(true)),
            TokenType::Symbol {
                symbol: Symbol::False,
            } => Ok(Value::Bool(false)),
            _ => bail!("unsupported Lua literal"),
        },
        Expression::TableConstructor(table) => {
            let mut object = Map::new();
            let mut array = BTreeMap::new();
            let mut implicit = 0_u64;
            for field in table.fields() {
                let (key, expression) = match field {
                    Field::NameKey { key, value, .. } => {
                        let TokenType::Identifier { identifier } = key.token_type() else {
                            bail!("expected a literal table key");
                        };
                        (Value::String(identifier.to_string()), value.as_ref())
                    }
                    Field::ExpressionKey {
                        key,
                        value: expression,
                        ..
                    } => {
                        let key = match key.as_ref() {
                            Expression::String(token) => Value::String(string(token)?),
                            Expression::Number(token) => number(token, false)?,
                            _ => bail!("table keys must be literal strings or positive integers"),
                        };
                        (key, expression.as_ref())
                    }
                    Field::NoKey(expression) => {
                        implicit += 1;
                        (Value::from(implicit), expression)
                    }
                    _ => bail!("unsupported Lua table field"),
                };
                let item = value(expression, depth + 1)?;
                if let Value::String(key) = key {
                    ensure!(array.is_empty(), "mixed Lua table keys");
                    ensure!(
                        object.insert(key, item).is_none(),
                        "duplicate Lua table key"
                    );
                } else {
                    ensure!(object.is_empty(), "mixed Lua table keys");
                    let index = key
                        .as_u64()
                        .filter(|index| *index > 0)
                        .context("array keys must be positive literal integers")?;
                    ensure!(
                        array.insert(index, item).is_none(),
                        "duplicate Lua table key"
                    );
                }
            }
            if array.is_empty() {
                Ok(Value::Object(object))
            } else {
                ensure!(
                    array.keys().copied().eq(1..=array.len() as u64),
                    "array keys must be consecutive from 1"
                );
                Ok(Value::Array(array.into_values().collect()))
            }
        }
        _ => bail!("only literal Lua values are supported"),
    }
}

fn number(token: &TokenReference, negative: bool) -> Result<Value> {
    let TokenType::Number { text } = token.token_type() else {
        bail!("expected a literal number");
    };
    let text = text.as_str();
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        let integer =
            i64::from_str_radix(hex, 16).context("unsupported hexadecimal Lua integer")?;
        ensure!(
            integer <= MAX_SAFE_INTEGER,
            "Lua integer exceeds the safe range"
        );
        return Ok(Value::from(if negative { -integer } else { integer }));
    }
    if !text.contains(['.', 'e', 'E']) {
        let integer: i64 = text.parse().context("unsupported Lua integer")?;
        ensure!(
            integer <= MAX_SAFE_INTEGER,
            "Lua integer exceeds the safe range"
        );
        return Ok(Value::from(if negative { -integer } else { integer }));
    }
    let float: f64 = text.parse().context("unsupported Lua number")?;
    Number::from_f64(if negative { -float } else { float })
        .map(Value::Number)
        .context("Lua number must be finite")
}

fn string(token: &TokenReference) -> Result<String> {
    String::from_utf8(string_bytes(token)?).context("Lua string must contain valid UTF-8")
}

fn string_bytes(token: &TokenReference) -> Result<Vec<u8>> {
    if let TokenType::StringLiteral {
        literal,
        quote_type: StringLiteralQuoteType::Brackets,
        ..
    } = token.token_type()
    {
        return Ok(literal
            .strip_prefix('\n')
            .unwrap_or(literal)
            .as_bytes()
            .to_vec());
    }
    let TokenType::StringLiteral {
        literal,
        quote_type: StringLiteralQuoteType::Single | StringLiteralQuoteType::Double,
        ..
    } = token.token_type()
    else {
        bail!("expected a quoted Lua string");
    };
    let mut source = literal.as_bytes().iter().copied().peekable();
    let mut decoded = Vec::with_capacity(literal.len());
    while let Some(byte) = source.next() {
        if byte != b'\\' {
            decoded.push(byte);
            continue;
        }
        let escape = source.next().context("incomplete Lua string escape")?;
        match escape {
            b'0'..=b'9' => {
                let mut number = u16::from(escape - b'0');
                for _ in 0..2 {
                    if let Some(digit) = source.next_if(u8::is_ascii_digit) {
                        number = number * 10 + u16::from(digit - b'0');
                    } else {
                        break;
                    }
                }
                decoded.push(u8::try_from(number).context("decimal Lua escape exceeds one byte")?);
            }
            b'\n' | b'\r' => {
                source.next_if(|byte| *byte == if escape == b'\n' { b'\r' } else { b'\n' });
                decoded.push(b'\n');
            }
            b'a' => decoded.push(7),
            b'b' => decoded.push(8),
            b'f' => decoded.push(12),
            b'n' => decoded.push(b'\n'),
            b'r' => decoded.push(b'\r'),
            b't' => decoded.push(b'\t'),
            b'v' => decoded.push(11),
            b'\\' | b'\'' | b'"' => decoded.push(escape),
            _ => bail!("unsupported Lua string escape"),
        }
    }
    Ok(decoded)
}

/// Parse Lua 5.1 without evaluating it, checking depth before building its recursive AST.
pub(crate) fn parse_script(source: &str) -> Result<Ast> {
    ensure!(
        source.len() <= MAX_SOURCE_BYTES,
        "Lua source exceeds the byte limit"
    );
    ensure!(
        !source.contains('\0'),
        "Lua source contains an embedded NUL"
    );
    let source = normalize_line_endings(source);
    check_script_depth(&source)?;
    let ast = full_moon::parse_fallible(&source, LuaVersion::lua51())
        .into_result()
        .map_err(|_| anyhow::anyhow!("invalid Lua 5.1 syntax"))?;
    ensure!(
        ast.to_string() == source,
        "Lua parser did not consume the complete source"
    );
    Ok(ast)
}

struct ScriptScope {
    opening: Option<Symbol>,
    nesting: usize,
    operators: usize,
    nested_depth: usize,
    max_depth: usize,
}

impl ScriptScope {
    fn new(opening: Option<Symbol>, can_end_expression: bool) -> Self {
        // Call arguments and blocks need more parser stack than grouping.
        let nesting = match opening {
            Some(Symbol::Do | Symbol::Then | Symbol::Function | Symbol::Repeat) => 4,
            Some(Symbol::LeftParen | Symbol::LeftBrace) if can_end_expression => 2,
            _ => 1,
        };
        Self {
            opening,
            nesting,
            operators: 0,
            nested_depth: 0,
            max_depth: 0,
        }
    }

    fn finish_expression(&mut self) {
        self.max_depth = self.max_depth.max(self.operators + self.nested_depth);
        self.operators = 0;
        self.nested_depth = 0;
    }
}

fn check_script_depth(source: &str) -> Result<()> {
    let mut lexer = Lexer::new(source, LuaVersion::lua51());
    let mut scopes = vec![ScriptScope::new(None, false)];
    let mut can_end_expression = false;
    let mut tokens = 0_usize;
    while let Some(token) = lexer.consume() {
        let LexerResult::Ok(token) = token else {
            bail!("invalid Lua 5.1 syntax");
        };
        tokens += 1;
        ensure!(tokens <= MAX_TOKENS, "Lua source exceeds the token limit");
        let kind = token.token_type();
        // These tokens after a complete expression start another Lua statement.
        if can_end_expression
            && matches!(
                kind,
                TokenType::Identifier { .. }
                    | TokenType::Symbol {
                        symbol: Symbol::Function
                    }
            )
        {
            scopes.last_mut().unwrap().finish_expression();
        }
        if let TokenType::Symbol { symbol } = kind {
            match symbol {
                Symbol::LeftBrace
                | Symbol::LeftBracket
                | Symbol::LeftParen
                | Symbol::Do
                | Symbol::Then
                | Symbol::Function
                | Symbol::Repeat => {
                    if matches!(symbol, Symbol::Do | Symbol::Then | Symbol::Repeat) {
                        scopes.last_mut().unwrap().finish_expression();
                    }
                    scopes.push(ScriptScope::new(Some(*symbol), can_end_expression));
                    ensure!(
                        scopes.len() <= MAX_NESTING + 1,
                        "Lua nesting exceeds the limit"
                    );
                }
                Symbol::RightBrace
                | Symbol::RightBracket
                | Symbol::RightParen
                | Symbol::End
                | Symbol::ElseIf
                | Symbol::Until => {
                    ensure!(scopes.len() > 1, "unbalanced Lua scope");
                    let mut scope = scopes.pop().unwrap();
                    ensure!(
                        matches!(
                            (scope.opening.unwrap(), symbol),
                            (Symbol::LeftBrace, Symbol::RightBrace)
                                | (Symbol::LeftBracket, Symbol::RightBracket)
                                | (Symbol::LeftParen, Symbol::RightParen)
                                | (Symbol::Do | Symbol::Then | Symbol::Function, Symbol::End)
                                | (Symbol::Then, Symbol::ElseIf)
                                | (Symbol::Repeat, Symbol::Until)
                        ),
                        "unbalanced Lua scope"
                    );
                    scope.finish_expression();
                    let parent = scopes.last_mut().unwrap();
                    parent.nested_depth = parent.nested_depth.max(scope.max_depth + scope.nesting);
                    ensure!(
                        parent.operators + parent.nested_depth <= MAX_NESTING,
                        "Lua expression exceeds the depth limit"
                    );
                    if matches!(symbol, Symbol::ElseIf | Symbol::Until) {
                        parent.finish_expression();
                    }
                }
                Symbol::Equal
                | Symbol::Comma
                | Symbol::Semicolon
                | Symbol::Local
                | Symbol::Return
                | Symbol::Break
                | Symbol::If
                | Symbol::While
                | Symbol::For
                | Symbol::Else => {
                    scopes.last_mut().unwrap().finish_expression();
                }
                _ if matches!(symbol, Symbol::Hash | Symbol::Not)
                    || BinOp::precedence_of_token(&token).is_some() =>
                {
                    let scope = scopes.last_mut().unwrap();
                    scope.operators += 1;
                    ensure!(
                        scope.operators + scope.nested_depth <= MAX_NESTING,
                        "Lua expression exceeds the depth limit"
                    );
                }
                _ => {}
            }
        }
        can_end_expression = matches!(
            kind,
            TokenType::Identifier { .. }
                | TokenType::Number { .. }
                | TokenType::StringLiteral { .. }
                | TokenType::Symbol {
                    symbol: Symbol::RightBrace
                        | Symbol::RightBracket
                        | Symbol::RightParen
                        | Symbol::End
                        | Symbol::True
                        | Symbol::False
                        | Symbol::Nil
                        | Symbol::Ellipsis
                }
        );
    }
    ensure!(scopes.len() == 1, "unclosed Lua scope");
    Ok(())
}

/// Render a finite JSON value as literal Lua data; null has no supported mapping.
pub fn render_literal(value: &Value) -> Result<String> {
    let mut output = String::new();
    render(value, &mut output, 0)?;
    // Keep rendered output within the same grammar and resource limits as input.
    parse_literal(&output)?;
    Ok(output)
}

fn render(value: &Value, output: &mut String, depth: usize) -> Result<()> {
    ensure!(depth <= MAX_NESTING, "Lua nesting exceeds the limit");
    match value {
        Value::Null => bail!("null cannot be represented as literal Lua data"),
        Value::Bool(boolean) => output.push_str(if *boolean { "true" } else { "false" }),
        Value::Number(number) => {
            if let Some(integer) = number.as_i64() {
                ensure!(
                    (-MAX_SAFE_INTEGER..=MAX_SAFE_INTEGER).contains(&integer),
                    "Lua integer exceeds the safe range"
                );
            } else if let Some(integer) = number.as_u64() {
                ensure!(
                    integer <= MAX_SAFE_INTEGER as u64,
                    "Lua integer exceeds the safe range"
                );
            }
            write!(output, "{number}")?;
        }
        Value::String(string) => render_string(string, output)?,
        Value::Array(array) => {
            output.push('{');
            for (index, item) in array.iter().enumerate() {
                if index > 0 {
                    output.push(',');
                }
                render(item, output, depth + 1)?;
            }
            output.push('}');
        }
        Value::Object(object) => {
            output.push('{');
            for (index, (key, item)) in object.iter().enumerate() {
                if index > 0 {
                    output.push(',');
                }
                output.push('[');
                render_string(key, output)?;
                output.push_str("]=");
                render(item, output, depth + 1)?;
            }
            output.push('}');
        }
    }
    ensure!(
        output.len() <= MAX_SOURCE_BYTES - 7,
        "Lua output exceeds the byte limit"
    );
    Ok(())
}

fn render_string(string: &str, output: &mut String) -> Result<()> {
    ensure!(
        string.len() <= MAX_SOURCE_BYTES,
        "Lua string exceeds the byte limit"
    );
    output.push('"');
    for character in string.chars() {
        match character {
            '"' => output.push_str("\\\""),
            '\\' => output.push_str("\\\\"),
            character if character.is_control() => {
                let mut buffer = [0; 4];
                for byte in character.encode_utf8(&mut buffer).as_bytes() {
                    write!(output, "\\{byte:03}")?;
                }
            }
            character => output.push(character),
        }
        ensure!(
            output.len() <= MAX_SOURCE_BYTES - 7,
            "Lua output exceeds the byte limit"
        );
    }
    output.push('"');
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn numeric_forms_and_empty_tables_keep_their_documented_types() {
        for value in [json!(1.25), json!(-0.0), json!(1.0), json!(1e100)] {
            let parsed = parse_literal(&render_literal(&value).unwrap()).unwrap();
            assert_eq!(parsed, value);
            assert!(parsed.is_f64());
        }
        assert_eq!(parse_literal("{}").unwrap(), json!({}));
        assert_eq!(
            parse_literal("{[2]='two', [1]='one'}").unwrap(),
            json!(["one", "two"])
        );
        assert_eq!(parse_literal("-0XfF").unwrap(), json!(-255));
        assert_eq!(parse_literal(".5").unwrap(), json!(0.5));
    }

    #[test]
    fn escapes_match_lua_51_bytes() {
        assert_eq!(
            parse_literal(r#"'\a\b\f\n\r\t\v\\\'\"'"#).unwrap(),
            json!("\u{7}\u{8}\u{c}\n\r\t\u{b}\\'\"")
        );
        assert_eq!(
            parse_literal(r#"'\231\142\169\229\174\182\000\12\0499'"#).unwrap(),
            json!("玩家\0\u{c}19")
        );
        for newline in ["\n", "\r", "\r\n", "\n\r"] {
            assert_eq!(
                parse_literal(&format!("'left\\{newline}right'")).unwrap(),
                json!("left\nright")
            );
        }
        for code in (0..=31).chain(127..=159) {
            let value = Value::String(char::from_u32(code).unwrap().to_string());
            assert_eq!(
                parse_literal(&render_literal(&value).unwrap()).unwrap(),
                value
            );
        }
    }

    #[test]
    fn executable_ambiguous_or_lossy_data_is_rejected() {
        for source in [
            "require('untrusted')",
            "{value=string.char(10)}",
            "{a=other}",
            "{['same']=1,same=2}",
            r#"{same=1,['\115ame']=2}"#,
            "{[1]='one',[3]='three'}",
            "{[1]='one',name='two'}",
            "{name='two',[1]='one'}",
            "{[1]=1,2}",
            "{[0]=1}",
            "{[-1]=1}",
            "{[1.0]=1}",
            "{[true]=1}",
            "{[name]=1}",
            "nil",
            "{value=nil}",
            "[[long string]]",
            r#"'\256'"#,
            r#"'\255'"#,
            r#"'\128'"#,
            r#"'\x41'"#,
            r#"'\q'"#,
            "'value'; return 'injected'",
            "1,2",
            "9007199254740992",
            "-9007199254740992",
            "0x20000000000000",
            "1e999",
            "-1e999",
            "0x1p2",
            "1+2",
            "- - 1",
            "(1)",
            "'embedded\0nul'",
        ] {
            assert!(parse_literal(source).is_err(), "accepted: {source:?}");
        }
        for value in [
            Value::Null,
            json!({"bad": null}),
            json!(9007199254740992_i64),
            json!(u64::MAX),
        ] {
            assert!(render_literal(&value).is_err());
        }
    }

    #[test]
    fn configuration_and_snapshot_headers_are_strict() {
        assert_eq!(
            parse_return_table(" \nKLEI     1 return {name='房间'}\0\n").unwrap(),
            json!({"name": "房间"})
        );
        assert_eq!(parse_return_table("-- empty").unwrap(), json!({}));
        assert_eq!(
            parse_return_table("--[=[ { return arbitrary text } ]=]\nreturn {clock={cycles=2}}")
                .unwrap(),
            json!({"clock": {"cycles": 2}})
        );
        for source in [
            "KLEI 2 return {}",
            "KLEI1 return {}",
            "KLEI 1return {}",
            "KLEI 1 -- empty",
            "return {}\0\0",
            "return {}\0;return {}",
            "return {1}",
            "value={};return value",
            "return",
        ] {
            assert!(parse_return_table(source).is_err(), "accepted: {source:?}");
        }
    }

    #[test]
    fn script_depth_is_bounded_per_expression_across_nested_scopes() {
        for expression in [
            format!("{}1{}", "(".repeat(1000), ")".repeat(1000)),
            format!("{}1", "not ".repeat(1000)),
            format!("1{}", "+1".repeat(1000)),
            format!("1{}", "^1".repeat(1000)),
            format!("'x'{}", "..'x'".repeat(1000)),
            format!("{}1", "function() return ".repeat(1000)),
            format!("{}1{}", "function() return ".repeat(32), " end".repeat(32)),
            format!(
                "1{}",
                "+(function() local x = 1 return x end)()".repeat(1000)
            ),
            format!("{}1{}", "1+(".repeat(40), ")".repeat(40)),
        ] {
            let source = format!("local value = {expression}");
            assert!(parse_script(&source).is_err());
            assert!(crate::annotations::parse_modutil(&source, "modutil").is_err());
            assert!(
                crate::annotations::parse_component(&source, "widget", "Widget", "components")
                    .is_err()
            );
        }
        for (opening, closing) in [
            ("do ", " end"),
            ("if true then ", " end"),
            ("repeat ", " until true"),
        ] {
            assert!(
                parse_script(&format!("{}f(){}", opening.repeat(32), closing.repeat(32))).is_err()
            );
        }
        parse_script(&format!(
            "local value = {}1{}",
            "function() return ".repeat(15),
            " end".repeat(15)
        ))
        .unwrap();
        let statements = "local n = 1 + 2\nvalue = n - 1\nprint(n) print(n)\n".repeat(1000);
        parse_script(&statements).unwrap();
        parse_script(&format!("function f() {statements} end")).unwrap();
        parse_script(&"function f() return 1 + 2 end\n".repeat(1000)).unwrap();
        parse_script(&format!(
            "return {}nil",
            "(a and b() and c and d) or ".repeat(20)
        ))
        .unwrap();
        parse_script(&format!("local values = {{{}}}", "(1+2),".repeat(1000))).unwrap();
        parse_script("if a then f() elseif b then g() else h() end\nwhile a do break end\nrepeat f() until a\nfor x=1,3 do f(x) end").unwrap();
        parse_script(&format!(
            "--{}\nlocal s = [[{}]]",
            "(".repeat(1000),
            "not ".repeat(1000)
        ))
        .unwrap();
    }

    #[test]
    fn nested_call_arguments_are_bounded_on_a_small_stack() {
        std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(|| {
                for (opening, closing) in [
                    ("f(", ")"),
                    ("f{", "}"),
                    ("object:method(", ")"),
                    ("object:method{", "}"),
                ] {
                    for depth in [33, 44, 56] {
                        let expression =
                            format!("{}1{}", opening.repeat(depth), closing.repeat(depth));
                        assert!(check_script_depth(&expression).is_err(), "{expression}");
                        assert!(literal_calls(&expression).is_err());
                        let source = format!("local value = {expression}");
                        assert!(parse_script(&source).is_err());
                        assert!(crate::mods::scan_setup(&source).is_err());
                        assert!(crate::annotations::parse_modutil(&source, "modutil").is_err());
                        assert!(
                            crate::annotations::parse_component(
                                &source,
                                "widget",
                                "Widget",
                                "components"
                            )
                            .is_err()
                        );
                    }
                    let source = format!(
                        "local value = {}1{}",
                        opening.repeat(32),
                        closing.repeat(32)
                    );
                    crate::annotations::parse_component(&source, "widget", "Widget", "components")
                        .unwrap();
                }
                for (opening, closing) in [("(", ")"), ("{", "}"), ("value[", "]")] {
                    parse_script(&format!(
                        "local value = {}1{}",
                        opening.repeat(64),
                        closing.repeat(64)
                    ))
                    .unwrap();
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }

    #[test]
    fn bounds_apply_before_recursive_parsing_and_during_rendering() {
        let nested = format!(
            "{}0{}",
            "{".repeat(MAX_NESTING + 1),
            "}".repeat(MAX_NESTING + 1)
        );
        assert!(parse_literal(&nested).is_err());
        assert!(parse_literal(&format!("'{}'", "x".repeat(MAX_SOURCE_BYTES))).is_err());
        assert!(parse_return_table(&" ".repeat(MAX_SOURCE_BYTES + 1)).is_err());
        assert!(parse_literal(&format!("{{{}}}", "1,".repeat(MAX_TOKENS))).is_err());
        assert!(parse_literal(&format!("{}1", "- ".repeat(MAX_TOKENS))).is_err());
        assert!(parse_literal(&format!("1{}", "-1".repeat(MAX_TOKENS))).is_err());
        let mut nested = json!(0);
        for _ in 0..MAX_NESTING + 1 {
            nested = json!([nested]);
        }
        assert!(render_literal(&nested).is_err());
        assert!(render_literal(&json!("\0".repeat(MAX_SOURCE_BYTES / 2))).is_err());
    }
}
