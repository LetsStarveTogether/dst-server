//! Bounded, completion-ordered world generation.

use std::{num::NonZeroUsize, sync::Arc};

use anyhow::{Context, Result};
use dst_worldgen::MapView;
use dst_worldgen::vanilla::{SurfaceStory, surface_story};
use futures::{FutureExt, StreamExt, future::BoxFuture, stream::FuturesUnordered};
use tokio::task::JoinHandle;
pub use tokio_util::sync::CancellationToken;

use crate::{
    maps::{self, GenerateOptions, Generation},
    model,
    worldgen::WorldSource,
};

type Job<T> = BoxFuture<'static, (usize, Result<T>)>;

pub struct GenerationBatch<T> {
    jobs: NonZeroUsize,
    inputs: Option<Box<dyn Iterator<Item = Job<T>> + Send>>,
    running: FuturesUnordered<Job<T>>,
    cleanup: Option<model::Error>,
    cancellation: CancellationToken,
}

/// Bindings can decode input items lazily without losing an invalid item's index.
pub fn try_generate_worlds(
    jobs: NonZeroUsize,
    inputs: impl IntoIterator<Item = Result<GenerateOptions>, IntoIter: Send + 'static>,
) -> GenerationBatch<Generation> {
    // Adjacent jobs can share a source. Older groups live only while their workers need them.
    let mut group: Option<Arc<WorldSource>> = None;
    let inputs = inputs.into_iter().map(move |input| -> Result<_> {
        let options = input?;
        let source = match &mut group {
            Some(source) if source.matches(&options) => source,
            _ => group.insert(Arc::new(WorldSource::new(&options))),
        };
        Ok((source.clone(), options))
    });
    GenerationBatch::new(jobs, inputs, |input, cancel| async move {
        let (source, options) = input?;
        source.generate(options, cancel).await
    })
}

pub fn try_search_seeds(
    seeds: impl IntoIterator<Item = Result<u32>, IntoIter: Send + 'static>,
    options: maps::seeds::SearchOptions,
) -> GenerationBatch<Option<u32>> {
    blocking_batch(options.concurrency, seeds, move |seed, _| {
        Ok(options.check(seed)?.then_some(seed))
    })
}

pub fn try_select_maps<T: Send + 'static>(
    seeds: impl IntoIterator<Item = Result<u32>, IntoIter: Send + 'static>,
    options: maps::SearchOptions,
    select: impl Fn(maps::GeneratedShard) -> Result<Option<T>> + Send + Sync + 'static,
) -> GenerationBatch<Option<T>> {
    let source = Arc::new(WorldSource::new(&GenerateOptions {
        source: options.source.clone(),
        location: Some(options.location),
        ..Default::default()
    }));
    let jobs = options.concurrency;
    let work = Arc::new(
        move |room: &crate::worldgen::VanillaRoom, seed, cancel: CancellationToken| {
            let Some(shard) = crate::worldgen::search_shard(room, seed, &options, &cancel)? else {
                return Ok(None);
            };
            check(&cancel)?;
            select(shard)
        },
    );
    GenerationBatch::new(jobs, seeds.into_iter(), move |seed, cancel| {
        let source = source.clone();
        let work = work.clone();
        async move {
            let seed = seed?;
            check(&cancel)?;
            let room = source.vanilla().await?;
            check(&cancel)?;
            tokio::task::spawn_blocking(move || work(&room, seed, cancel)).await?
        }
    })
}

pub fn try_surface_stories(
    jobs: NonZeroUsize,
    seeds: impl IntoIterator<Item = Result<u32>, IntoIter: Send + 'static>,
) -> GenerationBatch<SurfaceStory> {
    blocking_batch(jobs, seeds, |seed, _| surface_story(seed))
}

pub fn try_preview_maps(
    jobs: NonZeroUsize,
    seeds: impl IntoIterator<Item = Result<u32>, IntoIter: Send + 'static>,
    options: maps::seeds::PreviewOptions,
) -> GenerationBatch<MapView> {
    blocking_batch(jobs, seeds, move |seed, cancel| {
        options.project(seed, || check(&cancel))
    })
}

fn check(cancel: &CancellationToken) -> Result<()> {
    anyhow::ensure!(!cancel.is_cancelled(), "world generation cancelled");
    Ok(())
}

fn blocking_batch<S: Send + 'static, T: Send + 'static>(
    jobs: NonZeroUsize,
    inputs: impl IntoIterator<Item = Result<S>, IntoIter: Send + 'static>,
    work: impl Fn(S, CancellationToken) -> Result<T> + Send + Sync + 'static,
) -> GenerationBatch<T> {
    let work = Arc::new(work);
    GenerationBatch::from_tasks(jobs, inputs.into_iter(), move |input, cancel| {
        let work = work.clone();
        tokio::task::spawn_blocking(move || {
            check(&cancel)?;
            work(input?, cancel)
        })
    })
}

impl<T> GenerationBatch<T> {
    fn new<I, F, Fut>(jobs: NonZeroUsize, inputs: I, work: F) -> Self
    where
        I: Iterator + Send + 'static,
        F: Fn(I::Item, CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T>> + Send + 'static,
        T: Send + 'static,
    {
        Self::from_tasks(jobs, inputs, move |item, cancel| {
            tokio::spawn(work(item, cancel))
        })
    }

    fn from_tasks<I: Iterator + Send + 'static>(
        jobs: NonZeroUsize,
        inputs: I,
        spawn: impl Fn(I::Item, CancellationToken) -> JoinHandle<Result<T>> + Send + 'static,
    ) -> Self
    where
        T: Send + 'static,
    {
        let cancellation = CancellationToken::new();
        let parent = cancellation.clone();
        let inputs = inputs.enumerate().map(move |(index, input)| {
            let task = spawn(input, parent.child_token());
            async move { (index, task.await.context("join generation task").flatten()) }.boxed()
        });
        Self {
            jobs,
            inputs: Some(Box::new(inputs)),
            running: FuturesUnordered::new(),
            cleanup: None,
            cancellation,
        }
    }

    /// Admit synchronous inputs on the caller's thread, within a Tokio runtime.
    /// Both running and completed jobs count against the limit until delivered.
    pub fn admit(&mut self) {
        let Some(inputs) = &mut self.inputs else {
            return;
        };
        while self.running.len() < self.jobs.get() && !self.cancellation.is_cancelled() {
            let Some(job) = inputs.next() else {
                self.inputs = None;
                break;
            };
            self.running.push(job);
        }
    }

    /// Run one host generator on the blocking pool and wait for it when the caller closes the batch.
    pub fn single(work: impl FnOnce(CancellationToken) -> Result<T> + Send + 'static) -> Self
    where
        T: Send + 'static,
    {
        blocking_batch(NonZeroUsize::MIN, [Ok(work)], |work, cancel| work(cancel))
    }

    /// Run a first-attempt preview, checking cancellation during layout and between stages.
    pub fn preview(work: impl FnOnce(&dyn Fn() -> Result<()>) -> Result<T> + Send + 'static) -> Self
    where
        T: Send + 'static,
    {
        Self::single(move |cancel| work(&|| check(&cancel)))
    }

    pub async fn next(&mut self) -> Option<(usize, Result<T>)> {
        self.admit();
        self.running.next().await
    }

    /// Keep a cleanup failure for `close` if delivery to an asynchronous consumer is cancelled.
    /// Call `acknowledge` after delivery, before requesting the next item.
    pub async fn next_unacked(&mut self) -> Option<(usize, Result<T>)> {
        self.admit();
        self.next_admitted().await
    }

    /// Poll completed work without consuming inputs on a background thread.
    pub fn ready_unacked(&mut self) -> Option<(usize, Result<T>)> {
        self.next_admitted().now_or_never().flatten()
    }

    /// Wait only for submitted work. The input iterator stays on the admitting thread.
    pub async fn next_admitted(&mut self) -> Option<(usize, Result<T>)> {
        let (index, result) = self.running.next().await?;
        if self.cleanup.is_none()
            && let Err(error) = &result
            && let Some(failure) = error.downcast_ref::<model::Error>()
            && failure.cleanup_failed()
        {
            let mut failure = failure.clone();
            failure.message = format!("generation input {index}: {error:#}");
            self.cleanup = Some(failure);
        }
        Some((index, result))
    }

    pub fn acknowledge(&mut self) {
        self.cleanup = None;
    }

    pub fn cancellation_token(&self) -> CancellationToken {
        self.cancellation.clone()
    }

    /// Stop admission and wait for active jobs, including their shutdown.
    pub async fn close(&mut self) -> model::Result<()> {
        self.cancellation.cancel();
        self.inputs = None;
        while self.next_unacked().await.is_some() {}
        self.cleanup.take().map_or(Ok(()), Err)
    }
}

impl<T> Drop for GenerationBatch<T> {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

#[cfg(test)]
mod tests {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
        time::Duration,
    };
    use tokio::sync::oneshot;

    use super::*;

    #[tokio::test]
    async fn invalid_inputs_keep_their_index_and_failed_source_setup_can_retry() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("world.json");
        let options = GenerateOptions {
            seeds: Some([("unknown".into(), 42)].into()),
            ..GenerateOptions::from_source(&path)
        };
        let mut batch = try_generate_worlds(
            NonZeroUsize::MIN,
            [
                Err(anyhow::anyhow!("bad seed")),
                Ok(options.clone()),
                Ok(options),
            ],
        );
        let (index, result) = batch.next().await.unwrap();
        assert_eq!(index, 0);
        assert_eq!(result.unwrap_err().to_string(), "bad seed");
        let (index, result) = batch.next().await.unwrap();
        assert_eq!(index, 1);
        assert_eq!(
            model::Error::from(result.unwrap_err()).code,
            model::ErrorCode::NotFound
        );
        std::fs::write(path, crate::ClusterConfig::default().render()?)?;
        let (index, result) = batch.next().await.unwrap();
        assert_eq!(index, 2);
        assert!(
            result
                .unwrap_err()
                .to_string()
                .contains("unknown seed shard")
        );
        assert!(batch.next().await.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn closing_reports_the_first_undelivered_cleanup_failure() {
        let mut batch =
            GenerationBatch::<()>::new(NonZeroUsize::new(2).unwrap(), 0..2, |i, _| async move {
                Err(model::Error::internal(format!("failure {i}")).with_cleanup_failure())
                    .context("stop generation room")
            });
        let (index, result) = batch.next_unacked().await.unwrap();
        assert!(result.is_err());
        let failure = batch.close().await.unwrap_err();
        assert_eq!(
            failure.message,
            format!("generation input {index}: stop generation room: failure {index}")
        );
        batch.close().await.unwrap();
    }

    #[tokio::test]
    async fn closing_ignores_delivered_cleanup_failures_and_ordinary_errors() {
        let ordinary = model::Error::internal("failure");
        let cleanup = ordinary.clone().with_cleanup_failure();
        let mut batch = GenerationBatch::<()>::new(
            NonZeroUsize::MIN,
            [cleanup.clone(), cleanup, ordinary].into_iter(),
            |error, _| async move { Err(error.into()) },
        );
        assert!(batch.next_unacked().await.unwrap().1.is_err());
        batch.acknowledge();
        assert!(batch.next().await.unwrap().1.is_err());
        assert!(batch.next_unacked().await.unwrap().1.is_err());
        batch.close().await.unwrap();
    }

    #[tokio::test]
    async fn closing_reports_only_unread_cleanup_errors_and_drains_all_jobs() {
        let (release, wait) = oneshot::channel();
        let mut batch = GenerationBatch::new(
            NonZeroUsize::new(3).unwrap(),
            [None, None, Some(wait)].into_iter().enumerate(),
            |(i, wait), _| async move {
                if let Some(wait) = wait {
                    return Ok(wait.await?);
                }
                let error = model::Error::new(model::ErrorCode::Internal, "failure");
                Err(if i == 1 {
                    error.with_cleanup_failure()
                } else {
                    error
                }
                .into())
            },
        );
        batch.admit();
        let mut close = Box::pin(batch.close());
        assert!(futures::poll!(&mut close).is_pending());
        release.send(()).unwrap();
        let error = close.await.unwrap_err();
        assert!(error.message.contains("input 1"));
        assert!(batch.next().await.is_none());
        batch.close().await.unwrap();
    }

    #[tokio::test]
    async fn a_slow_consumer_bounds_admission_and_can_cancel_a_slow_first_room() {
        tokio::time::timeout(Duration::from_secs(3), async {
            let admitted = Arc::new(AtomicUsize::new(0));
            let count = admitted.clone();
            let stopped = Arc::new(AtomicBool::new(false));
            let worker_stopped = stopped.clone();
            let (release, first) = oneshot::channel::<()>();
            let pending = [Some(first), None, None].into_iter().inspect(move |_| {
                count.fetch_add(1, Ordering::SeqCst);
            });
            let mut batch = GenerationBatch::new(
                NonZeroUsize::new(2).unwrap(),
                pending,
                move |wait, cancel| {
                    let stopped = worker_stopped.clone();
                    async move {
                        if let Some(wait) = wait {
                            tokio::select! {
                                _ = wait => {},
                                _ = cancel.cancelled() => stopped.store(true, Ordering::SeqCst),
                            }
                        }
                        Ok(())
                    }
                },
            );
            let (index, fast) = batch.next().await.unwrap();
            assert_eq!(index, 1);
            fast.unwrap();
            tokio::task::yield_now().await;
            assert_eq!(admitted.load(Ordering::SeqCst), 2);
            batch.close().await.unwrap();
            assert!(stopped.load(Ordering::SeqCst));
            assert_eq!(admitted.load(Ordering::SeqCst), 2);
            // Closing releases the input iterator even if the caller keeps the batch around.
            assert_eq!(Arc::strong_count(&admitted), 1);
            assert!(batch.next().await.is_none());
            drop(release);
        })
        .await
        .unwrap();
    }
}
