//! Native event bodies shared by the Host history reader and writer.

use anyhow::{Context, Result, bail, ensure};
use serde_json::Number;

use super::{optional_text, text};
use crate::{
    events::{MAX_EVENT_BYTES, types::*},
    host_events_capnp as wire,
    validation::FiniteNumber,
};

wire_enum!(
    CombatContactKind,
    wire::CombatContactKind,
    Pvp,
    Epic,
    Ordinary
);
wire_enum!(
    ConditionState,
    wire::ConditionState,
    Sane,
    Insane,
    Enlightened
);
wire_enum!(CraftedKind, wire::CraftedKind, Item, Structure);
wire_enum!(FishedMethod, wire::FishedMethod, Inland, Ocean);
wire_enum!(IncidentKind, wire::IncidentKind, WashedAshore);
wire_enum!(RevivedMethod, wire::RevivedMethod, Ghost, Corpse, Charlie);
wire_enum!(PresenceReason, wire::PresenceReason, Startup, Periodic);
wire_enum!(RiftUnlockedKind, wire::RiftUnlockedKind, Lunar, Shadow);

fn write_number(mut out: wire::finite_number::Builder<'_>, value: &FiniteNumber) {
    let number = &value.0;
    if let Some(value) = number.as_u64() {
        out.set_unsigned(value);
    } else if let Some(value) = number.as_i64().filter(|&v| v < 0) {
        out.set_signed(value);
    } else if let Some(value) = number.as_f64()
        && Number::from_f64(value).as_ref() == Some(number)
    {
        out.set_float(value);
    } else {
        out.set_decimal(number.as_str());
    }
}

fn read_number(input: wire::finite_number::Reader<'_>) -> Result<FiniteNumber> {
    use wire::finite_number::Which;
    Ok(FiniteNumber(match input.which()? {
        Which::Signed(value) => value.into(),
        Which::Unsigned(value) => value.into(),
        Which::Float(value) => Number::from_f64(value).context("non-finite game number")?,
        Which::Decimal(value) => {
            let value = bounded(value)?.to_str()?;
            let number = value.parse::<Number>()?;
            ensure!(
                number.as_str() == value && number.as_f64().is_some(),
                "invalid game decimal"
            );
            number
        }
        Which::Invalid(()) => bail!("missing game number"),
    }))
}

fn bounded(
    value: capnp::Result<capnp::text::Reader<'_>>,
) -> capnp::Result<capnp::text::Reader<'_>> {
    let value = value?;
    if value.len() > MAX_EVENT_BYTES {
        return Err(capnp::Error::failed("game text too long".into()));
    }
    Ok(value)
}

fn identifier(value: capnp::Result<capnp::text::Reader<'_>>) -> Result<Identifier> {
    let value = text(bounded(value))?;
    ensure!(!value.is_empty(), "missing game identifier");
    Ok(Identifier(value))
}

fn optional_id(
    present: bool,
    value: capnp::Result<capnp::text::Reader<'_>>,
) -> Result<Option<Identifier>> {
    present.then(|| identifier(value)).transpose()
}

fn write_position(mut out: wire::position::Builder<'_>, value: &Position) {
    write_number(out.reborrow().init_x(), &value.x);
    write_number(out.reborrow().init_y(), &value.y);
    write_number(out.init_z(), &value.z);
}

fn read_position(input: wire::position::Reader<'_>) -> Result<Position> {
    Ok(Position {
        x: read_number(input.get_x()?)?,
        y: read_number(input.get_y()?)?,
        z: read_number(input.get_z()?)?,
    })
}

// Keep each pair of accessors together, as in the Room request codec.
macro_rules! event_codec {
    (@struct $data:ident, $module:ident, $write:ident, $read:ident {
        $($field:ident: $kind:ident($($accessor:ident),+)),+ $(,)?
    }) => {
        fn $write(mut out: wire::$module::Builder<'_>, value: &$data) {
            let $data { $($field),+ } = value;
            $(event_codec!(@write out, $field, $kind($($accessor),+));)+
        }
        fn $read(input: wire::$module::Reader<'_>) -> Result<$data> {
            Ok($data { $($field: event_codec!(@read input, $kind($($accessor),+))),+ })
        }
    };
    (
        $($variant:ident($data:ident) => $init:ident, $has:ident {
            $($field:ident: $kind:ident($($accessor:ident),+)),+ $(,)?
        }),+ $(,)?
    ) => {
        pub(super) fn write_body(out: wire::event_body::Builder<'_>, value: &EventBody) -> Result<()> {
            match value {
                $(EventBody::$variant($data { $($field),+ }) => {
                    let mut data = out.$init();
                    $(event_codec!(@write data, $field, $kind($($accessor),+));)+
                })+
                EventBody::PlayerConditionChanged(data) => write_condition(out.init_player_condition_changed(), data),
                EventBody::ServerPauseChanged(data) => write_pause(out.init_server_pause_changed(), data),
                EventBody::ServerPresence(data) => write_presence(out.init_server_presence(), data)?,
                EventBody::VoteStarted(data) => write_vote(out.init_vote_started(), &data.command, &data.starter_userid, &data.target_userid),
                EventBody::VoteResult(data) => {
                    let mut result = out.init_vote_result();
                    result.set_passed(data.passed);
                    write_vote(result.init_vote(), &data.command, &data.starter_userid, &data.target_userid);
                }
                EventBody::WorldStateChanged(data) => write_state(out.init_world_state_changed(), data),
            }
            Ok(())
        }

        pub(super) fn read_body(input: wire::event_body::Reader<'_>) -> Result<EventBody> {
            use wire::event_body::Which;
            Ok(match input.which()? {
                $(Which::$variant(data) if input.$has() => {
                    let data = data?;
                    EventBody::$variant($data {
                        $($field: event_codec!(@read data, $kind($($accessor),+))),+
                    })
                })+
                Which::PlayerConditionChanged(data) if input.has_player_condition_changed() => {
                    EventBody::PlayerConditionChanged(read_condition(data?)?)
                }
                Which::ServerPauseChanged(data) if input.has_server_pause_changed() => {
                    EventBody::ServerPauseChanged(read_pause(data?)?)
                }
                Which::ServerPresence(data) if input.has_server_presence() => {
                    EventBody::ServerPresence(read_presence(data?)?)
                }
                Which::VoteStarted(data) if input.has_vote_started() => EventBody::VoteStarted(read_vote(data?)?),
                Which::VoteResult(data) if input.has_vote_result() => {
                    let data = data?;
                    let vote = read_vote(data.get_vote()?)?;
                    EventBody::VoteResult(VoteResultData {
                        command: vote.command,
                        starter_userid: vote.starter_userid,
                        target_userid: vote.target_userid,
                        passed: data.get_passed(),
                    })
                }
                Which::WorldStateChanged(data) if input.has_world_state_changed() => {
                    EventBody::WorldStateChanged(read_state(data?)?)
                }
                _ => bail!("missing game event body"),
            })
        }
    };
    (@write $out:ident, $v:ident, flag($set:ident, $get:ident)) => {
        $out.$set(*$v)
    };
    (@read $input:ident, flag($set:ident, $get:ident)) => {
        $input.$get()
    };
    (@write $out:ident, $v:ident, count($set:ident, $get:ident)) => {
        $out.$set($v.0)
    };
    (@read $input:ident, count($set:ident, $get:ident)) => {
        PositiveCounter($input.$get())
    };
    (@write $out:ident, $v:ident, kind($set:ident, $get:ident)) => {
        $out.$set($v.clone().into())
    };
    (@read $input:ident, kind($set:ident, $get:ident)) => {
        $input.$get()?.into()
    };
    (@write $out:ident, $v:ident, id($set:ident, $get:ident)) => {
        $out.$set($v.0.as_str())
    };
    (@read $input:ident, id($set:ident, $get:ident)) => {
        identifier($input.$get())?
    };
    (@write $out:ident, $v:ident, opt_id($set:ident, $has:ident, $get:ident)) => {
        if let Some(value) = $v {
            $out.$set(value.0.as_str());
        }
    };
    (@read $input:ident, opt_id($set:ident, $has:ident, $get:ident)) => {
        optional_id($input.$has(), $input.$get())?
    };
    (@write $out:ident, $v:ident, opt_flag($init:ident, $has:ident, $get:ident)) => {
        if let Some(value) = $v {
            $out.reborrow().$init().set_value(*value);
        }
    };
    (@read $input:ident, opt_flag($init:ident, $has:ident, $get:ident)) => {
        $input.$has().then(|| $input.$get()).transpose()?.map(|value| value.get_value())
    };
    (@write $out:ident, $v:ident, opt_text($set:ident, $has:ident, $get:ident)) => {
        if let Some(value) = $v {
            $out.$set(value.as_str());
        }
    };
    (@read $input:ident, opt_text($set:ident, $has:ident, $get:ident)) => {
        optional_text($input.$has(), bounded($input.$get()))?
    };
    (@write $out:ident, $v:ident, message($set:ident, $has:ident, $get:ident)) => {
        $out.$set($v.as_str())
    };
    (@read $input:ident, message($set:ident, $has:ident, $get:ident)) => {
        optional_text($input.$has(), bounded($input.$get()))?.context("missing chat message")?
    };
    (@write $out:ident, $v:ident, entity($init:ident, $get:ident)) => {
        write_entity($out.reborrow().$init(), $v)
    };
    (@read $input:ident, entity($init:ident, $get:ident)) => {
        read_entity($input.$get()?)?
    };
    (@write $out:ident, $v:ident, optional($init:ident, $has:ident, $get:ident, $write:ident, $read:ident)) => {
        if let Some(value) = $v {
            $write($out.reborrow().$init(), value);
        }
    };
    (@read $input:ident, optional($init:ident, $has:ident, $get:ident, $write:ident, $read:ident)) => {
        $input.$has().then(|| $read($input.$get()?)).transpose()?
    };
    (@write $out:ident, $v:ident, rolls($init:ident, $has:ident, $get:ident)) => {
        let mut rolls = $out.reborrow().$init(list_len($v.len(), 2)?);
        for (index, value) in (0..).zip($v) {
            rolls.set(index, value.0);
        }
    };
    (@read $input:ident, rolls($init:ident, $has:ident, $get:ident)) => {{
        ensure!($input.$has(), "missing dice rolls");
        let rolls = $input.$get()?;
        list_len(rolls.len() as usize, 2)?;
        rolls.iter().map(PositiveCounter).collect()
    }};
}

event_codec! {
    @struct EntityRef, entity_ref, write_entity, read_entity {
        guid: count(set_guid, get_guid),
        prefab: id(set_prefab, get_prefab),
        userid: opt_id(set_userid, has_userid, get_userid),
    }
}

event_codec! {
    @struct PresenceWorld, presence_world, write_world, read_world {
        season: opt_id(set_season, has_season, get_season),
        phase: opt_id(set_phase, has_phase, get_phase),
        moonphase: opt_id(set_moonphase, has_moonphase, get_moonphase),
        nightmarephase: opt_id(set_nightmarephase, has_nightmarephase, get_nightmarephase),
        israining: opt_flag(init_israining, has_israining, get_israining),
        issnowing: opt_flag(init_issnowing, has_issnowing, get_issnowing),
        isacidraining: opt_flag(init_isacidraining, has_isacidraining, get_isacidraining),
        islunarhailing: opt_flag(init_islunarhailing, has_islunarhailing, get_islunarhailing),
        lunar_rifts_enabled: opt_flag(init_lunar_rifts_enabled, has_lunar_rifts_enabled, get_lunar_rifts_enabled),
        shadow_rifts_enabled: opt_flag(init_shadow_rifts_enabled, has_shadow_rifts_enabled, get_shadow_rifts_enabled),
    }
}

event_codec! {
    ClientAuthenticated(ClientData) => init_client_authenticated, has_client_authenticated {
        userid: id(set_userid, get_userid),
    },
    ClientDisconnected(ClientData) => init_client_disconnected, has_client_disconnected {
        userid: id(set_userid, get_userid),
    },
    EntityDeath(EntityDeathData) => init_entity_death, has_entity_death {
        victim: entity(init_victim, get_victim),
        afflicter: optional(init_afflicter, has_afflicter, get_afflicter, write_entity, read_entity),
        attributed_userid: opt_id(set_attributed_userid, has_attributed_userid, get_attributed_userid),
        is_epic: flag(set_is_epic, get_is_epic),
        cause: opt_text(set_cause, has_cause, get_cause),
        corpsing: flag(set_corpsing, get_corpsing),
        age_seconds: optional(init_age_seconds, has_age_seconds, get_age_seconds, write_number, read_number),
        position: optional(init_position, has_position, get_position, write_position, read_position),
    },
    PlayerActionPerformed(ActionPerformedData) => init_player_action_performed, has_player_action_performed {
        player: entity(init_player, get_player),
        action_id: id(set_action_id, get_action_id),
        target: optional(init_target, has_target, get_target, write_entity, read_entity),
        item: opt_id(set_item, has_item, get_item),
    },
    PlayerAte(AteData) => init_player_ate, has_player_ate {
        player: entity(init_player, get_player),
        food: id(set_food, get_food),
        feeder: optional(init_feeder, has_feeder, get_feeder, write_entity, read_entity),
    },
    PlayerCombatContact(CombatContactData) => init_player_combat_contact, has_player_combat_contact {
        source: entity(init_source, get_source),
        target: entity(init_target, get_target),
        kind: kind(set_kind, get_kind),
        weapon: opt_id(set_weapon, has_weapon, get_weapon),
    },
    PlayerCrafted(CraftedData) => init_player_crafted, has_player_crafted {
        player: entity(init_player, get_player),
        recipe: id(set_recipe, get_recipe),
        kind: kind(set_kind, get_kind),
        item: id(set_item, get_item),
    },
    PlayerCreatureMurdered(CreatureMurderedData) => init_player_creature_murdered, has_player_creature_murdered {
        player: entity(init_player, get_player),
        victim: id(set_victim, get_victim),
        count: count(set_count, get_count),
        negligent: flag(set_negligent, get_negligent),
        incinerated: flag(set_incinerated, get_incinerated),
    },
    PlayerDiceRolled(DiceRolledData) => init_player_dice_rolled, has_player_dice_rolled {
        max: count(set_max, get_max),
        name: opt_text(set_name, has_name, get_name),
        prefab: opt_id(set_prefab, has_prefab, get_prefab),
        rolls: rolls(init_rolls, has_rolls, get_rolls),
        userid: opt_id(set_userid, has_userid, get_userid),
    },
    PlayerDishHarvested(DishHarvestedData) => init_player_dish_harvested, has_player_dish_harvested {
        player: entity(init_player, get_player),
        product: id(set_product, get_product),
        chef_userid: opt_id(set_chef_userid, has_chef_userid, get_chef_userid),
    },
    PlayerFinishedWork(FinishedWorkData) => init_player_finished_work, has_player_finished_work {
        action_id: opt_id(set_action_id, has_action_id, get_action_id),
        player: entity(init_player, get_player),
        target: entity(init_target, get_target),
    },
    PlayerFished(FishedData) => init_player_fished, has_player_fished {
        fish: id(set_fish, get_fish),
        method: kind(set_method, get_method),
        player: entity(init_player, get_player),
    },
    PlayerGhosted(GhostedData) => init_player_ghosted, has_player_ghosted {
        corpse: flag(set_corpse, get_corpse),
        player: entity(init_player, get_player),
    },
    PlayerHarvested(HarvestedData) => init_player_harvested, has_player_harvested {
        player: entity(init_player, get_player),
        source: entity(init_source, get_source),
    },
    PlayerIncident(IncidentData) => init_player_incident, has_player_incident {
        kind: kind(set_kind, get_kind),
        player: entity(init_player, get_player),
    },
    PlayerItemDeployed(ItemDeployedData) => init_player_item_deployed, has_player_item_deployed {
        player: entity(init_player, get_player),
        item: id(set_item, get_item),
        position: optional(init_position, has_position, get_position, write_position, read_position),
    },
    PlayerLoaded(PlayerLoadedData) => init_player_loaded, has_player_loaded {
        player: entity(init_player, get_player),
        is_ghost: flag(set_is_ghost, get_is_ghost),
        age_seconds: optional(init_age_seconds, has_age_seconds, get_age_seconds, write_number, read_number),
    },
    PlayerMigrationStarted(MigrationStartedData) => init_player_migration_started, has_player_migration_started {
        player: entity(init_player, get_player),
        destination_shard_id: id(set_destination_shard_id, get_destination_shard_id),
    },
    PlayerPicked(PickedData) => init_player_picked, has_player_picked {
        player: entity(init_player, get_player),
        source: opt_id(set_source, has_source, get_source),
        count: count(set_count, get_count),
    },
    PlayerPlanted(PlantedData) => init_player_planted, has_player_planted {
        player: entity(init_player, get_player),
        position: optional(init_position, has_position, get_position, write_position, read_position),
    },
    PlayerPublicChat(PublicChatData) => init_player_public_chat, has_player_public_chat {
        userid: opt_id(set_userid, has_userid, get_userid),
        name: opt_text(set_name, has_name, get_name),
        prefab: opt_id(set_prefab, has_prefab, get_prefab),
        message: message(set_message, has_message, get_message),
        emote: flag(set_emote, get_emote),
    },
    PlayerRecipeUnlocked(RecipeUnlockedData) => init_player_recipe_unlocked, has_player_recipe_unlocked {
        player: entity(init_player, get_player),
        recipe: id(set_recipe, get_recipe),
    },
    PlayerRevivalBound(RevivalBoundData) => init_player_revival_bound, has_player_revival_bound {
        player: entity(init_player, get_player),
        source: id(set_source, get_source),
    },
    PlayerRevived(RevivedData) => init_player_revived, has_player_revived {
        player: entity(init_player, get_player),
        method: kind(set_method, get_method),
        reviver: optional(init_reviver, has_reviver, get_reviver, write_entity, read_entity),
        age_seconds: optional(init_age_seconds, has_age_seconds, get_age_seconds, write_number, read_number),
    },
    PlayerShardLeft(PlayerData) => init_player_shard_left, has_player_shard_left {
        player: entity(init_player, get_player),
    },
    PlayerTraded(TradedData) => init_player_traded, has_player_traded {
        player: entity(init_player, get_player),
        giver: entity(init_giver, get_giver),
        item: id(set_item, get_item),
    },
    WorldDaywalkerDefeated(DaywalkerDefeatedData) => init_world_daywalker_defeated, has_world_daywalker_defeated {
        shard_id: id(set_shard_id, get_shard_id),
    },
    WorldRiftChanged(RiftChangedData) => init_world_rift_changed, has_world_rift_changed {
        active: flag(set_active, get_active),
        rift: entity(init_rift, get_rift),
    },
    WorldRiftUnlocked(RiftUnlockedData) => init_world_rift_unlocked, has_world_rift_unlocked {
        kind: kind(set_kind, get_kind),
    },
}

fn write_condition(mut out: wire::condition_data::Builder<'_>, value: &ConditionData) {
    write_entity(out.reborrow().init_player(), value.player());
    match value {
        ConditionData::FireDamage { active, .. } => out.set_fire_damage(*active),
        ConditionData::Freezing { active, .. } => out.set_freezing(*active),
        ConditionData::LunarBurn { active, .. } => out.set_lunar_burn(*active),
        ConditionData::Overheating { active, .. } => out.set_overheating(*active),
        ConditionData::Sanity { state, .. } => out.set_sanity(state.clone().into()),
        ConditionData::Starving { active, .. } => out.set_starving(*active),
    }
}

fn read_condition(input: wire::condition_data::Reader<'_>) -> Result<ConditionData> {
    use wire::condition_data::Which;
    let player = read_entity(input.get_player()?)?;
    Ok(match input.which()? {
        Which::FireDamage(active) => ConditionData::FireDamage { active, player },
        Which::Freezing(active) => ConditionData::Freezing { active, player },
        Which::LunarBurn(active) => ConditionData::LunarBurn { active, player },
        Which::Overheating(active) => ConditionData::Overheating { active, player },
        Which::Sanity(state) => ConditionData::Sanity {
            state: state?.into(),
            player,
        },
        Which::Starving(active) => ConditionData::Starving { active, player },
        Which::Invalid(()) => bail!("missing player condition"),
    })
}

fn write_pause(mut out: wire::pause_data::Builder<'_>, value: &PauseData) {
    match value {
        PauseData::Server {
            autopause,
            gameautopause,
            pause,
            source,
        } => {
            let mut server = out.init_server();
            server.set_autopause(*autopause);
            server.set_gameautopause(*gameautopause);
            server.set_pause(*pause);
            if let Some(source) = source {
                server.set_source(source.as_str());
            }
        }
        PauseData::Simulation { paused } => out.set_simulation(*paused),
    }
}

fn read_pause(input: wire::pause_data::Reader<'_>) -> Result<PauseData> {
    use wire::pause_data::Which;
    Ok(match input.which()? {
        Which::Server(server) if input.has_server() => {
            let server = server?;
            PauseData::Server {
                autopause: server.get_autopause(),
                gameautopause: server.get_gameautopause(),
                pause: server.get_pause(),
                source: optional_text(server.has_source(), bounded(server.get_source()))?,
            }
        }
        Which::Simulation(paused) => PauseData::Simulation { paused },
        _ => bail!("missing pause details"),
    })
}

// Lower bounds in the original frame include one separator per item. The array
// brackets cover the final separator. A roll costs 2 bytes and a quoted ID costs 4.
fn list_len(count: usize, min_bytes: usize) -> Result<u32> {
    ensure!(count <= MAX_EVENT_BYTES / min_bytes, "game list too long");
    Ok(count.try_into()?)
}

fn write_presence(mut out: wire::presence_data::Builder<'_>, value: &PresenceData) -> Result<()> {
    let mut clients = out
        .reborrow()
        .init_clients(list_len(value.clients.len(), 4)?);
    for (index, id) in (0..).zip(&value.clients) {
        clients.set(index, id.0.as_str());
    }
    let mut players = out
        .reborrow()
        .init_players(list_len(value.players.len(), 8)?);
    for (index, player) in (0..).zip(&value.players) {
        let mut entry = players.reborrow().get(index);
        entry.set_userid(player.userid.0.as_str());
        entry.set_prefab(player.prefab.0.as_str());
        entry.set_is_ghost(player.is_ghost);
        if let Some(loaded) = player.loaded {
            entry.init_loaded().set_value(loaded);
        }
    }
    out.set_reason(value.reason.clone().into());
    write_world(out.init_world(), &value.world);
    Ok(())
}

fn read_presence(input: wire::presence_data::Reader<'_>) -> Result<PresenceData> {
    ensure!(
        input.has_world() && input.has_clients() && input.has_players(),
        "incomplete presence"
    );
    let clients = input.get_clients()?;
    let players = input.get_players()?;
    list_len(clients.len() as usize, 4)?;
    list_len(players.len() as usize, 8)?;
    // Several list entries can point to the same string. Bound the expanded IDs too.
    let mut remaining = MAX_EVENT_BYTES;
    let mut id = |value: capnp::Result<capnp::text::Reader<'_>>| {
        let value = value?;
        remaining = remaining
            .checked_sub(value.len())
            .context("presence too large")?;
        identifier(Ok(value))
    };
    let clients = clients.iter().map(&mut id).collect::<Result<_>>()?;
    let players = players
        .iter()
        .map(|entry| {
            Ok(PresencePlayer {
                userid: id(entry.get_userid())?,
                prefab: id(entry.get_prefab())?,
                loaded: entry
                    .has_loaded()
                    .then(|| entry.get_loaded())
                    .transpose()?
                    .map(|v| v.get_value()),
                is_ghost: entry.get_is_ghost(),
            })
        })
        .collect::<Result<_>>()?;
    Ok(PresenceData {
        clients,
        players,
        world: read_world(input.get_world()?)?,
        reason: input.get_reason()?.into(),
    })
}

fn write_vote(
    mut out: wire::vote_started_data::Builder<'_>,
    command: &Identifier,
    starter: &Option<Identifier>,
    target: &Option<Identifier>,
) {
    out.set_command(command.0.as_str());
    if let Some(starter) = starter {
        out.set_starter_userid(starter.0.as_str());
    }
    if let Some(target) = target {
        out.set_target_userid(target.0.as_str());
    }
}

fn read_vote(input: wire::vote_started_data::Reader<'_>) -> Result<VoteStartedData> {
    Ok(VoteStartedData {
        command: identifier(input.get_command())?,
        starter_userid: optional_id(input.has_starter_userid(), input.get_starter_userid())?,
        target_userid: optional_id(input.has_target_userid(), input.get_target_userid())?,
    })
}

fn write_state(mut out: wire::state_data::Builder<'_>, state: &StateData) {
    match state {
        StateData::Cavemoonphase { value } => out.set_cavemoonphase(value.0.as_str()),
        StateData::Cavephase { value } => out.set_cavephase(value.0.as_str()),
        StateData::Cycles { value } => out.set_cycles(value.0),
        StateData::Isacidraining { value } => out.set_isacidraining(*value),
        StateData::Islunarhailing { value } => out.set_islunarhailing(*value),
        StateData::Israining { value } => out.set_israining(*value),
        StateData::Issnowing { value } => out.set_issnowing(*value),
        StateData::Moonphase { value } => out.set_moonphase(value.0.as_str()),
        StateData::Nightmarephase { value } => out.set_nightmarephase(value.0.as_str()),
        StateData::Phase { value } => out.set_phase(value.0.as_str()),
        StateData::Season { value } => out.set_season(value.0.as_str()),
    }
}

fn read_state(input: wire::state_data::Reader<'_>) -> Result<StateData> {
    use wire::state_data::Which;
    Ok(match input.which()? {
        Which::Cavemoonphase(value) => StateData::Cavemoonphase {
            value: identifier(value)?,
        },
        Which::Cavephase(value) => StateData::Cavephase {
            value: identifier(value)?,
        },
        Which::Cycles(value) => StateData::Cycles {
            value: Counter(value),
        },
        Which::Isacidraining(value) => StateData::Isacidraining { value },
        Which::Islunarhailing(value) => StateData::Islunarhailing { value },
        Which::Israining(value) => StateData::Israining { value },
        Which::Issnowing(value) => StateData::Issnowing { value },
        Which::Moonphase(value) => StateData::Moonphase {
            value: identifier(value)?,
        },
        Which::Nightmarephase(value) => StateData::Nightmarephase {
            value: identifier(value)?,
        },
        Which::Phase(value) => StateData::Phase {
            value: identifier(value)?,
        },
        Which::Season(value) => StateData::Season {
            value: identifier(value)?,
        },
        Which::Invalid(()) => bail!("missing world state"),
    })
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeSet, process::Command};

    use capnp::message::TypedBuilder;

    use super::*;

    #[test]
    fn every_lua_event_round_trips_through_the_wire() -> Result<()> {
        let output = Command::new("luajit")
            .current_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
            .args([
                "tests/lua/event_contract.lua",
                ".",
                "dst-scripts/scripts",
                "play",
            ])
            .output()?;
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let mut seen = BTreeSet::new();
        for frame in output
            .stdout
            .split(|b| *b == b'\n')
            .filter_map(|line| line.strip_prefix(b"DST_OTEL|"))
        {
            let body = crate::events::parse(frame)?.body;
            seen.insert(body.name());
            let mut message = TypedBuilder::<wire::event_body::Owned>::new_default();
            write_body(message.init_root(), &body)?;
            let bytes = capnp::serialize::write_message_to_words(message.borrow_inner());
            let reader = capnp::serialize::read_message(&bytes[..], Default::default())?;
            assert_eq!(read_body(reader.get_root()?)?, body);
        }
        assert_eq!(seen, EVENT_NAMES.iter().copied().collect());
        Ok(())
    }

    #[test]
    fn game_numbers_keep_exact_values_and_reject_invalid_decimals() -> Result<()> {
        let mut number = TypedBuilder::<wire::finite_number::Owned>::new_default();
        for value in [
            "0",
            "-0",
            "-0.0",
            "1.0",
            "0.125",
            "-9223372036854775808",
            "18446744073709551615",
            "123456789012345678901234567890",
            "0.12345678901234567890123456789",
        ] {
            let expected = FiniteNumber(value.parse()?);
            write_number(number.init_root(), &expected);
            assert_eq!(read_number(number.get_root_as_reader()?)?, expected);
        }
        for value in ["1e400", "1 extra", "NaN", ""] {
            number.init_root().set_decimal(value);
            assert!(read_number(number.get_root_as_reader()?).is_err());
        }
        number.init_root().set_float(f64::INFINITY);
        assert!(read_number(number.get_root_as_reader()?).is_err());
        Ok(())
    }

    #[test]
    fn missing_payloads_are_rejected_but_empty_text_and_zero_age_survive() -> Result<()> {
        let mut message = TypedBuilder::<wire::event_body::Owned>::new_default();
        message.init_root();
        assert!(read_body(message.get_root_as_reader()?).is_err());
        message.init_root().init_server_pause_changed();
        assert!(read_body(message.get_root_as_reader()?).is_err());
        message.init_root().init_world_state_changed();
        assert!(read_body(message.get_root_as_reader()?).is_err());
        let mut presence = message.init_root().init_server_presence();
        presence.reborrow().init_clients(0);
        presence.init_players(0);
        assert!(read_body(message.get_root_as_reader()?).is_err());
        message.init_root().init_player_public_chat();
        assert!(read_body(message.get_root_as_reader()?).is_err());
        for body in [
            EventBody::PlayerPublicChat(PublicChatData {
                name: Some(String::new()),
                message: String::new(),
                userid: None,
                prefab: None,
                emote: false,
            }),
            EventBody::PlayerLoaded(PlayerLoadedData {
                player: EntityRef {
                    guid: PositiveCounter(1),
                    prefab: Identifier("wilson".into()),
                    userid: None,
                },
                age_seconds: Some(FiniteNumber(0.into())),
                is_ghost: false,
            }),
        ] {
            write_body(message.init_root(), &body)?;
            assert_eq!(read_body(message.get_root_as_reader()?)?, body);
        }
        Ok(())
    }

    #[test]
    fn bounds_roll_counts_and_expanded_presence_text() -> Result<()> {
        let mut message = TypedBuilder::<wire::event_body::Owned>::new_default();
        let mut dice = message.init_root().init_player_dice_rolled();
        dice.set_max(6);
        let mut rolls = dice.init_rolls((MAX_EVENT_BYTES / 2 + 1) as u32);
        for i in 0..rolls.len() {
            rolls.set(i, 1);
        }
        assert!(read_body(message.get_root_as_reader()?).is_err());

        let mut presence = message.init_root().init_server_presence();
        presence.reborrow().init_world();
        presence.reborrow().init_players(0);
        let mut clients = presence.init_clients((MAX_EVENT_BYTES / 128 + 1) as u32);
        let id = "a".repeat(128);
        for i in 0..clients.len() {
            clients.set(i, id.as_str());
        }
        assert!(read_body(message.get_root_as_reader()?).is_err());
        Ok(())
    }
}
