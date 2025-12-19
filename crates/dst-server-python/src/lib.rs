use pyo3::{exceptions::PyException, prelude::*};

pyo3::create_exception!(_native, DstError, PyException);

#[pymodule]
fn _native(module: &Bound<'_, PyModule>) -> PyResult<()> {
    todo!()
}
