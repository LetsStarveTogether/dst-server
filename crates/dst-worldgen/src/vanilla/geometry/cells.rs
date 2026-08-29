use std::ops::Range;

use anyhow::{Context, Result, ensure};
use boostvoronoi::prelude::{Builder, Diagram, EdgeIndex, Line, Point, Vertex};
use serde::Serialize;

use super::SitePosition;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CellEdge {
    /// Index in the input sites. The four sides of the map have no site.
    pub neighbor: Option<usize>,
    pub vertices: Range<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SiteCell<'a> {
    pub id: &'a str,
    /// GetSitePolygon emits both ends of every edge, including shared vertices.
    pub polygon: Vec<[f32; 2]>,
    /// SeparateIslands applies its tile offsets to the original Voronoi coordinates.
    #[serde(skip)]
    pub(super) vertices: Vec<[f64; 2]>,
    pub edges: Vec<CellEdge>,
    pub centroid: [f32; 2],
}

/// Build the cells after WorldGen_Commit has translated the sites into the map.
pub fn site_cells<'a>(side: u32, sites: &[SitePosition<'a>]) -> Result<Vec<SiteCell<'a>>> {
    let side = i32::try_from(side).context("map side exceeds Voronoi coordinates")?;
    ensure!(side > 0, "map side must be positive");
    let corners = [[0, 0], [side, 0], [side, side], [0, side]];
    let borders = std::array::from_fn::<_, 4, _>(|i| {
        Line::new(Point::from(corners[i]), Point::from(corners[(i + 1) % 4]))
    });
    let mut cells = Vec::with_capacity(sites.len());
    let mut points = Vec::with_capacity(sites.len());
    for site in sites {
        let center = [site.x as f32, site.y as f32];
        let [x, y] = center.map(|n| n as i32);
        ensure!(
            x > 0 && x < side && y > 0 && y < side,
            "site {} must lie inside the committed map",
            site.id
        );
        points.push(Point::new(x, y));
        cells.push(SiteCell {
            id: site.id,
            polygon: Vec::new(),
            vertices: Vec::new(),
            edges: Vec::new(),
            centroid: center,
        });
    }
    let diagram = Builder::default()
        .with_vertices(&points)?
        .with_segments(borders)?
        .build()?;
    let mut ring = Vec::with_capacity(16);
    let mut pending = Vec::with_capacity(16);
    for cell in diagram.cells() {
        let source = cell.source_index().usize();
        let Some(result) = cells.get_mut(source) else {
            continue;
        };
        let focus = result.centroid.map(f64::from);
        // The first vertex also fixes the order of the f32 centroid sum.
        ring.clear();
        ring.extend(diagram.cell_edge_iterator(cell.id()));
        let first = first_edge(&diagram, &points, source, &ring)?;
        ring.rotate_left(first);
        result.vertices.reserve(ring.len() * 2);
        result.edges.reserve(ring.len());
        for &edge_id in &ring {
            let edge = diagram.edge(edge_id)?;
            let twin = diagram.edge(edge.twin()?)?;
            let other = diagram.cell(twin.cell()?)?.source_index().usize();
            let endpoints = [edge.vertex0(), twin.vertex0()];
            let [Some(a), Some(b)] = endpoints else {
                anyhow::bail!("unbounded committed cell {}", result.id)
            };
            let (a, b) = (diagram.vertex(a)?, diagram.vertex(b)?);
            let (from, to) = ([a.x(), a.y()], [b.x(), b.y()]);
            let start = result.vertices.len();
            result.vertices.push(from);
            if edge.is_curved() {
                // A point and an axis-aligned map edge have a parabolic bisector.
                let border = &borders[other - sites.len()];
                let axis = usize::from(border.start.x == border.end.x);
                let directrix = f64::from(if axis == 0 {
                    border.start.y
                } else {
                    border.start.x
                });
                curve(
                    &mut result.vertices,
                    &mut pending,
                    from[axis],
                    to[axis],
                    axis,
                    focus,
                    directrix,
                    f64::from(side) * 0.001,
                );
            }
            result.vertices.push(to);
            result.edges.push(CellEdge {
                neighbor: (other < sites.len()).then_some(other),
                vertices: start..result.vertices.len(),
            });
        }
        result.polygon = result
            .vertices
            .iter()
            .map(|p| p.map(|x| x as f32))
            .collect();
        if let Some(center) = centroid(&result.polygon) {
            result.centroid = center;
        }
    }
    Ok(cells)
}

// The game breaks site–circle ties by y. Boost processes circles before sites.
fn first_edge(
    diagram: &Diagram,
    points: &[Point<i32>],
    source: usize,
    ring: &[EdgeIndex],
) -> Result<usize> {
    let Some((mut first, &id)) = ring.iter().enumerate().max_by_key(|(_, e)| e.u32()) else {
        return Ok(0);
    };
    let twin = diagram.edge(id)?.twin()?;
    let neighbor = diagram.cell(diagram.edge(twin)?.cell()?)?;
    let Some(site) = points.get(neighbor.source_index().usize()) else {
        return Ok(first);
    };
    let x = f64::from(site.x);
    let mut y = f64::from(site.y);
    let tied = |a: f64, b: f64| a.to_bits().abs_diff(b.to_bits()) <= 64;
    // A circle creates the higher-numbered half-edge at its center.
    let circle = |edge: EdgeIndex, twin: EdgeIndex| -> Result<Option<&Vertex>> {
        let start = if edge > twin { edge } else { twin };
        let vertex = diagram.edge(start)?.vertex0().context("unbounded cell")?;
        let v = diagram.vertex(vertex)?;
        Ok((v.get_incident_edge()? == start).then_some(v))
    };
    let mut immediate = None;
    if neighbor.get_incident_edge() != Some(twin) {
        // Inserting the rightmost point of a circle triggers it immediately.
        let Some(v) = circle(id, twin)?.filter(|v| v.x() < x && tied(v.y(), y)) else {
            return Ok(first);
        };
        immediate = Some(v);
    }
    let p = points[source];
    for (i, &edge) in ring.iter().enumerate() {
        let Some(v) = circle(edge, diagram.edge(edge)?.twin()?)?.filter(|v| v.y() > y) else {
            continue;
        };
        let radius = (v.x() - f64::from(p.x)).hypot(v.y() - f64::from(p.y));
        if tied(v.x() + radius, x) {
            if let Some(prev) = immediate
                && event_x(diagram, points, prev, x)? > event_x(diagram, points, v, x)?
            {
                continue;
            }
            y = v.y();
            first = i;
        }
    }
    Ok(first)
}

// Unlike site–circle ties, two circles compare exact sweep coordinates.
// Recover the rounding from Boost's multiplication by the reciprocal orientation.
fn event_x(diagram: &Diagram, points: &[Point<i32>], v: &Vertex, x: f64) -> Result<f64> {
    let edge = diagram.edge(v.get_incident_edge()?)?;
    let mut sites = [[0.; 2]; 3];
    for (site, id) in
        sites
            .iter_mut()
            .zip([edge.id(), edge.twin()?, diagram.edge(edge.prev()?)?.twin()?])
    {
        let cell = diagram.cell(diagram.edge(id)?.cell()?)?;
        let Some(p) = points.get(cell.source_index().usize()) else {
            return Ok(x);
        };
        *site = [p.x, p.y].map(f64::from);
    }
    let [[ax, ay], [bx, by], [cx, cy]] = sites;
    let cross = (bx - ax) * (cy - ay) - (cx - ax) * (by - ay);
    Ok((x * cross) * cross.recip())
}

// The diagram truncates sites to integer coordinates. Sampling the parabolic
// edge uses the original single-precision site as its focus.
#[allow(clippy::too_many_arguments)]
fn curve(
    out: &mut Vec<[f64; 2]>,
    pending: &mut Vec<f64>,
    mut a: f64,
    b: f64,
    axis: usize,
    focus: [f64; 2],
    directrix: f64,
    tolerance: f64,
) {
    let distance = focus[1 - axis] - directrix;
    let height =
        |t: f64| ((t - focus[axis]).powi(2) + distance * distance) / (2.0 * distance) + directrix;
    pending.clear();
    pending.push(b);
    while let Some(&end) = pending.last() {
        let mid = (a + end) * 0.5;
        let (h, k, m) = (height(a), height(end), height(mid));
        let chord = end - a;
        if ((m - h) * chord - (mid - a) * (k - h)).abs() > tolerance * chord.hypot(k - h) {
            pending.push(mid);
        } else {
            pending.pop();
            if !pending.is_empty() {
                let mut p = [0.0; 2];
                p[axis] = end;
                p[1 - axis] = k;
                out.push(p);
            }
            a = end;
        }
    }
}

fn centroid(vertices: &[[f32; 2]]) -> Option<[f32; 2]> {
    let mut area = 0.0;
    let mut center = [0.0; 2];
    for (a, b) in vertices.iter().zip(vertices.iter().cycle().skip(1)) {
        let weight = a[0] * b[1] - b[0] * a[1];
        area += weight;
        center[0] += (a[0] + b[0]) * weight;
        center[1] += (a[1] + b[1]) * weight;
    }
    (area != 0.0).then(|| center.map(|c| c / (3.0 * area)))
}

#[test]
fn a_circle_triggered_by_a_site_can_change_the_first_neighbor() {
    fn first(side: u32, points: [[i32; 2]; 5]) -> Option<usize> {
        let sites = points.map(|[x, y]| SitePosition {
            id: "",
            x: x.into(),
            y: y.into(),
        });
        site_cells(side, &sites).unwrap()[0].edges[0].neighbor
    }

    let mut points = [[105, 156], [117, 150], [120, 156], [114, 169], [105, 166]];
    assert_eq!(first(400, points), Some(3));
    points[2][1] -= 1;
    assert_eq!(first(400, points), Some(2));

    // The two circles round to 210.00000000000003 and 210.0. Comparing y alone picks 3.
    let points = [[196, 193], [196, 167], [210, 180], [203, 210], [196, 209]];
    assert_eq!(first(430, points), Some(2));
}
