//! Search one stock shard at a time, selecting results from successful generations.
use std::num::NonZeroUsize;

use super::{GenerateSource, GeneratedShard, Location, MapFields, MapView, SeedFilter};
use crate::{Error, Result, worldgen_batch};

/// Budget shared by all stages of a seed or map search.
pub fn default_search_concurrency() -> NonZeroUsize {
    std::thread::available_parallelism().unwrap_or(NonZeroUsize::MIN)
}

#[derive(Clone)]
pub struct SearchOptions {
    pub source: Option<GenerateSource>,
    pub location: Location,
    pub seed_filter: SeedFilter,
    /// Ground layouts that must have fit in the successful generation attempt.
    pub placed_layouts: Vec<String>,
    pub fields: MapFields,
    pub concurrency: NonZeroUsize,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            source: None,
            location: Location::Surface,
            seed_filter: SeedFilter::default(),
            placed_layouts: Vec::new(),
            fields: MapFields::default(),
            concurrency: default_search_concurrency(),
        }
    }
}

pub struct SearchBatch<T>(pub(super) worldgen_batch::GenerationBatch<Option<T>>);

impl<T> SearchBatch<T> {
    /// Return each match or failure with its original input index.
    pub async fn next(&mut self) -> Option<(usize, Result<T>)> {
        while let Some((index, result)) = self.0.next().await {
            if let Some(result) = result.transpose() {
                return Some((index, result.map_err(Error::from)));
            }
        }
        None
    }

    /// Keep the lowest scores, breaking ties by input order. Native generation
    /// exhaustion has no candidate. Other errors stop the search.
    pub async fn best(
        mut self,
        limit: NonZeroUsize,
        key: impl Fn(&T) -> f64,
    ) -> Result<Vec<(usize, T)>> {
        let mut hits = Vec::new();
        while let Some((index, result)) = self.next().await {
            let value = match result {
                Err(error) if error.is_generation_exhausted() => continue,
                Err(error) => {
                    self.close().await?;
                    return Err(error);
                }
                Ok(value) => value,
            };
            let score = key(&value);
            if !score.is_finite() {
                self.close().await?;
                return Err(Error::invalid("score", "expected a finite score"));
            }
            let rank = (score, index);
            let pos = hits.partition_point(|(other, _)| *other < rank);
            if pos < limit.get() {
                if hits.len() == limit.get() {
                    hits.pop();
                }
                hits.insert(pos, (rank, value));
            }
        }
        Ok(hits
            .into_iter()
            .map(|((_, index), hit)| (index, hit))
            .collect())
    }

    pub async fn close(&mut self) -> Result<()> {
        self.0.close().await
    }
}

pub fn search(
    seeds: impl IntoIterator<Item = u32, IntoIter: Send + 'static>,
    accept: impl Fn(&MapView) -> Result<bool> + Send + Sync + 'static,
) -> SearchBatch<GeneratedShard> {
    search_with(seeds, SearchOptions::default(), accept)
}

pub fn search_with(
    seeds: impl IntoIterator<Item = u32, IntoIter: Send + 'static>,
    options: SearchOptions,
    accept: impl Fn(&MapView) -> Result<bool> + Send + Sync + 'static,
) -> SearchBatch<GeneratedShard> {
    select(seeds, options, move |shard| {
        Ok(accept(&shard.map)?.then_some(shard))
    })
}

/// Run the selector in the generation worker. Return `None` to skip a shard.
pub fn select<T: Send + 'static>(
    seeds: impl IntoIterator<Item = u32, IntoIter: Send + 'static>,
    options: SearchOptions,
    select: impl Fn(GeneratedShard) -> Result<Option<T>> + Send + Sync + 'static,
) -> SearchBatch<T> {
    SearchBatch(worldgen_batch::try_select_maps(
        seeds.into_iter().map(Ok),
        options,
        move |shard| Ok(select(shard)?),
    ))
}

#[cfg(test)]
#[tokio::test]
async fn select_keeps_the_score_and_its_shard() -> Result<()> {
    let hits = select([129, 973, 1086], SearchOptions::default(), |shard| {
        let portal = &shard.map.entities("multiplayer_portal")?[0];
        let moon = &shard.map.entities("moonbase")?[0];
        let distance = portal.distance_to(moon);
        Ok((distance <= 250.).then_some((distance, shard)))
    });
    let ranked = hits.best(NonZeroUsize::MIN, |(score, _)| *score).await?;
    assert_eq!(ranked.len(), 1);
    let (index, (distance, shard)) = ranked.into_iter().next().unwrap();
    assert_eq!((index, shard.requested_seed), (1, Some(973)));
    assert!(shard.map.near("multiplayer_portal", "moonbase", distance)?);
    Ok(())
}
