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
fn literal_calls_accept_quoted_data_but_reject_dynamic_arguments() {
    assert_eq!(
        literal_calls("f(-1, 'left\\\r\nright', {x=-2})").unwrap(),
        [(
            "f".to_owned(),
            vec![json!(-1), json!("left\nright"), json!({"x": -2})]
        )]
    );
    for source in [
        "f([[text]])",
        "f(1-2)",
        "f(- -1)",
        "f(-(1))",
        "f(nil)",
        "local x = 1; f(x)",
        "f(1); return 2",
    ] {
        parse_script(source).unwrap();
        assert!(literal_calls(source).is_err(), "{source}");
    }
    assert!(literal_calls("f('text')\0").is_err());
    assert!(parse_script("f('text')\0").is_err());
}

#[test]
fn mod_calls_follow_lua_51_line_break_rules() {
    for source in [
        "ServerModSetup\n('42')",
        "return (ServerModSetup) --[[a\r\nb]] ('42')",
    ] {
        assert!(crate::mods::scan_setup(source).is_err(), "{source:?}");
        assert!(literal_calls(source).is_err(), "{source:?}");
    }
    let source = "ServerModSetup\n'41'; return ((ServerModSetup)(\n'42'\n))";
    let setup = crate::mods::scan_setup(source).unwrap();
    assert_eq!(setup.items, [41, 42].into());
    assert_eq!(literal_calls(source).unwrap().len(), 2);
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
            crate::annotations::parse_component(&source, "widget", "Widget", "components").is_err()
        );
    }
    for (opening, closing) in [
        ("do ", " end"),
        ("if true then ", " end"),
        ("repeat ", " until true"),
    ] {
        assert!(parse_script(&format!("{}f(){}", opening.repeat(32), closing.repeat(32))).is_err());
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
                    let expression = format!("{}1{}", opening.repeat(depth), closing.repeat(depth));
                    assert!(
                        check_tokens(&expression, Grammar::Script).is_err(),
                        "{expression}"
                    );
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
                let source = |depth| {
                    format!(
                        "local value = {}1{}",
                        opening.repeat(depth),
                        closing.repeat(depth)
                    )
                };
                // Full Moon counts the innermost expression (`1`) toward its recursion limit.
                parse_script(&source(MAX_NESTING - 1)).unwrap();
                assert!(parse_script(&source(MAX_NESTING)).is_err());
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
