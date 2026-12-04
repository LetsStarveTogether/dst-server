//! Landmass membership and the room adjacency recorded by GetEncodedMap.
use anyhow::{Result, ensure};

use super::{
    SiteCell,
    frame::TerrainSite,
    islands::{distance, related, room_links},
};

struct Neighbor {
    site: usize,
    same_landmass: bool,
}

pub(in crate::vanilla) struct Landmasses {
    groups: Vec<usize>,
    neighbors: Vec<Vec<Neighbor>>,
    order: Vec<usize>,
}

impl Landmasses {
    pub(in crate::vanilla) fn new(
        sites: &[TerrainSite<'_>],
        cells: &[SiteCell<'_>],
        story_links: &[[usize; 2]],
        join_islands: bool,
    ) -> Self {
        debug_assert_eq!(sites.len(), cells.len());
        let links = room_links(sites, story_links);
        let mut neighbors: Vec<Vec<Neighbor>> = (0..sites.len()).map(|_| Vec::new()).collect();
        let mut sweep: Vec<_> = (0..sites.len())
            .filter(|&i| !matches!(sites[i].kind, 1 | 3) && !cells[i].edges.is_empty())
            .collect();
        sweep.sort_unstable_by_key(|&i| sites[i].position.map(|v| v as i32));

        for &a in &sweep {
            for edge in &cells[a].edges {
                let Some(b) = edge.neighbor else { continue };
                let direct = links[a].contains(&b);
                if matches!(sites[b].kind, 1 | 3) || (!direct && matches!(sites[b].kind, 5..=7)) {
                    continue;
                }
                let related = related(a, b, sites, &links);
                let [first, .., last] = &cells[a].polygon[edge.vertices.clone()] else {
                    continue;
                };
                if related
                    || (distance(*first, *last) >= 4.0
                        && distance(sites[a].position, sites[b].position) <= 40.0)
                {
                    neighbors[a].push(Neighbor {
                        site: b,
                        same_landmass: direct || related,
                    });
                }
            }
        }

        let mut islands = Vec::<Vec<usize>>::new();
        // Blank sites share the game's null landmass.
        let mut groups = vec![usize::MAX; sites.len()];
        let mut stack = Vec::new();
        for root in sweep {
            if groups[root] != usize::MAX {
                continue;
            }
            let mut rooms = Vec::new();
            stack.push(root);
            while let Some(site) = stack.pop() {
                if groups[site] != usize::MAX {
                    continue;
                }
                groups[site] = islands.len();
                rooms.push(site);
                for edge in neighbors[site].iter().rev() {
                    if edge.same_landmass && groups[edge.site] == usize::MAX {
                        stack.push(edge.site);
                    }
                }
            }
            islands.push(rooms);
        }
        // The source of a story link absorbs the destination island. Caves join all linked
        // islands. The survival surface joins islands at ForceConnected rooms.
        for &[a, b] in story_links {
            let (from, to) = (groups[a], groups[b]);
            if from == to
                || from == usize::MAX
                || to == usize::MAX
                || sites[a].flags.clear_links
                || sites[b].flags.clear_links
                || !(join_islands
                    || sites[a].flags.force_connected
                    || sites[b].flags.force_connected)
            {
                continue;
            }
            let absorbed = std::mem::take(&mut islands[to]);
            for &site in &absorbed {
                groups[site] = from;
            }
            islands[from].extend(absorbed);
        }
        // Each surviving island lists its tasks by name and preserves room order within a task.
        let order = islands
            .into_iter()
            .flat_map(|mut rooms| {
                rooms.sort_by_key(|&i| cells[i].id.split(':').next().unwrap());
                rooms
            })
            .collect();
        Self {
            groups,
            neighbors,
            order,
        }
    }

    pub(in crate::vanilla) fn same(&self, a: usize, b: usize) -> bool {
        self.groups[a] == self.groups[b]
    }

    /// The saved rows use their own numbering, independent of topology.ids.
    pub(in crate::vanilla) fn adjacency(&self) -> Result<Vec<Vec<u16>>> {
        ensure!(
            self.order.len() <= usize::from(u16::MAX),
            "too many rooms for saved adjacency"
        );
        let mut ids = vec![0; self.groups.len()];
        for (i, &site) in self.order.iter().enumerate() {
            ids[site] = (i + 1) as u16;
        }
        Ok(self
            .order
            .iter()
            .map(|&i| {
                self.neighbors[i]
                    .iter()
                    .map(|edge| ids[edge.site])
                    .collect()
            })
            .collect())
    }
}
