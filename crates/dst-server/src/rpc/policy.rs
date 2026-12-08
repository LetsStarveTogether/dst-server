//! Policy and daily windows shared by the Agent and Host RPCs.

use anyhow::{Context, Result, ensure};
use capnp::struct_list;
use chrono::{NaiveTime, Timelike};

use crate::{
    policy::{DailyWindow, Policy},
    room_capnp as wire,
};

pub(crate) fn write_schedule(
    mut out: struct_list::Builder<'_, wire::daily_window::Owned>,
    schedule: &[DailyWindow],
) -> Result<()> {
    for (index, window) in (0..).zip(schedule) {
        window.validate()?;
        let mut entry = out.reborrow().get(index);
        entry.set_start_minute((window.start.num_seconds_from_midnight() / 60) as u16);
        entry.set_end_minute((window.end.num_seconds_from_midnight() / 60) as u16);
    }
    Ok(())
}

fn read_window(reader: wire::daily_window::Reader<'_>) -> Result<DailyWindow> {
    let time = |minute: u16| {
        NaiveTime::from_num_seconds_from_midnight_opt(u32::from(minute) * 60, 0)
            .context("invalid daily window time")
    };
    let window = DailyWindow {
        start: time(reader.get_start_minute())?,
        end: time(reader.get_end_minute())?,
    };
    window.validate()?;
    Ok(window)
}

pub(crate) fn read_schedule(
    schedule: struct_list::Reader<'_, wire::daily_window::Owned>,
) -> Result<Vec<DailyWindow>> {
    ensure!(
        schedule.len() as usize <= Policy::MAX_WINDOWS,
        "too many daily windows"
    );
    schedule.iter().map(read_window).collect()
}

pub(crate) fn write_policy(mut out: wire::policy::Builder<'_>, value: &Policy) -> Result<()> {
    value.validate()?;
    out.set_timezone(value.timezone.as_str());
    out.set_mod_auto_update(value.mod_auto_update);
    out.set_idle_regeneration(value.idle_regeneration);
    write_schedule(
        out.init_schedule(value.schedule.len().try_into()?),
        &value.schedule,
    )
}

pub(crate) fn read_policy(reader: wire::policy::Reader<'_>) -> Result<Policy> {
    ensure!(
        reader.has_timezone() && reader.has_schedule(),
        "incomplete policy"
    );
    let policy = Policy {
        timezone: reader.get_timezone()?.to_str()?.to_owned(),
        schedule: read_schedule(reader.get_schedule()?)?,
        mod_auto_update: reader.get_mod_auto_update(),
        idle_regeneration: reader.get_idle_regeneration(),
    };
    policy.validate()?;
    Ok(policy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{model::ErrorCode, rpc::codec::read_request};
    use capnp::message::TypedBuilder;

    #[test]
    fn set_policy_rejects_missing_and_invalid_wire_fields() -> Result<()> {
        let mut message = TypedBuilder::<wire::request::Owned>::new_default();
        message.init_root().init_set_policy();
        assert_eq!(
            read_request(message.get_root_as_reader()?)
                .unwrap_err()
                .code,
            ErrorCode::Invalid
        );

        let mut policy = message.init_root().init_set_policy().init_policy();
        policy.set_timezone("local");
        assert!(read_request(message.get_root_as_reader()?).is_err());

        let mut policy = message.init_root().init_set_policy().init_policy();
        policy.set_timezone("Invalid/Zone");
        policy.init_schedule(0);
        assert!(read_request(message.get_root_as_reader()?).is_err());

        let mut policy = message.init_root().init_set_policy().init_policy();
        policy.set_timezone("UTC");
        policy.init_schedule(1).get(0).set_start_minute(1440);
        assert!(read_request(message.get_root_as_reader()?).is_err());
        Ok(())
    }
}
