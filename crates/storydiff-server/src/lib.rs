//! Review server over a storydiff store: a JSON API, an embedded visual diff UI, and a static
//! HTML report exporter.

mod api;
mod assets;
mod model;
mod report;

use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;

use axum::Router;
use axum::extract::Request;
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use storydiff_core::{BlobId, ExitCode};
use storydiff_store::{Store, StoreError};
use thiserror::Error;
use tokio::net::TcpListener;

pub use model::{BuildDetail, BuildListItem, ReviewRow, RowDecision, RowImageUrls, RowImages};
pub use report::{ReportSummary, export_static_report};

const CONTENT_SECURITY_POLICY: &str = "default-src 'self'; img-src 'self' data: blob:; \
     style-src 'self' 'unsafe-inline'; script-src 'self'; frame-ancestors 'none'; \
     base-uri 'none'; form-action 'none'";

#[derive(Clone, Default)]
pub struct ServerConfig {
    /// Refuse every review write with `403`.
    pub read_only: bool,
    /// When set, review writes need `Authorization: Bearer <token>`.
    pub api_token: Option<String>,
    /// Recorded for reviews that name no reviewer, and prefilled in the UI.
    pub default_reviewer: Option<String>,
}

#[derive(Clone)]
struct AppState {
    store: Arc<Store>,
    config: Arc<ServerConfig>,
}

#[derive(Debug, Error)]
pub enum ServerError {
    #[error(transparent)]
    Store(#[from] StoreError),
    #[error("blob {0} is missing from the store")]
    MissingBlob(BlobId),
    #[error("cannot encode the report data: {0}")]
    Encode(#[from] serde_json::Error),
    #[error("cannot listen on {addr}: {source}")]
    Bind {
        addr: SocketAddr,
        #[source]
        source: io::Error,
    },
    #[error("i/o error at {}: {source}", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("the review server stopped: {0}")]
    Serve(#[source] io::Error),
}

impl ServerError {
    pub fn exit_code(&self) -> ExitCode {
        match self {
            Self::Store(
                StoreError::BuildNotFound(_)
                | StoreError::IncompleteBuild(_)
                | StoreError::Config(_),
            )
            | Self::Bind { .. } => ExitCode::UsageOrConfig,
            _ => ExitCode::Infrastructure,
        }
    }
}

/// The API and UI routes over `store`, without binding a socket or the loopback `Host` guard
/// that [`serve`] adds.
pub fn router(store: Arc<Store>, config: ServerConfig) -> Router {
    let state = AppState {
        store,
        config: Arc::new(config),
    };
    api::routes()
        .merge(assets::routes())
        .with_state(state)
        .layer(middleware::map_response(security_headers))
}

async fn security_headers(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(CONTENT_SECURITY_POLICY),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

pub struct BoundServer {
    addr: SocketAddr,
    listener: TcpListener,
    app: Router,
}

impl BoundServer {
    /// The bound address, with the real port when `0` was requested.
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Serves until `shutdown` resolves, then finishes in-flight requests.
    pub async fn run_until_shutdown(
        self,
        shutdown: impl Future<Output = ()> + Send + 'static,
    ) -> Result<(), ServerError> {
        axum::serve(self.listener, self.app)
            .with_graceful_shutdown(shutdown)
            .await
            .map_err(ServerError::Serve)
    }
}

/// Binds `addr`. On a loopback address, requests must also name a loopback host, so a web page
/// that rebinds its own domain to 127.0.0.1 cannot read or review builds.
pub async fn serve(
    store: Arc<Store>,
    addr: SocketAddr,
    config: ServerConfig,
) -> Result<BoundServer, ServerError> {
    let bind_error = |source| ServerError::Bind { addr, source };
    let listener = TcpListener::bind(addr).await.map_err(bind_error)?;
    let addr = listener.local_addr().map_err(bind_error)?;
    let mut app = router(store, config);
    if addr.ip().is_loopback() {
        app = app.layer(middleware::from_fn(loopback_host_only));
    }
    Ok(BoundServer {
        addr,
        listener,
        app,
    })
}

async fn loopback_host_only(request: Request, next: Next) -> Response {
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .or_else(|| request.uri().authority().map(|a| a.as_str()))
        .unwrap_or_default();
    if is_loopback_host(host) {
        next.run(request).await
    } else {
        (
            StatusCode::FORBIDDEN,
            "storydiff serves loopback hosts only; open it via localhost or 127.0.0.1",
        )
            .into_response()
    }
}

fn is_loopback_host(host: &str) -> bool {
    let name = match host.strip_prefix('[') {
        Some(bracketed) => bracketed.split(']').next().unwrap_or_default(),
        None => host.rsplit_once(':').map_or(host, |(name, _)| name),
    };
    name.eq_ignore_ascii_case("localhost")
        || name.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    use super::is_loopback_host;

    #[test]
    fn only_loopback_hosts_pass() {
        for host in [
            "localhost",
            "LOCALHOST:7700",
            "127.0.0.1",
            "127.0.0.1:7700",
            "[::1]",
            "[::1]:7700",
        ] {
            assert!(is_loopback_host(host), "{host}");
        }
        for host in [
            "",
            "evil.example",
            "evil.example:7700",
            "localhost.evil.example",
            "127.0.0.1.nip.io",
            "10.0.0.5:7700",
        ] {
            assert!(!is_loopback_host(host), "{host}");
        }
    }
}
