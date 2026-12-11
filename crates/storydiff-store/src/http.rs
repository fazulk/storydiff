use std::collections::HashSet;
use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use reqwest::{Client, Method, Response, StatusCode, redirect};
use serde::Deserialize;
use url::Url;

use crate::StoreError;
use crate::object_store::{ObjectStore, PutOutcome, validate_key};
use crate::s3::error_chain;

const RETRY_DELAYS: [Duration; 3] = [
    Duration::from_millis(200),
    Duration::from_millis(800),
    Duration::from_millis(2000),
];
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// Configuration for [`HttpObjectStore`] (used by Storydiff Cloud's `/api/store` ingest API).
#[derive(Clone)]
pub struct HttpConfig {
    pub base: Url,
    pub token: Option<String>,
}

impl fmt::Debug for HttpConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpConfig")
            .field("base", &self.base.as_str())
            .field("token", &self.token.as_ref().map(|_| "<redacted>"))
            .finish()
    }
}

impl HttpConfig {
    pub fn from_env(base: Url, token: Option<String>) -> Result<Self, StoreError> {
        validate_http_base(&base)?;
        let token = token
            .or_else(|| std::env::var("STORYDIFF_STORE_TOKEN").ok())
            .or_else(|| std::env::var("STORYDIFF_PROJECT_TOKEN").ok())
            .map(|t| t.trim().to_owned())
            .filter(|t| !t.is_empty());
        Ok(Self { base, token })
    }
}

pub(crate) fn validate_http_base(url: &Url) -> Result<(), StoreError> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(StoreError::Config(format!(
            "HTTP store URL must use https:// (or http:// for loopback), got {:?}",
            url.scheme()
        )));
    }
    let Some(host) = url.host() else {
        return Err(StoreError::Config(
            "HTTP store URL is missing a host".into(),
        ));
    };
    if url.scheme() == "http" {
        let is_loopback = match host {
            url::Host::Domain(d) => d.eq_ignore_ascii_case("localhost"),
            url::Host::Ipv4(ip) => ip.is_loopback(),
            url::Host::Ipv6(ip) => ip.is_loopback(),
        };
        if !is_loopback {
            return Err(StoreError::Config(format!(
                "remote HTTP store requires https:// to protect bearer tokens (http:// is only allowed for loopback hosts, got {host})"
            )));
        }
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(StoreError::Config(
            "HTTP store URL must not include embedded credentials".into(),
        ));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(StoreError::Config(
            "HTTP store URL must not include a query string or fragment".into(),
        ));
    }
    Ok(())
}

/// An append-only store served over HTTPS (`GET/HEAD/PUT /objects/<key>`, `GET /list?prefix=...`),
/// authenticating with a scoped bearer project token (`Authorization: Bearer <token>`).
#[derive(Debug, Clone)]
pub struct HttpObjectStore {
    client: Client,
    config: HttpConfig,
}

impl HttpObjectStore {
    pub fn new(config: HttpConfig) -> Result<Self, StoreError> {
        validate_http_base(&config.base)?;
        let client = Client::builder()
            .redirect(redirect::Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|e| StoreError::Config(format!("failed to build HTTP store client: {e}")))?;
        Ok(Self { client, config })
    }

    fn object_url(&self, key: &str) -> Result<Url, StoreError> {
        validate_key(key)?;
        let mut url = self.config.base.clone();
        {
            let mut segs = url
                .path_segments_mut()
                .map_err(|()| StoreError::Config("HTTP store URL cannot be a base".into()))?;
            segs.pop_if_empty();
            segs.push("objects");
            for seg in key.split('/') {
                segs.push(seg);
            }
        }
        Ok(url)
    }

    fn list_url(&self, prefix: &str, cursor: Option<&str>) -> Result<Url, StoreError> {
        if !prefix.is_empty() {
            validate_key(prefix.trim_end_matches('/'))?;
        }
        let mut url = self.config.base.clone();
        {
            let mut segs = url
                .path_segments_mut()
                .map_err(|()| StoreError::Config("HTTP store URL cannot be a base".into()))?;
            segs.pop_if_empty();
            segs.push("list");
        }
        {
            let mut pairs = url.query_pairs_mut();
            pairs.append_pair("prefix", prefix);
            if let Some(c) = cursor {
                pairs.append_pair("cursor", c);
            }
        }
        Ok(url)
    }

    async fn send(
        &self,
        label: &str,
        method: Method,
        url: Url,
        body: Bytes,
        extra_headers: &[(&str, &str)],
    ) -> Result<Response, StoreError> {
        let mut attempt = 0;
        loop {
            let mut req = self.client.request(method.clone(), url.clone());
            if let Some(token) = &self.config.token {
                req = req.header("authorization", format!("Bearer {token}"));
            }
            for (name, value) in extra_headers {
                req = req.header(*name, *value);
            }
            if method == Method::PUT {
                req = req.header("content-length", body.len()).body(body.clone());
            }
            let result = req.send().await;
            let transient = match &result {
                Ok(resp) => {
                    resp.status().is_server_error()
                        || resp.status() == StatusCode::TOO_MANY_REQUESTS
                }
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
}

async fn remote_error(key: &str, response: Response) -> StoreError {
    let status = response.status();
    let body = response.text().await.unwrap_or_default();
    let trimmed = body.trim();
    let message = if trimmed.is_empty() {
        status
            .canonical_reason()
            .unwrap_or("request failed")
            .to_owned()
    } else {
        let mut limit = trimmed.len().min(240);
        while !trimmed.is_char_boundary(limit) {
            limit -= 1;
        }
        trimmed[..limit].to_owned()
    };
    StoreError::Remote {
        key: key.to_owned(),
        status: Some(status.as_u16()),
        message,
    }
}

#[derive(Deserialize)]
struct ListPage {
    keys: Vec<String>,
    #[serde(default)]
    next_cursor: Option<String>,
}

#[async_trait]
impl ObjectStore for HttpObjectStore {
    async fn get(&self, key: &str) -> Result<Option<Bytes>, StoreError> {
        let url = self.object_url(key)?;
        let resp = self.send(key, Method::GET, url, Bytes::new(), &[]).await?;
        match resp.status() {
            StatusCode::OK => resp
                .bytes()
                .await
                .map(Some)
                .map_err(|e| StoreError::Remote {
                    key: key.to_owned(),
                    status: Some(200),
                    message: error_chain(&e),
                }),
            StatusCode::NOT_FOUND => Ok(None),
            _ => Err(remote_error(key, resp).await),
        }
    }

    async fn put_new(&self, key: &str, bytes: Bytes) -> Result<PutOutcome, StoreError> {
        let url = self.object_url(key)?;
        let resp = self
            .send(key, Method::PUT, url, bytes, &[("if-none-match", "*")])
            .await?;
        match resp.status() {
            StatusCode::OK | StatusCode::CREATED | StatusCode::NO_CONTENT => {
                Ok(PutOutcome::Created)
            }
            StatusCode::PRECONDITION_FAILED => Ok(PutOutcome::AlreadyExists),
            _ => Err(remote_error(key, resp).await),
        }
    }

    async fn exists(&self, key: &str) -> Result<bool, StoreError> {
        let url = self.object_url(key)?;
        let resp = self.send(key, Method::HEAD, url, Bytes::new(), &[]).await?;
        match resp.status() {
            StatusCode::OK => Ok(true),
            StatusCode::NOT_FOUND => Ok(false),
            _ => Err(remote_error(key, resp).await),
        }
    }

    async fn list(&self, prefix: &str) -> Result<Vec<String>, StoreError> {
        let mut keys = Vec::new();
        let mut cursor: Option<String> = None;
        let mut seen = HashSet::new();
        loop {
            let url = self.list_url(prefix, cursor.as_deref())?;
            let resp = self
                .send(prefix, Method::GET, url, Bytes::new(), &[])
                .await?;
            if resp.status() != StatusCode::OK {
                return Err(remote_error(prefix, resp).await);
            }
            let page: ListPage = resp.json().await.map_err(|e| StoreError::Remote {
                key: prefix.to_owned(),
                status: Some(200),
                message: format!("invalid list response JSON: {e}"),
            })?;
            keys.extend(page.keys.into_iter().filter(|k| validate_key(k).is_ok()));
            match page.next_cursor.filter(|c| !c.is_empty()) {
                Some(next) => {
                    if !seen.insert(next.clone()) {
                        return Err(StoreError::Remote {
                            key: prefix.to_owned(),
                            status: Some(200),
                            message: "repeated HTTP store list cursor".into(),
                        });
                    }
                    cursor = Some(next);
                }
                None => break,
            }
        }
        keys.sort_unstable();
        Ok(keys)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_http_base_and_redacts_token_in_debug() {
        let ok = Url::parse("https://storydiff.example.com/api/store").unwrap();
        let cfg = HttpConfig {
            base: ok,
            token: Some("sd_proj_secret".into()),
        };
        let dbg = format!("{cfg:?}");
        assert!(!dbg.contains("sd_proj_secret"), "{dbg}");
        assert!(dbg.contains("<redacted>"), "{dbg}");

        for bad in [
            "ftp://example.com/store",
            "https://user:pass@example.com/store",
            "https://example.com/store?a=1",
            "https://example.com/store#frag",
        ] {
            let url = Url::parse(bad).unwrap();
            assert!(validate_http_base(&url).is_err(), "accepted {bad}");
        }
    }
}
