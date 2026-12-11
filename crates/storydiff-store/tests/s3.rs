use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use storydiff_core::{BuildStatus, Decision, Verdict};
use storydiff_store::{
    BaselineSelector, ObjectStore, PutOutcome, S3Config, S3ObjectStore, Store, StoreError,
};
use url::Url;

mod common;

use common::*;

const BUCKET: &str = "storydiff-test";
const ACCESS_KEY: &str = "AKIDTEST";
const SESSION_TOKEN: &str = "SESSION-TOKEN";
const PAGE_SIZE: usize = 2;

/// An in-memory S3 that checks every request's SigV4 headers, enforces `If-None-Match: *`, and
/// pages `ListObjectsV2` two keys at a time.
#[derive(Default)]
struct MockS3 {
    objects: Mutex<BTreeMap<String, Bytes>>,
    /// Requests answered with 503 before any real work, to exercise retries.
    fail_next: AtomicUsize,
    requests: AtomicUsize,
    continued_lists: AtomicUsize,
    rejected: Mutex<Vec<String>>,
}

impl MockS3 {
    fn insert(&self, key: &str, body: &'static [u8]) {
        let mut objects = self.objects.lock().unwrap();
        objects.insert(key.to_owned(), Bytes::from_static(body));
    }

    fn keys(&self) -> Vec<String> {
        self.objects.lock().unwrap().keys().cloned().collect()
    }

    fn assert_every_request_was_signed(&self) {
        let rejected = self.rejected.lock().unwrap();
        assert!(rejected.is_empty(), "rejected requests: {rejected:?}");
    }
}

async fn start(mock: Arc<MockS3>) -> Url {
    let app = Router::new().fallback(handle).with_state(mock);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    Url::parse(&format!("http://{addr}")).unwrap()
}

fn config(endpoint: &Url, prefix: &str) -> S3Config {
    S3Config {
        bucket: BUCKET.into(),
        prefix: prefix.into(),
        region: "us-east-1".into(),
        endpoint: Some(endpoint.clone()),
        force_path_style: false,
        access_key_id: ACCESS_KEY.into(),
        secret_access_key: "SECRET-ACCESS-KEY".into(),
        session_token: Some(SESSION_TOKEN.into()),
    }
}

async fn s3_backend(prefix: &str) -> (Arc<MockS3>, S3ObjectStore) {
    let mock = Arc::new(MockS3::default());
    let endpoint = start(Arc::clone(&mock)).await;
    let store = S3ObjectStore::new(config(&endpoint, prefix)).unwrap();
    (mock, store)
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            out.push(u8::from_str_radix(&s[i + 1..i + 3], 16).unwrap());
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap()
}

fn sha256_hex(body: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, body)
        .as_ref()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn s3_error(status: StatusCode, code: &str) -> Response {
    let body = format!("<Error><Code>{code}</Code><Message>mock {code}</Message></Error>");
    (status, body).into_response()
}

/// Why the SigV4 headers of a request are malformed, if they are.
fn signature_problem(method: &Method, headers: &HeaderMap, body: &[u8]) -> Option<String> {
    let header = |name: &str| headers.get(name).and_then(|v| v.to_str().ok());
    let date = header("x-amz-date")?;
    let valid_date = date.len() == 16
        && date.as_bytes()[8] == b'T'
        && date.ends_with('Z')
        && date[..8]
            .bytes()
            .chain(date[9..15].bytes())
            .all(|b| b.is_ascii_digit());
    if !valid_date {
        return Some(format!("bad x-amz-date {date:?}"));
    }
    if header("x-amz-content-sha256") != Some(sha256_hex(body).as_str()) {
        return Some("x-amz-content-sha256 does not match the body".into());
    }
    if header("x-amz-security-token") != Some(SESSION_TOKEN) {
        return Some("missing x-amz-security-token".into());
    }
    let auth = header("authorization")?;
    let scope = format!("{ACCESS_KEY}/{}/us-east-1/s3/aws4_request", &date[..8]);
    let rest = auth.strip_prefix(&format!(
        "AWS4-HMAC-SHA256 Credential={scope}, SignedHeaders="
    ))?;
    let (signed, signature) = rest.split_once(", Signature=")?;
    let signed: Vec<&str> = signed.split(';').collect();
    let mut required = vec![
        "host",
        "x-amz-content-sha256",
        "x-amz-date",
        "x-amz-security-token",
    ];
    if method == Method::PUT {
        required.push("if-none-match");
    }
    if let Some(missing) = required.iter().find(|h| !signed.contains(h)) {
        return Some(format!("{missing} is not signed"));
    }
    if !signed.is_sorted() {
        return Some("signed headers are not sorted".into());
    }
    let hex = signature.len() == 64
        && signature
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    (!hex).then(|| format!("bad signature {signature:?}"))
}

fn take_failure(counter: &AtomicUsize) -> bool {
    let mut current = counter.load(Ordering::SeqCst);
    while current > 0 {
        match counter.compare_exchange(current, current - 1, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return true,
            Err(next) => current = next,
        }
    }
    false
}

async fn handle(
    State(mock): State<Arc<MockS3>>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    mock.requests.fetch_add(1, Ordering::SeqCst);
    let unsigned = signature_problem(&method, &headers, &body)
        .or_else(|| (headers.get("authorization").is_none()).then(|| "unsigned".into()));
    if let Some(problem) = unsigned {
        mock.rejected
            .lock()
            .unwrap()
            .push(format!("{method} {uri}: {problem}"));
        return s3_error(StatusCode::FORBIDDEN, "SignatureDoesNotMatch");
    }
    if take_failure(&mock.fail_next) {
        return s3_error(StatusCode::SERVICE_UNAVAILABLE, "SlowDown");
    }
    let Some(rest) = uri.path().strip_prefix(&format!("/{BUCKET}")) else {
        return s3_error(StatusCode::NOT_FOUND, "NoSuchBucket");
    };
    let key = percent_decode(rest.trim_start_matches('/'));
    if key.is_empty() && method == Method::GET {
        return list(&mock, uri.query().unwrap_or_default());
    }
    let mut objects = mock.objects.lock().unwrap();
    match method {
        Method::GET => match objects.get(&key) {
            Some(bytes) => bytes.clone().into_response(),
            None => s3_error(StatusCode::NOT_FOUND, "NoSuchKey"),
        },
        Method::HEAD => match objects.contains_key(&key) {
            true => StatusCode::OK.into_response(),
            false => StatusCode::NOT_FOUND.into_response(),
        },
        Method::PUT => {
            if headers.get("content-length").and_then(|v| v.to_str().ok())
                != Some(&body.len().to_string())
            {
                return s3_error(StatusCode::LENGTH_REQUIRED, "MissingContentLength");
            }
            if headers.get("if-none-match").map(|v| v.as_bytes()) != Some(b"*") {
                return s3_error(StatusCode::BAD_REQUEST, "MissingIfNoneMatch");
            }
            if objects.contains_key(&key) {
                return s3_error(StatusCode::PRECONDITION_FAILED, "PreconditionFailed");
            }
            objects.insert(key, body);
            StatusCode::OK.into_response()
        }
        _ => s3_error(StatusCode::METHOD_NOT_ALLOWED, "MethodNotAllowed"),
    }
}

fn list(mock: &MockS3, query: &str) -> Response {
    let params: BTreeMap<String, String> = url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect();
    if params.get("list-type").map(String::as_str) != Some("2") {
        return s3_error(StatusCode::BAD_REQUEST, "UnsupportedListType");
    }
    let prefix = params.get("prefix").cloned().unwrap_or_default();
    let after = match params.get("continuation-token") {
        Some(token) => {
            mock.continued_lists.fetch_add(1, Ordering::SeqCst);
            Some(token.strip_prefix("after:").unwrap().to_owned())
        }
        None => None,
    };
    let objects = mock.objects.lock().unwrap();
    let matching: Vec<&String> = objects
        .keys()
        .filter(|k| k.starts_with(&prefix))
        .filter(|k| after.as_ref().is_none_or(|after| *k > after))
        .collect();
    let page = &matching[..matching.len().min(PAGE_SIZE)];
    let truncated = matching.len() > PAGE_SIZE;
    let contents: String = page
        .iter()
        .map(|k| {
            format!(
                "<Contents><Key>{}</Key><ETag>&quot;etag&quot;</ETag><Size>1</Size></Contents>",
                xml_escape(k)
            )
        })
        .collect();
    let next = match (truncated, page.last()) {
        (true, Some(last)) => format!(
            "<NextContinuationToken>{}</NextContinuationToken>",
            xml_escape(&format!("after:{last}"))
        ),
        _ => String::new(),
    };
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<ListBucketResult \
         xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><Name>{BUCKET}</Name>\
         <Prefix>{}</Prefix><KeyCount>{}</KeyCount><MaxKeys>{PAGE_SIZE}</MaxKeys>\
         <IsTruncated>{truncated}</IsTruncated>{contents}{next}</ListBucketResult>",
        xml_escape(&prefix),
        page.len()
    );
    ([("content-type", "application/xml")], body).into_response()
}

#[tokio::test]
async fn object_store_semantics_match_the_filesystem_backend() {
    let (mock, s3) = s3_backend("team/ci/").await;
    let put = |key: &'static str, body: &'static str| s3.put_new(key, Bytes::from(body));
    assert_eq!(put("a/b.json", "one").await.unwrap(), PutOutcome::Created);
    assert_eq!(
        put("a/b.json", "two").await.unwrap(),
        PutOutcome::AlreadyExists
    );
    assert_eq!(s3.get("a/b.json").await.unwrap().unwrap(), "one");
    assert!(s3.exists("a/b.json").await.unwrap());
    assert!(!s3.exists("a/c.json").await.unwrap());
    assert_eq!(s3.get("a/c.json").await.unwrap(), None);

    for key in [
        "b/2",
        "a/x/1",
        "b/1",
        "a/0",
        "c",
        "odd/a&b <c>'\".png",
        "odd/é+%",
    ] {
        s3.put_new(key, Bytes::from_static(b"")).await.unwrap();
    }
    mock.insert("outside/prefix", b"");
    mock.insert("team/ci/.tmp/orphan", b"");
    mock.insert("team/ci/dir-marker/", b"");
    assert!(mock.keys().contains(&"team/ci/a/b.json".to_owned()));

    assert_eq!(
        s3.list("").await.unwrap(),
        [
            "a/0",
            "a/b.json",
            "a/x/1",
            "b/1",
            "b/2",
            "c",
            "odd/a&b <c>'\".png",
            "odd/é+%"
        ]
    );
    assert_eq!(s3.list("a").await.unwrap(), ["a/0", "a/b.json", "a/x/1"]);
    assert_eq!(s3.list("b/").await.unwrap(), ["b/1", "b/2"]);
    assert!(s3.list("missing").await.unwrap().is_empty());
    assert!(
        s3.list("c").await.unwrap().is_empty(),
        "c is an object, not a prefix"
    );
    assert!(
        mock.continued_lists.load(Ordering::SeqCst) > 0,
        "pagination never ran"
    );
    assert_eq!(s3.get("odd/a&b <c>'\".png").await.unwrap().unwrap(), "");
    assert!(s3.exists("odd/é+%").await.unwrap());

    let before = mock.requests.load(Ordering::SeqCst);
    for bad in [
        "",
        "../escape",
        "a/../../b",
        "/abs",
        "a//b",
        "a/./b",
        "a\\b",
        "a/",
        ".tmp/x",
    ] {
        let rejected = |r: Result<_, StoreError>| matches!(r, Err(StoreError::InvalidKey(_)));
        assert!(
            rejected(s3.put_new(bad, Bytes::new()).await.map(|_| ())),
            "{bad:?}"
        );
        assert!(rejected(s3.get(bad).await.map(|_| ())), "{bad:?}");
        assert!(rejected(s3.exists(bad).await.map(|_| ())), "{bad:?}");
    }
    assert!(matches!(
        s3.list("../x").await,
        Err(StoreError::InvalidKey(_))
    ));
    assert_eq!(
        mock.requests.load(Ordering::SeqCst),
        before,
        "invalid keys reached S3"
    );

    mock.fail_next.store(2, Ordering::SeqCst);
    assert_eq!(s3.get("a/b.json").await.unwrap().unwrap(), "one", "retried");
    mock.fail_next.store(usize::MAX, Ordering::SeqCst);
    let err = s3.get("a/b.json").await.unwrap_err();
    mock.fail_next.store(0, Ordering::SeqCst);
    assert!(
        matches!(&err, StoreError::Remote { key, status: Some(503), message }
            if key == "a/b.json" && message.contains("SlowDown")),
        "{err}"
    );
    mock.assert_every_request_was_signed();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn racing_put_new_has_exactly_one_winner() {
    let (mock, s3) = s3_backend("").await;
    let s3 = Arc::new(s3);
    let tasks: Vec<_> = (0..16u8)
        .map(|i| {
            let s3 = Arc::clone(&s3);
            tokio::spawn(async move { s3.put_new("race/key", Bytes::from(vec![i; 64])).await })
        })
        .collect();
    let mut created = 0;
    for task in tasks {
        created += usize::from(task.await.unwrap().unwrap() == PutOutcome::Created);
    }
    assert_eq!(created, 1);
    let stored = s3.get("race/key").await.unwrap().unwrap();
    assert!(stored.len() == 64 && stored.iter().all(|b| *b == stored[0]));
    mock.assert_every_request_was_signed();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sharded_build_lifecycle_runs_over_s3() {
    let mock = Arc::new(MockS3::default());
    let endpoint = start(Arc::clone(&mock)).await;
    let store = Store::open_s3(config(&endpoint, "ci/")).await.unwrap();
    assert!(mock.keys().contains(&"ci/store.json".to_owned()));

    let b1 = build_id(1);
    let [a1, b1img, c1] = first_build(&store, b1, "c1").await;
    assert_eq!(
        store.load_build(&b1).await.unwrap().unwrap().status,
        BuildStatus::Accepted
    );

    let b2 = build_id(2);
    let [a2, b2img, c2] = [
        image(&store, "a2").await,
        image(&store, "b2").await,
        image(&store, "c2").await,
    ];
    store.create_build(&header(b2, "c2", 2)).await.unwrap();
    let rows = [
        row("a", Verdict::Changed(stats(None)), Some(a1), Some(a2)),
        row("b", Verdict::Changed(stats(None)), Some(b1img), Some(b2img)),
        row("c", Verdict::Changed(stats(None)), Some(c1), Some(c2)),
    ];
    let s0 = shard(b2, 0, 2, vec![rows[0].clone()]);
    let s1 = shard(b2, 1, 2, vec![rows[1].clone(), rows[2].clone()]);
    let (r0, r1) = tokio::join!(store.write_shard(&s0), store.write_shard(&s1));
    r0.unwrap();
    r1.unwrap();
    store
        .write_shard(&s0)
        .await
        .expect("identical rewrite is a no-op");
    let mut altered = s0.clone();
    altered.rows.clear();
    assert!(matches!(
        store.write_shard(&altered).await,
        Err(StoreError::Conflict(_))
    ));
    assert_eq!(
        store.finalize(&b2, false, 20).await.unwrap().counts.changed,
        3
    );

    let accept = review(1, b2, Decision::Accept, &rows[0]);
    store.append_review(&accept).await.unwrap();
    let pinned = store
        .resolve_baseline_pinned(&b2, &[accept.id])
        .await
        .unwrap();
    store
        .append_review(&review(2, b2, Decision::Reject, &rows[1]))
        .await
        .unwrap();
    assert_eq!(pinned.images, images(&[("a", a2), ("b", b1img), ("c", c1)]));
    assert_eq!(pinned.review_ids, [accept.id]);
    assert_eq!(
        store.load_build(&b2).await.unwrap().unwrap().status,
        BuildStatus::Rejected
    );

    let git = fake_git(Some("feature/x"), &["c3", "c1"]);
    let auto = store
        .resolve_baseline(&BaselineSelector::Auto, Some(&git))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(auto.build, b1, "nearest ancestor wins");
    let by_branch = store
        .resolve_baseline(&BaselineSelector::Branch("feature/x".into()), None)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(by_branch.build, b2);
    assert_eq!(store.list_builds().await.unwrap(), [b1, b2]);

    let report = store.fsck().await.unwrap();
    assert!(report.is_ok(), "{:?}", report.errors);
    assert_eq!((report.builds_checked, report.reviews_checked), (2, 2));
    assert_eq!(report.blobs_checked, 6);
    assert!(
        mock.continued_lists.load(Ordering::SeqCst) > 0,
        "pagination never ran"
    );
    assert!(mock.keys().iter().all(|k| k.starts_with("ci/")));
    mock.assert_every_request_was_signed();
}

#[tokio::test]
async fn opening_an_uninitialized_bucket_read_only_writes_nothing() {
    let mock = Arc::new(MockS3::default());
    let endpoint = start(Arc::clone(&mock)).await;
    let backend = || Arc::new(S3ObjectStore::new(config(&endpoint, "")).unwrap());
    assert!(Store::open_existing(backend()).await.unwrap().is_none());
    assert!(mock.keys().is_empty(), "store.json was created");

    Store::open_s3(config(&endpoint, "")).await.unwrap();
    assert_eq!(mock.keys(), ["store.json"]);
    assert!(Store::open_existing(backend()).await.unwrap().is_some());

    let other = Arc::new(S3ObjectStore::new(config(&endpoint, "elsewhere/")).unwrap());
    assert!(
        Store::open_existing(other).await.unwrap().is_none(),
        "prefixes are separate stores"
    );

    mock.insert("bad/store.json", br#"{"schema":1,"format":2}"#);
    let bad = Arc::new(S3ObjectStore::new(config(&endpoint, "bad/")).unwrap());
    assert!(matches!(
        Store::open_existing(bad).await,
        Err(StoreError::UnsupportedFormat(2))
    ));
    mock.assert_every_request_was_signed();
}
