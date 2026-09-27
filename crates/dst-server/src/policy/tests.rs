use super::*;
use tokio::time::Instant;

#[test]
fn notices_stay_aligned_to_the_monotonic_deadline() {
    let begin = Instant::now();
    let deadline = begin + Duration::from_secs(90);
    assert_eq!(
        next_notice(deadline, Duration::from_secs(90), Duration::from_secs(30)),
        begin + Duration::from_secs(30)
    );
    // A send taking 75 seconds reaches the next loop immediately; its next
    // notice is due at the deadline, not 30 seconds after that slow send.
    assert_eq!(
        next_notice(deadline, Duration::from_secs(15), Duration::from_secs(30)),
        deadline
    );
}

#[test]
fn queued_maintenance_keeps_its_continuation_until_completion() {
    let mut state = PolicyState::default();
    state.queue_mod_update(false).unwrap();
    let origin = state.mods.origin.clone().unwrap();
    assert_eq!(origin.source, ModSource::Manual);
    let mut encoded = serde_json::to_value(&state).unwrap();
    encoded["mods"]["origin"]["source"] = serde_json::json!("unknown_source");
    assert!(serde_json::from_value::<PolicyState>(encoded).is_err());
    let mut invalid = state.clone();
    invalid.mods.origin.as_mut().unwrap().operation_id = "invalid-id".into();
    assert!(invalid.mods.validate().is_err());
    let mut state: PolicyState =
        serde_json::from_value(serde_json::to_value(state).unwrap()).unwrap();
    state.resume_after_restart(Utc::now()).unwrap();
    assert_eq!(state.mods.origin.as_ref(), Some(&origin));
    assert!(state.mods.manual);
    assert!(!state.mods.resume_game);
    assert_eq!(
        state.mods.action(Utc::now(), &Inputs::default()).unwrap(),
        Some(Action::UpdateMods { attempt: 1 })
    );
    state.finish_mod_update(Utc::now(), Ok(())).unwrap();
    assert_eq!(state.mods.phase, ModPhase::Idle);
    assert!(!state.mods.manual);
    assert!(state.mods.resume_game);
}
