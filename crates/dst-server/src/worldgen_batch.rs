//! Bounded, completion-ordered world generation.

use std::{
    collections::BTreeMap,
    num::NonZeroUsize,
    panic::{RefUnwindSafe, UnwindSafe},
    path::PathBuf,
    sync::{Arc, LazyLock},
};

use anyhow::{Context, Result, anyhow};
use dst_worldgen::vanilla::{SurfaceStory, TerrainStage, surface_map_checked, surface_story};
use dst_worldgen::{MapFields, MapView};
use futures::{FutureExt, StreamExt, future::BoxFuture, stream::FuturesUnordered};
pub use tokio_util::sync::CancellationToken;

use crate::{
    model,
    worldgen::{self, NativeGeneration, NativeJob, SharedSource},
};

type Job<T> = BoxFuture<'static, (usize, Result<T>)>;

pub struct GenerationBatch<T> {
    jobs: NonZeroUsize,
    inputs: Option<Box<dyn Iterator<Item = Job<T>> + Send>>,
    running: FuturesUnordered<Job<T>>,
    cleanup: Option<model::Error>,
    cancellation: CancellationToken,
}

pub fn generate_many(
    jobs: NonZeroUsize,
    inputs: impl IntoIterator<Item = NativeJob, IntoIter: Send + 'static>,
    fields: MapFields,
) -> GenerationBatch<NativeGeneration> {
    try_generate_many(jobs, inputs.into_iter().map(Ok), fields)
}

/// Accept lazily decoded inputs and report invalid entries with their input index.
pub fn try_generate_many(
    jobs: NonZeroUsize,
    inputs: impl IntoIterator<Item = Result<NativeJob>, IntoIter: Send + 'static>,
    fields: MapFields,
) -> GenerationBatch<NativeGeneration> {
    let mut group: Option<InputGroup> = None;
    let inputs = inputs.into_iter().map(move |item| -> Result<_> {
        let job = item?;
        let current = match &mut group {
            Some(g) if g.source == job.source && g.install == job.install => g,
            _ => group.insert(InputGroup {
                source: job.source.clone(),
                install: job.install.clone(),
                frozen: Arc::default(),
            }),
        };
        Ok((job, current.frozen.clone()))
    });
    GenerationBatch::new(jobs, inputs, move |item, cancel| {
        let fields = fields.clone();
        async move {
            let (job, frozen) = item?;
            worldgen::run(job, fields, cancel, frozen).await
        }
    })
}

// Adjacent inputs normally vary only in seed. Older groups live only while their workers need them.
struct InputGroup {
    source: PathBuf,
    install: PathBuf,
    frozen: Arc<SharedSource>,
}

pub fn try_surface_stories(
    jobs: NonZeroUsize,
    seeds: impl IntoIterator<Item = Result<u32>, IntoIter: Send + 'static>,
) -> GenerationBatch<SurfaceStory> {
    cpu_batch(jobs, seeds, || {
        Ok(|seed, _: &CancellationToken| surface_story(seed))
    })
}

pub fn try_surface_terrains(
    jobs: NonZeroUsize,
    seeds: impl IntoIterator<Item = Result<u32>, IntoIter: Send + 'static>,
    stage: TerrainStage,
    fields: MapFields,
) -> GenerationBatch<MapView> {
    cpu_batch(jobs, seeds, move || {
        Ok(move |seed, cancel: &CancellationToken| {
            surface_map_checked(seed, stage, &fields, || check(cancel))
        })
    })
}

/// Resolve a batch's gameplay configuration on its first CPU worker.
pub fn try_surface_worlds(
    jobs: NonZeroUsize,
    seeds: impl IntoIterator<Item = Result<u32>, IntoIter: Send + 'static>,
    source: Option<PathBuf>,
    fields: MapFields,
) -> GenerationBatch<worldgen::VanillaShardMap> {
    cpu_batch(jobs, seeds, move || {
        let source = source
            .as_deref()
            .map(worldgen::read_vanilla_room)
            .transpose()?;
        Ok(move |seed, cancel: &CancellationToken| {
            worldgen::generate_surface(
                seed,
                source.as_ref(),
                &fields,
                None,
                worldgen::GenerationOutput {
                    cancel: Some(cancel),
                    ..Default::default()
                },
            )
        })
    })
}

/// Generate rooms and their shards on the same CPU pool, reading settings once per batch.
pub fn try_vanilla_rooms(
    jobs: NonZeroUsize,
    seeds: impl IntoIterator<Item = Result<BTreeMap<String, u32>>, IntoIter: Send + 'static>,
    prepare: impl FnOnce() -> Result<worldgen::VanillaRoom> + Send + UnwindSafe + 'static,
    fields: MapFields,
) -> GenerationBatch<worldgen::VanillaGeneration> {
    cpu_batch(jobs, seeds, move || {
        let source = prepare()?;
        Ok(move |seeds, cancel: &CancellationToken| {
            worldgen::generate_vanilla(
                &source,
                &seeds,
                &fields,
                worldgen::GenerationOutput {
                    cancel: Some(cancel),
                    ..Default::default()
                },
            )
        })
    })
}

fn check(cancel: &CancellationToken) -> Result<()> {
    anyhow::ensure!(!cancel.is_cancelled(), "world generation cancelled");
    Ok(())
}

fn cpu_batch<S, T, F>(
    jobs: NonZeroUsize,
    inputs: impl IntoIterator<Item = Result<S>, IntoIter: Send + 'static>,
    initialize: impl FnOnce() -> Result<F> + Send + UnwindSafe + 'static,
) -> GenerationBatch<T>
where
    S: Send + UnwindSafe + 'static,
    T: Send + 'static,
    F: Fn(S, &CancellationToken) -> Result<T> + Send + Sync + RefUnwindSafe + UnwindSafe + 'static,
{
    // Empty batches and input errors need no CPU workers.
    let pool = Arc::new(LazyLock::new(move || {
        rayon::ThreadPoolBuilder::new()
            .num_threads(jobs.get())
            .build()
            .map_err(Arc::new)
    }));
    let generator = Arc::new(LazyLock::new(move || initialize().map_err(Arc::new)));
    GenerationBatch::new(jobs, inputs.into_iter(), move |input, cancel| {
        let pool = pool.clone();
        let generator = generator.clone();
        async move {
            let input = input?;
            check(&cancel)?;
            let pool = pool.as_ref().as_ref().map_err(Arc::clone)?;
            let (send, receive) = tokio::sync::oneshot::channel();
            pool.spawn(move || {
                let result = std::panic::catch_unwind(|| {
                    check(&cancel)?;
                    let generate = generator
                        .as_ref()
                        .as_ref()
                        .map_err(|error| anyhow!(error.clone()))?;
                    generate(input, &cancel)
                })
                .map_err(|_| anyhow!("world generator panicked"))
                .flatten();
                let _ = send.send(result);
            });
            receive.await.context("seed generation worker stopped")?
        }
    })
}

impl<T> GenerationBatch<T> {
    fn new<I, F, Fut>(jobs: NonZeroUsize, inputs: I, work: F) -> Self
    where
        I: Iterator + Send + 'static,
        I::Item: Send + 'static,
        F: Fn(I::Item, CancellationToken) -> Fut + Send + 'static,
        Fut: Future<Output = Result<T>> + Send + 'static,
        T: Send + 'static,
    {
        let cancellation = CancellationToken::new();
        let parent = cancellation.clone();
        let inputs = inputs.enumerate().map(move |(index, input)| {
            let task = tokio::spawn(work(input, parent.child_token()));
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
        Self::new(
            NonZeroUsize::MIN,
            std::iter::once(work),
            |work, cancel| async move {
                tokio::task::spawn_blocking(move || {
                    check(&cancel)?;
                    work(cancel)
                })
                .await
                .context("join world generator")?
            },
        )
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
        let (index, result) = self.next().await?;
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
    async fn invalid_inputs_keep_their_errors_even_when_batch_setup_fails() {
        let room = || Ok(BTreeMap::from([("forest".into(), 12_346)]));
        let mut batch = try_vanilla_rooms(
            NonZeroUsize::MIN,
            [Err(anyhow!("bad seed")), room(), room()],
            || anyhow::bail!("missing settings"),
            MapFields::default(),
        );
        for (index, error) in ["bad seed", "missing settings", "missing settings"]
            .into_iter()
            .enumerate()
        {
            let (i, item) = batch.next().await.unwrap();
            assert_eq!(i, index);
            assert_eq!(item.err().unwrap().to_string(), error);
        }
        assert!(batch.next().await.is_none());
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
