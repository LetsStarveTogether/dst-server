//! Bounded, completion-ordered world generation.

use std::{
    collections::BTreeMap,
    num::NonZeroUsize,
    panic::{RefUnwindSafe, UnwindSafe},
    path::PathBuf,
    sync::{Arc, LazyLock},
};

use anyhow::{Context, Result, anyhow};
use dst_worldgen::vanilla::{SurfaceStory, TerrainStage, surface_map, surface_story};
use dst_worldgen::{MapFields, MapView};
use futures::{
    StreamExt,
    stream::{self, BoxStream},
};
use tokio::sync::OnceCell;
pub use tokio_util::sync::CancellationToken;

use crate::worldgen::{
    FrozenSource, NativeGeneration, NativeJob, generate_prepared, prepare_source,
};

pub struct GenerationBatch<T> {
    results: Option<BoxStream<'static, (usize, Result<T>)>>,
    cancellation: CancellationToken,
}

pub type NativeBatch = GenerationBatch<NativeGeneration>;
pub type StoryBatch = GenerationBatch<SurfaceStory>;
pub type TerrainBatch = GenerationBatch<MapView>;

pub fn generate_many<I>(jobs: NonZeroUsize, inputs: I, fields: MapFields) -> NativeBatch
where
    I: IntoIterator<Item = NativeJob>,
    I::IntoIter: Send + 'static,
{
    try_generate_many(jobs, inputs.into_iter().map(Ok), fields)
}

/// Accept lazily decoded inputs and report invalid entries with their input index.
pub fn try_generate_many<I>(jobs: NonZeroUsize, inputs: I, fields: MapFields) -> NativeBatch
where
    I: IntoIterator<Item = Result<NativeJob>>,
    I::IntoIter: Send + 'static,
{
    let cancellation = CancellationToken::new();
    let mut group: Option<InputGroup> = None;
    let inputs = inputs.into_iter().map(move |item| -> Result<_> {
        let job = item?;
        if group
            .as_ref()
            .is_none_or(|g| g.source != job.source || g.install != job.install)
        {
            group = Some(InputGroup {
                source: job.source.clone(),
                install: job.install.clone(),
                frozen: Arc::default(),
            });
        }
        Ok((job, group.as_ref().unwrap().frozen.clone()))
    });
    let results = run_batch(jobs, inputs, cancellation.clone(), move |item, cancel| {
        let fields = fields.clone();
        async move {
            let (mut job, frozen) = item?;
            let started = tokio::time::Instant::now();
            let source = frozen
                .get_or_try_init(|| prepare_source(&job, cancel.clone()))
                .await?;
            job.timeout = job
                .timeout
                .checked_sub(started.elapsed())
                .context("native generation timed out preparing inputs")?;
            generate_prepared(&job, fields, cancel, source.clone()).await
        }
    });
    NativeBatch {
        results: Some(results),
        cancellation,
    }
}

// Adjacent inputs normally vary only in seed. Older groups live only while their workers need them.
struct InputGroup {
    source: PathBuf,
    install: PathBuf,
    frozen: Arc<OnceCell<Arc<FrozenSource>>>,
}

pub fn surface_stories<I>(jobs: NonZeroUsize, seeds: I) -> Result<StoryBatch>
where
    I: IntoIterator<Item = u32>,
    I::IntoIter: Send + 'static,
{
    try_surface_stories(jobs, seeds.into_iter().map(Ok))
}

pub fn try_surface_stories<I>(jobs: NonZeroUsize, seeds: I) -> Result<StoryBatch>
where
    I: IntoIterator<Item = Result<u32>>,
    I::IntoIter: Send + 'static,
{
    cpu_batch(jobs, seeds, || {
        Ok(|seed, _: &CancellationToken| surface_story(seed))
    })
}

pub fn surface_terrains<I>(
    jobs: NonZeroUsize,
    seeds: I,
    stage: TerrainStage,
    fields: MapFields,
) -> Result<TerrainBatch>
where
    I: IntoIterator<Item = u32>,
    I::IntoIter: Send + 'static,
{
    try_surface_terrains(jobs, seeds.into_iter().map(Ok), stage, fields)
}

pub fn try_surface_terrains<I>(
    jobs: NonZeroUsize,
    seeds: I,
    stage: TerrainStage,
    fields: MapFields,
) -> Result<TerrainBatch>
where
    I: IntoIterator<Item = Result<u32>>,
    I::IntoIter: Send + 'static,
{
    cpu_batch(jobs, seeds, move || {
        Ok(move |seed, _: &CancellationToken| surface_map(seed, stage, &fields))
    })
}

/// Resolve a batch's gameplay configuration on its first CPU worker.
pub fn try_surface_worlds<I>(
    jobs: NonZeroUsize,
    seeds: I,
    source: Option<PathBuf>,
    fields: MapFields,
) -> Result<GenerationBatch<crate::worldgen::VanillaShardMap>>
where
    I: IntoIterator<Item = Result<u32>>,
    I::IntoIter: Send + 'static,
{
    cpu_batch(jobs, seeds, move || {
        let source = source
            .as_deref()
            .map(crate::worldgen::read_vanilla_surface)
            .transpose()?;
        Ok(move |seed, cancel: &CancellationToken| {
            crate::worldgen::generate_surface(
                seed,
                source.as_ref(),
                &fields,
                None,
                crate::worldgen::GenerationOutput {
                    cancel: Some(cancel),
                    ..Default::default()
                },
            )
        })
    })
}

/// Generate rooms and their shards on the same CPU pool, reading settings once per batch.
pub fn try_vanilla_rooms<I>(
    jobs: NonZeroUsize,
    seeds: I,
    prepare: impl FnOnce() -> Result<crate::worldgen::VanillaRoom> + Send + UnwindSafe + 'static,
    fields: MapFields,
) -> Result<GenerationBatch<crate::worldgen::VanillaGeneration>>
where
    I: IntoIterator<Item = Result<BTreeMap<String, u32>>>,
    I::IntoIter: Send + 'static,
{
    cpu_batch(jobs, seeds, move || {
        let source = prepare()?;
        Ok(move |seeds, cancel: &CancellationToken| {
            crate::worldgen::generate_vanilla(
                &source,
                &seeds,
                &fields,
                crate::worldgen::GenerationOutput {
                    cancel: Some(cancel),
                    ..Default::default()
                },
            )
        })
    })
}

fn cpu_batch<I, S, T, F>(
    jobs: NonZeroUsize,
    inputs: I,
    initialize: impl FnOnce() -> Result<F> + Send + UnwindSafe + 'static,
) -> Result<GenerationBatch<T>>
where
    I: IntoIterator<Item = Result<S>>,
    I::IntoIter: Send + 'static,
    S: Send + UnwindSafe + 'static,
    T: Send + 'static,
    F: Fn(S, &CancellationToken) -> Result<T> + Send + Sync + RefUnwindSafe + UnwindSafe + 'static,
{
    let pool = Arc::new(
        rayon::ThreadPoolBuilder::new()
            .num_threads(jobs.get())
            .build()?,
    );
    let generator = Arc::new(LazyLock::new(move || {
        initialize().map_err(|error| format!("{error:#}"))
    }));
    let cancellation = CancellationToken::new();
    let results = run_batch(
        jobs,
        inputs.into_iter(),
        cancellation.clone(),
        move |input, cancel| {
            let pool = pool.clone();
            let generator = generator.clone();
            async move {
                let input = input?;
                let (send, receive) = tokio::sync::oneshot::channel();
                pool.spawn(move || {
                    let result = std::panic::catch_unwind(|| {
                        anyhow::ensure!(!cancel.is_cancelled(), "seed generation cancelled");
                        let generate = generator
                            .as_ref()
                            .as_ref()
                            .map_err(|message| anyhow!(message.clone()))?;
                        generate(input, &cancel)
                    })
                    .map_err(|_| anyhow!("world generator panicked"))
                    .and_then(|result| result);
                    let _ = send.send(result);
                });
                receive.await.context("seed generation worker stopped")?
            }
        },
    );
    Ok(GenerationBatch {
        results: Some(results),
        cancellation,
    })
}

impl<T> GenerationBatch<T> {
    /// Run one host generator on the blocking pool and wait for it when the caller closes the batch.
    pub fn single(work: impl FnOnce(CancellationToken) -> Result<T> + Send + 'static) -> Self
    where
        T: Send + 'static,
    {
        let cancellation = CancellationToken::new();
        let results = run_batch(
            NonZeroUsize::MIN,
            std::iter::once(work),
            cancellation.clone(),
            |work, cancel| async move {
                tokio::task::spawn_blocking(move || {
                    anyhow::ensure!(!cancel.is_cancelled(), "world generation cancelled");
                    work(cancel)
                })
                .await
                .context("join world generator")?
            },
        );
        Self {
            results: Some(results),
            cancellation,
        }
    }

    pub async fn next(&mut self) -> Option<(usize, Result<T>)> {
        let item = self.results.as_mut()?.next().await;
        if item.is_none() {
            self.results = None;
        }
        item
    }

    pub fn cancellation_token(&self) -> CancellationToken {
        self.cancellation.clone()
    }

    /// Stop admission and wait for active jobs, including their shutdown.
    pub async fn close(&mut self) {
        self.cancellation.cancel();
        while self.next().await.is_some() {}
    }
}

impl<T> Drop for GenerationBatch<T> {
    fn drop(&mut self) {
        self.cancellation.cancel();
    }
}

fn run_batch<I, F, Fut, T>(
    jobs: NonZeroUsize,
    inputs: I,
    cancellation: CancellationToken,
    work: F,
) -> BoxStream<'static, (usize, Result<T>)>
where
    I: Iterator + Send + 'static,
    I::Item: Send + 'static,
    F: Fn(I::Item, CancellationToken) -> Fut + Send + 'static,
    Fut: Future<Output = Result<T>> + Send + 'static,
    T: Send + 'static,
{
    let mut inputs = inputs.enumerate();
    let admission = cancellation.clone();
    let admitted = std::iter::from_fn(move || {
        if admission.is_cancelled() {
            None
        } else {
            inputs.next()
        }
    });
    stream::iter(admitted)
        .map(move |(index, input)| {
            let task = tokio::spawn(work(input, cancellation.child_token()));
            async move {
                (
                    index,
                    task.await
                        .context("join generation task")
                        .and_then(|result| result),
                )
            }
        })
        .buffer_unordered(jobs.get())
        .boxed()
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
            let cancel = CancellationToken::new();
            let results = run_batch(
                NonZeroUsize::new(2).unwrap(),
                pending,
                cancel.clone(),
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
            let mut batch = GenerationBatch {
                results: Some(results),
                cancellation: cancel,
            };
            let (index, fast) = batch.next().await.unwrap();
            assert_eq!(index, 1);
            fast.unwrap();
            tokio::task::yield_now().await;
            assert_eq!(admitted.load(Ordering::SeqCst), 2);
            batch.close().await;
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
