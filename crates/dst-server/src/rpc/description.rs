use std::collections::BTreeSet;

use super::{MAX_OUTCOME, Result, codec, transport};
use crate::{
    model::{METHODS, MethodDescription, Scope},
    room_rpc_capnp::description::{self, Scope as WireScope},
};

#[derive(Debug, Default, serde::Serialize)]
pub struct Description {
    pub room: Vec<MethodDescription>,
    pub shard: Vec<MethodDescription>,
}

pub(super) fn write(out: description::Builder<'_>) -> Result<()> {
    let mut items = out.init_methods(METHODS.len() as u32);
    let mut budget = codec::Budget::new(MAX_OUTCOME);
    for (index, method) in METHODS.iter().enumerate() {
        let mut item = items.reborrow().get(index as u32);
        item.set_name(method.name);
        item.set_mutation(method.mutation);
        item.set_scope(match method.scopes {
            [Scope::Room] => WireScope::Room,
            [Scope::Shard] => WireScope::Shard,
            [Scope::Room, Scope::Shard] => WireScope::Both,
            _ => unreachable!("invalid method scopes"),
        });
        item.set_default_timeout(method.default_timeout);
        codec::write_value(
            item.init_arguments_schema(),
            &method.description().arguments_schema,
            &mut budget,
            0,
        )?;
    }
    Ok(())
}

pub(super) fn read(input: description::Reader<'_>) -> Result<Description> {
    codec::check_size(input.total_size().map_err(transport)?, MAX_OUTCOME)?;
    if !input.has_methods() {
        return Err(transport("missing RPC method descriptions"));
    }
    let mut methods = Description::default();
    let mut seen = BTreeSet::new();
    let mut budget = codec::Budget::new(MAX_OUTCOME);
    for item in input.get_methods().map_err(transport)? {
        let name = item
            .get_name()
            .map_err(transport)?
            .to_str()
            .map_err(transport)?;
        let timeout = item.get_default_timeout();
        if name.is_empty()
            || !seen.insert(name)
            || !timeout.is_finite()
            || timeout <= 0.0
            || !item.has_arguments_schema()
        {
            return Err(transport("invalid RPC method description"));
        }
        budget.text(name)?;
        let scope = item.get_scope().map_err(transport)?;
        let method = MethodDescription {
            name: name.to_owned(),
            mutation: item.get_mutation(),
            default_timeout: timeout,
            scopes: match scope {
                WireScope::Room => vec![Scope::Room],
                WireScope::Shard => vec![Scope::Shard],
                WireScope::Both => vec![Scope::Room, Scope::Shard],
            },
            arguments_schema: codec::read_value_with_budget(
                item.get_arguments_schema().map_err(transport)?,
                &mut budget,
                0,
            )?,
        };
        match scope {
            WireScope::Room => methods.room.push(method),
            WireScope::Shard => methods.shard.push(method),
            WireScope::Both => {
                methods.room.push(method.clone());
                methods.shard.push(method);
            }
        }
    }
    Ok(methods)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn description_round_trips_the_whole_registry() {
        let mut message = capnp::message::TypedBuilder::<description::Owned>::new_default();
        write(message.init_root()).unwrap();
        let methods = read(message.get_root_as_reader().unwrap()).unwrap();
        assert_eq!(methods.room, crate::model::describe(Scope::Room));
        assert_eq!(methods.shard, crate::model::describe(Scope::Shard));
    }
}
