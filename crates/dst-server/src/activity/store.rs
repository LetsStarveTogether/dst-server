use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
};
use tempfile::{NamedTempFile, TempDir};
use turso::{Builder, Connection, IntoParams, Row};

use super::*;
use crate::{
    ErrorCode,
    archive::ClusterArchive,
    files::{ACTIVITY_FILE as NAME, RoomLock, RoomReader, set_owner},
};

const SIDECARS: [&str; 2] = ["-wal", "-tshm"];
const SCHEMA: &str = "
CREATE TABLE meta(id TEXT PRIMARY KEY, started_at INTEGER NOT NULL, disabled_at INTEGER, backed_up_at INTEGER) STRICT;
CREATE TABLE active(
    shard TEXT, guid INTEGER, survivor_id TEXT NOT NULL, character TEXT NOT NULL,
    started_at INTEGER NOT NULL, confirmed_at INTEGER NOT NULL,
    PRIMARY KEY(shard,guid), CHECK(confirmed_at>=started_at)
) STRICT;
CREATE TABLE pending_gaps(
    shard TEXT NOT NULL, started_at INTEGER NOT NULL, data TEXT NOT NULL,
    PRIMARY KEY(shard,data)
) STRICT;
CREATE TABLE activity(
    id INTEGER PRIMARY KEY, kind TEXT NOT NULL, at INTEGER NOT NULL, until INTEGER,
    shard TEXT, survivor_id TEXT, related_survivor_id TEXT, data TEXT NOT NULL, event_uid TEXT UNIQUE,
    CHECK(until IS NULL OR until>=at)
) STRICT;
CREATE INDEX activity_survivor ON activity(survivor_id,at) WHERE survivor_id IS NOT NULL OR kind='gap';
CREATE INDEX activity_related_survivor ON activity(related_survivor_id,at) WHERE related_survivor_id IS NOT NULL;";

fn filename(path: &Path) -> Result<&str> {
    path.to_str()
        .context("activity database path must be UTF-8")
}

pub(super) async fn one(db: &Connection, sql: &str, params: impl IntoParams) -> Result<Row> {
    Ok(db.prepare(sql).await?.query_row(params).await?)
}

async fn connect(room: &RoomReader) -> Result<Connection> {
    for suffix in std::iter::once("").chain(SIDECARS) {
        let name = format!("{NAME}{suffix}");
        let path = room.fd_path().join(&name);
        if !room.has_file(Path::new(&name))? {
            if suffix.is_empty() {
                return Err(
                    Error::new(ErrorCode::NotFound, "room has no activity database").into(),
                );
            }
            // Turso creates sidecars with the process umask, even for a private database.
            match OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(file) => set_owner(&file, &fs::metadata(room.fd_path().join(NAME))?)?,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.into()),
            }
        }
        let meta = fs::symlink_metadata(path)?;
        ensure!(meta.is_file() && meta.nlink() == 1, "invalid activity file");
    }
    room.check_current_directory()?;
    let db = Builder::new_local(filename(&room.directory().join(NAME))?)
        .experimental_multiprocess_wal(true)
        .experimental_attach(true)
        .build()
        .await?
        .connect()?;
    Ok(db)
}

fn ensure_no_sidecars(room: &RoomReader) -> Result<()> {
    for suffix in SIDECARS {
        let name = format!("{NAME}{suffix}");
        ensure!(
            !room.has_file(Path::new(&name))?,
            "orphaned activity database sidecar {name}"
        );
    }
    Ok(())
}

pub(super) async fn writer(room: &RoomReader, now: i64) -> Result<Connection> {
    if !room.has_file(Path::new(NAME))? {
        ensure_no_sidecars(room)?;
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(room.fd_path().join(NAME))?;
    }
    let mut db = connect(room).await?;
    if one(&db, "SELECT count(*) FROM sqlite_schema", ())
        .await?
        .get::<i64>(0)?
        == 0
    {
        let tx = db.transaction().await?;
        tx.execute_batch(SCHEMA).await?;
        tx.execute(
            "INSERT INTO meta(id,started_at) VALUES (?, ?)",
            (ulid::Ulid::generate().to_string(), now),
        )
        .await?;
        tx.commit().await?;
    }
    Ok(db)
}

pub(super) async fn disable(room: &RoomReader, now: i64) -> Result<()> {
    if room.has_file(Path::new(NAME))? {
        let db = connect(room).await?;
        db.execute(
            "UPDATE meta SET disabled_at=? WHERE disabled_at IS NULL",
            [now],
        )
        .await?;
    }
    Ok(())
}

pub(super) async fn reader(path: &Path) -> Result<Connection> {
    let db = connect(&RoomReader::open(path)?).await?;
    // Turso shares the database across connections. Restrict only this reader.
    db.execute("PRAGMA query_only=1", ()).await?;
    Ok(db)
}

pub(super) async fn insert(db: &Connection, row: &Activity) -> Result<()> {
    db.prepare_cached(
        "INSERT INTO activity(kind,at,until,shard,survivor_id,related_survivor_id,data,event_uid)
        VALUES (?,?,?,?,?,?,?,?) ON CONFLICT(event_uid) DO NOTHING",
    )
    .await?
    .execute((
        row.kind().as_str(),
        row.at.timestamp_millis(),
        row.until.map(|t| t.timestamp_millis()),
        row.shard.as_deref(),
        row.survivor_id.as_deref(),
        row.related_survivor_id.as_deref(),
        row.data.encode()?,
        row.event_uid.as_deref(),
    ))
    .await?;
    Ok(())
}

// Events are stored in whole milliseconds. The same ceiling applies to both sides of [since, until).
pub(super) fn boundary(t: DateTime<Utc>) -> i64 {
    t.timestamp_millis() + i64::from(!t.timestamp_subsec_nanos().is_multiple_of(1_000_000))
}

pub(super) fn timestamp(ms: i64) -> Result<DateTime<Utc>> {
    DateTime::from_timestamp_millis(ms).ok_or_else(|| anyhow::anyhow!("invalid activity time"))
}

const FIELDS: &str = "id,at,until,shard,survivor_id,related_survivor_id,kind,data,event_uid";
fn record(row: &Row) -> Result<Activity> {
    Ok(Activity {
        id: row.get(0)?,
        at: timestamp(row.get(1)?)?,
        until: row.get::<Option<i64>>(2)?.map(timestamp).transpose()?,
        shard: row.get(3)?,
        survivor_id: row.get(4)?,
        related_survivor_id: row.get(5)?,
        data: ActivityData::decode(&row.get::<String>(6)?, &row.get::<String>(7)?)?,
        event_uid: row.get(8)?,
    })
}

pub(super) async fn for_player(
    db: &Connection,
    survivor_id: &str,
    since: i64,
    until: i64,
    mut visit: impl FnMut(Activity) -> Result<()>,
) -> Result<()> {
    let mut rows = db
        .query(
            format!(
                "SELECT {FIELDS} FROM activity
        WHERE (survivor_id=?1 OR related_survivor_id=?1 OR (survivor_id IS NULL AND kind='gap'))
        AND at<?3 AND (at>=?2 OR until>?2)
        UNION ALL
        SELECT 0,max(started_at,?2),?3,shard,NULL,NULL,'gap',data,NULL FROM pending_gaps
        WHERE ?2<?3 AND started_at<?3"
            ),
            (survivor_id, since, until),
        )
        .await?;
    while let Some(row) = rows.next().await? {
        visit(record(&row)?)?;
    }
    Ok(())
}

pub(crate) async fn page(path: &Path, options: &ActivityOptions) -> Result<ActivityPage> {
    options.validate()?;
    let mut db = reader(path).await?;
    let tx = db.transaction().await?;
    let meta = one(
        &tx,
        "SELECT id, coalesce((SELECT max(id) FROM activity),0) FROM meta",
        (),
    )
    .await?;
    let last_id: i64 = meta.get(1)?;
    let mut next = ActivityCursor {
        database_id: meta.get(0)?,
        id: 0,
    };
    if let Some(cursor) = &options.after {
        if cursor.database_id != next.database_id || cursor.id > last_id {
            return Err(Error::new(
                ErrorCode::StaleReference,
                "activity database changed; resync this room",
            )
            .into());
        }
        next.id = cursor.id;
    }
    let mut rows = tx
        .query(
            format!(
                "SELECT {FIELDS} FROM activity WHERE id>?1
        AND (?2 IS NULL OR survivor_id=?2 OR related_survivor_id=?2)
        AND (?3 IS NULL OR at>=?3 OR until>?3) AND (?4 IS NULL OR at<?4)
        AND (?5='[]' OR kind IN (SELECT value FROM json_each(?5)))
        AND (?6='[]' OR shard IN (SELECT value FROM json_each(?6)))
        ORDER BY id LIMIT ?7"
            ),
            (
                next.id,
                options.survivor_id.as_deref(),
                options.since.map(boundary),
                options.until.map(boundary),
                serde_json::to_string(&options.kinds)?,
                serde_json::to_string(&options.shards)?,
                (options.page_size + 1) as i64,
            ),
        )
        .await?;
    let mut items = vec![];
    while let Some(row) = rows.next().await? {
        if items.len() == options.page_size {
            return Ok(ActivityPage {
                items,
                next,
                has_more: true,
            });
        }
        let item = record(&row)?;
        next.id = item.id;
        items.push(item);
    }
    // The last page has examined the entire snapshot, including rows excluded by filters.
    next.id = last_id;
    Ok(ActivityPage {
        items,
        next,
        has_more: false,
    })
}

async fn checkpoint(db: &Connection, sql: &str) -> Result<()> {
    ensure!(
        one(db, sql, ()).await?.get::<i64>(0)? == 0,
        "activity database is busy"
    );
    Ok(())
}

// WAL files inherit the umask, so keep them inside a private directory.
fn staging(parent: &Path) -> Result<(TempDir, NamedTempFile)> {
    let directory = tempfile::Builder::new()
        .prefix(".dst-activity-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)?;
    let file = NamedTempFile::new_in(&directory)?;
    Ok((directory, file))
}

pub(crate) async fn backup(path: &Path, number: u16) -> Result<ClusterArchive> {
    let mut db = connect(&RoomReader::open(path)?).await?;
    let (_directory, file) = staging(&std::env::temp_dir())?;
    let dest = filename(file.path())?;
    let copy = Builder::new_local(dest).build().await?.connect()?;
    copy.execute_batch(SCHEMA).await?;
    drop(copy);

    // One read snapshot while the Agent keeps writing.
    db.execute("ATTACH DATABASE ? AS snapshot", [dest]).await?;
    let tx = db.transaction().await?;
    tx.execute(
        "INSERT INTO snapshot.meta SELECT id,started_at,disabled_at,? FROM main.meta",
        [Utc::now().timestamp_millis()],
    )
    .await?;
    tx.execute_batch(
        "INSERT INTO snapshot.active SELECT * FROM main.active;
         INSERT INTO snapshot.pending_gaps SELECT * FROM main.pending_gaps;
         INSERT INTO snapshot.activity SELECT * FROM main.activity;",
    )
    .await?;
    tx.commit().await?;
    checkpoint(&db, "PRAGMA snapshot.wal_checkpoint(TRUNCATE)").await?;
    drop(db);
    ClusterArchive::from_file(format!("{number:03}.turso"), file.into_file())
}

async fn prepare_backup(path: &Path) -> Result<()> {
    let db = Builder::new_local(filename(path)?)
        .build()
        .await?
        .connect()?;
    ensure!(
        one(&db, "PRAGMA integrity_check", ())
            .await?
            .get::<String>(0)?
            == "ok",
        "damaged activity database"
    );
    let meta = one(
        &db,
        "SELECT started_at,disabled_at,backed_up_at FROM meta WHERE (SELECT count(*) FROM meta)=1",
        (),
    )
    .await?;
    timestamp(meta.get(0)?)?;
    if let Some(disabled) = meta.get(1)? {
        timestamp(disabled)?;
    }
    timestamp(meta.get(2)?)?;
    recorder::settle_interrupted(&db, Utc::now().timestamp_millis()).await?;
    // Integrity checks cover the database pages, not the encoded events.
    {
        let mut rows = db
            .query(format!("SELECT {FIELDS} FROM activity"), ())
            .await?;
        while let Some(row) = rows.next().await? {
            record(&row)?.validate()?;
        }
    }
    db.execute(
        "UPDATE meta SET id=?, backed_up_at=NULL",
        [ulid::Ulid::generate().to_string()],
    )
    .await?;
    checkpoint(&db, "PRAGMA wal_checkpoint(TRUNCATE)").await
}

async fn checkpoint_current(lock: &RoomLock) -> Result<()> {
    let current = connect(lock).await?;
    one(&current, "SELECT id FROM meta", ()).await?;
    checkpoint(&current, "PRAGMA wal_checkpoint(TRUNCATE)").await
}

pub(crate) async fn restore(path: &Path, source: &Path) -> Result<()> {
    let lock = RoomLock::try_acquire(path)?;
    let (_directory, stage) = staging(&lock.fd_path())?;
    let mut input = tokio::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(source)
        .await
        .context("open activity backup")?;
    ensure!(
        input.metadata().await?.is_file(),
        "expected an activity backup file"
    );
    let mut output = tokio::fs::File::from_std(stage.as_file().try_clone()?);
    tokio::io::copy(&mut input, &mut output).await?;
    output.sync_all().await?;
    drop(output);
    prepare_backup(stage.path())
        .await
        .context("prepare activity backup for restore")?;

    let exists = lock.has_file(Path::new(NAME))?;
    let owner = if exists {
        checkpoint_current(&lock).await.map_err(|error| {
            let message = match error.downcast_ref::<turso::Error>() {
                Some(turso::Error::NotAdb(_) | turso::Error::Corrupt(_)) => {
                    "existing activity database appears damaged. Stop all database access, move \
                     .dst.turso and any .dst.turso-wal and .dst.turso-tshm files together \
                     to a private directory, then retry the restore"
                }
                _ => "check existing activity database before restore",
            };
            error.context(message)
        })?;
        fs::metadata(lock.fd_path().join(NAME))?
    } else {
        fs::metadata(lock.fd_path())?
    };
    set_owner(stage.as_file(), &owner)?;
    stage.as_file().sync_all()?;
    lock.check_current_directory()?;
    if exists {
        for suffix in SIDECARS {
            let sidecar = format!("{NAME}{suffix}");
            if lock.has_file(Path::new(&sidecar))? {
                fs::remove_file(lock.fd_path().join(sidecar))?;
            }
        }
        stage.persist(lock.fd_path().join(NAME))?;
    } else {
        ensure_no_sidecars(&lock)?;
        stage.persist_noclobber(lock.fd_path().join(NAME))?;
    }
    lock.sync_directory()
}
