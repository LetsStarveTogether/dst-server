//! Local Cap'n Proto transport. Accepted operations belong to the room dispatcher.

use crate::model::{Envelope, Error};
use crate::room_capnp::room;
use serde_json::Value;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};
use tokio::sync::{Notify, mpsc, oneshot};

pub type Result<T> = std::result::Result<T, Error>;

/// Receiving this message transfers request ownership to the Agent.
pub struct Incoming {
    pub request: Envelope,
    pub reply: oneshot::Sender<Result<Value>>,
}

#[derive(Default)]
struct Queue {
    records: VecDeque<Arc<[u8]>>,
    bytes: usize,
    dropped: u64,
    closed: bool,
}

struct StreamState {
    kind: String,
    queue: Mutex<Queue>,
    available: Notify,
}

#[derive(Clone, Default)]
pub struct EventHub(Arc<Mutex<Vec<Weak<StreamState>>>>);

/// The caller holds the room lock and runs this future inside its Tokio LocalSet.
pub async fn serve(
    path: &Path,
    dispatch: mpsc::Sender<Incoming>,
    events: EventHub,
    mut shutdown: oneshot::Receiver<()>,
) -> Result<()> {
    todo!()
}

enum ClientMessage {
    Call(Vec<u8>, oneshot::Sender<Result<Value>>),
    Describe(oneshot::Sender<Result<Value>>),
    Subscribe(String, oneshot::Sender<Result<Subscription>>),
    Close(oneshot::Sender<()>),
}

/// Sendable client; all native Cap'n Proto capabilities live on one shared LocalSet.
#[derive(Clone)]
pub struct Client {
    requests: mpsc::Sender<ClientMessage>,
}

impl Client {
    pub async fn connect(path: impl AsRef<Path>) -> Result<Self> {
        todo!()
    }

    pub async fn call(&self, request: Envelope) -> Result<Value> {
        todo!()
    }

    pub async fn subscribe(&self, kind: &str) -> Result<Subscription> {
        todo!()
    }
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct Batch {
    pub records: Vec<Value>,
    pub dropped: u64,
    pub closed: bool,
}

enum SubscriptionMessage {
    Next(u16, oneshot::Sender<Result<Batch>>),
    Close(oneshot::Sender<Result<()>>),
}

#[derive(Clone)]
pub struct Subscription {
    requests: mpsc::Sender<SubscriptionMessage>,
}
