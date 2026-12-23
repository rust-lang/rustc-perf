use crate::compile::benchmark::category::Category;
use crate::compile::benchmark::codegen_backend::CodegenBackend;
use crate::compile::benchmark::frontend_threads::FrontendThreads;
use crate::compile::benchmark::patch::Patch;
use crate::compile::benchmark::profile::Profile;
use crate::compile::benchmark::scenario::Scenario;
use crate::compile::benchmark::target::Target;
use crate::compile::execute::{CargoProcess, Processor};
use crate::toolchain::Toolchain;
use crate::utils::wait_for_future;
use anyhow::{Context, bail};
use database::selector::CompileTestCase;
use log::debug;
use std::collections::{HashMap, HashSet};
use std::fmt::{Display, Formatter};
use std::fs::File;
use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

pub mod category;
pub mod codegen_backend;
pub mod frontend_threads;
pub(crate) mod patch;
pub mod profile;
pub mod scenario;
pub mod target;

fn default_runs() -> usize {
    3
}

#[derive(
    Debug, Default, PartialEq, Copy, Clone, serde::Serialize, serde::Deserialize, clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum ArtifactType {
    Binary,
    #[default]
    Library,
}

impl Display for ArtifactType {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        match self {
            ArtifactType::Binary => f.write_str("binary"),
            ArtifactType::Library => f.write_str("library"),
        }
    }
}

/// This is the internal representation of an individual benchmark's
/// perf-config.json file.
#[derive(Debug, Clone, serde::Deserialize)]
pub struct BenchmarkConfig {
    cargo_opts: Option<String>,
    cargo_rustc_opts: Option<String>,
    cargo_toml: Option<String>,
    #[serde(default)]
    disabled: bool,
    #[serde(default = "default_runs")]
    runs: usize,

    /// The file that should be touched to ensure cargo re-checks the leaf crate
    /// we're interested in. Likely, something similar to `src/lib.rs`. The
    /// default if this is not present is to touch all .rs files in the
    /// directory that `Cargo.toml` is in.
    #[serde(default)]
    touch_file: Option<String>,

    category: Category,

    /// Profiles that are not useful for this benchmark.
    /// They will be ignored during benchmarking.
    #[serde(default)]
    excluded_profiles: HashSet<Profile>,

    /// Scenarios that are not useful for this benchmark.
    /// They will be ignored during benchmarking.
    #[serde(default)]
    excluded_scenarios: HashSet<Scenario>,

    artifact: ArtifactType,

    /// Which package from a workspace should be compiled
    #[serde(default)]
    package: Option<String>,

    /// Override the default frontend thread counts with which this benchmark should be benchmarked.
    #[serde(default)]
    frontend_threads: Option<Vec<FrontendThreads>>,
}

impl BenchmarkConfig {
    pub fn category(&self) -> Category {
        self.category
    }

    pub fn artifact(&self) -> ArtifactType {
        self.artifact
    }

    pub fn iterations(&self) -> usize {
        self.runs
    }

    pub fn frontend_threads(&self) -> Option<&[FrontendThreads]> {
        self.frontend_threads.as_deref()
    }
}

#[derive(Copy, Clone, Debug)]
pub enum BenchmarkEnvironment {
    /// Local benchmark.
    Local,
    /// Benchmark performed on the rustc-perf production website, through the job queue.
    /// The behaviour this has:
    /// - Don't benchmark the `Incr*` scenarios on `Profile::Opt`
    Production,
}

#[derive(Ord, PartialOrd, Eq, PartialEq, Clone, Hash, Debug)]
pub struct BenchmarkName(pub String);

impl<'a> From<&'a str> for BenchmarkName {
    fn from(value: &'a str) -> Self {
        Self(value.to_string())
    }
}

impl std::fmt::Display for BenchmarkName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(Clone)]
pub struct Benchmark {
    pub name: BenchmarkName,
    pub path: PathBuf,
    pub patches: Vec<Patch>,
    config: BenchmarkConfig,
}

// These two "leaf" benchmark parameters are nested together,
// because different values of scenarios and frontend threads can share the same target dir.
struct LeafParameters {
    scenario: Scenario,
    frontend_threads: FrontendThreads,
}

pub struct BenchmarkDir {
    dir: TempDir,
    profile: Profile,
    backend: CodegenBackend,
    target: Target,
    leaf_parameters: Vec<LeafParameters>,
}

impl Benchmark {
    pub fn new(name: String, path: PathBuf) -> anyhow::Result<Self> {
        let mut patches = vec![];
        for entry in std::fs::read_dir(&path)? {
            let entry = entry?;
            let path = entry.path();
            if let Some(ext) = path.extension()
                && ext == "patch"
            {
                patches.push(path.clone());
            }
        }

        let mut patches: Vec<_> = patches.into_iter().map(Patch::new).collect();
        patches.sort_by_key(|p| p.index);

        let config_path = path.join("perf-config.json");
        let config: BenchmarkConfig = if config_path.exists() {
            serde_json::from_reader(
                File::open(&config_path)
                    .with_context(|| format!("failed to open {config_path:?}"))?,
            )
            .with_context(|| format!("failed to parse {config_path:?}"))?
        } else {
            bail!("missing a perf-config.json file for `{}`", name);
        };

        Ok(Benchmark {
            name: BenchmarkName(name),
            path,
            patches,
            config,
        })
    }

    pub fn category(&self) -> Category {
        self.config.category
    }

    #[cfg(windows)]
    fn copy(from: &Path, to: &Path) -> anyhow::Result<()> {
        crate::utils::fs::robocopy(from, to, &[])
    }

    #[cfg(unix)]
    fn copy(from: &Path, to: &Path) -> anyhow::Result<()> {
        use crate::command_output;
        use std::process::Command;

        let mut cmd = Command::new("cp");
        cmd.arg("-pLR").arg(from).arg(to);
        command_output(&mut cmd)?;
        Ok(())
    }

    fn make_temp_dir(&self, base: &Path) -> anyhow::Result<TempDir> {
        // Appending `.` means we copy just the contents of `base` into
        // `tmp_dir`, rather than `base` itself.
        let mut base_dot = base.to_path_buf();
        base_dot.push(".");
        let tmp_dir = TempDir::new()?;
        Self::copy(&base_dot, tmp_dir.path())
            .with_context(|| format!("copying {} to tmp dir", self.name))?;
        Ok(tmp_dir)
    }

    fn mk_cargo_process<'a>(
        &'a self,
        toolchain: &'a Toolchain,
        cwd: &'a Path,
        profile: Profile,
        backend: CodegenBackend,
        target: Target,
        frontend_threads: FrontendThreads,
    ) -> CargoProcess<'a> {
        let mut cargo_args = self
            .config
            .cargo_opts
            .clone()
            .unwrap_or_default()
            .split_whitespace()
            .map(String::from)
            .collect::<Vec<_>>();
        if let Some(count) = std::env::var("CARGO_THREAD_COUNT")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
        {
            cargo_args.push(format!("-j{count}"));
        }

        CargoProcess {
            toolchain,
            processor_name: self.name.clone(),
            cwd,
            profile,
            backend,
            incremental: false,
            processor_etc: None,
            manifest_path: self
                .config
                .cargo_toml
                .clone()
                .unwrap_or_else(|| String::from("Cargo.toml")),
            cargo_args,
            rustc_args: self
                .config
                .cargo_rustc_opts
                .clone()
                .unwrap_or_default()
                .split_whitespace()
                .map(String::from)
                .collect(),
            touch_file: self.config.touch_file.clone(),
            jobserver: None,
            target,
            frontend_threads,
            workspace_package: self.config.package.clone(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn prepare_and_measure(
        &self,
        processor: &mut dyn Processor,
        profiles: &[Profile],
        scenarios: &[Scenario],
        backends: &[CodegenBackend],
        environment: BenchmarkEnvironment,
        toolchain: &Toolchain,
        iterations: Option<usize>,
        targets: &[Target],
        frontend_threads_counts: &[FrontendThreads],
        already_computed: &hashbrown::HashSet<CompileTestCase>,
    ) -> anyhow::Result<()> {
        let benchmark_dirs = self.prepare(
            profiles,
            scenarios,
            backends,
            environment,
            toolchain,
            targets,
            frontend_threads_counts,
            already_computed,
        )?;
        self.measure(processor, toolchain, iterations, benchmark_dirs)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    pub fn prepare(
        &self,
        profiles: &[Profile],
        scenarios: &[Scenario],
        backends: &[CodegenBackend],
        environment: BenchmarkEnvironment,
        toolchain: &Toolchain,
        targets: &[Target],
        frontend_threads_counts: &[FrontendThreads],
        already_computed: &hashbrown::HashSet<CompileTestCase>,
    ) -> anyhow::Result<Vec<BenchmarkDir>> {
        if self.config.disabled {
            eprintln!("Skipping {}: disabled", self.name);
            bail!("disabled benchmark");
        }

        let profiles: Vec<Profile> = profiles
            .iter()
            .copied()
            .filter(|profile| !self.config.excluded_profiles.contains(profile))
            .collect();

        if profiles.is_empty() {
            eprintln!("Skipping {}: no profiles selected", self.name);
            return Ok(vec![]);
        }

        let scenarios: Vec<Scenario> = scenarios
            .iter()
            .copied()
            .filter(|scenario| !self.config.excluded_scenarios.contains(scenario))
            .collect();

        if scenarios.is_empty() {
            eprintln!("Skipping {}: no scenarios selected", self.name);
            return Ok(vec![]);
        }

        // Materialize the test cases that we want to benchmark
        // We need to handle scenarios a bit specially, because they share the target directory
        let mut benchmark_dirs: Vec<BenchmarkDir> = vec![];

        for backend in backends {
            for profile in &profiles {
                for target in targets {
                    let mut remaining_params: Vec<LeafParameters> = vec![];

                    for &frontend_threads in frontend_threads_counts {
                        // Do we have any scenarios left to compute?
                        let remaining_scenarios = scenarios.iter().filter(|scenario| {
                            self.should_run_scenario(
                                scenario,
                                &frontend_threads,
                                profile,
                                backend,
                                target,
                                environment,
                                already_computed,
                            )
                        });
                        remaining_params.extend(remaining_scenarios.map(|&scenario| {
                            LeafParameters {
                                scenario,
                                frontend_threads,
                            }
                        }));
                    }

                    if remaining_params.is_empty() {
                        continue;
                    }

                    let temp_dir = self.make_temp_dir(&self.path)?;
                    benchmark_dirs.push(BenchmarkDir {
                        dir: temp_dir,
                        profile: *profile,
                        backend: *backend,
                        target: *target,
                        leaf_parameters: remaining_params,
                    });
                }
            }
        }

        if benchmark_dirs.is_empty() {
            eprintln!(
                "Skipping {}: all test cases were previously computed",
                self.name
            );
            return Ok(vec![]);
        }

        eprintln!("Preparing {}", self.name);

        // In parallel (but with a limit to the number of CPUs), prepare all
        // profiles. This is done in parallel vs. sequentially because:
        //  * We don't record any measurements during this phase, so the
        //    performance need not be consistent.
        //  * We want to make use of the reality that rustc is single-threaded
        //    during a good portion of compilation; that means that it is faster
        //    to run this preparation when we can interleave rustc's as needed
        //    rather than fully sequentially, where we have long periods of a
        //    single CPU core being used.
        //
        // As one example, with a full (All profiles x All scenarios)
        // configuration, script-servo-2 took 2995s without this parallelization
        // and 2915s with. This is a small win, admittedly, but even a few
        // minutes shaved off is important -- and there's not too much mangling
        // of our code needed to get this to work. This benchmark has since been
        // deleted, but the optimization holds for other crates as well.
        //
        // Ideally we would not separately build build-script's (which are
        // otherwise shared between the configurations), but there's no good way
        // to do this in Cargo today. We would also ideally build in the same
        // target directory, but that's also not possible, as Cargo takes a
        // target-directory global lock during compilation.
        //
        // To avoid potential problems with recompilations, artifacts compiled by
        // different codegen backends are stored in separate directories.
        let preparation_start = std::time::Instant::now();
        std::thread::scope::<_, anyhow::Result<()>>(|s| {
            let server = jobserver::Client::new(
                std::thread::available_parallelism()
                    .expect("Cannot get core count")
                    .get(),
            )
            .context("jobserver::new")?;
            let mut threads = Vec::with_capacity(benchmark_dirs.len());
            for benchmark_dir in &benchmark_dirs {
                let server = server.clone();
                let thread = s.spawn::<_, anyhow::Result<()>>(move || {
                    wait_for_future(async move {
                        let server = server.clone();
                        self.mk_cargo_process(
                            toolchain,
                            benchmark_dir.dir.path(),
                            benchmark_dir.profile,
                            benchmark_dir.backend,
                            benchmark_dir.target,
                            // FIXME: use the default number of threads instead of hardcoding it to
                            // one.
                            FrontendThreads::new(1),
                        )
                        .jobserver(server)
                        .run_rustc(false)
                        .await?;
                        Ok::<(), anyhow::Error>(())
                    })?;
                    Ok(())
                });
                threads.push(thread);
            }

            // Propagate all potential errors and panics eagerly as an error to avoid panicking
            // the scope.
            for thread in threads {
                let result = thread
                    .join()
                    .map_err(|error| anyhow::anyhow!("Preparation panicked: {error:?}"))?;
                result?;
            }

            Ok(())
        })?;
        log::trace!(
            "preparing {} took {:.3} seconds",
            self.name,
            preparation_start.elapsed().as_secs_f64()
        );

        Ok(benchmark_dirs)
    }

    /// Run a specific benchmark under a processor + profiler combination.
    pub async fn measure(
        &self,
        processor: &mut dyn Processor,
        toolchain: &Toolchain,
        iterations: Option<usize>,
        benchmark_dirs: Vec<BenchmarkDir>,
    ) -> anyhow::Result<()> {
        if benchmark_dirs.is_empty() {
            return Ok(());
        }
        let iterations = iterations.unwrap_or(self.config.runs);

        // We need to hold on to the directories to keep the files alive until
        // the processor post-processes them. We also store them in `ManuallyDrop`
        // so that they are not deleted when an error occurs.
        let mut timing_dirs: Vec<ManuallyDrop<TempDir>> = vec![];

        let benchmark_start = std::time::Instant::now();
        for benchmark_dir in &benchmark_dirs {
            let backend = benchmark_dir.backend;
            let profile = benchmark_dir.profile;
            let target = benchmark_dir.target;
            let scenarios = &benchmark_dir.leaf_parameters;

            {
                let mut frontend_threads = scenarios
                    .iter()
                    .map(|s| s.frontend_threads)
                    .collect::<Vec<_>>();
                frontend_threads.sort_unstable();
                frontend_threads.dedup();
                let mut scenarios = scenarios.iter().map(|s| s.scenario).collect::<Vec<_>>();
                scenarios.sort_unstable();
                scenarios.dedup();
                eprintln!(
                    "Running {}: {profile:?} + {scenarios:?} + {backend:?} + {target:?} + {frontend_threads:?}",
                    self.name,
                );
            }

            // Group scenarios by frontend thread counts
            let mut scenario_map: HashMap<FrontendThreads, Vec<Scenario>> = HashMap::new();
            for params in scenarios {
                scenario_map
                    .entry(params.frontend_threads)
                    .or_default()
                    .push(params.scenario);
            }

            for (frontend_threads, scenarios) in scenario_map {
                // We want at least two runs for all benchmarks (since we run
                // self-profile separately).
                processor.start_first_collection();
                for i in 0..std::cmp::max(iterations, 2) {
                    if i == 1 {
                        let different = processor.finished_first_collection();
                        if iterations == 1 && !different {
                            // Don't run twice if this processor doesn't need it and
                            // we've only been asked to run once.
                            break;
                        }
                    }
                    log::debug!("Benchmark iteration {}/{}", i + 1, iterations);

                    // Copy the prepared target directory into a temporary directory, so that we
                    // have a fresh copy for each iteration.
                    // Don't delete the directory on error.
                    let timing_dir =
                        ManuallyDrop::new(self.make_temp_dir(benchmark_dir.dir.path())?);
                    let cwd = timing_dir.path();

                    // A full non-incremental build.
                    if scenarios.contains(&Scenario::Full) {
                        self.mk_cargo_process(
                            toolchain,
                            cwd,
                            profile,
                            backend,
                            target,
                            frontend_threads,
                        )
                        .processor(processor, Scenario::Full, "Full", None)
                        .run_rustc(true)
                        .await?;
                    }

                    // An incremental build from scratch (slowest incremental case).
                    // This is required for any subsequent incremental builds.
                    if scenarios.iter().any(|s| s.is_incr()) {
                        self.mk_cargo_process(
                            toolchain,
                            cwd,
                            profile,
                            backend,
                            target,
                            frontend_threads,
                        )
                        .incremental(true)
                        .processor(processor, Scenario::IncrFull, "IncrFull", None)
                        .run_rustc(true)
                        .await?;
                    }

                    // An incremental build with no changes (fastest incremental case).
                    if scenarios.contains(&Scenario::IncrUnchanged) {
                        self.mk_cargo_process(
                            toolchain,
                            cwd,
                            profile,
                            backend,
                            target,
                            frontend_threads,
                        )
                        .incremental(true)
                        .processor(processor, Scenario::IncrUnchanged, "IncrUnchanged", None)
                        .run_rustc(true)
                        .await?;
                    }

                    if scenarios.contains(&Scenario::IncrPatched) {
                        for (i, patch) in self.patches.iter().enumerate() {
                            log::debug!("applying patch {}", patch.name);
                            patch.apply(cwd).map_err(|s| anyhow::anyhow!("{}", s))?;

                            // An incremental build with some changes (realistic
                            // incremental case).
                            let scenario_str = format!("IncrPatched{i}");
                            self.mk_cargo_process(
                                toolchain,
                                cwd,
                                profile,
                                backend,
                                target,
                                frontend_threads,
                            )
                            .incremental(true)
                            .processor(processor, Scenario::IncrPatched, &scenario_str, Some(patch))
                            .run_rustc(true)
                            .await?;
                        }
                    }
                    timing_dirs.push(timing_dir);
                }
            }
        }
        log::trace!(
            "benchmarking {} took {:.3} seconds",
            self.name,
            benchmark_start.elapsed().as_secs_f64()
        );
        processor.postprocess_results().await;

        // Now we can release the directories
        for dir in timing_dirs {
            drop(ManuallyDrop::into_inner(dir));
        }

        Ok(())
    }

    /// Return true if the given `scenario` should be computed.
    #[expect(clippy::too_many_arguments)]
    fn should_run_scenario(
        &self,
        scenario: &Scenario,
        frontend_threads: &FrontendThreads,
        profile: &Profile,
        backend: &CodegenBackend,
        target: &Target,
        environment: BenchmarkEnvironment,
        already_computed: &hashbrown::HashSet<CompileTestCase>,
    ) -> bool {
        if scenario.is_incr() && profile.is_doc() {
            return false;
        }
        match environment {
            BenchmarkEnvironment::Production => {
                // This configuration makes benchmarks quite slower, and it is not something that
                // we would typically optimize for, so skip it in production.
                if *profile == Profile::Opt && scenario.is_incr() {
                    return false;
                }
            }
            BenchmarkEnvironment::Local => {}
        }

        let benchmark = database::Benchmark::from(self.name.0.as_str());
        let profile: database::Profile = (*profile).into();
        let backend: database::CodegenBackend = (*backend).into();
        let target: database::Target = (*target).into();
        let frontend_threads: database::FrontendThreads = (*frontend_threads).into();

        match scenario {
            // For these scenarios, we can simply check if they were benchmarked or not
            Scenario::Full | Scenario::IncrFull | Scenario::IncrUnchanged => {
                let test_case = CompileTestCase {
                    benchmark,
                    profile,
                    backend,
                    target,
                    scenario: match scenario {
                        Scenario::Full => database::Scenario::Empty,
                        Scenario::IncrFull => database::Scenario::IncrementalEmpty,
                        Scenario::IncrUnchanged => database::Scenario::IncrementalFresh,
                        Scenario::IncrPatched => unreachable!(),
                    },
                    frontend_threads,
                };
                !already_computed.contains(&test_case)
            }
            // For incr-patched, it is a bit more complicated.
            // If there is at least a single uncomputed `IncrPatched`, we need to rerun
            // all of them, because they stack on top of one another.
            // Note that we don't need to explicitly include `IncrFull` if `IncrPatched`
            // is selected, as the benchmark code will always run `IncrFull` before `IncrPatched`.
            Scenario::IncrPatched => self.patches.iter().any(|patch| {
                let test_case = CompileTestCase {
                    benchmark,
                    profile,
                    scenario: database::Scenario::IncrementalPatch(patch.name),
                    frontend_threads,
                    backend,
                    target,
                };
                !already_computed.contains(&test_case)
            }),
        }
    }

    pub fn config(&self) -> &BenchmarkConfig {
        &self.config
    }
}

/// Directory containing compile-time benchmarks.
/// We measure how long does it take to compile these crates.
pub fn compile_benchmark_dir() -> PathBuf {
    PathBuf::from("collector/compile-benchmarks")
}

pub enum CompileBenchmarkFilter<'a> {
    All,
    /// Select benchmarks exactly matching the given benchmark names.
    Exact(&'a [String]),
    /// Select benchmarks matching the given prefixes/suffixes.
    Fuzzy {
        include: &'a [String],
        exclude: &'a [String],
        exclude_suffix: &'a [String],
    },
}

pub fn get_compile_benchmarks(
    benchmark_dir: &Path,
    filter: CompileBenchmarkFilter<'_>,
) -> anyhow::Result<Vec<Benchmark>> {
    let mut paths = Vec::new();
    for entry in std::fs::read_dir(benchmark_dir)
        .with_context(|| format!("failed to list benchmark dir '{}'", benchmark_dir.display()))?
    {
        let entry = entry?;
        let path = entry.path();
        let name = match entry.file_name().into_string() {
            Ok(s) => s,
            Err(e) => bail!("non-utf8 benchmark name: {:?}", e),
        };

        if !entry.file_type()?.is_dir() {
            debug!("benchmark {} - ignored", name);
            continue;
        }

        paths.push((path, name));
    }

    let mut benchmarks = match filter {
        CompileBenchmarkFilter::All => paths
            .into_iter()
            .map(|(path, name)| Benchmark::new(name, path))
            .collect::<anyhow::Result<Vec<Benchmark>>>()?,
        CompileBenchmarkFilter::Exact(names) => {
            // Convert `paths` to hashmap for efficient lookup
            let mut paths_map = paths
                .into_iter()
                .map(|(path, name)| (name, Some(path)))
                .collect::<HashMap<_, _>>();
            names
                .iter()
                .map(|name| match paths_map.get_mut(name) {
                    Some(path @ Some(_)) => Benchmark::new(name.clone(), path.take().unwrap()),
                    Some(None) => bail!("Compile benchmark `{name}` specified multiple times"),
                    None => bail!("Compile benchmark `{name}` does not exist"),
                })
                .collect::<anyhow::Result<Vec<Benchmark>>>()?
        }
        CompileBenchmarkFilter::Fuzzy {
            include,
            exclude,
            exclude_suffix,
        } => select_benchmarks_fuzzy(paths, include, exclude, exclude_suffix)?,
    };

    benchmarks.sort_by_key(|benchmark| benchmark.name.clone());

    if benchmarks.is_empty() {
        eprintln!("Warning: no benchmarks selected! Try less strict filters.");
    }

    Ok(benchmarks)
}

fn select_benchmarks_fuzzy(
    paths: Vec<(PathBuf, String)>,
    include: &[String],
    exclude: &[String],
    exclude_suffix: &[String],
) -> anyhow::Result<Vec<Benchmark>> {
    let mut benchmarks = Vec::new();

    // For each --include/--exclude entry, we count how many times it's used,
    // to enable `check_for_unused` below.
    fn to_hashmap(xyz: &[String]) -> HashMap<&str, usize> {
        xyz.iter().map(|x| (x.as_ref(), 0)).collect()
    }

    let mut includes = to_hashmap(include);
    let mut excludes = to_hashmap(exclude);
    let mut exclude_suffixes = to_hashmap(exclude_suffix);

    for (path, name) in paths.clone() {
        let mut skip = false;

        let name_matches_prefix = |prefixes: &mut HashMap<&str, usize>| {
            substring_matches(prefixes, |prefix| name.starts_with(prefix))
        };

        if !includes.is_empty() {
            skip |= !name_matches_prefix(&mut includes);
        }
        if !excludes.is_empty() {
            skip |= name_matches_prefix(&mut excludes);
        }
        if !exclude_suffixes.is_empty() {
            skip |= substring_matches(&mut exclude_suffixes, |suffix| name.ends_with(suffix));
        }
        if skip {
            continue;
        }

        debug!("benchmark `{}`- registered", name);
        benchmarks.push(Benchmark::new(name, path)?);
    }

    // All prefixes/suffixes must be used at least once. This is to catch typos.
    let check_for_unused = |option, substrings: HashMap<&str, usize>| {
        if !substrings.is_empty() {
            let unused: Vec<_> = substrings
                .into_iter()
                .filter_map(|(i, n)| if n == 0 { Some(i) } else { None })
                .collect();
            if !unused.is_empty() {
                bail!(
                    r#"Warning: one or more unused --{} entries: {:?} found.
Expected zero or more entries or substrings from list: {:?}."#,
                    option,
                    unused,
                    paths.iter().map(|(_, name)| name).collect::<Vec<_>>(),
                );
            }
        }
        Ok(())
    };

    check_for_unused("include", includes)?;
    check_for_unused("exclude", excludes)?;
    check_for_unused("exclude-suffix", exclude_suffixes)?;

    Ok(benchmarks)
}

/// Helper to verify if a benchmark name matches a given substring, like a prefix or a suffix. The
/// `predicate` closure will be passed each substring from `substrings` until it returns true, and
/// in that case the substring's number of uses in the map will be increased.
fn substring_matches(
    substrings: &mut HashMap<&str, usize>,
    predicate: impl Fn(&str) -> bool,
) -> bool {
    for (substring, n) in substrings.iter_mut() {
        if predicate(substring) {
            *n += 1;
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use crate::compile::benchmark::{CompileBenchmarkFilter, get_compile_benchmarks};
    use std::path::Path;

    #[test]
    fn check_compile_benchmarks() {
        // Check that we can deserialize all perf-config.json files in the compile benchmark
        // directory and that they have [workspace] in their Cargo.toml.
        let root = env!("CARGO_MANIFEST_DIR");
        let benchmark_dir = Path::new(root).join("compile-benchmarks");
        let benchmarks =
            get_compile_benchmarks(&benchmark_dir, CompileBenchmarkFilter::All).unwrap();
        assert!(!benchmarks.is_empty());

        for benchmark in benchmarks {
            let dir = benchmark_dir.join(&benchmark.name.0);
            let cargo_toml = std::fs::read_to_string(dir.join("Cargo.toml"))
                .unwrap_or_else(|_| panic!("Cannot read Cargo.toml of {}", benchmark.name));
            assert!(
                cargo_toml.contains("[workspace]"),
                "{} does not contain [workspace] in its Cargo.toml",
                benchmark.name
            );
        }

        // Test that `CompileBenchmarkFilter::Exact` checks whether the benchmarks exist
        assert!(
            get_compile_benchmarks(
                &benchmark_dir,
                CompileBenchmarkFilter::Exact(&["does_not_exist".into()])
            )
            .is_err()
        );

        // Test that `CompileBenchmarkFilter::Exact` checks duplicates
        assert!(
            get_compile_benchmarks(
                &benchmark_dir,
                CompileBenchmarkFilter::Exact(&["syn".into(), "syn".into()])
            )
            .is_err()
        );
    }
}
