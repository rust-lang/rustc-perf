use crate::api::{ServerResult, github};
use crate::github::{
    BORS_BOT_USER_ID, COMMENT_MARK_TEMPORARY, RUSTC_BOT_USER_ID, client, enqueue_sha,
    github_api_url, parse_homu_comment,
};
use crate::load::SiteCtxt;
use std::fmt::Write;

use crate::api::github::Issue;
use crate::benchmark_metadata::get_compile_benchmarks_metadata;
use crate::github::client::{Client, Commit, GraphQLClient};
use crate::github::triage::{
    TRIAGE_MARKER, TRIAGE_REQUEST_PRIORITY, changed_benchmarks_in_rollup,
    find_and_parse_unrolled_build_comment, triage_body_end_marker, triage_body_start_marker,
};
use database::{
    BenchmarkRequest, BenchmarkRequestCancelResult, BenchmarkRequestInsertResult, CodegenBackend,
    Profile, Target, parse_backends, parse_benchmarks, parse_profiles, parse_targets,
};
use futures::stream::{FuturesUnordered, StreamExt};
use hashbrown::HashMap;
use std::sync::Arc;

pub async fn handle_github_webhook(
    request: github::Request,
    ctxt: Arc<SiteCtxt>,
) -> ServerResult<github::Response> {
    log::info!("handle_github({:?})", request);
    match request {
        github::Request::Issue {
            action,
            repository,
            issue,
            comment,
        } => {
            // Ignore comments from a different repository
            if repository.full_name != ctxt.config.repo_full_name() {
                return Ok(github::Response);
            }

            // Ignore edits and other comment actions
            if action != "created" {
                return Ok(github::Response);
            }

            // Spawn a task to get around the 10s timeout of github webhooks
            tokio::spawn(async {
                handle_issue(ctxt, issue, comment).await;
            });

            Ok(github::Response)
        }
    }
}

const RUST_TIMER_PREFIX: &str = "@rust-timer";

async fn handle_issue(ctxt: Arc<SiteCtxt>, issue: github::Issue, comment: github::Comment) {
    // Do not react to our own comments, to avoid funny loops :)
    if comment.user.id == RUSTC_BOT_USER_ID {
        return;
    }

    let gh_client = client::Client::from_ctxt(&ctxt, github_api_url(&ctxt));
    // Only trust try build results posted by bors, anyone can write a fake homu block
    if comment.user.id == BORS_BOT_USER_ID
        && let Some(sha) = parse_homu_comment(&comment.body).await
    {
        let commit = match gh_client.get_commit(&sha).await {
            Ok(commit) => commit,
            Err(error) => {
                gh_client
                    .post_comment(
                        issue.number,
                        format!("Cannot fetch commit `{sha}` info: {error:?}"),
                    )
                    .await;
                return;
            }
        };

        match enqueue_sha(&ctxt, commit, issue.number).await {
            Ok(Some(mut msg)) => {
                msg.push_str(&format!("\n{COMMENT_MARK_TEMPORARY}"));
                gh_client.post_comment(issue.number, msg).await;
            }
            Ok(None) => {
                // A try build without @rust-timer queue finished
            }
            Err(err) => {
                gh_client.post_comment(issue.number, err).await;
            }
        }
        return;
    }

    // Do not react to @rust-timer commands sent by the bors GitHub App
    if comment.body.contains(RUST_TIMER_PREFIX) && comment.user.id != BORS_BOT_USER_ID {
        handle_rust_timer(ctxt, &gh_client, comment, issue).await;
    }
}

/// The try request does not have a `sha` or a `parent_sha` but we need to keep a record
/// of this commit existing. The DB ensures that there is only one non-completed
/// try benchmark request per `pr`.
async fn record_try_benchmark_request_without_artifacts(
    conn: &dyn database::pool::Connection,
    pr: u32,
    backends: &str,
    profiles: &str,
    targets: &str,
    benchmarks: &str,
    priority: i32,
) -> String {
    let try_request = BenchmarkRequest::create_try_without_artifacts(
        pr, backends, profiles, targets, benchmarks, priority,
    );
    log::info!("Inserting try benchmark request {try_request:?}");

    match conn.insert_benchmark_request(&try_request).await {
        Ok(BenchmarkRequestInsertResult::NothingInserted) => {
            log::info!(
                "Failed to insert try benchmark request, a request for PR`#{pr}` already exists"
            );
            format!(
                "This pull request is already queued and waiting for a try build to finish.

{COMMENT_MARK_TEMPORARY}"
            )
        }
        Ok(BenchmarkRequestInsertResult::Inserted) => {
            format!(
                "Awaiting bors try build completion.

@rustbot label: +S-waiting-on-perf

{COMMENT_MARK_TEMPORARY}"
            )
        }
        Err(e) => {
            log::error!("Failed to insert try benchmark request: {e}");
            "Something went wrong! This is most likely an internal failure, please let us know on [Zulip](https://rust-lang.zulipchat.com/#narrow/channel/242791-t-infra)".to_string()
        }
    }
}

async fn validate_build_command<'a>(cmd: &BuildCommand<'a>) -> Result<(), String> {
    const BASE_URL: &str = "https://ci-artifacts.rust-lang.org/rustc-builds";
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_millis(3000))
        .build()
        .map_err(|e| format!("Failed to build request client {e}"))?;
    let mut futures = FuturesUnordered::new();

    let sha = cmd.sha;
    // Though presently very unlikely, there could be `N` targets
    let targets = cmd
        .params
        .targets
        .map(|targets| {
            targets
                .split(',')
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(|t| t.to_string())
                .collect::<Vec<_>>()
        })
        .unwrap_or_else(|| {
            Target::default_targets()
                .into_iter()
                .map(|t| t.to_string())
                .collect()
        });

    for target in targets {
        let url = format!("{BASE_URL}/{sha}/rustc-nightly-{target}.tar.xz");
        let client = client.clone();

        futures.push(async move {
            let status = client.head(&url).send().await.map(|r| r.status());
            (sha, url, status)
        });
    }

    let mut errors = String::new();
    while let Some((sha, url, status)) = futures.next().await {
        match status {
            Ok(reqwest::StatusCode::NOT_FOUND) => {
                errors += format!(
                    "Missing artifact for sha `{sha}` ({url}); not built yet, try again later.\n"
                )
                .as_str();
            }
            Ok(_) => {}
            Err(e) => {
                errors += format!("Failed to check sha `{sha}` ({url}): {e}. Try again later.\n")
                    .as_str();
            }
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

async fn handle_rust_timer(
    ctxt: Arc<SiteCtxt>,
    main_client: &client::Client,
    comment: github::Comment,
    issue: github::Issue,
) {
    let authorized_users = match get_authorized_users().await {
        Ok(authorized_users) => authorized_users,
        Err(err) => {
            main_client.post_comment(issue.number, err).await;
            return;
        }
    };
    if comment.author_association != github::Association::Owner
        && !authorized_users.contains(&comment.user.id)
    {
        main_client
            .post_comment(
                issue.number,
                format!(
                    "Insufficient permissions to issue commands to rust-timer.
{COMMENT_MARK_TEMPORARY}"
                ),
            )
            .await;
        return;
    }

    match parse_command(&comment.body) {
        Ok(RustTimerCommand::Queue(cmd)) => {
            let conn = ctxt.conn().await;
            let comment = record_try_benchmark_request_without_artifacts(
                &*conn,
                issue.number,
                cmd.params.backends.unwrap_or(""),
                cmd.params.profiles.unwrap_or(""),
                cmd.params.targets.unwrap_or(""),
                cmd.params.benchmarks.unwrap_or(""),
                cmd.params.priority.unwrap_or_default(),
            )
            .await;
            main_client.post_comment(issue.number, comment).await;
        }
        Ok(RustTimerCommand::Build(cmd)) => {
            // Check if requested artifacts exist
            if let Err(error) = validate_build_command(&cmd).await {
                main_client.post_comment(issue.number, error).await;
                return;
            }

            let commit = match main_client.get_commit(cmd.sha).await {
                Ok(commit) => commit,
                Err(error) => {
                    main_client
                        .post_comment(
                            issue.number,
                            format!("Cannot fetch commit `{}` info: {error:?}", cmd.sha),
                        )
                        .await;
                    return;
                }
            };

            match enqueue_sha_build(&ctxt, commit, issue.number, &cmd).await {
                Ok(mut msg) => {
                    msg.push_str(&format!("\n{COMMENT_MARK_TEMPORARY}"));
                    main_client.post_comment(issue.number, msg).await;
                }
                Err(error) => {
                    log::error!("Failed to enqueue SHA on {}: {error:?}", issue.number);
                    main_client.post_comment(issue.number, error).await;
                }
            };
        }
        Ok(RustTimerCommand::Cancel) => {
            let conn = ctxt.conn().await;
            let msg = match conn.cancel_benchmark_request(issue.number).await {
                Ok(BenchmarkRequestCancelResult::Cancelled) => "Benchmark request successfully cancelled".to_string(),
                Ok(BenchmarkRequestCancelResult::NothingToCancel) => "No benchmark request found to cancel. Note that benchmark requests cannot be cancelled once they started running.".to_string(),
                Err(err) => {
                    log::error!("Failed to cancel benchmark request: {err:?}");
                    format!("Failed to cancel benchmark request: {err}")
                },
            };
            main_client.post_comment(issue.number, msg).await;
        }
        Ok(RustTimerCommand::Triage(cmd)) => {
            handle_triage_command(&ctxt, main_client, &issue, cmd).await;
        }
        Err(e) => {
            main_client.post_comment(issue.number, e).await;
        }
    }
}

async fn handle_triage_command(
    ctxt: &Arc<SiteCtxt>,
    main_client: &Client,
    issue: &Issue,
    cmd: TriageCommand<'_>,
) {
    let mut result = String::new();
    let comments;

    let shas = match cmd {
        TriageCommand::ShaList(shas) => shas,
        TriageCommand::All => {
            comments = match GraphQLClient::from_ctxt(ctxt)
                .get_comments(issue.number)
                .await
            {
                Ok(cs) => cs,
                Err(err) => {
                    main_client
                        .post_comment(issue.number, format!("{err}"))
                        .await;
                    return;
                }
            };
            match find_and_parse_unrolled_build_comment(
                comments
                    .iter()
                    // Comment is likely to be one of the last ones, and in case somehow multiple comments
                    // match it's better to take the last one
                    .rev()
                    .filter(|c| c.is_authored_by_bors())
                    .map(|c| c.body.as_str()),
            ) {
                Ok(shas) => shas,
                Err(err) => {
                    main_client
                        .post_comment(
                            issue.number,
                            format!("Cannot find bors comment with unrolled perf builds: {err}"),
                        )
                        .await;
                    return;
                }
            }
        }
    };

    let benchmarks_to_run = match changed_benchmarks_in_rollup(ctxt, issue.number).await {
        Ok(benches) => benches,
        Err(err) => {
            main_client
                .post_comment(issue.number, format!("{err}"))
                .await;
            return;
        }
    };
    let plural = if benchmarks_to_run.len() == 1 {
        ""
    } else {
        "s"
    };
    writeln!(&mut result, "<details>
<summary>Running triage with {} benchmark{plural}</summary>

Triage only executes the benchmarks on rollup members, that were changed significantly on the rollup.
For this rollup, these benchmarks are:\n", benchmarks_to_run.len()).unwrap();
    for benchmark in &benchmarks_to_run {
        writeln!(&mut result, "* {benchmark}").unwrap();
    }
    writeln!(&mut result, "</details>\n").unwrap();

    let mut commits = download_commits(main_client, &shas).await;

    for (i, sha) in shas.iter().enumerate() {
        // Add separator between PRs
        if i != 0 {
            writeln!(&mut result, "---").unwrap();
        }

        // Get unrolled commit
        let commit = match commits.remove(sha).expect("commit not found in map") {
            Ok(commit) => commit,
            Err(err) => {
                writeln!(&mut result, "### {sha}").unwrap();
                writeln!(&mut result, "Failed to get commit: {err}\n").unwrap();
                continue;
            }
        };

        // Find PR number from commit message
        let unrolled_build_message = match parse_unrolled_build_message(&commit.commit.message) {
            Ok(r) => r,
            Err(err) => {
                writeln!(&mut result, "### {sha}").unwrap();
                writeln!(&mut result, "{err}\n").unwrap();
                continue;
            }
        };

        // Write header
        let pr_title = &commit
            .commit
            .message
            .lines()
            .nth(3)
            .unwrap_or("<FAILED TO GET PR TITLE>");
        writeln!(
            &mut result,
            "### #{} {sha} {pr_title}",
            unrolled_build_message.member_pr_number
        )
        .unwrap();

        // Enqueue the sha build and write result
        write!(
            &mut result,
            "{}",
            triage_body_start_marker(unrolled_build_message.member_pr_number)
        )
        .unwrap();
        let (Ok(msg) | Err(msg)) = enqueue_sha_build(
            ctxt,
            commit,
            unrolled_build_message.member_pr_number,
            &BuildCommand {
                sha,
                params: BenchmarkParameters {
                    benchmarks: Some(&benchmarks_to_run.join(",")),
                    priority: Some(TRIAGE_REQUEST_PRIORITY),
                    ..Default::default()
                },
            },
        )
        .await;
        writeln!(&mut result, "{msg}\n").unwrap();
        write!(
            &mut result,
            "{}",
            triage_body_end_marker(unrolled_build_message.member_pr_number)
        )
        .unwrap();
    }
    // Add a marker to the comment which should help to find it again later
    writeln!(&mut result, "{}", TRIAGE_MARKER).unwrap();
    main_client.post_comment(issue.number, result).await;
}

async fn download_commits<'a>(
    client: &Client,
    shas: &[&'a str],
) -> HashMap<&'a str, anyhow::Result<Commit>> {
    let mut results = HashMap::with_capacity(shas.len());

    // Download up to five commits concurrently
    let mut stream = futures::stream::iter(
        shas.iter()
            .map(|sha: &&str| async move { (*sha, client.get_commit(sha).await) })
            // The collect is only here because the code doesn't compile without it
            .collect::<Vec<_>>(),
    )
    .buffer_unordered(5);
    while let Some((sha, result)) = stream.next().await {
        results.insert(sha, result);
    }

    results
}

#[derive(Debug)]
pub struct UnrolledBuildMessage {
    pub member_pr_number: u32,
    pub rollup_pr_number: u32,
}

pub fn parse_unrolled_build_message(commit_message: &str) -> Result<UnrolledBuildMessage, String> {
    let first_line = commit_message.lines().next().unwrap_or("");

    // The first line of the commit message will look like
    // `Unrolled build for #123 in rollup 123`
    let words = first_line.split(" ").collect::<Vec<_>>();
    let [
        "Unrolled",
        "build",
        "for",
        member_pr_number,
        "in",
        "rollup",
        rollup_pr_number,
    ] = words[..]
    else {
        return Err(format!(
            "Unexpected commit name `{first_line}`, could not parse commit title. Is the commit an unrolled build?"
        ));
    };

    let Some(member_pr_number) = member_pr_number
        .strip_prefix("#")
        .and_then(|num| num.parse::<u32>().ok())
    else {
        return Err(format!(
            "Unexpected commit name `{first_line}`, could not parse member pr number. Is the commit an unrolled build?"
        ));
    };
    let Ok(rollup_pr_number) = rollup_pr_number.parse::<u32>() else {
        return Err(format!(
            "Unexpected commit name `{first_line}`, could not parse rollup pr number. Is the commit an unrolled build?"
        ));
    };

    Ok(UnrolledBuildMessage {
        member_pr_number,
        rollup_pr_number,
    })
}

async fn enqueue_sha_build(
    ctxt: &Arc<SiteCtxt>,
    commit: Commit,
    issue_number: u32,
    cmd: &BuildCommand<'_>,
) -> Result<String, String> {
    {
        let conn = ctxt.conn().await;
        record_try_benchmark_request_without_artifacts(
            &*conn,
            issue_number,
            cmd.params.backends.unwrap_or(""),
            cmd.params.profiles.unwrap_or(""),
            cmd.params.targets.unwrap_or(""),
            cmd.params.benchmarks.unwrap_or(""),
            cmd.params.priority.unwrap_or_default(),
        )
        .await;
    }

    match enqueue_sha(ctxt, commit, issue_number).await {
        Ok(Some(msg)) => Ok(msg),
        Ok(None) => Err(
            "Commit was not enqueued, since no previous benchmark request was found".to_string(),
        ),
        Err(err) => Err(err),
    }
}

fn parse_command(body: &str) -> Result<RustTimerCommand<'_>, String> {
    let mut cmds = body.lines().filter_map(move |line| {
        line.find(RUST_TIMER_PREFIX)
            .map(|index| line[index + RUST_TIMER_PREFIX.len()..].trim())
    });
    let Some(cmd) = cmds.next() else {
        return Err(
            "Cannot find @rust-timer command even though `@rust-timer` is tagged".to_string(),
        );
    };
    if cmds.next().is_some() {
        return Err("Rust-timer does not support multiple concurrent perf runs on the same PR. Please submit one perf run at a time, and wait until it is finished before submitting the next".to_string());
    }
    let (cmd, args) = cmd.split_once(" ").unwrap_or((cmd, ""));
    let args = args.trim();

    Ok(match cmd {
        "queue" => RustTimerCommand::Queue(parse_queue_command_args(args)?),
        "build" => RustTimerCommand::Build(parse_build_command_args(args)?),
        "cancel" => RustTimerCommand::Cancel,
        "triage" => RustTimerCommand::Triage(parse_triage_command_args(args)?),
        _ => return Err(format!("Unknown rust-timer command: {cmd}")),
    })
}

/// Parses the arguments of `<params>`
fn parse_queue_command_args(args: &str) -> Result<QueueCommand<'_>, String> {
    let args = parse_command_arguments(args)?;
    let params = parse_benchmark_parameters(args)?;
    Ok(QueueCommand { params })
}

/// Parses the arguments of `<sha> <params>`
fn parse_build_command_args(args: &str) -> Result<BuildCommand<'_>, String> {
    let mut iter = args.splitn(2, ' ');
    let Some(sha) = iter.next().filter(|s| !s.is_empty() && !s.contains('=')) else {
        return Err("Missing SHA in build command".to_string());
    };

    let sha = parse_sha(sha)?;
    let args = iter.next().unwrap_or("");
    let args = parse_command_arguments(args)?;
    let params = parse_benchmark_parameters(args)?;
    Ok(BuildCommand { sha, params })
}

/// Parses the arguments of `@rust-timer triage <sha>+`
fn parse_triage_command_args(args: &str) -> Result<TriageCommand<'_>, String> {
    let shas = args
        .split_whitespace()
        .map(parse_sha)
        .collect::<Result<Vec<_>, _>>()?;
    if shas.is_empty() {
        return Err(
            "The triage comment requires a space-separated list of SHAs as an argument."
                .to_string(),
        );
    }
    if let ["all"] = shas[..] {
        return Ok(TriageCommand::All);
    }
    Ok(TriageCommand::ShaList(shas))
}

fn parse_sha(sha: &str) -> Result<&str, String> {
    let sha = sha.trim_start_matches("https://github.com/rust-lang/rust/commit/");
    if !sha.chars().all(|c| c.is_ascii_alphanumeric()) {
        return Err(format!("Sha `{sha}` is not alphanumeric"));
    }
    Ok(sha)
}

fn parse_benchmark_parameters<'a>(
    mut args: HashMap<&'a str, &'a str>,
) -> Result<BenchmarkParameters<'a>, String> {
    let params = BenchmarkParameters {
        backends: args.remove("backends").filter(|s| !s.is_empty()),
        profiles: args.remove("profiles").filter(|s| !s.is_empty()),
        targets: args.remove("targets").filter(|s| !s.is_empty()),
        benchmarks: args.remove("benchmarks").filter(|s| !s.is_empty()),
        priority: if let Some(arg) = args
            .remove("priority")
            .or(args.remove("p"))
            .filter(|s| !s.is_empty())
        {
            Some(
                arg.parse()
                    .map_err(|e| format!("Cannot parse priority: {e}. Expected a valid i32."))?,
            )
        } else {
            None
        },
    };

    if let Some(backends) = &params.backends {
        // Make sure that the backends are correct
        parse_backends(backends).map_err(|e| {
            format!(
                "Cannot parse backends: {e}. Valid values are: {}",
                CodegenBackend::all_values()
                    .iter()
                    .map(|b| b.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;
    }

    if let Some(profiles) = &params.profiles {
        // Make sure that the profiles are correct
        parse_profiles(profiles).map_err(|e| {
            format!(
                "Cannot parse profiles: {e}. Valid values are: {}",
                Profile::all_values()
                    .iter()
                    .map(|b| b.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;
    }

    if let Some(targets) = &params.targets {
        // Make sure that the targets are correct
        parse_targets(targets).map_err(|e| {
            format!(
                "Cannot parse targets: {e}. Valid values are: {}",
                Target::available_targets()
                    .iter()
                    .map(|b| b.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;
    }

    if let Some(benchmarks) = &params.benchmarks {
        let benchmarks = parse_benchmarks(benchmarks);
        // FIXME This should be validated in `parse_benchmarks` but we don't have access to `get_compile_benchmarks_metadata` there
        let valid_benchmarks = get_compile_benchmarks_metadata();
        for benchmark in &benchmarks {
            if !valid_benchmarks.contains_key(benchmark) {
                return Err(format!("Unknown compile-time benchmark: {benchmark}"));
            }
        }
    }

    if !args.is_empty() {
        Err(format!(
            "Unknown command argument(s) `{}`",
            args.into_keys().collect::<Vec<_>>().join(",")
        ))
    } else {
        Ok(params)
    }
}

/// Parses command arguments from a single line of text.
/// Expects that arguments are separated by whitespace, and each argument
/// has the format `<key>=<value>`.
fn parse_command_arguments(args: &str) -> Result<HashMap<&str, &str>, String> {
    let mut argmap = HashMap::new();
    for arg in args.split_whitespace() {
        let Some((key, value)) = arg.split_once('=') else {
            return Err(format!(
                "Invalid command argument `{arg}` (there may be no spaces around the `=` character)"
            ));
        };
        let key = key.trim();
        let value = value.trim();
        if argmap.insert(key, value).is_some() {
            return Err(format!("Duplicate command argument `{key}`"));
        }
    }

    Ok(argmap)
}

#[derive(Debug)]
enum RustTimerCommand<'a> {
    /// This command is usually invoked as `@bors try @rust-timer queue`, which starts a bors "try build".
    /// `@rust-timer` will wait for the try build to finish, and if it succeeds will then queue a perf run.
    Queue(QueueCommand<'a>),
    /// `@rust-timer build $commit` will queue a perf run for the given `$commit`.
    Build(BuildCommand<'a>),
    /// `@rust-timer cancel` will cancel any perf runs on this PR.
    /// This cannot be used when the perf run already started.
    Cancel,
    /// This command is meant to be executed on a rollup,
    /// to help identify the culprit of performance regressions/improvements of that rollup.
    /// It takes a space-separated list of `$commits` SHAs, and queues a perf run for each commit.
    Triage(TriageCommand<'a>),
}

#[derive(Debug)]
struct QueueCommand<'a> {
    params: BenchmarkParameters<'a>,
}

#[derive(Debug)]
struct BuildCommand<'a> {
    sha: &'a str,
    params: BenchmarkParameters<'a>,
}

#[derive(Debug)]
enum TriageCommand<'a> {
    ShaList(Vec<&'a str>),
    All,
}

#[derive(Debug, Default)]
struct BenchmarkParameters<'a> {
    backends: Option<&'a str>,
    profiles: Option<&'a str>,
    targets: Option<&'a str>,
    benchmarks: Option<&'a str>,
    priority: Option<i32>,
}

pub async fn get_authorized_users() -> Result<Vec<u64>, String> {
    let url = format!("{}/permissions/perf.json", ::rust_team_data::v1::BASE_URL);
    let client = reqwest::Client::new();
    client
        .get(&url)
        .send()
        .await
        .map_err(|err| format!("failed to fetch authorized users: {err}"))?
        .error_for_status()
        .map_err(|err| format!("failed to fetch authorized users: {err}"))?
        .json::<rust_team_data::v1::Permission>()
        .await
        .map_err(|err| format!("failed to fetch authorized users: {err}"))
        .map(|perms| perms.github_ids)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_missing() {
        insta::assert_compact_debug_snapshot!(parse_command(""),
            @r#"Err("Cannot find @rust-timer command even though `@rust-timer` is tagged")"#);
    }

    #[test]
    fn unknown_command() {
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer foo"),
            @r#"Err("Unknown rust-timer command: foo")"#);
    }

    #[test]
    fn build_command_missing_sha() {
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer build"),
            @r#"Err("Missing SHA in build command")"#);
    }

    #[test]
    fn build_command() {
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer build 5832462aa1d9373b24ace96ad2c50b7a18af9952"),
            @r#"Ok(Build(BuildCommand { sha: "5832462aa1d9373b24ace96ad2c50b7a18af9952", params: BenchmarkParameters { backends: None, profiles: None, targets: None, benchmarks: None, priority: None } }))"#);
    }

    #[test]
    fn build_command_invalid_sha() {
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer build 5832462aa1d9373b24ace96ad2c50b7a18af9952/5"),
            @r#"Err("Sha `5832462aa1d9373b24ace96ad2c50b7a18af9952/5` is not alphanumeric")"#);
    }

    #[test]
    fn build_command_multiple() {
        insta::assert_compact_debug_snapshot!(parse_command(r#"
@rust-timer build 5832462aa1d9373b24ace96ad2c50b7a18af9952
@rust-timer build 23936af287657fa4148aeab40cc2a780810fae52
"#),
            @r#"Err("Rust-timer does not support multiple concurrent perf runs on the same PR. Please submit one perf run at a time, and wait until it is finished before submitting the next")"#);
    }

    #[test]
    fn build_command_unknown_arg() {
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer build foo=bar"),
            @r#"Err("Missing SHA in build command")"#);
    }

    #[test]
    fn build_command_link() {
        insta::assert_compact_debug_snapshot!(parse_command(r#"
@rust-timer build https://github.com/rust-lang/rust/commit/323f521bc6d8f2b966ba7838a3f3ee364e760b7e"#),
            @r#"Ok(Build(BuildCommand { sha: "323f521bc6d8f2b966ba7838a3f3ee364e760b7e", params: BenchmarkParameters { backends: None, profiles: None, targets: None, benchmarks: None, priority: None } }))"#);
    }

    #[test]
    fn queue_command() {
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue"),
            @"Ok(Queue(QueueCommand { params: BenchmarkParameters { backends: None, profiles: None, targets: None, benchmarks: None, priority: None } }))");
    }

    #[test]
    fn queue_command_unknown_arg() {
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue foo=bar"),
            @r###"Err("Unknown command argument(s) `foo`")"###);
    }

    #[test]
    fn queue_command_duplicate_arg() {
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue backends=a targets=c backends=b"),
            @r#"Err("Duplicate command argument `backends`")"#);
    }

    #[test]
    fn queue_command_argument_spaces() {
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue backends  =  llvm"),
            @r#"Err("Invalid command argument `backends` (there may be no spaces around the `=` character)")"#);
    }

    #[test]
    fn queue_command_spaces() {
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer     queue     backends=llvm   "),
            @r#"Ok(Queue(QueueCommand { params: BenchmarkParameters { backends: Some("llvm"), profiles: None, targets: None, benchmarks: None, priority: None } }))"#);
    }

    #[test]
    fn queue_command_with_bors() {
        insta::assert_compact_debug_snapshot!(parse_command("@bors try @rust-timer queue backends=llvm"),
            @r#"Ok(Queue(QueueCommand { params: BenchmarkParameters { backends: Some("llvm"), profiles: None, targets: None, benchmarks: None, priority: None } }))"#);
    }

    #[test]
    fn queue_command_parameter_order() {
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue profiles=Doc backends=llvm"),
            @r#"Ok(Queue(QueueCommand { params: BenchmarkParameters { backends: Some("llvm"), profiles: Some("Doc"), targets: None, benchmarks: None, priority: None } }))"#);
    }

    #[test]
    fn queue_command_multiline() {
        insta::assert_compact_debug_snapshot!(parse_command(r#"Ok, this looks good now.
Let's do a perf run quickly and then we can merge it.

@bors try @rust-timer queue

Otherwise LGTM."#),
            @"Ok(Queue(QueueCommand { params: BenchmarkParameters { backends: None, profiles: None, targets: None, benchmarks: None, priority: None } }))");
    }

    #[test]
    fn build_command_with_backends() {
        insta::assert_compact_debug_snapshot!(parse_command(r#"@rust-timer build 5832462aa1d9373b24ace96ad2c50b7a18af995G"#),
            @r#"Ok(Build(BuildCommand { sha: "5832462aa1d9373b24ace96ad2c50b7a18af995G", params: BenchmarkParameters { backends: None, profiles: None, targets: None, benchmarks: None, priority: None } }))"#);
        insta::assert_compact_debug_snapshot!(parse_command(r#"@rust-timer build 5832462aa1d9373b24ace96ad2c50b7a18af995A backends=Llvm"#),
            @r#"Ok(Build(BuildCommand { sha: "5832462aa1d9373b24ace96ad2c50b7a18af995A", params: BenchmarkParameters { backends: Some("Llvm"), profiles: None, targets: None, benchmarks: None, priority: None } }))"#);
        insta::assert_compact_debug_snapshot!(parse_command(r#"@rust-timer build 23936af287657fa4148aeab40cc2a780810fae5B backends=Cranelift"#),
            @r#"Ok(Build(BuildCommand { sha: "23936af287657fa4148aeab40cc2a780810fae5B", params: BenchmarkParameters { backends: Some("Cranelift"), profiles: None, targets: None, benchmarks: None, priority: None } }))"#);
        insta::assert_compact_debug_snapshot!(parse_command(r#"@rust-timer build 23936af287657fa4148aeab40cc2a780810fae5C backends=Cranelift,Llvm"#),
            @r#"Ok(Build(BuildCommand { sha: "23936af287657fa4148aeab40cc2a780810fae5C", params: BenchmarkParameters { backends: Some("Cranelift,Llvm"), profiles: None, targets: None, benchmarks: None, priority: None } }))"#);
        insta::assert_compact_debug_snapshot!(parse_command(r#"@rust-timer build 23936af287657fa4148aeab40cc2a780810fae5C benchmarks=syn-2.0.101,clap_derive-4.5.32"#),
            @r#"Ok(Build(BuildCommand { sha: "23936af287657fa4148aeab40cc2a780810fae5C", params: BenchmarkParameters { backends: None, profiles: None, targets: None, benchmarks: Some("syn-2.0.101,clap_derive-4.5.32"), priority: None } }))"#);
        insta::assert_compact_debug_snapshot!(parse_command(r#"@rust-timer build 23936af287657fa4148aeab40cc2a780810fae5C benchmarks=syn-2.0.101,notreal,clap_derive-4.5.32"#),
            @r#"Err("Unknown compile-time benchmark: notreal")"#);
    }

    #[test]
    fn queue_command_with_backends() {
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue backends=Llvm"),
            @r#"Ok(Queue(QueueCommand { params: BenchmarkParameters { backends: Some("Llvm"), profiles: None, targets: None, benchmarks: None, priority: None } }))"#);
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue backends=Cranelift"),
            @r#"Ok(Queue(QueueCommand { params: BenchmarkParameters { backends: Some("Cranelift"), profiles: None, targets: None, benchmarks: None, priority: None } }))"#);
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue backends=Cranelift,Llvm"),
            @r#"Ok(Queue(QueueCommand { params: BenchmarkParameters { backends: Some("Cranelift,Llvm"), profiles: None, targets: None, benchmarks: None, priority: None } }))"#);
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue benchmarks=syn-2.0.101,clap_derive-4.5.32"),
            @r#"Ok(Queue(QueueCommand { params: BenchmarkParameters { backends: None, profiles: None, targets: None, benchmarks: Some("syn-2.0.101,clap_derive-4.5.32"), priority: None } }))"#);
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue"),
            @"Ok(Queue(QueueCommand { params: BenchmarkParameters { backends: None, profiles: None, targets: None, benchmarks: None, priority: None } }))");
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue benchmarks=syn-2.0.101,notreal,clap_derive-4.5.32"),
            @r#"Err("Unknown compile-time benchmark: notreal")"#);
    }

    #[test]
    fn queue_command_with_profiles() {
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue profiles=Doc"),
            @r#"Ok(Queue(QueueCommand { params: BenchmarkParameters { backends: None, profiles: Some("Doc"), targets: None, benchmarks: None, priority: None } }))"#);
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue profiles=Check,Clippy"),
            @r#"Ok(Queue(QueueCommand { params: BenchmarkParameters { backends: None, profiles: Some("Check,Clippy"), targets: None, benchmarks: None, priority: None } }))"#);
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue profiles=Doc,Clippy,Opt backends=Cranelift,Llvm"),
            @r#"Ok(Queue(QueueCommand { params: BenchmarkParameters { backends: Some("Cranelift,Llvm"), profiles: Some("Doc,Clippy,Opt"), targets: None, benchmarks: None, priority: None } }))"#);
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue profiles=Foo"),
            @r#"Err("Cannot parse profiles: Invalid profile: Foo is not a profile. Valid values are: check, debug, opt, doc, doc-json, clippy")"#);
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue profiles=check"),
            @r#"Ok(Queue(QueueCommand { params: BenchmarkParameters { backends: None, profiles: Some("check"), targets: None, benchmarks: None, priority: None } }))"#);
    }

    #[test]
    fn queue_command_with_targets() {
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue targets=x86_64-unknown-linux-gnu"),
            @r#"Ok(Queue(QueueCommand { params: BenchmarkParameters { backends: None, profiles: None, targets: Some("x86_64-unknown-linux-gnu"), benchmarks: None, priority: None } }))"#);
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue targets=x86_64-unknown-linux-gnu,67-unknown-none"),
            @r#"Err("Cannot parse targets: Only the available targets `x86_64-unknown-linux-gnu, aarch64-unknown-linux-gnu` can be specified. Valid values are: x86_64-unknown-linux-gnu, aarch64-unknown-linux-gnu")"#);
    }

    #[test]
    fn no_empty_arguments_thank_you() {
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue backends="),
            @"Ok(Queue(QueueCommand { params: BenchmarkParameters { backends: None, profiles: None, targets: None, benchmarks: None, priority: None } }))");
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue targets="),
            @"Ok(Queue(QueueCommand { params: BenchmarkParameters { backends: None, profiles: None, targets: None, benchmarks: None, priority: None } }))");
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue profiles="),
            @"Ok(Queue(QueueCommand { params: BenchmarkParameters { backends: None, profiles: None, targets: None, benchmarks: None, priority: None } }))");
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue benchmarks="),
            @"Ok(Queue(QueueCommand { params: BenchmarkParameters { backends: None, profiles: None, targets: None, benchmarks: None, priority: None } }))");
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue priority="),
            @"Ok(Queue(QueueCommand { params: BenchmarkParameters { backends: None, profiles: None, targets: None, benchmarks: None, priority: None } }))");
    }

    #[test]
    fn priority() {
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue p=5"),
            @"Ok(Queue(QueueCommand { params: BenchmarkParameters { backends: None, profiles: None, targets: None, benchmarks: None, priority: Some(5) } }))");
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue p=-5"),
            @"Ok(Queue(QueueCommand { params: BenchmarkParameters { backends: None, profiles: None, targets: None, benchmarks: None, priority: Some(-5) } }))");
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue p=0"),
            @"Ok(Queue(QueueCommand { params: BenchmarkParameters { backends: None, profiles: None, targets: None, benchmarks: None, priority: Some(0) } }))");
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue priority=5"),
            @"Ok(Queue(QueueCommand { params: BenchmarkParameters { backends: None, profiles: None, targets: None, benchmarks: None, priority: Some(5) } }))");
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue priority=-5"),
            @"Ok(Queue(QueueCommand { params: BenchmarkParameters { backends: None, profiles: None, targets: None, benchmarks: None, priority: Some(-5) } }))");
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer queue priority=0"),
            @"Ok(Queue(QueueCommand { params: BenchmarkParameters { backends: None, profiles: None, targets: None, benchmarks: None, priority: Some(0) } }))");
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer build 5832462aa1d9373b24ace96ad2c50b7a18af995G p=5"),
            @r#"Ok(Build(BuildCommand { sha: "5832462aa1d9373b24ace96ad2c50b7a18af995G", params: BenchmarkParameters { backends: None, profiles: None, targets: None, benchmarks: None, priority: Some(5) } }))"#);
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer build 5832462aa1d9373b24ace96ad2c50b7a18af995G p=-5"),
            @r#"Ok(Build(BuildCommand { sha: "5832462aa1d9373b24ace96ad2c50b7a18af995G", params: BenchmarkParameters { backends: None, profiles: None, targets: None, benchmarks: None, priority: Some(-5) } }))"#);
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer build 5832462aa1d9373b24ace96ad2c50b7a18af995G p=0"),
            @r#"Ok(Build(BuildCommand { sha: "5832462aa1d9373b24ace96ad2c50b7a18af995G", params: BenchmarkParameters { backends: None, profiles: None, targets: None, benchmarks: None, priority: Some(0) } }))"#);
    }

    #[test]
    fn triage_command() {
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer triage"),
            @r#"Err("The triage comment requires a space-separated list of SHAs as an argument.")"#);
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer triage    "),
            @r#"Err("The triage comment requires a space-separated list of SHAs as an argument.")"#);
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer triage abcd"),
            @r#"Ok(Triage(ShaList(["abcd"])))"#);
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer triage abcd efgh"),
            @r#"Ok(Triage(ShaList(["abcd", "efgh"])))"#);
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer triage abcd efgh ijkl"),
            @r#"Ok(Triage(ShaList(["abcd", "efgh", "ijkl"])))"#);
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer triage abcd targets=Foo"),
            @r#"Err("Sha `targets=Foo` is not alphanumeric")"#);
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer triage abcd  efgh"),
            @r#"Ok(Triage(ShaList(["abcd", "efgh"])))"#);
        insta::assert_compact_debug_snapshot!(parse_command("@rust-timer triage all"),
            @r#"Ok(Triage(All))"#);
    }

    #[test]
    fn pr_number_from_unrolled_build() {
        const EXAMPLE: &str = "Unrolled build for #157428 in rollup 1234
Rollup merge of #157428 - nia-e:allocator-refactor, r=clarfonthey

allocator: refactor for stabilisation

Adds my current proposal per the doc in #156882 and follow-up Zulip conversations (notably for [dyn-compat](https://rust-lang.zulipchat.com/#narrow/channel/197181-t-libs.2Fwg-allocators/topic/Allocator.20dyn-safety/near/599555822)) unstably.

r? libs";
        insta::assert_compact_debug_snapshot!(parse_unrolled_build_message(EXAMPLE),
            @"Ok(UnrolledBuildMessage { member_pr_number: 157428, rollup_pr_number: 1234 })");
        insta::assert_compact_debug_snapshot!(parse_unrolled_build_message("Not a correct title"),
            @r#"Err("Unexpected commit name `Not a correct title`, could not parse commit title. Is the commit an unrolled build?")"#);
        insta::assert_compact_debug_snapshot!(parse_unrolled_build_message("Unrolled build for #123almost in rollup 1234"),
            @r#"Err("Unexpected commit name `Unrolled build for #123almost in rollup 1234`, could not parse member pr number. Is the commit an unrolled build?")"#);
        insta::assert_compact_debug_snapshot!(parse_unrolled_build_message("Unrolled build for #123 in rollup 1234almost"),
            @r#"Err("Unexpected commit name `Unrolled build for #123 in rollup 1234almost`, could not parse rollup pr number. Is the commit an unrolled build?")"#);
        insta::assert_compact_debug_snapshot!(parse_unrolled_build_message("Unrolled build for #123"),
            @r#"Err("Unexpected commit name `Unrolled build for #123`, could not parse commit title. Is the commit an unrolled build?")"#);
    }
}
