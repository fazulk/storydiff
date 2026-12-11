//! Framework-agnostic Storybook discovery and deterministic Chromium capture over raw CDP.

mod browser;
mod cdp;
mod discover;
mod params;
mod server;
mod worker;

use std::path::PathBuf;

use thiserror::Error;

pub use browser::{Browser, BrowserBinary, BrowserOptions, find_browser};
pub use cdp::CdpError;
pub use discover::{DiscoveredStorybook, apply_filter, discover};
pub use params::StoryPlan;
pub use server::{StaticServer, StorybookSource};
pub use worker::{ShootError, Shot, Worker};

/// Browser-side runtime injected into every page with `Page.addScriptToEvaluateOnNewDocument`.
pub(crate) const AGENT_JS: &str = include_str!("agent.js");

/// Failures of the capture infrastructure itself, as opposed to one story failing to render.
#[derive(Debug, Error)]
pub enum CaptureInfraError {
    #[error("Storybook static directory {0} does not exist")]
    MissingStaticDir(PathBuf),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("request to {url} failed: {message}")]
    Http { url: String, message: String },
    #[error("{url} returned HTTP {status}")]
    HttpStatus { url: String, status: u16 },
    #[error(transparent)]
    Index(#[from] storydiff_core::StoryIndexError),
    #[error("invalid glob: {0}")]
    Glob(#[from] globset::Error),
    #[error("invalid URL: {0}")]
    Url(#[from] url::ParseError),
    #[error("no Chromium binary found (searched: {searched})")]
    BrowserNotFound { searched: String },
    #[error("browser binary {path} is unusable: {message}")]
    BrowserBinary { path: PathBuf, message: String },
    #[error("browser launch failed: {0}")]
    Launch(String),
    #[error(transparent)]
    Cdp(#[from] CdpError),
    #[error("Storybook's story index was invalidated (HMR) during the run; rerun once it settles")]
    IndexInvalidated,
}
