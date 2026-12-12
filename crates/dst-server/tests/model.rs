use dst_server::runtime::host::HostOperation;
use dst_server::runtime::model::{
    Countdown, CountdownParameter, EntityRef, Envelope, ErrorCode, MAX_SAFE_INTEGER, Request,
    Scope, SessionIdentity, Target, describe,
};
use serde_json::{Value, json};

fn call(
    target: Target,
    method: &str,
    arguments: Value,
) -> dst_server::runtime::model::Result<Envelope> {
    Envelope::from_json(
        &serde_json::to_vec(&json!({
            "target": target, "request": { "method": method, "arguments": arguments }
        }))
        .unwrap(),
    )
}

#[test]
fn configuration_field_edits_validate_scope_and_paths() {
    let host_edit = |mut arguments: Value| {
        arguments["operation"] = json!("edit");
        serde_json::from_value::<HostOperation>(arguments)
            .unwrap()
            .validate()
    };
    for arguments in [
        json!({}),
        json!({"changes":[["",2]]}),
        json!({"changes":[["/number",2]]}),
        json!({"changes":[["/policy/timezone","UTC"],["/cluster",{"whitelist":null}]]}),
        json!({"changes":[["/cluster/adminlist/0",null]]}),
        json!({"changes":[["/cluster/settings/~2",null]]}),
        json!({"unset":["cluster/settings/max_players"]}),
        json!({"unset":["/cluster/blocklist"]}),
        json!({"unset":["/policy/timezone","/cluster/settings/~"]}),
        json!({"unset":["/template/name"]}),
        json!({"unset":["/cluster_other"]}),
        json!({"unset":["/policy~1timezone"]}),
    ] {
        assert!(host_edit(arguments.clone()).is_err(), "{arguments}");
        assert!(call(Target::Room, "edit_configuration", arguments).is_err());
    }
    for arguments in [
        json!({"changes":[["/deployment/image","other"]]}),
        json!({"unset":["/template"]}),
    ] {
        host_edit(arguments.clone()).unwrap();
        let error = call(Target::Room, "edit_configuration", arguments).unwrap_err();
        assert_eq!(error.details()["field"], "pointer");
        assert!(error.message.contains("inactive room service"));
    }
    let arguments = json!({
        "changes":[["/policy/schedule/-",{"start":"01:00","end":"08:00"}],["/cluster/seed",1]],
        "unset":["/cluster/shards/Master/mods/entries/a~1b~0c"]
    });
    host_edit(arguments.clone()).unwrap();
    assert!(call(Target::Room, "edit_configuration", arguments.clone()).is_ok());
    assert!(
        call(
            Target::Shard("Master".into()),
            "edit_configuration",
            arguments
        )
        .is_err()
    );
    let method = describe(Scope::Room)
        .into_iter()
        .find(|method| method.name == "edit_configuration")
        .unwrap();
    for name in ["changes", "unset"] {
        assert_eq!(method.arguments_schema["properties"][name]["type"], "array");
        assert_eq!(
            method.arguments_schema["properties"][name]["default"],
            json!([])
        );
    }
}

#[test]
fn configuration_requests_mask_secrets_in_public_output() {
    let configuration = json!({
        "token":"local-token",
        "settings":{"cluster_key":"shared-key","cluster_password":"room-password","cluster_name":null},
        "shards":{"Master":{"settings":{}, "world":null}}
    });
    let request = call(
        Target::Room,
        "configure",
        json!({"configuration":configuration}),
    )
    .unwrap()
    .request;
    let Request::Configure {
        configuration: data,
        ..
    } = &request
    else {
        panic!("expected configure")
    };
    assert_eq!(data.to_value(), configuration);
    let edits = Request::EditConfiguration {
        changes: vec![
            ("/cluster/token".into(), json!("local-token")),
            (
                "/cluster/settings".into(),
                configuration["settings"].clone(),
            ),
        ],
        unset: vec![],
    };
    for request in [request, edits] {
        let arguments = request.arguments().unwrap();
        assert_eq!(json!(request)["arguments"], arguments);
        for secret in ["local-token", "shared-key", "room-password"] {
            assert!(!arguments.to_string().contains(secret));
            assert!(!format!("{request:?}").contains(secret));
        }
    }
}

#[test]
fn configure_requires_a_valid_cluster_before_dispatch() {
    for configuration in [
        json!([]),
        json!({}),
        json!({"shards":{}}),
        json!({"shards":{"Master":{}}}),
        json!({"shards":{"Master":{"settings":[]}}}),
        json!({"shards":{"Master":{"settings":{}}},"unknown":true}),
        json!({"shards":{"Master":{"settings":{}}},"settings":{"max_players":0}}),
    ] {
        assert!(
            Request::from_arguments("configure", json!({"configuration":configuration})).is_err()
        );
    }
    let method = describe(Scope::Room)
        .into_iter()
        .find(|method| method.name == "configure")
        .unwrap();
    let schema = &method.arguments_schema["properties"]["configuration"];
    assert_eq!(schema["required"], json!(["shards"]));
    assert_eq!(schema["properties"]["shards"]["minProperties"], 1);
}

#[test]
fn set_policy_requires_an_object_and_validates_before_transport() {
    let request = call(Target::Room, "set_policy", json!({"policy":{}}))
        .unwrap()
        .request;
    assert_eq!(
        request,
        Request::SetPolicy {
            policy: Default::default()
        }
    );
    for arguments in [
        json!({}),
        json!({"policy":[]}),
        json!({"policy":{"unexpected":true}}),
        json!({"policy":{"schedule":[["23:00","01:00"]]}}),
        json!({"policy":{"schedule":[{"start":"12:00","end":"12:00"}]}}),
        json!({"policy":{"timezone":"Invalid/Zone"}}),
    ] {
        assert_eq!(
            call(Target::Room, "set_policy", arguments)
                .unwrap_err()
                .code,
            ErrorCode::Invalid
        );
    }
}

#[test]
fn account_and_vote_requests_validate_before_transport() {
    for method in ["kick", "ban", "unban", "is_blocked", "is_admin"] {
        assert!(
            call(
                Target::Shard("Master".into()),
                method,
                json!({"userid":"KU_A"})
            )
            .is_err()
        );
    }
    for arguments in [
        json!({"userid":"KU_A"}),
        json!({"userid":"KU_A","remove":false}),
        json!({"userid":"KU_A","enabled":1}),
    ] {
        assert!(call(Target::Room, "set_admin", arguments).is_err());
    }
    for field in ["command", "starter_userid", "target_userid"] {
        for invalid in [json!(""), json!("x\n"), json!("x".repeat(129)), json!(1)] {
            let mut arguments =
                json!({"command":"kick","starter_userid":"KU_A","target_userid":"KU_B"});
            arguments[field] = invalid;
            assert!(call(Target::Room, "start_vote", arguments).is_err());
        }
    }
    assert!(
        call(
            Target::Room,
            "start_vote",
            json!({"command":"rollback","starter_userid":"KU_A","target_userid":null})
        )
        .is_ok()
    );
}

#[test]
fn gentleman_shutdown_defaults_match_host_requests_and_discovery() {
    let method = "gentleman_shutdown";
    let message = "同志们，{remaining} 秒后关服维护啦 (｡･ω･)ﾉ";
    let envelope = call(Target::Room, method, json!({})).unwrap();
    assert_eq!(envelope.request, Request::gentleman_shutdown());
    let host: HostOperation = serde_json::from_value(json!({"operation":method})).unwrap();
    assert_eq!(
        json!(host),
        json!({"operation":method,"message":message,"interval":10.0,"delay":120.0})
    );
    assert_eq!(envelope.timeout().unwrap().as_secs(), 295);
    let description = envelope.request.metadata().description();
    assert!(description.mutation);
    assert_eq!(description.scopes, [Scope::Room]);
    assert_eq!(description.arguments_schema["required"], json!([]));
    let fields = &description.arguments_schema["properties"];
    assert_eq!(fields["message"]["default"], message);
    assert_eq!(fields["interval"]["default"], 10.0);
    assert_eq!(fields["delay"]["default"], 120.0);
    for delay in [0.0, 0.25, 300.0] {
        let request = call(Target::Room, method, json!({"delay":delay})).unwrap();
        assert_eq!(request.timeout().unwrap().as_secs_f64(), 175.0 + delay);
    }
}

#[test]
fn gentleman_shutdown_rejects_invalid_messages_and_durations_before_dispatch() {
    for arguments in [
        json!({"message":""}),
        json!({"message":" \n\t\u{3000}"}),
        json!({"message":"a\0b"}),
        json!({"message":"a".repeat(dst_server::runtime::model::MAX_SOURCE_BYTES + 1)}),
        json!({"message":"\\".repeat(2048)}),
        json!({"message":"closing","interval":0}),
        json!({"message":"closing","interval":f64::MIN_POSITIVE}),
        json!({"message":"closing","delay":-1}),
        json!({"message":"closing","delay":1e19}),
    ] {
        let error = call(Target::Room, "gentleman_shutdown", arguments).unwrap_err();
        assert_eq!(error.code, ErrorCode::Invalid);
    }
}

#[test]
fn gentleman_shutdown_checks_the_rendered_notice_before_dispatch() {
    let method = "gentleman_shutdown";
    for message in [
        "{unknown}".into(),
        "{remaining".into(),
        "{when}".repeat(200),
    ] {
        let error = call(Target::Room, method, json!({"message":message})).unwrap_err();
        assert_eq!(error.details()["field"], "message");
        let host: HostOperation = serde_json::from_value(json!({
            "operation": method, "message": message,
        }))
        .unwrap();
        assert!(host.validate().is_err());
    }
    // The encoded frame can shrink after rendering, too.
    for arguments in [
        json!({"message":"{when}".repeat(200), "delay":0}),
        json!({"message":"\\".repeat(1600) + &"{remaining}".repeat(100)}),
    ] {
        call(Target::Room, method, arguments).unwrap();
    }
}

#[test]
fn completion_wait_includes_requested_announcements_and_countdown() {
    let repeated = call(
        Target::Room,
        "announce",
        json!({"message":"notice","count":10,"interval":30}),
    )
    .unwrap();
    assert_eq!(repeated.timeout().unwrap().as_secs(), 120 + 270);
    for (method, base) in [("stop", 160), ("restart", 1140), ("update_mods", 7140)] {
        for (arguments, overhead) in [
            (json!({}), 70),
            (json!({"notice":null}), 0),
            (json!({"notice":{"template":"notice","delay":300}}), 310),
            (json!({"notice":{"template":"notice","delay":0}}), 10),
        ] {
            let request = call(Target::Room, method, arguments).unwrap();
            assert_eq!(
                request.timeout().unwrap().as_secs(),
                base + overhead,
                "{method}"
            );
            assert_eq!(
                request.request.completion_timeout().unwrap(),
                request.timeout().unwrap()
            );
            assert_eq!(
                request.request.metadata().default_timeout,
                (base + 70) as f64
            );
        }
    }
    let mut short_wait = repeated.clone();
    short_wait.timeout = Some(1.0);
    assert_eq!(short_wait.timeout().unwrap().as_secs(), 1);
    assert_eq!(
        short_wait.request.completion_timeout().unwrap().as_secs(),
        390
    );
    assert!(
        call(
            Target::Room,
            "announce",
            json!({"message":"notice","count":MAX_SAFE_INTEGER,"interval":1e18})
        )
        .is_err()
    );
}

#[test]
fn deadlines_must_fit_the_monotonic_clock_before_execution() {
    let seconds = 1e19;
    let duration = std::time::Duration::from_secs_f64(seconds);
    assert!(std::time::Instant::now().checked_add(duration).is_none());
    let mut request = call(Target::Room, "status", json!({})).unwrap();
    request.timeout = Some(seconds);
    assert!(request.validate().is_err());
    let notice = Countdown {
        template: "closing".into(),
        delay: seconds,
        interval: 30.0,
        parameters: Default::default(),
    };
    assert!(notice.validate().is_err());
    assert!(call(Target::Room, "stop", json!({"notice":notice})).is_err());
    for timeout in [seconds, f64::MIN_POSITIVE] {
        assert!(HostOperation::WaitReady { timeout }.validate().is_err());
    }
}

#[test]
fn cli_rejects_duplicate_configuration_keys_before_discarding_them() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().to_str().unwrap();
    let targets = directory.path().join("targets.json");
    std::fs::write(&targets, r#"{"Master":{},"Master":{}}"#).unwrap();
    let cases: &[&[&str]] = &[
        &[
            "config",
            "validate",
            "ClusterSettings",
            r#"{"max_players":1,"max_players":2}"#,
        ],
        &[
            "host",
            "--root",
            root,
            "edit",
            "--all",
            "--set",
            r#"/policy={"mod_auto_update":false,"mod_auto_update":true}"#,
        ],
        &[
            "probe-recovery",
            "--cluster",
            root,
            "--targets",
            targets.to_str().unwrap(),
        ],
    ];
    for arguments in cases {
        let result = std::process::Command::new(env!("CARGO_BIN_EXE_dst-server"))
            .args(*arguments)
            .output()
            .unwrap();
        let error = String::from_utf8_lossy(&result.stderr);
        assert!(!result.status.success(), "{arguments:?}");
        assert!(
            error.contains("invalid request JSON"),
            "{arguments:?}: {error}"
        );
    }
}

#[test]
fn public_contract_validates_scope_defaults_and_nullable_notices() {
    let start = call(Target::Room, "start", json!({})).unwrap();
    assert_eq!(start.timeout().unwrap().as_secs(), 900);
    assert_eq!(
        call(Target::Room, "save", json!({}))
            .unwrap()
            .timeout()
            .unwrap()
            .as_secs(),
        120
    );
    let shard_methods = describe(Scope::Shard);
    for method in ["start", "stop", "restart", "kill"] {
        assert!(!shard_methods.iter().any(|entry| entry.name == method));
        assert_eq!(
            call(Target::Shard("Master".into()), method, json!({}))
                .unwrap_err()
                .code,
            ErrorCode::Unsupported
        );
    }
    let default_stop = call(Target::Room, "stop", json!({})).unwrap();
    let Request::Stop {
        notice: Some(notice),
    } = default_stop.request
    else {
        panic!()
    };
    assert_eq!((notice.delay, notice.interval), (60.0, 30.0));
    let no_notice = call(Target::Room, "stop", json!({"notice": null})).unwrap();
    assert_eq!(no_notice.request, Request::Stop { notice: None });
    assert_eq!(
        call(Target::Shard("洞穴".into()), "save", json!({}))
            .unwrap_err()
            .code,
        ErrorCode::Unsupported
    );
    assert!(
        call(
            Target::Room,
            "give",
            json!({"userid":"local_player", "item":"twigs"})
        )
        .is_ok()
    );
    for invalid in ["drain", "activate", "typo"] {
        assert!(call(Target::Room, invalid, json!({})).is_err());
    }
    for shard in ["..", "mods", "../World", "World/Two", ""] {
        assert!(call(Target::Shard(shard.into()), "status", json!({})).is_err());
    }
    for duration in [
        f64::NAN,
        f64::INFINITY,
        -1.0,
        0.0,
        f64::MAX,
        f64::MIN_POSITIVE,
    ] {
        let mut value = start.clone();
        value.timeout = Some(duration);
        assert!(value.validate().is_err());
    }
}

#[test]
fn invalid_calls_fail_before_mutation_and_do_not_echo_inputs() {
    for (method, arguments) in [
        ("give", json!({"userid":"", "item":"twigs"})),
        ("give", json!({"userid":"p", "item":"twigs", "count":65})),
        ("give", json!({"userid":"p", "item":"twigs", "count":true})),
        (
            "remove",
            json!({"userid":"p", "item":"twigs", "count":MAX_SAFE_INTEGER+1}),
        ),
        ("set_vitals", json!({"userid":"p", "health":null})),
        ("set_vitals", json!({"userid":"p", "health":1.01})),
        ("ban", json!({"userid":"p", "seconds":0})),
        ("list_snapshots", json!({"limit":101})),
        ("rollback_to_day", json!({"day":0})),
        ("regenerate", json!({"expected_session_id":""})),
        ("start", json!({"unexpected":true})),
        (
            "give",
            json!({"userid":"p", "item":"twigs", "count":"sensitive-value"}),
        ),
    ] {
        let error = call(Target::Room, method, arguments).unwrap_err();
        assert_eq!(error.code, ErrorCode::Invalid, "{method}");
        assert!(!error.message.contains("sensitive-value"));
    }
    let valid = call(
        Target::Room,
        "set_vitals",
        json!({"userid":"p", "health":0.0, "temperature":-10.5}),
    )
    .unwrap();
    assert_eq!(valid.request.arguments().unwrap()["health"], 0.0);
    assert!(
        Envelope::new(
            Target::Room,
            Request::Teleport {
                userid: "p".into(),
                x: f64::NAN,
                y: 0.0,
                z: 0.0
            }
        )
        .is_err()
    );
    assert!(
        call(
            Target::Shard("World".into()),
            "evaluate",
            json!({"source":"x".repeat(4097)})
        )
        .is_err()
    );
    assert!(
        call(
            Target::Shard("World".into()),
            "evaluate",
            json!({"source":"print('世界')\nreturn 1"})
        )
        .is_ok()
    );

    for input in [
        r#"{"target":{"scope":"room"},"request":{"method":"start","method":"stop","arguments":{}}}"#,
        r#"{"target":{"scope":"room"},"request":{"method":"stop","arguments":{"notice":{"template":"{x}","parameters":{"x":1,"x":2}}}}}"#,
        r#"{"target":{"scope":"room"},"request":{"method":"start","arguments":{}},"timeout":NaN}"#,
        r#"{"target":{"scope":"room"},"request":{"method":"stop","arguments":{"notice":{"template":"{x}","parameters":{"x":1e999}}}}}"#,
    ] {
        assert!(Envelope::from_json(input.as_bytes()).is_err());
    }
}

#[test]
fn requests_require_objects_at_every_boundary() {
    for input in [
        json!([{"scope":"room"},{"method":"regenerate"}]),
        json!({"target":["shard","Master"],"request":{"method":"status"}}),
        json!({"target":{"scope":{"room":null}},"request":{"method":"status"}}),
        json!({"target":{"scope":"room"},"request":["regenerate"]}),
    ] {
        assert!(
            Envelope::from_json(&serde_json::to_vec(&input).unwrap()).is_err(),
            "{input}"
        );
    }
    for input in [
        json!({"operation":"call","request":["regenerate"]}),
        json!({"operation":"update_mods","notice":["abc",0,10,{}]}),
    ] {
        assert!(serde_json::from_value::<HostOperation>(input).is_err());
    }
}

#[test]
fn request_arguments_preserve_large_numbers_and_require_objects() {
    let seed = (1_u128 << 100) + 1;
    let changes = json!([[
        "/cluster/shards/Master/mods/entries/local/configuration_options/seed",
        seed
    ]]);
    let request =
        Request::from_arguments("edit_configuration", json!({"changes":changes})).unwrap();
    assert_eq!(
        request.arguments().unwrap(),
        json!({"changes":changes,"unset":[]})
    );
    let notice = json!({"template":"{seed}", "parameters":{"seed":seed}});
    let stop = call(Target::Room, "stop", json!({"notice":notice})).unwrap();
    assert_eq!(
        stop.request.arguments().unwrap()["notice"]["parameters"],
        notice["parameters"]
    );
    for arguments in [Value::Null, json!([]), json!({"unknown":1})] {
        assert!(
            Request::from_arguments("status", arguments)
                .unwrap_err()
                .is_data()
        );
    }
}

#[test]
fn registry_is_the_discovery_contract_for_every_method() {
    let mut seen = std::collections::HashSet::new();
    let room = describe(Scope::Room);
    let shard = describe(Scope::Shard);
    for method in dst_server::runtime::model::METHODS {
        assert!(seen.insert(method.name));
        let description = method.description();
        let mut arguments = serde_json::Map::new();
        for name in description.arguments_schema["required"].as_array().unwrap() {
            let name = name.as_str().unwrap();
            arguments.insert(
                name.into(),
                match name {
                    "userid" | "starter_userid" => json!("player"),
                    "command" => json!("rollback"),
                    "source" => json!("return 1"),
                    "message" => json!("hello"),
                    "configuration" => json!({"shards":{"Master":{"settings":{}}}}),
                    "policy" => json!({}),
                    "paused" | "enabled" => json!(true),
                    "session_id" | "shard_id" => json!("1"),
                    "item" => json!("twigs"),
                    "x" | "y" | "z" => json!(1.0),
                    _ => json!(1),
                },
            );
        }
        if let Some(alternatives) = description.arguments_schema["anyOf"].as_array() {
            let field = alternatives[0]["required"][0].as_str().unwrap();
            let value = match field {
                "changes" => json!([["/policy/mod_auto_update", false]]),
                "health" => json!(0.0),
                other => panic!("provide a valid discovery example for {other}"),
            };
            assert!(alternatives[0]["properties"].get(field).is_some());
            arguments.insert(field.into(), value);
        }
        let target = if method.scopes.contains(&Scope::Room) {
            Target::Room
        } else {
            Target::Shard("World".into())
        };
        let envelope = call(target, method.name, Value::Object(arguments)).unwrap();
        assert_eq!(envelope.request.method(), method.name);
        assert_eq!(
            room.contains(&description),
            method.scopes.contains(&Scope::Room)
        );
        assert_eq!(
            shard.contains(&description),
            method.scopes.contains(&Scope::Shard)
        );
        let serialized = serde_json::to_vec(&envelope).unwrap();
        assert_eq!(Envelope::from_json(&serialized).unwrap(), envelope);
    }
}

#[test]
fn countdown_templates_reject_execution_and_preserve_literal_braces() {
    let base = Countdown {
        template: "{{literal}} {remaining} {minutes} {when} {name}".into(),
        delay: 0.0,
        interval: 30.0,
        parameters: [("name".into(), CountdownParameter::Text("房间".into()))].into(),
    };
    assert!(base.validate().is_ok());
    for template in [
        "{name.attribute}",
        "{name[0]}",
        "{name!r}",
        "{name:02}",
        "{missing}",
        "{",
        "}",
    ] {
        let notice = Countdown {
            template: template.into(),
            ..base.clone()
        };
        let error = notice.validate().unwrap_err();
        assert_eq!(error.details()["field"], "notice.template");
        for remaining in [0.0, f64::NAN] {
            let failure =
                dst_server::runtime::policy::render_countdown(&notice, remaining).unwrap_err();
            assert_eq!(failure.downcast_ref(), Some(&error));
        }
    }
    assert!(
        Countdown {
            parameters: [("when".into(), CountdownParameter::Text("override".into()))].into(),
            ..base.clone()
        }
        .validate()
        .is_err()
    );
    assert!(
        Countdown {
            interval: 0.0,
            ..base
        }
        .validate()
        .is_err()
    );
}

#[test]
fn restarting_the_same_world_invalidates_entity_references() {
    let identity = SessionIdentity {
        session_id: "world".into(),
        process_id: "first-process".into(),
        generation: 0,
    };
    let entity = EntityRef {
        shard: "World".into(),
        identity: identity.clone(),
        guid: 123,
    };
    assert!(entity.validate_current("World", &identity).is_ok());
    let restarted = SessionIdentity {
        process_id: "next-process".into(),
        ..identity
    };
    assert_eq!(
        entity
            .validate_current("World", &restarted)
            .unwrap_err()
            .code,
        ErrorCode::StaleReference
    );
}
