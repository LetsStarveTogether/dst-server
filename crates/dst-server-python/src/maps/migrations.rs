use dst_server::{maps, saves::SavedEntity};
use pyo3::prelude::*;

use crate::{deserialize_py, py_error};

use super::Point;

#[pyfunction]
pub(crate) fn map_migrations(
    source_id: &str,
    #[pyo3(from_py_with = deserialize_py)] source: Vec<SavedEntity>,
    target_id: &str,
    #[pyo3(from_py_with = deserialize_py)] target: Vec<SavedEntity>,
) -> PyResult<Vec<(Point, Point)>> {
    Ok(maps::migrations(source_id, &source, target_id, &target)
        .map_err(py_error)?
        .into_iter()
        .map(|[entry, exit]| (entry.into(), exit.into()))
        .collect())
}
