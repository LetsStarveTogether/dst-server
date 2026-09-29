use std::fs;

use super::*;
use crate::test_support::write_executable;

#[test]
fn presence_accepts_lua_precision_and_checks_the_day() {
    let mut reply: Value = parse_unique_json(
        br#"{"session_id":"S_Master","observation":"sample","reliable":true,
             "client_count":0,"player_count":0,"idle_seconds":0.10000000000000001,
             "observed_seconds":0.29999999999999999,"day":3,"outdated_mods":[]}"#,
    )
    .unwrap();
    let (presence, day) = worlds::presence_reply(reply.clone()).unwrap();
    assert_eq!(
        (presence.idle_seconds, presence.observed_seconds),
        (0.1, 0.3)
    );
    assert_eq!(day, Some(3));
    reply["day"] = json!("3");
    assert_eq!(
        worlds::presence_reply(reply).unwrap_err().code,
        ErrorCode::Protocol
    );
}

#[tokio::test]
async fn login_timeout_reports_exit_without_creating_a_rollback_record() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().join("cluster");
    fs::create_dir_all(root.join("Master")).unwrap();
    fs::write(root.join("cluster.ini"), "").unwrap();
    fs::write(root.join("Master/server.ini"), "[SHARD]\nis_master=true\n").unwrap();
    let game = directory.path().join("game.py");
    write_executable(
        &game,
        r#"#!/usr/bin/env python3
import os
os.write(1, b'CURL ERROR: (login.kleientertainment.com) [6]Could not resolve host: login.kleientertainment.com\n[0] Account Failed (6): ""\n')
while os.read(3, 4096) != b'c_shutdown()\n': pass
raise SystemExit(7)
"#,
    );
    let room = Room::open(
        &root,
        game,
        DriverOptions::default(),
        EventHub::default(),
        Default::default(),
    )
    .unwrap();
    let error = room
        .start_for(Duration::from_millis(150), None)
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::Timeout);
    let record = room.last_failure().unwrap();
    room.with_lock(|lock| {
        assert!(!lock.read_state()?.contains_key("recovery"));
        assert_eq!(record.cause, recovery::FailureCause::LoginTransport);
        assert_eq!(record.trigger.code, Some(ErrorCode::Timeout));
        assert_eq!(record.trigger.stage, FailureStage::Startup);
        assert!(record.complete && matches!(record.classification, recovery::Failure::Retryable));
        let exit = record.shards["Master"].exit.as_ref().unwrap();
        assert_eq!(exit.returncode, Some(7));
        assert!(!exit.forced && exit.output_drained);
        assert!(!lock.read_state()?.contains_key("agent_run"));
        Ok(())
    })
    .unwrap();
}
