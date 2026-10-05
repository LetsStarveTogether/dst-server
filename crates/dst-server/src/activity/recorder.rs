use super::*;
use crate::{
    bounded,
    driver::{DriverEvent, DriverEventKind},
    events::{
        GameEvent,
        coverage::{Capability, CaptureHealth, TelemetryStatus},
        types::{EVENT_NAMES, EventBody, Identifier, PauseData, Products, capture_requirements},
    },
    files::RoomReader,
};
use anyhow::Result;
use std::sync::{Arc, Mutex, OnceLock};
use turso::Connection;

impl Activity {
    pub(super) fn gap(
        shard: Option<String>,
        start: i64,
        end: i64,
        domain: Domain,
        reason: &str,
    ) -> Result<Self> {
        Ok(Self {
            id: 0,
            at: store::timestamp(start.min(end))?,
            until: Some(store::timestamp(end)?),
            shard,
            survivor_id: None,
            related_survivor_id: None,
            event_uid: None,
            data: ActivityData::Gap(Gap {
                domain,
                reason: reason.into(),
            }),
        })
    }
}

fn hook_domain(hook: &str) -> Option<Domain> {
    match hook {
        "clocks" | "players" | "world" | "connections" | "presence" => Some(Domain::All),
        _ => EVENT_NAMES
            .iter()
            .any(|name| {
                capture_requirements(name)
                    .is_some_and(|(stats, hooks)| stats && hooks.contains(&hook))
            })
            .then_some(Domain::Gameplay),
    }
}

fn stage_domain(stage: &str) -> Option<Domain> {
    if let Some(hook) = stage.strip_suffix(".install") {
        return hook_domain(hook);
    }
    if let Some(name) = stage.strip_prefix("emit.") {
        let (stats, _) = capture_requirements(name)?;
        return stats.then_some(match name {
            "dst.server.presence"
            | "dst.server.pause_changed"
            | "dst.player.loaded"
            | "dst.player.shard_left"
            | "dst.player.migration_started" => Domain::All,
            _ => Domain::Gameplay,
        });
    }
    match stage {
        "output"
        | "presence.snapshot"
        | "world.onsimpaused"
        | "world.onsimunpaused"
        | "player.attach"
        | "player.setowner"
        | "player.ms_skilltreeinitialized" => Some(Domain::All),
        _ if stage.starts_with("world.ms_player") => Some(Domain::All),
        "world.entity_death"
        | "world.itemplanted"
        | "death.owner"
        | "player.murdered"
        | "player.respawnfromghost"
        | "player.ms_respawnedfromghost"
        | "player.charlie_revived"
        | "player.craft_quantity"
        | "player.builditem"
        | "player.buildstructure"
        | "player.fishingcollect"
        | "player.fishcaught"
        | "player.picksomethingfromaoe"
        | "player.finishedwork" => Some(Domain::Gameplay),
        _ => match stage.split('.').next()? {
            "play" | "production" | "pickable" | "scythe" | "harvestable" | "workable"
            | "cooker" | "stewer" | "weighable" | "deployable" | "farmplantable" => {
                Some(Domain::Gameplay)
            }
            _ => None,
        },
    }
}

fn capture_failure(health: &CaptureHealth) -> Option<Domain> {
    if !health.recording.statistics
        || matches!(
            health.telemetry_status,
            TelemetryStatus::Failed | TelemetryStatus::Disabled
        )
    {
        return Some(Domain::All);
    }
    health
        .capabilities
        .iter()
        .filter(|(_, state)| **state != Capability::Active)
        .filter_map(|(name, _)| hook_domain(name))
        .chain(health.faults.keys().filter_map(|stage| stage_domain(stage)))
        .reduce(|a, b| if a == Domain::All { a } else { b })
}

enum Update {
    Event(String, Box<GameEvent>),
    GenerationChanged,
    LateEvent,
    Loss,
    Health {
        failed: Option<Domain>,
        lost: Option<Domain>,
    },
    Exit(bool),
}

enum Message {
    Shard {
        name: String,
        at: i64,
        dropped: Option<i64>,
        update: Update,
    },
    Stop,
}

#[derive(Clone)]
pub(crate) struct Recorder {
    sender: bounded::Sender<Message>,
    dropped: Arc<Mutex<BTreeMap<String, i64>>>,
    error: Arc<OnceLock<String>>,
}

impl Recorder {
    pub async fn start(room: &RoomReader, enabled: bool) -> Option<Self> {
        let (sender, mut receiver) = bounded::channel(1024, 8 * 1024 * 1024);
        let recorder = Self {
            sender,
            dropped: Arc::default(),
            error: Arc::default(),
        };
        let db = match open(room, enabled).await {
            Ok(None) => return None,
            Ok(Some(db)) => db,
            Err(e) => {
                let _ = recorder.error.set(e.to_string());
                return Some(recorder);
            }
        };
        let error = recorder.error.clone();
        let dropped = recorder.dropped.clone();
        tokio::spawn(async move {
            // Keep the receiver alive until the final commit or its error is visible.
            if let Err(e) = record(db, &mut receiver, &dropped).await {
                let _ = error.set(e.to_string());
            }
        });
        Some(recorder)
    }

    pub fn error(&self) -> Option<String> {
        self.error.get().cloned()
    }

    fn send(&self, name: &str, at: i64, update: Update, bytes: usize) {
        // Carry loss on the next update so an older queued roster cannot end it.
        let mut pending = self.dropped.lock().unwrap();
        let dropped = pending.remove(name);
        let message = Message::Shard {
            name: name.into(),
            at,
            dropped,
            update,
        };
        if self.sender.try_send(message, bytes).is_err() {
            pending.insert(name.into(), dropped.unwrap_or(at));
        }
    }

    pub fn observe(&self, event: DriverEvent, bytes: usize) {
        if let DriverEventKind::Telemetry(game) = event.kind {
            let at = (event.observed_timestamp_ns / 1_000_000) as i64;
            self.send(&event.shard, at, Update::Event(event.id, game), bytes);
        }
    }

    pub async fn exit(&self, name: &str, clean: bool) {
        let dropped = self.dropped.lock().unwrap().remove(name);
        self.sender
            .send_control(Message::Shard {
                name: name.into(),
                at: Utc::now().timestamp_millis(),
                dropped,
                update: Update::Exit(clean),
            })
            .await;
    }

    pub fn loss(&self, shard: &str, at: i64) {
        self.send(shard, at, Update::Loss, shard.len());
    }

    pub fn late_event(&self, shard: &str, at: i64) {
        self.send(shard, at, Update::LateEvent, shard.len());
    }

    pub fn generation_changed(&self, shard: &str, at: i64) {
        self.send(shard, at, Update::GenerationChanged, shard.len());
    }

    pub fn health(
        &self,
        shard: &str,
        at: i64,
        previous: Option<&CaptureHealth>,
        health: Option<&CaptureHealth>,
    ) {
        let failed = health.map_or(Some(Domain::All), capture_failure);
        let lost = health.and_then(|health| {
            if health.play_queue_dropped > previous.map_or(0, |h| h.play_queue_dropped) {
                Some(Domain::Gameplay)
            } else if health.errors > previous.map_or(0, |h| h.errors) {
                health
                    .last_error
                    .as_ref()
                    .and_then(|e| stage_domain(&e.stage))
            } else {
                None
            }
        });
        self.send(shard, at, Update::Health { failed, lost }, shard.len());
    }

    pub async fn finish(&self) {
        self.sender.send_control(Message::Stop).await;
        self.sender.closed().await;
    }
}

async fn record(
    mut db: Connection,
    receiver: &mut tokio::sync::mpsc::Receiver<bounded::Item<Message>>,
    dropped: &Mutex<BTreeMap<String, i64>>,
) -> Result<()> {
    let mut shards = BTreeMap::<String, Shard>::new();
    let mut batch = Vec::with_capacity(128);
    while receiver.recv_many(&mut batch, 128).await != 0 {
        let tx = db.transaction().await?;
        let mut done = false;
        for item in batch.drain(..) {
            match item.into_inner() {
                Message::Shard {
                    name,
                    at,
                    dropped,
                    update,
                } => {
                    let shard = shards.entry(name.clone()).or_default();
                    if let Some(at) = dropped {
                        shard
                            .loss(&tx, &name, at, Domain::All, "queue_full")
                            .await?;
                    }
                    match update {
                        Update::Event(id, game) => shard.observe(&tx, &name, at, id, *game).await?,
                        Update::GenerationChanged => {
                            shard.generation_changed(&tx, &name, at).await?
                        }
                        Update::LateEvent => {
                            let gap = Activity::gap(
                                Some(name),
                                at,
                                at,
                                Domain::All,
                                "generation_changed",
                            )?;
                            store::insert(&tx, &gap).await?;
                        }
                        Update::Loss => {
                            shard
                                .loss(&tx, &name, at, Domain::All, "capture_loss")
                                .await?
                        }
                        Update::Health { failed, lost } => {
                            shard.health(&tx, &name, at, failed, lost).await?
                        }
                        Update::Exit(clean) => {
                            if clean {
                                let end = (shard.failed != Some(Domain::All)).then_some(at);
                                settle(&tx, Some(&name), None, end).await?;
                            } else {
                                shard
                                    .loss(&tx, &name, at, Domain::All, "process_exit")
                                    .await?;
                            }
                            close_gaps(&tx, Some(&name), None, at).await?;
                            shards.remove(&name);
                        }
                    }
                }
                Message::Stop => {
                    done = true;
                    break;
                }
            }
        }
        // The final dropped update may have no successor.
        let remaining = {
            let mut pending = dropped.lock().unwrap();
            receiver.is_empty().then(|| std::mem::take(&mut *pending))
        };
        if let Some(remaining) = remaining {
            for (name, at) in remaining {
                shards
                    .entry(name.clone())
                    .or_default()
                    .loss(&tx, &name, at, Domain::All, "queue_full")
                    .await?;
            }
        }
        tx.commit().await?;
        if done {
            break;
        }
    }
    Ok(())
}

async fn open(room: &RoomReader, enabled: bool) -> Result<Option<Connection>> {
    let now = Utc::now().timestamp_millis();
    if !enabled {
        store::disable(room, now).await?;
        return Ok(None);
    }
    let mut db = store::writer(room, now).await?;
    let tx = db.transaction().await?;
    let disabled: Option<i64> = store::one(&tx, "SELECT disabled_at FROM meta", ())
        .await?
        .get(0)?;
    if let Some(at) = disabled {
        store::insert(&tx, &Activity::gap(None, at, now, Domain::All, "disabled")?).await?;
        tx.execute("UPDATE meta SET disabled_at=NULL", ()).await?;
    }
    settle_interrupted(&tx, now).await?;
    tx.commit().await?;
    Ok(Some(db))
}

// Active rows survive a crash. Never extend their duration through an unobserved period.
pub(super) async fn settle_interrupted(db: &Connection, now: i64) -> Result<()> {
    close_gaps(db, None, None, now).await?;
    let last: Option<i64> = store::one(
        db,
        "SELECT min(t) FROM (SELECT confirmed_at AS t FROM active
                             UNION ALL SELECT backed_up_at FROM meta)",
        (),
    )
    .await?
    .get(0)?;
    if let Some(at) = last {
        settle(db, None, None, None).await?;
        store::insert(
            db,
            &Activity::gap(None, at, now, Domain::All, "interrupted")?,
        )
        .await?;
    }
    Ok(())
}

async fn open_gap(
    db: &Connection,
    name: &str,
    at: i64,
    domain: Domain,
    reason: &str,
) -> Result<()> {
    let data = serde_json::to_string(&Gap {
        domain,
        reason: reason.into(),
    })?;
    db.execute(
        "INSERT INTO pending_gaps VALUES (?,?,?) ON CONFLICT(shard,data) DO NOTHING",
        (name, at, data),
    )
    .await?;
    Ok(())
}

async fn close_gaps(
    db: &Connection,
    name: Option<&str>,
    reason: Option<&str>,
    at: i64,
) -> Result<()> {
    db.execute(
        "INSERT INTO activity(kind,at,until,shard,data)
         SELECT 'gap',started_at,max(started_at,?3),shard,data FROM pending_gaps
         WHERE (?1 IS NULL OR shard=?1) AND (?2 IS NULL OR json_extract(data,'$.reason')=?2)",
        (name, reason, at),
    )
    .await?;
    db.execute(
        "DELETE FROM pending_gaps
         WHERE (?1 IS NULL OR shard=?1) AND (?2 IS NULL OR json_extract(data,'$.reason')=?2)",
        (name, reason),
    )
    .await?;
    Ok(())
}

async fn settle(
    db: &Connection,
    shard: Option<&str>,
    guid: Option<u64>,
    at: Option<i64>,
) -> Result<()> {
    let guid = guid.map(|g| g as i64);
    db.prepare_cached(
        "INSERT INTO activity(kind,at,until,shard,survivor_id,data)
         SELECT 'play',started_at,max(confirmed_at,coalesce(?3,confirmed_at)),
                shard,survivor_id,json_object('character',character)
         FROM active WHERE (?1 IS NULL OR shard=?1) AND (?2 IS NULL OR guid=?2)
         AND started_at<max(confirmed_at,coalesce(?3,confirmed_at))",
    )
    .await?
    .execute((shard, guid, at))
    .await?;
    db.prepare_cached(
        "DELETE FROM active WHERE (?1 IS NULL OR shard=?1) AND (?2 IS NULL OR guid=?2)",
    )
    .await?
    .execute((shard, guid))
    .await?;
    Ok(())
}

#[derive(Default)]
struct Shard {
    nonce: String,
    generation: u64,
    anchor: i64,
    confirmed: i64,
    paused: bool,
    missing: bool,
    failed: Option<Domain>,
    players: BTreeMap<u64, (String, String)>,
}

impl Shard {
    async fn generation_changed(&mut self, db: &Connection, name: &str, at: i64) -> Result<()> {
        if !self.players.is_empty() {
            self.loss(db, name, at, Domain::All, "generation_changed")
                .await?;
        }
        close_gaps(db, Some(name), None, at).await?;
        *self = Self::default();
        Ok(())
    }

    async fn health(
        &mut self,
        db: &Connection,
        name: &str,
        at: i64,
        failed: Option<Domain>,
        lost: Option<Domain>,
    ) -> Result<()> {
        if self.failed != failed {
            if self.failed.is_some() {
                close_gaps(db, Some(name), Some("capture_unavailable"), at).await?;
            }
            if self.failed == Some(Domain::All) && self.missing {
                open_gap(db, name, at, Domain::Playtime, "awaiting_presence").await?;
            }
            if let Some(domain) = failed {
                let start = self.end_confirmation(db, name, at, domain).await?;
                open_gap(db, name, start, domain, "capture_unavailable").await?;
                if domain == Domain::All {
                    self.missing = true;
                }
            }
            self.failed = failed;
        }
        if let Some(domain) = lost
            && (failed.is_none() || domain == Domain::All && failed == Some(Domain::Gameplay))
        {
            self.loss(db, name, at, domain, "capture_loss").await?;
        }
        Ok(())
    }

    async fn end_confirmation(
        &mut self,
        db: &Connection,
        name: &str,
        at: i64,
        domain: Domain,
    ) -> Result<i64> {
        let mut start = if self.confirmed == 0 {
            at
        } else {
            self.confirmed
        };
        if domain == Domain::All {
            let earliest: Option<i64> = store::one(
                db,
                "SELECT min(confirmed_at) FROM active WHERE shard=?",
                [name],
            )
            .await?
            .get(0)?;
            if let Some(t) = earliest {
                start = start.min(t);
            }
            settle(db, Some(name), None, None).await?;
            self.players.clear();
        }
        Ok(start.min(at))
    }

    async fn loss(
        &mut self,
        db: &Connection,
        name: &str,
        at: i64,
        domain: Domain,
        reason: &str,
    ) -> Result<()> {
        let start = self.end_confirmation(db, name, at, domain).await?;
        if domain == Domain::All && !self.missing && matches!(reason, "capture_loss" | "queue_full")
        {
            open_gap(db, name, at, Domain::Playtime, "awaiting_presence").await?;
            self.missing = true;
        }
        store::insert(
            db,
            &Activity::gap(Some(name.into()), start, at, domain, reason)?,
        )
        .await
    }

    async fn observe(
        &mut self,
        db: &Connection,
        name: &str,
        observed: i64,
        id: String,
        game: GameEvent,
    ) -> Result<()> {
        let monotonic = game.monotonic_ms.0 as i64;
        if self.nonce != game.nonce || self.generation != game.generation.0 {
            // The queue may have dropped the generation change.
            if !self.nonce.is_empty() {
                self.generation_changed(db, name, observed).await?;
            }
            self.nonce = game.nonce;
            self.generation = game.generation.0;
            self.anchor = observed - monotonic;
        }
        let at = (self.anchor + monotonic).min(observed);
        use EventBody::*;
        match game.body {
            PlayerLoaded(d) => {
                if let Some(survivor_id) = text(d.player.userid) {
                    self.load(
                        db,
                        name,
                        at,
                        d.player.guid.0,
                        (survivor_id, d.player.prefab.0),
                    )
                    .await?;
                }
            }
            PlayerShardLeft(d) => self.leave(db, name, at, d.player.guid.0).await?,
            PlayerMigrationStarted(d) => self.leave(db, name, at, d.player.guid.0).await?,
            ServerPauseChanged(PauseData::Simulation { paused }) => {
                if self.paused != paused {
                    if paused {
                        settle(db, Some(name), None, Some(at)).await?;
                    } else {
                        for (&guid, p) in &self.players {
                            start(db, name, at, guid, p).await?;
                        }
                    }
                    self.paused = paused;
                }
            }
            ServerPresence(d) => {
                let mut players = BTreeMap::new();
                for p in d.players {
                    if p.loaded == Some(true)
                        && let Some(guid) = p.guid
                    {
                        players.insert(guid.0, (p.userid.0, p.prefab.0));
                    }
                }
                let paused = d.paused.unwrap_or(self.paused);
                if self.missing {
                    close_gaps(db, Some(name), Some("awaiting_presence"), at).await?;
                    self.missing = false;
                }
                // A missing avatar must not roll back the last minute for everyone else.
                let missing: Vec<_> = self
                    .players
                    .iter()
                    .filter(|(guid, p)| paused != self.paused || players.get(guid) != Some(*p))
                    .map(|(guid, p)| (*guid, p.0.clone()))
                    .collect();
                for (guid, survivor_id) in missing {
                    let last = if self.paused {
                        self.confirmed
                    } else {
                        store::one(
                            db,
                            "SELECT confirmed_at FROM active WHERE shard=? AND guid=?",
                            (name, guid as i64),
                        )
                        .await?
                        .get(0)?
                    };
                    settle(db, Some(name), Some(guid), None).await?;
                    self.players.remove(&guid);
                    let mut gap = Activity::gap(
                        Some(name.to_owned()),
                        last,
                        at,
                        Domain::Playtime,
                        "roster_changed",
                    )?;
                    gap.survivor_id = Some(survivor_id);
                    store::insert(db, &gap).await?;
                }
                self.paused = paused;
                for (guid, p) in players {
                    self.load(db, name, at, guid, p).await?;
                }
                db.prepare_cached(
                    "UPDATE active SET confirmed_at=max(confirmed_at,?) WHERE shard=?",
                )
                .await?
                .execute((at, name))
                .await?;
            }
            body => {
                if let Some((survivor_id, related_survivor_id, data)) = fact(body) {
                    store::insert(
                        db,
                        &Activity {
                            id: 0,
                            at: store::timestamp(at)?,
                            until: None,
                            shard: Some(name.to_owned()),
                            survivor_id,
                            related_survivor_id,
                            data,
                            event_uid: Some(id),
                        },
                    )
                    .await?;
                }
                return Ok(());
            }
        }
        self.confirmed = at;
        Ok(())
    }

    async fn load(
        &mut self,
        db: &Connection,
        name: &str,
        at: i64,
        guid: u64,
        p: (String, String),
    ) -> Result<()> {
        if self.players.get(&guid) == Some(&p) {
            return Ok(());
        }
        if let Some((&old, _)) = self.players.iter().find(|(g, v)| **g == guid || v.0 == p.0) {
            self.leave(db, name, at, old).await?;
        }
        if !self.paused {
            start(db, name, at, guid, &p).await?;
        }
        self.players.insert(guid, p);
        Ok(())
    }
    async fn leave(&mut self, db: &Connection, name: &str, at: i64, guid: u64) -> Result<()> {
        if self.players.remove(&guid).is_some() {
            settle(db, Some(name), Some(guid), Some(at)).await?;
        }
        Ok(())
    }
}

async fn start(
    db: &Connection,
    name: &str,
    at: i64,
    guid: u64,
    p: &(String, String),
) -> Result<()> {
    db.prepare_cached("INSERT INTO active VALUES (?,?,?,?,?5,?5)")
        .await?
        .execute((name, guid as i64, p.0.as_str(), p.1.as_str(), at))
        .await?;
    Ok(())
}

fn text(v: Option<Identifier>) -> Option<String> {
    v.map(|s| s.0)
}

fn output(source: Option<String>, products: Option<Products>) -> Production {
    Production {
        source,
        products,
        ..Default::default()
    }
}

fn fact(body: EventBody) -> Option<(Option<String>, Option<String>, ActivityData)> {
    use EventBody::*;
    let finished = matches!(body, PlayerFinishedWork(_));
    let mut related = None;
    let (actor, data) = match body {
        EntityDeath(d) => {
            if d.cause.as_deref() == Some("file_load") {
                return None;
            }
            let (direct, afflicter) = d
                .afflicter
                .map(|a| (a.userid, Some(a.prefab.0)))
                .unwrap_or_default();
            let attribution = if direct.is_some() {
                Some(Attribution::Direct)
            } else {
                d.attributed_userid.as_ref().map(|_| Attribution::Owner)
            };
            related = text(direct.or(d.attributed_userid));
            let is_player = d.is_player.unwrap_or(d.victim.userid.is_some());
            if !is_player && !d.is_epic && related.is_none() {
                return None;
            }
            (
                text(d.victim.userid),
                ActivityData::Death(Death {
                    victim: d.victim.prefab.0,
                    count: 1,
                    is_player,
                    is_epic: d.is_epic,
                    cause: d.cause,
                    afflicter,
                    attribution,
                }),
            )
        }
        // Inventory kills remove the stack without an entity_death event.
        PlayerCreatureMurdered(d) if !d.negligent => {
            related = Some(text(d.player.userid)?);
            (
                None,
                ActivityData::Death(Death {
                    victim: d.victim.0,
                    count: d.count.0,
                    is_player: false,
                    is_epic: false,
                    cause: Some(
                        if d.incinerated {
                            "incinerated"
                        } else {
                            "murdered"
                        }
                        .into(),
                    ),
                    afflicter: Some(d.player.prefab.0),
                    attribution: Some(Attribution::Direct),
                }),
            )
        }
        PlayerRevived(d) => {
            related = d.reviver.and_then(|r| text(r.userid));
            (
                text(d.player.userid),
                ActivityData::Revival(Revival { method: d.method }),
            )
        }
        PlayerCrafted(d) => (
            text(d.player.userid),
            ActivityData::Craft(Production {
                recipe: Some(d.recipe.0),
                ..output(Some(d.item.0), d.products)
            }),
        ),
        PlayerPicked(d) => (
            text(d.player.userid),
            ActivityData::Pick(Production {
                count: Some(d.count.0),
                ..output(text(d.source), d.products)
            }),
        ),
        PlayerHarvested(d) => (
            text(d.player.userid),
            ActivityData::Harvest(output(Some(d.source.prefab.0), d.products)),
        ),
        PlayerPlanted(d) => (
            text(d.player.userid),
            ActivityData::Plant(output(text(d.item), Some(Products::new()))),
        ),
        PlayerFinishedWork(d) | PlayerWorkYield(d) => (
            text(d.player.userid),
            ActivityData::Work(Production {
                action: text(d.action_id),
                count: Some(u64::from(finished)),
                ..output(Some(d.target.prefab.0), d.products)
            }),
        ),
        PlayerFished(d) => (
            text(d.player.userid),
            ActivityData::Fish(output(Some(d.fish.0), d.products)),
        ),
        PlayerDishHarvested(d) => {
            related = text(d.chef_userid);
            (
                text(d.player.userid),
                ActivityData::Dish(output(Some(d.product.0), d.products)),
            )
        }
        PlayerItemDeployed(d) => (
            text(d.player.userid),
            ActivityData::Deploy(output(Some(d.item.0), Some(Products::new()))),
        ),
        _ => return None,
    };
    Some((actor, related, data))
}
