use crate::{configuration::Cluster, model};
use serde::Serialize;
use serde_json::json;
use std::{collections::BTreeMap, path::PathBuf};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, BufReader};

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

pub(super) fn logs(cluster: &Cluster) -> Vec<(String, PathBuf)> {
    cluster
        .shards
        .iter()
        .map(|shard| {
            (
                shard.name.clone(),
                cluster.directory.join(&shard.name).join("server_log.txt"),
            )
        })
        .collect()
}

pub(super) async fn read(logs: Vec<(String, PathBuf)>) -> ByShard {
    let mut observed = BTreeMap::new();
    for (shard, path) in logs {
        let attempts = match tokio::fs::File::open(path).await {
            Ok(file) => count(BufReader::new(file)).await,
            Err(_) => None,
        };
        observed.insert(shard, attempts);
    }
    observed
}

async fn count(mut log: impl AsyncBufRead + Unpin) -> Option<NativeAttempts> {
    let mut counts = NativeAttempts::default();
    let mut line = Vec::new();
    while log.read_until(b'\n', &mut line).await.ok()? != 0 {
        if let Some((_, message)) = std::str::from_utf8(&line)
            .ok()
            .and_then(|s| s.split_once("]: "))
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

pub(super) fn failure(error: anyhow::Error, attempts: &ByShard) -> anyhow::Error {
    let mut failure = error
        .downcast_ref::<model::Error>()
        .cloned()
        .unwrap_or_else(|| model::Error::new(model::ErrorCode::Unknown, ""));
    let observed = json!(attempts);
    failure.message = format!("{error:#}; observed generation attempts by shard: {observed}");
    if !failure.details.is_null() && !failure.details.is_object() {
        failure.details = json!({"cause": failure.details});
    }
    failure.details["attempts_by_shard"] = observed;
    failure.into()
}

#[cfg(test)]
#[tokio::test]
async fn recognizes_only_native_outcomes_and_keeps_an_unfinished_retry_open() {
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
        ]
        .map(str::to_string),
    );
    let input = log.join("\n");
    let mut counts = count(input.as_bytes()).await.unwrap();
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
    assert_eq!(count(complete.as_bytes()).await, Some(counts));
    assert_eq!(count(b"[00:00:01]: Starting up\n".as_slice()).await, None);
}
