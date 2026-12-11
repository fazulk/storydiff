use std::net::IpAddr;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand, ValueEnum};
use storydiff_capture::StorybookSource;
use storydiff_core::{
    AcceptPolicy, BuildId, DiffOptions, FilterConfig, GitInfo, NavPolicy, SnapshotKey, Viewport,
};
use storydiff_engine::{RunConfig, ShardSpec};
use storydiff_store::{BaselineSelector, StoreLocation};
use url::Url;

use crate::github::Repo;

#[derive(Debug, Parser)]
#[command(
    name = "storydiff",
    version,
    about = "Visual regression testing for any Storybook",
    after_help = "Exit codes: 0 passed or accepted, 1 changes pending or rejected, 2 a story errored, \
                  3 usage or configuration error, 4 infrastructure error.\n\
                  Logs go to stderr (filter with RUST_LOG); results go to stdout."
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Capture the selected stories, compare them with the baseline, and record a build.
    Run(RunArgs),
    /// Compare two PNG files.
    Diff(DiffArgs),
    /// List the stories a Storybook would capture.
    Stories(StoriesArgs),
    /// Accept, reject, or reset snapshots of a build.
    Review(ReviewArgs),
    /// Print a build's summary, status, and rows.
    Show(ShowArgs),
    /// Manage sharded builds.
    #[command(subcommand)]
    Build(BuildCommand),
    /// Summarize a sharded build once every shard has run.
    Finalize(FinalizeArgs),
    /// Locate the Chromium used for captures.
    #[command(subcommand)]
    Browser(BrowserCommand),
    /// Verify every document and blob in the store.
    Fsck(StoreArgs),
    /// Time the pixel pipeline on synthetic images.
    Bench(BenchArgs),
    /// Serve the review UI and HTTP API over a store.
    Serve(ServeArgs),
    /// Export a build as a self-contained static HTML report.
    Report(ReportArgs),
    /// Report a build to a CI service.
    #[command(subcommand)]
    Ci(CiCommand),
}

/// Where the store lives. `s3://` stores sign requests with `AWS_ACCESS_KEY_ID`,
/// `AWS_SECRET_ACCESS_KEY`, and optionally `AWS_SESSION_TOKEN`. `https://` stores authenticate
/// with `--store-token`, `STORYDIFF_STORE_TOKEN`, or `STORYDIFF_PROJECT_TOKEN`.
#[derive(Debug, Args)]
pub struct StoreTarget {
    /// Store directory, `s3://bucket[/prefix]`, or `https://.../api/store`.
    #[arg(
        long,
        env = "STORYDIFF_STORE",
        default_value = ".storydiff",
        value_parser = parse_store
    )]
    pub store: StoreLocation,
    /// Bearer token for `https://` Storydiff Cloud stores [default: $STORYDIFF_STORE_TOKEN or $STORYDIFF_PROJECT_TOKEN].
    #[arg(
        long = "store-token",
        env = "STORYDIFF_STORE_TOKEN",
        hide_env_values = true
    )]
    pub store_token: Option<Secret>,
    /// S3-compatible endpoint such as MinIO or R2, addressed path-style [default: AWS].
    #[arg(long = "s3-endpoint", env = "STORYDIFF_S3_ENDPOINT")]
    pub s3_endpoint: Option<Url>,
    /// S3 region [default: $AWS_REGION, $AWS_DEFAULT_REGION, or us-east-1].
    #[arg(long = "s3-region", env = "STORYDIFF_S3_REGION")]
    pub s3_region: Option<String>,
}

#[derive(Debug, Args)]
pub struct StoreArgs {
    #[command(flatten)]
    pub target: StoreTarget,
    /// Print JSON to stdout.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct SourceArgs {
    /// A `storybook build` output directory or the URL of a running Storybook.
    #[arg(long, value_parser = parse_source)]
    pub storybook: StorybookSource,
}

#[derive(Debug, Args)]
pub struct FilterArgs {
    /// Capture only stories whose id or `title/name` matches this glob (repeatable).
    #[arg(long)]
    pub only: Vec<String>,
    /// Leave out stories whose id or `title/name` matches this glob (repeatable).
    #[arg(long)]
    pub skip: Vec<String>,
    /// Capture only stories with this tag (repeatable).
    #[arg(long = "include-tag")]
    pub include_tag: Vec<String>,
    /// Leave out stories with this tag (repeatable).
    #[arg(long = "exclude-tag")]
    pub exclude_tag: Vec<String>,
}

impl FilterArgs {
    pub fn config(&self) -> FilterConfig {
        FilterConfig {
            only: self.only.clone(),
            skip: self.skip.clone(),
            include_tags: self.include_tag.clone(),
            exclude_tags: self.exclude_tag.clone(),
        }
    }
}

#[derive(Debug, Args)]
pub struct GitArgs {
    /// Branch to record, overriding the checkout's.
    #[arg(long)]
    pub branch: Option<String>,
    /// Commit to record, overriding the checkout's.
    #[arg(long)]
    pub commit: Option<String>,
    /// Pull request number to record.
    #[arg(long)]
    pub pr: Option<u32>,
    /// Repository slug (`owner/name`) to record [default: $GITHUB_REPOSITORY].
    #[arg(long, env = "GITHUB_REPOSITORY")]
    pub repo: Option<String>,
    /// Pull request head commit SHA when the checkout is a merge commit.
    #[arg(long = "pr-head-sha")]
    pub pr_head_sha: Option<String>,
}

impl GitArgs {
    pub fn info(&self) -> GitInfo {
        GitInfo {
            commit: self.commit.clone(),
            branch: self.branch.clone(),
            pr: self.pr,
            repo: self.repo.clone().filter(|s| !s.is_empty()),
            pr_head_sha: self.pr_head_sha.clone().filter(|s| !s.is_empty()),
        }
    }
}

#[derive(Debug, Args)]
pub struct DiffOptArgs {
    /// YIQ color distance above which a pixel counts as changed, 0 to 1.
    #[arg(long, default_value_t = DiffOptions::default().threshold)]
    pub threshold: f64,
    /// Count anti-aliased pixels as changes.
    #[arg(long = "include-aa")]
    pub include_aa: bool,
    /// Changed pixels tolerated before a snapshot counts as changed.
    #[arg(long = "max-diff-pixels")]
    pub max_diff_pixels: Option<u64>,
}

impl DiffOptArgs {
    pub fn options(&self) -> DiffOptions {
        DiffOptions {
            threshold: self.threshold,
            include_aa: self.include_aa,
            max_diff_pixels: self.max_diff_pixels,
            ..DiffOptions::default()
        }
    }
}

/// What a build captures and how it is recorded, shared by `run` and `build create`.
#[derive(Debug, Args)]
pub struct BuildArgs {
    #[command(flatten)]
    pub source: SourceArgs,
    #[command(flatten)]
    pub store: StoreArgs,
    /// `auto`, `none`, `branch:<name>`, or `build:<id>`.
    #[arg(long, default_value = "auto", value_parser = parse_baseline)]
    pub baseline: BaselineSelector,
    #[command(flatten)]
    pub git: GitArgs,
    /// Accept every new, changed, and removed snapshot.
    #[arg(long)]
    pub accept: bool,
    /// Accept new snapshots.
    #[arg(long = "auto-accept-new")]
    pub auto_accept_new: bool,
    /// Accept removed snapshots.
    #[arg(long = "auto-accept-removed")]
    pub auto_accept_removed: bool,
    #[command(flatten)]
    pub filter: FilterArgs,
    #[command(flatten)]
    pub diff: DiffOptArgs,
    /// Chromium or chrome-headless-shell binary.
    #[arg(long)]
    pub chrome: Option<PathBuf>,
}

impl BuildArgs {
    pub fn config(&self) -> RunConfig {
        let mut config = RunConfig::new(self.source.storybook.clone());
        config.filter = self.filter.config();
        config.baseline = self.baseline.clone();
        config.defaults.diff = self.diff.options();
        config.git_override = self.git.info();
        config.chrome_path = self.chrome.clone();
        config.accept_policy = if self.accept {
            AcceptPolicy::auto_all()
        } else {
            AcceptPolicy {
                auto_accept_changed: false,
                auto_accept_new: self.auto_accept_new,
                auto_accept_removed: self.auto_accept_removed,
            }
        };
        config
    }
}

#[derive(Debug, Args)]
pub struct RunArgs {
    #[command(flatten)]
    pub build_args: BuildArgs,
    /// Default viewport as `WIDTHxHEIGHT[@DPR]`.
    #[arg(long, default_value = "1200x900@1", value_parser = parse_viewport)]
    pub viewport: Viewport,
    /// Browser tabs capturing in parallel [default: CPU count, at most 8].
    #[arg(long)]
    pub concurrency: Option<u16>,
    /// `hybrid` accepts an exact match captured in a reused tab and confirms everything else,
    /// tolerated differences included, in a fresh browser context; `cold` captures every
    /// snapshot in its own fresh browser context, for strict per-snapshot isolation.
    #[arg(long, value_enum, default_value_t = Nav::Hybrid)]
    pub nav: Nav,
    /// Build created by `storydiff build create`; required with `--shard`.
    #[arg(long, requires = "shard", value_parser = parse_build_id)]
    pub build: Option<BuildId>,
    /// Shard to run as `INDEX/COUNT`, 0-based: `0/2` and `1/2` cover a two-shard build.
    #[arg(long, requires = "build", value_parser = parse_shard)]
    pub shard: Option<(u32, u32)>,
    /// Exit 0 when the only problem is pending or rejected changes.
    #[arg(long = "exit-zero-on-changes")]
    pub exit_zero_on_changes: bool,
}

impl RunArgs {
    pub fn config(&self) -> RunConfig {
        let mut config = self.build_args.config();
        config.defaults.viewport = self.viewport;
        config.defaults.nav = self.nav.into();
        config.defaults.concurrency = self.concurrency.unwrap_or_else(default_concurrency);
        config.exit_zero_on_changes = self.exit_zero_on_changes;
        config.shard = self
            .build
            .zip(self.shard)
            .map(|(build_id, (index, count))| ShardSpec {
                build_id,
                index,
                count,
            });
        config
    }
}

fn default_concurrency() -> u16 {
    std::thread::available_parallelism().map_or(4, |n| n.get().min(8) as u16)
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Nav {
    Hybrid,
    Cold,
}

impl From<Nav> for NavPolicy {
    fn from(nav: Nav) -> Self {
        match nav {
            Nav::Hybrid => Self::Hybrid,
            Nav::Cold => Self::Cold,
        }
    }
}

#[derive(Debug, Args)]
pub struct DiffArgs {
    pub base: PathBuf,
    pub head: PathBuf,
    /// Write a human-viewable overlay PNG here when the images differ.
    #[arg(long)]
    pub overlay: Option<PathBuf>,
    /// Write the 2-bit class mask PNG here when the images differ.
    #[arg(long)]
    pub mask: Option<PathBuf>,
    #[command(flatten)]
    pub diff: DiffOptArgs,
    /// Print JSON to stdout.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct StoriesArgs {
    #[command(flatten)]
    pub source: SourceArgs,
    #[command(flatten)]
    pub filter: FilterArgs,
    /// Print JSON to stdout.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ReviewDecision {
    Accept,
    Reject,
    Reset,
}

#[derive(Debug, Args)]
#[command(group(clap::ArgGroup::new("targets").required(true).args(["all", "key"])))]
pub struct ReviewArgs {
    #[arg(value_enum)]
    pub decision: ReviewDecision,
    /// Build id, or `latest`.
    #[arg(long, value_parser = parse_build_ref)]
    pub build: BuildRef,
    #[command(flatten)]
    pub store: StoreArgs,
    /// Review every row of the build.
    #[arg(long)]
    pub all: bool,
    /// Snapshot key `story@mode@browser` (repeatable).
    #[arg(long)]
    pub key: Vec<SnapshotKey>,
    /// Reviewer name [default: $USER, else `cli`].
    #[arg(long)]
    pub reviewer: Option<String>,
    #[arg(long)]
    pub comment: Option<String>,
}

#[derive(Debug, Args)]
pub struct ShowArgs {
    /// Build id, or `latest`.
    #[arg(default_value = "latest", value_parser = parse_build_ref)]
    pub build: BuildRef,
    #[command(flatten)]
    pub store: StoreArgs,
    /// Include unchanged and skipped rows.
    #[arg(long = "all-rows")]
    pub all_rows: bool,
}

#[derive(Debug, Subcommand)]
pub enum BuildCommand {
    /// Create a build that `storydiff run --build <id> --shard <i/n>` fills shard by shard.
    Create(BuildCreateArgs),
}

#[derive(Debug, Args)]
pub struct BuildCreateArgs {
    #[command(flatten)]
    pub build_args: BuildArgs,
    /// Number of shards.
    #[arg(long, default_value_t = 1)]
    pub shards: u32,
}

#[derive(Debug, Args)]
pub struct FinalizeArgs {
    #[arg(value_parser = parse_build_id)]
    pub build: BuildId,
    #[command(flatten)]
    pub store: StoreArgs,
}

#[derive(Debug, Subcommand)]
pub enum BrowserCommand {
    /// Print the Chromium binary, its name, and its version.
    Path {
        #[arg(long)]
        chrome: Option<PathBuf>,
        /// Print JSON to stdout.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Debug, Args)]
pub struct BenchArgs {
    #[arg(long, default_value_t = 1200)]
    pub width: u32,
    #[arg(long, default_value_t = 900)]
    pub height: u32,
    /// Timed iterations per case, after one warmup.
    #[arg(long, default_value_t = 9)]
    pub runs: u32,
    /// Print JSON to stdout.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct ServeArgs {
    #[command(flatten)]
    pub target: StoreTarget,
    /// Address to listen on; anything but loopback exposes the store to the network.
    #[arg(long, default_value = "127.0.0.1")]
    pub host: IpAddr,
    /// Port to listen on; 0 picks a free one.
    #[arg(long, default_value_t = 7700)]
    pub port: u16,
    /// Refuse review writes.
    #[arg(long = "read-only")]
    pub read_only: bool,
    /// Require `Authorization: Bearer <token>` on review writes [env: STORYDIFF_API_TOKEN].
    #[arg(long = "api-token")]
    pub api_token: Option<String>,
    /// Reviewer recorded when a review names none [default: $USER].
    #[arg(long)]
    pub reviewer: Option<String>,
    /// Open the UI in the default browser.
    #[arg(long)]
    pub open: bool,
}

#[derive(Debug, Args)]
pub struct ReportArgs {
    /// Build id, or `latest`.
    #[arg(default_value = "latest", value_parser = parse_build_ref)]
    pub build: BuildRef,
    #[command(flatten)]
    pub store: StoreArgs,
    /// Directory to write the report into.
    #[arg(long, default_value = "storydiff-report")]
    pub out: PathBuf,
}

#[derive(Debug, Subcommand)]
pub enum CiCommand {
    /// Render a build as Markdown and post it as a sticky PR comment, a check run, or both.
    ///
    /// Exits 0 whenever reporting succeeds, whatever the build status.
    Github(CiGithubArgs),
}

#[derive(Debug, Args)]
pub struct CiGithubArgs {
    /// Build id, or `latest`.
    #[arg(default_value = "latest", value_parser = parse_build_ref)]
    pub build: BuildRef,
    #[command(flatten)]
    pub store: StoreArgs,
    /// Link to the report artifact, a hosted `storydiff serve`, or the workflow run.
    #[arg(long = "report-url")]
    pub report_url: Option<Url>,
    /// Append the Markdown to this file, such as `$GITHUB_STEP_SUMMARY`.
    #[arg(long = "summary-file")]
    pub summary_file: Option<PathBuf>,
    /// Create or update the sticky storydiff comment on the pull request.
    #[arg(long = "post-comment")]
    pub post_comment: bool,
    /// Create a completed check run on the commit.
    #[arg(long = "check-run")]
    pub check_run: bool,
    /// Post a GitHub Commit Status (`pending` for unreviewed changes, `success` for passed/accepted, `failure` for rejected/errored).
    #[arg(long = "commit-status")]
    pub commit_status: bool,
    #[arg(long = "check-name", default_value = "storydiff")]
    pub check_name: String,
    /// Repository as `owner/name`.
    #[arg(long, env = "GITHUB_REPOSITORY")]
    pub repo: Option<Repo>,
    /// Pull request number [default: the one recorded on the build].
    #[arg(long)]
    pub pr: Option<u32>,
    /// Commit the check run attaches to [default: build commit, then GITHUB_SHA].
    #[arg(long)]
    pub sha: Option<String>,
    #[arg(long, env = "GITHUB_TOKEN", hide_env_values = true)]
    pub token: Option<Secret>,
    #[arg(
        long = "api-base",
        env = "GITHUB_API_URL",
        default_value = "https://api.github.com"
    )]
    pub api_base: Url,
}

#[derive(Clone)]
pub struct Secret(pub String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

impl std::str::FromStr for Secret {
    type Err = std::convert::Infallible;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(Self(s.to_owned()))
    }
}

#[derive(Debug, Clone, Copy)]
pub enum BuildRef {
    Latest,
    Id(BuildId),
}

fn parse_source(s: &str) -> Result<StorybookSource, String> {
    if s.starts_with("http://") || s.starts_with("https://") {
        Url::parse(s)
            .map(StorybookSource::Url)
            .map_err(|e| e.to_string())
    } else {
        Ok(StorybookSource::StaticDir(PathBuf::from(s)))
    }
}

fn parse_store(s: &str) -> Result<StoreLocation, String> {
    StoreLocation::parse(s).map_err(|e| e.to_string())
}

fn parse_baseline(s: &str) -> Result<BaselineSelector, String> {
    match s.split_once(':') {
        None if s == "auto" => Ok(BaselineSelector::Auto),
        None if s == "none" => Ok(BaselineSelector::None),
        Some(("branch", name)) if !name.is_empty() => Ok(BaselineSelector::Branch(name.into())),
        Some(("build", id)) => parse_build_id(id).map(BaselineSelector::Build),
        _ => Err("expected auto, none, branch:<name>, or build:<id>".into()),
    }
}

fn parse_build_id(s: &str) -> Result<BuildId, String> {
    s.parse()
        .map_err(|e: storydiff_core::ParseIdError| e.to_string())
}

fn parse_build_ref(s: &str) -> Result<BuildRef, String> {
    if s == "latest" {
        Ok(BuildRef::Latest)
    } else {
        parse_build_id(s).map(BuildRef::Id)
    }
}

fn parse_viewport(s: &str) -> Result<Viewport, String> {
    let err = || format!("expected WIDTHxHEIGHT[@DPR] such as 1200x900@1, got {s:?}");
    let (size, dpr) = s.split_once('@').unwrap_or((s, "1"));
    let (w, h) = size.split_once('x').ok_or_else(err)?;
    let width: u32 = w.parse().map_err(|_| err())?;
    let height: u32 = h.parse().map_err(|_| err())?;
    let dpr: f64 = dpr.parse().map_err(|_| err())?;
    if width == 0 || height == 0 || !(0.25..=8.0).contains(&dpr) {
        return Err(err());
    }
    Ok(Viewport {
        width,
        height,
        dpr_x100: (dpr * 100.0).round() as u16,
    })
}

fn parse_shard(s: &str) -> Result<(u32, u32), String> {
    let err = || format!("expected INDEX/COUNT with 0 <= INDEX < COUNT, got {s:?}");
    let (i, n) = s.split_once('/').ok_or_else(err)?;
    let (i, n): (u32, u32) = (i.parse().map_err(|_| err())?, n.parse().map_err(|_| err())?);
    if i < n { Ok((i, n)) } else { Err(err()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_viewports() {
        assert_eq!(parse_viewport("1200x900@1").unwrap(), Viewport::default());
        assert_eq!(
            parse_viewport("375x667@2.5").unwrap(),
            Viewport {
                width: 375,
                height: 667,
                dpr_x100: 250
            }
        );
        assert_eq!(parse_viewport("800x600").unwrap().dpr_x100, 100);
        for bad in ["800", "0x600", "800x600@0", "axb", "800x600@x"] {
            assert!(parse_viewport(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn parses_shards_zero_based() {
        assert_eq!(parse_shard("0/2").unwrap(), (0, 2));
        assert_eq!(parse_shard("1/2").unwrap(), (1, 2));
        assert!(parse_shard("2/2").is_err());
        assert!(parse_shard("1").is_err());
    }

    #[test]
    fn parses_baselines() {
        assert_eq!(parse_baseline("auto").unwrap(), BaselineSelector::Auto);
        assert_eq!(parse_baseline("none").unwrap(), BaselineSelector::None);
        assert_eq!(
            parse_baseline("branch:feature/x").unwrap(),
            BaselineSelector::Branch("feature/x".into())
        );
        let id = BuildId(ulid::Ulid::from_parts(1, 2));
        assert_eq!(
            parse_baseline(&format!("build:{id}")).unwrap(),
            BaselineSelector::Build(id)
        );
        assert!(parse_baseline("branch:").is_err());
        assert!(parse_baseline("build:nope").is_err());
    }

    #[test]
    fn secrets_stay_out_of_debug_output() {
        let token: Secret = "ghp_abc123".parse().unwrap();
        assert!(!format!("{token:?}").contains("ghp_abc123"));
    }

    #[test]
    fn cli_definition_is_consistent() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }
}
