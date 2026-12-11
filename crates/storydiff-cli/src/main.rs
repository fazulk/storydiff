mod args;
mod bench;
mod github;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use clap::Parser;
use serde_json::{Value, json};
use storydiff_core::{Counts, Decision, ExitCode, Reviewer, ReviewerKind, SnapshotResult, Verdict};
use storydiff_engine::{
    EngineError, RunOutcome, append_review, baseline_env_mismatch, create_sharded_build,
    discover_stories, finalize_build, latest_build, run, show_build,
};
use storydiff_image::{ImageError, compare_pair_png};
use storydiff_server::{ServerConfig, ServerError, export_static_report};
use storydiff_store::{
    FsObjectStore, LocalGit, ObjectStore, S3Config, S3ObjectStore, Store, StoreLocation,
};
use tracing_subscriber::EnvFilter;

use crate::args::{
    BrowserCommand, BuildCommand, BuildCreateArgs, BuildRef, CiCommand, CiGithubArgs, Cli, Command,
    DiffArgs, FinalizeArgs, ReportArgs, ReviewArgs, ReviewDecision, RunArgs, ServeArgs, ShowArgs,
    StoreArgs, StoreTarget, StoriesArgs,
};
use crate::github::{
    GithubClient, GithubError, Repo, check_run_body, commit_status_body, render_pr_markdown,
};

struct Failure {
    code: ExitCode,
    message: String,
}

impl Failure {
    fn usage(message: impl Into<String>) -> Self {
        Self {
            code: ExitCode::UsageOrConfig,
            message: message.into(),
        }
    }

    fn infra(message: impl Into<String>) -> Self {
        Self {
            code: ExitCode::Infrastructure,
            message: message.into(),
        }
    }
}

impl From<EngineError> for Failure {
    fn from(err: EngineError) -> Self {
        Self {
            code: err.exit_code(),
            message: err.to_string(),
        }
    }
}

impl From<storydiff_store::StoreError> for Failure {
    fn from(err: storydiff_store::StoreError) -> Self {
        EngineError::from(err).into()
    }
}

impl From<GithubError> for Failure {
    fn from(err: GithubError) -> Self {
        Self::infra(err.to_string())
    }
}

impl From<ServerError> for Failure {
    fn from(err: ServerError) -> Self {
        Self {
            code: err.exit_code(),
            message: err.to_string(),
        }
    }
}

type Outcome = Result<ExitCode, Failure>;

fn main() -> std::process::ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(err) => {
            let _ = err.print();
            return std::process::ExitCode::from(if err.use_stderr() {
                ExitCode::UsageOrConfig as u8
            } else {
                0
            });
        }
    };
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("warn,storydiff_engine=info")),
        )
        .init();
    let code = match tokio::runtime::Runtime::new() {
        Ok(runtime) => runtime.block_on(dispatch(cli.command)),
        Err(err) => Err(Failure::infra(format!(
            "cannot start the async runtime: {err}"
        ))),
    }
    .unwrap_or_else(|failure| {
        eprintln!("error: {}", failure.message);
        failure.code
    });
    std::process::ExitCode::from(code as u8)
}

async fn dispatch(command: Command) -> Outcome {
    match command {
        Command::Run(args) => run_cmd(args).await,
        Command::Diff(args) => diff_cmd(&args),
        Command::Stories(args) => stories_cmd(args).await,
        Command::Review(args) => review_cmd(args).await,
        Command::Show(args) => show_cmd(args).await,
        Command::Build(BuildCommand::Create(args)) => build_create_cmd(args).await,
        Command::Finalize(args) => finalize_cmd(args).await,
        Command::Browser(BrowserCommand::Path { chrome, json }) => browser_cmd(chrome, json),
        Command::Fsck(args) => fsck_cmd(args).await,
        Command::Bench(args) => bench::run(&args),
        Command::Serve(args) => serve_cmd(args).await,
        Command::Report(args) => report_cmd(args).await,
        Command::Ci(CiCommand::Github(args)) => {
            ci_github_cmd(args).await.map(|()| ExitCode::Passed)
        }
    }
}

/// Opens the store at `target`. Without `create`, a location lacking `store.json` is a usage
/// error and nothing is written there.
async fn open_store(target: &StoreTarget, create: bool) -> Result<Store, Failure> {
    let backend: Arc<dyn ObjectStore> = match &target.store {
        StoreLocation::Fs(path) => Arc::new(FsObjectStore::new(path)),
        StoreLocation::S3(uri) => Arc::new(S3ObjectStore::new(S3Config::from_env(
            uri.clone(),
            target.s3_endpoint.clone(),
            target.s3_region.clone(),
        )?)?),
    };
    if create {
        return Ok(Store::open(backend).await?);
    }
    Store::open_existing(backend)
        .await?
        .ok_or_else(|| Failure::usage(format!("no storydiff store at {}", target.store)))
}

fn env_user() -> Option<String> {
    std::env::var("USER").ok().filter(|u| !u.is_empty())
}

fn local_git() -> Option<LocalGit> {
    std::env::current_dir().ok().map(LocalGit::new)
}

fn print_json(value: &Value) {
    println!(
        "{}",
        serde_json::to_string_pretty(value).expect("JSON values always serialize")
    );
}

async fn run_cmd(args: RunArgs) -> Outcome {
    let store = open_store(&args.build_args.store.target, true).await?;
    let git = local_git();
    let outcome = run(
        &args.config(),
        &store,
        git.as_ref().map(|g| g as &dyn storydiff_store::GitHistory),
    )
    .await?;
    if args.build_args.store.json {
        print_json(&run_json(&outcome));
    } else {
        print_run(&outcome);
    }
    Ok(outcome.exit_code)
}

fn run_json(outcome: &RunOutcome) -> Value {
    json!({
        "build": outcome.header.id,
        "baseline": outcome.header.baseline,
        "status": outcome.status,
        "exit_code": outcome.exit_code as u8,
        "summary": outcome.summary,
        "env_mismatch": outcome.env_mismatch,
        "duration_ms": outcome.duration_ms,
        "rows": outcome.rows,
    })
}

fn verdict_label(verdict: &Verdict) -> String {
    match verdict {
        Verdict::Unchanged { .. } => "unchanged".into(),
        Verdict::Changed(stats) => format!(
            "changed ({} px, {:.3}%)",
            stats.diff_pixels,
            stats.diff_ratio * 100.0
        ),
        Verdict::New => "new".into(),
        Verdict::Removed => "removed".into(),
        Verdict::Errored(err) => format!("errored [{:?}] {}", err.phase, err.message),
        Verdict::Skipped { reason } => format!("skipped ({reason:?})"),
    }
}

fn row_flags(row: &SnapshotResult) -> impl Iterator<Item = &'static str> {
    [
        (row.hot_mismatch, "hot mismatch"),
        (row.unstable, "unstable"),
        (row.truncated, "truncated"),
    ]
    .into_iter()
    .filter_map(|(on, name)| on.then_some(name))
}

fn print_rows<'a>(rows: impl IntoIterator<Item = &'a SnapshotResult>) {
    for row in rows {
        let flags: String = row_flags(row).map(|f| format!(" [{f}]")).collect();
        println!(
            "  {:<48} {}{flags}",
            row.key.to_string(),
            verdict_label(&row.verdict)
        );
    }
}

fn is_interesting(row: &SnapshotResult) -> bool {
    !matches!(
        row.verdict,
        Verdict::Unchanged { .. } | Verdict::Skipped { .. }
    ) || row.hot_mismatch
        || row.unstable
}

fn print_run(outcome: &RunOutcome) {
    println!("build {}", outcome.header.id);
    if let Some(baseline) = outcome.header.baseline {
        println!("baseline {baseline}");
    }
    print_rows(outcome.rows.iter().filter(|r| is_interesting(r)));
    if let Some(summary) = &outcome.summary {
        print_counts(&summary.counts);
    }
    if outcome.env_mismatch {
        println!("warning: the baseline was captured in a different environment");
    }
    println!(
        "status {} in {} ms",
        outcome.status.as_str(),
        outcome.duration_ms
    );
}

fn print_counts(c: &Counts) {
    println!(
        "{} snapshots: {} unchanged, {} changed, {} new, {} removed, {} errored, {} skipped",
        c.total, c.unchanged, c.changed, c.new, c.removed, c.errored, c.skipped
    );
}

fn diff_cmd(args: &DiffArgs) -> Outcome {
    let read = |path: &Path| {
        std::fs::read(path).map_err(|e| Failure::usage(format!("{}: {e}", path.display())))
    };
    let (base, head) = (read(&args.base)?, read(&args.head)?);
    let cmp =
        compare_pair_png(&base, &head, &[], &args.diff.options()).map_err(|err| match err {
            ImageError::Encode(_) | ImageError::Fetch(_) => Failure::infra(err.to_string()),
            _ => Failure::usage(err.to_string()),
        })?;
    for (path, png) in [
        (&args.overlay, &cmp.overlay_png),
        (&args.mask, &cmp.mask_png),
    ] {
        if let (Some(path), Some(png)) = (path, png) {
            std::fs::write(path, png)
                .map_err(|e| Failure::infra(format!("{}: {e}", path.display())))?;
        }
    }
    if args.json {
        print_json(&json!({
            "changed": cmp.changed,
            "base": cmp.base,
            "head": cmp.head,
            "stats": cmp.stats,
        }));
    } else {
        let s = &cmp.stats;
        println!(
            "{}: {} of {} pixels differ ({:.4}%), {} anti-aliased{}",
            if cmp.changed { "changed" } else { "same" },
            s.diff_pixels,
            s.total_pixels,
            s.diff_ratio * 100.0,
            s.aa_pixels,
            if s.size_changed { ", size changed" } else { "" }
        );
    }
    Ok(if cmp.changed {
        ExitCode::ChangesPending
    } else {
        ExitCode::Passed
    })
}

async fn stories_cmd(args: StoriesArgs) -> Outcome {
    let index = discover_stories(&args.source.storybook, &args.filter.config()).await?;
    if args.json {
        print_json(&json!(index));
    } else {
        for story in &index.entries {
            println!("{:<48} {} / {}", story.id.as_str(), story.title, story.name);
        }
        eprintln!("{} stories", index.entries.len());
    }
    Ok(ExitCode::Passed)
}

async fn resolve_build(store: &Store, build: BuildRef) -> Result<storydiff_core::BuildId, Failure> {
    match build {
        BuildRef::Id(id) => Ok(id),
        BuildRef::Latest => Ok(latest_build(store).await?),
    }
}

async fn review_cmd(args: ReviewArgs) -> Outcome {
    let store = open_store(&args.store.target, false).await?;
    let build = resolve_build(&store, args.build).await?;
    let decision = match args.decision {
        ReviewDecision::Accept => Decision::Accept,
        ReviewDecision::Reject => Decision::Reject,
        ReviewDecision::Reset => Decision::Reset,
    };
    let reviewer = Reviewer {
        kind: ReviewerKind::Human,
        name: args
            .reviewer
            .or_else(env_user)
            .unwrap_or_else(|| "cli".into()),
    };
    let keys = (!args.all).then_some(args.key.as_slice());
    let outcome = append_review(&store, &build, decision, keys, reviewer, args.comment).await?;
    if args.store.json {
        print_json(&json!({
            "event": outcome.event,
            "status": outcome.status,
            "exit_code": outcome.exit_code as u8,
        }));
    } else {
        println!(
            "review {} recorded on build {build}; status {}",
            outcome.event.id,
            outcome.status.as_str()
        );
    }
    Ok(outcome.exit_code)
}

async fn show_cmd(args: ShowArgs) -> Outcome {
    let store = open_store(&args.store.target, false).await?;
    let id = resolve_build(&store, args.build).await?;
    let build = show_build(&store, &id).await?;
    let rows: Vec<&SnapshotResult> = build
        .rows
        .iter()
        .filter(|r| args.all_rows || is_interesting(r))
        .collect();
    if args.store.json {
        print_json(&json!({
            "header": build.header,
            "summary": build.summary,
            "status": build.status,
            "reviews": build.reviews,
            "rows": rows,
        }));
    } else {
        let h = &build.header;
        println!("build {} created {}", h.id, h.created_at.to_rfc3339());
        if let Some(branch) = &h.git.branch {
            println!("branch {branch}");
        }
        if let Some(commit) = &h.git.commit {
            println!("commit {commit}");
        }
        if let Some(baseline) = h.baseline {
            println!("baseline {baseline}");
        }
        print_rows(rows);
        if let Some(summary) = &build.summary {
            print_counts(&summary.counts);
        }
        println!(
            "{} reviews; status {}",
            build.reviews.len(),
            build.status.as_str()
        );
    }
    Ok(storydiff_core::exit_code(build.status, false))
}

async fn build_create_cmd(args: BuildCreateArgs) -> Outcome {
    let store = open_store(&args.build_args.store.target, true).await?;
    let git = local_git();
    let header = create_sharded_build(
        &args.build_args.config(),
        args.shards,
        &store,
        git.as_ref().map(|g| g as &dyn storydiff_store::GitHistory),
    )
    .await?;
    if args.build_args.store.json {
        print_json(&json!(header));
    } else {
        println!("{}", header.id);
        eprintln!(
            "created build with {} shards; run each with `storydiff run --build {} --shard <i>/{}` (0-based)",
            header.shard_count, header.id, header.shard_count
        );
    }
    Ok(ExitCode::Passed)
}

async fn finalize_cmd(args: FinalizeArgs) -> Outcome {
    let store = open_store(&args.store.target, false).await?;
    let build = show_build(&store, &args.build).await?;
    let env_mismatch = baseline_env_mismatch(&store, &build.header).await?;
    let elapsed = chrono::Utc::now() - build.header.created_at;
    let duration_ms = u64::try_from(elapsed.num_milliseconds()).unwrap_or(0);
    let done = finalize_build(&store, &args.build, env_mismatch, duration_ms).await?;
    if args.store.json {
        print_json(&json!({
            "summary": done.summary,
            "status": done.status,
            "exit_code": done.exit_code as u8,
        }));
    } else if done.summary.is_complete() {
        print_counts(&done.summary.counts);
        println!("status {}", done.status.as_str());
    } else {
        println!("shards still missing: {:?}", done.summary.missing_shards);
    }
    Ok(done.exit_code)
}

fn browser_cmd(chrome: Option<std::path::PathBuf>, json: bool) -> Outcome {
    let binary = storydiff_capture::find_browser(chrome.as_deref())
        .map_err(|err| Failure::infra(err.to_string()))?;
    if json {
        print_json(&json!({
            "path": binary.path,
            "name": binary.name,
            "version": binary.version,
            "headless_shell": binary.is_headless_shell(),
        }));
    } else {
        println!("{}", binary.path.display());
        eprintln!("{} {}", binary.name, binary.version);
    }
    Ok(ExitCode::Passed)
}

async fn fsck_cmd(args: StoreArgs) -> Outcome {
    let store = open_store(&args.target, false).await?;
    let report = store.fsck().await?;
    if args.json {
        print_json(&json!({
            "ok": report.is_ok(),
            "builds_checked": report.builds_checked,
            "blobs_checked": report.blobs_checked,
            "reviews_checked": report.reviews_checked,
            "errors": report.errors,
        }));
    } else {
        for error in &report.errors {
            println!("error: {error}");
        }
        println!(
            "{} builds, {} blobs, {} reviews checked; {} errors",
            report.builds_checked,
            report.blobs_checked,
            report.reviews_checked,
            report.errors.len()
        );
    }
    Ok(if report.is_ok() {
        ExitCode::Passed
    } else {
        ExitCode::Infrastructure
    })
}

async fn serve_cmd(args: ServeArgs) -> Outcome {
    let store = open_store(&args.target, false).await?;
    let api_token = match args.api_token {
        Some(t) if t.is_empty() => return Err(Failure::usage("--api-token must not be empty")),
        Some(t) => Some(t),
        None => std::env::var("STORYDIFF_API_TOKEN")
            .ok()
            .filter(|t| !t.is_empty()),
    };
    let exposed = !args.host.is_loopback();
    if exposed && !args.read_only && api_token.is_none() {
        eprintln!(
            "warning: anyone who can reach {} can review builds; pass --api-token or --read-only",
            args.host
        );
    }
    let config = ServerConfig {
        read_only: args.read_only,
        api_token,
        default_reviewer: args.reviewer.or_else(env_user),
    };
    let server = storydiff_server::serve(
        Arc::new(store),
        SocketAddr::new(args.host, args.port),
        config,
    )
    .await?;
    let url = format!("http://{}/", server.addr());
    println!("storydiff review UI listening on {url}");
    if args.open {
        open_browser(&url);
    }
    server.run_until_shutdown(shutdown_signal()).await?;
    Ok(ExitCode::Passed)
}

fn open_browser(url: &str) {
    let opener = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    if let Err(err) = std::process::Command::new(opener).arg(url).spawn() {
        eprintln!("warning: cannot open a browser with {opener}: {err}");
    }
}

async fn shutdown_signal() {
    let interrupt = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut stream) => {
                stream.recv().await;
            }
            Err(_) => std::future::pending().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = interrupt => {}
        () = terminate => {}
    }
}

async fn report_cmd(args: ReportArgs) -> Outcome {
    let store = open_store(&args.store.target, false).await?;
    let build = resolve_build(&store, args.build).await?;
    let report = export_static_report(&store, &build, &args.out).await?;
    let index = report.out_dir.join("index.html");
    if args.store.json {
        let mut value = json!(report);
        value["index_html"] = json!(index);
        print_json(&value);
    } else {
        println!("{}", index.display());
        eprintln!(
            "report for build {} ({}) with {} images",
            report.build,
            report.status.as_str(),
            report.blobs_copied
        );
    }
    Ok(ExitCode::Passed)
}

async fn ci_github_cmd(args: CiGithubArgs) -> Result<(), Failure> {
    let needs_github = args.post_comment || args.check_run || args.commit_status;
    let token = if needs_github {
        Some(
            args.token
                .map(|t| t.0)
                .filter(|t| !t.is_empty())
                .ok_or_else(|| {
                    Failure::usage(
                        "--post-comment, --check-run, and --commit-status need --token or GITHUB_TOKEN",
                    )
                })?,
        )
    } else {
        None
    };
    let store = open_store(&args.store.target, false).await?;
    let id = resolve_build(&store, args.build).await?;
    let build = show_build(&store, &id).await?;
    let client = if let Some(token) = token {
        let repo = match args.repo {
            Some(repo) => repo,
            None => build
                .header
                .git
                .repo
                .as_deref()
                .ok_or_else(|| {
                    Failure::usage(
                        "--post-comment, --check-run, and --commit-status need --repo or GITHUB_REPOSITORY",
                    )
                })?
                .parse::<Repo>()
                .map_err(Failure::usage)?,
        };
        Some(GithubClient::new(&args.api_base, repo, token)?)
    } else {
        None
    };
    let pr = args
        .post_comment
        .then(|| {
            let pr = args.pr.or(build.header.git.pr).ok_or_else(|| {
                Failure::usage("--post-comment needs --pr or a build recorded with --pr")
            })?;
            if pr == 0 {
                return Err(Failure::usage(
                    "--pr must be a positive pull request number",
                ));
            }
            Ok(pr)
        })
        .transpose()?;
    let sha = (args.check_run || args.commit_status)
        .then(|| {
            let sha = args
                .sha
                .filter(|s| !s.is_empty())
                .or_else(|| build.header.git.pr_head_sha.clone().filter(|s| !s.is_empty()))
                .or_else(|| build.header.git.commit.clone().filter(|s| !s.is_empty()))
                .or_else(|| std::env::var("GITHUB_SHA").ok().filter(|s| !s.is_empty()))
                .ok_or_else(|| {
                    Failure::usage(
                        "--check-run and --commit-status need --sha, a build recorded with a commit, or GITHUB_SHA",
                    )
                })?;
            let valid_sha =
                matches!(sha.len(), 40 | 64) && sha.bytes().all(|b| b.is_ascii_hexdigit());
            if !valid_sha {
                return Err(Failure::usage(format!(
                    "invalid commit SHA {sha:?}; expected a full 40- or 64-character hex Git commit hash"
                )));
            }
            Ok(sha)
        })
        .transpose()?;

    let report_url = args.report_url.as_ref().map(url::Url::as_str);
    let markdown = render_pr_markdown(&build, report_url);
    if let Some(path) = &args.summary_file {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .and_then(|mut file| writeln!(file, "{markdown}"))
            .map_err(|e| Failure::infra(format!("{}: {e}", path.display())))?;
    }
    if !args.store.json {
        print!("{markdown}");
    }

    let mut comment_id = None;
    let mut check_run_id = None;
    let mut commit_status_id = None;
    let mut errors = Vec::new();
    if let Some(client) = &client {
        if let Some(pr) = pr {
            match client.upsert_pr_comment(pr, &markdown).await {
                Ok(id) => comment_id = Some(id),
                Err(err) => errors.push(err.to_string()),
            }
        }
        if let Some(sha) = &sha {
            if args.check_run {
                let body = check_run_body(&args.check_name, sha, &build, &markdown, report_url);
                match client.create_check_run(&body).await {
                    Ok(id) => check_run_id = Some(id),
                    Err(err) => errors.push(err.to_string()),
                }
            }
            if args.commit_status {
                let body = commit_status_body(&args.check_name, &build, report_url);
                match client.create_commit_status(sha, &body).await {
                    Ok(id) => commit_status_id = Some(id),
                    Err(err) => errors.push(err.to_string()),
                }
            }
        }
    }
    if !errors.is_empty() {
        return Err(Failure::infra(errors.join("; ")));
    }
    if args.store.json {
        print_json(&json!({
            "build": build.header.id,
            "status": build.status,
            "markdown": markdown,
            "comment_id": comment_id,
            "check_run_id": check_run_id,
            "commit_status_id": commit_status_id,
        }));
    }
    Ok(())
}
