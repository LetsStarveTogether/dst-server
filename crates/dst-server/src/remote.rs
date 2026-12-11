//! One Host operation per mutually authenticated Cap'n Proto connection.
//! Only the server chooses files and unit paths.

macro_rules! wire_enum {
    ($domain:path, $wire:path, $($variant:ident),+ $(,)?) => {
        impl From<$domain> for $wire {
            fn from(value: $domain) -> Self {
                use $domain as Input;
                match value { $(Input::$variant => Self::$variant),+ }
            }
        }
        impl From<$wire> for $domain {
            fn from(value: $wire) -> Self {
                use $wire as Input;
                match value { $(Input::$variant => Self::$variant),+ }
            }
        }
    }
}

pub(crate) use wire_enum;

mod archive;
mod client;
mod command;
mod control;
mod failure;
mod history;
mod info;
mod reply;
mod server;
mod service;
pub(crate) mod stats;
pub(crate) mod status;
mod tls;

use crate::{
    archive::ClusterArchive,
    history::{HistoryPage, HistoryQuery},
    host::{ExportOptions, HostOperation, HostReply, RoomOutcome},
    model::{self, Error, ErrorCode, PublicError},
    rooms::{MAX_ROOM_SLOT, RoomInfo},
};
use anyhow::{Result, ensure};
use std::time::Duration;
use tokio::sync::{Mutex, MutexGuard};

pub use client::HostClient;
pub use server::HostServer;
pub(crate) use service::OPERATIONS;
pub use service::{Deployment, Service};
pub use tls::Credentials;

const VERSION: u16 = 1;
const MAX_REPLY: usize = 32 * 1024 * 1024;
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const QUEUE_TIMEOUT: Duration = Duration::from_secs(30);
const REDACTED: &str = "diagnostics withheld by host";

pub(crate) fn text(input: capnp::Result<capnp::text::Reader<'_>>) -> Result<String> {
    Ok(input?.to_str()?.to_owned())
}

pub(crate) fn optional_text(
    present: bool,
    value: capnp::Result<capnp::text::Reader<'_>>,
) -> Result<Option<String>> {
    present.then(|| text(value)).transpose()
}

pub(crate) fn room(number: u16) -> Result<u16> {
    ensure!(
        number <= MAX_ROOM_SLOT,
        Error::invalid("number", "room number must be in 000-299")
    );
    Ok(number)
}

enum Command {
    Stats {
        query: crate::activity::StatsQuery,
    },
    Activity {
        number: u16,
        options: Box<crate::activity::ActivityOptions>,
    },
    BackupActivity {
        number: u16,
    },
    List,
    Operate {
        number: u16,
        request: Box<HostOperation>,
    },
    Deploy {
        number: u16,
    },
    History {
        query: Box<HistoryQuery>,
    },
    Export {
        number: u16,
        options: ExportOptions,
    },
}

enum Response<A = ClusterArchive> {
    Stats(crate::activity::HostStats),
    Activity(crate::activity::ActivityPage),
    List(Vec<RoomOutcome>),
    Operation(HostReply),
    Deployed(RoomInfo),
    History(Box<HistoryPage>),
    Archive(A),
}

type ServerResponse = Response<(ClusterArchive, MutexGuard<'static, ()>)>;

// The compressed archive stays resident until the last byte is sent.
fn transfer_slot() -> model::Result<MutexGuard<'static, ()>> {
    static TRANSFER: Mutex<()> = Mutex::const_new(());
    TRANSFER.try_lock().map_err(|_| {
        Error::new(ErrorCode::Busy, "another archive transfer is active").with_public(PublicError {
            submitted: Some(false),
            ..Default::default()
        })
    })
}

pub(crate) fn validate_node(node: &str) -> Result<()> {
    model::identifier("node", node)?;
    ensure!(node.trim() == node, "node has surrounding whitespace");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[tokio::test]
    async fn active_download_limits_only_exports() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let host = crate::host::Host::new(dir.path(), dir.path().join("units"));
        let cluster = crate::rooms::Catalog::lst().validated_template(
            "pure_survival",
            7,
            Some("fixture"),
            None,
            None,
        )?;
        host.rooms.save(&crate::rooms::Room::new(7, cluster)?)?;
        let service = Service::new(
            Arc::new(host),
            Some(vec![7]),
            vec!["export".into(), "list".into()],
            None,
        )?;
        let export = || Command::Export {
            number: 7,
            options: ExportOptions {
                compression_level: 1,
                ..Default::default()
            },
        };
        let download = service.dispatch(export()).await?;
        assert!(matches!(download, Response::Archive(..)));
        let error = service.dispatch(export()).await.err().unwrap();
        assert_eq!(error.code, ErrorCode::Busy);
        assert_eq!(error.public().unwrap().submitted, Some(false));
        assert!(
            matches!(service.dispatch(Command::List).await?, Response::List(rows) if rows.is_empty())
        );
        drop(download);
        assert!(matches!(
            service.dispatch(export()).await?,
            Response::Archive(..)
        ));
        Ok(())
    }
}
