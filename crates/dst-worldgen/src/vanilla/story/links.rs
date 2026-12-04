use anyhow::{Context, Result, ensure};
use serde::Serialize;

use super::super::{WorldRng, table::LuaTable};
use super::lock_rules::{Key, Rule, rule};
use super::rooms::RoomGraph;

#[derive(Debug, Clone, Serialize)]
pub struct RegionLinks {
    pub starting_task: &'static str,
    pub entrance_node: String,
    pub final_node: String,
    /// External edges in the order supplied to WorldSim.
    pub edges: Vec<[String; 2]>,
}

/// Link a standard surface region after its tasks have been created in Lua's generation order.
pub(super) fn link_region(
    graphs: &[RoomGraph],
    next_blank: usize,
    rng: &mut WorldRng,
) -> Result<RegionLinks> {
    ensure!(!graphs.is_empty(), "region has no tasks");
    let mut task_nodes = LuaTable::new();
    let mut rules = Vec::with_capacity(graphs.len());
    for (index, graph) in graphs.iter().enumerate() {
        let rule =
            rule(graph.task).with_context(|| format!("unsupported region task {}", graph.task))?;
        rules.push(rule);
        task_nodes.insert_new(graph.task, index);
    }
    let mut unused: Vec<_> = task_nodes.entries().map(|(_, index)| index).collect();
    let starts: Vec<_> = unused
        .iter()
        .copied()
        .filter(|&index| {
            rules[index]
                .locks
                .first()
                .is_none_or(|lock| lock.is_empty())
        })
        .collect();
    // An upper-endpoint draw selects nil in Lua's start-task array and uses the fallback.
    let start = (!starts.is_empty()).then(|| (rng.unit() * starts.len() as f64) as usize);
    let first = start
        .and_then(|index| starts.get(index))
        .copied()
        .unwrap_or_else(|| unused[pairs_index(rng, unused.len())]);
    unused.retain(|&index| index != first);

    let mut edges = Vec::with_capacity(graphs.len() + 1);
    let last = if matches!(graphs[first].task, "MoonIsland_IslandShards" | "MudWorld") {
        restrict_links(graphs, &rules, first, unused, rng, &mut edges)?
    } else {
        mainland_links(graphs, &rules, first, unused, rng, &mut edges)?
    };
    let final_node = graphs[last].nodes[graphs[last].random_exit(rng)?]
        .id
        .clone();
    let entrance_node = graphs[first].nodes[graphs[first].random_entrance(rng)?]
        .id
        .clone();
    if first != last && rng.unit() < 0.5 {
        let blank = format!("LOOP_BLANK_SUB {next_blank}");
        edges.push([entrance_node.clone(), blank.clone()]);
        edges.push([final_node.clone(), blank]);
    }
    Ok(RegionLinks {
        starting_task: graphs[first].task,
        entrance_node,
        final_node,
        edges,
    })
}

fn mainland_links(
    graphs: &[RoomGraph],
    rules: &[Rule],
    first: usize,
    mut unused: Vec<usize>,
    rng: &mut WorldRng,
    edges: &mut Vec<[String; 2]>,
) -> Result<usize> {
    let mut last = first;
    let mut available = Keyring::default();
    available.grant(rules[first].grants, first);

    while !unused.is_empty() {
        let mut next = None;
        for (position, &candidate) in unused.iter().enumerate() {
            if let Some(parents) = unlocking_parents(&rules[candidate], &available, graphs) {
                ensure!(!parents.is_empty(), "unlocked task has no parent");
                let parent = parents[pairs_index(rng, parents.len())];
                next = Some((position, parent));
                break;
            }
        }
        let (position, parent) = next.unwrap_or_else(|| (pairs_index(rng, unused.len()), last));
        let child = unused.remove(position);
        edges.push(connect(graphs, parent, child, rng)?);
        available.grant(rules[child].grants, child);
        last = child;
    }
    Ok(last)
}

fn restrict_links(
    graphs: &[RoomGraph],
    rules: &[Rule],
    first: usize,
    mut unused: Vec<usize>,
    rng: &mut WorldRng,
    edges: &mut Vec<[String; 2]>,
) -> Result<usize> {
    let mut used = LuaTable::new();
    used.insert_new(graphs[first].task, first);
    let mut last = first;
    let mut turn = 0;
    while !unused.is_empty() {
        // Only parents present at the start of the batch can unlock its children.
        let mut batch = LuaTable::new();
        for &child in &unused {
            let mut parents = LuaTable::new();
            for (&name, &parent) in used.iter() {
                let grants = rules[parent].grants;
                if rules[child]
                    .locks
                    .iter()
                    .all(|lock| lock.iter().any(|key| grants.contains(key)))
                {
                    parents.insert_new(name, parent);
                }
            }
            let parents: Vec<_> = parents.entries().map(|(_, parent)| parent).collect();
            if !parents.is_empty() {
                batch.insert_new(graphs[child].task, (child, parents));
            }
        }
        if batch.iter().next().is_none() {
            let child = unused[pairs_index(rng, unused.len())];
            let parents = used.iter().map(|(_, &parent)| parent).collect();
            batch.insert_new(graphs[child].task, (child, parents));
        }
        for (name, (child, parents)) in batch.entries() {
            let position = turn % parents.len();
            turn = position + 1;
            edges.push(connect(graphs, parents[position], child, rng)?);
            unused.retain(|&index| index != child);
            used.insert_new(name, child);
            last = child;
        }
    }
    Ok(last)
}

fn connect(
    graphs: &[RoomGraph],
    parent: usize,
    child: usize,
    rng: &mut WorldRng,
) -> Result<[String; 2]> {
    let exit = graphs[parent].random_exit(rng)?;
    let entrance = match graphs[child].explicit_entrance() {
        Some(entrance) => entrance,
        None => graphs[child].random_entrance(rng)?,
    };
    Ok([
        graphs[parent].nodes[exit].id.clone(),
        graphs[child].nodes[entrance].id.clone(),
    ])
}

// GetRandomItem and GetRandomNodeFromTasks keep the last element if Lua draws exactly 1.0.
fn pairs_index(rng: &mut WorldRng, len: usize) -> usize {
    ((rng.unit() * len as f64) as usize).min(len - 1)
}

fn unlocking_parents(rule: &Rule, available: &Keyring, graphs: &[RoomGraph]) -> Option<Vec<usize>> {
    let mut parents = LuaTable::new();
    for lock in rule.locks {
        let mut opened = false;
        for grant in available
            .entries()
            .filter(|grant| lock.contains(&grant.key))
        {
            opened = true;
            for &parent in &grant.tasks {
                parents.insert(graphs[parent].task, parent);
            }
        }
        if !opened {
            return None;
        }
    }
    Some(parents.entries().map(|(_, index)| index).collect())
}

struct Grant {
    key: Key,
    tasks: Vec<usize>,
}

/// Keys are small integers. Lua iterates the dense array first, then occupied hash slots.
#[derive(Default)]
struct Keyring {
    array: Vec<Option<Grant>>,
    hash: Vec<Option<Grant>>,
}

impl Keyring {
    fn entries(&self) -> impl Iterator<Item = &Grant> {
        self.array.iter().chain(&self.hash).flatten()
    }

    fn grant(&mut self, keys: &[Key], task: usize) {
        for &key in keys {
            if let Some(entry) = self
                .array
                .iter_mut()
                .chain(&mut self.hash)
                .flatten()
                .find(|entry| entry.key == key)
            {
                entry.tasks.push(task);
            } else {
                self.insert(Grant {
                    key,
                    tasks: vec![task],
                });
            }
        }
    }

    fn insert(&mut self, entry: Grant) {
        if let Some(slot) = self.array.get_mut(usize::from(entry.key) - 1) {
            *slot = Some(entry);
            return;
        }
        if let Some(free) = self.hash.iter().rposition(Option::is_none) {
            let home = |key: Key| {
                let bits = f64::from(key).to_bits();
                (((bits >> 32) as u32).wrapping_add(bits as u32) as usize)
                    % ((self.hash.len() - 1) | 1)
            };
            let pos = home(entry.key);
            match &self.hash[pos] {
                None => self.hash[pos] = Some(entry),
                Some(old) if home(old.key) == pos => self.hash[free] = Some(entry),
                Some(_) => self.hash[free] = self.hash[pos].replace(entry),
            }
            return;
        }

        let keys: Vec<_> = self
            .entries()
            .map(|entry| usize::from(entry.key))
            .chain([usize::from(entry.key)])
            .collect();
        let array_len = (0..usize::BITS)
            .map(|shift| 1usize << shift)
            .take_while(|&size| size < keys.len() * 2)
            .filter(|&size| keys.iter().filter(|&&key| key <= size).count() * 2 > size)
            .last()
            .unwrap_or(0);
        let hash_count = keys.iter().filter(|&&key| key > array_len).count();
        let old_hash = std::mem::take(&mut self.hash);
        self.array.resize_with(array_len, || None);
        if hash_count > 0 {
            self.hash
                .resize_with(hash_count.next_power_of_two(), || None);
        }
        for old in old_hash.into_iter().rev().flatten() {
            self.insert(old);
        }
        self.insert(entry);
    }
}
