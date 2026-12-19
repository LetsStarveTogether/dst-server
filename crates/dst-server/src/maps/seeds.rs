//! Inspect the first attempt for a seed. Retries continue from the same random stream.
use std::{num::NonZeroUsize, sync::Arc};

use dst_worldgen::vanilla;
pub use vanilla::{
    LayoutSelection, PrefabSwaps, StartingVariety, TaskLayouts, TaskSelection, TaskSet,
    TerrainStage,
};

use super::{Location, MapFields, MapView, RawMapView, SearchBatch};
use crate::{Error, Result, worldgen_batch};

#[derive(Debug, Default, Clone, Copy)]
pub struct SelectionOptions {
    pub task_set: TaskSet,
    pub starting_variety: StartingVariety,
}

pub fn choose_tasks(seed: u32) -> Result<TaskSelection> {
    choose_tasks_with(seed, SelectionOptions::default())
}

pub fn choose_tasks_with(seed: u32, options: SelectionOptions) -> Result<TaskSelection> {
    Ok(vanilla::choose_tasks(
        seed,
        options.task_set,
        options.starting_variety,
    )?)
}

pub fn choose_layouts(seed: u32) -> Result<LayoutSelection> {
    choose_layouts_with(seed, SelectionOptions::default())
}

pub fn choose_layouts_with(seed: u32, options: SelectionOptions) -> Result<LayoutSelection> {
    Ok(vanilla::choose_layouts(
        seed,
        options.task_set,
        options.starting_variety,
    )?)
}

#[derive(Clone, Debug, Default)]
pub struct PreviewOptions {
    pub location: Location,
    pub stage: TerrainStage,
    pub fields: MapFields,
}

pub fn preview(seed: u32) -> Result<MapView> {
    preview_with(seed, PreviewOptions::default())
}

pub fn preview_with(seed: u32, options: PreviewOptions) -> Result<MapView> {
    Ok(options.project(seed, || Ok(()))?.into())
}

impl PreviewOptions {
    pub(crate) fn project(
        &self,
        seed: u32,
        check: impl Fn() -> anyhow::Result<()>,
    ) -> anyhow::Result<RawMapView> {
        match self.location {
            Location::Surface => {
                vanilla::surface_map_checked(seed, self.stage, &self.fields, check)
            }
            Location::Cave => vanilla::cave_map_checked(seed, self.stage, &self.fields, check),
        }
    }
}

type Predicate = dyn Fn(&LayoutSelection) -> anyhow::Result<bool> + Send + Sync;

/// Conditions on the level selected once per seed, before any terrain attempts.
#[derive(Clone, Default)]
pub struct SeedFilter {
    pub tasks: Vec<String>,
    /// Repeated names require that many assignments across the selected tasks.
    pub assigned_layouts: Vec<String>,
    pub grass: Option<String>,
    pub twigs: Option<String>,
    pub berries: Option<String>,
    #[doc(hidden)]
    pub predicate: Option<Arc<Predicate>>,
}

pub(crate) fn contains_layouts(required: &[String], count: impl Fn(&str) -> usize) -> bool {
    required.iter().enumerate().all(|(i, name)| {
        required[..i].contains(name)
            || count(name) >= required[i..].iter().filter(|&other| other == name).count()
    })
}

impl SeedFilter {
    pub fn task(mut self, id: impl Into<String>) -> Self {
        self.tasks.push(id.into());
        self
    }

    pub fn assigned(mut self, name: impl Into<String>) -> Self {
        self.assigned_layouts.push(name.into());
        self
    }

    pub fn grass(mut self, value: impl Into<String>) -> Self {
        self.grass = Some(value.into());
        self
    }

    pub fn twigs(mut self, value: impl Into<String>) -> Self {
        self.twigs = Some(value.into());
        self
    }

    pub fn berries(mut self, value: impl Into<String>) -> Self {
        self.berries = Some(value.into());
        self
    }

    pub fn accept(
        mut self,
        check: impl Fn(&LayoutSelection) -> Result<bool> + Send + Sync + 'static,
    ) -> Self {
        self.predicate = Some(Arc::new(move |level| Ok(check(level)?)));
        self
    }

    pub fn validate(&self) -> Result<()> {
        for (name, choice, variants) in [
            ("grass", self.grass.as_deref(), PrefabSwaps::GRASS),
            ("twigs", self.twigs.as_deref(), PrefabSwaps::TWIGS),
            ("berries", self.berries.as_deref(), PrefabSwaps::BERRIES),
        ] {
            if let Some(value) = choice
                && !variants.contains(&value)
            {
                return Err(Error::invalid(
                    name,
                    format!("unknown {name} variant {value:?}, expected {variants:?}"),
                ));
            }
        }
        Ok(())
    }

    pub(crate) fn matches_tasks(&self, level: &TaskSelection) -> anyhow::Result<bool> {
        self.validate()?;
        let swaps = &level.prefab_swaps;
        Ok(self.grass.as_deref().is_none_or(|v| v == swaps.grass)
            && self.twigs.as_deref().is_none_or(|v| v == swaps.twigs)
            && self.berries.as_deref().is_none_or(|v| v == swaps.berries)
            && self
                .tasks
                .iter()
                .all(|id| level.tasks.contains(&id.as_str())))
    }

    pub(crate) fn matches_layouts(&self, level: &LayoutSelection) -> anyhow::Result<bool> {
        if !contains_layouts(&self.assigned_layouts, |name| level.count_layout(name)) {
            return Ok(false);
        }
        self.predicate
            .as_ref()
            .map_or(Ok(true), |check| check(level))
    }
}

#[derive(Clone)]
pub struct SearchOptions {
    pub task_set: TaskSet,
    pub starting_variety: StartingVariety,
    pub seed_filter: SeedFilter,
    pub concurrency: NonZeroUsize,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            task_set: TaskSet::default(),
            starting_variety: StartingVariety::default(),
            seed_filter: SeedFilter::default(),
            concurrency: super::default_search_concurrency(),
        }
    }
}

impl SearchOptions {
    pub fn matches(&self, seed: u32) -> Result<bool> {
        Ok(self.check(seed)?)
    }

    pub(crate) fn check(&self, seed: u32) -> anyhow::Result<bool> {
        let filter = &self.seed_filter;
        if filter.assigned_layouts.is_empty() && filter.predicate.is_none() {
            if filter.tasks.is_empty()
                && filter.grass.is_none()
                && filter.twigs.is_none()
                && filter.berries.is_none()
            {
                return Ok(true);
            }
            return filter.matches_tasks(&vanilla::choose_tasks(
                seed,
                self.task_set,
                self.starting_variety,
            )?);
        }
        let level =
            vanilla::choose_layouts_if(seed, self.task_set, self.starting_variety, |tasks| {
                filter.matches_tasks(tasks)
            })?;
        level.map_or(Ok(false), |level| filter.matches_layouts(&level))
    }
}

/// Filter seeds using the default surface settings, without generating terrain.
pub fn search(
    seeds: impl IntoIterator<Item = u32, IntoIter: Send + 'static>,
    seed_filter: SeedFilter,
) -> SearchBatch<u32> {
    search_with(
        seeds,
        SearchOptions {
            seed_filter,
            ..Default::default()
        },
    )
}

pub fn search_with(
    seeds: impl IntoIterator<Item = u32, IntoIter: Send + 'static>,
    options: SearchOptions,
) -> SearchBatch<u32> {
    SearchBatch(worldgen_batch::try_search_seeds(
        seeds.into_iter().map(Ok),
        options,
    ))
}

#[cfg(test)]
#[tokio::test]
async fn ranking_keeps_the_first_tie_and_propagates_errors() -> Result<()> {
    let limit = NonZeroUsize::new(2).unwrap();
    let hits = search([3, 2, 1, 2], SeedFilter::default())
        .best(limit, |seed| f64::from(*seed))
        .await?;
    assert_eq!(hits, [(2, 1), (1, 2)]);
    let invalid = search([3], SeedFilter::default())
        .best(limit, |_| f64::NAN)
        .await;
    assert!(invalid.is_err());
    let error = Error::invalid("seed", "rejected")
        .with_details(serde_json::json!({"exhaustion_by_shard": {}}));
    let expected = error.clone();
    let filter = SeedFilter::default().accept(move |_| Err(error.clone()));
    assert_eq!(search([3], filter).best(limit, |_| 0.).await, Err(expected));
    Ok(())
}
