use dst_server::events::coverage::CoverageBody;
use pyo3::{exceptions::PyValueError, prelude::*};

use crate::{PyJson, from_python, py_error};

#[pyfunction]
pub(super) fn event_capture(name: &str) -> PyResult<(PyJson, &'static [&'static str])> {
    let (profile, hooks) = dst_server::events::types::capture_requirements(name)
        .ok_or_else(|| PyValueError::new_err("unknown gameplay event"))?;
    Ok((PyJson::serialize(profile)?, hooks))
}

#[pyfunction]
pub(super) fn event_names() -> Vec<&'static str> {
    dst_server::events::EVENT_NAMES.to_vec()
}

/// Validate a Python value against the native game event schema.
///
/// Unsupported Python types and non-string object keys raise TypeError.
/// Nonfinite numbers and values over the JSON conversion limits raise ValueError.
/// The native validator raises DstError when converted JSON violates the event schema.
///
/// Returns:
///     A validated copy of the game event.
#[pyfunction]
pub(super) fn validate_event(py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<PyJson> {
    let value = from_python(value)?;
    py.detach(|| dst_server::events::validate(&value))
        .map_err(py_error)?;
    Ok(PyJson(value))
}

#[pyfunction]
pub(super) fn validate_coverage(value: &Bound<'_, PyAny>) -> PyResult<()> {
    if CoverageBody::valid(&from_python(value)?) {
        Ok(())
    } else {
        Err(PyValueError::new_err("invalid telemetry coverage body"))
    }
}
