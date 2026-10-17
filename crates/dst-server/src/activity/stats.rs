use super::*;
use crate::{ErrorCode, host::Host};
use anyhow::ensure;
use std::{collections::BTreeSet, path::Path};

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatsOptions<R> {
    pub rooms: Option<Vec<R>>,
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
}

impl<R> Default for StatsOptions<R> {
    fn default() -> Self {
        Self {
            rooms: None,
            since: None,
            until: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StatsQuery {
    pub survivor_id: String,
    pub rooms: Option<Vec<u16>>,
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    pub as_of: DateTime<Utc>,
}

impl StatsQuery {
    fn end(&self) -> DateTime<Utc> {
        self.until.unwrap_or(self.as_of)
    }

    pub fn validate(&self) -> Result<()> {
        validate_survivor_id(&self.survivor_id)?;
        validate_window(None, Some(self.as_of))?;
        validate_window(self.since, Some(self.end()))?;
        if let Some(rooms) = &self.rooms
            && (rooms.is_empty()
                || rooms.len() > 300
                || rooms.iter().any(|n| *n > crate::rooms::MAX_ROOM_SLOT)
                || rooms.iter().collect::<BTreeSet<_>>().len() != rooms.len())
        {
            return Err(Error::invalid(
                "rooms",
                "expected a non-empty selection of unique room numbers",
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlayerStats {
    pub playtime: Duration,
    pub by_character: BTreeMap<String, Duration>,
    pub deaths: u64,
    /// Includes indirect and epic kills.
    pub kills: u64,
    pub indirect_kills: u64,
    pub epic_kills: u64,
    pub revivals: u64,
    pub rescues: u64,
    pub actions: BTreeMap<String, u64>,
    pub products: BTreeMap<String, u64>,
    pub incomplete_products: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RoomReport {
    pub stats: PlayerStats,
    pub by_shard: BTreeMap<String, Duration>,
    pub recording_since: DateTime<Utc>,
    pub gaps: Vec<Activity>,
}

#[derive(Clone, Debug, Serialize)]
pub struct StatsFailure {
    pub node: String,
    pub number: Option<u16>,
    pub error: Error,
}

#[derive(Clone, Debug, Serialize)]
pub struct PlayerReport {
    pub survivor_id: String,
    pub total: PlayerStats,
    #[serde(serialize_with = "room_pairs")]
    pub rooms: BTreeMap<RoomId, RoomReport>,
    pub failures: Vec<StatsFailure>,
    pub incomplete: bool,
}

fn room_pairs<S: serde::Serializer>(
    rooms: &BTreeMap<RoomId, RoomReport>,
    s: S,
) -> std::result::Result<S::Ok, S::Error> {
    s.collect_seq(rooms)
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Span {
    character: String,
    shard: String,
    start: i64,
    end: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RoomData {
    stats: PlayerStats,
    recording_since: DateTime<Utc>,
    gaps: Vec<Activity>,
    spans: Vec<Span>,
}

/// Host result before coalescing time across nodes.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub(crate) struct HostStats(BTreeMap<u16, Result<RoomData>>);

fn union(mut ranges: Vec<(i64, i64)>) -> Duration {
    ranges.sort_unstable();
    let mut last = 0;
    let mut ms = 0;
    for (start, end) in ranges {
        if end > last {
            ms += end - start.max(last);
            last = end;
        }
    }
    Duration::from_millis(ms as u64)
}

fn grouped(spans: &[Span], key: impl Fn(&Span) -> &str) -> BTreeMap<String, Duration> {
    let mut all = BTreeMap::<_, Vec<_>>::new();
    for s in spans {
        all.entry(key(s)).or_default().push((s.start, s.end));
    }
    all.into_iter()
        .map(|(k, v)| (k.to_owned(), union(v)))
        .collect()
}

impl PlayerStats {
    fn times(&mut self, spans: &[Span]) {
        self.playtime = union(spans.iter().map(|s| (s.start, s.end)).collect());
        self.by_character = grouped(spans, |s| &s.character);
    }

    fn count(&mut self, survivor_id: &str, row: Activity) {
        let kind = row.kind();
        let actor = row.survivor_id.as_deref() == Some(survivor_id);
        let other = row.related_survivor_id.as_deref() == Some(survivor_id);
        use ActivityData::*;
        match row.data {
            Death(d) => {
                if actor && d.is_player {
                    self.deaths += 1;
                }
                if other && !actor {
                    self.kills += d.count;
                    self.epic_kills += u64::from(d.is_epic);
                    self.indirect_kills += u64::from(d.attribution == Some(Attribution::Owner));
                }
            }
            Revival(_) => {
                if actor {
                    self.revivals += 1;
                } else if other && row.survivor_id.is_some() {
                    self.rescues += 1;
                }
            }
            Craft(p) | Pick(p) | Harvest(p) | Plant(p) | Work(p) | Fish(p) | Dish(p)
            | Deploy(p) => {
                if actor && p.count != Some(0) {
                    *self.actions.entry(kind.as_str().into()).or_default() += 1;
                }
                let producer = if kind == ActivityKind::Dish {
                    other
                } else {
                    actor
                };
                if !producer {
                    return;
                }
                let Some(products) = p.products else {
                    self.incomplete_products += 1;
                    return;
                };
                for (name, n) in products {
                    *self.products.entry(name).or_default() += u64::from(n);
                }
            }
            _ => {}
        }
    }

    fn add(&mut self, other: &Self) -> Result<()> {
        let plus = |a: u64, b: u64| {
            a.checked_add(b)
                .ok_or_else(|| Error::new(ErrorCode::Overflow, "player statistics overflow"))
        };
        self.deaths = plus(self.deaths, other.deaths)?;
        self.kills = plus(self.kills, other.kills)?;
        self.indirect_kills = plus(self.indirect_kills, other.indirect_kills)?;
        self.epic_kills = plus(self.epic_kills, other.epic_kills)?;
        self.revivals = plus(self.revivals, other.revivals)?;
        self.rescues = plus(self.rescues, other.rescues)?;
        self.incomplete_products = plus(self.incomplete_products, other.incomplete_products)?;
        for (target, source) in [
            (&mut self.products, &other.products),
            (&mut self.actions, &other.actions),
        ] {
            for (key, count) in source {
                let item = target.entry(key.clone()).or_default();
                *item = plus(*item, *count)?;
            }
        }
        Ok(())
    }
}

async fn query_room(path: &Path, query: &StatsQuery) -> anyhow::Result<RoomData> {
    let mut db = store::reader(path).await?;
    let tx = db.transaction().await?;
    let meta = store::one(&tx, "SELECT started_at, disabled_at FROM meta", ()).await?;
    let first: i64 = meta.get(0)?;
    let disabled: Option<i64> = meta.get(1)?;
    let since = query.since.map_or(first, store::boundary);
    let now = store::boundary(query.as_of);
    let requested = store::boundary(query.end());
    let until = requested.min(now);
    let mut spans = vec![];
    let mut gaps = vec![];
    let mut stats = PlayerStats::default();
    let mut add_span = |character, shard, start: i64, end: i64| {
        let start = start.max(since);
        let end = end.min(until);
        if end > start {
            spans.push(Span {
                character,
                shard,
                start,
                end,
            });
        }
    };
    store::for_player(&tx, &query.survivor_id, since, until, |row| {
        match row.data {
            ActivityData::Play(p) => add_span(
                p.character,
                row.shard.unwrap_or_default(),
                row.at.timestamp_millis(),
                row.until
                    .ok_or_else(|| anyhow::anyhow!("missing play interval end"))?
                    .timestamp_millis(),
            ),
            ActivityData::Gap(_) => gaps.push(row),
            _ => stats.count(&query.survivor_id, row),
        }
        Ok(())
    })
    .await?;
    let mut rows = tx
        .query(
            "SELECT character,shard,started_at,confirmed_at FROM active WHERE survivor_id=?",
            [query.survivor_id.as_str()],
        )
        .await?;
    while let Some(r) = rows.next().await? {
        let shard: String = r.get(1)?;
        let confirmed: i64 = r.get(3)?;
        // A report with a fixed cutoff can still grow after the next presence snapshot.
        if query.until.is_some() && confirmed.max(since) < until {
            gaps.push(Activity::gap(
                Some(shard.clone()),
                confirmed.max(since),
                until,
                Domain::Playtime,
                "awaiting_confirmation",
            )?);
        }
        add_span(r.get(0)?, shard, r.get(2)?, confirmed);
    }
    for (start, end, reason) in [
        (since, first.min(until), "before_recording"),
        (disabled.unwrap_or(until).max(since), until, "disabled"),
        (since.max(now), requested, "future"),
    ] {
        if start < end {
            gaps.push(Activity::gap(None, start, end, Domain::All, reason)?);
        }
    }
    Ok(RoomData {
        stats,
        recording_since: store::timestamp(first)?,
        gaps,
        spans,
    })
}

impl HostStats {
    pub(crate) fn validate(&self, q: &StatsQuery) -> anyhow::Result<()> {
        if let Some(numbers) = &q.rooms {
            ensure!(
                numbers.len() == self.0.len() && numbers.iter().all(|n| self.0.contains_key(n)),
                "activity reply mismatches room selection"
            );
        }
        for (&n, result) in &self.0 {
            ensure!(
                n <= crate::rooms::MAX_ROOM_SLOT,
                "invalid activity room number"
            );
            if let Ok(room) = result {
                ensure!(
                    room.spans
                        .iter()
                        .all(|s| s.start >= q.since.map_or(0, store::boundary)
                            && s.start < s.end
                            && s.end <= store::boundary(q.end().min(q.as_of))),
                    "invalid playtime bounds"
                );
                ensure!(
                    room.gaps.iter().all(|g| g.kind() == ActivityKind::Gap),
                    "invalid gap reply"
                );
            }
        }
        Ok(())
    }

    pub(crate) fn redact(&mut self) {
        for err in self.0.values_mut().filter_map(|v| v.as_mut().err()) {
            *err = Error::new(err.code, "room statistics unavailable");
        }
    }
}

impl PlayerReport {
    pub(crate) fn merge(
        survivor_id: String,
        hosts: impl IntoIterator<Item = (String, Result<HostStats>)>,
    ) -> Result<Self> {
        let mut report = Self {
            survivor_id,
            total: PlayerStats::default(),
            rooms: BTreeMap::new(),
            failures: vec![],
            incomplete: false,
        };
        let mut spans = vec![];
        for (node, result) in hosts {
            let batch = match result {
                Ok(v) => v,
                Err(error) => {
                    report.failures.push(StatsFailure {
                        node,
                        number: None,
                        error,
                    });
                    continue;
                }
            };
            for (number, result) in batch.0 {
                match result {
                    Err(error) => report.failures.push(StatsFailure {
                        node: node.clone(),
                        number: Some(number),
                        error,
                    }),
                    Ok(mut room) => {
                        room.stats.times(&room.spans);
                        report.total.add(&room.stats)?;
                        report.incomplete |=
                            !room.gaps.is_empty() || room.stats.incomplete_products != 0;
                        let summary = RoomReport {
                            stats: room.stats,
                            by_shard: grouped(&room.spans, |s| &s.shard),
                            recording_since: room.recording_since,
                            gaps: room.gaps,
                        };
                        spans.extend(room.spans);
                        let id = RoomId::new(&node, number)?;
                        if report.rooms.insert(id, summary).is_some() {
                            return Err(Error::invalid("rooms", "duplicate statistics source"));
                        }
                    }
                }
            }
        }
        report.total.times(&spans);
        report.incomplete |= !report.failures.is_empty();
        Ok(report)
    }
}

impl Host {
    pub(crate) async fn player_stats(&self, query: StatsQuery) -> Result<HostStats> {
        self.player_stats_for(query, |_| Ok(())).await
    }

    pub(crate) async fn player_stats_for(
        &self,
        query: StatsQuery,
        authorize: impl Fn(u16) -> Result<()>,
    ) -> Result<HostStats> {
        query.validate()?;
        let mut out = HostStats::default();
        let candidates = match &query.rooms {
            Some(numbers) => numbers.clone(),
            None => self.unit_numbers()?,
        };
        for n in candidates {
            let include = match authorize(n) {
                Err(_) if query.rooms.is_none() => continue,
                Err(e) => Err(e),
                Ok(()) if query.rooms.is_none() => self.is_managed(n).map_err(Error::from),
                Ok(()) => Ok(true),
            };
            match include {
                Ok(false) => continue,
                Ok(true) => {
                    let result = query_room(&self.rooms.path(n)?, &query).await;
                    out.0.insert(n, result.map_err(Error::from));
                }
                Err(e) => {
                    out.0.insert(n, Err(e));
                }
            }
        }
        Ok(out)
    }
}
