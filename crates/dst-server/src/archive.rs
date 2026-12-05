//! Native save imports, exports in memory, and cancellable multipart uploads.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Cursor, Seek};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use anyhow::{Context, Result, ensure};
use object_store::aws::{AmazonS3Builder, AmazonS3ConfigKey};
use object_store::client::{
    ClientConfigKey, ClientOptions, HttpClient, HttpConnector, ReqwestConnector,
};
use object_store::{Attribute, Attributes, ObjectStore, PutMultipartOptions};
use serde::{Deserialize, Serialize};
use sevenz_turbo::encoder_options::Lzma2Options;
use sevenz_turbo::{ArchiveEntry, ArchiveWriter};
use tokio::io::AsyncReadExt;
use tokio::sync::{Semaphore, SemaphorePermit, watch};

use crate::Proxy;
use crate::files::RoomReader;
use crate::rooms::RoomStore;
mod configuration;
mod importing;
mod native;
mod reader;

pub(crate) use configuration::{inherit_server, read_config};
pub(crate) use importing::RoomArchive;
pub use importing::{ImportLevel, ImportSource, ImportedCluster};
pub use native::encode_klei_id;
use native::validate_path;
pub(crate) use native::{
    decode_klei_id, directory_shards, memory_shards, read_preset, require_preset, sanitize_ini,
    sdk_entry, validate_files, world_presets,
};
pub(crate) use reader::Format;

pub const MAX_ARCHIVE_BYTES: u64 = native::MAX_BYTES;
pub const DEFAULT_COMPRESSION_LEVEL: u32 = 9;
const PART_BYTES: usize = 8 * 1024 * 1024;
static COMPRESSION: Semaphore = Semaphore::const_new(1);

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ExportOptions {
    /// Top-level directory in the archive. Client slots use `Cluster_<number>`.
    pub archive_root: Option<String>,
    pub client_compatible: bool,
    pub configuration: Option<crate::config::ClusterConfig>,
    pub compression_level: u32,
}

impl Default for ExportOptions {
    fn default() -> Self {
        Self {
            archive_root: None,
            client_compatible: false,
            configuration: None,
            compression_level: DEFAULT_COMPRESSION_LEVEL,
        }
    }
}

/// Normalize one directory or archive for an explicit import, without publishing any files.
pub async fn import_cluster(source: impl Into<ImportSource>) -> crate::Result<ImportedCluster> {
    Ok(importing::import_cluster(source.into()).await?)
}

/// Restore game progress and runtime settings to a stopped room.
pub async fn restore(
    source: impl Into<ImportSource>,
    destination: impl AsRef<Path>,
) -> crate::Result<crate::config::ClusterConfig> {
    restore_with(source, destination, ImportLevel::default()).await
}

pub async fn restore_with(
    source: impl Into<ImportSource>,
    destination: impl AsRef<Path>,
    level: ImportLevel,
) -> crate::Result<crate::config::ClusterConfig> {
    let imported = import_cluster(source).await?;
    let destination = destination.as_ref().to_owned();
    tokio::task::spawn_blocking(move || imported.restore_with(destination, level))
        .await
        .context("restore worker stopped")?
}

pub async fn export(rooms: &RoomStore, number: u16) -> crate::Result<ClusterArchive> {
    export_with(rooms, number, ExportOptions::default()).await
}

pub async fn export_with(
    rooms: &RoomStore,
    number: u16,
    options: ExportOptions,
) -> crate::Result<ClusterArchive> {
    Ok(export_room(rooms, number, options).await?)
}

pub async fn upload(archive: ClusterArchive, options: S3Options) -> crate::Result<UploadResult> {
    upload_with(archive, options, "", None).await
}

pub async fn upload_with(
    archive: ClusterArchive,
    options: S3Options,
    object_prefix: &str,
    url_prefix: Option<&str>,
) -> crate::Result<UploadResult> {
    let task = archive.start_upload(options.build()?, object_prefix, url_prefix)?;
    Ok(task.wait().await?)
}

/// Native files captured in memory while the game may continue saving.
pub struct PreparedArchive {
    filename: String,
    archive_root: String,
    compression_level: u32,
    entries: BTreeMap<PathBuf, Vec<u8>>,
}

pub struct ClusterArchive {
    pub filename: String,
    file: File,
}

impl ClusterArchive {
    pub fn from_file(filename: String, mut file: File) -> Result<Self> {
        ensure!(
            Path::new(&filename).components().count() == 1,
            "archive filename must be a single path component"
        );
        validate_path(Path::new(&filename))?;
        let meta = file.metadata()?;
        ensure!(meta.is_file(), "archive stream must be a regular file");
        ensure!(
            meta.len() <= MAX_ARCHIVE_BYTES,
            "archive exceeds the byte limit"
        );
        file.rewind()?;
        Ok(Self { filename, file })
    }
    /// Reopen an owned anonymous file with an independent seek position.
    pub fn try_clone(&self) -> Result<Self> {
        Ok(Self {
            filename: self.filename.clone(),
            file: File::open(format!("/proc/self/fd/{}", self.file.as_raw_fd()))
                .context("reopen archive")?,
        })
    }

    /// Publish the complete archive without replacing any existing destination.
    pub fn save(&self, path: impl AsRef<Path>) -> crate::Result<()> {
        let path = path.as_ref();
        // file_name strips trailing / and /. even though both require a directory.
        let bytes = path.as_os_str().as_encoded_bytes();
        let name = path
            .file_name()
            .filter(|_| !bytes.ends_with(b"/") && !bytes.ends_with(b"/."))
            .context("archive output must name a file")?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let parent = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY)
            .open(parent)
            .context("open archive output directory")?;
        let directory = PathBuf::from(format!("/proc/self/fd/{}", parent.as_raw_fd()));
        let mut source = self.try_clone()?.file;
        let mut temporary = tempfile::NamedTempFile::new_in(&directory)
            .context("create temporary archive output")?;
        std::io::copy(&mut source, temporary.as_file_mut()).context("write archive output")?;
        temporary
            .as_file()
            .sync_all()
            .context("sync archive output")?;
        temporary
            .persist_noclobber(directory.join(name))
            .map_err(|error| error.error)
            .context("publish archive output (must not already exist)")?;
        parent.sync_all().context(
            "archive published but durability is unconfirmed because parent directory sync failed",
        )?;
        Ok(())
    }

    pub fn file_mut(&mut self) -> &mut File {
        &mut self.file
    }

    pub fn into_file(self) -> File {
        self.file
    }

    /// The background task owns the file until upload or cleanup has finished.
    pub fn start_upload(
        self,
        store: Arc<dyn ObjectStore>,
        object_prefix: &str,
        url_prefix: Option<&str>,
    ) -> Result<UploadTask> {
        ensure!(
            !object_prefix.starts_with('/'),
            "object prefix cannot start with a slash"
        );
        let key = format!("{object_prefix}{}", self.filename);
        let location =
            object_store::path::Path::parse(&key).context("invalid archive object key")?;
        let url =
            url_prefix.map(|prefix| format!("{prefix}{}", key.rsplit('/').next().unwrap_or(&key)));
        let result = UploadResult { key, url };
        let (send, done) = watch::channel(None);
        let cancel = Arc::new(AtomicBool::new(false));
        let task = UploadTask {
            cancel: cancel.clone(),
            done,
        };
        tokio::spawn(async move {
            let cancelled = || cancel.load(Ordering::Relaxed) || send.is_closed();
            let outcome = upload_parts(self, store, location, result, cancelled)
                .await
                .map_err(|error| UploadFailure::from(error.into_boxed_dyn_error()));
            if let Err(watch::error::SendError(Some(Err(error)))) = send.send(Some(outcome)) {
                crate::output::diagnostic(format!(
                    "archive upload cleanup: {:#}\n",
                    anyhow::Error::new(error)
                ))
                .await;
            }
        });
        Ok(task)
    }
}

/// Read a room directly; exports do not need its Agent, service or ownership lock.
pub(crate) async fn export_room(
    rooms: &RoomStore,
    number: u16,
    options: ExportOptions,
) -> Result<ClusterArchive> {
    let directory = rooms.path(number)?;
    Compressor::reserve(options.compression_level)
        .await?
        .capture(move || prepare(&RoomReader::open(directory)?, number, &options))
        .await
}

pub(crate) struct Compressor {
    permit: SemaphorePermit<'static>,
    level: u32,
}

impl Compressor {
    pub(crate) async fn reserve(level: u32) -> Result<Self> {
        ensure!(
            (1..=9).contains(&level),
            "LZMA2 compression level must be between 1 and 9"
        );
        Ok(Self {
            permit: compression_permit().await?,
            level,
        })
    }

    /// Consume the reader and its room lock before compression.
    pub(crate) async fn capture(
        self,
        read: impl FnOnce() -> Result<PreparedArchive> + Send + 'static,
    ) -> Result<ClusterArchive> {
        run_worker(self.permit, move || read()?.compress_sync(self.level)).await
    }
}

/// An anonymous RAM file keeps Rust and Python seekable streams on the same data.
pub fn memory_file() -> Result<File> {
    use rustix::fs::{MemfdFlags, memfd_create};

    Ok(memfd_create(c"dst-archive", MemfdFlags::CLOEXEC)?.into())
}

type UploadFailure = Arc<dyn std::error::Error + Send + Sync>;
type UploadOutcome = Result<Option<UploadResult>, UploadFailure>;

/// The worker owns multipart cleanup until completion. Dropping the last handle requests cancellation.
#[derive(Clone)]
pub struct UploadTask {
    cancel: Arc<AtomicBool>,
    done: watch::Receiver<Option<UploadOutcome>>,
}

impl UploadTask {
    /// Request cancellation without interrupting an in-flight multipart request.
    pub fn request_cancel(&self) {
        self.cancel.store(true, Ordering::Relaxed);
    }

    /// A clean cancellation yields None. A successful in-flight commit still returns its receipt.
    /// Upload and abort errors are always reported.
    pub async fn finish(mut self) -> Result<Option<UploadResult>> {
        let outcome = self
            .done
            .wait_for(Option::is_some)
            .await
            .context("archive upload worker stopped")?;
        outcome
            .as_ref()
            .unwrap()
            .clone()
            .map_err(anyhow::Error::new)
    }

    pub async fn wait(self) -> Result<UploadResult> {
        self.finish().await?.context("archive upload cancelled")
    }

    pub async fn wait_until_cancelled(
        self,
        cancelled: impl std::future::Future<Output = ()>,
    ) -> Result<UploadResult> {
        tokio::select! {
            result = self.clone().wait() => result,
            _ = cancelled => {
                self.request_cancel();
                self.wait().await
            }
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct UploadResult {
    pub key: String,
    pub url: Option<String>,
}

/// Deliberately does not implement Debug: these options may contain credentials.
#[derive(Default, clap::Args)]
pub struct S3Options {
    #[arg(long)]
    pub bucket: Option<String>,
    #[arg(long)]
    pub endpoint: Option<String>,
    /// HTTP(S) proxy URL, "direct" or "env". Defaults to the SDK proxy.
    #[arg(long)]
    pub proxy: Option<Proxy>,
    #[arg(long)]
    pub region: Option<String>,
    #[arg(long)]
    pub access_key_id: Option<String>,
    #[arg(long)]
    pub secret_access_key: Option<String>,
    #[arg(long)]
    pub session_token: Option<String>,
}

// Keep proxy credentials in the transport so the store can be printed safely.
#[derive(Debug)]
struct S3Proxy(Proxy);

impl HttpConnector for S3Proxy {
    fn connect(&self, options: &ClientOptions) -> object_store::Result<HttpClient> {
        let connector = ReqwestConnector::default();
        let options = match &self.0 {
            Proxy::Environment => return connector.connect(options),
            // object_store only honors exclusions with a URL. '*' covers DNS names only.
            Proxy::Direct => options
                .clone()
                .with_proxy_url("http://unused.invalid")
                .with_proxy_ca_certificate("")
                .with_proxy_excludes("*,0.0.0.0/0,::/0"),
            Proxy::Url(url) => {
                // Keep EC2, ECS and EKS credential requests on the local network.
                let excluded = options
                    .get_config_value(&ClientConfigKey::ProxyExcludes)
                    .unwrap_or_default();
                options
                    .clone()
                    .with_proxy_url(url)
                    .with_proxy_excludes(format!(
                        "169.254.0.0/16,fd00:ec2::254,fd00:ec2::23,{excluded}"
                    ))
            }
        };
        connector.connect(&options)
    }
}

impl S3Options {
    /// Explicit settings override environment settings, including the S3-specific endpoint.
    pub fn build(self) -> Result<Arc<dyn ObjectStore>> {
        let mut builder = AmazonS3Builder::from_env();
        let mut proxy = Proxy::resolve(self.proxy)?;
        if matches!(proxy, Proxy::Url(_)) {
            builder = builder.with_proxy_excludes("");
        }
        if let Some(url) =
            builder.get_config_value(&AmazonS3ConfigKey::Client(ClientConfigKey::ProxyUrl))
        {
            builder = builder.with_proxy_url("");
            if matches!(proxy, Proxy::Environment) {
                proxy = Proxy::Url(url);
            }
        }
        builder = builder.with_http_connector(S3Proxy(proxy));
        if let Some(region) = self.region {
            builder = builder.with_region(region);
        } else if builder
            .get_config_value(&AmazonS3ConfigKey::Region)
            .is_none()
        {
            builder = builder.with_region("auto");
        }
        if let Some(value) = self.bucket {
            builder = builder.with_bucket_name(value);
        }
        if let Some(value) = self.endpoint {
            builder = builder.with_config(AmazonS3ConfigKey::S3Endpoint, value);
        }
        if let Some(value) = self.access_key_id {
            builder = builder.with_access_key_id(value);
        }
        if let Some(value) = self.secret_access_key {
            builder = builder.with_secret_access_key(value);
        }
        if let Some(value) = self.session_token {
            builder = builder.with_token(value);
        }
        Ok(Arc::new(
            builder
                .build()
                .context("configure archive object storage")?,
        ))
    }
}

async fn upload_parts(
    archive: ClusterArchive,
    store: Arc<dyn ObjectStore>,
    location: object_store::path::Path,
    result: UploadResult,
    cancelled: impl Fn() -> bool,
) -> Result<Option<UploadResult>> {
    let media_type = Format::identify(&archive.file, Path::new(&archive.filename))?
        .map_or("application/octet-stream", Format::media_type);
    let mut file = tokio::fs::File::from_std(archive.file);
    use tokio::io::AsyncSeekExt;
    file.rewind().await.context("rewind archive for upload")?;
    let mut attributes = Attributes::new();
    attributes.insert(Attribute::ContentType, media_type.into());
    // Do not drop an in-flight create/part request: its eventual upload ID/part must
    // remain owned until we can explicitly abort it.
    let mut multipart = store
        .put_multipart_opts(
            &location,
            PutMultipartOptions {
                attributes,
                ..Default::default()
            },
        )
        .await
        .context("create archive multipart upload")?;
    let outcome: Result<_> = async {
        while !cancelled() {
            let mut bytes = Vec::with_capacity(PART_BYTES);
            (&mut file)
                .take(PART_BYTES as u64)
                .read_to_end(&mut bytes)
                .await
                .context("read archive upload part")?;
            if cancelled() {
                break;
            }
            if bytes.is_empty() {
                multipart
                    .complete()
                    .await
                    .context("complete archive upload")?;
                return Ok(Some(result));
            }
            multipart
                .put_part(bytes.into())
                .await
                .context("upload archive part")?;
        }
        Ok(None)
    }
    .await;
    if !matches!(outcome, Ok(Some(_)))
        && let Err(cleanup) = multipart.abort().await
    {
        let cause = outcome
            .err()
            .unwrap_or_else(|| anyhow::anyhow!("archive upload cancelled"));
        return Err(cause).context(format!("multipart abort failed: {cleanup}"));
    }
    outcome
}

/// Capture persistent files once in RAM without stopping the game or forcing a save.
pub fn prepare(room: &RoomReader, number: u16, options: &ExportOptions) -> Result<PreparedArchive> {
    let root = room.directory();
    let archive_root = if options.client_compatible {
        ensure!(
            options.archive_root.is_none(),
            "client exports use Cluster_<number> and archive_root cannot be overridden"
        );
        format!("Cluster_{number}")
    } else {
        options
            .archive_root
            .as_deref()
            .or_else(|| root.file_name()?.to_str())
            .context("archive root is required")?
            .to_owned()
    };
    ensure!(
        !archive_root.is_empty()
            && archive_root.len() <= 80
            && archive_root.as_bytes()[0].is_ascii_alphanumeric()
            && archive_root
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')),
        "archive root must start with a letter or digit and contain 1-80 ASCII letters, digits, underscores or hyphens"
    );
    validate_path(Path::new(&archive_root))?;
    let conversion = if options.client_compatible {
        native::Conversion::ToClient(&archive_root)
    } else {
        native::Conversion::None
    };
    let (files, _) = native::NativeFiles::read_directory(room, conversion)?;
    let configuration =
        crate::settings::ClusterConfig::from_files_with_indexes(&files.entries, &files.indexes)?;
    let replacement = options
        .configuration
        .as_ref()
        .map(crate::config::ClusterConfig::validated)
        .transpose()?;
    let files = files.normalize(configuration, replacement.as_ref(), conversion, Some(room))?;
    Ok(PreparedArchive {
        filename: format!("DST-{archive_root}-{}.7z", ulid::Ulid::generate()),
        archive_root,
        compression_level: options.compression_level,
        entries: files.entries,
    })
}

impl PreparedArchive {
    pub async fn compress(self) -> Result<ClusterArchive> {
        Compressor::reserve(self.compression_level)
            .await?
            .capture(move || Ok(self))
            .await
    }

    fn compress_sync(self, level: u32) -> Result<ClusterArchive> {
        let mut writer = ArchiveWriter::new(memory_file()?)?;
        writer.set_content_methods(vec![Lzma2Options::from_xz_level(level).into()]);
        for (path, bytes) in self.entries {
            let name = format!(
                "{}/{}",
                self.archive_root,
                path.to_str().context("archive path is not UTF-8")?
            );
            let mut entry = ArchiveEntry::new_file(&name);
            entry.size = bytes.len() as u64;
            let source = (!bytes.is_empty()).then(|| Cursor::new(bytes));
            writer
                .push_archive_entry(entry, source)
                .context("compress archive file")?;
        }
        ClusterArchive::from_file(
            self.filename,
            writer.finish().context("finish native archive")?,
        )
    }
}

async fn compression_permit() -> Result<SemaphorePermit<'static>> {
    COMPRESSION
        .acquire()
        .await
        .context("archive compressor unavailable")
}

async fn compression_worker<T: Send + 'static>(
    operation: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    run_worker(compression_permit().await?, operation).await
}

async fn run_worker<T: Send + 'static>(
    permit: SemaphorePermit<'static>,
    operation: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        operation()
    })
    .await
    .context("archive compression worker stopped")?
}

#[cfg(test)]
mod tests;
