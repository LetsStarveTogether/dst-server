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
            r#""event_name":"dst.player.chat","event_name":"#,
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
    let legacy = decode(meal()).unwrap().unwrap();
    assert!(legacy.severity_text.is_none() && legacy.trace.is_none());
    let mut log = meal();
    log["severity_text"] = json!("info");
    log["trace_id"] = json!("a".repeat(32));
    log["span_id"] = json!("b".repeat(16));
    log["trace_flags"] = json!(1);
    let mut observation = decode(log.clone()).unwrap().unwrap();
    let filter = EventFilter::default();
    observation.validate(&filter, false).unwrap();
    observation.severity_text = Some("verbose".into());
    assert!(observation.validate(&filter, false).is_err());
    observation.severity_text = None;
    observation.trace.as_mut().unwrap().span_id = "0".repeat(16);
    assert!(observation.validate(&filter, false).is_err());
    for (field, value) in [
        ("trace_id", json!("0".repeat(32))),
        ("span_id", json!("not-hex")),
        ("span_id", json!("42")),
        ("trace_flags", json!(256)),
        ("severity_text", json!("verbose")),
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
        observation.validate(&filter, false).unwrap();
        let output = json!(observation);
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
        let mut observation = decode_record(meal(), &filter, false).unwrap().unwrap();
        observation.attributes.insert(key.into(), value.clone());
        assert!(observation.validate(&filter, false).is_err(), "{key}");
        let mut log = meal();
        log["attributes"][key] = value;
        assert!(matches!(
            decode_record(log, &other, false),
            Err(Rejection::InvalidGameplay)
        ));
    }
}

#[test]
fn typed_gameplay_must_match_the_source_and_selection() {
    let filter = EventFilter::default();
    let decode = || decode_record(meal(), &filter, false).unwrap().unwrap();
    assert!(decode().validate(&filter, true).is_err());
    let other = EventFilter {
        userid: Some("KU_other".into()),
        ..Default::default()
    };
    assert!(decode().validate(&other, false).is_err());
    for (key, value) in [
        ("log.record.uid", json!("00000000000000000000000000")),
        ("dst.game.attempt.id", json!("00000000000000000000000000")),
        ("dst.cluster.name", json!("002")),
        ("dst.shard.name", json!("Caves")),
        ("dst.runtime.generation", json!(1)),
        ("dst.session.id", json!("S1")),
        ("dst.world.cycle", json!(0)),
        ("dst.event.sequence", json!(2)),
        ("dst.tick", json!(1)),
        ("dst.monotonic_ms", json!(1)),
    ] {
        let mut changed = decode();
        changed.attributes.insert(key.into(), value);
        assert!(changed.validate(&filter, false).is_err(), "{key}");
    }
}

#[test]
fn typed_gameplay_still_obeys_the_producer_schema_and_byte_limit() {
    use events::types::EventBody;

    let filter = EventFilter::default();
    let mut log = meal();
    log["event_name"] = json!("dst.player.public_chat");
    log["body"] = json!({"userid":null, "name":null, "prefab":null, "emote":false, "message":""});
    for (seq, extra, valid) in [(0, 0, false), (1, 0, true), (1, 1, false)] {
        let mut obs = decode_record(log.clone(), &filter, false).unwrap().unwrap();
        let ObservationBody::Gameplay { event } = &mut obs.body else {
            panic!()
        };
        event.seq.0 = seq;
        obs.attributes
            .insert("dst.event.sequence".into(), json!(seq));
        let remaining = events::MAX_EVENT_BYTES - serde_json::to_vec(event).unwrap().len();
        let EventBody::PlayerPublicChat(chat) = &mut event.body else {
            panic!()
        };
        chat.message = "x".repeat(remaining + extra);
        assert_eq!(obs.validate(&filter, false).is_ok(), valid);
    }
}

#[test]
fn coverage_requires_its_agent_instance_and_ignores_gameplay_filters() {
    use events::coverage::{RoomLoss, ShardLoss};

    let mut log = meal();
    log["event_name"] = json!(COVERAGE);
    log["resource"] = json!({"service.instance.id":"agent"});
    log["body"] = json!({
        "requested_profile":"off", "profile":"off", "telemetry_status":"disabled",
        "capabilities":{}, "faults":{}, "revision":0, "errors":0, "play_queue_dropped":0,
        "last_error":null, "shard_loss":ShardLoss::default(), "room_loss":RoomLoss::default()
    });
    let filter = EventFilter {
        userid: Some("KU_other".into()),
        ..Default::default()
    };
    let mut observation = decode_record(log.clone(), &filter, false).unwrap().unwrap();
    observation.validate(&filter, false).unwrap();
    observation.validate(&EventFilter::default(), true).unwrap();
    assert_eq!(json!(observation)["data"], log["body"]);
    observation
        .resource
        .insert("service.instance.id".into(), json!("other"));
    assert!(observation.validate(&filter, false).is_err());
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
    log["event_name"] = json!("dst.player.chat");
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
