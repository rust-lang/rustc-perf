mod utils;

use crate::benchmark_metadata::get_compile_benchmarks_metadata;
use crate::github::comparison_summary::post_comparison_comment;
use crate::job_queue::utils::{parse_release_string, partition_in_place};
use crate::load::SiteCtxt;
use anyhow::Context;
use chrono::{DateTime, Utc};
use collector::benchmark_set::{
    BENCHMARK_SET_RUNTIME_BENCHMARKS, BENCHMARK_SET_RUSTC, get_benchmark_sets_for_target,
};
use collector::compile::benchmark::category::Category;
use database::pool::{JobEnqueueResult, Transaction};
use database::{
    BenchmarkJobKind, BenchmarkJobStatus, BenchmarkRequest, BenchmarkRequestIndex,
    BenchmarkRequestInsertResult, BenchmarkRequestStatus, BenchmarkRequestType,
    BenchmarkRequestWithErrors, CodegenBackend, Connection, Date, PendingBenchmarkRequests,
    Profile, QueuedCommit, Target,
};
use hashbrown::HashMap;
use parking_lot::RwLock;
use std::cmp::Reverse;
use std::sync::Arc;
use std::time::Instant;
use tokio::time::{self, Duration, MissedTickBehavior};

/// Store the latest master commits or do nothing if all of them are
/// already in the database.
async fn create_benchmark_request_master_commits(
    ctxt: &SiteCtxt,
    conn: &dyn database::pool::Connection,
    index: &BenchmarkRequestIndex,
) -> anyhow::Result<()> {
    let now = Utc::now();

    let master_commits = ctxt.get_master_commits();
    // Only consider the last ~month of master commits
    let master_commits = master_commits
        .commits
        .iter()
        .filter(|c| now.signed_duration_since(c.time) < chrono::Duration::days(29));

    for master_commit in master_commits {
        if !index.contains_tag(&master_commit.sha) {
            let pr = master_commit.pr.unwrap_or(0);
            let benchmark = BenchmarkRequest::create_master(
                &master_commit.sha,
                &master_commit.parent_sha,
                pr,
                master_commit.time,
            );
            log::info!("Inserting master benchmark request {benchmark:?}");

            match conn.insert_benchmark_request(&benchmark).await {
                Ok(BenchmarkRequestInsertResult::NothingInserted) => {
                    log::error!(
                        "Failed to insert master benchmark request, request for PR`#{pr}` already exists",
                    );
                }
                Ok(BenchmarkRequestInsertResult::Inserted) => {}
                Err(e) => {
                    log::error!("Failed to insert master benchmark request: {e:?}");
                }
            }
        }
    }
    Ok(())
}

/// Store the latest release commits or do nothing if all of them are
/// already in the database
/// Returns `true` if at least one benchmark request was inserted.
async fn create_benchmark_request_releases(
    conn: &dyn database::pool::Connection,
) -> anyhow::Result<()> {
    log::info!("Checking released artifacts");

    let releases: String = reqwest::get("https://static.rust-lang.org/manifests.txt")
        .await?
        .text()
        .await?;

    let releases = releases
        .lines()
        .rev()
        .filter_map(parse_release_string)
        .take(20);

    for (name, commit_date) in releases {
        let release_request = BenchmarkRequest::create_release(&name, commit_date);
        match conn.insert_benchmark_request(&release_request).await {
            Ok(BenchmarkRequestInsertResult::NothingInserted) => {
                // Artifact is already recorded in the DB
            }
            Ok(BenchmarkRequestInsertResult::Inserted) => {
                log::info!("Inserted release benchmark request {release_request:?}");
            }
            Err(e) => {
                log::error!("Failed to insert release benchmark request: {e}");
            }
        }
    }
    log::info!("Finished checking released artifacts");
    Ok(())
}

/// Sorts try and master requests that are in the `ArtifactsReady` status and return them in the
/// correct queue order, where the first returned request will be the first to be benchmarked next.
/// Doesn't consider in-progress requests or release artifacts.
fn sort_benchmark_requests(pending: PendingBenchmarkRequests) -> Vec<BenchmarkRequest> {
    log::debug!("Sorting benchmark requests. Pending requests: {pending:?}");
    let PendingBenchmarkRequests {
        requests: mut pending,
        completed_parent_tags: mut done,
    } = pending;

    // Ensure all the items are ready to be sorted
    assert!(pending.iter().all(|bmr| {
        matches!(bmr.status(), BenchmarkRequestStatus::ArtifactsReady { .. })
            && (bmr.is_master() || bmr.is_try())
    }));

    let mut finished = 0;
    while finished < pending.len() {
        // The next level is those elements in the unordered queue which
        // are ready to be benchmarked (i.e., those with parent in done or no
        // parent).
        let mut level_len = partition_in_place(pending[finished..].iter_mut(), |bmr| {
            bmr.parent_sha().is_none_or(|parent| done.contains(parent))
        });

        // No commit is ready for benchmarking. This can happen e.g. when a try parent commit
        // was forcefully removed from the master branch of rust-lang/rust.
        // In this case, some benchmark runs just won't have a parent result available.
        if level_len == 0 {
            // As a last-resort attempt, prioritize commits whose parent is unknown.
            // If we have commits C1(parent=C2) and C2(parent=C3) and we do not know anything about
            // C3, it still makes to benchmark C2 before C1, because C1 depends on C2.
            let pending2 = pending.clone();
            let level2_len = partition_in_place(pending[finished..].iter_mut(), |bmr| {
                bmr.parent_sha()
                    .is_none_or(|parent| !pending2.iter().any(|p| p.tag() == Some(parent)))
            });
            if level2_len > 0 {
                level_len = level2_len;
            } else {
                // If that doesn't work just let the commits be benchmarked in the current order
                // that we have.
                if cfg!(test) {
                    panic!("No master/try commit is ready for benchmarking");
                } else {
                    log::warn!("No master/try commit is ready for benchmarking");
                    return pending;
                }
            }
        };

        // Everything in level has the same topological order, then we sort based on heuristics
        let level = &mut pending[finished..][..level_len];
        level.sort_unstable_by_key(|bmr| {
            (
                // Higher priority requests go first
                Reverse(bmr.priority()),
                // Older requests take priority, measured by when artifacts become available
                match bmr.status() {
                    BenchmarkRequestStatus::ArtifactsReady { artifacts_ready_at } => artifacts_ready_at,
                    _ => unreachable!("This method is only called with requests that are in the `ArtifactsReady` state")
                },
                bmr.created_at(),
                // Order master commits before try commits
                if bmr.is_master() { 0 } else { 1 },
            )
        });
        for c in level {
            // As the only `commit_type` that will not have a `tag` is a `Try`
            // with the status of `AwaitingArtifacts` and we have asserted above
            // that all of the statuses of the benchmark requests are
            // `ArtifactsReady` it is implausable for this `expect(...)` to be
            // hit.
            let tag = c
                .tag()
                .expect("Tag should exist on a benchmark request being sorted")
                .to_string();
            done.insert(tag);
        }
        finished += level_len;
    }
    log::debug!("Sorted pending requests: {pending:?}");
    pending
}

/// Creates a benchmark request queue that determines in what order will
/// the requests be benchmarked. The ordering should be created in such a way that
/// after an in-progress request is finished, the ordering of the rest of the queue does not
/// change (unless some other request was added to the queue in the meantime).
///
/// Does not consider requests that are waiting for artifacts or that are already completed.
///
/// The returned order is:
/// - In progress (if present)
/// - First to be benchmarked
/// - Second to be benchmarked
/// - Third to be benchmarked
/// - ...
pub async fn build_queue(
    conn: &dyn database::pool::Connection,
) -> anyhow::Result<Vec<BenchmarkRequest>> {
    // Load ArtifactsReady and InProgress benchmark requests
    let mut pending = conn.load_pending_benchmark_requests().await?;

    // The queue starts with in progress
    let mut queue: Vec<BenchmarkRequest> = pending
        .requests
        .extract_if(.., |request| {
            matches!(request.status(), BenchmarkRequestStatus::InProgress { .. })
        })
        .collect();

    // We sort the in-progress ones based on their created date
    queue.sort_unstable_by_key(|req| req.created_at());

    // Treat in-progress requests as completed for the purposes of sorting.
    // Otherwise, if no requests in `pending` have a completed parent, queue sorting would
    // end in an error due to no parents being ready.
    // This can happen if all pending requests have a parent that is either also pending or
    // in-progress, but not completed.
    //
    // This also allows us to make the queue more stable, because the "future order" will be based
    // on what will happen once the currently in-progress request finishes.
    for in_progress in &queue {
        let tag = in_progress
            .tag()
            .expect("In progress request without a tag");
        pending.completed_parent_tags.insert(tag.to_string());
    }

    // Add release artifacts ordered by the release tag (1.87.0 before 1.88.0) and `created_at`.
    let mut release_artifacts: Vec<BenchmarkRequest> = pending
        .requests
        .extract_if(.., |request| request.is_release())
        .collect();

    release_artifacts.sort_unstable_by(|a, b| {
        a.tag()
            .cmp(&b.tag())
            .then_with(|| a.created_at().cmp(&b.created_at()))
    });

    queue.append(&mut release_artifacts);

    let mut pending = sort_benchmark_requests(pending);
    queue.append(&mut pending);
    Ok(queue)
}

pub async fn estimate_queue_times_using_conn(
    conn: &dyn Connection,
    queue: &[BenchmarkRequest],
) -> Result<impl Iterator<Item = DateTime<Utc>>, anyhow::Error> {
    let in_progress_jobs = conn.get_jobs_of_in_progress_benchmark_requests().await?;
    let completed = conn.get_last_n_completed_benchmark_requests(10).await?;
    Ok(estimate_queue_times_using_jobs(
        queue,
        &in_progress_jobs,
        &completed,
    ))
}

pub fn estimate_queue_times_using_jobs<'a>(
    queue: &'a [BenchmarkRequest],
    in_progress_jobs: &HashMap<String, Vec<database::BenchmarkJob>>,
    completed: &[BenchmarkRequestWithErrors],
) -> impl Iterator<Item = DateTime<Utc>> + use<'a> {
    // Figure out approximately how long was the most recent master benchmark request
    // This ignores the fact that different kinds of requests (e.g. release ones) can have different
    // durations, but these are rare and it's not worth the complexity to have multiple estimates
    // here.
    let expected_duration = completed
        .iter()
        .filter(|req| req.request.is_master() && req.errors.is_empty())
        .filter_map(|req| match req.request.status() {
            BenchmarkRequestStatus::Completed { duration, .. } => Some(duration),
            _ => None,
        })
        .next()
        .unwrap_or(Duration::from_secs(3600));

    // Here we compute the estimated end time for queued requests, and convert the requests to their
    // frontend representation.
    // We assume that at most a single request is in progress
    let now = Utc::now();

    // The estimated start time of the current in-progress request
    let current_request_start = if let Some(req) = queue.first().take_if(|req| req.is_in_progress())
    {
        // Here we need to somehow guess when did the current in-progress request actually start,
        // as we do not have that information readily available
        let request_jobs = in_progress_jobs
            .get(req.tag().expect("In progress request without a tag"))
            .map(|jobs| jobs.as_slice())
            .unwrap_or(&[]);

        // Take the earliest start time, if some job has already started
        // If there are no started jobs yet, just fall back to the current time (we guess that a
        // job will start "any time now")
        request_jobs
            .iter()
            .filter_map(|job| match job.status() {
                BenchmarkJobStatus::Queued => None,
                BenchmarkJobStatus::InProgress { started_at, .. }
                | BenchmarkJobStatus::Completed { started_at, .. } => Some(*started_at),
            })
            .min()
            .unwrap_or(now)
    } else {
        // Assume that the next request (if any) will start at any given moment
        now
    };

    // This assumes that the requested run is not a stable run, but the surrounding code is already wrong for stable runs
    // anyway, and they're very rare so whatever
    let compile_benchmark_count = get_compile_benchmarks_metadata()
        .iter()
        .filter(|(_, meta)| {
            matches!(
                meta.perf_config.category(),
                Category::Primary | Category::Secondary
            )
        })
        .count();

    estimate_queue_times(
        queue,
        expected_duration,
        current_request_start,
        compile_benchmark_count,
    )
}

pub fn estimate_queue_times(
    queue: &[BenchmarkRequest],
    expected_duration: Duration,
    current_request_start: DateTime<Utc>,
    total_benchmark_count: usize,
) -> impl Iterator<Item = DateTime<Utc>> {
    let total_benchmark_count = total_benchmark_count.max(1); // avoid dividing by zero
    queue
        .iter()
        .scan(current_request_start, move |current_time, req| {
            let req_benchmark_count = req.benchmarks().len();
            // For benchmark requests that don't execute all benchmarks, we approximate that each benchmark takes the same time to execute
            // and linearly scale the expected duration
            let benchmark_percentage_executed = if req_benchmark_count == 0 {
                1.0
            } else {
                let ratio = req_benchmark_count as f64 / total_benchmark_count as f64;
                ratio.clamp(0.0, 1.0) // just in case
            };
            *current_time += expected_duration.mul_f64(benchmark_percentage_executed);
            Some(*current_time)
        })
}

/// Create all necessary jobs for the given benchmark request
/// and mark it as being in progress.
/// This is performed atomically, in a transaction.
pub async fn enqueue_benchmark_request(
    conn: &mut dyn database::pool::Connection,
    request: &BenchmarkRequest,
) -> anyhow::Result<()> {
    let mut tx = conn.transaction().await;

    let Some(request_tag) = request.tag() else {
        panic!("Benchmark request {request:?} has no tag");
    };

    log::info!("Enqueuing jobs for request {request:?}");

    let backends = request.backends()?;
    let profiles = request.profiles()?;
    let targets = request.targets()?;
    let benchmarks = request.benchmarks();

    #[derive(PartialEq, Debug)]
    enum EnqueueMode {
        Commit,
        Parent,
    }

    let enqueue_job = async |tx: &mut Box<dyn Transaction>,
                             request_tag,
                             target,
                             backend,
                             profile,
                             benchmark_set,
                             benchmarks,
                             kind,
                             mode: EnqueueMode,
                             is_optional: bool| {
        let result = tx
            .conn()
            .enqueue_benchmark_job(
                request_tag,
                target,
                backend,
                profile,
                benchmark_set,
                benchmarks,
                kind,
                is_optional,
            )
            .await;

        let make_error = |msg| {
            anyhow::anyhow!(
                "Cannot create job for tag {request_tag} (target={target}, backend={backend}, profile={profile}, set={benchmark_set}, kind={kind}, mode={mode:?}): {msg}"
            )
        };

        match result {
            JobEnqueueResult::JobCreated(_) => Ok(()),
            JobEnqueueResult::JobExistedOrParentNotFound => {
                match mode {
                    EnqueueMode::Commit => Err(make_error(
                        "job already exists or parent not found in the DB",
                    )),
                    EnqueueMode::Parent => {
                        // For parents this is expected
                        Ok(())
                    }
                }
            }
            JobEnqueueResult::Other(error) => Err(error),
        }
    };

    // Target x benchmark_set x backend x profile -> BenchmarkJob
    for &target in targets.iter() {
        // We only have X86_64 at the moment and when we add other targets do
        // not want to block the Benchmark request from completing to wait on
        // other targets. Essentially, for the time being, other targets will
        // run in the background
        let is_optional = target.is_optional();

        for benchmark_set in 0..get_benchmark_sets_for_target(target.into()).len() {
            for &backend in backends.iter() {
                for &profile in profiles.iter() {
                    // Cranelift does not support LTO (`lto = "thin"`), which some
                    // benchmarks use, and its optimized results would not be
                    // comparable with LLVM anyway. Only Check and Debug profiles
                    // are thus benchmarked with Cranelift.
                    if backend == CodegenBackend::Cranelift
                        && !matches!(profile, Profile::Check | Profile::Debug)
                    {
                        continue;
                    }

                    enqueue_job(
                        &mut tx,
                        request_tag,
                        target,
                        backend,
                        profile,
                        benchmark_set as u32,
                        &benchmarks,
                        BenchmarkJobKind::Compiletime,
                        EnqueueMode::Commit,
                        is_optional,
                    )
                    .await?;

                    // If there is a parent, we create a job for it too. The
                    // database will ignore it if there is already a job there.
                    // If the parent job has been deleted from the database
                    // but was already benchmarked then the collector will ignore
                    // it as it will see it already has results.
                    if let Some(parent_sha) = request.parent_sha() {
                        enqueue_job(
                            &mut tx,
                            parent_sha,
                            target,
                            backend,
                            profile,
                            benchmark_set as u32,
                            &benchmarks,
                            BenchmarkJobKind::Compiletime,
                            EnqueueMode::Parent,
                            is_optional,
                        )
                        .await?;
                    }
                }
            }
        }

        // Enqueue Runtime job for all targets using LLVM as the backend for
        // runtime benchmarks
        enqueue_job(
            &mut tx,
            request_tag,
            target,
            CodegenBackend::Llvm,
            Profile::Opt,
            BENCHMARK_SET_RUNTIME_BENCHMARKS,
            &benchmarks,
            BenchmarkJobKind::Runtime,
            EnqueueMode::Commit,
            is_optional,
        )
        .await?;
    }

    // Enqueue Rustc job only for x86_64 & LLVM, and if we're not benchmarking a release commit.
    // This benchmark measures how long it takes to build the rust compiler.
    match request.commit_type() {
        BenchmarkRequestType::Try { .. } | BenchmarkRequestType::Master { .. } => {
            enqueue_job(
                &mut tx,
                request_tag,
                Target::X86_64UnknownLinuxGnu,
                CodegenBackend::Llvm,
                Profile::Opt,
                BENCHMARK_SET_RUSTC,
                &benchmarks,
                BenchmarkJobKind::Rustc,
                EnqueueMode::Commit,
                false,
            )
            .await?;
        }
        BenchmarkRequestType::Release { .. } => {}
    }

    tx.conn()
        .set_benchmark_request_in_progress(request_tag)
        .await
        .context("Updating benchmark request status to in progress")?;
    tx.commit().await.context("Transaction commit")?;

    log::info!("Jobs enqueued");

    Ok(())
}

/// Update the state of benchmark requests.
/// If there is a request that has artifacts ready, and nothing is currently in-progress,
/// it will be enqueued.
/// If there is a request whose jobs have all completed, it will be marked as completed.
///
/// Returns benchmark requests that were completed.
async fn process_benchmark_requests(
    conn: &mut dyn database::pool::Connection,
    completed_benchmarks: &mut Vec<BenchmarkRequest>,
) -> anyhow::Result<()> {
    let queue = build_queue(conn).await?;

    log::debug!("Current queue: {queue:?}");

    for request in queue {
        match request.status() {
            BenchmarkRequestStatus::InProgress { .. } => {
                let tag = request.tag().expect("In progress request without a tag");
                if conn
                    .maybe_mark_benchmark_request_as_completed(tag)
                    .await
                    .context("cannot mark benchmark request as completed")?
                {
                    log::info!("Request {tag} marked as completed");
                    completed_benchmarks.push(request);
                    continue;
                }
                break;
            }
            BenchmarkRequestStatus::ArtifactsReady { .. } => {
                enqueue_benchmark_request(conn, &request)
                    .await
                    .context("cannot enqueue benchmark request")?;
                break;
            }
            BenchmarkRequestStatus::WaitingForArtifacts
            | BenchmarkRequestStatus::Completed { .. } => {
                unreachable!("Unexpected request {request:?} found in request queue");
            }
        }
    }
    Ok(())
}

/// Creates new benchmark requests, enqueues jobs for ready benchmark requests and
/// finishes completed benchmark requests.
async fn perform_queue_tick(ctxt: &SiteCtxt) -> anyhow::Result<()> {
    let mut conn = ctxt.conn().await;
    if !conn.supports_job_queue() {
        return Ok(());
    }

    let start = Instant::now();
    let index = conn
        .load_benchmark_request_index()
        .await
        .context("Failed to load benchmark request index")?;
    log::info!(
        "Loading the benchmark request index took {}s",
        start.elapsed().as_secs_f64()
    );

    // Put the master commits into the `benchmark_requests` queue
    if let Err(error) = create_benchmark_request_master_commits(ctxt, &*conn, &index).await {
        log::error!("Could not insert master benchmark requests into the database: {error:?}");
    }
    // Put the releases into the `benchmark_requests` queue
    if let Err(error) = create_benchmark_request_releases(&*conn).await {
        log::error!("Could not insert release benchmark requests into the database: {error:?}");
    }

    let mut completed_benchmarks = vec![];
    // Enqueue waiting requests and try to complete in-progress ones
    let mut result = process_benchmark_requests(&mut *conn, &mut completed_benchmarks)
        .await
        .context("Failed to process benchmark requests");

    // Send a comment to GitHub for completed requests and reload the DB index,
    // regardless whether there was an error when processing the requests or not.
    if !completed_benchmarks.is_empty() {
        result = combine_result(
            result,
            handle_completed_requests(ctxt, &mut *conn, completed_benchmarks)
                .await
                .context("Failed to send comparison comment(s)"),
        );
    }

    // Propagate the error
    result
}

fn combine_result<T>(a: anyhow::Result<T>, b: anyhow::Result<T>) -> anyhow::Result<T> {
    match (a, b) {
        (Ok(v), Ok(_)) => Ok(v),
        (Err(e), Ok(_)) | (Ok(_), Err(e)) => Err(e),
        (Err(e1), Err(e2)) => Err(anyhow::anyhow!("{e2:?}\n\nPreceded by: {e1:?}")),
    }
}

/// Reload the main index and send GitHub comments.
async fn handle_completed_requests(
    ctxt: &SiteCtxt,
    conn: &mut dyn Connection,
    completed_benchmarks: Vec<BenchmarkRequest>,
) -> anyhow::Result<()> {
    // Reload the index, so that it has the new results
    let index = database::Index::load(conn).await;
    log::info!("Index has {} commits", index.commits().len());
    ctxt.index.store(Arc::new(index));

    // Refresh the landing page
    ctxt.landing_page.store(Arc::new(None));

    // Send comments to GitHub
    for request in completed_benchmarks {
        let (is_master, pr, sha, parent_sha) = match request.commit_type() {
            BenchmarkRequestType::Try {
                pr,
                parent_sha,
                sha,
            } => (
                false,
                *pr,
                sha.clone().expect("Completed try commit without a SHA"),
                parent_sha
                    .clone()
                    .expect("Completed try commit without a parent SHA"),
            ),
            BenchmarkRequestType::Master {
                pr,
                sha,
                parent_sha,
            } => (true, *pr, sha.clone(), parent_sha.clone()),
            BenchmarkRequestType::Release { .. } => continue,
        };
        let commit = QueuedCommit {
            pr,
            sha,
            parent_sha,
            include: None,
            exclude: None,
            runs: None,
            commit_date: request.commit_date().map(Date),
            backends: Some(
                request
                    .backends()?
                    .into_iter()
                    .map(|b| b.as_str())
                    .collect::<Vec<_>>()
                    .join(","),
            ),
        };
        log::debug!("Posting comparison comment to {pr}");
        post_comparison_comment(ctxt, commit, is_master).await?;
    }
    Ok(())
}

/// Entry point for the job queue handler, a "cron job" that manages benchmark requests and
/// the job queue.
pub async fn create_job_queue_process(
    site_ctxt: Arc<RwLock<Option<Arc<SiteCtxt>>>>,
    run_interval: Duration,
) {
    // The job queue process will be restarted in case of panics.
    // If it panicked repeatedly because of some transient error, it could lead to 100% CPU
    // utilization and a panic loop.
    // We thus ensure that we will always wait for the specified interval **first** before
    // attempting to run the cron job. In that case even if it panics everytime, the panic won't
    // happen more often than N seconds.
    let mut interval = time::interval(run_interval);
    interval.set_missed_tick_behavior(MissedTickBehavior::Delay);
    interval.reset();

    let ctxt = site_ctxt.clone();

    loop {
        interval.tick().await;

        if let Some(ctxt_clone) = {
            let guard = ctxt.read();
            guard.as_ref().cloned()
        } {
            match perform_queue_tick(&ctxt_clone).await {
                Ok(_) => log::info!("Job queue handler finished"),
                Err(e) => log::error!("Job queue handler failed: {e:?}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::job_queue::{build_queue, estimate_queue_times, process_benchmark_requests};
    use chrono::{TimeZone, Utc};
    use database::pool::JobEnqueueResult;
    use database::tests::builder::CollectorBuilder;
    use database::tests::run_postgres_test;
    use database::{
        BenchmarkJobConclusion, BenchmarkJobKind, BenchmarkRequest, BenchmarkSet, CodegenBackend,
        Profile, Target,
    };
    use std::time::Duration;

    fn create_master(sha: &str, parent: &str, pr: u32) -> BenchmarkRequest {
        BenchmarkRequest::create_master(sha, parent, pr, Utc::now())
    }

    fn create_try(pr: u32) -> BenchmarkRequest {
        BenchmarkRequest::create_try_without_artifacts(pr, "", "", "", "", 0)
    }

    fn create_release(tag: &str) -> BenchmarkRequest {
        BenchmarkRequest::create_release(tag, Utc::now())
    }

    async fn db_insert_requests(
        conn: &dyn database::pool::Connection,
        requests: &[BenchmarkRequest],
    ) {
        for request in requests {
            conn.insert_benchmark_request(request).await.unwrap();
        }
    }

    async fn complete_request(
        db: &dyn database::pool::Connection,
        request_tag: &str,
        collector_name: &str,
        benchmark_set: u32,
        target: Target,
    ) {
        /* Create job for the request */
        match db
            .enqueue_benchmark_job(
                request_tag,
                target,
                CodegenBackend::Llvm,
                Profile::Opt,
                benchmark_set,
                &[],
                BenchmarkJobKind::Compiletime,
                false,
            )
            .await
        {
            JobEnqueueResult::JobCreated(_) => {}
            error => panic!("Unexpected result: {error:?}"),
        }

        let (job, _) = db
            .dequeue_benchmark_job(collector_name, target, BenchmarkSet::new(benchmark_set))
            .await
            .unwrap()
            .unwrap();

        assert_eq!(job.request_tag(), request_tag);

        /* Mark the job as complete */
        db.mark_benchmark_job_as_completed(job.id(), BenchmarkJobConclusion::Success)
            .await
            .unwrap();

        assert!(
            db.maybe_mark_benchmark_request_as_completed(request_tag)
                .await
                .unwrap()
        );
    }

    async fn mark_as_completed(
        conn: &dyn database::pool::Connection,
        shas: &[&str],
        collector_name: &str,
        benchmark_set: u32,
        target: database::Target,
    ) {
        for sha in shas {
            complete_request(conn, sha, collector_name, benchmark_set, target).await;
        }
    }

    fn queue_order_matches(queue: &[BenchmarkRequest], expected: &[&str]) {
        let queue_shas: Vec<&str> = queue.iter().filter_map(|request| request.tag()).collect();
        assert_eq!(queue_shas, expected)
    }

    #[tokio::test]
    async fn queue_ordering() {
        run_postgres_test(|ctx| async {
            let db = ctx.db();
            let target = Target::X86_64UnknownLinuxGnu;
            let collector_name = "collector-1";
            let benchmark_set = 1;

            db.add_collector_config(collector_name, target, benchmark_set, true)
                .await
                .unwrap();
            /* Key:
             * +---------------------+
             * | m - master          |
             * | t - try             |
             * | r - release         |
             * | C - Completed       |
             * | R - Artifacts Ready |
             * | IP - In Progress    |
             * +---------------------+
             *
             * This is the graph we have:
             *              2: A release
             *             +------------+
             *             | r "v1.2.3" |
             *             +------------+
             *
             *
             *
             *                                  1: Currently `in_progress`
             *             +-----------+           +-----------------+
             *             | m "rrr" C | -----+--->| t "try1" IP pr6 |
             *             +-----------+           +-----------------+
             *
             *
             *
             *             +-----------+
             *             | m "aaa" C |
             *             +-----------+
             *                   |
             *                   V
             *           +----------------+
             *           | m "mmm" R pr18 | 5: a master commit
             *           +----------------+
             *
             *             +-----------+
             *             | m "345" C |
             *             +-----------+
             *                   |
             *                   V
             *           +----------------+
             *           | m "123" R pr14 | 3: a master commit, high PR number
             *           +----------------+
             *
             *
             *             +-----------+
             *             | m "bar" C |
             *             +-----------+
             *                   |
             *                   V
             *           +----------------+
             *           | m "foo" R pr15 | 4: a master commit
             *           +----------------+
             *                   |
             *                   V
             *           +----------------+
             *           | t "baz" R pr17 | 6: a try with a low PR, blocked by parent
             *           +----------------+
             **/
            let requests = vec![
                create_master("bar", "parent1", 10),
                create_master("345", "parent2", 11),
                create_master("aaa", "parent3", 12),
                create_master("rrr", "parent4", 13),
                create_master("123", "bar", 14),
                create_master("foo", "345", 15),
                create_try(16),
                create_release("v1.2.3"),
                create_try(17),
                create_master("mmm", "aaa", 18),
            ];

            db_insert_requests(db, &requests).await;
            db.attach_shas_to_try_benchmark_request(16, "try1", "rrr", Utc::now())
                .await
                .unwrap();
            db.set_benchmark_request_in_progress("try1").await.unwrap();
            db.attach_shas_to_try_benchmark_request(17, "baz", "foo", Utc::now())
                .await
                .unwrap();

            mark_as_completed(
                db,
                &["bar", "345", "aaa", "rrr"],
                collector_name,
                benchmark_set,
                target,
            )
            .await;

            let sorted: Vec<BenchmarkRequest> = build_queue(db).await.unwrap();

            queue_order_matches(&sorted, &["try1", "v1.2.3", "123", "foo", "mmm", "baz"]);
            Ok(ctx)
        })
        .await;
    }

    /// Make sure that queue ordering still works even when all pending requests have a parent
    /// that is either also pending or in-progress.
    #[tokio::test]
    async fn queue_ordering_deps_in_queue() {
        run_postgres_test(|mut ctx| async {
            ctx.add_collector(CollectorBuilder::default()).await;

            ctx.insert_master_request("parent", "parent2", 1).await;
            ctx.complete_request("parent").await;

            // In progress
            ctx.insert_master_request("1f88", "parent", 148446).await;
            process_benchmark_requests(ctx.db_mut(), &mut vec![]).await?;

            // Artifacts ready
            ctx.insert_master_request("5f9d", "2038", 148456).await;
            ctx.insert_master_request("90b6", "5f9d", 148462).await;
            ctx.insert_try_request(112049, 0).await;

            let db = ctx.db();
            assert!(
                db.attach_shas_to_try_benchmark_request(112049, "60ce", "1f88", Utc::now())
                    .await
                    .unwrap()
            );
            ctx.insert_master_request("2038", "1f88", 148350).await;

            let queue = build_queue(db).await?;
            queue_order_matches(&queue, &["1f88", "2038", "60ce", "5f9d", "90b6"]);
            Ok(ctx)
        })
        .await;
    }

    #[tokio::test]
    async fn queue_two_master_commits() {
        run_postgres_test(|ctx| async {
            ctx.add_collector(CollectorBuilder::default()).await;

            ctx.insert_master_request("sha1", "sha2", 1).await;
            ctx.insert_master_request("sha2", "sha3", 2).await;

            let queue = build_queue(ctx.db()).await?;
            queue_order_matches(&queue, &["sha2", "sha1"]);
            Ok(ctx)
        })
        .await;
    }

    #[tokio::test]
    async fn queue_priority() {
        run_postgres_test(|ctx| async {
            ctx.add_collector(CollectorBuilder::default()).await;

            ctx.insert_master_request("base", "base2", 1).await;
            ctx.insert_try_request(2, -1).await;
            ctx.db()
                .attach_shas_to_try_benchmark_request(2, "pr2", "base", Utc::now())
                .await
                .unwrap();
            ctx.insert_try_request(3, 0).await;
            ctx.db()
                .attach_shas_to_try_benchmark_request(3, "pr3", "base", Utc::now())
                .await
                .unwrap();
            ctx.insert_try_request(4, 1).await;
            ctx.db()
                .attach_shas_to_try_benchmark_request(4, "pr4", "base", Utc::now())
                .await
                .unwrap();
            ctx.insert_try_request(5, 0).await;
            ctx.db()
                .attach_shas_to_try_benchmark_request(5, "pr5", "base", Utc::now())
                .await
                .unwrap();
            ctx.insert_try_request(6, -1).await;
            ctx.db()
                .attach_shas_to_try_benchmark_request(6, "pr6", "base", Utc::now())
                .await
                .unwrap();

            let queue = build_queue(ctx.db()).await?;
            queue_order_matches(&queue, &["base", "pr4", "pr3", "pr5", "pr2", "pr6"]);
            Ok(ctx)
        })
        .await;
    }

    #[tokio::test]
    async fn queue_oldest_request_first() {
        run_postgres_test(|ctx| async {
            ctx.add_collector(CollectorBuilder::default()).await;

            ctx.insert_master_request("base", "base2", 1).await;
            ctx.insert_try_request(4, 0).await;
            ctx.db()
                .attach_shas_to_try_benchmark_request(4, "pr4", "base", Utc::now())
                .await
                .unwrap();
            ctx.insert_try_request(2, 0).await;
            ctx.db()
                .attach_shas_to_try_benchmark_request(2, "pr2", "base", Utc::now())
                .await
                .unwrap();
            ctx.insert_try_request(3, 0).await;
            ctx.db()
                .attach_shas_to_try_benchmark_request(3, "pr3", "base", Utc::now())
                .await
                .unwrap();

            let queue = build_queue(ctx.db()).await?;
            queue_order_matches(&queue, &["base", "pr4", "pr2", "pr3"]);
            Ok(ctx)
        })
        .await;
    }

    #[tokio::test]
    async fn insert_all_jobs() {
        run_postgres_test(|mut ctx| async {
            ctx.insert_master_request("bar", "baz", 1).await;
            ctx.complete_request("bar").await;
            ctx.insert_master_request("foo", "bar", 1).await;

            process_benchmark_requests(ctx.db_mut(), &mut vec![]).await?;
            let jobs = ctx
                .db()
                .get_jobs_of_in_progress_benchmark_requests()
                .await
                .unwrap()
                .remove("foo")
                .unwrap();
            // runtime + rustc + 10 compile-time jobs (two x64 sets + one arm set)
            assert_eq!(jobs.len(), 18);

            Ok(ctx)
        })
        .await;
    }

    #[test]
    fn test_estimate_queue() {
        let start = Utc.with_ymd_and_hms(0, 1, 1, 0, 0, 0).unwrap();
        insta::assert_compact_debug_snapshot!(
            estimate_queue_times(&[
                BenchmarkRequest::create_try_without_artifacts(0, "", "", "", "", 0),
                BenchmarkRequest::create_try_without_artifacts(0, "", "", "", "", 0),
                BenchmarkRequest::create_try_without_artifacts(0, "", "", "", "", 0),
                BenchmarkRequest::create_try_without_artifacts(0, "", "", "", "", 0),
                BenchmarkRequest::create_try_without_artifacts(0, "", "", "", "", 0),
            ], Duration::from_hours(1), start, 6).collect::<Vec<_>>(),
            @"[0000-01-01T01:00:00Z, 0000-01-01T02:00:00Z, 0000-01-01T03:00:00Z, 0000-01-01T04:00:00Z, 0000-01-01T05:00:00Z]"
        );

        insta::assert_compact_debug_snapshot!(
            estimate_queue_times(&[
                BenchmarkRequest::create_try_without_artifacts(0, "", "", "", "1,2", 0),
                BenchmarkRequest::create_try_without_artifacts(0, "", "", "", "", 0),
                BenchmarkRequest::create_try_without_artifacts(0, "", "", "", "3,4,5", 0),
                BenchmarkRequest::create_try_without_artifacts(0, "", "", "", "6", 0),
                BenchmarkRequest::create_try_without_artifacts(0, "", "", "", "", 0),
            ], Duration::from_hours(1), start, 6).collect::<Vec<_>>(),
            @"[0000-01-01T00:20:00Z, 0000-01-01T01:20:00Z, 0000-01-01T01:50:00Z, 0000-01-01T02:00:00Z, 0000-01-01T03:00:00Z]"
        );
    }
}
