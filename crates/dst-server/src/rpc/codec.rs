//! Native RPC fields; serde_json::Value is only an in-memory SDK value here.

use std::collections::BTreeMap;

use capnp::message::{Builder, HeapAllocator, TypedBuilder};
use serde_json::{Map, Number, Value};

use crate::model::{Countdown, CountdownParameter, Envelope, Error, ErrorCode, Request, Target};
use crate::{room::RoomReply, room_capnp as wire, room_rpc_capnp::outcome};

use super::{Batch, MAX_MESSAGE, MAX_OUTCOME, Result, policy, transport};

const MAX_DEPTH: usize = 64;

pub(super) struct EncodedValue {
    pub message: TypedBuilder<wire::value::Owned>,
    pub expanded_bytes: usize,
    pub native_bytes: usize,
}
pub(super) type EnvelopeMessage = TypedBuilder<wire::envelope::Owned>;

fn message<T: capnp::traits::Owned>() -> TypedBuilder<T> {
    TypedBuilder::new(Builder::new(HeapAllocator::new().first_segment_words(64)))
}

fn invalid(error: impl std::fmt::Display) -> Error {
    Error::new(ErrorCode::Invalid, error.to_string())
}

fn text(value: capnp::Result<capnp::text::Reader<'_>>) -> Result<String> {
    Ok(value
        .map_err(invalid)?
        .to_str()
        .map_err(invalid)?
        .to_owned())
}

pub(crate) fn check_size(size: capnp::MessageSize, limit: usize) -> Result<()> {
    if size.word_count > (limit / 8) as u64 || size.cap_count != 0 {
        return Err(Error::new(
            ErrorCode::Overflow,
            "RPC value exceeds its size limit",
        ));
    }
    Ok(())
}

// Bound expanded values even when the wire uses compact, default-valued structs.
pub(crate) struct Budget {
    remaining: usize,
    depth: u8,
}

impl Budget {
    pub(crate) fn new(bytes: usize) -> Self {
        Self {
            remaining: bytes,
            depth: 0,
        }
    }

    pub(crate) fn nested<T>(
        &mut self,
        f: impl FnOnce(&mut Self) -> anyhow::Result<T>,
    ) -> anyhow::Result<T> {
        // Nested cleanup and stop failures can contain more errors.
        if self.depth >= 16 {
            return Err(Error::new(
                ErrorCode::Overflow,
                "RPC error context is too deeply nested",
            )
            .into());
        }
        self.depth += 1;
        let result = f(self);
        self.depth -= 1;
        result
    }

    pub(crate) fn take(&mut self, bytes: usize) -> Result<()> {
        self.remaining = self
            .remaining
            .checked_sub(bytes)
            .ok_or_else(|| Error::new(ErrorCode::Overflow, "RPC value exceeds its size limit"))?;
        Ok(())
    }

    pub(crate) fn text(&mut self, value: &str) -> Result<()> {
        self.take(value.len().saturating_add(8) & !7)
    }

    pub(crate) fn entries(&mut self, length: usize) -> Result<u32> {
        self.list(length, 40)?;
        self.take(length * 16)?;
        Ok(length as u32)
    }

    pub(crate) fn list(&mut self, length: usize, item_bytes: usize) -> Result<()> {
        if length > self.remaining / item_bytes {
            return Err(Error::new(
                ErrorCode::Overflow,
                "RPC list exceeds its size limit",
            ));
        }
        self.take(8)
    }
}

fn check_depth(depth: usize) -> Result<()> {
    if depth > MAX_DEPTH {
        Err(Error::new(
            ErrorCode::Overflow,
            "RPC value exceeds 64 nesting levels",
        ))
    } else {
        Ok(())
    }
}

macro_rules! check_encoded_size {
    ($encoded:expr, $limit:expr) => {{
        let size = $encoded
            .get_root_as_reader()
            .map_err(invalid)?
            .total_size()
            .map_err(invalid)?;
        check_size(size, $limit)?;
        size
    }};
}

pub(super) fn encode_value(value: &Value, limit: usize) -> Result<EncodedValue> {
    let mut encoded = message::<wire::value::Owned>();
    let mut budget = Budget::new(limit);
    write_value(encoded.init_root(), value, &mut budget, 0)?;
    let size = check_encoded_size!(encoded, limit);
    Ok(EncodedValue {
        message: encoded,
        expanded_bytes: limit - budget.remaining,
        native_bytes: size.word_count as usize * 8,
    })
}

pub(crate) fn write_entries<'a>(
    mut entries: capnp::struct_list::Builder<'_, wire::value::entry::Owned>,
    items: impl Iterator<Item = (&'a String, &'a Value)>,
    budget: &mut Budget,
    value_depth: usize,
) -> Result<()> {
    for (index, (key, value)) in items.enumerate() {
        budget.text(key)?;
        let mut entry = entries.reborrow().get(index as u32);
        entry.set_key(key.as_str());
        write_value(entry.init_value(), value, budget, value_depth)?;
    }
    Ok(())
}

pub(crate) fn write_value(
    mut builder: wire::value::Builder<'_>,
    value: &Value,
    budget: &mut Budget,
    depth: usize,
) -> Result<()> {
    check_depth(depth)?;
    budget.take(24)?;
    match value {
        Value::Null => builder.set_null(()),
        Value::Bool(value) => builder.set_boolean(*value),
        Value::Number(value) => {
            if let Some(value) = value.as_u64() {
                builder.set_unsigned(value);
            } else if let Some(value) = value.as_i64().filter(|&v| v < 0) {
                builder.set_signed(value);
            } else if let Some(float) = value.as_f64()
                && Number::from_f64(float).as_ref() == Some(value)
            {
                builder.set_float(float);
            } else {
                budget.text(value.as_str())?;
                builder.set_decimal(value.as_str());
            }
        }
        Value::String(value) => {
            budget.text(value)?;
            builder.set_text(value.as_str());
        }
        Value::Array(values) => {
            budget.list(values.len(), 24)?;
            let mut list = builder.init_list(values.len() as u32);
            for (index, value) in values.iter().enumerate() {
                write_value(list.reborrow().get(index as u32), value, budget, depth + 1)?;
            }
        }
        Value::Object(values) => {
            write_entries(
                builder.init_object(budget.entries(values.len())?),
                values.iter(),
                budget,
                depth + 1,
            )?;
        }
    }
    Ok(())
}

pub(super) fn read_value(reader: wire::value::Reader<'_>) -> Result<Value> {
    read_dynamic(reader, MAX_MESSAGE)
}

pub(crate) fn read_dynamic(reader: wire::value::Reader<'_>, limit: usize) -> Result<Value> {
    read_value_with_budget(reader, &mut Budget::new(limit), 0)
}

pub(crate) fn write_dynamic(
    out: wire::value::Builder<'_>,
    value: &Value,
    limit: usize,
) -> Result<()> {
    write_value(out, value, &mut Budget::new(limit), 0)
}

pub(super) fn read_batch(reader: wire::subscription::next_results::Reader<'_>) -> Result<Batch> {
    if !reader.has_batch() {
        return Err(transport("subscription reply has no batch"));
    }
    let batch = reader.get_batch().map_err(transport)?;
    check_size(batch.total_size().map_err(transport)?, MAX_MESSAGE)?;
    Ok(Batch {
        records: read_values(batch.get_records().map_err(transport)?).map_err(transport)?,
        dropped: batch.get_dropped(),
        closed: batch.get_closed(),
    })
}

pub(super) fn read_values(
    values: capnp::struct_list::Reader<'_, wire::value::Owned>,
) -> Result<Vec<Value>> {
    read_list(values, &mut Budget::new(MAX_MESSAGE), 0)
}

fn read_list(
    values: capnp::struct_list::Reader<'_, wire::value::Owned>,
    budget: &mut Budget,
    depth: usize,
) -> Result<Vec<Value>> {
    budget.list(values.len() as usize, 24)?;
    values
        .iter()
        .map(|value| read_value_with_budget(value, budget, depth))
        .collect()
}

pub(crate) fn read_value_with_budget(
    reader: wire::value::Reader<'_>,
    budget: &mut Budget,
    depth: usize,
) -> Result<Value> {
    use wire::value::Which;
    check_depth(depth)?;
    budget.take(24)?;
    Ok(match reader.which().map_err(invalid)? {
        Which::Null(()) => Value::Null,
        Which::Boolean(value) => Value::Bool(value),
        Which::Signed(value) => value.into(),
        Which::Unsigned(value) => value.into(),
        Which::Float(value) => Number::from_f64(value)
            .map(Value::Number)
            .ok_or_else(|| invalid("RPC numbers must be finite"))?,
        Which::Text(value) => {
            let value = text(value)?;
            budget.text(&value)?;
            Value::String(value)
        }
        Which::Decimal(value) => {
            let value = value.map_err(invalid)?.to_str().map_err(invalid)?;
            budget.text(value)?;
            Value::Number(value.parse::<Number>().map_err(invalid)?)
        }
        Which::List(values) => {
            Value::Array(read_list(values.map_err(invalid)?, budget, depth + 1)?)
        }
        Which::Object(entries) => {
            Value::Object(read_entries(entries.map_err(invalid)?, budget, depth)?)
        }
    })
}

pub(crate) fn read_entries(
    entries: capnp::struct_list::Reader<'_, wire::value::entry::Owned>,
    budget: &mut Budget,
    depth: usize,
) -> Result<Map<String, Value>> {
    budget.entries(entries.len() as usize)?;
    let mut values = Map::new();
    for entry in entries {
        if !entry.has_key() || !entry.has_value() {
            return Err(invalid("missing RPC object key or value"));
        }
        let key = text(entry.get_key())?;
        budget.text(&key)?;
        if values.contains_key(&key) {
            return Err(invalid("duplicate RPC object key"));
        }
        values.insert(
            key,
            read_value_with_budget(entry.get_value().map_err(invalid)?, budget, depth + 1)?,
        );
    }
    Ok(values)
}

pub(super) fn encode_envelope(envelope: &Envelope) -> Result<EnvelopeMessage> {
    envelope.validate()?;
    let mut encoded = message::<wire::envelope::Owned>();
    let mut builder: wire::envelope::Builder<'_> = encoded.init_root();
    match &envelope.target {
        Target::Room => builder.reborrow().init_target().set_room(()),
        Target::Shard(name) => builder.reborrow().init_target().set_shard(name.as_str()),
    }
    write_request(builder.reborrow().init_request(), &envelope.request)?;
    if let Some(timeout) = envelope.timeout {
        builder.init_timeout().set_value(timeout);
    }
    check_encoded_size!(encoded, MAX_MESSAGE);
    Ok(encoded)
}

pub(super) fn read_envelope(reader: wire::envelope::Reader<'_>) -> Result<Envelope> {
    check_size(reader.total_size().map_err(invalid)?, MAX_MESSAGE)?;
    // A missing envelope must not acquire the first command's default discriminant.
    if !reader.has_target() || !reader.has_request() {
        return Err(invalid("RPC request requires a target and command"));
    }
    let target = match reader
        .get_target()
        .map_err(invalid)?
        .which()
        .map_err(invalid)?
    {
        wire::target::Room(()) => Target::Room,
        wire::target::Shard(name) => Target::Shard(text(name)?),
    };
    let envelope = Envelope {
        target,
        request: read_request(reader.get_request().map_err(invalid)?)?,
        timeout: if reader.has_timeout() {
            Some(reader.get_timeout().map_err(invalid)?.get_value())
        } else {
            None
        },
    };
    envelope.validate()?;
    Ok(envelope)
}

pub(crate) fn write_countdown(
    mut builder: wire::countdown::Builder<'_>,
    value: &Countdown,
) -> Result<()> {
    builder.set_template(value.template.as_str());
    builder.set_delay(value.delay);
    builder.set_interval(value.interval);
    let mut budget = Budget::new(MAX_MESSAGE);
    let mut entries = builder.init_parameters(budget.entries(value.parameters.len())?);
    for (index, (name, parameter)) in (0..).zip(&value.parameters) {
        budget.take(8)?; // Union discriminant in addition to the two pointers.
        budget.text(name)?;
        budget.text(parameter.as_str())?;
        let mut entry = entries.reborrow().get(index);
        entry.set_name(name.as_str());
        match parameter {
            CountdownParameter::Text(text) => entry.set_text(text.as_str()),
            CountdownParameter::Number(number) => entry.set_decimal(number.as_str()),
        }
    }
    Ok(())
}

pub(crate) fn read_countdown(reader: wire::countdown::Reader<'_>) -> Result<Countdown> {
    use wire::countdown::parameter::Which;
    let entries = reader.get_parameters().map_err(invalid)?;
    let mut budget = Budget::new(MAX_MESSAGE);
    budget.entries(entries.len() as usize)?;
    let mut parameters = BTreeMap::new();
    for entry in entries {
        if !entry.has_name() {
            return Err(invalid("missing countdown parameter name"));
        }
        budget.take(8)?;
        let name = text(entry.get_name())?;
        budget.text(&name)?;
        let parameter = match entry.which().map_err(invalid)? {
            Which::Text(value) if entry.has_text() => CountdownParameter::Text(text(value)?),
            Which::Decimal(value) => {
                let value = value.map_err(invalid)?.to_str().map_err(invalid)?;
                let number = value.parse::<Number>().map_err(invalid)?;
                if number.as_str() != value || number.as_f64().is_none() {
                    return Err(invalid("invalid countdown number"));
                }
                CountdownParameter::Number(number)
            }
            _ => return Err(invalid("missing countdown parameter value")),
        };
        budget.text(parameter.as_str())?;
        if parameters.insert(name, parameter).is_some() {
            return Err(invalid("duplicate countdown parameter"));
        }
    }
    Ok(Countdown {
        template: text(reader.get_template())?,
        delay: reader.get_delay(),
        interval: reader.get_interval(),
        parameters,
    })
}

macro_rules! error_codes {
    ($($variant:ident),* $(,)?) => {
        pub(crate) fn write_error_code(code: ErrorCode) -> wire::ErrorCode {
            match code { $(ErrorCode::$variant => wire::ErrorCode::$variant),* }
        }
        pub(crate) fn read_error_code(code: wire::ErrorCode) -> ErrorCode {
            match code { $(wire::ErrorCode::$variant => ErrorCode::$variant),* }
        }
    };
}

error_codes! {
    Invalid, NotReady, Busy, Unsupported, NotFound, Conflict, PartialFailure, Unknown,
    Transport, Timeout, Overflow, StaleReference, Lua, Protocol, Internal,
}

/// A decoded application error confirms a reply just as a decoded value does.
pub(super) fn read_outcome(reader: outcome::Reader<'_>) -> Result<Result<RoomReply>> {
    check_size(reader.total_size().map_err(transport)?, MAX_OUTCOME)?;
    match reader.which().map_err(transport)? {
        outcome::Reply(value) if reader.has_reply() => {
            super::reply::read(value.map_err(transport)?)
                .map(Ok)
                .map_err(|error| {
                    Error::new(ErrorCode::Protocol, format!("invalid Agent reply: {error}"))
                })
        }
        outcome::Error(error) if reader.has_error() => {
            super::failure::read_error(error.map_err(transport)?, &mut Budget::new(MAX_OUTCOME))
                .map(Err)
                .map_err(|error| {
                    Error::new(ErrorCode::Protocol, format!("invalid Agent error: {error}"))
                })
        }
        _ => Err(transport("RPC reply has no result or error")),
    }
}

pub(super) fn encode_outcome(result: &Result<RoomReply>) -> Result<TypedBuilder<outcome::Owned>> {
    let mut encoded = message::<outcome::Owned>();
    let builder = encoded.init_root();
    match result {
        Ok(value) => super::reply::write(builder.init_reply(), value),
        Err(error) => {
            super::failure::write_error(builder.init_error(), error, &mut Budget::new(MAX_OUTCOME))
        }
    }
    .map_err(|error| error.downcast::<Error>().unwrap_or_else(Error::internal))?;
    check_encoded_size!(encoded, MAX_OUTCOME);
    Ok(encoded)
}

macro_rules! request_codec {
    (
        unit { $($u_var:ident => $u_set:ident),* $(,)? }
        source { $($s_var:ident => $s_init:ident, $s_has:ident),* $(,)? }
        userid { $($id_var:ident => $id_init:ident, $id_has:ident),* $(,)? }
        fields {
            $($var:ident => $init:ident, $has:ident {
                $($field:ident: $kind:ident($($accessor:ident),+)),* $(,)?
            }),* $(,)?
        }
    ) => {
        pub(crate) fn write_request(mut builder: wire::request::Builder<'_>, request: &Request) -> Result<()> {
            match request {
                $(Request::$u_var {} => builder.$u_set(()),)*
                $(Request::$s_var { source } => builder.$s_init().set_source(source.as_str()),)*
                $(Request::$id_var { userid } => builder.$id_init().set_userid(userid.as_str()),)*
                $(Request::$var { $($field),* } => {
                    let mut args = builder.$init();
                    $(request_codec!(@write args, $field, $kind($($accessor),+));)*
                })*
                Request::EditConfiguration { changes, unset } => {
                    write_edits(builder.init_edit_configuration(), changes, unset)?;
                }
            }
            Ok(())
        }

        pub(crate) fn read_request(reader: wire::request::Reader<'_>) -> Result<Request> {
            use wire::request::Which;
            Ok(match reader.which().map_err(invalid)? {
                $(Which::$u_var(()) => Request::$u_var {},)*
                $(Which::$s_var(args) if reader.$s_has() => Request::$s_var {
                    source: text(args.map_err(invalid)?.get_source())?,
                },)*
                $(Which::$id_var(args) if reader.$id_has() => Request::$id_var {
                    userid: text(args.map_err(invalid)?.get_userid())?,
                },)*
                $(Which::$var(args) if reader.$has() => {
                    let args = args.map_err(invalid)?;
                    Request::$var {
                        $($field: request_codec!(@read args, $kind($($accessor),+))),*
                    }
                })*
                Which::EditConfiguration(args) if reader.has_edit_configuration() => {
                    read_edits(args.map_err(invalid)?)?
                }
                _ => return Err(invalid("missing RPC command arguments")),
            })
        }
    };
    (@write $args:ident, $val:ident, scalar($set:ident, $_get:ident)) => {
        $args.$set(*$val);
    };
    (@write $args:ident, $val:ident, text($set:ident, $_get:ident)) => {
        $args.$set($val.as_str());
    };
    (@write $args:ident, $val:ident, opt_text($set:ident, $_has:ident, $_get:ident)) => {
        if let Some(value) = $val {
            $args.$set(value.as_str());
        }
    };
    (@write $args:ident, $val:ident, opt_box($init:ident, $_has:ident, $_get:ident)) => {
        if let Some(value) = $val {
            $args.reborrow().$init().set_value(*value);
        }
    };
    (@write $args:ident, $val:ident, opt_countdown($init:ident, $_has:ident, $_get:ident)) => {
        if let Some(value) = $val {
            write_countdown($args.reborrow().$init(), value)?;
        }
    };
    (@write $args:ident, $val:ident, policy($init:ident, $_has:ident, $_get:ident)) => {
        policy::write_policy($args.reborrow().$init(), $val).map_err(invalid)?;
    };
    (@write $args:ident, $val:ident, cluster($init:ident, $_has:ident, $_get:ident)) => {
        write_dynamic($args.reborrow().$init(), &$val.as_value(), MAX_MESSAGE)?;
    };
    (@read $args:ident, scalar($_set:ident, $get:ident)) => {
        $args.$get()
    };
    (@read $args:ident, text($_set:ident, $get:ident)) => {
        text($args.$get())?
    };
    (@read $args:ident, opt_text($_set:ident, $has:ident, $get:ident)) => {
        if $args.$has() { Some(text($args.$get())?) } else { None }
    };
    (@read $args:ident, opt_box($_init:ident, $has:ident, $get:ident)) => {
        if $args.$has() { Some($args.$get().map_err(invalid)?.get_value()) } else { None }
    };
    (@read $args:ident, opt_countdown($_init:ident, $has:ident, $get:ident)) => {
        if $args.$has() { Some(read_countdown($args.$get().map_err(invalid)?)?) } else { None }
    };
    (@read $args:ident, policy($_init:ident, $has:ident, $get:ident)) => {{
        if !$args.$has() {
            return Err(invalid("missing RPC policy"));
        }
        policy::read_policy($args.$get().map_err(invalid)?).map_err(invalid)?
    }};
    (@read $args:ident, cluster($_init:ident, $has:ident, $get:ident)) => {{
        if !$args.$has() {
            return Err(invalid("missing RPC cluster configuration"));
        }
        let value = read_value($args.$get().map_err(invalid)?)?;
        Box::new(crate::settings::ClusterConfig::from_value(value).map_err(invalid)?)
    }};
}

fn edit_budget(changes: usize, unset: usize) -> Result<Budget> {
    let mut budget = Budget::new(MAX_MESSAGE);
    budget.list(changes, size_of::<(String, Value)>())?;
    budget.list(unset, size_of::<String>())?;
    // Each change has two pointers, each unset has one.
    budget.take(changes * 16 + unset * 8)?;
    Ok(budget)
}

fn write_edits(
    mut args: wire::request::edit_configuration_arguments::Builder<'_>,
    changes: &[(String, Value)],
    unset: &[String],
) -> Result<()> {
    let mut budget = edit_budget(changes.len(), unset.len())?;
    let mut entries = args.reborrow().init_changes(changes.len() as u32);
    for (index, (pointer, value)) in (0..).zip(changes) {
        budget.text(pointer)?;
        let mut change = entries.reborrow().get(index);
        change.set_pointer(pointer.as_str());
        write_value(change.init_value(), value, &mut budget, 0)?;
    }
    for pointer in unset {
        budget.text(pointer)?;
    }
    args.set_unset(unset).map_err(invalid)
}

fn read_edit_pointer(
    value: capnp::Result<capnp::text::Reader<'_>>,
    budget: &mut Budget,
) -> Result<String> {
    let pointer = value.map_err(invalid)?.to_str().map_err(invalid)?;
    if pointer.is_empty() {
        return Err(invalid("missing RPC configuration pointer"));
    }
    budget.text(pointer)?;
    Ok(pointer.to_owned())
}

fn read_edits(args: wire::request::edit_configuration_arguments::Reader<'_>) -> Result<Request> {
    let entries = args.get_changes().map_err(invalid)?;
    let pointers = args.get_unset().map_err(invalid)?;
    let mut budget = edit_budget(entries.len() as usize, pointers.len() as usize)?;
    let mut changes = Vec::with_capacity(entries.len() as usize);
    for change in entries {
        if !change.has_pointer() || !change.has_value() {
            return Err(invalid("missing RPC configuration pointer or value"));
        }
        let pointer = read_edit_pointer(change.get_pointer(), &mut budget)?;
        let value = read_value_with_budget(change.get_value().map_err(invalid)?, &mut budget, 0)?;
        changes.push((pointer, value));
    }
    let unset = pointers
        .iter()
        .map(|pointer| read_edit_pointer(pointer, &mut budget))
        .collect::<Result<_>>()?;
    Ok(Request::EditConfiguration { changes, unset })
}

request_codec! {
    unit {
        Status => set_status,
        Start => set_start,
        Kill => set_kill,
        ReadConfiguration => set_read_configuration,
        Save => set_save,
        SaveMapSnapshot => set_save_map_snapshot,
        Reset => set_reset,
        Health => set_health,
        Presence => set_presence,
        Room => set_room,
        World => set_world,
        Runtime => set_runtime,
        Mods => set_mods,
        ConnectedShards => set_connected_shards,
        ListPlayers => set_list_players,
        Blocklist => set_blocklist,
        ReadPermissions => set_read_permissions,
        VoteCommands => set_vote_commands,
        GetVote => set_get_vote,
        CancelVote => set_cancel_vote,
    }
    source {
        Execute => init_execute, has_execute,
        ExecuteJson => init_execute_json, has_execute_json,
        Evaluate => init_evaluate, has_evaluate,
        ExecuteAll => init_execute_all, has_execute_all,
    }
    userid {
        GetPlayer => init_get_player, has_get_player,
        Inventory => init_inventory, has_inventory,
        Kick => init_kick, has_kick,
        IsBlocked => init_is_blocked, has_is_blocked,
        Unban => init_unban, has_unban,
        IsAdmin => init_is_admin, has_is_admin,
        KillPlayer => init_kill_player, has_kill_player,
        Revive => init_revive, has_revive,
        Despawn => init_despawn, has_despawn,
        IsWhitelisted => init_is_whitelisted, has_is_whitelisted,
        Whitelist => init_whitelist, has_whitelist,
        Unwhitelist => init_unwhitelist, has_unwhitelist,
    }
    fields {
        Stop => init_stop, has_stop {
            notice: opt_countdown(init_notice, has_notice, get_notice),
        },
        GentlemanShutdown => init_gentleman_shutdown, has_gentleman_shutdown {
            message: text(set_message, get_message),
            interval: scalar(set_interval, get_interval),
            delay: scalar(set_delay, get_delay),
        },
        Restart => init_restart, has_restart {
            notice: opt_countdown(init_notice, has_notice, get_notice),
        },
        UpdateMods => init_update_mods, has_update_mods {
            restart: scalar(set_restart, get_restart),
            notice: opt_countdown(init_notice, has_notice, get_notice),
        },
        Configure => init_configure, has_configure {
            configuration: cluster(init_configuration, has_configuration, get_configuration),
            replace_permissions: scalar(set_replace_permissions, get_replace_permissions),
        },
        SetPolicy => init_set_policy, has_set_policy {
            policy: policy(init_policy, has_policy, get_policy),
        },
        Announce => init_announce, has_announce {
            message: text(set_message, get_message),
            count: scalar(set_count, get_count),
            interval: scalar(set_interval, get_interval),
        },
        Pause => init_pause, has_pause {
            paused: scalar(set_paused, get_paused),
        },
        Rollback => init_rollback, has_rollback {
            count: scalar(set_count, get_count),
        },
        Regenerate => init_regenerate, has_regenerate {
            expected_session_id: opt_text(set_expected_session_id, has_expected_session_id, get_expected_session_id),
            require_empty: opt_box(init_require_empty, has_require_empty, get_require_empty),
        },
        RegenerateShard => init_regenerate_shard, has_regenerate_shard {
            preserve_settings: scalar(set_preserve_settings, get_preserve_settings),
        },
        Snapshots => init_snapshots, has_snapshots {
            limit: scalar(set_limit, get_limit),
            before: opt_box(init_before, has_before, get_before),
        },
        RollbackToDay => init_rollback_to_day, has_rollback_to_day {
            day: scalar(set_day, get_day),
        },
        RollbackToSnapshot => init_rollback_to_snapshot, has_rollback_to_snapshot {
            session_id: text(set_session_id, get_session_id),
            snapshot_id: scalar(set_snapshot_id, get_snapshot_id),
        },
        Ban => init_ban, has_ban {
            userid: text(set_userid, get_userid),
            seconds: opt_box(init_seconds, has_seconds, get_seconds),
        },
        SetAdmin => init_set_admin, has_set_admin {
            userid: text(set_userid, get_userid),
            enabled: scalar(set_enabled, get_enabled),
        },
        SetVitals => init_set_vitals, has_set_vitals {
            userid: text(set_userid, get_userid),
            health: opt_box(init_health, has_health, get_health),
            hunger: opt_box(init_hunger, has_hunger, get_hunger),
            sanity: opt_box(init_sanity, has_sanity, get_sanity),
            temperature: opt_box(init_temperature, has_temperature, get_temperature),
            moisture: opt_box(init_moisture, has_moisture, get_moisture),
        },
        Migrate => init_migrate, has_migrate {
            userid: text(set_userid, get_userid),
            shard_id: text(set_shard_id, get_shard_id),
            portal_id: scalar(set_portal_id, get_portal_id),
        },
        Teleport => init_teleport, has_teleport {
            userid: text(set_userid, get_userid),
            x: scalar(set_x, get_x),
            y: scalar(set_y, get_y),
            z: scalar(set_z, get_z),
        },
        Give => init_give, has_give {
            userid: text(set_userid, get_userid),
            item: text(set_item, get_item),
            count: scalar(set_count, get_count),
        },
        Remove => init_remove, has_remove {
            userid: text(set_userid, get_userid),
            item: text(set_item, get_item),
            count: scalar(set_count, get_count),
        },
        StartVote => init_start_vote, has_start_vote {
            command: text(set_command, get_command),
            starter_userid: text(set_starter_userid, get_starter_userid),
            target_userid: opt_text(set_target_userid, has_target_userid, get_target_userid),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn countdown_parameters_preserve_decimal_precision_and_text() {
        let value: Value = serde_json::from_str(
            r#"{
            "template":"{n} {d} {text}",
            "parameters":{"n":18446744073709551616,"d":0.123456789012345678901,"text":"007"}
        }"#,
        )
        .unwrap();
        let notice = serde_json::from_value(value.clone()).unwrap();
        let mut encoded = message::<wire::countdown::Owned>();
        write_countdown(encoded.init_root(), &notice).unwrap();
        let restored = read_countdown(encoded.get_root_as_reader().unwrap()).unwrap();
        assert_eq!(json!(restored.parameters), value["parameters"]);
        assert_eq!(
            crate::policy::render_countdown(&restored, 0.0).unwrap(),
            "18446744073709551616 0.123456789012345678901 007"
        );
        for invalid in [json!(null), json!(false), json!([]), json!({})] {
            assert!(serde_json::from_value::<CountdownParameter>(invalid).is_err());
        }
    }

    #[test]
    fn countdown_rejects_duplicate_missing_and_nonfinite_wire_parameters() {
        let mut encoded = message::<wire::countdown::Owned>();
        for count in [1, 2] {
            let mut root = encoded.init_root();
            root.set_template("{x}");
            let mut entries = root.init_parameters(count);
            for i in 0..count {
                let mut entry = entries.reborrow().get(i);
                entry.set_name("x");
                if count == 2 {
                    entry.set_text("a");
                }
            }
            assert!(read_countdown(encoded.get_root_as_reader().unwrap()).is_err());
        }
        let mut root = encoded.init_root();
        root.set_template("{x}");
        let mut entry = root.init_parameters(1).get(0);
        entry.set_name("x");
        entry.set_decimal("1e+999");
        assert!(read_countdown(encoded.get_root_as_reader().unwrap()).is_err());
    }

    #[test]
    fn numbers_and_empty_values_survive_native_encoding() {
        let exact = "[-0,0.10000000000000001,18446744073709551616]";
        let value = json!({
            "empty": [null, false, 0, "", [], {}],
            "numbers": [i64::MIN, u64::MAX, 9_007_199_254_740_993_u64, 0.25, -0.0],
            "exact": serde_json::from_str::<Value>(exact).unwrap(),
            "large": "123456789012345678901234567890".parse::<Number>().unwrap(),
            "decimal": "0.12345678901234567890123456789".parse::<Number>().unwrap(),
            "text": "洞穴\u{0}🌲",
        });
        let encoded = encode_value(&value, MAX_MESSAGE).unwrap();
        let bytes = capnp::serialize::write_message_to_words(encoded.message.borrow_inner());
        let reader =
            capnp::serialize::read_message(&bytes[..], super::super::reader_options(MAX_MESSAGE))
                .unwrap();
        let restored = read_value(reader.get_root().unwrap()).unwrap();
        assert_eq!(restored, value);
        assert_eq!(restored["exact"].to_string(), exact);
        assert!(restored["numbers"][4].as_f64().unwrap().is_sign_negative());

        let scalar = encode_value(&json!(0.25), MAX_MESSAGE).unwrap();
        assert!(matches!(
            scalar
                .message
                .get_root_as_reader()
                .unwrap()
                .which()
                .unwrap(),
            wire::value::Float(0.25)
        ));
        let integer = encode_value(&json!(u64::MAX), MAX_MESSAGE).unwrap();
        assert!(matches!(
            integer
                .message
                .get_root_as_reader()
                .unwrap()
                .which()
                .unwrap(),
            wire::value::Unsigned(u64::MAX)
        ));
    }

    #[test]
    fn a_missing_batch_is_not_an_empty_stream() {
        let mut response = message::<wire::subscription::next_results::Owned>();
        assert_eq!(
            read_batch(response.init_root().into_reader())
                .unwrap_err()
                .code,
            ErrorCode::Transport
        );
        response.init_root().init_batch().set_closed(true);
        let batch = read_batch(response.get_root_as_reader().unwrap()).unwrap();
        assert!(batch.closed && batch.records.is_empty());
    }

    #[test]
    fn only_explicit_outcomes_confirm_a_reply() {
        let mut missing = message::<crate::room_rpc_capnp::room::call_results::Owned>();
        let mut empty = message::<crate::room_rpc_capnp::room::call_results::Owned>();
        for outcome in [
            missing.init_root().into_reader().get_result().unwrap(),
            empty.init_root().init_result().into_reader(),
        ] {
            assert_eq!(
                read_outcome(outcome).unwrap_err().code,
                ErrorCode::Transport
            );
        }

        let encoded = encode_outcome(&Ok(RoomReply::Done)).unwrap();
        assert!(matches!(
            read_outcome(encoded.get_root_as_reader().unwrap()),
            Ok(Ok(RoomReply::Done))
        ));
        let error = transport("dispatcher closed");
        let encoded = encode_outcome(&Err(error.clone())).unwrap();
        assert_eq!(
            read_outcome(encoded.get_root_as_reader().unwrap())
                .unwrap()
                .unwrap_err(),
            error
        );
    }

    #[test]
    fn malformed_native_fields_are_rejected_before_dispatch() {
        let mut empty = message::<wire::envelope::Owned>();
        empty.init_root();
        assert_eq!(
            read_envelope(empty.get_root_as_reader().unwrap())
                .unwrap_err()
                .code,
            ErrorCode::Invalid
        );

        let mut invalid_timeout =
            encode_envelope(&Envelope::new(Target::Room, Request::Status {}).unwrap()).unwrap();
        invalid_timeout
            .get_root()
            .unwrap()
            .init_timeout()
            .set_value(f64::NAN);
        assert_eq!(
            read_envelope(invalid_timeout.get_root_as_reader().unwrap())
                .unwrap_err()
                .code,
            ErrorCode::Invalid
        );

        let mut duplicate = message::<wire::value::Owned>();
        let mut entries = duplicate.init_root().init_object(2);
        for index in 0..2 {
            let mut entry = entries.reborrow().get(index);
            entry.set_key("same");
            entry.init_value().set_unsigned(u64::from(index));
        }
        assert_eq!(
            read_value(duplicate.get_root_as_reader().unwrap())
                .unwrap_err()
                .code,
            ErrorCode::Invalid
        );
        let mut non_finite = message::<wire::value::Owned>();
        non_finite.init_root().set_float(f64::INFINITY);
        assert_eq!(
            read_value(non_finite.get_root_as_reader().unwrap())
                .unwrap_err()
                .code,
            ErrorCode::Invalid
        );
    }

    #[test]
    fn native_limits_include_nested_containers() {
        let mut nested = Value::Null;
        for _ in 0..MAX_DEPTH {
            nested = json!({"next": nested});
        }
        let encoded = encode_value(&nested, MAX_MESSAGE).unwrap();
        let bytes = capnp::serialize::write_message_to_words(encoded.message.borrow_inner());
        let reader =
            capnp::serialize::read_message(&bytes[..], super::super::reader_options(MAX_MESSAGE))
                .unwrap();
        assert_eq!(read_value(reader.get_root().unwrap()).unwrap(), nested);

        for invalid in [
            json!({"next": nested}),
            json!("x".repeat(MAX_MESSAGE)),
            json!(vec![false; MAX_MESSAGE / 8]),
        ] {
            assert_eq!(
                encode_value(&invalid, MAX_MESSAGE).err().unwrap().code,
                ErrorCode::Overflow
            );
        }

        let mut encoded = message::<wire::value::Owned>();
        let mut node = encoded.init_root();
        for _ in 0..=MAX_DEPTH {
            node = node.init_list(1).get(0);
        }
        node.set_null(());
        assert_eq!(
            read_value(encoded.get_root_as_reader().unwrap())
                .unwrap_err()
                .code,
            ErrorCode::Overflow
        );
    }

    #[test]
    fn compact_lists_cannot_bypass_decoded_value_limits() {
        // Cap'n Proto can upgrade a void list to default-valued structs.
        // This four-word value expands to more than 1 MiB of native Value structs.
        let mut bytes = Vec::from([0_u8, 0, 0, 0, 4, 0, 0, 0]);
        for word in [0x0001_0002_0000_0000_u64, 6, 0, (100_000_u64 << 35) | 1] {
            bytes.extend_from_slice(&word.to_le_bytes());
        }
        let reader =
            capnp::serialize::read_message(&bytes[..], super::super::reader_options(MAX_MESSAGE))
                .unwrap();
        let value = reader.get_root::<wire::value::Reader<'_>>().unwrap();
        check_size(value.total_size().unwrap(), MAX_MESSAGE).unwrap();
        assert_eq!(read_value(value).unwrap_err().code, ErrorCode::Overflow);
        let wire::value::List(values) = value.which().unwrap() else {
            panic!("expected a compact list");
        };
        assert_eq!(
            read_values(values.unwrap()).unwrap_err().code,
            ErrorCode::Overflow
        );
    }

    #[test]
    fn rollback_needs_an_explicit_argument_struct() {
        let mut encoded = message::<wire::request::Owned>();
        let capnp::dynamic_value::Builder::Struct(mut fields) = encoded.init_root().into() else {
            unreachable!()
        };
        fields.clear_named("rollback").unwrap();
        let request = encoded.get_root_as_reader().unwrap();
        assert!(matches!(request.which(), Ok(wire::request::Rollback(_))));
        assert_eq!(read_request(request).unwrap_err().code, ErrorCode::Invalid);
    }

    #[test]
    fn configure_rejects_missing_and_invalid_cluster_data_before_dispatch() {
        let mut encoded = message::<wire::request::Owned>();
        encoded.init_root().init_configure();
        assert_eq!(
            read_request(encoded.get_root_as_reader().unwrap())
                .unwrap_err()
                .code,
            ErrorCode::Invalid
        );
        write_dynamic(
            encoded.init_root().init_configure().init_configuration(),
            &json!({"shards":{"Master":{"settings":[]}}}),
            MAX_MESSAGE,
        )
        .unwrap();
        assert_eq!(
            read_request(encoded.get_root_as_reader().unwrap())
                .unwrap_err()
                .code,
            ErrorCode::Invalid
        );
    }

    #[test]
    fn configuration_edits_preserve_order_duplicates_and_explicit_nulls() {
        let edit = Request::EditConfiguration {
            changes: vec![
                ("/cluster/settings/cluster_name".into(), json!("森林")),
                (
                    "/policy/schedule/-".into(),
                    json!({"start":"01:00","end":"08:00"}),
                ),
                ("/cluster/settings/cluster_name".into(), Value::Null),
            ],
            unset: vec!["/policy/schedule/1".into(), "/policy/schedule/0".into()],
        };
        let envelope = Envelope::new(Target::Room, edit).unwrap();
        let encoded = encode_envelope(&envelope).unwrap();
        assert_eq!(
            read_envelope(encoded.get_root_as_reader().unwrap()).unwrap(),
            envelope
        );
    }

    #[test]
    fn configuration_edits_require_pointers_and_explicit_values() {
        let mut encoded = message::<wire::request::Owned>();
        for missing_value in [true, false] {
            let mut change = encoded
                .init_root()
                .init_edit_configuration()
                .init_changes(1)
                .get(0);
            if missing_value {
                change.set_pointer("/policy");
            } else {
                change.init_value().set_null(());
            }
            assert_eq!(
                read_request(encoded.get_root_as_reader().unwrap())
                    .unwrap_err()
                    .code,
                ErrorCode::Invalid
            );
        }
        encoded.init_root().init_edit_configuration().init_unset(1);
        assert_eq!(
            read_request(encoded.get_root_as_reader().unwrap())
                .unwrap_err()
                .code,
            ErrorCode::Invalid
        );
    }

    #[test]
    fn configuration_edit_counts_are_checked_before_reading_entries() {
        for (changes, unset) in [(50_000, 0), (0, 100_000)] {
            let mut encoded = message::<wire::request::Owned>();
            let mut args = encoded.init_root().init_edit_configuration();
            args.reborrow().init_changes(changes);
            args.init_unset(unset);
            let request = encoded.get_root_as_reader().unwrap();
            check_size(request.total_size().unwrap(), MAX_MESSAGE).unwrap();
            assert_eq!(read_request(request).unwrap_err().code, ErrorCode::Overflow);
        }
    }

    #[test]
    fn gentleman_shutdown_wire_defaults_match_the_sdk() {
        let mut encoded = message::<wire::request::Owned>();
        encoded.init_root().init_gentleman_shutdown();
        assert_eq!(
            read_request(encoded.get_root_as_reader().unwrap()).unwrap(),
            Request::gentleman_shutdown()
        );
    }

    #[test]
    fn native_defaults_preserve_settings() {
        let mut encoded = message::<wire::envelope::Owned>();
        let mut envelope = encoded.init_root();
        envelope.reborrow().init_target().set_shard("Caves");
        envelope.init_request().init_regenerate_shard();
        let request = read_envelope(encoded.get_root_as_reader().unwrap())
            .unwrap()
            .request;
        assert_eq!(
            request,
            Request::RegenerateShard {
                preserve_settings: true
            }
        );
    }
}
