use crate::compile::benchmark::codegen_backend::CodegenBackend;
use crate::compile::benchmark::profile::Profile;
use anyhow::{Context, anyhow};
use log::debug;
use reqwest::StatusCode;
use std::env::consts::EXE_EXTENSION;
use std::ffi::OsStr;
use std::fs;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::{fmt, str};
use tar::Archive;
use xz2::bufread::XzDecoder;

/// Resolves or prepares a toolchain from a rustc commit SHA using rustup.
///
/// `toolchain_id` can be either:
/// - A name of a local toolchain (e.g. `stage1`) or a "known" toolchain name (e.g. `nightly`).
///   - In this case, the toolchain is resolved/downloaded using `rustup`.
/// - A 40 character commit SHA of a `rust-lang/rust` commit.
///   - In this case, the toolchain is downloaded using `rustup-toolchain-install-master`.
pub async fn resolve_rustc_commit_toolchain_via_rustup(
    toolchain_id: &str,
    config: ToolchainConfig<'_>,
) -> anyhow::Result<Toolchain> {
    let output = tokio::process::Command::new("rustup")
        .args(["which", "rustc", "--toolchain", toolchain_id])
        .output()
        .await
        .context("failed to run `rustup which rustc`")?;

    // rustup was not unable to resolve the toolchain.
    // Let's try to install it with rustup-toolchain-install-master if it looks like a commit SHA.
    if !output.status.success() && toolchain_id.len() == 40 {
        if tokio::process::Command::new("rustup-toolchain-install-master")
            .arg("-V")
            .output()
            .await
            .is_err()
        {
            return Err(anyhow::anyhow!(
                "rustup-toolchain-install-master is not installed but must be"
            ));
        }

        let mut additional_components = vec!["cargo"];
        if config.codegen_backends.contains(&CodegenBackend::Cranelift) {
            additional_components.push("rustc-codegen-cranelift");
        }
        if config.profiles.contains(&Profile::Clippy) {
            additional_components.push("clippy");
        }

        let mut cmd = tokio::process::Command::new("rustup-toolchain-install-master");
        cmd.arg(toolchain_id);
        for component in additional_components {
            cmd.arg("-c").arg(component);
        }

        if !cmd
            .status()
            .await
            .context("failed to run `rustup-toolchain-install-master`")?
            .success()
        {
            return Err(anyhow::anyhow!(
                "commit-like toolchain {toolchain_id} did not install successfully",
            ));
        }
    }

    let output = tokio::process::Command::new("rustup")
        .args(["which", "rustc", "--toolchain", toolchain_id])
        .output()
        .await
        .context("failed to run `rustup which rustc`")?;

    anyhow::ensure!(
        output.status.success(),
        "did not manage to obtain toolchain {toolchain_id}"
    );

    let s = String::from_utf8(output.stdout)
        .context("failed to convert `rustup which rustc` output to utf8")?;

    let rustc = PathBuf::from(s.trim());
    debug!("found rustc: {rustc:?}");

    // When the id comes from a +toolchain, the suffix is *not* added.
    let id = if let Some(id) = config.id {
        let mut id = id.to_owned();
        id.push_str(config.id_suffix.unwrap_or_default());
        id
    } else {
        toolchain_id.to_owned()
    };
    toolchain_from_rustc(rustc, id, config)
}

/// Creates a toolchain from a path to a local `rustc` binary.
pub fn resolve_local_toolchain(rustc: &Path, config: ToolchainConfig) -> anyhow::Result<Toolchain> {
    let rustc = PathBuf::from(rustc)
        .canonicalize()
        .with_context(|| format!("failed to canonicalize rustc executable {rustc:?}"))?;

    // When specifying rustc via a path, the suffix is always added to the
    // id.
    let mut id = if let Some(id) = config.id {
        id.to_owned()
    } else {
        "Id".to_string()
    };
    id.push_str(config.id_suffix.unwrap_or_default());

    toolchain_from_rustc(rustc, id, config)
}

/// Creates a toolchain from a *published* Rust version downloaded by rustup.
pub async fn resolve_published_toolchain(
    version: &str,
    target_triple: &str,
) -> anyhow::Result<Toolchain> {
    let status = tokio::process::Command::new("rustup")
        .args(["install", "--profile=minimal", version])
        .status()
        .await
        .context("rustup install")?;
    if !status.success() {
        return Err(anyhow::anyhow!("failed to install toolchain for {version}",));
    }

    let which = |tool| -> anyhow::Result<PathBuf> {
        let path = String::from_utf8(
            Command::new("rustup")
                .arg("which")
                .arg("--toolchain")
                .arg(version)
                .arg(tool)
                .output()
                .context(format!("rustup which {tool}"))?
                .stdout,
        )
        .context("utf8")?;
        Ok(PathBuf::from(path.trim()))
    };
    let rustc = which("rustc")?;
    let rustdoc = which("rustdoc")?;
    let clippy = which("clippy")?;
    let cargo = which("cargo")?;

    debug!("Found rustc: {}", rustc.display());
    debug!("Found rustdoc: {}", rustdoc.display());
    debug!("Found clippy: {}", clippy.display());
    debug!("Found cargo: {}", cargo.display());

    let host_lib_dir = get_lib_dir_from_rustc(&rustc)?;
    let target_lib_dir = target_libdir_from_host_libdir(&host_lib_dir, target_triple);

    let components = ToolchainComponents::from_binaries_and_libdir(
        rustc,
        Some(rustdoc),
        Some(clippy),
        cargo,
        &host_lib_dir,
        &target_lib_dir,
    )?;

    Ok(Toolchain {
        components,
        id: version.to_string(),
        triple: target_triple.to_string(),
    })
}

/// Resolve a toolchain from a `rust-lang/rust` commit SHA.
/// The toolchain is downloaded directly from the CI builds, not through Rustup.
/// The resulting toolchain is cached within `cache_directory`.
pub async fn resolve_rustc_commit_toolchain_via_ci(
    sha: &str,
    cache_directory: &Path,
    target_triple: &str,
    profile: Profile,
    backends: &[CodegenBackend],
) -> Result<Toolchain, ToolchainDownloadError> {
    // The structure of this directory is load-bearing.
    // We use the commit SHA as the top-level key, to have a quick way of estimating how many
    // toolchains have been installed in the cache directory.
    // We also use a nested directory below the target tuple, because rustc outputs weird things
    // when we query it with `--print sysroot` and its sysroot is located in a directory that
    // corresponds to a valid target name.
    let cache_directory = cache_directory
        .join(sha)
        .join(target_triple)
        .join("toolchain");
    fs::create_dir_all(&cache_directory).map_err(|e| ToolchainDownloadError::IO(e.into()))?;

    download_rustc_toolchain_via_ci(sha, &cache_directory, target_triple, &[profile], backends)
        .await
}

async fn download_rustc_toolchain_via_ci(
    sha: &str,
    cache_directory: &Path,
    target_triple: &str,
    profiles: &[Profile],
    backends: &[CodegenBackend],
) -> Result<Toolchain, ToolchainDownloadError> {
    let download = ToolchainDownload {
        cache_directory: cache_directory.to_path_buf(),
        rust_sha: sha.to_string(),
        triple: target_triple.to_string(),
    };

    let requires_cranelift = backends.contains(&CodegenBackend::Cranelift);
    let requires_clippy = profiles.contains(&Profile::Clippy);

    let stamp = ToolchainStamp::load_from_dir(cache_directory);
    match stamp {
        Ok(stamp) => {
            log::debug!("Found existing stamp for {sha}/{target_triple}: {stamp:?}");
            // We should already have a complete sysroot present on disk, check if we need to
            // download optional components
            if requires_cranelift && !stamp.cranelift {
                download.get_and_extract(Component::Cranelift).await?;
            }
            if requires_clippy && !stamp.clippy {
                download.get_and_extract(Component::Clippy).await?;
            }
        }
        Err(_) => {
            log::debug!(
                "No existing stamp found for {sha}/{target_triple}, downloading a fresh sysroot"
            );

            // There is no stamp, download everything
            download.get_and_extract(Component::Rustc).await?;
            download.get_and_extract(Component::Std).await?;
            download.get_and_extract(Component::Cargo).await?;
            download.get_and_extract(Component::RustSrc).await?;
            if requires_cranelift {
                download.get_and_extract(Component::Cranelift).await?;
            }
            if requires_clippy {
                download.get_and_extract(Component::Clippy).await?;
            }
        }
    }

    // Update the stamp
    let stamp = ToolchainStamp {
        cranelift: requires_cranelift,
        clippy: requires_clippy,
    };
    stamp
        .store_to_dir(cache_directory)
        .map_err(ToolchainDownloadError::IO)?;

    download
        .into_toolchain()
        .map_err(ToolchainDownloadError::IO)
}

/// Resolve a toolchain from a `rust-lang/rust-clippy` commit SHA.
/// The toolchain is downloaded directly from the CI builds, not through Rustup.
/// The resulting toolchain is cached within `cache_directory`.
pub async fn resolve_clippy_commit_toolchain_via_ci(
    sha: &str,
    cache_directory: &Path,
    config: ToolchainConfig<'_>,
) -> anyhow::Result<Toolchain> {
    let cache_directory = cache_directory
        .join(sha)
        .join(config.target_triple)
        .join("toolchain-clippy");
    tokio::fs::create_dir_all(&cache_directory).await?;
    let cache_directory = cache_directory.canonicalize()?;

    let bindir = cache_directory.join("bin");

    // Fast path to avoid downloading the Clippy component everytime
    if bindir.join("clippy-driver").exists() {
        return toolchain_from_rustc(bindir.join("rustc"), sha.to_string(), config);
    }

    // First, we have to download and extract the Clippy archive, which contains both the Clippy
    // binaries, and a file with the SHA of the corresponding rustc toolchain
    let url = format!(
        "{CLIPPY_CI_ARTIFACTS_BASE_URL}/{sha}/clippy-{}.tar.xz",
        config.target_triple
    );
    println!("Downloading Clippy toolchain from: {url}");
    let resp = reqwest::get(url)
        .await?
        .error_for_status()
        .context("Cannot download Clippy toolchain from CI")?;

    let bytes = resp.bytes().await?;
    let reader = XzDecoder::new(BufReader::new(bytes.as_ref()));
    let mut reader = tar::Archive::new(reader);
    reader.set_overwrite(true);
    reader.unpack(&cache_directory)?;

    // Now, the clippy files should be found at clippy-<target>
    // First, get the rustc-commit SHA
    let clippy_dir = cache_directory.join(format!("clippy-{}", config.target_triple));
    let rustc_commit = tokio::fs::read_to_string(clippy_dir.join("rustc-commit.txt"))
        .await
        .context("Cannot find rustc-commit.txt in Clippy toolchain archive")?
        .trim()
        .to_string();
    debug!("Found rustc commit {rustc_commit}");

    // We don't want to download the "stock" Clippy from CI
    let profiles = config
        .profiles
        .iter()
        .filter(|&&p| p != Profile::Clippy)
        .copied()
        .collect::<Vec<_>>();

    println!("Downloading rustc toolchain `{rustc_commit}`");
    // Now, download the corresponding rustc commit into the same cache directory
    let mut toolchain = download_rustc_toolchain_via_ci(
        &rustc_commit,
        &cache_directory,
        config.target_triple,
        &profiles,
        config.codegen_backends,
    )
    .await
    .map_err(|e| anyhow::anyhow!("{e:?}"))
    .context("Cannot download rustc toolchain belonging to Clippy toolchain `{sha}`")?;

    // Then copy the Clippy binaries into that toolchain
    // We do this so that the next call to this function with the same SHA will automatically
    // resolve the Clippy component from the bindir.
    tokio::fs::copy(clippy_dir.join("cargo-clippy"), bindir.join("cargo-clippy"))
        .await
        .context("Cannot copy cargo-clippy to rustc toolchain dir")?;
    tokio::fs::copy(
        clippy_dir.join("clippy-driver"),
        bindir.join("clippy-driver"),
    )
    .await
    .context("Cannot copy clippy-driver to rustc toolchain dir")?;

    // And set the Clippy component to the downloaded clippy binary
    toolchain.components.clippy = Some(bindir.join("clippy-driver"));

    // Now the toolchain should be prepared!
    Ok(toolchain)
}

#[derive(Debug)]
pub enum ToolchainDownloadError {
    RustcShaNotFound,
    IO(anyhow::Error),
}

impl ToolchainDownloadError {
    pub fn as_anyhow_error(self) -> anyhow::Error {
        match self {
            ToolchainDownloadError::RustcShaNotFound => {
                anyhow::anyhow!("Sysroot was not found on CI")
            }
            ToolchainDownloadError::IO(error) => error,
        }
    }
}

const SYSROOT_STAMP_FILENAME: &str = ".sysroot-stamp.json";

/// Stores a proof on disk that we have downloaded a complete sysroot.
/// It is used to avoid redownloading a sysroot if it already exists on disk.
#[derive(serde::Serialize, serde::Deserialize, Debug)]
struct ToolchainStamp {
    /// Was Cranelift downloaded as a part of the sysroot?
    cranelift: bool,
    /// Was Clippy downloaded as a part of the sysroot?
    clippy: bool,
}

impl ToolchainStamp {
    fn load_from_dir(dir: &Path) -> anyhow::Result<Self> {
        let data = std::fs::read(dir.join(SYSROOT_STAMP_FILENAME))?;
        let stamp: ToolchainStamp = serde_json::from_slice(&data)?;
        Ok(stamp)
    }

    fn store_to_dir(&self, dir: &Path) -> anyhow::Result<()> {
        let file = std::fs::File::create(dir.join(SYSROOT_STAMP_FILENAME))?;
        Ok(serde_json::to_writer(file, self)?)
    }
}

#[derive(Debug, Clone)]
struct ToolchainDownload {
    cache_directory: PathBuf,
    rust_sha: String,
    triple: String,
}

const RUST_LANG_CI_ARTIFACTS_BASE_URL: &str = "https://ci-artifacts.rust-lang.org/rustc-builds";
const CLIPPY_CI_ARTIFACTS_BASE_URL: &str = "https://ci-artifacts.rust-lang.org/clippy-builds";

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
enum Component {
    Cargo,
    Rustc,
    Std,
    RustSrc,
    Cranelift,
    Clippy,
}

impl fmt::Display for Component {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match *self {
            Component::Cargo => write!(f, "cargo"),
            Component::Rustc => write!(f, "rustc"),
            Component::Std => write!(f, "rust-std"),
            Component::RustSrc => write!(f, "rust-src"),
            Component::Cranelift => write!(f, "rustc-codegen-cranelift"),
            Component::Clippy => write!(f, "clippy"),
        }
    }
}

impl Component {
    fn url(&self, channel: &str, download: &ToolchainDownload, triple: &str) -> String {
        let suffix = if *self == Component::RustSrc {
            String::new()
        } else {
            format!("-{triple}")
        };
        format!(
            "{base}/{sha}/{module}-{channel}{suffix}.tar.xz",
            base = RUST_LANG_CI_ARTIFACTS_BASE_URL,
            module = self,
            sha = download.rust_sha,
            channel = channel,
            suffix = suffix,
        )
    }
}

impl ToolchainDownload {
    fn into_toolchain(self) -> anyhow::Result<Toolchain> {
        let sysroot_bin_dir = self.cache_directory.join("bin");
        let sysroot_bin = |name| {
            let path = sysroot_bin_dir.join(name);
            path.canonicalize().with_context(|| {
                format!(
                    "failed to canonicalize {} path for {}: {:?}",
                    name, self.rust_sha, path
                )
            })
        };

        let host_libdir = self.cache_directory.join("lib");
        let target_libdir = target_libdir_from_host_libdir(&host_libdir, &self.triple);
        let components = ToolchainComponents::from_binaries_and_libdir(
            sysroot_bin("rustc")?,
            Some(sysroot_bin("rustdoc")?),
            sysroot_bin("clippy-driver").ok(),
            sysroot_bin("cargo")?,
            &host_libdir,
            &target_libdir,
        )?;

        Ok(Toolchain {
            components,
            id: self.rust_sha,
            triple: self.triple,
        })
    }

    async fn get_and_extract(&self, component: Component) -> Result<(), ToolchainDownloadError> {
        // We usually have nightlies but we want to avoid breaking down if we
        // accidentally end up with a beta or stable commit.
        let urls = [
            component.url("nightly", self, &self.triple),
            component.url("beta", self, &self.triple),
            component.url("stable", self, &self.triple),
        ];

        // Did we see any other error than 404?
        let mut found_error_that_is_not_404 = false;
        for url in &urls {
            log::debug!("requesting: {}", url);
            let resp = reqwest::get(url)
                .await
                .map_err(|e| ToolchainDownloadError::IO(e.into()))?;
            log::debug!("response status: {}", resp.status());

            match resp.status() {
                s if s.is_success() => {
                    let bytes: Vec<u8> = resp
                        .bytes()
                        .await
                        .map_err(|e| ToolchainDownloadError::IO(e.into()))?
                        .into();
                    let reader = XzDecoder::new(BufReader::new(bytes.as_slice()));
                    match self.extract(component, reader) {
                        Ok(()) => return Ok(()),
                        Err(err) => {
                            log::warn!("extracting {url} failed: {err:?}");
                            found_error_that_is_not_404 = true;
                        }
                    }
                }
                StatusCode::NOT_FOUND => {}
                _ => {
                    log::error!("response body: {}", resp.text().await.unwrap_or_default());
                    found_error_that_is_not_404 = true
                }
            }
        }

        if !found_error_that_is_not_404 {
            // The only errors we saw were 404, so we assume that the toolchain is simply not on CI
            Err(ToolchainDownloadError::RustcShaNotFound)
        } else {
            Err(ToolchainDownloadError::IO(anyhow!(
                "unable to download sha {} triple {} module {component} from any of {urls:?}",
                self.rust_sha,
                self.triple,
            )))
        }
    }

    fn extract<T: Read>(&self, component: Component, reader: T) -> anyhow::Result<()> {
        let mut archive = Archive::new(reader);
        let prefix = match component {
            Component::Std => format!("rust-std-{}", self.triple),
            Component::Clippy | Component::Cranelift => format!("{component}-preview"),
            Component::Cargo | Component::Rustc | Component::RustSrc => component.to_string(),
        };

        let unpack_into = &self.cache_directory;

        let mut file_found = false;
        for entry in archive.entries()? {
            let mut entry = entry?;
            let path = entry.path()?.into_owned();
            let mut components = path.components();
            assert!(components.next().is_some(), "strip container directory");
            let path = components.as_path();

            let path = if let Ok(path) = path.strip_prefix(&prefix) {
                unpack_into.join(path)
            } else {
                continue;
            };
            file_found = true;
            fs::create_dir_all(path.parent().unwrap()).with_context(|| {
                format!(
                    "could not create intermediate directories for {}",
                    path.display()
                )
            })?;
            entry.unpack(path)?;
        }

        if !file_found {
            eprintln!("Did not find any file to unpack in component {component:?}");
            return Err(anyhow::anyhow!(
                "Did not find any file to unpack in component {component:?}"
            ));
        }

        Ok(())
    }
}

fn target_libdir_from_host_libdir(dir: &Path, target: &str) -> PathBuf {
    dir.join("rustlib").join(target).join("lib")
}

/// Representation of a toolchain that can be used to compile Rust programs.
#[derive(Debug, Clone)]
pub struct Toolchain {
    pub components: ToolchainComponents,
    pub id: String,
    pub triple: String,
}

#[derive(Debug, Clone, Default)]
pub struct ToolchainComponents {
    pub rustc: PathBuf,
    pub rustdoc: Option<PathBuf>,
    pub clippy: Option<PathBuf>,
    pub cargo: PathBuf,
    pub cargo_configs: Vec<String>,
    pub lib_rustc: Option<PathBuf>,
    pub lib_std: Option<PathBuf>,
    pub lib_llvm: Option<PathBuf>,
}

impl ToolchainComponents {
    fn from_binaries_and_libdir(
        rustc: PathBuf,
        rustdoc: Option<PathBuf>,
        clippy: Option<PathBuf>,
        cargo: PathBuf,
        host_libdir: &Path,
        target_libdir: &Path,
    ) -> anyhow::Result<Self> {
        let mut component = ToolchainComponents {
            rustc,
            rustdoc,
            clippy,
            cargo,
            ..Default::default()
        };
        component.fill_libraries(host_libdir, target_libdir)?;
        Ok(component)
    }

    /// Finds known library components in the given `dir` and stores them in `self`.
    fn fill_libraries(&mut self, host_libdir: &Path, target_libdir: &Path) -> anyhow::Result<()> {
        let load_files = |path: &Path| -> anyhow::Result<Vec<(PathBuf, String)>> {
            let files = fs::read_dir(path)
                .with_context(|| {
                    format!(
                        "Cannot read lib dir `{}` to find components",
                        path.display()
                    )
                })?
                .map(|entry| Ok(entry?))
                .collect::<anyhow::Result<Vec<_>>>()?
                .into_iter()
                .filter(|entry| entry.path().is_file())
                .filter_map(|entry| {
                    entry
                        .path()
                        .file_name()
                        .and_then(|s| s.to_str())
                        .map(|s| (entry.path(), s.to_string()))
                })
                .collect();
            Ok(files)
        };

        // Look for librustc_driver.so and libLLVM.so in the *host* libdir
        let host_files = load_files(host_libdir)?;
        for (path, filename) in &host_files {
            if path.extension() == Some(OsStr::new("so")) && filename.starts_with("librustc_driver")
            {
                self.lib_rustc = Some(path.clone());
            }
        }

        // In older toolchains, the LLVM library is stored as libLLVM-<version>.so
        // In newer ones, this file is only a linker shim that actually redirects to
        // libLLVM.so.<version>.
        // So we need to check if we have the new name, and use it.
        // If not, we want to look up the original name.
        let new_llvm = host_files
            .iter()
            .find(|(_, filename)| filename.starts_with("libLLVM.so"));
        let old_llvm = host_files.iter().find(|(path, filename)| {
            path.extension() == Some(OsStr::new("so")) && filename.starts_with("libLLVM")
        });
        self.lib_llvm = new_llvm.or(old_llvm).map(|(path, _)| path.clone());

        // Now find libstd in the *target* libdir
        let target_files = load_files(target_libdir)?;
        for (path, filename) in target_files {
            if path.extension() == Some(OsStr::new("so")) && filename.starts_with("libstd") {
                self.lib_std = Some(path.clone());
            }
        }

        Ok(())
    }
}

/// Configuration that can be used to alter how a toolchain is prepared.
#[derive(Clone, Copy)]
pub struct ToolchainConfig<'a> {
    profiles: &'a [Profile],
    codegen_backends: &'a [CodegenBackend],
    target_triple: &'a str,
    rustdoc: Option<&'a Path>,
    clippy: Option<&'a Path>,
    cargo: Option<&'a Path>,
    /// For `cargo --config <value>`.
    cargo_configs: &'a [String],
    /// Overrides the resulting ID of the toolchain.
    id: Option<&'a str>,
    /// Appends a suffix to the ID of the toolchain.
    id_suffix: Option<&'a str>,
}

impl<'a> ToolchainConfig<'a> {
    pub fn new(
        profiles: &'a [Profile],
        codegen_backends: &'a [CodegenBackend],
        target_triple: &'a str,
    ) -> Self {
        Self {
            profiles,
            codegen_backends,
            target_triple,
            rustdoc: None,
            clippy: None,
            cargo: None,
            cargo_configs: &[],
            id: None,
            id_suffix: None,
        }
    }

    pub fn rustdoc(mut self, rustdoc: Option<&'a Path>) -> Self {
        self.rustdoc = rustdoc;
        self
    }

    pub fn clippy(mut self, clippy: Option<&'a Path>) -> Self {
        self.clippy = clippy;
        self
    }

    pub fn cargo(mut self, cargo: Option<&'a Path>, configs: &'a [String]) -> Self {
        self.cargo = cargo;
        self.cargo_configs = configs;
        self
    }

    pub fn id(mut self, id: Option<&'a str>) -> Self {
        self.id = id;
        self
    }

    pub fn id_suffix(mut self, id_suffix: &'a str) -> Self {
        self.id_suffix = Some(id_suffix);
        self
    }

    fn cargo_for_rustc(&self, rustc: &Path) -> Option<PathBuf> {
        if let Some(cargo) = self.cargo {
            return Some(cargo.to_owned());
        }
        let cargo = rustc.with_file_name("cargo").with_extension(EXE_EXTENSION);
        cargo.is_file().then_some(cargo)
    }

    pub fn get_profiles(&self) -> &[Profile] {
        self.profiles
    }
}

fn toolchain_from_rustc(
    rustc: PathBuf,
    id: String,
    config: ToolchainConfig<'_>,
) -> anyhow::Result<Toolchain> {
    let rustdoc =
        if let Some(rustdoc) = &config.rustdoc {
            Some(rustdoc.canonicalize().with_context(|| {
                format!("failed to canonicalize rustdoc executable {rustdoc:?}")
            })?)
        } else if config.profiles.iter().any(|p| p.is_doc()) {
            // We need a `rustdoc`. Look for one next to `rustc`.
            if let Ok(rustdoc) = rustc
                .with_file_name("rustdoc")
                .with_extension(rustc.extension().unwrap_or_default())
                .canonicalize()
            {
                debug!("found rustdoc: {:?}", rustdoc);
                Some(rustdoc)
            } else {
                anyhow::bail!(
                    "'Doc' or 'DocJson' build specified but '--rustdoc' not specified and no \
                    'rustdoc' found next to 'rustc'"
                );
            }
        } else {
            // No `rustdoc` provided, but none needed.
            None
        };

    let clippy = if let Some(clippy) = &config.clippy {
        Some(
            clippy
                .canonicalize()
                .with_context(|| format!("failed to canonicalize clippy executable {clippy:?}"))?,
        )
    } else if config.profiles.contains(&Profile::Clippy) {
        // We need a `clippy`. Look for one next to `rustc`.
        if let Ok(clippy) = rustc
            .with_file_name("clippy-driver")
            .with_extension(rustc.extension().unwrap_or_default())
            .canonicalize()
        {
            debug!("found clippy: {:?}", clippy);
            Some(clippy)
        } else {
            anyhow::bail!(
                "'Clippy' build specified but '--clippy' not specified and no 'clippy-driver' found \
                    next to 'rustc'"
            );
        }
    } else {
        // No `clippy` provided, but none needed.
        None
    };
    let cargo = if let Some(cargo) = config.cargo_for_rustc(&rustc) {
        cargo
            .canonicalize()
            .with_context(|| format!("failed to canonicalize cargo executable {cargo:?}"))?
    } else {
        // Local compiler builds (e.g. stage1) may not include Cargo.
        let output = Command::new("rustup")
            .args(["which", "cargo", "--toolchain=nightly"])
            .output()
            .context("failed to run `rustup which cargo --toolchain=nightly`")?;
        if !output.status.success() {
            anyhow::bail!(
                "`rustup which cargo --toolchain=nightly` exited with status {}\nstderr={}",
                output.status,
                String::from_utf8_lossy(&output.stderr)
            )
        }
        let s = String::from_utf8(output.stdout)
            .context("failed to convert `rustup which cargo --toolchain=nightly` output to utf8")?;

        PathBuf::from(s.trim())
    };
    debug!("found cargo: {:?}", cargo);
    let host_lib_dir = get_lib_dir_from_rustc(&rustc).context("Cannot find libdir for rustc")?;
    let target_lib_dir = target_libdir_from_host_libdir(&host_lib_dir, config.target_triple);

    let mut components = ToolchainComponents::from_binaries_and_libdir(
        rustc,
        rustdoc,
        clippy,
        cargo,
        &host_lib_dir,
        &target_lib_dir,
    )?;
    components.cargo_configs = config.cargo_configs.to_vec();
    Ok(Toolchain {
        components,
        id,
        triple: config.target_triple.to_string(),
    })
}

fn get_lib_dir_from_rustc(rustc: &Path) -> anyhow::Result<PathBuf> {
    let output = Command::new(rustc).arg("--print").arg("sysroot").output()?;
    if !output.status.success() {
        anyhow::bail!(
            "rustc failed to provide sysroot, exit status: {}\nstderr: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let sysroot_path = String::from_utf8_lossy(&output.stdout);
    let lib_dir = Path::new(sysroot_path.as_ref().trim()).join("lib");
    if !lib_dir.exists() {
        anyhow::bail!(
            "rustc returned non-existent sysroot: `{}`",
            lib_dir.display()
        );
    }
    Ok(lib_dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;

    #[test]
    fn prefer_toolchain_cargo_unless_overridden() {
        let dir = tempfile::tempdir().unwrap();
        let rustc = dir.path().join("rustc").with_extension(EXE_EXTENSION);
        let cargo = dir.path().join("cargo").with_extension(EXE_EXTENSION);
        let config = ToolchainConfig::new(&[], &[], "host");

        assert_eq!(config.cargo_for_rustc(&rustc), None);
        File::create(&cargo).unwrap();
        assert_eq!(config.cargo_for_rustc(&rustc), Some(cargo));

        let other = dir.path().join("other-cargo");
        let config = config.cargo(Some(&other), &[]);
        assert_eq!(config.cargo_for_rustc(&rustc), Some(other));
    }

    #[test]
    fn fill_libraries() {
        let mut components = ToolchainComponents::default();

        let temp_dir: tempfile::TempDir = tempfile::tempdir().unwrap();
        let host_libdir = temp_dir.path();
        let target_libdir = target_libdir_from_host_libdir(host_libdir, "foo");
        std::fs::create_dir_all(&target_libdir).unwrap();

        let lib_rustc_path = create_lib(host_libdir, "librustc_driver.so");
        let lib_std_path = create_lib(
            &host_libdir.join("rustlib").join("foo").join("lib"),
            "libstd.so",
        );
        let lib_new_llvm_path = create_lib(host_libdir, "libLLVM.so.18.1-rust-1.78.0-nightly");

        components
            .fill_libraries(host_libdir, &target_libdir)
            .unwrap();

        assert_eq!(components.lib_rustc, Some(lib_rustc_path));
        assert_eq!(components.lib_std, Some(lib_std_path));
        assert_eq!(components.lib_llvm, Some(lib_new_llvm_path));
    }

    #[test]
    fn fill_old_llvm_library() {
        let mut components = ToolchainComponents::default();
        let lib_old_llvm = "libLLVM-17-rust-1.76.0-stable.so";

        // create mock dir and libraries
        let temp_dir: tempfile::TempDir = tempfile::tempdir().unwrap();
        let host_libdir = temp_dir.path();
        let target_libdir = target_libdir_from_host_libdir(host_libdir, "foo");
        std::fs::create_dir_all(&target_libdir).unwrap();

        let lib_old_llvm_path = create_lib(host_libdir, lib_old_llvm);

        components
            .fill_libraries(
                host_libdir,
                &target_libdir_from_host_libdir(temp_dir.path(), "foo"),
            )
            .unwrap();

        assert_eq!(components.lib_llvm, Some(lib_old_llvm_path));
    }

    fn create_lib(path: &Path, lib_name: &str) -> PathBuf {
        let lib_path = path.join(lib_name);
        File::create(&lib_path).unwrap();
        lib_path
    }
}
