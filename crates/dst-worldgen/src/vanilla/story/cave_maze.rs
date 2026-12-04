//! The cave's labyrinth and authored maze rooms, in world-generation order.

use std::collections::HashMap;

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value};

use super::{
    CaveStory, GroundEntity, LuaTable, SurfaceTerrain, TileFrame, WorldRng, terrain::Terrain,
};
use crate::vanilla::{
    PrefabSwaps,
    geometry::{
        maze::{MazePoint, MazeRegion, run_labyrinth},
        maze_lines, meta_maze,
    },
    placement::maze::apply_positioned,
};

const DIRT: u16 = 4;
const BRICK: u16 = 18;
const FAKE_GROUND: u16 = 200;

type RoomGroups<'a> = LuaTable<&'a str, Vec<usize>>;

struct MazeRooms<'a> {
    labyrinth: Vec<usize>,
    labyrinth_entrances: Vec<usize>,
    mazes: RoomGroups<'a>,
    entrances: HashMap<&'a str, Vec<usize>>,
}

impl<'a> MazeRooms<'a> {
    fn collect(story: &'a CaveStory, frame: &TileFrame<'_>) -> Self {
        let mut rooms = Self {
            labyrinth: Vec::new(),
            labyrinth_entrances: Vec::new(),
            mazes: LuaTable::new(),
            entrances: HashMap::new(),
        };
        let indices: HashMap<_, _> = frame
            .sites
            .iter()
            .enumerate()
            .map(|(i, s)| (s.id, i))
            .collect();
        for node in story.region.rooms_in_tag_order() {
            let Some((task, _)) = node.id.split_once(':') else {
                continue;
            };
            let index = || indices[node.id.as_str()];
            match node.template {
                "Labyrinth" => rooms.labyrinth.push(index()),
                "LabyrinthEntrance" => rooms.labyrinth_entrances.push(index()),
                "MilitaryEntrance"
                | "RuinedCityEntrance"
                | "AtriumMazeEntrance"
                | "ArchiveMazeEntrance" => {
                    rooms.entrances.entry(task).or_default().push(index());
                }
                "MilitaryMaze" | "RuinedCity" | "AtriumMazeRooms" | "ArchiveMazeRooms" => {
                    if let Some(entries) = rooms.mazes.get_mut(task) {
                        entries.push(index());
                    } else {
                        rooms.mazes.insert_new(task, vec![index()]);
                    }
                }
                _ => {}
            }
        }
        rooms
    }
}

pub(super) fn place(
    story: &CaveStory,
    frame: &TileFrame<'_>,
    terrain: &Terrain<'_>,
    map: &mut SurfaceTerrain,
    rng: &mut WorldRng,
) -> Result<Vec<GroundEntity>> {
    let rooms = MazeRooms::collect(story, frame);
    let mut entities = Vec::new();
    if !rooms.labyrinth.is_empty() {
        let bias = (rng.unit() * 10.0 - 2.5).floor() as i32;
        if let Some(region) =
            MazeRegion::from_rooms(frame.side, &frame.sites, &terrain.cells, &rooms.labyrinth)
        {
            let points = run_labyrinth(&region, &mut map.tiles, bias, rng)?;
            let half = f64::from(map.side) / 2.0;
            for point in points.iter().filter(|p| p.kind == 0) {
                let mut properties = Map::new();
                properties.insert("scenario".into(), Value::from("chest_labyrinth"));
                entities.push(GroundEntity {
                    prefab: "pandoraschest",
                    x: (f64::from(point.x) + 1.5 - half) * 4.0,
                    z: (f64::from(point.y) + 1.5 - half) * 4.0,
                    properties,
                });
            }
        }
        for &room in &rooms.labyrinth_entrances {
            for edge in incident(terrain, room) {
                maze_lines::cell_line(map, &terrain.sites, edge, BRICK, false);
            }
        }
        for &room in &rooms.labyrinth {
            for edge in incident(terrain, room) {
                let [a, b] = edge;
                if rooms.labyrinth.contains(&a) != rooms.labyrinth.contains(&b) {
                    maze_lines::cell_line(map, &terrain.sites, edge, BRICK, false);
                }
            }
        }
    }

    for (task, nodes) in rooms.mazes.entries() {
        let Some(region) = MazeRegion::from_rooms(frame.side, &frame.sites, &terrain.cells, &nodes)
        else {
            continue;
        };
        let points = meta_maze::points(&region, 8, || rng.next_word());
        if points.is_empty() {
            continue;
        }
        let entrances = rooms
            .entrances
            .get(task)
            .context("missing cave maze entrance")?;
        let entrance = *entrances.first().context("empty cave maze entrance list")?;
        let bridge = lay_out(
            task,
            &points,
            terrain.cells[entrance].centroid,
            terrain.sites[entrance].position,
            &mut MazePlacement {
                map,
                rng,
                swaps: &story.prefab_swaps,
                entities: &mut entities,
            },
        )?;
        for &room in entrances {
            for edge in incident(terrain, room) {
                maze_lines::cell_line(map, &terrain.sites, edge, bridge, true);
                let other = if edge[0] == room { edge[1] } else { edge[0] };
                if terrain.sites[other].flags.clear_links {
                    for edge in incident(terrain, other) {
                        maze_lines::cell_line(map, &terrain.sites, edge, FAKE_GROUND, true);
                    }
                }
            }
        }
    }
    Ok(entities)
}

fn incident<'a>(terrain: &'a Terrain<'_>, index: usize) -> impl Iterator<Item = [usize; 2]> + 'a {
    terrain.links.iter().copied().filter(move |edge| {
        edge.contains(&index) && edge.iter().all(|&i| terrain.sites[i].kind != 1)
    })
}

struct MazePlacement<'a> {
    map: &'a mut SurfaceTerrain,
    rng: &'a mut WorldRng,
    swaps: &'a PrefabSwaps,
    entities: &'a mut Vec<GroundEntity>,
}

impl MazePlacement<'_> {
    fn add(&mut self, point: MazePoint, mask: i32, choices: &[&str]) -> Result<()> {
        self.entities.extend(apply_positioned(
            choices,
            mask,
            [point.x, point.y],
            self.swaps,
            self.map,
            self.rng,
        )?);
        Ok(())
    }

    fn ordinary(&mut self, p: MazePoint, rooms: &[&str], bosses: &[&str]) -> Result<()> {
        self.add(p, p.kind.abs(), if p.kind > 0 { rooms } else { bosses })
    }
}

fn lay_out(
    task: &str,
    points: &[MazePoint],
    centroid: [f32; 2],
    entrance: [f32; 2],
    placement: &mut MazePlacement<'_>,
) -> Result<u16> {
    let mut order: Vec<_> = (0..points.len()).collect();
    let distance = |i: usize| {
        let dx = f64::from(points[i].x) - f64::from(centroid[0]);
        let dy = f64::from(points[i].y) - f64::from(centroid[1]);
        dx * dx + dy * dy
    };
    order.sort_unstable_by(|&a, &b| distance(a).total_cmp(&distance(b)));
    let closest = order[0];
    match task {
        "AtriumMaze" | "ArchiveMaze" => {
            let mut ends: Vec<_> = order
                .into_iter()
                .filter(|&i| matches!(points[i].kind.abs(), 1 | 2 | 4 | 8))
                .collect();
            if task == "ArchiveMaze" {
                place_archive(points, &mut ends, closest, entrance, placement)?;
            } else {
                let first = *ends.first().context("atrium maze has no end room")?;
                let last = *ends.last().unwrap();
                for (i, &p) in points.iter().enumerate() {
                    if i != first && i != last {
                        placement.ordinary(
                            p,
                            &[
                                "atrium_hallway",
                                "atrium_hallway_two",
                                "atrium_hallway_three",
                            ],
                            &["atrium_hallway_three"],
                        )?;
                    }
                }
                placement.add(points[first], points[first].kind.abs(), &["atrium_start"])?;
                placement.add(points[last], points[last].kind.abs(), &["atrium_end"])?;
            }
            Ok(FAKE_GROUND)
        }
        _ => {
            let (rooms, bosses): (&[&str], &[&str]) = match task {
                "Residential" | "Residential2" => (
                    &[
                        "room_residential",
                        "room_residential_two",
                        "hallway_residential",
                        "hallway_residential_two",
                    ],
                    &["room_residential"],
                ),
                "Military" => (
                    &["room_armoury", "hallway_armoury", "room_armoury_two"],
                    &["room_armoury_two"],
                ),
                "MilitaryPits" => (
                    &[
                        "pit_room_armoury",
                        "pit_hallway_armoury",
                        "pit_room_armoury_two",
                    ],
                    &["pit_room_armoury_two"],
                ),
                _ => bail!("unknown cave maze task {task}"),
            };
            for (i, &point) in points.iter().enumerate() {
                let point = if i == closest {
                    MazePoint { kind: 15, ..point }
                } else {
                    point
                };
                placement.ordinary(point, rooms, bosses)?;
            }
            Ok(BRICK)
        }
    }
}

fn place_archive(
    points: &[MazePoint],
    ends: &mut Vec<usize>,
    closest: usize,
    entrance: [f32; 2],
    placement: &mut MazePlacement<'_>,
) -> Result<()> {
    let finish = ends.remove(placement.rng.index(ends.len())?);
    placement.add(points[finish], points[finish].kind.abs(), &["archive_end"])?;
    let start = ends[placement.rng.index(ends.len())?];
    placement.add(points[start], points[start].kind.abs(), &["archive_start"])?;
    if points.len() <= 2 {
        return Ok(());
    }
    let key = loop {
        let i = placement.rng.index(points.len())?;
        if i != start && i != finish {
            break i;
        }
    };
    for (i, &point) in points.iter().enumerate() {
        if i != start && i != finish && i != key {
            placement.ordinary(
                point,
                &["archive_hallway", "archive_hallway_two"],
                &["archive_hallway"],
            )?;
        }
    }
    placement.add(points[key], 1, &["archive_keyroom"])?;
    let p = points[closest];
    let [x, y] = [p.x as f32, p.y as f32];
    maze_lines::ground_line(placement.map, [x, y], entrance, DIRT);
    maze_lines::ground_line(placement.map, [x + 2.0, y + 2.0], [x - 2.0, y - 2.0], DIRT);
    maze_lines::ground_line(placement.map, [x - 2.0, y + 2.0], [x + 2.0, y - 2.0], DIRT);
    let half = f64::from(placement.map.side) / 2.0;
    let [wx, wz] = std::array::from_fn(|axis| {
        let coord = f64::from([x, y][axis]);
        (coord - half) * 4.0 + (f64::from(entrance[axis]) - coord)
    });
    for prefab in ["rubble1", "rubble2"] {
        placement.entities.push(GroundEntity {
            prefab,
            x: wx,
            z: wz,
            properties: Map::new(),
        });
    }
    Ok(())
}
