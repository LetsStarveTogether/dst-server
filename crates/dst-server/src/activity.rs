//! Room-owned player history. Only settled facts are part of the incremental feed.

use crate::{Error, Result, RoomId};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, time::Duration};

mod recorder;
mod stats;
mod store;
pub(crate) use recorder::Recorder;
pub(crate) use stats::{HostStats, StatsQuery};
pub use stats::{PlayerReport, PlayerStats, RoomReport, StatsFailure, StatsOptions};

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlayInterval {
    pub character: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Attribution {
    Direct,
    Owner,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Death {
    pub victim: String,
    pub count: u64,
    pub is_player: bool,
    pub is_epic: bool,
    pub cause: Option<String>,
    pub afflicter: Option<String>,
    pub attribution: Option<Attribution>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Revival {
    pub method: crate::events::types::RevivedMethod,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Production {
    pub source: Option<String>,
    pub recipe: Option<String>,
    pub action: Option<String>,
    /// Count reported by the action, e.g. plants picked, independent of product amounts.
    pub count: Option<u64>,
    /// None when the yield is unknown. An empty map means no items were produced.
    pub products: Option<crate::events::types::Products>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Domain {
    All,
    Playtime,
    Gameplay,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Gap {
    pub domain: Domain,
    pub reason: String,
}

macro_rules! activities {
    ($($name:ident($ty:ty) => $key:literal),+ $(,)?) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum ActivityKind { $($name),+ }

        impl ActivityKind {
            pub fn as_str(self) -> &'static str {
                match self { $(Self::$name => $key),+ }
            }
        }

        #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
        #[serde(tag = "kind", content = "data", rename_all = "snake_case")]
        pub enum ActivityData { $($name($ty)),+ }

        impl ActivityData {
            pub fn kind(&self) -> ActivityKind {
                match self { $(Self::$name(_) => ActivityKind::$name),+ }
            }

            fn encode(&self) -> serde_json::Result<String> {
                match self { $(Self::$name(v) => serde_json::to_string(v)),+ }
            }

            fn decode(kind: &str, value: &str) -> anyhow::Result<Self> {
                Ok(match kind {
                    $($key => Self::$name(serde_json::from_str(value)?),)+
                    _ => anyhow::bail!("unknown activity kind"),
                })
            }
        }
    }
}

activities! {
    Play(PlayInterval) => "play", Death(Death) => "death", Revival(Revival) => "revival",
    Craft(Production) => "craft", Pick(Production) => "pick", Harvest(Production) => "harvest",
    Plant(Production) => "plant", Work(Production) => "work", Fish(Production) => "fish",
    Dish(Production) => "dish", Deploy(Production) => "deploy", Gap(Gap) => "gap",
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Activity {
    pub id: i64,
    pub at: DateTime<Utc>,
    pub until: Option<DateTime<Utc>>,
    pub shard: Option<String>,
    pub survivor_id: Option<String>,
    pub related_survivor_id: Option<String>,
    pub event_uid: Option<String>,
    #[serde(flatten)]
    pub data: ActivityData,
}

impl Activity {
    pub fn kind(&self) -> ActivityKind {
        self.data.kind()
    }

    fn validate(&self) -> anyhow::Result<()> {
        let valid = match self.kind() {
            ActivityKind::Play => {
                self.shard.is_some()
                    && self.survivor_id.is_some()
                    && self.until.is_some_and(|end| end > self.at)
            }
            ActivityKind::Gap => self.until.is_some_and(|end| end >= self.at),
            _ => self.shard.is_some() && self.until.is_none(),
        };
        anyhow::ensure!(self.id > 0 && valid, "invalid activity record {}", self.id);
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivityCursor {
    pub database_id: String,
    pub id: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActivityPage {
    pub items: Vec<Activity>,
    pub next: ActivityCursor,
    pub has_more: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ActivityOptions {
    pub survivor_id: Option<String>,
    pub kinds: Vec<ActivityKind>,
    pub shards: Vec<String>,
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    pub after: Option<ActivityCursor>,
    pub page_size: usize,
}

impl Default for ActivityOptions {
    fn default() -> Self {
        Self {
            survivor_id: None,
            kinds: vec![],
            shards: vec![],
            since: None,
            until: None,
            after: None,
            page_size: crate::history::DEFAULT_PAGE_SIZE,
        }
    }
}

fn validate_window(since: Option<DateTime<Utc>>, until: Option<DateTime<Utc>>) -> Result<()> {
    if since
        .zip(until)
        .is_some_and(|(a, b)| store::boundary(a) >= store::boundary(b))
        || since.into_iter().chain(until).any(|v| v.timestamp() < 0)
    {
        return Err(Error::invalid(
            "since",
            "expected a positive UTC time range at millisecond resolution",
        ));
    }
    Ok(())
}

fn validate_survivor_id(survivor_id: &str) -> Result<()> {
    crate::events::types::validate_userid(survivor_id)
        .map_err(|e| Error::invalid("survivor_id", e.to_string()))
}

impl ActivityOptions {
    pub fn validate(&self) -> Result<()> {
        validate_window(self.since, self.until)?;
        if let Some(survivor_id) = &self.survivor_id {
            validate_survivor_id(survivor_id)?;
        }
        if !(1..=5000).contains(&self.page_size) {
            return Err(Error::invalid("page_size", "expected 1 to 5000 records"));
        }
        if self.shards.len() > 300 || self.kinds.len() > 32 {
            return Err(Error::invalid(
                "filter",
                "too many shards or activity kinds",
            ));
        }
        for name in &self.shards {
            crate::configuration::validate_shard_name(name)
                .map_err(|e| Error::invalid("shards", e.to_string()))?;
        }
        if self
            .after
            .as_ref()
            .is_some_and(|c| c.id < 0 || c.database_id.parse::<ulid::Ulid>().is_err())
        {
            return Err(Error::invalid("after", "invalid activity cursor"));
        }
        Ok(())
    }
}

impl ActivityPage {
    pub(crate) fn validate(&self, options: &ActivityOptions) -> anyhow::Result<()> {
        use anyhow::ensure;
        let mut previous = 0;
        if let Some(cursor) = &options.after {
            ensure!(
                cursor.database_id == self.next.database_id,
                "unexpected activity database"
            );
            previous = cursor.id;
        }
        ensure!(
            self.next.database_id.parse::<ulid::Ulid>().is_ok()
                && self.items.len() <= options.page_size
                && (!self.has_more || self.items.len() == options.page_size),
            "invalid activity page"
        );
        for row in &self.items {
            row.validate()?;
            ensure!(
                row.id > previous
                    && options
                        .survivor_id
                        .as_ref()
                        .is_none_or(|id| row.survivor_id.as_ref() == Some(id)
                            || row.related_survivor_id.as_ref() == Some(id))
                    && (options.kinds.is_empty() || options.kinds.contains(&row.kind()))
                    && (options.shards.is_empty()
                        || row
                            .shard
                            .as_ref()
                            .is_some_and(|n| options.shards.contains(n)))
                    && options
                        .since
                        .is_none_or(|t| row.at >= t || row.until.is_some_and(|u| u > t))
                    && options.until.is_none_or(|t| row.at < t),
                "unexpected activity record"
            );
            previous = row.id;
        }
        ensure!(
            previous == self.next.id || (!self.has_more && previous < self.next.id),
            "invalid activity cursor"
        );
        Ok(())
    }
}

impl crate::host::Host {
    pub async fn activity_page(
        &self,
        number: u16,
        options: ActivityOptions,
    ) -> Result<ActivityPage> {
        let path = self.rooms.path(number)?;
        store::page(&path, &options).await.map_err(Error::from)
    }

    pub async fn backup_activity(&self, number: u16) -> Result<crate::archive::ClusterArchive> {
        let path = self.rooms.path(number)?;
        store::backup(&path, number).await.map_err(Error::from)
    }

    pub async fn restore_activity(&self, number: u16, source: std::path::PathBuf) -> Result<()> {
        let path = self.rooms.path(number)?;
        store::restore(&path, &source).await.map_err(Error::from)
    }
}

#[cfg(test)]
mod tests;
