use crate::compile::benchmark::BenchmarkName;
use crate::compile::execute::CodegenStats;
use analyzeme::ProfilingData;
use anyhow::Context;
use database::{ArtifactId, CodegenBackend, FrontendThreads, Profile, Scenario, Target};
use reqwest::StatusCode;
use std::future::Future;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::Instant;

/// Uniquely identifies a specific test case benchmarked against a given artifact (rustc version).
#[derive(Debug, Hash, PartialEq, Eq, Clone)]
pub struct BenchmarkResultId {
    pub artifact_id: ArtifactId,
    pub benchmark: BenchmarkName,
    pub target: Target,
    pub backend: CodegenBackend,
    pub profile: Profile,
    pub scenario: Scenario,
    pub frontend_threads: FrontendThreads,
}

impl BenchmarkResultId {
    // self-profile/<artifact id>/<benchmark>/<target>/<backend>/<profile>/<scenario>/<frontend-thread>
    fn relative_path(&self) -> PathBuf {
        let artifact_name = match &self.artifact_id {
            ArtifactId::Commit(c) => &c.sha,
            ArtifactId::Tag(name) => name,
        };
        PathBuf::from("self-profile")
            .join(artifact_name)
            .join(self.benchmark.0.as_str())
            .join(self.target.to_string())
            .join(self.backend.to_string())
            .join(self.profile.to_string())
            .join(self.scenario.to_id())
            .join(format!("frontend_threads_{}", self.frontend_threads.0))
    }
}

// Below are several "records", i.e. components that can be put into the extended profile storage
pub struct SelfProfileRecord {
    id: BenchmarkResultId,
}

impl SelfProfileRecord {
    pub fn new(id: BenchmarkResultId) -> Self {
        Self { id }
    }

    pub fn store(
        self,
        storage: &dyn ExtendedProfileStorage,
        data: PathBuf,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send>> {
        let path = self.path();
        storage.store(path, data)
    }

    pub async fn load(
        &self,
        storage: &(dyn ExtendedProfileStorage + Sync),
    ) -> anyhow::Result<Option<ProfilingData>> {
        let data = storage.load(self.path()).await?;
        let Some(data) = data else {
            return Ok(None);
        };
        let data = ProfilingData::from_paged_buffer(data, None)
            .map_err(|e| anyhow::anyhow!("Cannot parse self-profile data: {e}"))?;
        Ok(Some(data))
    }

    pub fn path(&self) -> PathBuf {
        self.id.relative_path().join("self-profile.mm_profdata.sz")
    }
}

pub struct CodegenStatsRecord {
    id: BenchmarkResultId,
}

impl CodegenStatsRecord {
    pub fn new(id: BenchmarkResultId) -> Self {
        Self { id }
    }

    pub fn store(
        self,
        storage: &dyn ExtendedProfileStorage,
        data: PathBuf,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send>> {
        let path = self.path();
        storage.store(path, data)
    }

    pub async fn load(
        &self,
        storage: &(dyn ExtendedProfileStorage + Sync),
    ) -> anyhow::Result<Option<CodegenStats>> {
        let data = storage.load(self.path()).await?;
        let Some(data) = data else {
            return Ok(None);
        };
        let data: CodegenStats =
            serde_json::from_slice(&data).context("Cannot deserialize codegen stats")?;
        Ok(Some(data))
    }

    fn path(&self) -> PathBuf {
        self.id.relative_path().join("codegen-stats.json.sz")
    }
}

/// Provides read-write access to storage of detailed compilation profiling data, produced by
/// `-Zself-profile` or other rustc flags.
pub trait ExtendedProfileStorage {
    /// Store extended profile stored at `data` under the given `path`.
    fn store(
        &self,
        path: PathBuf,
        data: PathBuf,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send>>;

    /// Load extended profile data from the given `path`.
    /// Returns `None` if data for the path was not found.
    #[expect(clippy::type_complexity)]
    fn load(
        &self,
        path: PathBuf,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<Option<Vec<u8>>>> + Send>>;
}

pub struct LocalExtendedProfileStorage {
    directory: PathBuf,
}

impl LocalExtendedProfileStorage {
    pub fn new(dir: &Path) -> Self {
        Self {
            directory: dir.to_owned(),
        }
    }

    /// Create local self-profile storage located at a local path on disk.
    pub fn default_path() -> Self {
        Self::new(Path::new("profile-storage"))
    }

    fn path(&self, path: &Path) -> PathBuf {
        self.directory.join(path)
    }
}

impl ExtendedProfileStorage for LocalExtendedProfileStorage {
    fn store(
        &self,
        path: PathBuf,
        data: PathBuf,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send>> {
        let path = self.path(&path);
        Box::pin(async move {
            tokio::fs::create_dir_all(path.parent().unwrap()).await?;
            tokio::fs::copy(&data, &path).await?;
            Ok(())
        })
    }

    fn load(
        &self,
        path: PathBuf,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<Option<Vec<u8>>>> + Send>> {
        let path = self.path(&path);
        Box::pin(async move {
            if !path.is_file() {
                return Ok(None);
            }
            let data = tokio::fs::read(&path).await.with_context(|| {
                anyhow::anyhow!("Cannot read self-profile data from {}", path.display())
            })?;
            Ok(Some(data))
        })
    }
}

/// There seems to be a non-trivial cost (1-2s) for initiating a new S3 connection.
/// If we initiate a new connection for every uploaded file, that can quickly add up.
/// We thus cache the client, which makes the follow-up uploads much faster.
#[cfg(feature = "s3-sdk")]
#[derive(Clone)]
struct S3WriteContext {
    client: object_store::aws::AmazonS3,
}

#[cfg(feature = "s3-sdk")]
impl S3WriteContext {
    async fn new() -> Self {
        use std::time::Duration;

        let mut retry_config = object_store::RetryConfig::default();
        retry_config.retry_timeout = Duration::from_secs(60 * 2);
        retry_config.max_retries = 3;

        let key_id = std::env::var("AWS_ACCESS_KEY_ID").expect("AWS_ACCESS_KEY_ID is not set");
        let key_secret =
            std::env::var("AWS_SECRET_ACCESS_KEY").expect("AWS_SECRET_ACCESS_KEY is not set");

        let client_config = object_store::client::ClientOptions::new()
            .with_timeout(Duration::from_secs(15))
            .with_connect_timeout(Duration::from_secs(15))
            .with_pool_idle_timeout(Duration::from_secs(15));

        let client = object_store::aws::AmazonS3Builder::new()
            .with_region("us-west-1")
            .with_bucket_name("rustc-perf")
            .with_retry(retry_config)
            .with_client_options(client_config)
            .with_secret_access_key(key_secret)
            .with_access_key_id(key_id)
            .build()
            .expect("Could not build S3 client");
        Self { client }
    }
}

pub struct S3SelfProfileStorage {
    #[cfg(feature = "s3-sdk")]
    write_ctx: S3WriteContext,
}

impl S3SelfProfileStorage {
    pub async fn new() -> Self {
        Self {
            #[cfg(feature = "s3-sdk")]
            write_ctx: S3WriteContext::new().await,
        }
    }
}

impl ExtendedProfileStorage for S3SelfProfileStorage {
    fn store(
        &self,
        _path: PathBuf,
        _data: PathBuf,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<()>> + Send>> {
        #[cfg(feature = "s3-sdk")]
        {
            use object_store::ObjectStore;

            let ctx = self.write_ctx.clone();
            Box::pin(async move {
                let start = Instant::now();
                let data = tokio::fs::read(&_data)
                    .await
                    .context("cannot read self-profile data")?;
                log::trace!(
                    "Read self-profile duration: {}, size: {}",
                    start.elapsed().as_secs_f64(),
                    data.len()
                );
                let start = Instant::now();

                // This is synchronous and blocks the event loop, so we should do it on a
                // worker thread
                let compressed = tokio::task::spawn_blocking(move || {
                    let mut data = snap::read::FrameEncoder::new(&data[..]);
                    let mut compressed = Vec::new();

                    data.read_to_end(&mut compressed)
                        .context("cannot compress self-profile data")?;
                    anyhow::Ok(compressed)
                })
                .await??;

                log::trace!(
                    "Compress self-profile duration: {}, size: {}",
                    start.elapsed().as_secs_f64(),
                    compressed.len()
                );

                log::info!("Uploading self-profile to {}", _path.display());

                let start = Instant::now();
                let mut attributes = object_store::Attributes::new();
                attributes.insert(
                    object_store::Attribute::StorageClass,
                    "INTELLIGENT_TIERING".into(),
                );
                ctx.client
                    .put_opts(
                        &object_store::path::Path::parse(_path.to_str().unwrap()).unwrap(),
                        object_store::PutPayload::from(compressed),
                        object_store::PutOptions {
                            mode: object_store::PutMode::Overwrite,
                            tags: Default::default(),
                            attributes,
                            extensions: Default::default(),
                        },
                    )
                    .await
                    .context("s3 upload failed")?;
                log::trace!(
                    "Upload self-profile duration: {}",
                    start.elapsed().as_secs_f64()
                );
                Ok(())
            })
        }
        #[cfg(not(feature = "s3-sdk"))]
        panic!("S3 upload is not enabled, compile `collector` with the `s3-sdk` feature enabled.");
    }

    fn load(
        &self,
        path: PathBuf,
    ) -> Pin<Box<dyn Future<Output = anyhow::Result<Option<Vec<u8>>>> + Send>> {
        let url = format!(
            "https://perf-data.rust-lang.org/{}",
            path.to_str()
                .expect("Non UTF-8 path used for extended profile")
        );
        Box::pin(async move {
            log::trace!("Downloading {url}");
            let start = Instant::now();
            let resp = match reqwest::get(&url).await {
                Ok(r) => r,
                Err(e) => return Err(anyhow::anyhow!("{e:?}")),
            };

            if !resp.status().is_success() {
                // Hitting an unknown path is returned as forbidden
                if resp.status() == StatusCode::FORBIDDEN {
                    return Ok(None);
                }
                return Err(anyhow::anyhow!(
                    "Upstream status {:?} is not successful.\nurl={url}",
                    resp.status(),
                ));
            }

            let compressed = match resp.bytes().await {
                Ok(b) => b,
                Err(e) => {
                    return Err(anyhow::anyhow!("Could not download from upstream: {e:?}"));
                }
            };

            log::trace!(
                "downloaded {} bytes in {:?}",
                compressed.len(),
                start.elapsed()
            );

            // The decompression is blocking, so we should not do it in the async task directly
            let data = tokio::task::spawn_blocking(move || {
                let mut data = Vec::new();
                match snap::read::FrameDecoder::new(Cursor::new(compressed)).read_to_end(&mut data)
                {
                    Ok(_) => Ok(data),
                    Err(e) => Err(anyhow::anyhow!("Could not decode self-profile data: {e:?}")),
                }
            })
            .await??;

            Ok(Some(data))
        })
    }
}
