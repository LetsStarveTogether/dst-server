use anyhow::{Result, bail};
use capnp::message::TypedBuilder;

use super::{Command, history, optional_text, room, text};
use crate::{
    host::{ExportOptions, HostOperation, LifecycleOptions},
    host_capnp as wire,
    model::{self, Error, MAX_REQUEST_BYTES},
    rpc::{
        self,
        codec::{check_size, read_countdown, read_request, write_countdown, write_request},
        policy::{read_policy, write_policy},
    },
};

impl HostOperation {
    /// Check remote compatibility before queueing. Permissions are checked on the node.
    pub fn validate_remote(&self) -> Result<()> {
        let mut message = TypedBuilder::<wire::command::Owned>::new_default();
        // The room number occupies a fixed-width field for every target.
        write_operation(message.init_root().init_operate(), self).map_err(invalid)?;
        checked_reader(&message)?;
        Ok(())
    }
}

pub(super) fn invalid(error: anyhow::Error) -> Error {
    error
        .downcast::<Error>()
        .unwrap_or_else(|_| Error::invalid("command", "invalid remote command"))
}

pub(super) fn checked_reader(
    message: &TypedBuilder<wire::command::Owned>,
) -> model::Result<wire::command::Reader<'_>> {
    let input = message.get_root_as_reader().map_err(rpc::transport)?;
    check_size(
        input.total_size().map_err(rpc::transport)?,
        MAX_REQUEST_BYTES,
    )?;
    Ok(input)
}

pub(super) fn write(mut out: wire::command::Builder<'_>, value: &Command) -> Result<()> {
    match value {
        Command::List => out.set_list(()),
        Command::Stats { query } => {
            query.validate()?;
            out.set_stats(&serde_json::to_vec(query)?);
        }
        Command::Activity { number, options } => {
            options.validate()?;
            let mut a = out.init_activity();
            a.set_number(room(*number)?);
            a.set_options(&serde_json::to_vec(options)?);
        }
        Command::BackupActivity { number } => out.set_backup_activity(room(*number)?),
        Command::Operate { number, request } => {
            let mut operation = out.init_operate();
            operation.set_number(room(*number)?);
            write_operation(operation, request)?;
        }
        Command::Deploy { number } => out.set_deploy(room(*number)?),
        Command::History { query } => history::write_query(out.init_history(), query)?,
        Command::Export { number, options } => {
            let mut export = out.init_export();
            export.set_number(room(*number)?);
            export.set_stopped(options.require_stopped);
            export.set_client_compatible(options.client_compatible);
            export.set_compression_level(options.compression_level);
        }
    }
    Ok(())
}

fn write_lifecycle(mut out: wire::lifecycle::Builder<'_>, options: &LifecycleOptions) {
    out.set_wait(options.wait);
    out.set_timeout(options.timeout);
}

fn write_operation(mut out: wire::operate::Builder<'_>, value: &HostOperation) -> Result<()> {
    value.validate_remote_arguments()?;
    match value {
        HostOperation::Edit { .. } | HostOperation::Diagnose => bail!("local host operation only"),
        HostOperation::Status { game } => out.set_status(*game),
        HostOperation::PublicInfo { address } => {
            let mut info = out.init_public_info();
            if let Some(address) = address {
                info.set_address(address.as_str());
            }
        }
        HostOperation::Start(options) => write_lifecycle(out.init_start(), options),
        HostOperation::Stop(options) => write_lifecycle(out.init_stop(), options),
        HostOperation::GentlemanShutdown {
            message,
            interval,
            delay,
        } => {
            let mut shutdown = out.init_gentleman_shutdown();
            shutdown.set_message(message.as_str());
            shutdown.set_interval(*interval);
            shutdown.set_delay(*delay);
        }
        HostOperation::Restart(options) => write_lifecycle(out.init_restart(), options),
        HostOperation::WaitReady { timeout } => out.set_wait_ready(*timeout),
        HostOperation::UpdateMods { restart, notice } => {
            let mut update = out.init_update_mods();
            update.set_restart(*restart);
            if let Some(notice) = notice {
                write_countdown(update.init_notice(), notice)?;
            }
        }
        HostOperation::SetPolicy { policy } => write_policy(out.init_set_policy(), policy)?,
        HostOperation::Call { request } => write_request(out.init_call(), request)?,
    }
    Ok(())
}

pub(super) fn read(input: wire::command::Reader<'_>) -> Result<Command> {
    use wire::command::Which;
    Ok(match input.which()? {
        Which::List(()) => Command::List,
        Which::Operate(operation) if input.has_operate() => {
            let operation = operation?;
            Command::Operate {
                number: room(operation.get_number())?,
                request: Box::new(read_operation(operation)?),
            }
        }
        Which::Stats(data) if input.has_stats() => {
            let query: crate::activity::StatsQuery = model::parse_json(data?)?;
            query.validate()?;
            Command::Stats { query }
        }
        Which::Activity(a) if input.has_activity() => {
            let a = a?;
            let options: crate::activity::ActivityOptions = model::parse_json(a.get_options()?)?;
            options.validate()?;
            Command::Activity {
                number: room(a.get_number())?,
                options: Box::new(options),
            }
        }
        Which::BackupActivity(number) => Command::BackupActivity {
            number: room(number)?,
        },
        Which::Deploy(number) => Command::Deploy {
            number: room(number)?,
        },
        Which::History(query) if input.has_history() => Command::History {
            query: Box::new(history::read_query(query?)?),
        },
        Which::Export(export) if input.has_export() => {
            let export = export?;
            Command::Export {
                number: room(export.get_number())?,
                options: ExportOptions {
                    require_stopped: export.get_stopped(),
                    client_compatible: export.get_client_compatible(),
                    compression_level: export.get_compression_level(),
                },
            }
        }
        _ => bail!("invalid or incomplete host command"),
    })
}

fn read_lifecycle(input: wire::lifecycle::Reader<'_>) -> LifecycleOptions {
    LifecycleOptions {
        wait: input.get_wait(),
        timeout: input.get_timeout(),
    }
}

// Host::operate validates the arguments after Service checks permissions.
fn read_operation(input: wire::operate::Reader<'_>) -> Result<HostOperation> {
    use wire::operate::Which;
    Ok(match input.which()? {
        Which::Status(game) => HostOperation::Status { game },
        Which::PublicInfo(info) if input.has_public_info() => {
            let info = info?;
            HostOperation::PublicInfo {
                address: optional_text(info.has_address(), info.get_address())?,
            }
        }
        Which::Start(options) if input.has_start() => {
            HostOperation::Start(read_lifecycle(options?))
        }
        Which::Stop(options) if input.has_stop() => HostOperation::Stop(read_lifecycle(options?)),
        Which::GentlemanShutdown(shutdown) if input.has_gentleman_shutdown() => {
            let shutdown = shutdown?;
            HostOperation::GentlemanShutdown {
                message: text(shutdown.get_message())?,
                interval: shutdown.get_interval(),
                delay: shutdown.get_delay(),
            }
        }
        Which::Restart(options) if input.has_restart() => {
            HostOperation::Restart(read_lifecycle(options?))
        }
        Which::WaitReady(timeout) => HostOperation::WaitReady { timeout },
        Which::UpdateMods(update) if input.has_update_mods() => {
            let update = update?;
            HostOperation::UpdateMods {
                restart: update.get_restart(),
                notice: if update.has_notice() {
                    Some(read_countdown(update.get_notice()?)?)
                } else {
                    None
                },
            }
        }
        Which::SetPolicy(policy) if input.has_set_policy() => HostOperation::SetPolicy {
            policy: read_policy(policy?)?,
        },
        Which::Call(request) if input.has_call() => HostOperation::Call {
            request: read_request(request?)?,
        },
        _ => bail!("invalid or incomplete host operation"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ClusterConfig;
    use crate::model::{Countdown, ErrorCode, Request};

    fn round_trip(number: u16, request: HostOperation) -> Result<HostOperation> {
        let mut message = TypedBuilder::<wire::command::Owned>::new_default();
        let command = Command::Operate {
            number,
            request: Box::new(request),
        };
        write(message.init_root(), &command)?;
        let Command::Operate {
            number: actual,
            request,
        } = read(message.get_root_as_reader()?)?
        else {
            panic!("expected room operation")
        };
        assert_eq!(actual, number);
        Ok(*request)
    }

    #[test]
    fn preserves_wait_options_notices_and_nested_calls() -> Result<()> {
        let restart = HostOperation::Restart(LifecycleOptions {
            wait: false,
            timeout: 0.75,
        });
        let HostOperation::Restart(options) = round_trip(0, restart)? else {
            panic!("expected restart")
        };
        assert!(!options.wait);
        assert_eq!(options.timeout, 0.75);
        let shutdown = HostOperation::GentlemanShutdown {
            message: "即将关服".into(),
            interval: 0.25,
            delay: 0.5,
        };
        assert!(matches!(
            round_trip(7, shutdown)?,
            HostOperation::GentlemanShutdown { message, interval: 0.25, delay: 0.5 }
                if message == "即将关服"
        ));
        let countdown = Countdown {
            template: "重启".into(),
            delay: 0.5,
            interval: 0.25,
            parameters: Default::default(),
        };
        for notice in [None, Some(countdown)] {
            let update = HostOperation::UpdateMods {
                restart: true,
                notice: notice.clone(),
            };
            assert!(matches!(
                round_trip(299, update)?,
                HostOperation::UpdateMods { restart: true, notice: actual } if actual == notice
            ));
        }
        let call = HostOperation::Call {
            request: Request::Rollback { count: 2 },
        };
        assert!(matches!(
            round_trip(7, call)?,
            HostOperation::Call {
                request: Request::Rollback { count: 2 }
            }
        ));
        Ok(())
    }

    #[test]
    fn rejects_local_operations_and_invalid_waits_before_submission() -> Result<()> {
        for request in [
            HostOperation::Diagnose,
            HostOperation::Call {
                request: Request::gentleman_shutdown(),
            },
            HostOperation::Call {
                request: Request::Configure {
                    configuration: Box::new(ClusterConfig::from_value(serde_json::json!({
                        "shards": {"Master":{"settings":{}}}, "token":"local-only"
                    }))?),
                    replace_permissions: true,
                },
            },
            HostOperation::Edit {
                changes: vec![],
                unset: vec![],
            },
        ] {
            let error = round_trip(0, request).unwrap_err().downcast::<Error>()?;
            assert_eq!(error.code, ErrorCode::Unsupported);
        }
        let invalid = HostOperation::WaitReady { timeout: f64::NAN };
        let error = round_trip(0, invalid).unwrap_err().downcast::<Error>()?;
        assert_eq!(error.code, ErrorCode::Invalid);
        Ok(())
    }

    #[test]
    fn rejects_missing_commands_arguments_and_out_of_range_rooms() -> Result<()> {
        let mut message = TypedBuilder::<wire::command::Owned>::new_default();
        assert!(read(message.init_root().into_reader()).is_err());
        message.init_root().set_deploy(300);
        assert!(read(message.get_root_as_reader()?).is_err());
        assert!(write(message.init_root(), &Command::Deploy { number: 300 }).is_err());
        message.init_root().init_operate().set_status(false);
        assert!(read(message.get_root_as_reader()?).is_err());

        let mut operation = message.init_root().init_operate();
        operation.set_number(0);
        let capnp::dynamic_value::Builder::Struct(mut fields) = operation.into() else {
            unreachable!()
        };
        fields.clear_named("start")?;
        assert!(read(message.get_root_as_reader()?).is_err());
        Ok(())
    }
}
