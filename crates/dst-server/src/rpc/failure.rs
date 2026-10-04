//! The Agent preserves typed causes. Only public fields also travel through the Host.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail, ensure};

use super::{
    codec::{Budget, read_error_code, read_value_with_budget, write_error_code, write_value},
    reply::{read_exit, read_stop, write_exit, write_stop},
};
use crate::{
    configuration::validate_shard_name,
    driver::{ControlFailureReason, DriverError, DriverErrorCode},
    model::{Error, ErrorCode, ErrorContext, Outcome, PublicError, identifier},
    process::ExitSummary,
    remote::{optional_text, room, text, wire_enum},
    room_capnp::{driver_error, error, error_context, public_error},
};

wire_enum!(
    DriverErrorCode,
    driver_error::Code,
    InvalidRequest,
    NotReady,
    Busy,
    Unsupported,
    NotFound,
    StaleReference,
    Lua,
    Unknown,
    Timeout,
    Transport,
    Protocol,
);
wire_enum!(
    ControlFailureReason,
    driver_error::ControlFailureReason,
    Json,
    Identity,
    Generation,
    Bootstrap,
    Rpc,
    Control,
    Lifecycle,
    Length,
    Transport,
    InvalidFrame,
);

pub(crate) fn oversized_reply() -> Error {
    Error::new(ErrorCode::Overflow, "RPC reply too large").with_public(PublicError {
        operation_succeeded: Some(true),
        ..Default::default()
    })
}

/// Keep the confirmed write outcome even when the diagnostics do not fit.
pub(crate) fn compact_error(error: &Error) -> Error {
    let fallback = Error::new(error.code, "RPC error details unavailable");
    let Some(details) = error.public() else {
        return fallback;
    };
    let status = PublicError {
        applied: details.applied,
        submitted: details.submitted,
        operation_succeeded: details.operation_succeeded,
        ..Default::default()
    };
    if status == PublicError::default() {
        fallback
    } else {
        fallback.with_public(status)
    }
}

pub(crate) fn write_public(
    mut out: public_error::Builder<'_>,
    details: &PublicError,
) -> Result<()> {
    if let Some(number) = details.number {
        out.reborrow().init_number().set_value(room(number)?.into());
    }
    if let Some(action) = &details.action {
        out.set_action(action.as_str());
    }
    if let Some(stage) = &details.stage {
        out.set_stage(stage.as_str());
    }
    if let Some(submitted) = details.submitted {
        out.reborrow().init_submitted().set_value(submitted);
    }
    if let Some(applied) = details.applied {
        out.reborrow().init_applied().set_value(applied);
    }
    if let Some(field) = &details.field {
        out.set_field(field.as_str());
    }
    if let Some(id) = &details.operation_id {
        out.set_operation_id(id.as_str());
    }
    if let Some(succeeded) = details.operation_succeeded {
        out.init_operation_succeeded().set_value(succeeded);
    }
    Ok(())
}

pub(crate) fn read_public(input: public_error::Reader<'_>) -> Result<PublicError> {
    Ok(PublicError {
        number: if input.has_number() {
            Some(room(input.get_number()?.get_value().try_into()?)?)
        } else {
            None
        },
        action: optional_text(input.has_action(), input.get_action())?,
        stage: optional_text(input.has_stage(), input.get_stage())?,
        submitted: input
            .has_submitted()
            .then_some(input.get_submitted()?.get_value()),
        applied: input
            .has_applied()
            .then_some(input.get_applied()?.get_value()),
        field: optional_text(input.has_field(), input.get_field())?,
        operation_id: optional_text(input.has_operation_id(), input.get_operation_id())?,
        operation_succeeded: input
            .has_operation_succeeded()
            .then_some(input.get_operation_succeeded()?.get_value()),
    })
}

fn public_size(details: &PublicError, budget: &mut Budget) -> Result<()> {
    budget.take(size_of::<PublicError>())?;
    for value in [
        &details.action,
        &details.stage,
        &details.field,
        &details.operation_id,
    ]
    .into_iter()
    .flatten()
    {
        budget.text(value)?;
    }
    Ok(())
}

fn driver_size(error: &DriverError, budget: &mut Budget) -> Result<()> {
    budget.take(size_of::<DriverError>())?;
    budget.text(&error.message)?;
    if let Some(id) = &error.request_id {
        budget.text(id)?;
    }
    Ok(())
}

fn check_command(command: &str, budget: &mut Budget) -> Result<()> {
    identifier("command", command)?;
    budget.text(command)?;
    Ok(())
}

fn check_shard(shard: &str, budget: &mut Budget) -> Result<()> {
    validate_shard_name(shard)?;
    budget.text(shard)?;
    Ok(())
}

pub(crate) fn write_error(
    mut out: error::Builder<'_>,
    error: &Error,
    budget: &mut Budget,
) -> Result<()> {
    budget.take(24)?;
    budget.text(&error.message)?;
    out.set_code(write_error_code(error.code));
    out.set_message(error.message.as_str());
    write_context(out.init_context(), &error.context, budget)
}

fn write_context(
    mut out: error_context::Builder<'_>,
    context: &ErrorContext,
    budget: &mut Budget,
) -> Result<()> {
    budget.nested(|budget| {
        budget.take(size_of::<ErrorContext>())?;
        match context {
            ErrorContext::Empty => out.set_empty(()),
            ErrorContext::Diagnostic(value) => {
                write_value(out.init_diagnostic(), value, budget, 0)?
            }
            ErrorContext::Local(_) => {
                let value = context.diagnostic().context("missing local diagnostic")?;
                write_value(out.init_diagnostic(), &value, budget, 0)?;
            }
            ErrorContext::Public(details) => {
                public_size(details, budget)?;
                write_public(out.init_public(), details)?;
            }
            ErrorContext::Shutdown => out.set_shutdown(()),
            ErrorContext::Driver(error) => {
                driver_size(error, budget)?;
                let mut driver = out.init_driver();
                driver.set_code(error.code.into());
                driver.set_message(error.message.as_str());
                if let Some(id) = &error.request_id {
                    driver.set_request_id(id.as_str());
                }
                driver.set_written(error.written);
                driver.set_accepted(error.accepted);
                if let Some(reason) = error.reason {
                    driver.init_reason().set_value(reason.into());
                }
            }
            ErrorContext::Check {
                command,
                shards,
                cause,
            } => {
                check_command(command, budget)?;
                budget.take(shards.len().saturating_mul(size_of::<String>()))?;
                let mut check = out.init_check();
                check.set_command(command.as_str());
                let mut names = check.reborrow().init_shards(shards.len().try_into()?);
                for (index, shard) in (0..).zip(shards) {
                    check_shard(shard, budget)?;
                    names.set(index, shard.as_str());
                }
                write_context(check.init_cause(), cause, budget)?;
            }
            ErrorContext::Health(failures) => {
                let mut rows = out.init_health(budget.entries(failures.len())?);
                for (index, (shard, error)) in (0..).zip(failures) {
                    check_shard(shard, budget)?;
                    let mut row = rows.reborrow().get(index);
                    row.set_shard(shard.as_str());
                    write_error(row.init_error(), error, budget)?;
                }
            }
            ErrorContext::Unconfirmed {
                command,
                shard,
                cause,
                dispatch,
            } => {
                check_command(command, budget)?;
                check_shard(shard, budget)?;
                let mut result = out.init_unconfirmed();
                result.set_command(command.as_str());
                result.set_shard(shard.as_str());
                write_error(result.reborrow().init_cause(), cause, budget)?;
                if let Some(error) = dispatch {
                    write_error(result.init_dispatch(), error, budget)?;
                }
            }
            ErrorContext::Stopped(result) => write_stop(out.init_stopped(), result, budget)?,
            ErrorContext::StopShard {
                stopped,
                force_requested,
                cause,
            } => {
                let mut result = out.init_stop_shard();
                if let Some(exit) = stopped {
                    budget.take(size_of::<ExitSummary>())?;
                    write_exit(result.reborrow().init_stopped(), exit, budget)?;
                }
                result.set_force_requested(*force_requested);
                write_context(result.init_cause(), cause, budget)?;
            }
            ErrorContext::Cleanup { cause, cleanup } => {
                let mut result = out.init_cleanup();
                write_context(result.reborrow().init_cause(), cause, budget)?;
                match cleanup.as_ref() {
                    Outcome::Success { value } => write_stop(result.init_stopped(), value, budget)?,
                    Outcome::Failure { error } => write_error(result.init_error(), error, budget)?,
                }
            }
        }
        Ok(())
    })
}

pub(crate) fn read_error(input: error::Reader<'_>, budget: &mut Budget) -> Result<Error> {
    ensure!(
        input.has_message() && input.has_context(),
        "incomplete Agent error"
    );
    budget.take(24)?;
    let message = input.get_message()?.to_str()?;
    budget.text(message)?;
    let code = read_error_code(input.get_code()?);
    Ok(Error::new(code, message).with_context(read_context(input.get_context()?, budget)?))
}

fn read_context(input: error_context::Reader<'_>, budget: &mut Budget) -> Result<ErrorContext> {
    use error_context::{Which, cleanup};
    budget.nested(|budget| {
        budget.take(size_of::<ErrorContext>())?;
        Ok(match input.which()? {
            Which::Empty(()) => ErrorContext::Empty,
            Which::Diagnostic(value) if input.has_diagnostic() => {
                ErrorContext::Diagnostic(read_value_with_budget(value?, budget, 0)?)
            }
            Which::Public(details) if input.has_public() => {
                let details = read_public(details?)?;
                public_size(&details, budget)?;
                ErrorContext::Public(Box::new(details))
            }
            Which::Shutdown(()) => ErrorContext::Shutdown,
            Which::Driver(driver) if input.has_driver() => {
                let driver = driver?;
                ensure!(driver.has_message(), "missing driver error message");
                let error = DriverError {
                    code: driver.get_code()?.into(),
                    message: text(driver.get_message())?,
                    request_id: optional_text(driver.has_request_id(), driver.get_request_id())?,
                    written: driver.get_written(),
                    accepted: driver.get_accepted(),
                    reason: if driver.has_reason() {
                        Some(driver.get_reason()?.get_value()?.into())
                    } else {
                        None
                    },
                };
                driver_size(&error, budget)?;
                ErrorContext::Driver(Box::new(error))
            }
            Which::Check(check) if input.has_check() => {
                let check = check?;
                ensure!(
                    check.has_command() && check.has_shards() && check.has_cause(),
                    "incomplete shard check"
                );
                let command = check.get_command()?.to_str()?;
                check_command(command, budget)?;
                let names = check.get_shards()?;
                budget.take((names.len() as usize).saturating_mul(size_of::<String>()))?;
                let mut shards = BTreeSet::new();
                for name in names {
                    let shard = name?.to_str()?;
                    check_shard(shard, budget)?;
                    ensure!(shards.insert(shard.to_owned()), "duplicate checked shard");
                }
                ErrorContext::Check {
                    command: command.to_owned(),
                    shards,
                    cause: Box::new(read_context(check.get_cause()?, budget)?),
                }
            }
            Which::Health(rows) if input.has_health() => {
                let rows = rows?;
                budget.entries(rows.len() as usize)?;
                let mut failures = BTreeMap::new();
                for row in rows {
                    ensure!(
                        row.has_shard() && row.has_error(),
                        "incomplete health error"
                    );
                    let shard = row.get_shard()?.to_str()?;
                    check_shard(shard, budget)?;
                    let error = read_error(row.get_error()?, budget)?;
                    ensure!(
                        failures.insert(shard.to_owned(), error).is_none(),
                        "duplicate health error"
                    );
                }
                ErrorContext::Health(failures)
            }
            Which::Unconfirmed(result) if input.has_unconfirmed() => {
                let result = result?;
                ensure!(
                    result.has_command() && result.has_shard() && result.has_cause(),
                    "incomplete unconfirmed command"
                );
                let command = result.get_command()?.to_str()?;
                let shard = result.get_shard()?.to_str()?;
                check_command(command, budget)?;
                check_shard(shard, budget)?;
                ErrorContext::Unconfirmed {
                    command: command.to_owned(),
                    shard: shard.to_owned(),
                    cause: Box::new(read_error(result.get_cause()?, budget)?),
                    dispatch: if result.has_dispatch() {
                        Some(Box::new(read_error(result.get_dispatch()?, budget)?))
                    } else {
                        None
                    },
                }
            }
            Which::Stopped(result) if input.has_stopped() => {
                ErrorContext::Stopped(Box::new(read_stop(result?, budget)?))
            }
            Which::StopShard(result) if input.has_stop_shard() => {
                let result = result?;
                ensure!(result.has_cause(), "missing shard stop cause");
                ErrorContext::StopShard {
                    stopped: if result.has_stopped() {
                        budget.take(size_of::<ExitSummary>())?;
                        Some(Box::new(read_exit(result.get_stopped()?, budget)?))
                    } else {
                        None
                    },
                    force_requested: result.get_force_requested(),
                    cause: Box::new(read_context(result.get_cause()?, budget)?),
                }
            }
            Which::Cleanup(result) if input.has_cleanup() => {
                let result = result?;
                ensure!(result.has_cause(), "missing cleanup cause");
                let cleanup = match result.which()? {
                    cleanup::Stopped(value) if result.has_stopped() => Outcome::Success {
                        value: read_stop(value?, budget)?,
                    },
                    cleanup::Error(error) if result.has_error() => Outcome::Failure {
                        error: read_error(error?, budget)?,
                    },
                    _ => bail!("missing cleanup outcome"),
                };
                ErrorContext::Cleanup {
                    cause: Box::new(read_context(result.get_cause()?, budget)?),
                    cleanup: Box::new(cleanup),
                }
            }
            _ => bail!("invalid or incomplete Agent error context"),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rpc::MAX_OUTCOME;
    use capnp::message::TypedBuilder;

    fn round_trip(error: &Error) -> Result<Error> {
        let mut message = capnp::message::Builder::new_default();
        write_error(message.init_root(), error, &mut Budget::new(MAX_OUTCOME))?;
        let bytes = capnp::serialize::write_message_to_words(&message);
        let reader = capnp::serialize::read_message(&bytes[..], Default::default())?;
        read_error(reader.get_root()?, &mut Budget::new(MAX_OUTCOME))
    }

    #[test]
    fn unconfirmed_commands_keep_both_failures_and_driver_receipts() -> Result<()> {
        let check =
            Error::new(ErrorCode::Timeout, "Caves not ready").with_context(ErrorContext::Check {
                command: "ready".into(),
                shards: BTreeSet::from(["Caves".into()]),
                cause: Box::default(),
            });
        let cause = Error::new(ErrorCode::Timeout, "health check failed").with_context(
            ErrorContext::Health(BTreeMap::from([("Caves".into(), check)])),
        );
        let dispatch = Error::new(ErrorCode::Protocol, "reply lost").with_context(
            ErrorContext::Driver(Box::new(DriverError {
                code: DriverErrorCode::Protocol,
                message: "reply lost".into(),
                request_id: Some("id".into()),
                written: true,
                accepted: false,
                reason: Some(ControlFailureReason::InvalidFrame),
            })),
        );
        let error = Error::new(ErrorCode::Unknown, "cannot confirm rollback").with_context(
            ErrorContext::Unconfirmed {
                command: "rollback".into(),
                shard: "Master".into(),
                cause: Box::new(cause),
                dispatch: Some(Box::new(dispatch)),
            },
        );
        assert_eq!(round_trip(&error)?, error);
        Ok(())
    }

    #[test]
    fn diagnostics_cannot_impersonate_shutdown_or_public_facts() -> Result<()> {
        for error in [
            Error::shutdown(ErrorCode::NotReady),
            Error::new(ErrorCode::Unknown, "failed").with_public(PublicError {
                number: Some(0),
                action: Some(String::new()),
                submitted: Some(false),
                operation_succeeded: Some(false),
                ..Default::default()
            }),
        ] {
            assert_eq!(round_trip(&error)?, error);
            let diagnostic =
                Error::new(error.code, error.message.clone()).with_details(error.details());
            let restored = round_trip(&diagnostic)?;
            assert_eq!(restored, diagnostic);
            assert!(!restored.is_shutdown() && restored.public().is_none());
        }
        Ok(())
    }

    #[test]
    fn rejects_missing_causes_duplicate_shards_and_deep_errors() -> Result<()> {
        let mut message = TypedBuilder::<error::Owned>::new_default();
        message.init_root().set_message("failed");
        assert!(read_error(message.get_root_as_reader()?, &mut Budget::new(MAX_OUTCOME)).is_err());
        let mut check = message.get_root()?.init_context().init_check();
        check.set_command("ready");
        check.reborrow().init_shards(1).set(0, "Caves");
        assert!(read_error(message.get_root_as_reader()?, &mut Budget::new(MAX_OUTCOME)).is_err());
        let mut check = message.get_root()?.init_context().init_check();
        check.set_command("ready");
        check.reborrow().init_cause().set_empty(());
        check.set_shards(&["Caves", "Caves"])?;
        assert!(read_error(message.get_root_as_reader()?, &mut Budget::new(MAX_OUTCOME)).is_err());

        let mut context = message.get_root()?.init_context();
        for _ in 0..20 {
            context = context.init_stop_shard().init_cause();
        }
        context.set_empty(());
        let error =
            read_error(message.get_root_as_reader()?, &mut Budget::new(MAX_OUTCOME)).unwrap_err();
        assert_eq!(error.downcast::<Error>()?.code, ErrorCode::Overflow);
        Ok(())
    }
}
