use std::collections::BTreeSet;

use anyhow::{Result, bail, ensure};

use super::{
    Command, MAX_REPLY, Response, ServerResponse, archive,
    failure::{read_error, write_error},
    history::{check_page, read_page, write_page},
    info::{read_info, write_info},
    room,
    status::{read_status, write_status},
};
use crate::{
    host::{HostReply, LifecycleAction, ModUpdate, RoomOutcome, Submission},
    host_capnp as wire, model,
    rooms::MAX_ROOM_SLOT,
    rpc::game,
};

wire_enum!(LifecycleAction, wire::Action, Start, Stop, Restart);

fn list_number(number: u16, seen: &mut BTreeSet<u16>) -> Result<u16> {
    ensure!(seen.insert(room(number)?), "duplicate room number");
    Ok(number)
}

pub(super) fn write(
    mut out: wire::reply::Builder<'_>,
    value: ServerResponse,
) -> Result<Option<wire::archive::Client>> {
    match value {
        Response::Stats(stats) => out.set_stats(&serde_json::to_vec(&stats)?),
        Response::Activity(page) => out.set_activity(&serde_json::to_vec(&page)?),
        Response::List(rows) => {
            let mut seen = BTreeSet::new();
            let mut list = out.init_list(rows.len().try_into()?);
            for (index, row) in (0..).zip(rows) {
                let mut entry = list.reborrow().get(index);
                entry.set_number(list_number(row.number, &mut seen)?);
                match row.result {
                    Ok(HostReply::Status(status)) if status.number == row.number => {
                        write_status(entry.init_status(), &status)?;
                    }
                    Err(error) => write_error(entry.init_error(), &error)?,
                    _ => bail!("invalid room list result"),
                }
            }
        }
        Response::Operation(reply) => write_operation(out.init_operation(), &reply)?,
        Response::Deployed(info) => write_info(out.init_deployed(), &info)?,
        Response::History(page) => write_page(out.init_history(), *page)?,
        Response::Archive((value, slot)) => {
            return archive::publish(value, slot, out.init_download()).map(Some);
        }
    }
    Ok(None)
}

fn write_operation(mut out: wire::operation_result::Builder<'_>, value: &HostReply) -> Result<()> {
    match value {
        HostReply::Status(status) => write_status(out.init_status(), status)?,
        HostReply::PublicInfo(info) => write_info(out.init_public_info(), info)?,
        HostReply::Submitted(job) => {
            ensure!(job.waiting, "submitted job must be pending");
            let mut submitted = out.init_submitted();
            submitted.set_number(room(job.number)?);
            submitted.set_action(job.action.into());
        }
        HostReply::Mods(update) => {
            let mut mods = out.init_mods();
            mods.set_restarted(update.restarted);
            mods.set_verification_pending(update.verification_pending);
        }
        HostReply::Done => out.set_done(()),
        HostReply::Call(value) => game::write(out.init_call(), value, MAX_REPLY)?,
        HostReply::Diagnosis(_) => bail!("local host operation only"),
    }
    Ok(())
}

pub(super) async fn read(
    command: &Command,
    input: wire::reply::Reader<'_>,
    archive: Option<wire::archive::Client>,
) -> Result<model::Result<Response>> {
    use wire::reply::Which;
    let response = match (command, input.which()?, archive) {
        (_, Which::Error(error), None) if input.has_error() => return Ok(Err(read_error(error?)?)),
        (Command::List, Which::List(rows), None) if input.has_list() => {
            Response::List(read_list(rows?)?)
        }
        (Command::Operate { .. }, Which::Operation(reply), None) if input.has_operation() => {
            Response::Operation(read_operation(reply?)?)
        }
        (Command::Deploy { .. }, Which::Deployed(info), None) if input.has_deployed() => {
            Response::Deployed(read_info(info?)?)
        }
        (Command::History { query }, Which::History(page), None) if input.has_history() => {
            let mut page = read_page(page?)?;
            check_page(query, &page)?;
            page.after = query.checkpoint.as_ref().and_then(|c| c.cursor.clone());
            Response::History(Box::new(page))
        }
        (Command::Stats { query }, Which::Stats(value), None) if input.has_stats() => {
            let stats: crate::activity::HostStats = model::parse_unique_json(value?)?;
            stats.validate(query)?;
            Response::Stats(stats)
        }
        (Command::Activity { options, .. }, Which::Activity(value), None)
            if input.has_activity() =>
        {
            let page: crate::activity::ActivityPage = model::parse_unique_json(value?)?;
            page.validate(options)?;
            Response::Activity(page)
        }
        (
            Command::Export { .. } | Command::BackupActivity { .. },
            Which::Download(download),
            Some(cap),
        ) if input.has_download() => {
            match archive::receive(download?, cap).await {
                Ok(value) => Response::Archive(value),
                // Cap'n Proto wraps connection failures in capnp::Error.
                Err(error)
                    if error.is::<std::io::Error>() || error.is::<tokio::task::JoinError>() =>
                {
                    return Ok(Err(model::Error::internal(format!(
                        "failed to store archive locally: {error}"
                    ))));
                }
                Err(error) => return Err(error),
            }
        }
        _ => bail!("invalid or incomplete host reply"),
    };
    Ok(Ok(response))
}

fn read_list(
    rows: capnp::struct_list::Reader<'_, wire::room_result::Owned>,
) -> Result<Vec<RoomOutcome>> {
    use wire::room_result::Which;
    ensure!(rows.len() <= u32::from(MAX_ROOM_SLOT) + 1, "too many rooms");
    let mut seen = BTreeSet::new();
    let mut results = Vec::with_capacity(rows.len() as usize);
    for row in rows {
        let number = list_number(row.get_number(), &mut seen)?;
        let result = match row.which()? {
            Which::Status(status) if row.has_status() => {
                let status = read_status(status?)?;
                ensure!(status.number == number, "room status number mismatch");
                Ok(HostReply::Status(Box::new(status)))
            }
            Which::Error(error) if row.has_error() => Err(read_error(error?)?),
            _ => bail!("incomplete room result"),
        };
        results.push(RoomOutcome::from_result(number, result));
    }
    Ok(results)
}

fn read_operation(input: wire::operation_result::Reader<'_>) -> Result<HostReply> {
    use wire::operation_result::Which;
    Ok(match input.which()? {
        Which::Status(status) if input.has_status() => {
            HostReply::Status(Box::new(read_status(status?)?))
        }
        Which::PublicInfo(info) if input.has_public_info() => {
            HostReply::PublicInfo(read_info(info?)?)
        }
        Which::Submitted(job) if input.has_submitted() => {
            let job = job?;
            HostReply::Submitted(Submission {
                number: room(job.get_number())?,
                action: job.get_action()?.into(),
                waiting: true,
            })
        }
        Which::Mods(update) if input.has_mods() => {
            let update = update?;
            HostReply::Mods(ModUpdate {
                restarted: update.get_restarted(),
                verification_pending: update.get_verification_pending(),
            })
        }
        Which::Done(()) => HostReply::Done,
        Which::Call(value) if input.has_call() => HostReply::Call(game::read(value?, MAX_REPLY)?),
        _ => bail!("invalid or incomplete host operation result"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{host::HostOperation, room::RoomReply};
    use capnp::message::TypedBuilder;

    #[tokio::test]
    async fn public_calls_require_a_game_reply() -> Result<()> {
        let mut message = TypedBuilder::<wire::reply::Owned>::new_default();
        let command = Command::Operate {
            number: 7,
            request: Box::new(HostOperation::Call {
                request: model::Request::Save {},
            }),
        };
        let reply = |value| Response::Operation(HostReply::Call(value));
        let cap = write(message.init_root(), reply(RoomReply::Bool(false)))?;
        assert!(matches!(
            read(&command, message.get_root_as_reader()?, cap).await??,
            Response::Operation(HostReply::Call(RoomReply::Bool(false)))
        ));

        message.init_root().init_operation().init_call();
        assert!(
            read(&command, message.get_root_as_reader()?, None)
                .await
                .is_err()
        );
        let local = RoomReply::Native(serde_json::json!({"token":"local-only"}));
        assert!(write(message.init_root(), reply(local)).is_err());
        Ok(())
    }

    #[tokio::test]
    async fn room_failures_are_local_to_unique_list_entries() -> Result<()> {
        let error = model::Error::new(model::ErrorCode::Busy, "busy");
        let mut message = TypedBuilder::<wire::reply::Owned>::new_default();
        let rows =
            [0, MAX_ROOM_SLOT].map(|number| RoomOutcome::from_result(number, Err(error.clone())));
        let cap = write(message.init_root(), Response::List(rows.into()))?;
        let Response::List(rows) =
            read(&Command::List, message.get_root_as_reader()?, cap).await??
        else {
            panic!("expected room list");
        };
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[1].number, MAX_ROOM_SLOT);
        assert_eq!(rows[1].result.as_ref().unwrap_err().code, error.code);

        let wire::reply::List(entries) = message.get_root()?.which()? else {
            unreachable!()
        };
        entries?.get(1).set_number(0);
        assert!(
            read(&Command::List, message.get_root_as_reader()?, None)
                .await
                .is_err()
        );

        write_error(message.init_root().init_error(), &error)?;
        assert!(
            matches!(read(&Command::List, message.get_root_as_reader()?, None).await?, Err(e) if e.code == error.code)
        );
        Ok(())
    }

    #[tokio::test]
    async fn only_downloads_require_an_archive_capability() -> Result<()> {
        use std::{cell::Cell, rc::Rc};

        struct Archive(Rc<Cell<bool>>);
        impl wire::archive::Server for Archive {
            async fn next(
                self: Rc<Self>,
                _: wire::archive::NextParams,
                mut out: wire::archive::NextResults,
            ) -> capnp::Result<()> {
                self.0.set(true);
                out.get().set_chunk(&[1]);
                Ok(())
            }
        }
        let read_chunk = Rc::new(Cell::new(false));
        let archive: wire::archive::Client = capnp_rpc::new_client(Archive(read_chunk.clone()));
        let export = Command::Export {
            number: 7,
            options: crate::host::ExportOptions {
                require_stopped: true,
                compression_level: 1,
                ..Default::default()
            },
        };

        let mut message = TypedBuilder::<wire::reply::Owned>::new_default();
        let mut header = message.init_root().init_download();
        header.set_filename("room.7z");
        header.set_length(1);
        let input = message.get_root_as_reader()?;
        assert!(read(&export, input, None).await.is_err());
        assert!(
            read(&Command::List, input, Some(archive.clone()))
                .await
                .is_err()
        );
        assert!(!read_chunk.get());

        let command = Command::Operate {
            number: 7,
            request: Box::new(crate::host::HostOperation::Restart(
                crate::host::LifecycleOptions {
                    wait: false,
                    timeout: 10.,
                },
            )),
        };
        let pending = Submission {
            number: 7,
            action: LifecycleAction::Restart,
            waiting: true,
        };
        let cap = write(
            message.init_root(),
            Response::Operation(HostReply::Submitted(pending)),
        )?;
        let input = message.get_root_as_reader()?;
        assert!(matches!(
            read(&command,input, cap).await??,
            Response::Operation(HostReply::Submitted(job)) if job == pending
        ));
        assert!(read(&command, input, Some(archive)).await.is_err());
        Ok(())
    }
}
