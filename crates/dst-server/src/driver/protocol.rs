//! Decode native output and advance the state of a single game process.
use super::*;
use ControlFailureReason as Reason;

pub(crate) fn rpc_request(
    nonce: &str,
    generation: u64,
    method: &str,
    arguments: &Value,
) -> DriverResult<(String, Vec<u8>)> {
    let id = Ulid::generate().to_string();
    let frame = rpc_frame(nonce, &id, generation, method, arguments)?;
    Ok((id, frame))
}

pub(crate) fn stop_notice_fits(message: &str) -> bool {
    #[derive(Serialize)]
    struct Notice<'a> {
        count: u8,
        message: &'a str,
    }
    // Both IDs have fixed width. Reserve the longest valid generation before dispatch.
    let id = Ulid::nil().to_string();
    rpc_frame(
        &id,
        &id,
        crate::model::MAX_SAFE_INTEGER,
        "announce",
        &Notice { count: 1, message },
    )
    .is_ok()
}

fn rpc_frame(
    nonce: &str,
    id: &str,
    generation: u64,
    method: &str,
    arguments: &impl Serialize,
) -> DriverResult<Vec<u8>> {
    #[derive(Serialize)]
    struct Frame<'a, T> {
        arguments: &'a T,
        generation: u64,
        id: &'a str,
        method: &'a str,
        nonce: &'a str,
    }
    let mut frame = Vec::with_capacity(256);
    frame.extend_from_slice(b"DST_RPC|");
    serde_json::to_writer(
        &mut frame,
        &Frame {
            arguments,
            generation,
            id,
            method,
            nonce,
        },
    )
    .map_err(|_| {
        DriverError::new(
            DriverErrorCode::InvalidRequest,
            "cannot encode driver request",
        )
    })?;
    frame.push(b'\n');
    if frame.len() > MAX_REQUEST_BYTES {
        return Err(DriverError::new(
            DriverErrorCode::InvalidRequest,
            "encoded request exceeds 4096 bytes",
        ));
    }
    Ok(frame)
}

pub(crate) enum Reply {
    Bootstrap(u64, Option<Health>),
    Failed(Option<u64>, DriverError),
    Control(u64, Value),
    Command(Command),
    Other,
}

pub(crate) enum Command {
    Busy,
    Done,
    Rpc(u64, Value),
}

pub(crate) fn reply(line: &[u8], nonce: &str) -> DriverResult<Reply> {
    if let Some(payload) = line.strip_prefix(b"DST_DRIVER|") {
        return bootstrap(mandatory_record(nonce, payload)?);
    }
    if let Some(payload) = line.strip_prefix(b"DST_RPC|") {
        let record = mandatory_record(nonce, payload)?;
        let generation = safe_integer(&record["generation"])
            .filter(|_| record["id"].is_string())
            .ok_or_else(|| Reason::Rpc.error("invalid RPC response header"))?;
        return Ok(Reply::Command(Command::Rpc(generation, record)));
    }
    if let Some(payload) = line.strip_prefix(b"DST_CONTROL|") {
        let record = mandatory_record(nonce, payload)?;
        let generation = safe_integer(&record["generation"])
            .ok_or_else(|| Reason::Generation.error("invalid control generation"))?;
        if !record["event"].as_str().is_some_and(valid_method) {
            return Err(Reason::Control.error("invalid control record"));
        }
        return Ok(Reply::Control(generation, record));
    }
    let line = line.strip_suffix(b"\n").unwrap_or(line);
    Ok(match line.strip_suffix(b"\r").unwrap_or(line) {
        b"DST_RemoteCommandDone" => Reply::Command(Command::Done),
        b"DST_LuaBusy" => Reply::Command(Command::Busy),
        _ => Reply::Other,
    })
}

pub(super) fn handle_line(pump: &Pump, stream: StreamKind, line: &[u8]) -> DriverResult<()> {
    let inner = &pump.inner;
    let bytes = line.len();
    let line = match stream {
        StreamKind::Reply => line,
        _ => native_message(line),
    };
    if stream == StreamKind::Reply
        && let Some(payload) = line.strip_prefix(b"DST_OTEL|")
    {
        telemetry(pump, payload.strip_suffix(b"\n").unwrap_or(payload));
        return Ok(());
    }
    let reply = match stream {
        StreamKind::Reply => reply(line, &inner.snapshots.borrow().nonce)?,
        StreamKind::Lifecycle => return lifecycle(pump, line.trim_ascii_end()),
        StreamKind::Stdout | StreamKind::Stderr => Reply::Other,
    };
    match reply {
        Reply::Bootstrap(generation, health) => inner.change(|shared| {
            if !advance_generation(pump, shared, generation) {
                return;
            }
            if let Some(health) = health {
                pump.update_health(&mut shared.state, health);
            }
            recompute_ready(&mut shared.state);
        }),
        Reply::Failed(generation, error) => {
            if generation
                .zip(inner.snapshots.borrow().generation)
                .is_none_or(|(received, current)| received >= current)
            {
                return Err(error);
            }
        }
        Reply::Control(generation, record) => {
            let bytes = line.trim_ascii_end().len() - b"DST_CONTROL|".len();
            control(pump, generation, record, bytes)?;
        }
        Reply::Command(Command::Rpc(generation, record)) => rpc(pump, generation, record)?,
        Reply::Command(Command::Busy) => native_barrier(inner, true),
        Reply::Command(Command::Done) => native_barrier(inner, false),
        Reply::Other => pump.publish(bytes, || {
            let line = String::from_utf8_lossy(line.trim_ascii_end());
            DriverEventKind::Log(json!({"stream":stream,"line":line}))
        }),
    }
    Ok(())
}

fn mandatory_record(nonce: &str, payload: &[u8]) -> DriverResult<Value> {
    let value: Value = crate::model::parse_unique_json(payload)
        .map_err(|_| Reason::Json.error("malformed mandatory JSON frame"))?;
    if value["nonce"].as_str() != Some(nonce) {
        return Err(Reason::Identity.error("mandatory frame nonce mismatch or invalid envelope"));
    }
    Ok(value)
}

fn advance_generation(pump: &Pump, shared: &mut Shared, generation: u64) -> bool {
    if shared
        .state
        .generation
        .is_some_and(|current| current > generation)
    {
        return false;
    }
    if shared.state.generation == Some(generation) {
        return true;
    }
    if shared.state.generation.is_some() {
        if let Some(recorder) = pump.recorder() {
            recorder.generation_changed(&shared.state.shard, chrono::Utc::now().timestamp_millis());
        }
        shared.state.generation_changes += 1;
        shared.state.session_id = None;
    }
    shared.state.generation = Some(generation);
    shared.state.stopping = shared.stop_requested;
    shared.state.ready = false;
    shared.state.health = None;
    shared.state.runtime = None;
    shared.state.last_control = None;
    shared.state.load_failure = None;
    shared.state.control_count = 0;
    shared.state.telemetry_sequence = 0;
    shared.invalid_since_frame = false;
    shared.observation = None;
    shared.shutdown_activity = None;
    if let Some(active) = &mut shared.active
        && active.record.generation != generation
    {
        active.deliver(Err(active.record.interrupted(
            DriverErrorCode::StaleReference,
            "world generation changed while the command was pending",
        )));
        shared.state.recent_request = Some(active.record.clone());
    }
    true
}

fn recompute_ready(state: &mut DriverState) {
    state.ready = state.can_probe() && state.health.as_ref().is_some_and(|h| h.control_ready);
}

fn bootstrap(record: Value) -> DriverResult<Reply> {
    if record.get("error").is_some() {
        let category = record["error"]
            .as_str()
            .filter(|category| {
                matches!(
                    *category,
                    "configuration_failed" | "installation_failed" | "publication_failed"
                )
            })
            .unwrap_or("invalid failure category");
        return Ok(Reply::Failed(
            safe_integer(&record["generation"]),
            Reason::Bootstrap.error(format!("driver bootstrap failed: {category}")),
        ));
    }
    let health = record.get("health");
    let generation = safe_integer(&health.unwrap_or(&record)["generation"])
        .ok_or_else(|| Reason::Generation.error("invalid driver generation"))?;
    let health = health
        .map(|value| {
            Health::parse(value).ok_or_else(|| Reason::Bootstrap.error("invalid driver health"))
        })
        .transpose()?;
    Ok(Reply::Bootstrap(generation, health))
}

pub(crate) enum Rpc<'a> {
    Accepted,
    Success(Value),
    Failure(DriverErrorCode, &'a str),
}

pub(crate) fn rpc_reply(
    response: &mut Value,
    accepted: bool,
    has_result: bool,
) -> DriverResult<Rpc<'_>> {
    if let Some(flag) = response.get("accepted") {
        if flag != true || accepted || has_result || response.get("result").is_some() {
            return Err(Reason::Rpc.error("invalid RPC acceptance"));
        }
        return Ok(Rpc::Accepted);
    }
    if has_result {
        return Err(Reason::Rpc.error("duplicate RPC result"));
    }
    let result = response
        .get_mut("result")
        .ok_or_else(|| Reason::Rpc.error("RPC response lacks an acceptance or result"))?;
    if result["ok"] == true
        && result.get("error").is_none()
        && let Some(data) = result.get_mut("data")
    {
        return Ok(Rpc::Success(data.take()));
    }
    if result["ok"] != false || result.get("data").is_some() {
        return Err(Reason::Rpc.error("invalid RPC result"));
    }
    let error = result["error"]
        .as_str()
        .ok_or_else(|| Reason::Rpc.error("invalid RPC error"))?;
    let code = match error {
        "invalid_request" | "rejected" => DriverErrorCode::InvalidRequest,
        "not_ready" | "stale_generation" => DriverErrorCode::NotReady,
        "unsupported" => DriverErrorCode::Unsupported,
        "not_found" => DriverErrorCode::NotFound,
        "stale_reference" => DriverErrorCode::StaleReference,
        "indeterminate" => DriverErrorCode::Unknown,
        "lua_error" | "invalid_json_value" | "invalid_utf8" | "response_too_large" => {
            DriverErrorCode::Lua
        }
        _ => return Err(Reason::Rpc.error("unknown RPC error code")),
    };
    Ok(Rpc::Failure(code, error))
}

fn rpc(pump: &Pump, generation: u64, mut response: Value) -> DriverResult<()> {
    pump.inner.change(|shared| {
        let Some(active) = shared
            .active
            .as_mut()
            .filter(|active| response["id"] == active.record.id)
        else {
            shared.state.unmatched_replies += 1;
            return Ok(());
        };
        let reply = rpc_reply(
            &mut response,
            active.record.accepted,
            active.result.is_some(),
        )?;
        let rejected = !active.record.accepted
            && matches!(
                reply,
                Rpc::Failure(_, "invalid_request" | "not_ready" | "stale_generation")
            );
        if generation != active.record.generation && !rejected {
            return Err(
                Reason::Generation.error("RPC response generation does not match its request")
            );
        }
        active.record.written = true;
        // Native processes FD3 in order, so this ID also resolves any missing markers.
        active.earlier_commands = 0;
        active.record.accepted = !rejected;
        match reply {
            Rpc::Accepted => {}
            Rpc::Success(mut data) => {
                let current = shared.state.generation == Some(generation);
                let observed = match active.record.method.as_str() {
                    "presence" if current => {
                        identify_observation(
                            &mut data,
                            &mut shared.observation,
                            shared.state.generation_changes,
                        )?;
                        Ok(())
                    }
                    "runtime" => {
                        Runtime::parse(&data)
                            .ok_or("invalid shard runtime")
                            .map(|runtime| {
                                if current {
                                    shared.state.session_id = Some(runtime.session_id.clone());
                                    shared.state.runtime = Some(runtime);
                                }
                            })
                    }
                    "health" => Health::parse(&data)
                        .filter(|health| health.generation == generation)
                        .ok_or("invalid shard health")
                        .map(|health| {
                            if current {
                                pump.update_health(&mut shared.state, health);
                                recompute_ready(&mut shared.state);
                            }
                        }),
                    _ => Ok(()),
                };
                active.result = Some(
                    observed
                        .map(|()| data)
                        .map_err(|why| active.record.error(DriverErrorCode::Protocol, why)),
                );
            }
            Rpc::Failure(code, error) => {
                active.result = Some(Err(active.record.error(code, error)));
            }
        }
        shared.state.recent_request = Some(active.record.clone());
        Ok(())
    })
}

fn native_barrier(inner: &Inner, busy: bool) {
    inner.change(|shared| {
        if let Some(active) = &mut shared.active
            && active.earlier_commands > 0
        {
            active.earlier_commands -= 1;
            shared.state.unmatched_replies += 1;
            return;
        }
        // An accepted RPC can still finish, but a Busy can only reject a later shutdown.
        let shutdown = shared
            .active
            .as_ref()
            .is_none_or(|rpc| busy && (rpc.record.accepted || rpc.result.is_some()));
        if shutdown && let Some(rejected) = shared.shutdown_rejected.take() {
            if busy {
                let _ = rejected.send(());
            }
            return;
        }
        let Some(mut active) = shared.active.take() else {
            shared.state.unmatched_replies += 1;
            return;
        };
        if busy {
            if active.record.accepted || active.result.is_some() {
                shared.state.unmatched_replies += 1;
                shared.active = Some(active);
                return;
            }
            active.deliver(Err(active.record.error(
                DriverErrorCode::Busy,
                "native Lua rejected the request before acceptance",
            )));
        } else {
            let result = active.result.take().unwrap_or_else(|| {
                Err(active.record.interrupted(
                    DriverErrorCode::Protocol,
                    "native command completed without a structured result",
                ))
            });
            active.deliver(result);
        }
        shared.state.recent_request = Some(active.record);
    });
}

fn identify_observation(
    data: &mut Value,
    observation: &mut Option<(u64, String)>,
    generation_changes: u64,
) -> DriverResult<()> {
    let fields = data
        .as_object_mut()
        .ok_or_else(|| Reason::Rpc.error("invalid presence result"))?;
    let epoch = fields
        .remove("observation_epoch")
        .as_ref()
        .and_then(safe_integer)
        .ok_or_else(|| Reason::Rpc.error("invalid presence observation epoch"))?;
    if observation
        .as_ref()
        .is_none_or(|(previous, _)| *previous != epoch)
    {
        *observation = Some((epoch, Ulid::generate().to_string()));
    }
    fields.insert("observation".into(), json!(observation.as_ref().unwrap().1));
    if epoch != 0 || generation_changes != 0 {
        fields.insert("observation_restarted".into(), Value::Bool(true));
    }
    Ok(())
}

fn control(pump: &Pump, generation: u64, mut record: Value, bytes: usize) -> DriverResult<()> {
    let inner = &pump.inner;
    let event = ControlEvent::deserialize(&record["event"])
        .map_err(|_| Reason::Control.error("invalid control event"))?;
    let accepted = inner.change(|shared| {
        // Count even stale frames. A duplicate invalidates the whole preload receipt.
        shared.recovery = if shared.received_control {
            None
        } else {
            crate::preloader::Receipt::parse(event, &record)
        };
        shared.received_control = true;
        if event == ControlEvent::ShutdownActivity {
            if shared.stop_requested && shared.state.generation == Some(generation) {
                let mut data = record["presence"].take();
                shared.shutdown_activity = identify_observation(
                    &mut data,
                    &mut shared.observation,
                    shared.state.generation_changes,
                )
                .ok()
                .and_then(|()| serde_json::from_value::<crate::policy::Presence>(data).ok())
                .filter(|presence| {
                    presence.reliable
                        && presence.validate().is_ok()
                        && Some(&presence.session_id) == shared.state.session_id.as_ref()
                })
                .map(|presence| (chrono::Utc::now(), presence));
            }
            return false;
        }
        if !advance_generation(pump, shared, generation) {
            return false;
        }
        if event == ControlEvent::GeneratedWorld && shared.generated_world.is_none() {
            shared.generated_world = Some(GeneratedWorld::parse(&record));
        }
        if matches!(
            event,
            ControlEvent::WorldLoadFailed | ControlEvent::WorldFileMissing
        ) {
            shared.state.load_failure = Some(LoadFailure::parse(&record));
        }
        shared.state.last_control = Some(event);
        shared.state.control_count += 1;
        true
    });
    if accepted {
        pump.publish(bytes, || DriverEventKind::Control(record));
    }
    Ok(())
}

pub(crate) enum Lifecycle<'a> {
    Ready(&'a str),
    Session(&'a str),
    Saved(&'a str),
    Other(&'a str),
}

pub(crate) fn parse_lifecycle(line: &[u8]) -> DriverResult<Lifecycle<'_>> {
    let text = std::str::from_utf8(line.trim_ascii_end())
        .map_err(|_| Reason::Lifecycle.error("invalid lifecycle UTF-8"))?;
    let (kind, detail) = text.split_once('|').unwrap_or((text, ""));
    match kind {
        "DST_Master_Ready" => Ok(Lifecycle::Ready(detail)),
        "DST_SessionId" => {
            if detail.trim().is_empty() || crate::saves::checked_session(Some(detail)).is_err() {
                return Err(Reason::Lifecycle.error("invalid native session identity"));
            }
            Ok(Lifecycle::Session(detail))
        }
        "DST_Saved" => Ok(Lifecycle::Saved(detail)),
        _ => Ok(Lifecycle::Other(text)),
    }
}

fn lifecycle(pump: &Pump, line: &[u8]) -> DriverResult<()> {
    let inner = &pump.inner;
    let record = match parse_lifecycle(line)? {
        Lifecycle::Ready(detail) => {
            inner.change(|shared| {
                shared.state.native_ready = true;
                recompute_ready(&mut shared.state);
            });
            json!({"event": "ready", "detail": detail})
        }
        Lifecycle::Session(session) => {
            inner.change(|shared| {
                shared.state.session_id = Some(session.into());
                shared.state.native_ready = true;
                recompute_ready(&mut shared.state);
            });
            json!({"event": "session", "session_id": session})
        }
        Lifecycle::Saved(path) => {
            let snapshot = path
                .rsplit('/')
                .next()
                .and_then(|value| value.parse::<u64>().ok());
            inner.change(|shared| shared.state.has_saved = true);
            json!({"event": "saved", "path": path, "snapshot": snapshot})
        }
        Lifecycle::Other(text @ ("DST_Stopping" | "DST_Shutdown")) => {
            inner.change(|shared| {
                shared.state.stopping = true;
                shared.state.ready = false;
            });
            json!({"event": if text == "DST_Stopping" { "stopping" } else { "shutdown" }})
        }
        Lifecycle::Other(text) => json!({"event": "unknown", "line": text}),
    };
    pump.publish(line.len(), || DriverEventKind::Lifecycle(record));
    Ok(())
}
