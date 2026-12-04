//! Kamada–Kawai layout with the stopping rules and floating-point order of build 763928.

use std::collections::VecDeque;
use std::ops::{Add, Mul, Sub};

#[derive(Default, Clone, Copy)]
pub(super) struct Point {
    pub(super) x: f64,
    pub(super) y: f64,
}

impl Point {
    fn norm(self) -> f64 {
        // boost::math::hypot normalizes by the larger component before the square root.
        let large = self.x.abs().max(self.y.abs());
        let small = self.x.abs().min(self.y.abs());
        // Sub-epsilon ratios already round 1 + ratio² to one. Handle 0/0 and ∞/∞.
        let ratio = if small == large { 1.0 } else { small / large };
        large * (1.0 + ratio * ratio).sqrt()
    }
}

impl Add for Point {
    type Output = Self;
    fn add(self, rhs: Self) -> Self {
        Self {
            x: self.x + rhs.x,
            y: self.y + rhs.y,
        }
    }
}

impl Sub for Point {
    type Output = Self;
    fn sub(self, rhs: Self) -> Self {
        Self {
            x: self.x - rhs.x,
            y: self.y - rhs.y,
        }
    }
}

impl Mul<f64> for Point {
    type Output = Self;
    fn mul(self, n: f64) -> Self {
        Self {
            x: self.x * n,
            y: self.y * n,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Spring {
    length: f64,
    strength: f64,
}

// All native edges have unit cost, so one breadth-first search per site gives
// the same distances as Boost's general weighted shortest-path computation.
fn springs(adjacency: &[Vec<usize>]) -> Option<Vec<Vec<Spring>>> {
    let mut matrix = Vec::with_capacity(adjacency.len());
    for start in 0..adjacency.len() {
        let mut distance = vec![usize::MAX; adjacency.len()];
        distance[start] = 0;
        let mut queue = VecDeque::from([start]);
        while let Some(node) = queue.pop_front() {
            for &next in &adjacency[node] {
                if distance[next] == usize::MAX {
                    distance[next] = distance[node] + 1;
                    queue.push_back(next);
                }
            }
        }
        if distance.contains(&usize::MAX) {
            return None;
        }
        matrix.push(
            distance
                .into_iter()
                .map(|n| {
                    if n == 0 {
                        return Spring::default();
                    }
                    let d = n as f64;
                    Spring {
                        length: d * 10.0,
                        strength: 1.0 / (d * d),
                    }
                })
                .collect(),
        );
    }
    Some(matrix)
}

impl Spring {
    fn force(self, delta: Point, distance: f64) -> Point {
        (delta - delta * (self.length / distance)) * self.strength
    }
}

#[derive(Default, Clone, Copy)]
struct Pair {
    distance: f64,
    force: Point,
}

impl Pair {
    fn new(delta: Point, spring: Spring) -> Self {
        let distance = delta.norm();
        Self {
            distance,
            force: spring.force(delta, distance),
        }
    }
}

#[derive(Default, Clone, Copy)]
struct Interaction {
    delta: Point,
    pair: Pair,
}

#[inline(always)]
fn interactions(site: usize, positions: &[Point], springs: &[Spring], row: &mut [Interaction]) {
    let center = positions[site];
    // The diagonal contributes neither a force nor a second derivative.
    let (left, right) = row.split_at_mut(site);
    right[0] = Interaction {
        pair: Pair {
            distance: 1.0,
            ..Pair::default()
        },
        ..Interaction::default()
    };
    for (out, neighbors, springs) in [
        (left, &positions[..site], &springs[..site]),
        (
            &mut right[1..],
            &positions[site + 1..],
            &springs[site + 1..],
        ),
    ] {
        for ((out, &position), &spring) in out.iter_mut().zip(neighbors).zip(springs) {
            let delta = center - position;
            *out = Interaction {
                delta,
                pair: Pair::new(delta, spring),
            };
        }
    }
}

#[inline(always)]
fn move_site(
    center: &mut Point,
    row: &[Interaction],
    springs: &[Spring],
    gradient: Point,
    terms: &mut [[f64; 4]],
) {
    // Compute independent second derivatives together, then add in native neighbour order.
    for ((term, interaction), &Spring { length, strength }) in
        terms.iter_mut().zip(row).zip(springs)
    {
        let Point { x, y } = interaction.delta;
        let distance = interaction.pair.distance;
        let squared = distance * distance;
        let inverse_cube = 1.0 / (squared * distance);
        *term = [
            strength * (1.0 + length * (x * x - squared) * inverse_cube),
            strength * length * x * y * inverse_cube,
            strength * length * y * x * inverse_cube,
            strength * (1.0 + length * (y * y - squared) * inverse_cube),
        ];
    }
    let [mut xx, mut xy, mut yx, mut yy] = [0.0; 4];
    for &[a, b, c, d] in terms.iter() {
        xx += a;
        xy += b;
        yx += c;
        yy += d;
    }
    let determinant = xx * yy - yx * xy;
    center.x -= (gradient.x * yy - gradient.y * xy) / determinant;
    center.y -= (xx * gradient.y - yx * gradient.x) / determinant;
}

pub(super) fn solve(positions: &mut [Point], adjacency: &[Vec<usize>], passes: usize) {
    if passes == 0 || positions.len() < 2 {
        return;
    }
    let Some(springs) = springs(adjacency) else {
        return;
    };
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("avx2") {
        // SAFETY: AVX2 is available on this host.
        unsafe { solve_avx2(positions, &springs, passes) };
        return;
    }
    solve_passes(positions, &springs, passes);
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn solve_avx2(positions: &mut [Point], springs: &[Vec<Spring>], passes: usize) {
    solve_passes(positions, springs, passes);
}

#[inline(always)]
fn solve_passes(positions: &mut [Point], springs: &[Vec<Spring>], passes: usize) {
    let count = positions.len();
    // Row i holds only j < i. Its force acts on i and its opposite acts on j.
    let mut pairs: Vec<Vec<Pair>> = (0..count)
        .map(|i| {
            (0..i)
                .map(|j| Pair::new(positions[i] - positions[j], springs[i][j]))
                .collect()
        })
        .collect();
    let mut gradients = vec![Point::default(); count];
    let mut row = vec![Interaction::default(); count];
    let mut terms = vec![[0.0; 4]; count];
    for _ in 0..passes {
        // Start each pass with fresh sums. The triangle visits both endpoints' neighbours in native order.
        for (i, earlier) in pairs.iter().enumerate() {
            let (others, current) = gradients.split_at_mut(i);
            let mut sum = Point::default();
            for (other, pair) in others.iter_mut().zip(earlier) {
                sum = sum + pair.force;
                *other = *other - pair.force;
            }
            current[0] = sum;
        }
        if !relax(
            positions,
            springs,
            &mut pairs,
            &mut gradients,
            &mut row,
            &mut terms,
        ) {
            break;
        }
    }
}

#[inline(always)]
fn largest_gradient(gradients: &[Point], site: usize, energy: f64) -> (usize, f64) {
    // Four independent lengths fit in AVX2. Compare in game order so ties keep the incumbent.
    let (groups, tail) = gradients.as_chunks::<4>();
    let lengths = groups.iter().flat_map(|group| group.map(Point::norm));
    lengths
        .chain(tail.iter().copied().map(Point::norm))
        .enumerate()
        .fold((site, energy), |best, (index, length)| {
            if length > best.1 {
                (index, length)
            } else {
                best
            }
        })
}

// The game compares consecutive maximum gradients and stops moving a site below 0.001.
#[inline(always)]
fn relax(
    positions: &mut [Point],
    springs: &[Vec<Spring>],
    pairs: &mut [Vec<Pair>],
    gradients: &mut [Point],
    row: &mut [Interaction],
    terms: &mut [[f64; 4]],
) -> bool {
    let (mut site, mut energy) = largest_gradient(gradients, 0, 0.0);
    let mut last = 0.0;
    let mut changed = false;
    for _ in 0..100 {
        if f64::abs(last - energy) < 0.001 {
            break;
        }
        changed = true;
        last = energy;
        let springs = &springs[site];
        let center = positions[site];
        let distances = pairs[site]
            .iter()
            .map(|p| p.distance)
            .chain(std::iter::once(1.0))
            .chain(pairs[site + 1..].iter().map(|other| other[site].distance));
        for ((interaction, &neighbor), distance) in
            row.iter_mut().zip(positions.iter()).zip(distances)
        {
            interaction.delta = center - neighbor;
            interaction.pair.distance = distance;
        }
        for _ in 0..=100 {
            move_site(&mut positions[site], row, springs, gradients[site], terms);
            interactions(site, positions, springs, row);
            gradients[site] = row
                .iter()
                .fold(Point::default(), |sum, step| sum + step.pair.force);
            energy = gradients[site].norm();
            if energy < 0.001 {
                break;
            }
        }
        // Only incident springs change. On the other side of the diagonal the stored force changes sign.
        let (earlier, rest) = gradients.split_at_mut(site);
        for ((gradient, step), old) in earlier.iter_mut().zip(&row[..site]).zip(&mut pairs[site]) {
            *gradient = *gradient + (old.force - step.pair.force);
            *old = step.pair;
        }
        for ((gradient, step), other) in rest[1..]
            .iter_mut()
            .zip(&row[site + 1..])
            .zip(&mut pairs[site + 1..])
        {
            let old = &mut other[site];
            let opposite = Point::default() - step.pair.force;
            *gradient = *gradient + (opposite - old.force);
            *old = Pair {
                distance: step.pair.distance,
                force: opposite,
            };
        }
        (site, energy) = largest_gradient(gradients, site, energy);
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maximum_gradient_keeps_the_incumbent_on_ties() {
        let gradients = [1.0, 5.0, 2.0, 3.0, 5.0, 4.0, 0.0, 2.0, 6.0].map(|x| Point { x, y: 0.0 });
        assert_eq!(largest_gradient(&gradients[..8], 0, 0.0), (1, 5.0));
        assert_eq!(largest_gradient(&gradients[..8], 4, 5.0), (4, 5.0));
        assert_eq!(largest_gradient(&gradients, 4, 5.0), (8, 6.0));
    }

    #[test]
    fn distance_preserves_the_native_hypot_rounding() {
        for (large, small) in [
            (0.0, 0.0),
            (f64::from_bits(3), f64::from_bits(1)),
            (1.0, f64::EPSILON),
            (1.0, f64::EPSILON.sqrt()),
            (3.0, 2.0),
            (3.0, 3.0),
            (f64::MAX, 1.0),
            (f64::INFINITY, f64::INFINITY),
        ] {
            let native = if small <= large * f64::EPSILON {
                large
            } else {
                let ratio = small / large;
                large * (1.0 + ratio * ratio).sqrt()
            };
            assert_eq!(
                Point {
                    x: -small,
                    y: large
                }
                .norm()
                .to_bits(),
                native.to_bits()
            );
        }
    }
}
