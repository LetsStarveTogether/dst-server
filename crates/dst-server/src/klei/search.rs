use std::{collections::HashSet, hash::Hash};

use super::*;

/// All supplied conditions must match. Numeric bounds are inclusive and name searches ignore case.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LobbyFilter {
    pub host: Option<String>,
    pub name_contains: Option<String>,
    /// Each entry must match a whole tag in Klei's comma-separated list.
    pub tags: Vec<String>,
    pub min_players: Option<u32>,
    pub max_players: Option<u32>,
    pub min_free_slots: Option<u32>,
    pub password: Option<bool>,
    pub paused: Option<bool>,
    pub dedicated: Option<bool>,
    pub mods: Option<bool>,
    pub pvp: Option<bool>,
    pub allow_new_players: Option<bool>,
    pub clan_only: Option<bool>,
    pub client_hosted: Option<bool>,
    pub lan_only: Option<bool>,
    pub season: Option<String>,
    pub build: Option<u64>,
    pub mode: Option<String>,
    pub intent: Option<String>,
}

/// Room details must still match the lobby filter. Player conditions apply to one player.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RoomFilter {
    pub lobby: LobbyFilter,
    pub min_day: Option<u64>,
    pub max_day: Option<u64>,
    pub player_name_contains: Option<String>,
    pub player_netid: Option<String>,
    pub player_prefab: Option<String>,
}

enum RoomMatch {
    Matched,
    Unmatched,
    UnknownDay,
    UnknownPlayers,
}

fn validate_terms(fields: &[(&str, &Option<String>)]) -> Result<()> {
    for (field, term) in fields {
        if let Some(term) = term {
            validate_text(field, term)?;
        }
    }
    Ok(())
}

fn name_pattern(field: &str, term: &Option<String>) -> Result<Option<Regex>> {
    validate_terms(&[(field, term)])?;
    term.as_deref()
        .map(|term| {
            regex::RegexBuilder::new(&regex::escape(term))
                .case_insensitive(true)
                .build()
        })
        .transpose()
        .map_err(|_| Error::invalid(field, "could not compile name filter"))
}

impl LobbyFilter {
    fn matcher(&self) -> Result<impl Fn(&Lobby) -> bool> {
        if self
            .min_players
            .zip(self.max_players)
            .is_some_and(|(min, max)| min > max)
        {
            return Err(Error::invalid(
                "min_players",
                "min_players exceeds max_players",
            ));
        }
        if self.tags.len() > 64
            || self
                .tags
                .iter()
                .any(|tag| !valid_text(tag) || tag.contains(','))
        {
            return Err(Error::invalid(
                "tags",
                "expected at most 64 nonblank tags without commas or NUL, up to 4096 bytes each",
            ));
        }
        validate_terms(&[
            ("host", &self.host),
            ("season", &self.season),
            ("mode", &self.mode),
            ("intent", &self.intent),
        ])?;
        let name = name_pattern("name_contains", &self.name_contains)?;
        Ok(move |lobby: &Lobby| self.matches(lobby, name.as_ref()))
    }

    fn matches(&self, lobby: &Lobby, name: Option<&Regex>) -> bool {
        self.host.as_ref().is_none_or(|v| *v == lobby.host)
            && self.min_players.is_none_or(|v| lobby.connected >= v)
            && self.max_players.is_none_or(|v| lobby.connected <= v)
            && self
                .min_free_slots
                .is_none_or(|v| lobby.maxconnections.saturating_sub(lobby.connected) >= v)
            && self.password.is_none_or(|v| v == lobby.password)
            && self.paused.is_none_or(|v| v == lobby.serverpaused)
            && self.dedicated.is_none_or(|v| v == lobby.dedicated)
            && self.mods.is_none_or(|v| v == lobby.mods)
            && self.pvp.is_none_or(|v| v == lobby.pvp)
            && self
                .allow_new_players
                .is_none_or(|v| v == lobby.allownewplayers)
            && self.clan_only.is_none_or(|v| v == lobby.clanonly)
            && self.client_hosted.is_none_or(|v| v == lobby.clienthosted)
            && self.lan_only.is_none_or(|v| v == lobby.lanonly)
            && (self.season.is_none() || self.season == lobby.season)
            && self.build.is_none_or(|v| v == lobby.v)
            && (self.mode.is_none() || self.mode == lobby.mode)
            && self.intent.as_ref().is_none_or(|v| *v == lobby.intent)
            && name.is_none_or(|pattern| pattern.is_match(&lobby.name))
            && self.tags.iter().all(|wanted| {
                lobby
                    .tags
                    .as_deref()
                    .is_some_and(|tags| tags.split(',').any(|tag| tag.trim() == wanted.trim()))
            })
    }
}

impl RoomFilter {
    fn validate_details(&self) -> Result<()> {
        if self
            .min_day
            .zip(self.max_day)
            .is_some_and(|(min, max)| min > max)
        {
            return Err(Error::invalid("min_day", "min_day exceeds max_day"));
        }
        validate_terms(&[
            ("player_netid", &self.player_netid),
            ("player_prefab", &self.player_prefab),
        ])
    }

    fn matches_players(&self, players: &[Player], name: Option<&Regex>) -> bool {
        (name.is_none() && self.player_netid.is_none() && self.player_prefab.is_none())
            || players.iter().any(|player| {
                self.player_netid
                    .as_ref()
                    .is_none_or(|v| *v == player.netid)
                    && self
                        .player_prefab
                        .as_ref()
                        .is_none_or(|v| *v == player.prefab)
                    && name.is_none_or(|pattern| pattern.is_match(&player.name))
            })
    }

    fn matches_day(&self, room: &Room) -> Option<bool> {
        if self.min_day.is_none() && self.max_day.is_none() {
            return Some(true);
        }
        let day = room.progress().day?;
        Some(self.min_day.is_none_or(|v| day >= v) && self.max_day.is_none_or(|v| day <= v))
    }

    fn matches(
        &self,
        room: &Room,
        matches_lobby: &impl Fn(&Lobby) -> bool,
        player_name: Option<&Regex>,
    ) -> RoomMatch {
        if !matches_lobby(&room.lobby) {
            return RoomMatch::Unmatched;
        }
        let players_match = self.matches_players(&room.players, player_name);
        if !players_match && room.players.len() >= room.lobby.connected as usize {
            return RoomMatch::Unmatched;
        }
        match self.matches_day(room) {
            Some(false) => RoomMatch::Unmatched,
            _ if !players_match => RoomMatch::UnknownPlayers,
            None => RoomMatch::UnknownDay,
            Some(true) => RoomMatch::Matched,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchSummary {
    pub matched: usize,
    /// Number of matches reporting at least one connected player.
    pub active: usize,
    pub players: u64,
    pub capacity: u64,
    /// Malformed rows, excluding those known to belong to a different requested host.
    pub invalid_lobbies: usize,
    /// A request failed, a row was invalid, a room disappeared, or a filter could not be checked.
    pub incomplete: bool,
}

impl SearchSummary {
    fn add(&mut self, lobby: &Lobby) {
        self.matched += 1;
        self.active += usize::from(lobby.connected > 0);
        self.players += u64::from(lobby.connected);
        self.capacity += u64::from(lobby.maxconnections);
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueryFailure<Q> {
    pub query: Q,
    pub error: Error,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct LobbySearch {
    pub lobbies: Vec<Lobby>,
    pub lobby_errors: Vec<QueryFailure<LobbyQuery>>,
    pub summary: SearchSummary,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RoomSearch {
    pub rooms: Vec<Room>,
    pub lobby_errors: Vec<QueryFailure<LobbyQuery>>,
    pub room_errors: Vec<QueryFailure<RoomQuery>>,
    pub missing: Vec<RoomQuery>,
    pub unmatched: Vec<RoomQuery>,
    pub unknown_day: Vec<RoomQuery>,
    /// No listed player matched, but the room reported more connected players.
    pub unknown_players: Vec<RoomQuery>,
    pub summary: SearchSummary,
}

fn unique<T: Copy + Hash + Eq>(values: &[T]) -> Vec<T> {
    let mut seen = HashSet::new();
    values.iter().copied().filter(|v| seen.insert(*v)).collect()
}

impl KleiClient {
    /// Keep the first matching (region, row_id) in the requested region/platform order.
    pub async fn search_lobbies(&self) -> Result<LobbySearch> {
        self.search_lobbies_with(SearchOptions::default()).await
    }

    pub async fn search_lobbies_with(
        &self,
        options: SearchOptions<LobbyFilter>,
    ) -> Result<LobbySearch> {
        self.matching_lobbies(
            &options,
            options.filter.host.as_deref(),
            &options.filter.matcher()?,
        )
        .await
    }

    async fn matching_lobbies<F>(
        &self,
        options: &SearchOptions<F>,
        host: Option<&str>,
        matches_lobby: &impl Fn(&Lobby) -> bool,
    ) -> Result<LobbySearch> {
        let mut search = LobbySearch::default();
        let mut seen = HashSet::new();
        let (regions, platforms) = options.selections(&self.config);
        for QueryResult { query, result } in self
            .lobby_batches(&unique(regions), &unique(platforms), host, options.batch())
            .await?
        {
            let batch = match result {
                Outcome::Success { value } => value,
                Outcome::Failure { error } => {
                    search.lobby_errors.push(QueryFailure { query, error });
                    continue;
                }
            };
            search.summary.invalid_lobbies += batch.invalid;
            for lobby in batch.rows.into_iter().filter(matches_lobby) {
                if seen.insert((lobby.region, lobby.row_id.clone())) {
                    search.summary.add(&lobby);
                    search.lobbies.push(lobby);
                }
            }
        }
        search.summary.incomplete =
            !search.lobby_errors.is_empty() || search.summary.invalid_lobbies > 0;
        Ok(search)
    }

    /// Fetch details only for matching lobby rows, then recheck the latest data.
    pub async fn search_rooms(&self) -> Result<RoomSearch> {
        self.search_rooms_with(SearchOptions::default()).await
    }

    pub async fn search_rooms_with(
        &self,
        options: SearchOptions<RoomFilter>,
    ) -> Result<RoomSearch> {
        self.require_token()?;
        let filter = &options.filter;
        filter.validate_details()?;
        let player_name = name_pattern("player_name_contains", &filter.player_name_contains)?;
        let matches_lobby = filter.lobby.matcher()?;
        let candidates = self
            .matching_lobbies(&options, filter.lobby.host.as_deref(), &matches_lobby)
            .await?;
        let queries = candidates.lobbies.into_iter().map(|lobby| RoomQuery {
            row_id: lobby.row_id,
            region: lobby.region,
        });
        let mut search = RoomSearch {
            lobby_errors: candidates.lobby_errors,
            ..Default::default()
        };
        search.summary.invalid_lobbies = candidates.summary.invalid_lobbies;
        for QueryResult { query, result } in self.get_rooms_with(queries, options.batch()).await? {
            match result {
                Outcome::Failure { error } => {
                    search.room_errors.push(QueryFailure { query, error })
                }
                Outcome::Success { value: None } => search.missing.push(query),
                Outcome::Success { value: Some(room) } => {
                    match filter.matches(&room, &matches_lobby, player_name.as_ref()) {
                        RoomMatch::UnknownDay => search.unknown_day.push(query),
                        RoomMatch::UnknownPlayers => search.unknown_players.push(query),
                        RoomMatch::Unmatched => search.unmatched.push(query),
                        RoomMatch::Matched => {
                            search.summary.add(&room.lobby);
                            search.rooms.push(room);
                        }
                    }
                }
            }
        }
        search.summary.incomplete = candidates.summary.incomplete
            || !search.room_errors.is_empty()
            || !search.missing.is_empty()
            || !search.unknown_day.is_empty()
            || !search.unknown_players.is_empty();
        Ok(search)
    }
}
