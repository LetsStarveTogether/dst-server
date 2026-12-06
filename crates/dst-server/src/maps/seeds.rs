//! Inspect the first attempt for a seed. Retries continue from the same random stream.
use std::num::NonZeroUsize;

use dst_worldgen::vanilla;
pub use vanilla::{
    LayoutSelection, PrefabSwaps, StartingVariety, TaskLayouts, TaskSelection, TaskSet,
    TerrainStage,
};

use super::{MapFields, MapView};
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

#[derive(Clone, Debug)]
pub struct PreviewOptions {
    pub cave: bool,
    pub stage: TerrainStage,
    pub fields: MapFields,
}

impl Default for PreviewOptions {
    fn default() -> Self {
        Self {
            cave: false,
            stage: TerrainStage::Connected,
            fields: MapFields::default(),
        }
    }
}

pub fn preview(seed: u32) -> Result<MapView> {
    preview_with(seed, PreviewOptions::default())
}

pub fn preview_with(seed: u32, options: PreviewOptions) -> Result<MapView> {
    let project = if options.cave {
        vanilla::cave_map
    } else {
        vanilla::surface_map
    };
    Ok(project(seed, options.stage, &options.fields)?.into())
}

#[derive(Clone, Debug)]
pub struct SearchOptions {
    pub task_set: TaskSet,
    pub required_tasks: Vec<String>,
    pub required_layouts: Vec<String>,
    pub concurrency: NonZeroUsize,
}

impl Default for SearchOptions {
    fn default() -> Self {
        Self {
            task_set: TaskSet::default(),
            required_tasks: Vec::new(),
            required_layouts: Vec::new(),
            concurrency: super::DEFAULT_CONCURRENCY,
        }
    }
}

impl SearchOptions {
    pub fn matches(&self, seed: u32) -> Result<bool> {
        let selection = SelectionOptions {
            task_set: self.task_set,
            ..Default::default()
        };
        if !self.required_tasks.is_empty() {
            let tasks = choose_tasks_with(seed, selection)?;
            if !self
                .required_tasks
                .iter()
                .all(|id| tasks.tasks.contains(&id.as_str()))
            {
                return Ok(false);
            }
        }
        if self.required_layouts.is_empty() {
            return Ok(true);
        }
        let layouts = choose_layouts_with(seed, selection)?;
        Ok(self.required_layouts.iter().all(|name| {
            layouts.tasks.iter().any(|task| {
                task.set_pieces.contains(&name.as_str())
                    || task.random_set_pieces.contains(&name.as_str())
            })
        }))
    }
}

pub struct SeedSearch(worldgen_batch::GenerationBatch<Option<u32>>);

impl SeedSearch {
    /// Return each matching seed or failure with its original input index.
    pub async fn next(&mut self) -> Option<(usize, Result<u32>)> {
        while let Some((index, result)) = self.0.next().await {
            if let Some(result) = result.transpose() {
                return Some((index, result.map_err(Error::from)));
            }
        }
        None
    }

    pub async fn close(&mut self) -> Result<()> {
        self.0.close().await
    }
}

pub fn search(seeds: impl IntoIterator<Item = u32, IntoIter: Send + 'static>) -> SeedSearch {
    search_with(seeds, SearchOptions::default())
}

pub fn search_with(
    seeds: impl IntoIterator<Item = u32, IntoIter: Send + 'static>,
    options: SearchOptions,
) -> SeedSearch {
    SeedSearch(worldgen_batch::try_search_seeds(
        seeds.into_iter().map(Ok),
        options,
    ))
}
