use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;
use storydiff_store::{HttpConfig, HttpObjectStore, ObjectStore, PutOutcome, Store};
use url::Url;

const TOKEN: &str = "sd_proj_test_token_123";

#[derive(Default)]
struct MockCloud {
    objects: Mutex<BTreeMap<String, Bytes>>,
}

#[derive(Deserialize)]
struct ListParams {
    #[serde(default)]
    prefix: String,
    cursor: Option<String>,
}

async fn handle(
    State(cloud): State<Arc<MockCloud>>,
    method: Method,
    uri: Uri,
    Query(params): Query<ListParams>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if headers.get("authorization").and_then(|h| h.to_str().ok())
        != Some(&format!("Bearer {TOKEN}"))
    {
        return (StatusCode::UNAUTHORIZED, "unauthorized").into_response();
    }
    if uri.path() == "/api/store/list" && method == Method::GET {
        let objects = cloud.objects.lock().unwrap();
        let all: Vec<String> = objects
            .keys()
            .filter(|k| k.starts_with(&params.prefix))
            .cloned()
            .collect();
        let start = params
            .cursor
            .as_deref()
            .and_then(|c| c.parse::<usize>().ok())
            .unwrap_or(0);
        let page_size = 2;
        let end = (start + page_size).min(all.len());
        let next_cursor = (end < all.len()).then(|| end.to_string());
        return axum::Json(json!({
            "keys": &all[start..end],
            "next_cursor": next_cursor,
        }))
        .into_response();
    }
    let Some(key) = uri.path().strip_prefix("/api/store/objects/") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let mut objects = cloud.objects.lock().unwrap();
    match method {
        Method::GET => match objects.get(key) {
            Some(bytes) => bytes.clone().into_response(),
            None => StatusCode::NOT_FOUND.into_response(),
        },
        Method::HEAD => {
            if objects.contains_key(key) {
                StatusCode::OK.into_response()
            } else {
                StatusCode::NOT_FOUND.into_response()
            }
        }
        Method::PUT => {
            if headers.get("if-none-match").map(|h| h.as_bytes()) != Some(b"*") {
                return StatusCode::BAD_REQUEST.into_response();
            }
            if headers.get("content-length").and_then(|h| h.to_str().ok())
                != Some(&body.len().to_string())
            {
                return StatusCode::LENGTH_REQUIRED.into_response();
            }
            if objects.contains_key(key) {
                return StatusCode::PRECONDITION_FAILED.into_response();
            }
            objects.insert(key.to_owned(), body);
            StatusCode::CREATED.into_response()
        }
        _ => StatusCode::METHOD_NOT_ALLOWED.into_response(),
    }
}

async fn start_mock() -> Url {
    let state = Arc::new(MockCloud::default());
    let app = Router::new().fallback(handle).with_state(state);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    Url::parse(&format!("http://{addr}/api/store")).unwrap()
}

#[tokio::test]
async fn http_object_store_round_trips_put_get_exists_and_paginated_list() {
    let base = start_mock().await;
    let backend = Arc::new(
        HttpObjectStore::new(HttpConfig {
            base,
            token: Some(TOKEN.into()),
        })
        .unwrap(),
    );

    assert!(!backend.exists("a/1").await.unwrap());
    assert_eq!(backend.get("a/1").await.unwrap(), None);

    assert_eq!(
        backend
            .put_new("a/1", Bytes::from_static(b"one"))
            .await
            .unwrap(),
        PutOutcome::Created
    );
    assert_eq!(
        backend
            .put_new("a/1", Bytes::from_static(b"two"))
            .await
            .unwrap(),
        PutOutcome::AlreadyExists
    );
    assert_eq!(
        backend.get("a/1").await.unwrap(),
        Some(Bytes::from_static(b"one"))
    );
    assert!(backend.exists("a/1").await.unwrap());

    // Zero-byte marker + multiple pages
    assert_eq!(
        backend.put_new("a/2", Bytes::new()).await.unwrap(),
        PutOutcome::Created
    );
    assert_eq!(
        backend
            .put_new("a/3", Bytes::from_static(b"three"))
            .await
            .unwrap(),
        PutOutcome::Created
    );
    assert_eq!(backend.list("a/").await.unwrap(), vec!["a/1", "a/2", "a/3"]);

    // Full Store open + fsck over HttpObjectStore
    let store = Store::open(backend).await.unwrap();
    let report = store.fsck().await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
}

#[test]
fn http_object_store_rejects_plaintext_non_loopback_urls() {
    let remote_http = Url::parse("http://cloud.example.com/api/store").unwrap();
    let err = HttpObjectStore::new(HttpConfig {
        base: remote_http,
        token: Some("sd_proj_secret".into()),
    })
    .unwrap_err();
    assert!(
        err.to_string().contains("https://"),
        "expected https error, got: {err}"
    );

    let remote_https = Url::parse("https://cloud.example.com/api/store").unwrap();
    assert!(
        HttpObjectStore::new(HttpConfig {
            base: remote_https,
            token: Some("sd_proj_secret".into()),
        })
        .is_ok()
    );
}
