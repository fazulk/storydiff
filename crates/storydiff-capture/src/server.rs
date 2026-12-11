use std::path::{Path, PathBuf};

use axum::Router;
use tokio::sync::oneshot;
use tower_http::services::ServeDir;
use url::Url;

use crate::CaptureInfraError;

/// Where a Storybook build lives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorybookSource {
    /// A `storybook build` output directory, served on an ephemeral loopback port.
    StaticDir(PathBuf),
    /// An already running Storybook (dev server or hosted build).
    Url(Url),
}

/// Loopback HTTP server for a static Storybook build; stops accepting connections on drop.
#[derive(Debug)]
pub struct StaticServer {
    base_url: Url,
    shutdown: Option<oneshot::Sender<()>>,
}

impl StaticServer {
    pub async fn start(dir: &Path) -> Result<Self, CaptureInfraError> {
        if !dir.is_dir() {
            return Err(CaptureInfraError::MissingStaticDir(dir.to_owned()));
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let app = Router::new().fallback_service(ServeDir::new(dir));
        let (shutdown, signal) = oneshot::channel::<()>();
        tokio::spawn(async move {
            let serve = axum::serve(listener, app).with_graceful_shutdown(async {
                let _ = signal.await;
            });
            if let Err(err) = serve.await {
                tracing::warn!(%err, "static Storybook server stopped with an error");
            }
        });
        Ok(Self {
            base_url: Url::parse(&format!("http://{addr}/"))?,
            shutdown: Some(shutdown),
        })
    }

    /// Root URL with a trailing slash, e.g. `http://127.0.0.1:49152/`.
    pub fn base_url(&self) -> &Url {
        &self.base_url
    }
}

impl Drop for StaticServer {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
    }
}
