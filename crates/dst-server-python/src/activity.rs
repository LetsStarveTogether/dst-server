use dst_server::{LocalHost, Manager, RemoteHost, management::Node};
use pyo3::prelude::*;
use pyo3_async_runtimes::tokio::future_into_py;
use std::path::PathBuf;

use crate::{
    PyJson, deserialize_py,
    host::{Host, room_number},
    py_error, remote,
};

fn node(host: &Bound<'_, PyAny>) -> PyResult<Node> {
    if let Ok(local) = host.cast::<Host>() {
        Ok(LocalHost::from(local.borrow().inner.clone()).into())
    } else {
        let host = host.cast::<remote::RemoteHost>()?.borrow();
        Ok(RemoteHost::from(host.inner.as_ref().clone()).into())
    }
}

#[pyfunction]
pub(super) fn get_player_stats<'py>(
    py: Python<'py>,
    hosts: Vec<(String, Bound<'py, PyAny>)>,
    survivor_id: String,
    options: &Bound<'_, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let nodes = hosts
        .iter()
        .map(|(name, h)| {
            Ok(match node(h)? {
                Node::Local(host) => host.with_node(name).map_err(py_error)?.into(),
                remote => remote,
            })
        })
        .collect::<PyResult<Vec<Node>>>()?;
    let manager = Manager::new(nodes).map_err(py_error)?;
    let options = deserialize_py(options)?;
    future_into_py(py, async move {
        PyJson::serialize(
            manager
                .get_player_stats_with(&survivor_id, options)
                .await
                .map_err(py_error)?,
        )
    })
}

#[pyfunction]
pub(super) fn read_activity<'py>(
    py: Python<'py>,
    host: &Bound<'_, PyAny>,
    #[pyo3(from_py_with = room_number)] number: u16,
    options: &Bound<'_, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let host = node(host)?;
    let options = deserialize_py(options)?;
    future_into_py(py, async move {
        let page = match host {
            Node::Local(h) => h.read_activity_with(number, options).await,
            Node::Remote(h) => h.read_activity_with(number, options).await,
        };
        PyJson::serialize(page.map_err(py_error)?)
    })
}

#[pyfunction]
pub(super) fn backup_activity<'py>(
    py: Python<'py>,
    host: &Bound<'_, PyAny>,
    #[pyo3(from_py_with = room_number)] number: u16,
    destination: PathBuf,
) -> PyResult<Bound<'py, PyAny>> {
    let host = node(host)?;
    future_into_py(py, async move {
        match host {
            Node::Local(h) => h.backup_activity(number, destination).await,
            Node::Remote(h) => h.backup_activity(number, destination).await,
        }
        .map_err(py_error)
    })
}

#[pyfunction]
pub(super) fn restore_activity<'py>(
    py: Python<'py>,
    host: PyRef<'_, Host>,
    #[pyo3(from_py_with = room_number)] number: u16,
    source: PathBuf,
) -> PyResult<Bound<'py, PyAny>> {
    let host = host.inner.clone();
    future_into_py(py, async move {
        host.restore_activity(number, source)
            .await
            .map_err(py_error)
    })
}
