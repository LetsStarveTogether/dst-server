use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, ensure};

use super::{optional_text, room, text};
use crate::{
    host_info_capnp as wire,
    rooms::{RoomInfo, ShardInfo},
    rpc::policy::{read_schedule, write_schedule},
};

pub(super) fn write_info(mut out: wire::room_info::Builder<'_>, value: &RoomInfo) -> Result<()> {
    out.set_number(room(value.number)?);
    if let Some(name) = &value.name {
        out.set_name(name.as_str());
    }
    if let Some(template) = &value.template {
        out.set_template(template.as_str());
    }
    out.set_game_mode(value.game_mode.as_str());
    out.set_max_players(value.max_players);
    out.set_pvp(value.pvp);
    out.set_pause_when_empty(value.pause_when_empty);
    out.set_password_required(value.password_required);
    out.set_timezone(value.timezone.as_str());
    out.set_idle_regeneration(value.idle_regeneration);
    write_schedule(
        out.reborrow()
            .init_schedule(value.schedule.len().try_into()?),
        &value.schedule,
    )?;
    let mut ids = out
        .reborrow()
        .init_workshop_ids(value.workshop_ids.len().try_into()?);
    for (index, &id) in (0..).zip(&value.workshop_ids) {
        ids.set(index, id);
    }
    let mut shards = out.init_shards(value.shards.len().try_into()?);
    for (index, (directory, shard)) in (0..).zip(&value.shards) {
        let mut entry = shards.reborrow().get(index);
        entry.set_directory(directory.as_str());
        if let Some(name) = &shard.name {
            entry.set_name(name.as_str());
        }
        entry.set_is_master(shard.is_master);
        if let Some(kind) = &shard.world_kind {
            entry.set_world_kind(kind.as_str());
        }
        if let Some(preset) = &shard.settings_preset {
            entry.set_settings_preset(preset.as_str());
        }
        if let Some(preset) = &shard.worldgen_preset {
            entry.set_worldgen_preset(preset.as_str());
        }
        match shard.game_port {
            Some(port) => entry.set_game_port(port),
            None => entry.set_unpublished(()),
        }
        if let Some(code) = &shard.connect_code {
            entry.set_connect_code(code.as_str());
        }
    }
    Ok(())
}

pub(super) fn read_info(reader: wire::room_info::Reader<'_>) -> Result<RoomInfo> {
    let number = room(reader.get_number())?;
    ensure!(
        reader.has_game_mode()
            && reader.has_timezone()
            && reader.has_schedule()
            && reader.has_workshop_ids()
            && reader.has_shards(),
        "incomplete room information"
    );
    let mut workshop_ids = BTreeSet::new();
    for id in reader.get_workshop_ids()? {
        ensure!(workshop_ids.insert(id), "duplicate workshop ID");
    }
    let mut shards = BTreeMap::new();
    for entry in reader.get_shards()? {
        ensure!(entry.has_directory(), "missing shard directory");
        let directory = text(entry.get_directory())?;
        let shard = ShardInfo {
            name: optional_text(entry.has_name(), entry.get_name())?,
            is_master: entry.get_is_master(),
            world_kind: optional_text(entry.has_world_kind(), entry.get_world_kind())?,
            settings_preset: optional_text(
                entry.has_settings_preset(),
                entry.get_settings_preset(),
            )?,
            worldgen_preset: optional_text(
                entry.has_worldgen_preset(),
                entry.get_worldgen_preset(),
            )?,
            game_port: match entry.which()? {
                wire::shard_info::Unpublished(()) => None,
                wire::shard_info::GamePort(port) => Some(port),
            },
            connect_code: optional_text(entry.has_connect_code(), entry.get_connect_code())?,
        };
        ensure!(
            shards.insert(directory, shard).is_none(),
            "duplicate shard directory"
        );
    }
    Ok(RoomInfo {
        number,
        name: optional_text(reader.has_name(), reader.get_name())?,
        template: optional_text(reader.has_template(), reader.get_template())?,
        game_mode: text(reader.get_game_mode())?,
        max_players: reader.get_max_players(),
        pvp: reader.get_pvp(),
        pause_when_empty: reader.get_pause_when_empty(),
        password_required: reader.get_password_required(),
        timezone: text(reader.get_timezone())?,
        schedule: read_schedule(reader.get_schedule()?)?,
        idle_regeneration: reader.get_idle_regeneration(),
        workshop_ids,
        shards,
    })
}

#[cfg(test)]
mod tests {
    use capnp::message::TypedBuilder;

    use super::*;
    use crate::{policy::DailyWindow, rooms::Catalog};

    #[test]
    fn public_info_preserves_optional_values_full_width_ids_and_window_order() -> Result<()> {
        let mut info = Catalog::lst()
            .fleet_room(16, None, None)?
            .public_info(Some("play.example.org"))?;
        info.name = None;
        info.template = Some(String::new());
        info.max_players = u64::MAX;
        info.workshop_ids = BTreeSet::from([1, u64::MAX]);
        info.schedule = vec![
            DailyWindow {
                start: "23:30:00".parse()?,
                end: "04:00:00".parse()?,
            },
            DailyWindow {
                start: "09:00:00".parse()?,
                end: "12:00:00".parse()?,
            },
        ];
        let cave = info.shards.get_mut("cave").unwrap();
        cave.name = Some(String::new());
        cave.game_port = None;
        cave.connect_code = None;
        let mut message = TypedBuilder::<wire::room_info::Owned>::new_default();
        write_info(message.init_root(), &info)?;
        assert_eq!(read_info(message.get_root_as_reader()?)?, info);
        Ok(())
    }

    #[test]
    fn duplicate_workshop_ids_and_shard_directories_are_rejected() -> Result<()> {
        let info = Catalog::lst()
            .fleet_room(16, None, None)?
            .public_info(None)?;
        let mut message = TypedBuilder::<wire::room_info::Owned>::new_default();
        write_info(message.init_root(), &info)?;
        let mut ids = message.get_root()?.init_workshop_ids(2);
        ids.set(0, 7);
        ids.set(1, 7);
        assert!(read_info(message.get_root_as_reader()?).is_err());

        write_info(message.init_root(), &info)?;
        let mut shards = message.get_root()?.get_shards()?;
        shards.reborrow().get(0).set_directory("forest");
        shards.get(1).set_directory("forest");
        assert!(read_info(message.get_root_as_reader()?).is_err());
        Ok(())
    }

    #[test]
    fn room_zero_is_valid_and_incomplete_info_is_rejected() -> Result<()> {
        let mut info = Catalog::lst()
            .fleet_room(16, None, None)?
            .public_info(None)?;
        info.number = 0;
        let mut message = TypedBuilder::<wire::room_info::Owned>::new_default();
        write_info(message.init_root(), &info)?;
        assert_eq!(read_info(message.get_root_as_reader()?)?, info);
        message.get_root()?.set_number(u16::MAX);
        assert!(read_info(message.get_root_as_reader()?).is_err());
        info.number = u16::MAX;
        assert!(write_info(message.init_root(), &info).is_err());
        message.init_root().set_number(0);
        assert!(read_info(message.get_root_as_reader()?).is_err());
        Ok(())
    }
}
