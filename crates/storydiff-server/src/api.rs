use std::sync::Arc;

use axum::Json;
use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use futures_util::{StreamExt, stream};
use serde::Deserialize;
use serde_json::json;
use storydiff_core::{BlobId, BuildId, Decision, Reviewer, ReviewerKind, SnapshotKey};
use storydiff_engine::{EngineError, append_review, show_build};
use storydiff_store::StoreError;

use crate::AppState;
use crate::model::{BuildDetail, BuildListItem};

const CSRF_HEADER: &str = "x-storydiff-request";
const MAX_REVIEWER_LEN: usize = 200;
const MAX_COMMENT_LEN: usize = 10_000;
const NO_STORE: HeaderValue = HeaderValue::from_static("no-store");

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/builds", get(list_builds))
        .route("/api/builds/{id}", get(get_build))
        .route("/api/builds/{id}/reviews", post(post_review))
        .route("/api/blobs/{blob_id}", get(get_blob))
}

pub(crate) fn blob_url(id: &BlobId) -> String {
    format!("/api/blobs/{id}")
}

#[derive(Debug)]
pub(crate) struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }

    fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    fn internal(err: impl std::fmt::Display) -> Self {
        tracing::error!(%err, "review server request failed");
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, err.to_string())
    }
}

impl From<EngineError> for ApiError {
    fn from(err: EngineError) -> Self {
        match err {
            EngineError::Usage(message) => Self::bad_request(message),
            EngineError::Store(err) => err.into(),
            err => Self::internal(err),
        }
    }
}

impl From<StoreError> for ApiError {
    fn from(err: StoreError) -> Self {
        match err {
            StoreError::BuildNotFound(_) => Self::new(StatusCode::NOT_FOUND, err.to_string()),
            err => Self::internal(err),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        no_store(self.status, json!({ "error": self.message }))
    }
}

fn no_store(status: StatusCode, body: serde_json::Value) -> Response {
    let mut response = (status, Json(body)).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, NO_STORE);
    response
}

fn parse_build_id(raw: &str) -> Result<BuildId, ApiError> {
    raw.parse()
        .map_err(|_| ApiError::bad_request(format!("invalid build id {raw:?}")))
}

async fn health(State(state): State<AppState>) -> Response {
    no_store(
        StatusCode::OK,
        json!({
            "ok": true,
            "version": env!("CARGO_PKG_VERSION"),
            "read_only": state.config.read_only,
            "auth_required": state.config.api_token.is_some(),
            "default_reviewer": state.config.default_reviewer,
        }),
    )
}

async fn list_builds(State(state): State<AppState>) -> Result<Response, ApiError> {
    let ids = state.store.list_builds().await?;
    let mut builds = Vec::new();
    let mut skipped = 0usize;
    let results: Vec<(
        BuildId,
        Result<Option<storydiff_store::LoadedBuild>, storydiff_store::StoreError>,
    )> = stream::iter(ids.into_iter().rev())
        .map(|id| {
            let store = Arc::clone(&state.store);
            async move { (id, store.load_build(&id).await) }
        })
        .buffered(8)
        .collect()
        .await;
    for (id, result) in results {
        match result {
            Ok(Some(build)) => builds.push(BuildListItem::from(&build)),
            Ok(None) => {}
            Err(err) => {
                skipped += 1;
                tracing::warn!(build = %id, %err, "skipping unreadable build in list");
            }
        }
    }
    Ok(no_store(
        StatusCode::OK,
        json!({ "builds": builds, "unreadable": skipped }),
    ))
}

async fn get_build(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let id = parse_build_id(&id)?;
    let build = show_build(&state.store, &id).await?;
    Ok(no_store(
        StatusCode::OK,
        json!(BuildDetail::new(build, blob_url)),
    ))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReviewRequest {
    decision: Decision,
    #[serde(default)]
    all: bool,
    keys: Option<Vec<String>>,
    reviewer: Option<String>,
    comment: Option<String>,
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Browsers cannot send the custom header cross-origin without a CORS preflight this server never
/// grants, so its presence proves the request came from this origin or a non-browser client.
fn authorize_mutation(state: &AppState, headers: &HeaderMap) -> Result<(), ApiError> {
    if state.config.read_only {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "this server is read-only; review with `storydiff review`",
        ));
    }
    if headers.get(CSRF_HEADER).map(HeaderValue::as_bytes) != Some(&b"1"[..]) {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "missing X-Storydiff-Request: 1 header",
        ));
    }
    if let Some(origin) = headers.get(header::ORIGIN) {
        let host = headers
            .get(header::HOST)
            .and_then(|h| h.to_str().ok())
            .unwrap_or_default();
        let same_origin = origin
            .to_str()
            .ok()
            .and_then(|o| o.split_once("://"))
            .is_some_and(|(scheme, authority)| {
                matches!(scheme, "http" | "https") && !host.is_empty() && authority == host
            });
        if !same_origin {
            return Err(ApiError::new(
                StatusCode::FORBIDDEN,
                "cross-origin review requests are refused",
            ));
        }
    }
    if let Some(token) = &state.config.api_token {
        let presented = headers
            .get(header::AUTHORIZATION)
            .and_then(|h| h.as_bytes().strip_prefix(b"Bearer "));
        let authorized = !token.is_empty()
            && presented.is_some_and(|p| !p.is_empty() && constant_time_eq(p, token.as_bytes()));
        if !authorized {
            return Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "a valid `Authorization: Bearer <token>` header is required",
            ));
        }
    }
    Ok(())
}

fn parse_review(headers: &HeaderMap, body: &[u8]) -> Result<ReviewRequest, ApiError> {
    let is_json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|h| h.to_str().ok())
        .and_then(|ct| ct.split(';').next())
        .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"));
    if !is_json {
        return Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "expected Content-Type: application/json",
        ));
    }
    let request: ReviewRequest = serde_json::from_slice(body)
        .map_err(|e| ApiError::bad_request(format!("invalid review request: {e}")))?;
    for (field, value, max) in [
        ("reviewer", &request.reviewer, MAX_REVIEWER_LEN),
        ("comment", &request.comment, MAX_COMMENT_LEN),
    ] {
        if value.as_ref().is_some_and(|v| v.len() > max) {
            return Err(ApiError::bad_request(format!(
                "{field} is longer than {max} bytes"
            )));
        }
    }
    Ok(request)
}

fn non_empty(value: Option<String>) -> Option<String> {
    value.map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

async fn post_review(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    authorize_mutation(&state, &headers)?;
    let id = parse_build_id(&id)?;
    let request = parse_review(&headers, &body)?;
    let keys: Option<Vec<SnapshotKey>> = match (request.all, request.keys) {
        (true, None) => None,
        (false, Some(keys)) if !keys.is_empty() => Some(
            keys.iter()
                .map(|k| {
                    k.parse()
                        .map_err(|_| ApiError::bad_request(format!("invalid snapshot key {k:?}")))
                })
                .collect::<Result<_, _>>()?,
        ),
        _ => {
            return Err(ApiError::bad_request(
                "pass exactly one of `all: true` or a non-empty `keys` list",
            ));
        }
    };
    let reviewer = Reviewer {
        kind: ReviewerKind::Human,
        name: non_empty(request.reviewer)
            .or_else(|| state.config.default_reviewer.clone())
            .unwrap_or_else(|| "web".into()),
    };
    let outcome = append_review(
        &state.store,
        &id,
        request.decision,
        keys.as_deref(),
        reviewer,
        non_empty(request.comment),
    )
    .await?;
    let detail = BuildDetail::new(outcome.build, blob_url);
    Ok(no_store(
        StatusCode::CREATED,
        json!({ "event": outcome.event, "build": detail }),
    ))
}

async fn get_blob(
    State(state): State<AppState>,
    Path(raw): Path<String>,
) -> Result<Response, ApiError> {
    let id = BlobId(
        raw.parse()
            .map_err(|_| ApiError::bad_request(format!("invalid blob id {raw:?}")))?,
    );
    let png = state
        .store
        .get_blob(&id)
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, format!("blob {id} not found")))?;
    Ok((
        [
            (header::CONTENT_TYPE, "image/png"),
            (header::CACHE_CONTROL, "public, max-age=31536000, immutable"),
        ],
        png,
    )
        .into_response())
}
