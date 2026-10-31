//! Route player operations using the observed world session and entity identity.
use super::*;

pub(super) fn matches_user(value: &Value, userid: &str) -> bool {
    value.is_null() || value["userid"] == userid
}

#[derive(Deserialize, garde::Validate)]
#[garde(allow_unvalidated)]
struct PlayerObservation {
    #[garde(length(chars, min = 1))]
    session_id: String,
    present: bool,
    departing: bool,
    #[serde(deserialize_with = "Option::deserialize")]
    loaded: Option<bool>,
    #[serde(deserialize_with = "Option::deserialize")]
    #[garde(range(min = 1, max = MAX_SAFE_INTEGER))]
    guid: Option<u64>,
    #[serde(default)]
    player: Value,
}

impl Room {
    async fn locate(
        &self,
        userid: &str,
        requested: Option<&str>,
        include_details: bool,
    ) -> Result<(PlayerLocation, Option<u64>)> {
        let mut observations = Vec::new();
        for (name, initial) in self
            .ready_worlds()?
            .into_iter()
            .filter(|(name, _)| requested.is_none_or(|target| name == target))
        {
            let reply = self
                .native(
                    &name,
                    "locate_player",
                    json!({"userid":userid, "include_details":include_details}),
                )
                .await?;
            let invalid = || {
                shard_check(
                    &name,
                    "locate_player",
                    Error::new(ErrorCode::Protocol, "invalid native player observation"),
                )
            };
            if !reply.is_object() {
                return Err(invalid());
            }
            let observed: PlayerObservation =
                crate::validation::decode(reply).map_err(|_| invalid())?;
            if !observed.present && (observed.guid.is_some() || !observed.player.is_null())
                || observed.guid.is_none() && (observed.loaded.is_some() || observed.departing)
                || include_details && observed.present && observed.player["userid"] != userid
            {
                return Err(invalid());
            }
            if identity(&self.driver(&name)?.snapshot())? != initial
                || observed.session_id != initial.session_id
            {
                return Err(Error::new(
                    ErrorCode::StaleReference,
                    "world changed while locating the player",
                ));
            }
            if observed.present {
                observations.push((name, initial, observed));
            }
        }
        let avatars: Vec<_> = observations
            .iter()
            .filter(|(_, _, observed)| observed.guid.is_some())
            .collect();
        let active: Vec<_> = avatars
            .iter()
            .copied()
            .filter(|(_, _, observed)| !observed.departing && observed.loaded != Some(false))
            .collect();
        let departing = avatars
            .iter()
            .copied()
            .find(|(_, _, observed)| observed.departing);
        let state = if active.len() > 1 {
            PlayerState::Conflict
        } else if departing.is_some() {
            PlayerState::Departing
        } else if active.len() == 1 {
            PlayerState::Active
        } else if !observations.is_empty() {
            PlayerState::Loading
        } else {
            PlayerState::Disconnected
        };
        let found = departing
            .or_else(|| active.first().or(avatars.first()).copied())
            .or(match observations.as_slice() {
                [client] => Some(client),
                _ => None,
            });
        Ok((
            PlayerLocation {
                userid: userid.into(),
                shard: found.map(|(name, _, _)| name.clone()),
                identity: found.map(|(_, identity, _)| identity.clone()),
                state,
                player: found
                    .or_else(|| observations.first())
                    .map(|(_, _, observed)| observed.player.clone())
                    .unwrap_or(Value::Null),
            },
            found.and_then(|(_, _, observed)| observed.guid),
        ))
    }
    pub(super) async fn player_request(
        &self,
        target: &Target,
        request: &Request,
    ) -> Result<RoomReply> {
        let userid = request.userid().expect("player request has a userid");
        let requested = match target {
            Target::Shard(name) => Some(name.as_str()),
            Target::Room => None,
        };
        let include_details = matches!(request, Request::GetPlayer { .. });
        let (location, guid) = self.locate(userid, requested, include_details).await?;
        if include_details {
            return if requested.is_some() {
                Ok(RoomReply::Native(location.player))
            } else {
                Ok(RoomReply::Player(Box::new(location)))
            };
        }
        let (name, current) = location.require_active()?;
        let args = player_arguments(request.arguments()?, current, guid)?;
        if let Request::Migrate { shard_id, .. } = request {
            let mut destination = None;
            for candidate in self.drivers().into_keys() {
                if self.runtime(&candidate).await?.shard_id == *shard_id {
                    destination = Some(candidate);
                }
            }
            let destination = destination.ok_or_else(|| {
                Error::new(
                    ErrorCode::Invalid,
                    "migration destination is not a configured shard",
                )
            })?;
            if destination == name {
                return Err(Error::new(
                    ErrorCode::Invalid,
                    "player already occupies the requested shard",
                ));
            }
        }
        let result = self.native(name, request.method(), args).await?;
        if matches!(request, Request::Despawn { .. }) {
            let accepted = native_result::<bool>("despawn", result)
                .map_err(|cause| unconfirmed("despawn", name, cause, None))?;
            if !accepted {
                return Ok(RoomReply::Bool(false));
            }
            let deadline = Instant::now() + COMMAND;
            loop {
                let (observed, observed_guid) = self
                    .locate(userid, None, false)
                    .await
                    .map_err(|cause| unconfirmed("despawn", name, cause, None))?;
                let completed =
                    observed_guid != guid || observed.identity.as_ref() != Some(current);
                if completed {
                    return Ok(RoomReply::Bool(true));
                }
                if Instant::now() >= deadline {
                    return Err(Error::new(
                        ErrorCode::Unknown,
                        "player removal did not finish",
                    ));
                }
                sleep(Duration::from_millis(100)).await;
            }
        }

        match request {
            Request::Inventory { .. } if !matches_user(&result, userid) => Err(Error::new(
                ErrorCode::Protocol,
                "inventory belongs to another player",
            )),
            Request::Inventory { .. } => Ok(RoomReply::Native(result)),
            Request::Give { .. } | Request::Remove { .. } => {
                native_result(request.method(), result).map(RoomReply::Count)
            }
            _ => native_result(request.method(), result).map(RoomReply::Bool),
        }
    }

    pub(super) async fn check_remote_vote_access(
        &self,
        master: &str,
        starter: &str,
        args: &mut Value,
    ) -> Result<()> {
        let (location, guid) = self.locate(starter, None, false).await?;
        // The master can check a connected lobby client without a character.
        if guid.is_none() {
            return Ok(());
        }
        let (shard, current) = location.require_active()?;
        if shard != master {
            let mut check = player_arguments(args.clone(), current, guid)?;
            check["userid"] = json!(starter);
            let hash = vote_result(self.native(shard, "check_vote_access", check).await?)?;
            args["_checked_command_hash"] = json!(hash.as_i64().ok_or_else(|| {
                Error::new(
                    ErrorCode::Protocol,
                    "invalid vote command hash from starter's shard",
                )
            })?);
        }
        Ok(())
    }

    pub(super) async fn kick(&self, userid: &str) -> Result<RoomReply> {
        let deadline = Instant::now() + COMMAND;
        let mut kicked = false;
        loop {
            // A migrating client can reconnect on a different shard during a kick.
            let args = json!({"userid":userid});
            kicked |= any_true(
                self.all("kick", args.clone()).await,
                ErrorCode::PartialFailure,
                "some shards could not disconnect the client",
            )?;
            if !any_true(
                self.all("is_connected", args).await,
                ErrorCode::Unknown,
                "could not confirm client disconnection",
            )? {
                return Ok(RoomReply::Bool(kicked));
            }
            if Instant::now() >= deadline {
                return Err(Error::new(
                    ErrorCode::Unknown,
                    "client disconnection did not finish",
                ));
            }
            sleep(Duration::from_millis(100)).await;
        }
    }
}

fn player_arguments(
    mut args: Value,
    current: &SessionIdentity,
    guid: Option<u64>,
) -> Result<Value> {
    args["_expected_session_id"] = json!(current.session_id);
    args["_expected_generation"] = json!(current.generation);
    args["_expected_guid"] = json!(
        guid.ok_or_else(|| Error::new(ErrorCode::NotReady, "player entity has no native GUID"))?
    );
    Ok(args)
}

fn any_true(shards: Vec<ShardResult>, code: ErrorCode, message: &str) -> Result<bool> {
    let mut found = false;
    for shard in &shards {
        match &shard.result {
            Outcome::Success {
                value: Value::Bool(value),
            } => found |= value,
            _ => return Err(Error::new(code, message).with_details(json!(shards))),
        }
    }
    Ok(found)
}
