use std::{io::Seek, rc::Rc};

use anyhow::{Result, ensure};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt},
    sync::{Mutex, MutexGuard},
    task::spawn_blocking,
};

use crate::{
    archive::ClusterArchive,
    host_capnp::{archive, download},
    model::{Error, ErrorCode},
};

const MAX_ARCHIVE_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const CHUNK_BYTES: u64 = 256 * 1024;

fn check_length(length: u64) -> Result<()> {
    ensure!(
        (1..=MAX_ARCHIVE_BYTES).contains(&length),
        Error::new(ErrorCode::Overflow, "invalid archive length")
    );
    Ok(())
}

struct Transfer {
    file: File,
    remaining: u64,
    _slot: MutexGuard<'static, ()>,
}

struct ArchiveServer {
    active: Mutex<Option<Transfer>>,
}

impl archive::Server for ArchiveServer {
    async fn next(
        self: Rc<Self>,
        _: archive::NextParams,
        mut results: archive::NextResults,
    ) -> capnp::Result<()> {
        let mut active = self
            .active
            .try_lock()
            .map_err(|_| capnp::Error::overloaded("archive already has a pending read".into()))?;
        // Cancellation or a failed read must close the transfer and release the slot.
        let mut transfer = active
            .take()
            .ok_or_else(|| capnp::Error::failed("archive transfer closed".into()))?;
        let size = transfer.remaining.min(CHUNK_BYTES);
        transfer
            .file
            .read_exact(results.get().init_chunk(size as u32))
            .await?;
        transfer.remaining -= size;
        if transfer.remaining > 0 {
            *active = Some(transfer);
        }
        Ok(())
    }
}

pub(super) fn publish(
    mut value: ClusterArchive,
    transfer: MutexGuard<'static, ()>,
    mut out: download::Builder<'_>,
) -> Result<archive::Client> {
    let length = value.file_mut().metadata()?.len();
    check_length(length)?;
    value.file_mut().rewind()?;
    out.set_filename(value.filename.as_str());
    out.set_length(length);
    Ok(capnp_rpc::new_client(ArchiveServer {
        active: Mutex::new(Some(Transfer {
            file: File::from_std(value.into_file()),
            remaining: length,
            _slot: transfer,
        })),
    }))
}

pub(super) async fn receive(
    input: download::Reader<'_>,
    archive: archive::Client,
) -> Result<ClusterArchive> {
    let mut remaining = input.get_length();
    check_length(remaining)?;
    let filename = input.get_filename()?;
    ensure!(filename.len() <= 255, "archive filename too long");
    let filename = filename.to_string()?;
    let (received, mut file) = spawn_blocking(move || -> Result<_> {
        let file = tempfile::tempfile()?;
        // Validate the name before requesting data. The duplicate shares the file offset.
        let received = ClusterArchive::from_file(filename, file.try_clone()?)?;
        Ok((received, File::from_std(file)))
    })
    .await??;
    while remaining > 0 {
        let response = archive.next_request().send().promise.await?;
        let chunk = response.get()?.get_chunk()?;
        ensure!(
            chunk.len() as u64 == remaining.min(CHUNK_BYTES),
            "invalid archive chunk length"
        );
        file.write_all(chunk).await?;
        remaining -= chunk.len() as u64;
    }
    file.flush().await?;
    file.rewind().await?;
    Ok(received)
}

#[cfg(test)]
mod tests {
    use super::*;
    use capnp::message::Builder;
    use std::io::{Read, Write};
    use tokio::task::LocalSet;

    fn source(bytes: &[u8]) -> Result<ClusterArchive> {
        let mut file = crate::archive::memory_file()?;
        file.write_all(bytes)?;
        ClusterArchive::from_file("洞穴.7z".into(), file)
    }

    #[tokio::test]
    async fn download_rewinds_and_releases_the_slot_after_the_last_chunk() -> Result<()> {
        static SLOT: Mutex<()> = Mutex::const_new(());
        LocalSet::new()
            .run_until(async {
                let bytes: Vec<u8> = (0..=250).cycle().take(CHUNK_BYTES as usize + 37).collect();
                let mut value = source(&bytes)?;
                value.file_mut().read_exact(&mut [0])?;
                let mut message = Builder::new_default();
                let client = publish(value, SLOT.try_lock()?, message.init_root())?;
                assert!(SLOT.try_lock().is_err());
                let mut received = receive(message.get_root_as_reader()?, client.clone()).await?;
                assert!(SLOT.try_lock().is_ok());
                assert!(client.next_request().send().promise.await.is_err());
                assert_eq!(received.filename, "洞穴.7z");
                let mut actual = Vec::new();
                received.file_mut().read_to_end(&mut actual)?;
                assert_eq!(actual, bytes);
                Ok(())
            })
            .await
    }

    #[tokio::test]
    async fn invalid_headers_leave_the_body_unread_and_drop_releases_the_slot() -> Result<()> {
        static SLOT: Mutex<()> = Mutex::const_new(());
        LocalSet::new()
            .run_until(async {
                let mut message = Builder::new_default();
                let mut header = message.init_root::<download::Builder<'_>>();
                let bytes = vec![0xab; CHUNK_BYTES as usize + 1];
                let client = publish(source(&bytes)?, SLOT.try_lock()?, header.reborrow())?;
                for (name, length) in [
                    ("../room.7z", 1),
                    ("a\\b.7z", 1),
                    ("nul.7z", 1),
                    ("room.7z", 0),
                    ("room.7z", MAX_ARCHIVE_BYTES + 1),
                ] {
                    header.set_filename(name);
                    header.set_length(length);
                    assert!(
                        receive(header.reborrow_as_reader(), client.clone())
                            .await
                            .is_err()
                    );
                }
                let first = client.next_request().send().promise.await?;
                assert_eq!(first.get()?.get_chunk()?, &bytes[..CHUNK_BYTES as usize]);
                assert!(SLOT.try_lock().is_err());
                drop(client);
                assert!(SLOT.try_lock().is_ok());
                Ok(())
            })
            .await
    }

    #[tokio::test]
    async fn reject_short_and_oversized_chunks() -> Result<()> {
        struct Chunk(u32);
        impl archive::Server for Chunk {
            async fn next(
                self: Rc<Self>,
                _: archive::NextParams,
                mut results: archive::NextResults,
            ) -> capnp::Result<()> {
                results.get().init_chunk(self.0);
                Ok(())
            }
        }
        LocalSet::new()
            .run_until(async {
                let mut message = Builder::new_default();
                let mut header = message.init_root::<download::Builder<'_>>();
                header.set_filename("room.7z");
                for (length, size) in [(1, 0), (2, 1), (1, 2), (CHUNK_BYTES + 1, CHUNK_BYTES + 1)] {
                    header.set_length(length);
                    let client = capnp_rpc::new_client(Chunk(size as u32));
                    assert!(receive(header.reborrow_as_reader(), client).await.is_err());
                }
                Ok(())
            })
            .await
    }
}
