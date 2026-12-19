use dst_server::maps;
use pyo3::prelude::*;

use super::{Point, Tile, invalid, query_error};

#[pyclass(module = "dst_server._native", frozen, get_all)]
pub(crate) struct Component {
    area: usize,
    point: Point,
}

#[pyclass(module = "dst_server._native", frozen, get_all)]
pub(crate) struct Square {
    tile: Tile,
    side: u32,
}

#[pyclass(module = "dst_server._native", frozen, get_all)]
pub(crate) struct LocationScore {
    point: Point,
    distances: Vec<f64>,
    total: f64,
}

#[pyclass(module = "dst_server._native", frozen)]
pub(crate) struct Region(pub(super) maps::Region);

#[pyclass(module = "dst_server._native", frozen)]
pub(crate) struct DistanceField(maps::DistanceField);

impl Region {
    pub(super) fn compute(
        py: Python<'_>,
        query: impl FnOnce() -> anyhow::Result<maps::Region> + Send,
    ) -> PyResult<Self> {
        py.detach(query).map(Self).map_err(query_error)
    }
}

#[pymethods]
impl Region {
    #[getter]
    fn area(&self, py: Python<'_>) -> usize {
        py.detach(|| self.0.area())
    }

    fn tiles(&self, py: Python<'_>) -> Vec<Tile> {
        py.detach(|| self.0.tiles().map(Into::into).collect())
    }

    fn contains(&self, point: Point) -> PyResult<bool> {
        self.0.contains(point.into()).map_err(query_error)
    }

    fn __and__(&self, py: Python<'_>, other: &Self) -> PyResult<Self> {
        Self::compute(py, || self.0.intersection(&other.0))
    }

    fn __or__(&self, py: Python<'_>, other: &Self) -> PyResult<Self> {
        Self::compute(py, || self.0.union(&other.0))
    }

    fn __sub__(&self, py: Python<'_>, other: &Self) -> PyResult<Self> {
        Self::compute(py, || self.0.difference(&other.0))
    }

    fn boundary(&self, py: Python<'_>) -> Self {
        py.detach(|| Self(self.0.boundary()))
    }

    fn components(&self, py: Python<'_>) -> Vec<Component> {
        py.detach(|| self.0.components())
            .into_iter()
            .map(|c| Component {
                area: c.area,
                point: c.point.into(),
            })
            .collect()
    }

    fn component(&self, py: Python<'_>, point: Point) -> PyResult<Self> {
        Self::compute(py, || self.0.component(point.into()))
    }

    fn largest_square(&self, py: Python<'_>) -> Option<Square> {
        py.detach(|| self.0.largest_square()).map(|s| Square {
            tile: s.tile.into(),
            side: s.side,
        })
    }

    fn distances(&self, py: Python<'_>) -> DistanceField {
        py.detach(|| DistanceField(self.0.distances()))
    }

    #[pyo3(signature = (through, *, links=Vec::new()))]
    fn walking(
        &self,
        py: Python<'_>,
        through: &Self,
        links: Vec<(Point, Point)>,
    ) -> PyResult<DistanceField> {
        let links: Vec<_> = links
            .into_iter()
            .map(|(a, b)| [a.into(), b.into()])
            .collect();
        py.detach(|| self.0.walking(&through.0, &links))
            .map(DistanceField)
            .map_err(query_error)
    }

    #[pyo3(signature = (fields, *, weights=None))]
    fn best(
        &self,
        py: Python<'_>,
        fields: Vec<Py<DistanceField>>,
        weights: Option<Vec<f64>>,
    ) -> PyResult<Option<LocationScore>> {
        let weights = weights.unwrap_or_else(|| vec![1.; fields.len()]);
        if fields.len() != weights.len() {
            return Err(invalid("expected one weight per distance field"));
        }
        let goals: Vec<_> = fields.iter().map(|f| &f.get().0).zip(weights).collect();
        Ok(py
            .detach(|| self.0.best(&goals))
            .map_err(query_error)?
            .map(|result| LocationScore {
                point: result.point.into(),
                distances: result.distances,
                total: result.total,
            }))
    }
}

#[pymethods]
impl DistanceField {
    fn at(&self, point: Point) -> PyResult<Option<f64>> {
        self.0.at(point.into()).map_err(query_error)
    }

    #[pyo3(signature = (maximum, *, minimum=0.0))]
    fn within(&self, py: Python<'_>, maximum: f64, minimum: f64) -> PyResult<Region> {
        Region::compute(py, || self.0.within(minimum, maximum))
    }
}
