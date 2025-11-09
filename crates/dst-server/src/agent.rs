//! The room Agent owns policies and recovery across individual client lifetimes.

use crate::driver::DriverOptions;
use anyhow::Result;
use std::path::PathBuf;

pub struct Options {
    pub cluster: PathBuf,
    pub executable: PathBuf,
    pub socket: Option<PathBuf>,
    pub driver: DriverOptions,
}

/// Return 75 only after a failed container's game children have been reaped.
/// The outer LocalSet is shared with the Cap'n Proto server.
pub async fn run(options: Options) -> Result<u8> {
    todo!()
}
