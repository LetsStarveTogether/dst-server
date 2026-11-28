//! Read the static Lua 5.1 data subset used by DST configuration and metadata.

use std::{
    borrow::Cow,
    collections::{BTreeMap, HashSet},
    fmt::Write,
};

use anyhow::{Context, Result, bail, ensure};
use full_moon::{
    LuaVersion,
    ast::{
        Ast, BinOp, Call, Expression, Field, FunctionArgs, FunctionCall, LastStmt, Prefix, Stmt,
        Suffix, UnOp, Var,
    },
    node::Node,
    tokenizer::{
        Lexer, LexerResult, Position, StringLiteralQuoteType, Symbol, TokenReference, TokenType,
    },
};
use serde_json::{Map, Number, Value};

mod shard_index;
pub(crate) use shard_index::{shard_server_settings, shard_session_id};

pub const MAX_SOURCE_BYTES: usize = 1024 * 1024;
pub const MAX_NESTING: usize = 64;
pub const MAX_TOKENS: usize = 65_536;
pub const MAX_SAFE_INTEGER: i64 = (1_i64 << 53) - 1;

pub(crate) fn unsupported(message: &'static str) -> crate::Error {
    crate::Error::new(crate::ErrorCode::Unsupported, message)
}

/// Parse one literal; Lua's empty table is represented as a JSON object.
pub fn parse_literal(source: &str) -> Result<Value> {
    ensure!(
        source.len() <= MAX_SOURCE_BYTES - 7,
        "Lua source exceeds the byte limit"
    );
    returned_value(&parse(&format!("return {source}"), Grammar::Literal)?)
}

/// Read a returned object, an empty configuration, or KLEI 1 / 1D metadata.
/// A single terminal NUL is accepted for native snapshot metadata.
pub fn parse_return_table(source: &str) -> Result<Value> {
    let ast = parse_metadata(source, Grammar::Literal)?;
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

fn parse_metadata(source: &str, grammar: Grammar) -> Result<Ast> {
    ensure!(
        source.len() <= MAX_SOURCE_BYTES,
        "Lua source exceeds the byte limit"
    );
    let source = source.trim();
    let (encoding, payload) =
        crate::saves::klei::decode_bounded(source.as_bytes(), MAX_SOURCE_BYTES)?;
    let payload = std::str::from_utf8(&payload)
        .context("Lua metadata is not UTF-8")?
        .trim_end();
    let payload = payload.strip_suffix('\0').unwrap_or(payload).trim_end();
    let payload = payload.trim_start_matches([' ', '\t']);
    if source.starts_with("KLEI") {
        ensure!(
            encoding != crate::saves::KleiEncoding::Plain,
            "invalid KLEI header"
        );
        ensure!(
            payload.starts_with("return") || payload.starts_with("local"),
            "KLEI metadata requires a return table"
        );
    }
    parse(payload, grammar)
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
    let ast = parse(source, Grammar::LiteralCalls)?;
    let mut calls = Vec::new();
    for statement in ast.nodes().stmts() {
        let Stmt::FunctionCall(call) = statement else {
            bail!(unsupported("expected literal function calls"));
        };
        calls.push(literal_call(call)?);
    }
    if let Some(last) = ast.nodes().last_stmt() {
        let LastStmt::Return(statement) = last else {
            bail!(unsupported("expected literal function calls"));
        };
        for expression in statement.returns() {
            let Expression::FunctionCall(call) = unparenthesized(expression) else {
                bail!("expected a returned literal function call");
            };
            calls.push(literal_call(call)?);
        }
    }
    Ok(calls)
}

pub(crate) fn identifier(token: &TokenReference) -> &str {
    match token.token_type() {
        TokenType::Identifier { identifier } => identifier.as_str(),
        _ => "arg",
    }
}

pub(crate) fn prefix_name(prefix: &Prefix) -> Option<&str> {
    match prefix {
        Prefix::Name(name) => Some(identifier(name)),
        Prefix::Expression(expression) => match unparenthesized(expression) {
            Expression::Var(Var::Name(name)) => Some(identifier(name)),
            _ => None,
        },
        _ => None,
    }
}

fn direct_call(call: &FunctionCall) -> Result<Option<(&str, &FunctionArgs)>> {
    let mut suffixes = call.suffixes();
    let (Some(Suffix::Call(Call::AnonymousCall(args))), None) = (suffixes.next(), suffixes.next())
    else {
        return Ok(None);
    };
    // Lua 5.1 treats a newline before the argument list's '(' as ambiguous.
    if matches!(args.as_ref(), FunctionArgs::Parentheses { .. }) {
        ensure!(
            call.prefix().end_position().map(Position::line)
                == args.start_position().map(Position::line),
            "ambiguous Lua 5.1 function call"
        );
    }
    Ok(prefix_name(call.prefix()).map(|name| (name, args.as_ref())))
}

pub(crate) fn unparenthesized(mut value: &Expression) -> &Expression {
    while let Expression::Parentheses { expression, .. } = value {
        value = expression;
    }
    value
}

fn string_argument(arguments: &FunctionArgs) -> Option<String> {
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
    string(token).ok()
}

/// Only direct calls to globals that haven't been rebound in the top-level block.
pub(crate) fn top_level_string_calls<'a>(
    ast: &'a Ast,
    include_return: bool,
) -> Result<Vec<(&'a str, String)>> {
    let mut calls = Vec::new();
    let mut shadowed = HashSet::new();
    let mut collect = |call: &'a FunctionCall, shadowed: &HashSet<&str>| -> Result<()> {
        if let Some((name, args)) = direct_call(call)?
            && !shadowed.contains(name)
            && let Some(value) = string_argument(args)
        {
            calls.push((name, value));
        }
        Ok(())
    };
    for statement in ast.nodes().stmts() {
        match statement {
            Stmt::FunctionCall(call) => collect(call, &shadowed)?,
            Stmt::LocalAssignment(local) => shadowed.extend(local.names().iter().map(identifier)),
            Stmt::LocalFunction(function) => {
                shadowed.insert(identifier(function.name()));
            }
            Stmt::FunctionDeclaration(function) => {
                let name = function.name();
                if name.method_name().is_none() && name.names().len() == 1 {
                    shadowed.extend(name.names().iter().map(identifier));
                }
            }
            Stmt::Assignment(assignment) => {
                for variable in assignment.variables() {
                    if let Var::Name(name) = variable {
                        shadowed.insert(identifier(name));
                    }
                }
            }
            _ => {}
        }
    }
    if include_return && let Some(LastStmt::Return(statement)) = ast.nodes().last_stmt() {
        for expression in statement.returns() {
            if let Expression::FunctionCall(call) = unparenthesized(expression) {
                collect(call, &shadowed)?;
            }
        }
    }
    Ok(calls)
}

fn literal_call(call: &FunctionCall) -> Result<(String, Vec<Value>)> {
    let (name, arguments) =
        direct_call(call)?.context(unsupported("expected one direct call to a named function"))?;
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

fn returned_value(ast: &Ast) -> Result<Value> {
    ensure!(
        ast.nodes().stmts().next().is_none(),
        unsupported("expected one literal Lua return value")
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
                            Expression::Var(_) => {
                                bail!(unsupported("expected a literal table key"))
                            }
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
        _ => bail!(unsupported("only literal Lua values are supported")),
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
    parse(source, Grammar::Script)
}

enum Grammar {
    Script,
    Literal,
    LiteralCalls,
}

impl Grammar {
    fn unsupported_token(
        &self,
        kind: &TokenType,
        can_end_expression: bool,
        after_minus: bool,
    ) -> Option<&'static str> {
        use Symbol::*;

        if matches!(self, Self::Script) {
            return None;
        }
        if after_minus && !matches!(kind, TokenType::Number { .. }) {
            return Some("minus requires a literal number");
        }
        match kind {
            TokenType::Symbol { symbol: Minus } if !can_end_expression => None,
            TokenType::Symbol {
                symbol: LeftParen | RightParen,
            } if matches!(self, Self::LiteralCalls) => None,
            TokenType::Symbol {
                symbol:
                    LeftBrace | RightBrace | LeftBracket | RightBracket | Return | True | False | Nil
                    | Equal | Comma | Semicolon,
            }
            | TokenType::Identifier { .. }
            | TokenType::Number { .. }
            | TokenType::StringLiteral {
                quote_type: StringLiteralQuoteType::Single | StringLiteralQuoteType::Double,
                ..
            }
            | TokenType::Eof => None,
            _ => Some("only literal Lua data is supported"),
        }
    }
}

fn parse(source: &str, grammar: Grammar) -> Result<Ast> {
    ensure!(
        source.len() <= MAX_SOURCE_BYTES,
        "Lua source exceeds the byte limit"
    );
    ensure!(
        !source.contains('\0'),
        "Lua source contains an embedded NUL"
    );
    let source = normalize_line_endings(source);
    let non_literal = check_tokens(&source, grammar)?;
    let ast = full_moon::parse_fallible(&source, LuaVersion::lua51())
        .into_result()
        .map_err(|_| anyhow::anyhow!("invalid Lua 5.1 syntax"))?;
    ensure!(
        ast.to_string() == source,
        "Lua parser did not consume the complete source"
    );
    // Only valid Lua outside the static subset can use the official engine.
    if let Some(reason) = non_literal {
        bail!(unsupported(reason));
    }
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

fn check_tokens(source: &str, grammar: Grammar) -> Result<Option<&'static str>> {
    let mut lexer = Lexer::new(source, LuaVersion::lua51());
    let mut scopes = vec![ScriptScope::new(None, false)];
    let mut can_end_expression = false;
    let mut after_minus = false;
    let mut non_literal = None;
    let mut tokens = 0_usize;
    while let Some(token) = lexer.consume() {
        let LexerResult::Ok(token) = token else {
            bail!("invalid Lua 5.1 syntax");
        };
        tokens += 1;
        ensure!(tokens <= MAX_TOKENS, "Lua source exceeds the token limit");
        let kind = token.token_type();
        non_literal = non_literal
            .or_else(|| grammar.unsupported_token(kind, can_end_expression, after_minus));
        after_minus = token.is_symbol(Symbol::Minus);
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
    Ok(non_literal)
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

pub(crate) fn render_string(string: &str, output: &mut String) -> Result<()> {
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
            output.len() <= MAX_SOURCE_BYTES,
            "Lua output exceeds the byte limit"
        );
    }
    output.push('"');
    Ok(())
}

#[cfg(test)]
mod tests;
