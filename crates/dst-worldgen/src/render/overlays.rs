use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Result, ensure};

use super::{Overlay, RenderOptions, road_color};
use crate::{Layer, MapEntity, MapLayer, MapView, layers::site};
use MapLayer::*;

impl MapView {
    pub(super) fn overlays(
        &self,
        options: &RenderOptions,
        output: &mut impl Overlay,
    ) -> Result<()> {
        let scale = f64::from(output.scale());
        let project = |[x, z]: [f64; 2]| -> Result<_> {
            let point = self.world_to_image(x, z).map(|v| v * scale);
            ensure!(
                point.iter().all(|v| v.is_finite()),
                "non-finite map coordinate"
            );
            Ok(point)
        };

        if options.draws(Roads, "")
            && let Layer::Present(roads) = &self.roads
        {
            output.begin_layer(Roads);
            for road in roads.values() {
                let points = road
                    .points
                    .iter()
                    .copied()
                    .map(project)
                    .collect::<Result<Vec<_>>>()?;
                output.line(&points, road_color(road.weight == 3.0));
            }
            output.end_group();
        }

        for name in &options.prefabs {
            ensure!(
                !options.draws(MapLayer::category(name), name)
                    || matches!(self.entities.get(name), Some(Layer::Present(_))),
                "prefab {name:?} is unavailable in this map view"
            );
        }

        let mut groups = BTreeMap::<MapLayer, Vec<(&str, &[MapEntity])>>::new();
        let mut passages = BTreeMap::new();
        for (name, layer) in &self.entities {
            let Layer::Present(entities) = layer else {
                continue;
            };
            let class = MapLayer::category(name);
            if class == Wormholes {
                passages.extend(entities.iter().filter_map(|e| Some((e.id?, e))));
            }
            if entities.is_empty() || !options.draws(class, name) {
                continue;
            }
            // Pearl's house can move. Only an explicit prefab request follows it.
            if site(name) == "hermithouse"
                && self.hermit_island.is_some()
                && !options.prefabs.contains(name)
            {
                continue;
            }
            groups.entry(class).or_default().push((name, entities));
        }
        let island;
        if let Some([x, z]) = self.hermit_island
            && options.draws(Landmarks, "hermit_island")
        {
            island = [MapEntity {
                x,
                z,
                id: None,
                target: None,
            }];
            groups
                .entry(Landmarks)
                .or_default()
                .push(("hermit_island", &island));
        }

        let mut numbers = BTreeMap::new();
        let connect = options.draws(Connections, "");
        if connect {
            output.begin_layer(Connections);
        }
        // IDs are reassigned on startup. Number pairs by the leftmost endpoint.
        let mut ordered: Vec<_> = passages.iter().collect();
        ordered.sort_by(|(_, a), (_, b)| a.x.total_cmp(&b.x).then_with(|| a.z.total_cmp(&b.z)));
        for (&id, entity) in ordered {
            let Some(target) = entity.target else {
                continue;
            };
            let Some(peer) = passages.get(&target) else {
                continue;
            };
            if id == target || numbers.contains_key(&id) || peer.target != Some(id) {
                continue;
            }
            let number = numbers.len() / 2 + 1;
            numbers.extend([(id, number), (target, number)]);
            if connect {
                output.line(
                    &[project([entity.x, entity.z])?, project([peer.x, peer.z])?],
                    [245, 222, 134],
                );
            }
        }
        if connect {
            output.end_group();
        }

        let mut marked = BTreeSet::new();
        for (class, prefabs) in groups {
            output.begin_layer(class);
            for (name, entities) in prefabs {
                output.begin_prefab(name);
                for entity in entities {
                    let point = project([entity.x, entity.z])?;
                    if matches!(class, Portals | Wormholes | Bosses | Landmarks)
                        && !marked.insert((site(name), point.map(f64::to_bits)))
                    {
                        continue;
                    }
                    let number = entity.id.and_then(|id| numbers.get(&id).copied());
                    // At startup the game renames the Atrium pair to ordinary pillars.
                    let symbol = if site(name) == "tentacle_pillar"
                        && let Some(Layer::Present(fences)) = self.entities.get("atrium_fence")
                        && fences
                            .iter()
                            .any(|f| (f.x - entity.x).hypot(f.z - entity.z) <= 12.0)
                    {
                        "tentacle_pillar_atrium"
                    } else {
                        site(name)
                    };
                    marker(output, point, class, symbol, number);
                }
                output.end_group();
            }
            output.end_group();
        }
        Ok(())
    }
}

// One five-row glyph per site, shared by bitmaps and SVG. Numbers identify reciprocal pairs.
fn marker(
    output: &mut impl Overlay,
    [x, y]: [f64; 2],
    class: MapLayer,
    name: &str,
    number: Option<usize>,
) {
    const DIGITS: [[u8; 5]; 9] = [
        [4, 12, 4, 4, 14],
        [14, 2, 14, 8, 14],
        [14, 2, 14, 2, 14],
        [10, 10, 14, 2, 2],
        [14, 8, 14, 2, 14],
        [14, 8, 14, 10, 14],
        [14, 2, 4, 8, 8],
        [14, 10, 14, 10, 14],
        [14, 10, 14, 2, 14],
    ];
    let color = match class {
        Wormholes if name == "tentacle_pillar_atrium" => [166, 102, 8],
        Wormholes => [105, 49, 145],
        Portals => [26, 92, 160],
        Resurrection => [14, 119, 95],
        Bosses => [174, 49, 38],
        Landmarks => [126, 79, 17],
        _ => {
            let dot = match class {
                Structures => [255, 175, 51],
                Resources => [215, 255, 111],
                Creatures => [255, 81, 163],
                Items => [122, 247, 253],
                _ => [221, 62, 46],
            };
            output.square([x, y], 1, dot);
            return;
        }
    };
    let glyph = match name {
        "multiplayer_portal" => [14, 17, 21, 17, 17],
        "cave_entrance" => [4, 4, 21, 14, 4],
        "cave_exit" => [4, 14, 21, 4, 4],
        "resurrectionstone" => [4, 4, 31, 4, 4],
        "pigking" => [17, 21, 31, 14, 14],
        "moonbase" => [14, 24, 24, 25, 14],
        "statueglommer" => [17, 10, 31, 14, 4],
        "oasislake" => [4, 4, 10, 17, 14],
        "walrus_camp" => [17, 17, 21, 21, 10],
        "beequeenhive" => [14, 17, 31, 17, 14],
        "dragonfly_spawner" => [30, 17, 17, 17, 30],
        "antlion_spawner" => [4, 10, 17, 31, 17],
        "crabking_spawner" => [10, 17, 14, 31, 10],
        "hermit_island" | "hermithouse" => [4, 14, 31, 17, 21],
        "monkeyisland_portal" => [17, 27, 21, 17, 17],
        "oceanwhirlbigportal" | "oceanwhirlbigportalexit" => [31, 16, 23, 17, 31],
        "atrium_gate" => [31, 17, 21, 21, 17],
        "sacred_chest" => [31, 17, 27, 17, 31],
        "archive_orchestrina_main" => [4, 14, 21, 14, 4],
        _ => number
            .and_then(|n| DIGITS.get(n - 1))
            .copied()
            .unwrap_or([14, 17, 17, 17, 14]),
    };
    output.square([x, y], 9, [32, 26, 35]);
    output.square([x, y], 7, color);
    let unit = f64::from(output.scale());
    for (row, bits) in glyph.into_iter().enumerate() {
        for col in 0..5 {
            if bits & (16 >> col) != 0 {
                output.square(
                    [x + (col - 2) as f64 * unit, y + (row as f64 - 2.0) * unit],
                    1,
                    [255, 250, 224],
                );
            }
        }
    }
}
