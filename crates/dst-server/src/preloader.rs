//! Native snapshot inspection and fixed-target recovery while the whole room is stopped.

use crate::model::Result;
use crate::recovery::{Catalogs, FixedTarget};
use crate::room::Room;
use std::sync::Arc;
use std::time::Duration;

/// A cancelled caller stops waiting; native children are killed, reaped and drained
/// before the background owner releases the room's mutation permit.
pub async fn catalog(room: Arc<Room>, duration: Duration) -> Result<Catalogs> {
    todo!()
}

/// Every mutation uses the already-durable target; each verified native receipt
/// is persisted before the next shard is allowed to change its snapshots.
pub async fn apply(room: Arc<Room>, target: FixedTarget, duration: Duration) -> Result<()> {
    todo!()
}
