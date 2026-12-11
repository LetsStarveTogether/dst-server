use std::num::NonZeroUsize;

use futures::{StreamExt, stream};

use crate::{Error, Result};

pub(crate) fn checked_concurrency(value: usize) -> Result<NonZeroUsize> {
    NonZeroUsize::new(value)
        .ok_or_else(|| Error::invalid("concurrency", "concurrency must be positive"))
}

fn indexed<T>(
    tasks: impl Iterator<Item = impl Future<Output = T>>,
) -> impl Iterator<Item = impl Future<Output = (usize, T)>> {
    tasks
        .enumerate()
        .map(|(index, task)| async move { (index, task.await) })
}

/// Refill concurrency slots as work finishes, then return results in input order.
pub(crate) async fn collect_in_order<T>(
    tasks: impl Iterator<Item = impl Future<Output = T>>,
    concurrency: NonZeroUsize,
) -> Vec<T> {
    let mut results = stream::iter(indexed(tasks))
        .buffer_unordered(concurrency.get())
        .collect::<Vec<_>>()
        .await;
    results.sort_unstable_by_key(|(index, _)| *index);
    results.into_iter().map(|(_, result)| result).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::sync::{mpsc, oneshot};

    #[tokio::test]
    async fn slow_first_task_keeps_slots_available_and_results_ordered() {
        tokio::time::timeout(Duration::from_secs(3), async {
            let (started, mut starts) = mpsc::unbounded_channel();
            let (mut releases, waits): (Vec<_>, Vec<_>) = (0..3)
                .map(|_| {
                    let (send, receive) = oneshot::channel();
                    (Some(send), receive)
                })
                .unzip();
            let tasks = waits.into_iter().enumerate().map(move |(index, wait)| {
                let started = started.clone();
                async move {
                    started.send(index).unwrap();
                    wait.await.unwrap();
                    index
                }
            });
            let task = tokio::spawn(collect_in_order(tasks, NonZeroUsize::new(2).unwrap()));
            let mut admitted = [starts.recv().await.unwrap(), starts.recv().await.unwrap()];
            admitted.sort_unstable();
            assert_eq!(admitted, [0, 1]);
            assert!(starts.try_recv().is_err());
            releases[1].take().unwrap().send(()).unwrap();
            assert_eq!(starts.recv().await.unwrap(), 2);
            releases[2].take().unwrap().send(()).unwrap();
            assert!(!task.is_finished());
            releases[0].take().unwrap().send(()).unwrap();
            assert_eq!(task.await.unwrap(), [0, 1, 2]);
        })
        .await
        .unwrap();
    }
}
