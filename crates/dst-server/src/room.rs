//! One room owns every configured shard and each accepted operation until completion.

use crate::{
    configuration::Cluster,
    driver::{Driver, DriverOptions},
    files::RoomLock,
    model::*,
    rpc::EventHub,
    telemetry::{LogExporter, StreamLossCounters},
};
use serde_json::Value;
use std::{
    collections::{BTreeMap, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, AtomicU64},
    },
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore, watch};

pub struct StoppedOperation {
    room: Arc<Room>,
    _permit: OwnedSemaphorePermit,
}

pub struct Room {
    directory: PathBuf,
    executable: PathBuf,
    runtime: Mutex<Option<tokio::runtime::Handle>>,
    lock: Mutex<Option<RoomLock>>,
    cluster: Mutex<Cluster>,
    options: Mutex<DriverOptions>,
    ports: Mutex<BTreeMap<String, u16>>,
    drivers: Mutex<BTreeMap<String, Driver>>,
    status: watch::Sender<RoomStatus>,
    mutation: Arc<Semaphore>,
    requests: Arc<Semaphore>,
    interrupted: watch::Sender<u64>,
    restart_required: AtomicBool,
    shutdown_pending: AtomicU64,
    resource: Mutex<serde_json::Map<String, Value>>,
    events: EventHub,
    exporter: Mutex<Option<Arc<LogExporter>>>,
    observability: Mutex<Option<Arc<crate::observability::Observability>>>,
    output: LocalOutput,
    losses: Arc<StreamLossCounters>,
    relays: Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl Room {
    pub fn open(
        directory: impl AsRef<Path>,
        executable: impl AsRef<Path>,
        options: DriverOptions,
        events: EventHub,
    ) -> Result<Arc<Self>> {
        todo!()
    }

    pub fn status(&self) -> RoomStatus {
        todo!()
    }

    pub async fn invoke(self: &Arc<Self>, envelope: Envelope) -> Result<Value> {
        todo!()
    }

    pub async fn shutdown(self: &Arc<Self>) -> Result<StopResult> {
        todo!()
    }
}

#[derive(Clone)]
struct LocalOutput {
    shared: Arc<(Mutex<OutputQueue>, Condvar)>,
    finished: watch::Receiver<bool>,
}

#[derive(Default)]
struct OutputQueue {
    records: VecDeque<Vec<u8>>,
    bytes: usize,
    closed: bool,
    dropped: u64,
    written: u64,
}
