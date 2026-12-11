//! An S3-compatible create-only object store (AWS S3, Cloudflare R2, MinIO, or any endpoint
//! that honors `If-None-Match: *` on `PUT`), signed with AWS Signature Version 4.

use std::error::Error as _;
use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use chrono::Utc;
use reqwest::{Method, Response, StatusCode};
use ring::{digest, hmac};
use url::Url;

use crate::StoreError;
use crate::object_store::{ObjectStore, PutOutcome, validate_key};

const RETRY_DELAYS: [Duration; 3] = [
    Duration::from_millis(100),
    Duration::from_millis(300),
    Duration::from_millis(700),
];
const DEFAULT_REGION: &str = "us-east-1";

fn config_error(message: impl Into<String>) -> StoreError {
    StoreError::Config(message.into())
}

/// `s3://bucket[/prefix]`, with the prefix normalized to empty or ending in `/`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct S3Uri {
    pub bucket: String,
    pub prefix: String,
}

impl S3Uri {
    pub fn parse(s: &str) -> Result<Self, StoreError> {
        let rest = s
            .strip_prefix("s3://")
            .ok_or_else(|| config_error(format!("{s:?} is not an s3:// URI")))?;
        if rest.contains(['?', '#']) {
            return Err(config_error(format!(
                "{s:?} must not carry a query or fragment"
            )));
        }
        let (bucket, prefix) = rest.split_once('/').unwrap_or((rest, ""));
        let edge_ok = |b: Option<u8>| b.is_some_and(|b| b.is_ascii_alphanumeric());
        let valid_bucket = edge_ok(bucket.bytes().next())
            && edge_ok(bucket.bytes().last())
            && !bucket.contains("..")
            && bucket.bytes().all(|b| {
                b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'_')
            });
        if !valid_bucket {
            return Err(config_error(format!("{s:?} names an invalid bucket")));
        }
        let prefix = prefix.trim_end_matches('/');
        if prefix.is_empty() {
            return Ok(Self {
                bucket: bucket.to_owned(),
                prefix: String::new(),
            });
        }
        validate_key(prefix).map_err(|_| config_error(format!("{s:?} has an invalid prefix")))?;
        Ok(Self {
            bucket: bucket.to_owned(),
            prefix: format!("{prefix}/"),
        })
    }
}

impl fmt::Display for S3Uri {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "s3://{}", self.bucket)?;
        match self.prefix.trim_end_matches('/') {
            "" => Ok(()),
            prefix => write!(f, "/{prefix}"),
        }
    }
}

/// Where and as whom an [`S3ObjectStore`] talks. `Debug` redacts the secret and session token.
#[derive(Clone)]
pub struct S3Config {
    pub bucket: String,
    /// Empty or ending in `/`.
    pub prefix: String,
    pub region: String,
    /// A custom endpoint, addressed path-style as `<endpoint>/<bucket>/<key>`. Without one,
    /// AWS is addressed virtual-hosted-style unless `force_path_style` is set.
    pub endpoint: Option<Url>,
    pub force_path_style: bool,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
}

impl fmt::Debug for S3Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3Config")
            .field("bucket", &self.bucket)
            .field("prefix", &self.prefix)
            .field("region", &self.region)
            .field("endpoint", &self.endpoint.as_ref().map(redacted_url))
            .field("force_path_style", &self.force_path_style)
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &"<redacted>")
            .field(
                "session_token",
                &self.session_token.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

fn redacted_url(url: &Url) -> String {
    let mut out = format!("{}://{}", url.scheme(), url.host_str().unwrap_or_default());
    if let Some(port) = url.port() {
        out.push_str(&format!(":{port}"));
    }
    out.push_str(url.path());
    out
}

impl S3Config {
    /// Reads credentials from `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`, and
    /// `AWS_SESSION_TOKEN`. Overrides win over `STORYDIFF_S3_REGION`, `AWS_REGION`,
    /// `AWS_DEFAULT_REGION` and `STORYDIFF_S3_ENDPOINT`, `AWS_ENDPOINT_URL_S3`,
    /// `AWS_ENDPOINT_URL`. `STORYDIFF_S3_FORCE_PATH_STYLE=1` forces path-style AWS URLs.
    pub fn from_env(
        uri: S3Uri,
        endpoint_override: Option<Url>,
        region_override: Option<String>,
    ) -> Result<Self, StoreError> {
        Self::from_vars(uri, endpoint_override, region_override, |name| {
            std::env::var(name).ok()
        })
    }

    fn from_vars(
        uri: S3Uri,
        endpoint_override: Option<Url>,
        region_override: Option<String>,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, StoreError> {
        let var = |name: &str| lookup(name).filter(|v| !v.trim().is_empty());
        let first = |names: &[&str]| names.iter().find_map(|name| var(name));
        let region = region_override
            .filter(|r| !r.trim().is_empty())
            .or_else(|| first(&["STORYDIFF_S3_REGION", "AWS_REGION", "AWS_DEFAULT_REGION"]))
            .unwrap_or_else(|| DEFAULT_REGION.to_owned());
        let endpoint = match endpoint_override {
            Some(url) => Some(url),
            None => first(&[
                "STORYDIFF_S3_ENDPOINT",
                "AWS_ENDPOINT_URL_S3",
                "AWS_ENDPOINT_URL",
            ])
            .map(|raw| {
                Url::parse(&raw).map_err(|e| config_error(format!("invalid S3 endpoint URL: {e}")))
            })
            .transpose()?,
        };
        if let Some(url) = &endpoint {
            let ok = matches!(url.scheme(), "http" | "https")
                && url.host_str().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.query().is_none()
                && url.fragment().is_none();
            if !ok {
                return Err(config_error(format!(
                    "S3 endpoint {} must be an http(s) URL without credentials, query, or fragment",
                    redacted_url(url)
                )));
            }
        }
        let (Some(access_key_id), Some(secret_access_key)) =
            (var("AWS_ACCESS_KEY_ID"), var("AWS_SECRET_ACCESS_KEY"))
        else {
            return Err(config_error(format!(
                "{uri} needs credentials: set AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY"
            )));
        };
        Ok(Self {
            bucket: uri.bucket,
            prefix: uri.prefix,
            region,
            endpoint,
            force_path_style: var("STORYDIFF_S3_FORCE_PATH_STYLE")
                .is_some_and(|v| matches!(v.as_str(), "1" | "true")),
            access_key_id,
            secret_access_key,
            session_token: var("AWS_SESSION_TOKEN"),
        })
    }
}

/// An S3 bucket (under an optional prefix) as a create-only [`ObjectStore`].
///
/// `put_new` relies on the service rejecting `If-None-Match: *` writes to an existing key. That
/// precondition also makes retries safe: a retried `PUT` whose first attempt landed reports
/// `AlreadyExists`.
#[derive(Debug, Clone)]
pub struct S3ObjectStore {
    config: S3Config,
    client: reqwest::Client,
}

/// A resolved request URL with its SigV4 canonical path and query.
struct Target {
    url: Url,
    host: String,
    path: String,
    query: String,
}

impl S3ObjectStore {
    pub fn new(config: S3Config) -> Result<Self, StoreError> {
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .read_timeout(Duration::from_secs(60))
            .build()
            .map_err(|e| config_error(format!("cannot build the HTTP client: {e}")))?;
        Ok(Self { config, client })
    }

    pub fn config(&self) -> &S3Config {
        &self.config
    }

    /// `key` is relative to the store prefix; `None` addresses the bucket itself.
    fn target(&self, key: Option<&str>, query: &[(&str, &str)]) -> Result<Target, StoreError> {
        let c = &self.config;
        let object = key.map(|key| uri_encode(&format!("{}{key}", c.prefix), false));
        let path_style = |origin: String, base: &str| {
            let mut path = format!("{base}/{}", uri_encode(&c.bucket, true));
            if let Some(object) = &object {
                path = format!("{path}/{object}");
            }
            (origin, path)
        };
        let (origin, path) = match &c.endpoint {
            Some(ep) => {
                let mut origin = format!("{}://{}", ep.scheme(), ep.host_str().unwrap_or_default());
                if let Some(port) = ep.port() {
                    origin = format!("{origin}:{port}");
                }
                path_style(origin, ep.path().trim_end_matches('/'))
            }
            None if c.force_path_style || c.bucket.contains('.') => {
                path_style(format!("https://s3.{}.amazonaws.com", c.region), "")
            }
            None => (
                format!("https://{}.s3.{}.amazonaws.com", c.bucket, c.region),
                format!("/{}", object.unwrap_or_default()),
            ),
        };
        let query = canonical_query(query);
        let raw = if query.is_empty() {
            format!("{origin}{path}")
        } else {
            format!("{origin}{path}?{query}")
        };
        let url =
            Url::parse(&raw).map_err(|e| config_error(format!("invalid S3 URL {raw}: {e}")))?;
        let mut host = url.host_str().unwrap_or_default().to_owned();
        if let Some(port) = url.port() {
            host = format!("{host}:{port}");
        }
        Ok(Target {
            url,
            host,
            path,
            query,
        })
    }

    /// Sends a signed request, retrying network errors and transient statuses. The last
    /// response is returned whatever its status, for the caller to interpret.
    async fn send(
        &self,
        label: &str,
        method: Method,
        target: &Target,
        body: Bytes,
        extra_headers: &[(&str, &str)],
    ) -> Result<Response, StoreError> {
        let payload_hash = hex(digest::digest(&digest::SHA256, &body).as_ref());
        let mut attempt = 0;
        loop {
            let amz_date = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
            let mut headers: Vec<(&str, &str)> = vec![
                ("host", &target.host),
                ("x-amz-content-sha256", &payload_hash),
                ("x-amz-date", &amz_date),
            ];
            if let Some(token) = &self.config.session_token {
                headers.push(("x-amz-security-token", token));
            }
            headers.extend_from_slice(extra_headers);
            let authorization = sign_v4(
                &self.config,
                method.as_str(),
                &target.path,
                &target.query,
                &headers,
                &payload_hash,
                &amz_date,
            );
            let mut request = self
                .client
                .request(method.clone(), target.url.clone())
                .header("authorization", authorization)
                .body(body.clone());
            if method == Method::PUT {
                // Cloudflare R2 rejects 0-byte PUTs with HTTP 411 unless Content-Length is explicit.
                request = request.header("content-length", body.len());
            }
            for (name, value) in headers.iter().filter(|(name, _)| *name != "host") {
                request = request.header(*name, *value);
            }
            let result = request.send().await;
            let transient = match &result {
                Ok(response) => is_transient(response.status()),
                Err(_) => true,
            };
            if !transient || attempt == RETRY_DELAYS.len() {
                return result.map_err(|e| StoreError::Remote {
                    key: label.to_owned(),
                    status: None,
                    message: error_chain(&e),
                });
            }
            tokio::time::sleep(RETRY_DELAYS[attempt]).await;
            attempt += 1;
        }
    }

    async fn send_key(
        &self,
        key: &str,
        method: Method,
        body: Bytes,
        extra_headers: &[(&str, &str)],
    ) -> Result<Response, StoreError> {
        validate_key(key)?;
        let target = self.target(Some(key), &[])?;
        self.send(key, method, &target, body, extra_headers).await
    }
}

/// 409 is S3's answer to a conditional write racing another one; retrying it under
/// `If-None-Match: *` yields 412 once the other write lands.
fn is_transient(status: StatusCode) -> bool {
    status.is_server_error()
        || status == StatusCode::TOO_MANY_REQUESTS
        || status == StatusCode::CONFLICT
}

pub fn error_chain(err: &reqwest::Error) -> String {
    let mut message = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        message = format!("{message}: {cause}");
        source = cause.source();
    }
    message
}

async fn read_body(key: &str, response: Response) -> Result<Bytes, StoreError> {
    let status = response.status().as_u16();
    response.bytes().await.map_err(|e| StoreError::Remote {
        key: key.to_owned(),
        status: Some(status),
        message: error_chain(&e),
    })
}

/// An error for an unexpected status, with S3's `<Code>` and `<Message>` when the body has them.
async fn unexpected(key: &str, response: Response) -> StoreError {
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    let field = |tag| {
        elements_strict(&body, tag)
            .and_then(|v| v.into_iter().next())
            .and_then(unescape)
    };
    let message = match (field("Code"), field("Message")) {
        (Some(code), Some(message)) => format!("{code}: {message}"),
        (Some(code), None) => code,
        _ => status
            .canonical_reason()
            .unwrap_or("unexpected response")
            .to_owned(),
    };
    StoreError::Remote {
        key: key.to_owned(),
        status: Some(status.as_u16()),
        message,
    }
}

fn content_type(key: &str) -> &'static str {
    if key.ends_with(".json") {
        "application/json"
    } else if key.ends_with(".png") {
        "image/png"
    } else {
        "application/octet-stream"
    }
}

#[async_trait]
impl ObjectStore for S3ObjectStore {
    async fn get(&self, key: &str) -> Result<Option<Bytes>, StoreError> {
        let response = self.send_key(key, Method::GET, Bytes::new(), &[]).await?;
        match response.status() {
            StatusCode::OK => read_body(key, response).await.map(Some),
            StatusCode::NOT_FOUND => Ok(None),
            _ => Err(unexpected(key, response).await),
        }
    }

    async fn put_new(&self, key: &str, bytes: Bytes) -> Result<PutOutcome, StoreError> {
        let headers = [("content-type", content_type(key)), ("if-none-match", "*")];
        let response = self.send_key(key, Method::PUT, bytes, &headers).await?;
        match response.status() {
            status if status.is_success() => Ok(PutOutcome::Created),
            StatusCode::PRECONDITION_FAILED => Ok(PutOutcome::AlreadyExists),
            _ => Err(unexpected(key, response).await),
        }
    }

    async fn exists(&self, key: &str) -> Result<bool, StoreError> {
        let response = self.send_key(key, Method::HEAD, Bytes::new(), &[]).await?;
        match response.status() {
            StatusCode::OK => Ok(true),
            StatusCode::NOT_FOUND => Ok(false),
            _ => Err(unexpected(key, response).await),
        }
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        let prefix = prefix.trim_end_matches('/');
        let full = if prefix.is_empty() {
            self.config.prefix.clone()
        } else {
            validate_key(prefix)?;
            format!("{}{prefix}/", self.config.prefix)
        };
        let mut keys = Vec::new();
        let mut token: Option<String> = None;
        let mut seen_tokens = std::collections::HashSet::new();
        loop {
            let mut query = vec![("list-type", "2"), ("prefix", full.as_str())];
            if let Some(token) = &token {
                query.push(("continuation-token", token));
            }
            let target = self.target(None, &query)?;
            let response = self
                .send(prefix, Method::GET, &target, Bytes::new(), &[])
                .await?;
            if response.status() != StatusCode::OK {
                return Err(unexpected(prefix, response).await);
            }
            let xml = read_body(prefix, response).await?;
            let page = std::str::from_utf8(&xml)
                .ok()
                .and_then(parse_list_page)
                .ok_or_else(|| StoreError::Remote {
                    key: prefix.to_owned(),
                    status: Some(200),
                    message: "malformed ListObjectsV2 response".into(),
                })?;
            keys.extend(
                page.keys
                    .into_iter()
                    .filter_map(|key| key.strip_prefix(&self.config.prefix).map(str::to_owned))
                    .filter(|key| validate_key(key).is_ok()),
            );
            match page.next {
                Some(next) => {
                    if !seen_tokens.insert(next.clone()) {
                        return Err(StoreError::Remote {
                            key: prefix.to_owned(),
                            status: Some(200),
                            message: "repeated ListObjectsV2 continuation token".into(),
                        });
                    }
                    token = Some(next);
                }
                None => break,
            }
        }
        keys.sort_unstable();
        Ok(keys)
    }
}

struct ListPage {
    keys: Vec<String>,
    /// The continuation token, present only when the listing is truncated.
    next: Option<String>,
}

fn parse_list_page(xml: &str) -> Option<ListPage> {
    let start = xml.find("<ListBucketResult")?;
    let end = xml.rfind("</ListBucketResult>")?;
    if end <= start {
        return None;
    }
    let body = &xml[start..end];
    let raw_keys = elements_strict(body, "Key")?;
    let keys = raw_keys
        .into_iter()
        .map(unescape)
        .collect::<Option<Vec<_>>>()?;
    let contents = elements_strict(body, "Contents")?;
    if contents.len() != keys.len() {
        return None;
    }
    let key_counts = elements_strict(body, "KeyCount")?;
    if let Some(raw_count) = key_counts.first() {
        let count: usize = raw_count.trim().parse().ok()?;
        if count != keys.len() {
            return None;
        }
    }
    let truncated = elements_strict(body, "IsTruncated")?;
    let next = match truncated.first()?.trim() {
        "true" => {
            let tokens = elements_strict(body, "NextContinuationToken")?;
            let token = unescape(tokens.first()?)?;
            if token.is_empty() {
                return None;
            }
            Some(token)
        }
        "false" => None,
        _ => return None,
    };
    Some(ListPage { keys, next })
}

/// The raw text of every `<tag>…</tag>` element, in document order.
/// Returns `None` if an opening `<tag>` has no matching closing `</tag>`.
fn elements_strict<'a>(xml: &'a str, tag: &str) -> Option<Vec<&'a str>> {
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    let mut rest = xml;
    let mut out = Vec::new();
    while let Some(pos) = rest.find(&open) {
        let start = pos + open.len();
        let len = rest[start..].find(&close)?;
        out.push(&rest[start..start + len]);
        rest = &rest[start + len + close.len()..];
    }
    Some(out)
}

/// Decodes XML's predefined and numeric character references; `None` on a malformed one.
fn unescape(text: &str) -> Option<String> {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let semi = amp + rest[amp..].find(';')?;
        out.push(match &rest[amp + 1..semi] {
            "amp" => '&',
            "lt" => '<',
            "gt" => '>',
            "quot" => '"',
            "apos" => '\'',
            entity => {
                let number = entity.strip_prefix('#')?;
                let code = match number.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok()?,
                    None => number.parse().ok()?,
                };
                char::from_u32(code)?
            }
        });
        rest = &rest[semi + 1..];
    }
    out.push_str(rest);
    Some(out)
}

/// Percent-encodes everything outside RFC 3986's unreserved set, keeping `/` when asked.
fn uri_encode(s: &str, encode_slash: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric()
            || matches!(b, b'-' | b'_' | b'.' | b'~')
            || (b == b'/' && !encode_slash)
        {
            out.push(char::from(b));
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// `k=v` pairs, each side encoded, sorted by encoded key then value, joined by `&`.
fn canonical_query(pairs: &[(&str, &str)]) -> String {
    let mut encoded: Vec<(String, String)> = pairs
        .iter()
        .map(|(k, v)| (uri_encode(k, true), uri_encode(v, true)))
        .collect();
    encoded.sort();
    encoded
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join("&")
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn hmac_sha256(key: &[u8], data: &str) -> hmac::Tag {
    hmac::sign(&hmac::Key::new(hmac::HMAC_SHA256, key), data.as_bytes())
}

struct CanonicalRequest {
    text: String,
    signed_headers: String,
}

/// SigV4's canonical request. `path` and `query` are already canonical; every header in
/// `headers` (lowercase names) is signed.
fn canonical_request(
    method: &str,
    path: &str,
    query: &str,
    headers: &[(&str, &str)],
    payload_hash: &str,
) -> CanonicalRequest {
    let mut headers: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.trim())).collect();
    headers.sort_unstable();
    let canonical_headers: String = headers.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let signed_headers = headers
        .iter()
        .map(|(k, _)| *k)
        .collect::<Vec<_>>()
        .join(";");
    CanonicalRequest {
        text: format!(
            "{method}\n{path}\n{query}\n{canonical_headers}\n{signed_headers}\n{payload_hash}"
        ),
        signed_headers,
    }
}

fn credential_scope(region: &str, amz_date: &str) -> String {
    format!("{}/{region}/s3/aws4_request", &amz_date[..8])
}

fn string_to_sign(region: &str, amz_date: &str, canonical_request: &str) -> String {
    format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{}\n{}",
        credential_scope(region, amz_date),
        hex(digest::digest(&digest::SHA256, canonical_request.as_bytes()).as_ref())
    )
}

/// The `Authorization` header value of AWS Signature Version 4 for service `s3`.
fn sign_v4(
    config: &S3Config,
    method: &str,
    path: &str,
    query: &str,
    headers: &[(&str, &str)],
    payload_hash: &str,
    amz_date: &str,
) -> String {
    let canonical = canonical_request(method, path, query, headers, payload_hash);
    let region = config.region.as_str();
    let mut key = hmac_sha256(
        format!("AWS4{}", config.secret_access_key).as_bytes(),
        &amz_date[..8],
    );
    for part in [region, "s3", "aws4_request"] {
        key = hmac_sha256(key.as_ref(), part);
    }
    let to_sign = string_to_sign(region, amz_date, &canonical.text);
    format!(
        "AWS4-HMAC-SHA256 Credential={}/{}, SignedHeaders={}, Signature={}",
        config.access_key_id,
        credential_scope(region, amz_date),
        canonical.signed_headers,
        hex(hmac_sha256(key.as_ref(), &to_sign).as_ref())
    )
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;

    const DATE: &str = "20130524T000000Z";
    const EMPTY_SHA: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const HOST: &str = "examplebucket.s3.amazonaws.com";

    fn example_config() -> S3Config {
        S3Config {
            bucket: "examplebucket".into(),
            prefix: String::new(),
            region: "us-east-1".into(),
            endpoint: None,
            force_path_style: false,
            access_key_id: "AKIAIOSFODNN7EXAMPLE".into(),
            secret_access_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
            session_token: None,
        }
    }

    fn signature(authorization: &str) -> &str {
        authorization.rsplit("Signature=").next().unwrap()
    }

    // The four examples of AWS's "Signature Calculations for the Authorization Header" guide.
    #[test]
    fn get_object_matches_the_aws_reference() {
        let headers = [
            ("host", HOST),
            ("range", "bytes=0-9"),
            ("x-amz-content-sha256", EMPTY_SHA),
            ("x-amz-date", DATE),
        ];
        let canonical = canonical_request("GET", "/test.txt", "", &headers, EMPTY_SHA);
        assert_eq!(
            canonical.text,
            format!(
                "GET\n/test.txt\n\nhost:{HOST}\nrange:bytes=0-9\nx-amz-content-sha256:{EMPTY_SHA}\n\
                 x-amz-date:{DATE}\n\nhost;range;x-amz-content-sha256;x-amz-date\n{EMPTY_SHA}"
            )
        );
        assert_eq!(
            string_to_sign("us-east-1", DATE, &canonical.text),
            "AWS4-HMAC-SHA256\n20130524T000000Z\n20130524/us-east-1/s3/aws4_request\n\
             7344ae5b7ee6c3e7e6b0fe0640412a37625d1fbfff95c48bbb2dc43964946972"
        );
        assert_eq!(
            sign_v4(
                &example_config(),
                "GET",
                "/test.txt",
                "",
                &headers,
                EMPTY_SHA,
                DATE
            ),
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request, \
             SignedHeaders=host;range;x-amz-content-sha256;x-amz-date, \
             Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
    }

    #[test]
    fn put_object_matches_the_aws_reference() {
        let payload = "44ce7dd67c959e0d3524ffac1771dfbba87d2b6b4b4e99e42034a8b803f8b072";
        assert_eq!(
            hex(digest::digest(&digest::SHA256, b"Welcome to Amazon S3.").as_ref()),
            payload
        );
        let headers = [
            ("date", "Fri, 24 May 2013 00:00:00 GMT"),
            ("host", HOST),
            ("x-amz-date", DATE),
            ("x-amz-storage-class", "REDUCED_REDUNDANCY"),
            ("x-amz-content-sha256", payload),
        ];
        let path = format!("/{}", uri_encode("test$file.text", false));
        assert_eq!(path, "/test%24file.text");
        let signed = sign_v4(&example_config(), "PUT", &path, "", &headers, payload, DATE);
        assert_eq!(
            signature(&signed),
            "98ad721746da40c64f1a55b78f14c238d841ea1380cd77a1b5971af0ece108bd"
        );
    }

    #[test]
    fn bucket_queries_match_the_aws_reference() {
        let headers = [
            ("host", HOST),
            ("x-amz-content-sha256", EMPTY_SHA),
            ("x-amz-date", DATE),
        ];
        let config = example_config();
        let lifecycle = canonical_query(&[("lifecycle", "")]);
        let signed = sign_v4(&config, "GET", "/", &lifecycle, &headers, EMPTY_SHA, DATE);
        assert_eq!(
            signature(&signed),
            "fea454ca298b7da1c68078a5d1bdbfbbe0d65c699e0f91ac7a200a0136783543"
        );
        let list = canonical_query(&[("prefix", "J"), ("max-keys", "2")]);
        assert_eq!(list, "max-keys=2&prefix=J", "sorted by key");
        let signed = sign_v4(&config, "GET", "/", &list, &headers, EMPTY_SHA, DATE);
        assert_eq!(
            signature(&signed),
            "34b48302e7b5fa45bde8084f4b7868a86f0a534bc59db6670ed5711ef69dc6f7"
        );
    }

    // Reference signatures for these two come from an independent Python SigV4 implementation
    // that reproduces the four AWS examples above.
    const TOKEN: &str = "FQoGZXIvYXdzEXAMPLE/token+==";

    #[test]
    fn create_only_put_signs_if_none_match_and_the_session_token() {
        let body = br#"{"format":1}"#;
        let payload = hex(digest::digest(&digest::SHA256, body).as_ref());
        let headers = [
            ("host", "localhost:9000"),
            ("x-amz-content-sha256", payload.as_str()),
            ("x-amz-date", DATE),
            ("x-amz-security-token", TOKEN),
            ("if-none-match", "*"),
        ];
        let signed = sign_v4(
            &example_config(),
            "PUT",
            "/examplebucket/ci/store.json",
            "",
            &headers,
            &payload,
            DATE,
        );
        let canonical = canonical_request(
            "PUT",
            "/examplebucket/ci/store.json",
            "",
            &headers,
            &payload,
        );
        assert!(canonical.text.contains("\nif-none-match:*\n"));
        assert!(signed.contains(
            "SignedHeaders=host;if-none-match;x-amz-content-sha256;x-amz-date;x-amz-security-token,"
        ));
        assert_eq!(
            signature(&signed),
            "9affc56fb167970072ca52d93adf55a3e016cf6b397143a9d886177e6525f551"
        );
    }

    #[test]
    fn list_with_continuation_token_encodes_reserved_characters() {
        let token = "1ueGcxLPRx1Tr/XYExHnhbYLgveDs2J/wm36Hy4vbOwM=";
        let query = canonical_query(&[
            ("list-type", "2"),
            ("prefix", "ci/builds/"),
            ("continuation-token", token),
        ]);
        assert_eq!(
            query,
            "continuation-token=1ueGcxLPRx1Tr%2FXYExHnhbYLgveDs2J%2Fwm36Hy4vbOwM%3D\
             &list-type=2&prefix=ci%2Fbuilds%2F"
        );
        let headers = [
            ("host", "localhost:9000"),
            ("x-amz-content-sha256", EMPTY_SHA),
            ("x-amz-date", DATE),
            ("x-amz-security-token", TOKEN),
        ];
        let signed = sign_v4(
            &example_config(),
            "GET",
            "/examplebucket",
            &query,
            &headers,
            EMPTY_SHA,
            DATE,
        );
        assert_eq!(
            signature(&signed),
            "c4459f10a0b8754f7b9d8e7ba34cec57bc0eba4cfe4226381afbe5221904a9ae"
        );
    }

    #[test]
    fn uri_encoding_keeps_only_unreserved_characters() {
        assert_eq!(uri_encode("a b/c~d_e-f.g", false), "a%20b/c~d_e-f.g");
        assert_eq!(uri_encode("a/b+c=é", true), "a%2Fb%2Bc%3D%C3%A9");
    }

    #[test]
    fn targets_follow_the_addressing_style() {
        let mut config = example_config();
        config.prefix = "ci/".into();
        let store = S3ObjectStore::new(config.clone()).unwrap();
        let t = store.target(Some("a b.json"), &[]).unwrap();
        assert_eq!(
            t.url.as_str(),
            "https://examplebucket.s3.us-east-1.amazonaws.com/ci/a%20b.json"
        );
        assert_eq!(
            (t.host.as_str(), t.path.as_str()),
            ("examplebucket.s3.us-east-1.amazonaws.com", "/ci/a%20b.json")
        );

        config.force_path_style = true;
        let store = S3ObjectStore::new(config.clone()).unwrap();
        let t = store.target(None, &[("prefix", "ci/")]).unwrap();
        assert_eq!(
            t.url.as_str(),
            "https://s3.us-east-1.amazonaws.com/examplebucket?prefix=ci%2F"
        );

        config.endpoint = Some(Url::parse("http://127.0.0.1:9000/base/").unwrap());
        let store = S3ObjectStore::new(config).unwrap();
        let t = store.target(Some("x/y.png"), &[]).unwrap();
        assert_eq!(
            t.url.as_str(),
            "http://127.0.0.1:9000/base/examplebucket/ci/x/y.png"
        );
        assert_eq!(t.host, "127.0.0.1:9000");
    }

    #[test]
    fn unescape_decodes_predefined_and_numeric_references() {
        assert_eq!(
            unescape("a&amp;b&lt;c&gt;d&quot;e&apos;f&#65;&#x42;&#X43;").as_deref(),
            Some("a&b<c>d\"e'fABC")
        );
        assert_eq!(unescape("plain").as_deref(), Some("plain"));
        for bad in ["&bogus;", "&amp", "&#xZZ;", "&#1114112;"] {
            assert_eq!(unescape(bad), None, "{bad}");
        }
    }

    #[test]
    fn list_pages_parse_keys_and_continuation() {
        let xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<ListBucketResult xmlns="http://s3.amazonaws.com/doc/2006-03-01/"><Name>b</Name><Prefix>p/</Prefix>
<ContinuationToken>old</ContinuationToken><KeyCount>2</KeyCount><IsTruncated>true</IsTruncated>
<Contents><Key>p/a&amp;b</Key><Size>1</Size></Contents><Contents><Key>p/c</Key></Contents>
<NextContinuationToken>n&amp;1</NextContinuationToken></ListBucketResult>"#;
        let page = parse_list_page(xml).unwrap();
        assert_eq!(page.keys, ["p/a&b", "p/c"]);
        assert_eq!(page.next.as_deref(), Some("n&1"));

        let last = "<ListBucketResult><IsTruncated>false</IsTruncated></ListBucketResult>";
        let page = parse_list_page(last).unwrap();
        assert!(page.keys.is_empty() && page.next.is_none());
        let broken = "<ListBucketResult><IsTruncated>true</IsTruncated></ListBucketResult>";
        assert!(
            parse_list_page(broken).is_none(),
            "truncated without a token"
        );
        let unclosed_key = "<ListBucketResult><IsTruncated>false</IsTruncated><Contents><Key>p/a</Contents></ListBucketResult>";
        assert!(
            parse_list_page(unclosed_key).is_none(),
            "unclosed Key must be rejected"
        );
        let bad_count = "<ListBucketResult><KeyCount>2</KeyCount><IsTruncated>false</IsTruncated><Contents><Key>p/a</Key></Contents></ListBucketResult>";
        assert!(
            parse_list_page(bad_count).is_none(),
            "mismatched KeyCount must be rejected"
        );
        assert!(parse_list_page("<html>oops</html>").is_none());
    }

    #[test]
    fn s3_uri_parses_bucket_and_normalizes_prefix() {
        let ok = |s: &str| S3Uri::parse(s).unwrap();
        assert_eq!(
            ok("s3://bucket"),
            S3Uri {
                bucket: "bucket".into(),
                prefix: String::new()
            }
        );
        assert_eq!(ok("s3://bucket/").prefix, "");
        assert_eq!(ok("s3://my.bucket-1/team/ci/").prefix, "team/ci/");
        assert_eq!(ok("s3://b/a/b").to_string(), "s3://b/a/b");
        assert_eq!(ok("s3://b/").to_string(), "s3://b");
        for bad in [
            "s3://",
            "s3:///prefix",
            "s3://Bucket",
            "s3://b..c",
            "s3://-b",
            "s3://b/../x",
            "s3://b/a//c",
            "s3://b/.tmp/x",
            "s3://b/x?versionId=1",
            "s3://b#frag",
            "s3://b/a\\c",
            "gs://b",
        ] {
            assert!(
                matches!(S3Uri::parse(bad), Err(StoreError::Config(_))),
                "accepted {bad:?}"
            );
        }
    }

    fn vars(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect();
        move |name| map.get(name).cloned()
    }

    #[test]
    fn config_reads_credentials_region_and_endpoint() {
        let uri = S3Uri::parse("s3://bucket/ci").unwrap();
        let creds = [
            ("AWS_ACCESS_KEY_ID", "AKID"),
            ("AWS_SECRET_ACCESS_KEY", "SECRET"),
        ];
        let config = S3Config::from_vars(uri.clone(), None, None, vars(&creds)).unwrap();
        assert_eq!(config.region, "us-east-1");
        assert_eq!(config.endpoint, None);
        assert_eq!(config.session_token, None);
        assert_eq!(
            (config.bucket.as_str(), config.prefix.as_str()),
            ("bucket", "ci/")
        );

        let all = [
            creds[0],
            creds[1],
            ("AWS_SESSION_TOKEN", "TOKEN"),
            ("AWS_REGION", "eu-west-1"),
            ("STORYDIFF_S3_REGION", "auto"),
            (
                "AWS_ENDPOINT_URL",
                "https://example.r2.cloudflarestorage.com",
            ),
            ("STORYDIFF_S3_FORCE_PATH_STYLE", "true"),
        ];
        let config = S3Config::from_vars(uri.clone(), None, None, vars(&all)).unwrap();
        assert_eq!(config.region, "auto");
        assert_eq!(
            config.endpoint.as_ref().map(Url::as_str),
            Some("https://example.r2.cloudflarestorage.com/")
        );
        assert!(config.force_path_style);
        assert_eq!(config.session_token.as_deref(), Some("TOKEN"));

        let endpoint = Url::parse("http://localhost:9000").unwrap();
        let config = S3Config::from_vars(
            uri.clone(),
            Some(endpoint.clone()),
            Some("local".into()),
            vars(&all),
        )
        .unwrap();
        assert_eq!(
            (config.endpoint, config.region.as_str()),
            (Some(endpoint), "local")
        );

        for env in [
            &[("AWS_ACCESS_KEY_ID", "AKID")][..],
            &[("AWS_SECRET_ACCESS_KEY", "SECRET")][..],
            &[
                ("AWS_ACCESS_KEY_ID", ""),
                ("AWS_SECRET_ACCESS_KEY", "SECRET"),
            ][..],
            &[creds[0], creds[1], ("STORYDIFF_S3_ENDPOINT", "ftp://host")][..],
            &[creds[0], creds[1], ("STORYDIFF_S3_ENDPOINT", "not a url")][..],
        ] {
            assert!(
                matches!(
                    S3Config::from_vars(uri.clone(), None, None, vars(env)),
                    Err(StoreError::Config(_))
                ),
                "{env:?}"
            );
        }
    }

    #[test]
    fn debug_redacts_secrets() {
        let mut config = example_config();
        config.session_token = Some("SESSION-TOKEN-VALUE".into());
        let debug = format!("{config:?}");
        assert!(debug.contains("AKIAIOSFODNN7EXAMPLE"));
        assert!(!debug.contains(&config.secret_access_key));
        assert!(!debug.contains("SESSION-TOKEN-VALUE"));
        let store = S3ObjectStore::new(config).unwrap();
        let debug = format!("{store:?}");
        assert!(!debug.contains("wJalrXUtnFEMI") && !debug.contains("SESSION-TOKEN-VALUE"));
    }
}
