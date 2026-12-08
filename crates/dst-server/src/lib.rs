//! Native building blocks for the DST room agent.

pub mod agent;
pub mod annotations;
pub mod archive;
mod batch;
mod bounded;
#[cfg(test)]
#[path = "../build_metadata.rs"]
mod build_metadata;
pub mod cli;
pub mod configuration;
pub mod deployment;
pub mod driver;
pub mod events;
pub mod external;
pub mod files;
pub mod host;
pub mod logs;
pub mod lua;
pub mod maps;
pub mod model;
pub mod mods;
pub mod observability;
mod operation;
mod output;
mod permissions;
pub mod policy;
pub mod preloader;
pub mod probe;
pub mod process;
pub mod recovery;
pub mod remote;
pub mod room;
pub mod rooms;
pub mod rpc;
mod saves;
pub mod scripts;
pub mod settings;
pub mod status;
pub mod steam;
pub mod telemetry;
#[cfg(test)]
pub(crate) mod test_support;
pub mod validation;
pub mod worldgen;
pub mod worldgen_batch;

pub(crate) fn hex_lower(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(&mut output, "{byte:02x}");
    }
    output
}

pub(crate) async fn read_http_body<E>(
    mut response: reqwest::Response,
    limit: usize,
    on_transport: impl Fn(reqwest::Error) -> E,
    on_too_large: impl FnOnce() -> E,
) -> Result<Vec<u8>, E> {
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(on_too_large());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(&on_transport)? {
        if chunk.len() > limit.saturating_sub(body.len()) {
            return Err(on_too_large());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

macro_rules! schemas {
    ($($name:ident),* $(,)?) => {
        $(
            #[allow(clippy::all, dead_code)]
            pub(crate) mod $name {
                include!(concat!(env!("OUT_DIR"), "/", stringify!($name), ".rs"));
            }
        )*
    };
}

schemas!(
    room_capnp,
    room_rpc_capnp,
    room_reply_capnp,
    game_reply_capnp,
    host_capnp,
    host_error_capnp,
    host_control_capnp,
    host_stats_capnp,
    host_status_capnp,
    host_info_capnp,
    host_history_capnp,
    host_events_capnp,
    host_coverage_capnp,
);
