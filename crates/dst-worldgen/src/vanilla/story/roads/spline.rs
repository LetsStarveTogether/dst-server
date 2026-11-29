//! Catmull–Rom strips painted onto build 763928's terrain.

use crate::vanilla::geometry::raster::PERMUTATION;

type Point = [f32; 2];

/// Each strip has two corners from the last sample followed by two from the new one.
pub(super) fn visit_road_quads(side: u32, path: &[Point], mut visit: impl FnMut([Point; 4])) {
    if path.len() < 2 {
        return;
    }
    let half_side = side as f32 * 0.5;
    let world = |point: Point| point.map(|v| ((v - half_side) * 4.0 * 10.0).floor() / 10.0);
    let mut points = Vec::with_capacity(path.len() + 2);
    points.push(world(path[0]));
    points.extend(path.iter().copied().map(world));
    points.push(world(path[path.len() - 1]));

    let tile_origin = -half_side * 4.0 - 2.0;
    for (index, window) in points.array_windows::<4>().enumerate() {
        let curve = Segment::new(*window);
        let start = curve.position(0.0);
        let chord = squared_distance(start, curve.position(1.0)).sqrt();
        let step = 1.0 / (chord * 0.25);
        let mut previous = curve.corners(0.0, start, index, tile_origin);
        let mut t = step.min(1.0);
        loop {
            let position = curve.position(t);
            let next = curve.corners(t, position, index, tile_origin);
            visit([previous[0], previous[1], next[0], next[1]]);
            if t == 1.0 {
                break;
            }
            let mut candidate = (t + step).min(1.0);
            while squared_distance(position, curve.position(candidate)) > 16.0 {
                candidate = (candidate + t) * 0.5;
            }
            previous = next;
            t = candidate;
        }
    }
}

fn squared_distance(a: Point, b: Point) -> f32 {
    let [dx, dy] = [a[0] - b[0], a[1] - b[1]];
    dx * dx + dy * dy
}

struct Segment {
    base: Point,
    linear: Point,
    quadratic: Point,
    cubic: Point,
}

impl Segment {
    fn new([p, q, r, s]: [Point; 4]) -> Self {
        Self {
            base: q.map(|v| v + v),
            linear: std::array::from_fn(|i| r[i] - p[i]),
            quadratic: std::array::from_fn(|i| p[i] + p[i] - 5.0 * q[i] + 4.0 * r[i] - s[i]),
            cubic: std::array::from_fn(|i| 3.0 * q[i] - p[i] - 3.0 * r[i] + s[i]),
        }
    }

    fn position(&self, t: f32) -> Point {
        let square = t * t;
        let cube = t * square;
        std::array::from_fn(|i| {
            (self.quadratic[i] * square
                + (self.linear[i] * t + self.base[i])
                + self.cubic[i] * cube)
                * 0.5
        })
    }

    fn corners(&self, t: f32, [x, y]: Point, segment: usize, origin: f32) -> [Point; 2] {
        // The brush uses the full linear coefficient in its tangent.
        let tangent: Point = std::array::from_fn(|i| {
            self.quadratic[i] * t + self.linear[i] + self.cubic[i] * ((t * t) * 1.5)
        });
        let length = (tangent[0] * tangent[0] + tangent[1] * tangent[1]).sqrt();
        let normal = if length == 0.0 {
            [0.0; 2]
        } else {
            [tangent[1] / length, -tangent[0] / length]
        };
        let jitter = gradient_noise(t * 5.0 + segment as f32);
        let width = (2.0 + jitter) + (0.5 + 0.5 * jitter);
        [width, -width].map(|w| {
            [
                (x + normal[0] * w - origin) * 0.25,
                (y + normal[1] * w - origin) * 0.25,
            ]
        })
    }
}

// Compact one-dimensional gradient noise uses the same permutation as the terrain field.
fn gradient_noise(x: f32) -> f32 {
    let left = x.floor() as usize;
    let offset = x - left as f32;
    let contribution = |index: usize, distance: f32| {
        let hash = PERMUTATION[index & 255];
        let magnitude = f32::from((hash & 7) + 1);
        let gradient = if hash & 8 == 0 { magnitude } else { -magnitude };
        let falloff = 1.0 - distance * distance;
        let squared = falloff * falloff;
        (squared * squared * gradient) * distance
    };
    (contribution(left, offset) + contribution(left + 1, offset - 1.0)) * 0.25
}
