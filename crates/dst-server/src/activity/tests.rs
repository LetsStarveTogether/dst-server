use super::*;
use crate::{
    ErrorCode, LocalHost, Manager,
    driver::{DriverEvent, DriverEventKind},
    files::{RoomLock, RoomReader},
    host::Host,
};
use serde_json::{Value, json};
use std::{fs, sync::Arc};

const NONCE: &str = "01ARZ3NDEKTSV4RRFFQ69G5FAV";

fn frame(seq: u64, ms: i64, kind: &str, data: Value) -> DriverEvent {
    let game = crate::events::validate(&json!({
        "event": kind, "data": data, "nonce": NONCE, "session_id": "game",
        "seq": seq, "generation": 1, "tick": seq, "monotonic_ms": ms, "cycle": 0
    }))
    .unwrap();
    DriverEvent {
        id: ulid::Ulid::generate().to_string(),
        kind: DriverEventKind::Telemetry(Box::new(game)),
        generation: Some(1),
        nonce: NONCE.into(),
        shard: "Master".into(),
        observed_timestamp_ns: (ms * 1_000_000) as u64,
    }
}

fn presence() -> Value {
    json!({"reason":"periodic","paused":false,"clients":["KU_a","KU_lobby"],
        "players":[{"guid":42,"userid":"KU_a","prefab":"wendy","is_ghost":true,"loaded":true},
            {"guid":43,"userid":"KU_lobby","prefab":"wilson","is_ghost":false,"loaded":false}],
        "world":{"season":null,"phase":null,"moonphase":null,"nightmarephase":null,
            "israining":false,"issnowing":false,"isacidraining":null,"islunarhailing":null,
            "lunar_rifts_enabled":true,"shadow_rifts_enabled":false}})
}

struct Fixture {
    _root: tempfile::TempDir,
    host: LocalHost,
    room: RoomReader,
    t: i64,
}

impl Fixture {
    async fn new(node: &str) -> Self {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("001");
        fs::create_dir(&path).unwrap();
        let room = RoomReader::open(path).unwrap();
        fs::write(
            root.path().join("dst-001.container"),
            format!("{}\n", crate::deployment::OWNER),
        )
        .unwrap();
        let host = LocalHost::from(Arc::new(Host::new(root.path(), root.path())))
            .with_node(node)
            .unwrap();
        let t = Utc::now().timestamp_millis() - 120_000;
        store::writer(&room, t).await.unwrap();
        Self {
            _root: root,
            host,
            room,
            t,
        }
    }

    async fn deliver(&self, events: impl IntoIterator<Item = DriverEvent>) {
        let recorder = Recorder::start(&self.room, true).await.unwrap();
        for e in events {
            recorder.observe(e, 1024);
        }
        recorder.finish().await;
        assert_eq!(recorder.error(), None);
    }
}

#[tokio::test]
async fn playtime_tracks_simulation_and_deduplicates_across_nodes() -> anyhow::Result<()> {
    let a = Fixture::new("a").await;
    let b = Fixture::new("b").await;
    let t = a.t;
    let p = json!({"guid":42,"userid":"KU_a","prefab":"wendy"});
    a.deliver([
        frame(
            1,
            t,
            "dst.player.loaded",
            json!({"player":p,"is_ghost":true,"age_seconds":null}),
        ),
        frame(
            2,
            t + 10000,
            "dst.server.pause_changed",
            json!({"domain":"simulation","paused":true}),
        ),
        frame(
            3,
            t + 20000,
            "dst.server.pause_changed",
            json!({"domain":"simulation","paused":false}),
        ),
        frame(
            4,
            t + 40000,
            "dst.player.migration_started",
            json!({"player":p,"destination_shard_id":"2"}),
        ),
        frame(5, t + 50000, "dst.player.shard_left", json!({"player":p})),
    ])
    .await;
    b.deliver([
        frame(1, t + 30000, "dst.server.presence", presence()),
        frame(2, t + 60000, "dst.server.presence", presence()),
    ])
    .await;
    assert!(b.host.read_activity(1).await?.items.is_empty());
    assert_eq!(
        b.host.get_player_stats("KU_lobby").await?.total.playtime,
        Duration::ZERO
    );
    let manager = Manager::new([a.host.clone().into(), b.host.clone().into()])?;
    let report = manager.get_player_stats("KU_a").await?;
    assert_eq!(report.rooms.len(), 2);
    assert_eq!(report.total.playtime, Duration::from_secs(50));
    assert_eq!(report.total.by_character["wendy"], Duration::from_secs(50));
    assert!(!report.incomplete);
    let tomorrow = Utc::now() + chrono::Duration::days(1);
    let daily = manager
        .get_player_stats_with(
            "KU_a",
            StatsOptions {
                until: Some(tomorrow),
                ..Default::default()
            },
        )
        .await?;
    assert!(daily.incomplete);
    assert_eq!(daily.total, report.total);
    let [pending, future] = &daily.rooms[&RoomId::new("b", 1)?].gaps[..] else {
        panic!("an ongoing session has unconfirmed time before the future interval");
    };
    assert_eq!(pending.at, store::timestamp(t + 60000)?);
    assert_eq!(pending.until, Some(future.at));
    assert!(matches!(&pending.data, ActivityData::Gap(g) if g.reason == "awaiting_confirmation"));
    assert!(matches!(&future.data, ActivityData::Gap(g) if g.reason == "future"));
    let first = RoomId::new("a", 1)?;
    assert_eq!(daily.rooms[&first].gaps, std::slice::from_ref(future));
    assert_eq!(
        report.rooms[&first].by_shard["Master"],
        Duration::from_secs(30)
    );
    let clipped = manager
        .get_player_stats_with(
            "KU_a",
            StatsOptions {
                rooms: Some(vec![first, RoomId::new("a", 2)?]),
                since: Some(store::timestamp(t + 5000)?),
                until: Some(store::timestamp(t + 22000)?),
            },
        )
        .await?;
    assert_eq!(clipped.total.playtime, Duration::from_secs(7));
    assert_eq!(clipped.failures.len(), 1);
    assert!(clipped.incomplete);
    let since = store::timestamp(t + 10000)? - chrono::Duration::microseconds(1);
    let intervals = a
        .host
        .read_activity_with(
            1,
            ActivityOptions {
                since: Some(since),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(intervals.items.len(), 1);
    assert_eq!(intervals.items[0].at, store::timestamp(t + 20000)?);
    let empty = ActivityOptions {
        since: Some(since),
        until: Some(store::timestamp(t + 10000)?),
        ..Default::default()
    };
    assert_eq!(
        a.host.read_activity_with(1, empty).await.unwrap_err().code,
        ErrorCode::Invalid
    );
    b.deliver([]).await;
    let interrupted = b.host.get_player_stats("KU_a").await?;
    assert!(interrupted.incomplete);
    assert_eq!(interrupted.total.playtime, Duration::from_secs(30));
    Ok(())
}

#[tokio::test]
async fn events_credit_both_roles_and_page_by_insertion_order() -> anyhow::Result<()> {
    let a = Fixture::new("local").await;
    let t = a.t;
    let p = json!({"userid":"KU_a","guid":42,"prefab":"wendy"});
    let friend = json!({"userid":"KU_b","guid":12,"prefab":"wilson"});
    let dish = frame(
        1,
        t,
        "dst.player.dish_harvested",
        json!({"player":p,"product":"jellybean","chef_userid":"KU_b","products":{"jellybean":3}}),
    );
    a.deliver([
        dish.clone(), dish,
        frame(3,t+10,"dst.entity.death",json!({"is_player":false,"victim":{"guid":8,"userid":null,"prefab":"dragonfly"},
            "afflicter":null,"attributed_userid":"KU_a","is_epic":true,"cause":"attack","corpsing":false,"age_seconds":null,"position":null})),
        frame(4,t+15,"dst.player.revived",json!({"player":p,"reviver":friend,"method":"ghost","age_seconds":null})),
        frame(5,t+18,"dst.player.picked",json!({"player":p,"source":"grass","count":3})),
        frame(6,t+19,"dst.player.crafted",json!({"player":p,"kind":"item","item":"rope","recipe":"rope","products":{"rope":2}})),
        frame(7,t+20,"dst.player.creature_murdered",json!({"player":p,"victim":"rabbit","count":3,"negligent":false,"incinerated":false})),
        frame(8,t+21,"dst.player.creature_murdered",json!({"player":p,"victim":"rabbit","count":2,"negligent":true,"incinerated":false})),
        frame(9,t+22,"dst.player.fished",json!({"player":p,"method":"ocean","fish":"wobster_sheller","products":{"wobster_sheller_land":1}})),
        frame(10,t+23,"dst.player.fished",json!({"player":p,"method":"ocean","fish":"wobster_sheller","products":{}})),
    ]).await;
    let player = a.host.get_player_stats("KU_a").await?;
    let other = a.host.get_player_stats("KU_b").await?;
    assert_eq!(player.total.actions["dish"], 1);
    assert_eq!(player.total.actions["fish"], 2);
    assert_eq!(
        player.total.products,
        BTreeMap::from([("rope".into(), 2), ("wobster_sheller_land".into(), 1)])
    );
    assert_eq!(player.total.incomplete_products, 1);
    assert_eq!(player.total.indirect_kills, 1);
    assert_eq!(player.total.epic_kills, 1);
    assert_eq!(player.total.kills, 4);
    assert_eq!(player.total.revivals, 1);
    assert_eq!(other.total.rescues, 1);
    assert_eq!(other.total.products["jellybean"], 3);
    assert!(other.total.actions.is_empty());
    let mut opts = ActivityOptions {
        page_size: 1,
        survivor_id: Some("KU_b".into()),
        ..Default::default()
    };
    let one = a.host.read_activity_with(1, opts.clone()).await?;
    assert!(one.has_more);
    assert_eq!(one.items[0].kind(), ActivityKind::Dish);
    assert_eq!(one.items[0].survivor_id.as_deref(), Some("KU_a"));
    assert_eq!(one.items[0].related_survivor_id.as_deref(), Some("KU_b"));
    opts.after = Some(one.next);
    let two = a.host.read_activity_with(1, opts.clone()).await?;
    assert_eq!(two.items[0].kind(), ActivityKind::Revival);
    assert!(!two.has_more);
    assert_eq!(two.next, a.host.read_activity(1).await?.next);
    two.validate(&opts)?;
    let copy: ActivityPage = serde_json::from_slice(&serde_json::to_vec(&two)?)?;
    assert_eq!(copy, two);
    opts.after = Some(two.next);
    a.deliver([frame(
        1,
        t + 40,
        "dst.player.revived",
        json!({
            "player":p,"reviver":friend,"method":"ghost","age_seconds":null
        }),
    )])
    .await;
    let added = a.host.read_activity_with(1, opts).await?;
    assert_eq!(added.items.len(), 1);
    assert_eq!(added.items[0].at, store::timestamp(t + 40)?);
    let mut future = added.next;
    future.id += 1;
    let options = ActivityOptions {
        after: Some(future),
        ..Default::default()
    };
    assert_eq!(
        a.host
            .read_activity_with(1, options)
            .await
            .unwrap_err()
            .code,
        ErrorCode::StaleReference
    );
    Ok(())
}

#[tokio::test]
async fn backup_is_standalone_restore_is_exclusive_and_invalidates_old_cursors()
-> anyhow::Result<()> {
    let a = Fixture::new("local").await;
    a.deliver([
        frame(1, a.t, "dst.server.presence", presence()),
        frame(2, a.t + 60_000, "dst.server.presence", presence()),
    ])
    .await;
    let reader = store::reader(a.room.directory()).await?;
    assert!(reader.execute("DELETE FROM active", ()).await.is_err());
    let mut db = store::writer(&a.room, a.t).await?;
    store::insert(
        &db,
        &Activity::gap(None, a.t, a.t + 42, Domain::All, "test")?,
    )
    .await?;
    let pending = db.transaction().await?;
    store::insert(
        &pending,
        &Activity::gap(None, a.t + 42, a.t + 100, Domain::All, "test")?,
    )
    .await?;
    let path = a._root.path().join("backup.turso");
    a.host.backup_activity(1, &path).await?;
    assert!(a.host.backup_activity(1, &path).await.is_err());
    let before = a.host.read_activity(1).await?;
    assert_eq!(before.items.len(), 1);
    pending.commit().await?;
    drop(db);
    drop(reader);
    let lock = RoomLock::try_acquire(a.room.directory())?;
    let busy = a.host.restore_activity(1, &path).await.unwrap_err();
    assert!(!busy.message.contains("private directory"));
    drop(lock);
    let invalid = a._root.path().join("invalid.turso");
    let current = a.host.read_activity(1).await?;
    assert_eq!(current.items.len(), 2);
    // A corrupt event can still pass the database's integrity check.
    let mut damaged = fs::read(&path)?;
    let json = before.items[0].data.encode()?;
    let offset = damaged
        .windows(json.len())
        .position(|v| v == json.as_bytes())
        .unwrap();
    damaged[offset] = b'!';
    for bytes in [b"not a backup".as_slice(), &damaged] {
        fs::write(&invalid, bytes)?;
        let error = a.host.restore_activity(1, &invalid).await.unwrap_err();
        assert!(error.message.contains("activity backup"));
        assert!(!error.message.contains("private directory"));
        assert_eq!(a.host.read_activity(1).await?, current);
    }
    a.host.restore_activity(1, &path).await?;
    let restored = a.host.read_activity(1).await?;
    assert!(restored.items.starts_with(&before.items));
    let play = &restored.items[before.items.len()];
    assert_eq!(play.kind(), ActivityKind::Play);
    assert_eq!(play.survivor_id.as_deref(), Some("KU_a"));
    assert_eq!((play.until.unwrap() - play.at).num_seconds(), 60);
    let report = a.host.get_player_stats("KU_a").await?;
    assert_eq!(report.total.playtime, Duration::from_secs(60));
    assert!(report.incomplete);
    let error = a
        .host
        .read_activity_with(
            1,
            ActivityOptions {
                after: Some(before.next),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, ErrorCode::StaleReference);
    Ok(())
}

#[tokio::test]
async fn restore_preserves_damaged_database_and_orphaned_wal() -> anyhow::Result<()> {
    let a = Fixture::new("local").await;
    let backup = a._root.path().join("backup.turso");
    a.host.backup_activity(1, &backup).await?;
    let room = a.room.directory();
    let database = room.join(".dst.turso");
    let mut damaged = fs::read(&database)?;
    damaged[0] = b'!';
    fs::write(&database, &damaged)?;
    let error = a.host.restore_activity(1, &backup).await.unwrap_err();
    assert!(error.message.contains("existing activity database"));
    assert!(error.message.contains("private directory"));
    assert_eq!(fs::read(&database)?, damaged);

    let private = tempfile::tempdir_in(a._root.path())?;
    fs::rename(&database, private.path().join(".dst.turso"))?;
    let wal = room.join(".dst.turso-wal");
    fs::write(&wal, b"pending commits")?;
    assert!(store::writer(&a.room, a.t).await.is_err());
    assert!(a.host.restore_activity(1, &backup).await.is_err());
    assert!(!database.try_exists()?);
    assert_eq!(fs::read(&wal)?, b"pending commits");

    for name in [".dst.turso-wal", ".dst.turso-tshm"] {
        if room.join(name).try_exists()? {
            fs::rename(room.join(name), private.path().join(name))?;
        }
    }
    a.host.restore_activity(1, &backup).await?;
    assert_eq!(
        a.host.read_activity(1).await?.items[0].kind(),
        ActivityKind::Gap
    );
    Ok(())
}

#[tokio::test]
async fn roster_and_capture_gaps_only_affect_their_scope() -> anyhow::Result<()> {
    let a = Fixture::new("local").await;
    let t = a.t;
    let other = json!({"userid":"KU_b","guid":99,"prefab":"willow"});
    let r = Recorder::start(&a.room, true).await.unwrap();
    r.observe(frame(1, t, "dst.server.presence", presence()), 512);
    r.observe(
        frame(
            2,
            t + 5000,
            "dst.player.loaded",
            json!({"player":other,"is_ghost":false,"age_seconds":null}),
        ),
        512,
    );
    r.observe(frame(3, t + 10000, "dst.server.presence", presence()), 512);
    r.loss("Master", t + 20_000);
    r.observe(frame(5, t + 30000, "dst.server.presence", presence()), 512);
    r.observe(frame(6, t + 40000, "dst.server.presence", presence()), 512);
    r.finish().await;
    assert_eq!(r.error(), None);
    let first = a.host.get_player_stats("KU_a").await?;
    assert_eq!(first.total.playtime, Duration::from_secs(20));
    let room = &first.rooms[&RoomId::new("local", 1)?];
    assert_eq!(room.gaps.len(), 2);
    assert_eq!(room.gaps[0].at, store::timestamp(t + 10000)?);
    assert_eq!(room.gaps[0].until, Some(store::timestamp(t + 20_000)?));
    assert_eq!(room.gaps[1].at, store::timestamp(t + 20_000)?);
    assert_eq!(room.gaps[1].until, Some(store::timestamp(t + 30_000)?));
    let other = a.host.get_player_stats("KU_b").await?;
    assert_eq!(other.total.playtime, Duration::ZERO);
    assert_eq!(other.rooms[&RoomId::new("local", 1)?].gaps.len(), 3);
    Ok(())
}

#[tokio::test]
async fn recovery_needs_a_roster_unless_one_arrived_during_the_fault() -> anyhow::Result<()> {
    let a = Fixture::new("local").await;
    let t = a.t;
    let r = Recorder::start(&a.room, true).await.unwrap();
    let healthy = crate::events::coverage::CaptureHealth::from_game(&json!({
        "recording":{"statistics":true,"game_logs":false}, "telemetry_status":"active",
        "capabilities":{}, "faults":{}, "revision":1, "errors":0,
        "play_queue_dropped":0, "last_error":null
    }))
    .unwrap();
    r.observe(frame(1, t, "dst.server.presence", presence()), 512);
    r.observe(frame(2, t + 10_000, "dst.server.presence", presence()), 512);
    r.health("Master", t + 20_000, None, None);
    r.health("Master", t + 30_000, None, Some(&healthy));
    r.observe(frame(3, t + 40_000, "dst.server.presence", presence()), 512);
    r.observe(frame(4, t + 50_000, "dst.server.presence", presence()), 512);
    r.health("Master", t + 60_000, Some(&healthy), None);
    let mut empty = presence();
    empty["players"] = json!([]);
    r.observe(frame(5, t + 70_000, "dst.server.presence", empty), 512);
    r.health("Master", t + 80_000, None, Some(&healthy));
    r.finish().await;
    assert_eq!(r.error(), None);
    let report = a.host.get_player_stats("KU_a").await?;
    assert_eq!(report.total.playtime, Duration::from_secs(20));
    let gaps = &report.rooms[&RoomId::new("local", 1)?].gaps;
    assert_eq!(gaps.len(), 3);
    assert!(
        matches!(&gaps[1].data, ActivityData::Gap(g) if g.domain == Domain::Playtime && g.reason == "awaiting_presence")
    );
    assert_eq!(gaps[1].at, store::timestamp(t + 30_000)?);
    assert_eq!(gaps[1].until, Some(store::timestamp(t + 40_000)?));
    Ok(())
}

#[tokio::test]
async fn dropped_departure_after_a_queued_roster_does_not_extend_playtime() -> anyhow::Result<()> {
    let a = Fixture::new("local").await;
    let r = Recorder::start(&a.room, true).await.unwrap();
    let p = json!({"guid":42,"userid":"KU_a","prefab":"wendy"});
    let loaded = frame(
        1,
        a.t,
        "dst.player.loaded",
        json!({"player":p,"is_ghost":true,"age_seconds":null}),
    );
    // On the current-thread runtime, the worker cannot drain until exit yields.
    for _ in 0..1023 {
        r.observe(loaded.clone(), 512);
    }
    r.observe(
        frame(1024, a.t + 60_000, "dst.server.presence", presence()),
        512,
    );
    r.observe(
        frame(
            1025,
            a.t + 90_000,
            "dst.player.shard_left",
            json!({"player":p}),
        ),
        512,
    );
    r.exit("Master", true).await;
    r.finish().await;
    assert_eq!(r.error(), None);
    let report = a.host.get_player_stats("KU_a").await?;
    assert_eq!(report.total.playtime, Duration::from_secs(60));
    let gaps = &report.rooms[&RoomId::new("local", 1)?].gaps;
    assert!(matches!(&gaps[0].data, ActivityData::Gap(g) if g.reason == "queue_full"));
    assert_eq!(gaps[0].until, Some(store::timestamp(a.t + 90_000)?));
    Ok(())
}

#[tokio::test]
async fn pending_gaps_cover_queries_until_recovery_and_survive_restart() -> anyhow::Result<()> {
    use crate::events::coverage::{Capability, CaptureHealth};
    let a = Fixture::new("local").await;
    let t = a.t;
    let r = Recorder::start(&a.room, true).await.unwrap();
    let mut health = CaptureHealth::from_game(&json!({
        "recording":{"statistics":true,"game_logs":true}, "telemetry_status":"degraded",
        "capabilities":{"public_chat":"failed","cooking":"active"},
        "faults":{"public_chat.install":"installation_failed"}, "revision":1, "errors":1,
        "play_queue_dropped":0, "last_error":null
    }))
    .unwrap();
    r.health("Master", t, None, Some(&health));
    health
        .capabilities
        .insert("cooking".into(), Capability::Failed);
    r.health("Master", t + 10_000, None, Some(&health));
    r.loss("Caves", t + 20_000);
    r.finish().await;
    assert_eq!(r.error(), None);
    let window = |start, end| StatsOptions {
        since: Some(store::timestamp(t + start).unwrap()),
        until: Some(store::timestamp(t + end).unwrap()),
        rooms: None,
    };
    let before = a
        .host
        .get_player_stats_with("KU_a", window(0, 5_000))
        .await?;
    assert!(!before.incomplete);
    let page = a.host.read_activity(1).await?;
    assert_eq!(page.items.len(), 1);
    for _ in 0..2 {
        let within = a
            .host
            .get_player_stats_with("KU_a", window(30_000, 40_000))
            .await?;
        assert!(within.incomplete);
        let gaps = &within.rooms[&RoomId::new("local", 1)?].gaps;
        assert_eq!(gaps.len(), 2);
        for domain in [Domain::Gameplay, Domain::Playtime] {
            assert!(
                gaps.iter()
                    .any(|g| matches!(&g.data, ActivityData::Gap(gap) if gap.domain == domain))
            );
        }
        a.deliver([]).await;
    }
    let settled = a
        .host
        .read_activity_with(
            1,
            ActivityOptions {
                after: Some(page.next),
                ..Default::default()
            },
        )
        .await?;
    assert_eq!(settled.items.len(), 2);
    Ok(())
}

#[tokio::test]
async fn disabling_statistics_marks_the_gap_without_recording_raw_logs() -> anyhow::Result<()> {
    let a = Fixture::new("local").await;
    store::disable(&a.room, a.t + 1000).await?;
    let before = a.host.get_player_stats("KU_a").await?;
    assert!(before.incomplete);
    a.deliver([]).await;
    let page = a.host.read_activity(1).await?;
    assert_eq!(page.items.len(), 1);
    assert!(matches!(&page.items[0].data,ActivityData::Gap(g) if g.reason=="disabled"));
    assert!(a.host.get_player_stats("KU_a").await?.incomplete);
    Ok(())
}
