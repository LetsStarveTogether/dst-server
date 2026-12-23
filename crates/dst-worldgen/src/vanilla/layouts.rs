use anyhow::{Result, ensure};
use serde::Serialize;

use super::layout_rules::{self, BOONS, POINTS_OF_INTEREST, PROTECTED, Pool, RANDOM, TRAPS};
use super::table::LuaTable;
use super::{PrefabSwaps, StartingVariety, TaskSelection, TaskSet, WorldRng, select_tasks};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LayoutSelection {
    pub seed: u32,
    pub prefab_swaps: PrefabSwaps,
    pub tasks: Vec<TaskLayouts>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TaskLayouts {
    pub id: &'static str,
    /// Layouts drawn from the level's required and random lists.
    pub random_set_pieces: Vec<&'static str>,
    /// Layouts assigned by the task set, traps, points of interest and boons.
    pub set_pieces: Vec<&'static str>,
}

impl TaskLayouts {
    pub fn has_layout(&self, name: &str) -> bool {
        self.set_pieces.contains(&name) || self.random_set_pieces.contains(&name)
    }

    pub fn count_layout(&self, name: &str) -> usize {
        self.set_pieces
            .iter()
            .chain(&self.random_set_pieces)
            .filter(|&&piece| piece == name)
            .count()
    }
}

impl LayoutSelection {
    pub fn has_task(&self, id: &str) -> bool {
        self.tasks.iter().any(|task| task.id == id)
    }

    /// Assignment precedes placement and does not guarantee that the layout fits.
    pub fn has_layout(&self, name: &str) -> bool {
        self.tasks.iter().any(|task| task.has_layout(name))
    }

    pub fn count_layout(&self, name: &str) -> usize {
        self.tasks.iter().map(|task| task.count_layout(name)).sum()
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Area {
    Any,
    Rare,
    Tile(u16),
}

struct Piece {
    count: usize,
    candidates: Vec<usize>,
}

/// Assign layouts to the tasks of a standard survival surface or cave with default layout settings.
/// Terrain coordinates and the contents of these layouts are determined by later stages.
pub fn choose_layouts(
    seed: u32,
    task_set: TaskSet,
    variety: StartingVariety,
) -> Result<LayoutSelection> {
    let mut rng = WorldRng::for_world(seed);
    select_layouts(seed, task_set, variety, &mut rng)
}

/// Skip layout draws for rejected tasks, continuing the same random stream on a match.
pub fn choose_layouts_if(
    seed: u32,
    task_set: TaskSet,
    variety: StartingVariety,
    accept: impl FnOnce(&TaskSelection) -> Result<bool>,
) -> Result<Option<LayoutSelection>> {
    let mut rng = WorldRng::for_world(seed);
    let tasks = select_tasks(seed, task_set, variety, &mut rng)?;
    accept(&tasks)?
        .then(|| assign_layouts(tasks, task_set, &mut rng))
        .transpose()
}

pub(super) fn select_layouts(
    seed: u32,
    task_set: TaskSet,
    variety: StartingVariety,
    rng: &mut WorldRng,
) -> Result<LayoutSelection> {
    let selection = select_tasks(seed, task_set, variety, rng)?;
    assign_layouts(selection, task_set, rng)
}

pub(super) fn assign_layouts(
    selection: TaskSelection,
    task_set: TaskSet,
    rng: &mut WorldRng,
) -> Result<LayoutSelection> {
    let mut tasks: Vec<_> = selection
        .tasks
        .into_iter()
        .map(|id| TaskLayouts {
            id,
            random_set_pieces: Vec::new(),
            set_pieces: Vec::new(),
        })
        .collect();
    let open_tasks: Vec<_> = tasks
        .iter()
        .enumerate()
        .filter_map(|(index, task)| layout_rules::background(task.id).map(|tile| (index, tile)))
        .collect();
    let mut pieces = LuaTable::new();
    for &(name, count, allowed) in layout_rules::fixed(task_set) {
        let candidates = allowed
            .iter()
            .filter_map(|&id| tasks.iter().position(|task| task.id == id))
            .collect();
        pieces.insert_new(name, Piece { count, candidates });
    }
    for pool in [TRAPS, POINTS_OF_INTEREST, PROTECTED] {
        add_from_pool(rng, pool, &open_tasks, &mut pieces);
    }
    let boons = 3 + rng.offset(6);
    for _ in 0..boons {
        add_from_pool(rng, BOONS, &open_tasks, &mut pieces);
    }
    if task_set != TaskSet::Cave {
        let mut random = layout_rules::REQUIRED.to_vec();
        for _ in 0..layout_rules::RANDOM_COUNT {
            random.extend(rng.pick(RANDOM));
        }
        for name in random {
            let (index, _) = open_tasks[rng.index(open_tasks.len())?];
            tasks[index].random_set_pieces.push(name);
        }
    }
    for (name, mut piece) in pieces.entries() {
        ensure!(!piece.candidates.is_empty(), "no task accepts {name}");
        for _ in 0..piece.count.min(piece.candidates.len()) {
            let index = piece.candidates.remove(rng.index(piece.candidates.len())?);
            tasks[index].set_pieces.push(name);
        }
    }
    Ok(LayoutSelection {
        seed: selection.seed,
        prefab_swaps: selection.prefab_swaps,
        tasks,
    })
}

fn add_from_pool(
    rng: &mut WorldRng,
    pool: Pool,
    tasks: &[(usize, u16)],
    pieces: &mut LuaTable<&'static str, Piece>,
) {
    let first = rng.offset(pool.len());
    let mut entry = pool.get(first);
    if entry.is_none_or(|&(area, layouts)| {
        (area == Area::Rare && rng.unit() < 0.98) || layouts.is_empty()
    }) {
        // table.remove ignores an out-of-range first draw, leaving the full pool for the retry.
        let pick = rng.offset(pool.len() - usize::from(entry.is_some()));
        entry = pool.get(pick + usize::from(pick >= first));
    }
    let Some(&(area, layouts)) = entry.filter(|(_, layouts)| !layouts.is_empty()) else {
        return;
    };
    let name = layouts[rng.pairs_index(layouts.len())];
    let candidates: Vec<_> = tasks
        .iter()
        .filter_map(|&(index, tile)| {
            (matches!(area, Area::Any | Area::Rare) || area == Area::Tile(tile)).then_some(index)
        })
        .collect();
    if !candidates.is_empty() {
        if let Some(piece) = pieces.get_mut(name) {
            piece.count += 1;
            piece.candidates = candidates;
        } else {
            pieces.insert_new(
                name,
                Piece {
                    count: 1,
                    candidates,
                },
            );
        }
    }
}
