//! A room's lock travels with a submitted job, including after caller cancellation.

use std::{
    collections::{BTreeMap, BTreeSet, btree_map::Entry},
    future::pending,
    sync::atomic::Ordering,
};

use tokio::{
    sync::{Mutex, OnceCell, OwnedMutexGuard},
    time::Instant,
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};

use super::*;
use crate::host::{
    RoomOutcome as HostOutcome,
    batch::{Batch, Interruption, serialize_result},
};

#[derive(Debug, Serialize)]
pub struct RoomOutcome<T> {
    pub room_id: RoomId,
    pub state: OutcomeState,
    /// None means that acceptance is unknown. Dispatch alone is not a receipt.
    pub submitted: Option<bool>,
    #[serde(serialize_with = "serialize_result", bound(serialize = "T: Serialize"))]
    pub result: Result<T>,
}

impl<T> RoomOutcome<T> {
    pub(super) fn map<U>(
        node: &str,
        row: HostOutcome<U>,
        decode: impl FnOnce(U) -> Result<T>,
    ) -> Self {
        let row = row.and_then(decode);
        Self {
            room_id: RoomId {
                node: node.into(),
                number: row.number,
            },
            state: row.state,
            submitted: row.submitted,
            result: row.result,
        }
    }
}

type RoomLocks = BTreeMap<RoomId, Arc<Mutex<()>>>;

#[derive(Clone, Default)]
pub(super) struct Queue {
    locks: Arc<std::sync::Mutex<RoomLocks>>,
    jobs: TaskTracker,
}

impl Queue {
    pub(super) async fn wait(&self) {
        self.jobs.close();
        self.jobs.wait().await;
    }

    async fn lock(&self, id: &RoomId) -> OwnedMutexGuard<()> {
        let lock = {
            let mut rooms = self.locks.lock().unwrap();
            rooms.entry(id.clone()).or_default().clone()
        };
        lock.lock_owned().await
    }

    // Acquire overlapping room sets in the same order.
    async fn lock_rooms(&self, node: &str, numbers: &BTreeSet<u16>) -> Vec<OwnedMutexGuard<()>> {
        let mut guards = Vec::with_capacity(numbers.len());
        for &number in numbers {
            let id = RoomId {
                node: node.into(),
                number,
            };
            guards.push(self.lock(&id).await);
        }
        guards
    }

    async fn submit<T: Send + 'static>(
        &self,
        job: impl Future<Output = Result<T>> + Send + 'static,
    ) -> Result<T> {
        self.jobs
            .spawn(job)
            .await
            .map_err(|_| Error::new(ErrorCode::Unknown, "host task ended without a result"))?
    }

    async fn run<T: Send + 'static>(
        &self,
        room_id: &RoomId,
        job: impl Future<Output = Result<T>> + Send + 'static,
    ) -> Result<T> {
        let _pending = self.jobs.token();
        let guard = self.lock(room_id).await;
        self.submit(async move {
            let _held = guard;
            job.await
        })
        .await
    }
}

struct BatchRequest {
    node: Node,
    operation: HostOperation,
    reload: OnceCell<Result<()>>,
}

pub struct Manager {
    nodes: BTreeMap<String, Node>,
    queue: Queue,
    pub defaults: Defaults,
}

impl Manager {
    pub fn new(nodes: impl IntoIterator<Item = Node>) -> Result<Self> {
        Self::new_with(nodes, Defaults::default())
    }

    pub fn new_with(nodes: impl IntoIterator<Item = Node>, defaults: Defaults) -> Result<Self> {
        let mut registry = BTreeMap::new();
        for node in nodes {
            if registry.insert(node.node().to_owned(), node).is_some() {
                return Err(Error::invalid("node", "duplicate node name"));
            }
        }
        Ok(Self {
            nodes: registry,
            queue: Queue::default(),
            defaults,
        })
    }

    pub(super) fn single(node: Node, queue: &Queue) -> Self {
        Self {
            defaults: node.defaults(),
            nodes: BTreeMap::from([(node.node().to_owned(), node)]),
            queue: queue.clone(),
        }
    }

    /// Wait for queued and dispatched operations, including jobs whose caller left.
    pub async fn wait(&self) {
        self.queue.wait().await;
    }

    fn node(&self, name: &str) -> Result<&Node> {
        self.nodes
            .get(name)
            .ok_or_else(|| Error::invalid("node", "unregistered node"))
    }

    fn room(&self, id: &RoomId) -> Result<&Node> {
        id.validate()?;
        self.node(&id.node)
    }

    fn local(&self, id: &RoomId) -> Result<LocalHost> {
        match self.room(id)? {
            Node::Local(host) => Ok(host.clone()),
            Node::Remote(_) => Err(Error::new(
                ErrorCode::Unsupported,
                "local room operation only",
            )),
        }
    }

    pub async fn operate<O: Operation>(&self, room_id: &RoomId, operation: O) -> Result<O::Output> {
        let node = self.room(room_id)?.clone();
        let request = node.prepare(&operation, self.defaults)?;
        let number = room_id.number;
        O::decode(
            self.queue
                .run(room_id, async move {
                    node.dispatch(number, &request, &AtomicBool::default(), &OnceCell::new())
                        .await
                })
                .await?,
        )
    }

    pub async fn batch<O: Operation>(
        &self,
        targets: &[RoomId],
        operation: O,
    ) -> Result<Vec<RoomOutcome<O::Output>>> {
        self.batch_with(targets, operation, BatchOptions::default())
            .await
    }

    pub async fn batch_with<O: Operation>(
        &self,
        targets: &[RoomId],
        operation: O,
        options: BatchOptions,
    ) -> Result<Vec<RoomOutcome<O::Output>>> {
        self.batch_cancellable(targets, operation, options, pending())
            .await
    }

    /// Snapshot in input order on cancellation or expiry. Use wait() to drain
    /// dispatched jobs. Never retry an unknown change without checking the host.
    pub async fn batch_cancellable<O: Operation>(
        &self,
        targets: &[RoomId],
        operation: O,
        options: BatchOptions,
        cancel: impl Future<Output = ()>,
    ) -> Result<Vec<RoomOutcome<O::Output>>> {
        let start = Instant::now();
        if targets.len() > 1024 {
            return Err(Error::invalid("targets", "at most 1024 rooms are allowed"));
        }
        let mut options = self.defaults.batch(options);
        let mut unique = BTreeSet::new();
        let mut requests = BTreeMap::new();
        for id in targets {
            let node = self.room(id)?;
            if !unique.insert(id) {
                return Err(Error::invalid("targets", "duplicate room in batch"));
            }
            if let Entry::Vacant(slot) = requests.entry(node.node()) {
                slot.insert(Arc::new(BatchRequest {
                    node: node.clone(),
                    operation: node.prepare(&operation, self.defaults)?,
                    reload: OnceCell::new(),
                }));
            }
        }
        match requests.values().next() {
            None => operation.request(self.defaults.lifecycle()).validate()?,
            Some(request) if requests.len() == 1 => {
                options = request.node.defaults().batch(options)
            }
            _ => {}
        }
        let mutating = requests.values().any(|r| r.operation.mutating());
        let batch = Batch::new(start, options, mutating)?;
        let _pending = self.queue.jobs.token();
        let inputs = targets.iter().map(|id| {
            let request = requests[id.node.as_str()].clone();
            (id.number, async move {
                (id.number, request, self.queue.lock(id).await)
            })
        });
        let rows = batch
            .run(
                inputs,
                cancel,
                false,
                |(number, request, guard), submitted| {
                    let job = async move {
                        let _held = guard;
                        let reply = request
                            .node
                            .dispatch(number, &request.operation, &submitted, &request.reload)
                            .await?;
                        submitted.store(true, Ordering::Release);
                        Ok(reply)
                    };
                    async move { O::decode(self.queue.submit(job).await?) }
                },
            )
            .await;
        Ok(rows
            .into_iter()
            .zip(targets)
            .map(|(row, id)| RoomOutcome::map(&id.node, row, Ok))
            .collect())
    }

    /// Keep node failures separate from the per-room results on other nodes.
    pub async fn list_rooms(
        &self,
    ) -> Result<BTreeMap<String, Result<Vec<RoomOutcome<HostStatus>>>>> {
        let _pending = self.queue.jobs.token();
        let (concurrency, _) = self.defaults.batch.resolve(false)?;
        let queries = self.nodes.iter().map(|(name, node)| async move {
            let numbers = {
                let rooms = self.queue.locks.lock().unwrap();
                rooms
                    .keys()
                    .filter(|id| &id.node == name)
                    .map(|id| id.number)
                    .collect()
            };
            let _held = self.queue.lock_rooms(name, &numbers).await;
            (name.clone(), node.list().await)
        });
        Ok(crate::batch::collect(queries, concurrency)
            .await
            .into_iter()
            .collect())
    }

    pub async fn get_config(&self, room_id: &RoomId) -> Result<ClusterConfig> {
        let host = self.local(room_id)?;
        let number = room_id.number;
        self.queue
            .run(room_id, async move { host.get_config(number).await })
            .await
    }

    pub async fn replace_config(
        &self,
        room_id: &RoomId,
        source: impl ConfigSource,
    ) -> Result<ClusterConfig> {
        let host = self.local(room_id)?;
        let number = room_id.number;
        let config = source.cluster_config()?;
        self.queue
            .run(
                room_id,
                async move { host.replace_config(number, config).await },
            )
            .await
    }

    pub async fn patch_config(&self, room_id: &RoomId, settings: &ClusterSettings) -> Result<()> {
        let host = self.local(room_id)?;
        let number = room_id.number;
        let settings = settings.clone();
        self.queue
            .run(room_id, async move {
                host.patch_config(number, &settings).await
            })
            .await
    }

    pub async fn diagnose(&self, room_id: &RoomId) -> Result<Diagnosis> {
        self.operate(room_id, Diagnose).await
    }

    pub async fn create(&self, room_id: &RoomId, source: impl RoomSource) -> Result<RoomSpec> {
        let host = self.local(room_id)?;
        let number = room_id.number;
        let spec = source.room_spec()?;
        self.queue
            .run(room_id, async move { host.create(number, spec).await })
            .await
    }

    pub async fn deploy(&self, room_id: &RoomId) -> Result<RoomInfo> {
        let node = self.room(room_id)?.clone();
        let number = room_id.number;
        self.queue
            .run(room_id, async move {
                match node {
                    Node::Local(host) => host.deploy(number).await,
                    Node::Remote(host) => host.deploy(number).await,
                }
            })
            .await
    }

    pub async fn provision<S: RoomSource + Clone>(
        &self,
        node: &str,
        rooms: &[(u16, S)],
    ) -> Result<Vec<RoomOutcome<RoomSpec>>> {
        self.provision_with(node, rooms, BatchOptions::default())
            .await
    }

    pub async fn provision_with<S: RoomSource + Clone>(
        &self,
        node: &str,
        rooms: &[(u16, S)],
        options: BatchOptions,
    ) -> Result<Vec<RoomOutcome<RoomSpec>>> {
        let start = Instant::now();
        let Node::Local(host) = self.node(node)? else {
            return Err(Error::new(
                ErrorCode::Unsupported,
                "remote provisioning requires node-side deploy",
            ));
        };
        let options = host.defaults.batch(self.defaults.batch(options));
        let batch = Batch::new(start, options, true)?;
        let definitions = definitions(rooms)?;
        let host = host.host.clone();
        let (numbers, ports) = host.validate_provision(&definitions)?;
        let _pending = self.queue.jobs.token();
        let guards = tokio::select! {
            _ = batch.expired() => {
                return Ok(definitions.into_iter().map(|room| {
                    let row = HostOutcome::interrupted(room.number, Some(false), Interruption::Timeout);
                    RoomOutcome::map(node, row, Ok)
                }).collect());
            },
            held = self.queue.lock_rooms(node, &numbers) => held,
        };
        let cancelled = CancellationToken::new();
        let _cancel_on_drop = cancelled.clone().drop_guard();
        let rows = self
            .queue
            .submit(async move {
                let _held = guards;
                Ok(host
                    .provision_validated(&definitions, &ports, batch, cancelled.cancelled())
                    .await)
            })
            .await?;
        Ok(rows
            .into_iter()
            .map(|row| RoomOutcome::map(node, row, |room| Ok(room.into())))
            .collect())
    }

    pub async fn export(&self, room_id: &RoomId) -> Result<ClusterArchive> {
        self.export_with(room_id, ExportOptions::default()).await
    }

    pub async fn export_with(
        &self,
        room_id: &RoomId,
        options: ExportOptions,
    ) -> Result<ClusterArchive> {
        let host = self.room(room_id)?.clone();
        let number = room_id.number;
        self.queue
            .run(room_id, async move { host.export(number, options).await })
            .await
    }

    pub async fn read_history(
        &self,
        node: &str,
        selection: HistorySelection,
    ) -> Result<HistoryPage> {
        self.read_history_with(node, selection, HistoryOptions::default())
            .await
    }

    pub async fn read_history_with(
        &self,
        node: &str,
        selection: HistorySelection,
        mut options: HistoryOptions,
    ) -> Result<HistoryPage> {
        options.page_size = options.page_size.or(self.defaults.history_page_size);
        options.timeout = options.timeout.or(self.defaults.history_timeout);
        let host = self.node(node)?;
        selection.validate()?;
        let _pending = self.queue.jobs.token();
        let _held = self.queue.lock_rooms(node, &selection.rooms).await;
        host.history(selection, options).await
    }
}
