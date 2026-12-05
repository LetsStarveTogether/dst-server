use crate::{
    configuration::Cluster,
    files::RoomReader,
    model,
    process::{self, MAX_LOG_LINE_BYTES},
};
use serde::Serialize;
use serde_json::json;
use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read},
    path::Path,
};

/// Counts from the native shard log. An unfinished inner attempt has no recorded outcome.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize)]
pub struct NativeAttempts {
    pub generate_new_calls: u32,
    pub finished_attempts: u32,
    pub retries: u32,
    pub exhausted_calls: u32,
    pub outer_restarts: u32,
}

pub(super) type ByShard = BTreeMap<String, Option<NativeAttempts>>;

pub(super) struct Logs {
    room: Option<RoomReader>,
    shards: Vec<String>,
}

pub(super) fn logs(cluster: &Cluster) -> Logs {
    Logs {
        room: RoomReader::open(&cluster.directory).ok(),
        shards: cluster
            .shards
            .iter()
            .map(|shard| shard.name.clone())
            .collect(),
    }
}

pub(super) async fn read(logs: Logs) -> ByShard {
    tokio::task::spawn_blocking(move || {
        let mut observed = BTreeMap::new();
        for shard in logs.shards {
            let attempts = logs.room.as_ref().and_then(|room| {
                let file = room
                    .open_regular(Path::new(&shard).join("server_log.txt"))
                    .ok()?;
                let size = file.metadata().ok()?.len();
                count(BufReader::new(file), size)
            });
            observed.insert(shard, attempts);
        }
        observed
    })
    .await
    .unwrap_or_default()
}

fn count(log: impl BufRead, size: u64) -> Option<NativeAttempts> {
    let mut log = log.take(size);
    let mut counts = NativeAttempts::default();
    let mut line = Vec::new();
    while log.limit() != 0 {
        let read = log
            .by_ref()
            .take(MAX_LOG_LINE_BYTES as u64 + 1)
            .read_until(b'\n', &mut line)
            .ok()?;
        if read == 0 || read > MAX_LOG_LINE_BYTES {
            return None;
        }
        let message = process::native_message(&line);
        if message.len() < line.len()
            && let Ok(message) = std::str::from_utf8(message)
        {
            match message.trim_end() {
                "Generating world with these parameters:" => counts.generate_new_calls += 1,
                "Generation complete, injecting world entities." => counts.finished_attempts += 1,
                "RESTARTING GENERATION" => counts.outer_restarts += 1,
                s if s.starts_with("An error occured during world gen we will retry! [was ") => {
                    counts.finished_attempts += 1;
                    counts.retries += 1;
                }
                s if s.starts_with("An error occured during world and we give up! [was ") => {
                    counts.finished_attempts += 1;
                    counts.exhausted_calls += 1;
                }
                _ => {}
            }
        }
        line.clear();
    }
    (counts != NativeAttempts::default()).then_some(counts)
}

pub(super) fn report(error: anyhow::Error) -> model::Error {
    let message = format!("{error:#}");
    let mut failure = error
        .downcast::<model::Error>()
        .unwrap_or_else(|_| model::Error::new(model::ErrorCode::Unknown, ""));
    failure.message = message;
    failure
}

pub(super) fn failure(error: anyhow::Error, attempts: &ByShard) -> anyhow::Error {
    let mut failure = report(error);
    let observed = json!(attempts);
    failure.message.push_str(&format!(
        "; observed generation attempts by shard: {observed}"
    ));
    failure.context = model::ErrorContext::Local(Box::new(model::LocalDiagnostic::Attempts {
        cause: failure.context,
        attempts_by_shard: attempts.clone(),
    }));
    failure.into()
}

#[cfg(test)]
#[test]
fn recognizes_only_native_outcomes_and_keeps_an_unfinished_retry_open() {
    let mut log = vec!["[00:00:05]: Generating world with these parameters:".to_owned()];
    for n in 1..5 {
        log.push(format!(
            "[00:00:05]: An error occured during world gen we will retry! [was \t{n}\t of \t5\t]\t"
        ));
    }
    log.extend(
        [
            "[00:00:05]: An error occured during world and we give up! [was \t5\t of \t5\t]",
            "[00:00:05]: RESTARTING GENERATION\t",
            "[00:00:06]: Generating world with these parameters:",
            "[00:00:06]: [Mod] RESTARTING GENERATION",
            "[Mod]: RESTARTING GENERATION",
            "RESTARTING GENERATION",
        ]
        .map(str::to_string),
    );
    let input = log.join("\n");
    let mut counts = count(input.as_bytes(), input.len() as u64).unwrap();
    assert_eq!(
        counts,
        NativeAttempts {
            generate_new_calls: 2,
            finished_attempts: 5,
            retries: 4,
            exhausted_calls: 1,
            outer_restarts: 1,
        }
    );
    counts.finished_attempts += 1;
    let complete = format!("{input}\n[00:00:08]: Generation complete, injecting world entities.\t");
    assert_eq!(
        count(complete.as_bytes(), complete.len() as u64),
        Some(counts)
    );
    let startup = b"[00:00:01]: Starting up\n";
    assert_eq!(count(startup.as_slice(), startup.len() as u64), None);
}

#[cfg(test)]
#[test]
fn counts_only_the_opened_length_and_rejects_short_or_oversized_logs() {
    let restart = b"[00:00:01]: RESTARTING GENERATION\n";
    let mut log = restart.repeat(2);
    assert_eq!(
        count(log.as_slice(), restart.len() as u64)
            .unwrap()
            .outer_restarts,
        1
    );
    assert_eq!(count(log.as_slice(), log.len() as u64 + 1), None);
    log.resize(log.len() + MAX_LOG_LINE_BYTES, b'x');
    assert_eq!(
        count(log.as_slice(), log.len() as u64)
            .unwrap()
            .outer_restarts,
        2
    );
    log.push(b'x');
    assert_eq!(count(log.as_slice(), log.len() as u64), None);
}

#[cfg(test)]
#[tokio::test]
async fn unusable_logs_leave_other_shards_and_the_generation_error_intact() -> anyhow::Result<()> {
    use std::{fs, os::unix::fs::symlink, time::Duration};

    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    for name in ["Master", "Pipe", "Link"] {
        fs::create_dir(root.join(name))?;
    }
    let log = root.join("Master/server_log.txt");
    fs::write(&log, "[00:00:01]: RESTARTING GENERATION\n")?;
    symlink(&log, root.join("Link/server_log.txt"))?;
    symlink(root.join("Master"), root.join("Alias"))?;
    let pipe = root.join("Pipe/server_log.txt");
    let name = std::ffi::CString::new(pipe.as_os_str().as_encoded_bytes())?;
    assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
    let logs = Logs {
        room: Some(RoomReader::open(root)?),
        shards: ["Pipe", "Link", "Alias", "Master"].map(String::from).into(),
    };
    let observed = tokio::time::timeout(Duration::from_secs(5), read(logs)).await;
    if observed.is_err() {
        // Unblock a regressed reader before the runtime waits for its worker.
        let _ = fs::OpenOptions::new().read(true).write(true).open(pipe);
    }
    let observed = observed?;
    assert_eq!(observed["Master"].unwrap().outer_restarts, 1);
    for shard in ["Pipe", "Link", "Alias"] {
        assert_eq!(observed[shard], None);
    }
    let error = model::Error::new(model::ErrorCode::Timeout, "generation timed out");
    let error = failure(error.into(), &observed).downcast::<model::Error>()?;
    assert_eq!(error.code, model::ErrorCode::Timeout);
    assert!(error.message.contains("generation timed out"));
    assert_eq!(error.details()["attempts_by_shard"], json!(observed));
    Ok(())
}
