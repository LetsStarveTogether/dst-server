use super::*;

const UID: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";

fn meal() -> Value {
    json!({
        "event_name":"dst.player.ate", "observed_timestamp_ns":0,
        "attributes":{
            "log.record.uid":UID, "dst.cluster.name":"001", "dst.shard.name":"Forest",
            "dst.game.attempt.id":UID, "dst.runtime.generation":0, "dst.event.sequence":1,
            "dst.tick":0, "dst.monotonic_ms":0
        },
        "body":{"player":{"guid":1, "userid":"KU_eater", "prefab":"wilson"}, "feeder":null, "food":"carrot"}
    })
}

#[test]
fn duplicate_json_members_cannot_change_a_journal_observation() {
    let canonical = format!("{PREFIX}{}", meal());
    for (key, duplicate) in [
        (
            r#""event_name":"#,
            r#""event_name":"dst.player.unknown","event_name":"#,
        ),
        (
            r#""log.record.uid":"#,
            r#""log.record.uid":"invalid","log.record.uid":"#,
        ),
        (r#""userid":"#, r#""user\u0069d":"other","userid":"#),
    ] {
        let ambiguous = canonical.replacen(key, duplicate, 1);
        assert!(matches!(
            decode_message(&ambiguous, &Default::default(), false),
            Err(Rejection::InvalidEnvelope)
        ));
    }
}

#[test]
fn optional_log_headers_are_checked_when_present() {
    let decode = |log| decode_record(log, &EventFilter::default(), false);
    let basic = decode(meal()).unwrap().unwrap();
    assert!(basic.severity_text.is_none() && basic.trace.is_none());
    let mut log = meal();
    log["severity_text"] = json!("info");
    log["trace_id"] = json!("a".repeat(32));
    log["span_id"] = json!("b".repeat(16));
    log["trace_flags"] = json!(1);
    log["resource"] = json!({});
    assert_eq!(decode(log.clone()).unwrap().unwrap().into_record(), log);
    for (field, value) in [
        ("trace_id", json!("0".repeat(32))),
        ("span_id", json!("not-hex")),
        ("span_id", json!("42")),
        ("trace_flags", json!(256)),
        ("severity_text", json!("verbose")),
        ("severity_text", Value::Null),
    ] {
        let mut broken = log.clone();
        broken[field] = value;
        assert!(
            matches!(decode(broken), Err(Rejection::InvalidEnvelope)),
            "{field}"
        );
    }
    log.as_object_mut().unwrap().remove("trace_flags");
    assert!(matches!(decode(log), Err(Rejection::InvalidEnvelope)));
}

#[test]
fn gameplay_preserves_absent_and_null_attributes_and_checks_their_types() {
    let filter = EventFilter::default();
    for fields in [
        json!({}),
        json!({"dst.session.id":null, "dst.world.cycle":null}),
        json!({"dst.session.id":"S1", "dst.world.cycle":0}),
    ] {
        let mut log = meal();
        log["attributes"]
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        let observation = decode_record(log.clone(), &filter, false).unwrap().unwrap();
        let output = json!(observation);
        assert_eq!(observation.into_record()["attributes"], log["attributes"]);
        assert_eq!(output["attributes"], log["attributes"]);
        assert_eq!(output["kind"], "gameplay");
        assert_eq!(
            output["event"],
            json!({
                "event":"dst.player.ate", "nonce":UID, "generation":0,
                "session_id":fields["dst.session.id"], "cycle":fields["dst.world.cycle"],
                "seq":1, "tick":0, "monotonic_ms":0, "data":log["body"]
            })
        );
    }
    let other = EventFilter {
        shards: BTreeSet::from(["Caves".into()]),
        ..Default::default()
    };
    for (key, value) in [
        ("dst.session.id", json!(1)),
        ("dst.world.cycle", json!("0")),
    ] {
        let mut log = meal();
        log["attributes"][key] = value;
        assert!(matches!(
            decode_record(log, &other, false),
            Err(Rejection::InvalidGameplay)
        ));
    }
}

#[test]
fn gameplay_requires_identity_and_clocks_even_when_filtered_out() {
    let filter = EventFilter::default();
    assert!(decode_record(meal(), &filter, true).unwrap().is_none());
    for key in meal()["attributes"].as_object().unwrap().keys() {
        let mut log = meal();
        log["attributes"].as_object_mut().unwrap().remove(key);
        assert!(decode_record(log, &filter, true).is_err(), "{key}");
    }
}

#[test]
fn coverage_requires_its_agent_instance_and_ignores_gameplay_filters() {
    use events::coverage::{RoomLoss, ShardLoss};

    let mut log = meal();
    log["event_name"] = json!(COVERAGE);
    log["resource"] = json!({"service.instance.id":"agent"});
    log["body"] = json!({
        "recording":{"statistics":false,"game_logs":false}, "telemetry_status":"disabled",
        "capabilities":{}, "faults":{}, "revision":0, "errors":0, "play_queue_dropped":0,
        "last_error":null, "shard_loss":ShardLoss::default(), "room_loss":RoomLoss::default()
    });
    let filter = EventFilter {
        userid: Some("KU_other".into()),
        ..Default::default()
    };
    let observation = decode_record(log.clone(), &filter, false).unwrap().unwrap();
    assert_eq!(json!(observation)["data"], log["body"]);
    assert_eq!(observation.into_record(), log);
    assert!(
        decode_record(log.clone(), &EventFilter::default(), true)
            .unwrap()
            .is_some()
    );
    log["resource"]["service.instance.id"] = json!("  ");
    assert!(matches!(
        decode_record(log, &filter, false),
        Err(Rejection::InvalidCoverage)
    ));
}

#[test]
fn participant_filter_accepts_the_same_literal_ids_as_the_game() {
    let mut log = meal();
    let userid = "甲\t.\0";
    log["body"]["player"]["userid"] = json!(userid);
    let mut filter = EventFilter {
        userid: Some(userid.into()),
        ..Default::default()
    };
    filter.validate(false).unwrap();
    assert!(decode_record(log, &filter, false).unwrap().is_some());
    filter.userid = Some("界".repeat(129));
    assert!(filter.validate(false).is_err());
}

#[test]
fn lifecycle_metadata_and_filtered_gameplay_are_distinct() {
    let mut log = meal();
    log["attributes"]
        .as_object_mut()
        .unwrap()
        .remove("dst.event.sequence");
    for name in [
        "dst.recovery.transition",
        "dst.admin.operation",
        "dst.policy.decision",
        "dst.mod.maintenance",
    ] {
        log["event_name"] = json!(name);
        assert!(live_auxiliary(&log, true).unwrap());
    }
    log["event_name"] = json!("dst.player.unknown");
    assert!(matches!(
        live_auxiliary(&log, true),
        Err(Rejection::UnsupportedSchema)
    ));
    log["event_name"] = json!("dst.unknown");
    log["attributes"]["dst.event.sequence"] = json!(2);
    assert!(!live_auxiliary(&log, true).unwrap());
    assert!(matches!(
        decode_record(log, &EventFilter::default(), false),
        Err(Rejection::UnsupportedSchema)
    ));
    let filter = EventFilter {
        userid: Some("other".into()),
        ..Default::default()
    };
    assert!(!live_auxiliary(&meal(), false).unwrap());
    assert!(decode_record(meal(), &filter, false).unwrap().is_none());
}

#[test]
fn final_live_batches_preserve_evidence_and_replay_only_unambiguous_events() {
    use crate::rpc::{StreamKind, SubscriptionBatch};

    let batch = |records, dropped| {
        LiveHistoryBatch::decode(
            SubscriptionBatch {
                records,
                dropped,
                closed: true,
            },
            StreamKind::Events,
            &EventFilter::default(),
        )
        .unwrap()
    };
    let live = batch(vec![json!({}), meal(), meal()], 3);
    assert!(live.closed);
    assert_eq!(live.dropped, 3);
    assert_eq!(live.observation_indices, [1, 2]);
    assert_eq!(live.rejections[0].index, 0);
    let mut altered = meal();
    altered["body"]["food"] = json!("berries");
    let changed = batch(vec![altered], 0);
    let source = |number| Page::Live {
        number,
        batch: &live,
    };
    let pages = [
        ("north", source(7)),
        (
            "north",
            Page::Live {
                number: 7,
                batch: &changed,
            },
        ),
        ("north", source(8)),
        ("south", source(7)),
    ];
    for order in [pages, std::array::from_fn(|i| pages[pages.len() - 1 - i])] {
        let result = merge_history(order, 0, 1).unwrap();
        assert!(result.incomplete);
        assert_eq!(result.entries.len(), 3);
        let conflict = &result.entries[0];
        assert!(conflict.conflict && conflict.record.is_none());
        assert_eq!(conflict.occurrences.len(), 3);
        assert_eq!(result.counts()["dst.player.ate"], 2);
        assert_eq!(
            result.count_by("data.food", None).unwrap()[&json!("carrot")],
            2
        );
        assert_eq!(result.replay_by_run().len(), 2);
        assert_eq!(result.public_summary().conflicts, 1);
        assert_eq!(result.player_activity().len(), 2);
    }
}

#[test]
fn projected_fields_are_partial_and_conflict_only_with_known_evidence() {
    let full = decode_record(meal(), &EventFilter::default(), false)
        .unwrap()
        .unwrap();
    let source = RoomStream {
        number: 7,
        service_name: "dst".into(),
        service_namespace: String::new(),
        cluster: "001".into(),
        instance_id: "test".into(),
        tenant: None,
    };
    let mut hit: TelemetryHit = serde_json::from_value(json!({
        "uid": UID, "event_name":"dst.player.ate", "shard":"Forest",
        "timestamp_ns":0, "fields":[["body.player.guid","1"],["body.extra","unknown"]]
    }))
    .unwrap();
    assert!(!records_conflict([json!(full)], [(&source, &hit)]));
    hit.record.fields[0].1 = "2".into();
    assert!(records_conflict([json!(full)], [(&source, &hit)]));
    hit.record.fields[0] = ("body.feeder.userid".into(), "KU_other".into());
    assert!(records_conflict([json!(full)], [(&source, &hit)]));
}
