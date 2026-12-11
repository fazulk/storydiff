use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderValue, Method, StatusCode, Uri, header};
use axum::response::Response;
use tokio::sync::oneshot;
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
///
/// Serves only regular files whose real path stays inside the directory, so a symlink in the
/// build cannot expose files outside it.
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
        let root: Arc<Path> = tokio::fs::canonicalize(dir).await?.into();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let addr = listener.local_addr()?;
        let app = Router::new().fallback(move |method: Method, uri: Uri| {
            let root = Arc::clone(&root);
            async move { serve_file(&root, &method, &uri).await }
        });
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

async fn serve_file(root: &Path, method: &Method, uri: &Uri) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return status(StatusCode::METHOD_NOT_ALLOWED);
    }
    let Some(relative) = request_path(uri.path()) else {
        return status(StatusCode::BAD_REQUEST);
    };
    let Some(file) = contained_file(root, &relative).await else {
        return status(StatusCode::NOT_FOUND);
    };
    let (length, body) = if method == Method::HEAD {
        let Ok(meta) = tokio::fs::metadata(&file).await else {
            return status(StatusCode::NOT_FOUND);
        };
        (meta.len(), Body::empty())
    } else {
        let Ok(bytes) = tokio::fs::read(&file).await else {
            return status(StatusCode::NOT_FOUND);
        };
        (bytes.len() as u64, Body::from(bytes))
    };
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(content_type(&file)),
    );
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(length));
    response
}

fn status(code: StatusCode) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = code;
    response
}

/// The percent-decoded request path as normal components below the root, with a directory
/// request mapped to its `index.html`. `None` for anything that could step outside the root.
fn request_path(raw: &str) -> Option<PathBuf> {
    let decoded = percent_decode(raw)?;
    if decoded.contains(['\0', '\\']) {
        return None;
    }
    let mut path = PathBuf::new();
    for segment in decoded.split('/').filter(|s| !s.is_empty()) {
        let mut components = Path::new(segment).components();
        match (components.next(), components.next()) {
            (Some(Component::Normal(part)), None) => path.push(part),
            _ => return None,
        }
    }
    if decoded.ends_with('/') || path.as_os_str().is_empty() {
        path.push("index.html");
    }
    Some(path)
}

/// The real path of a regular file at `relative`, or its `index.html` when it names a
/// directory, provided it resolves inside `root` after following every symlink.
async fn contained_file(root: &Path, relative: &Path) -> Option<PathBuf> {
    let mut real = tokio::fs::canonicalize(root.join(relative)).await.ok()?;
    if !real.starts_with(root) {
        return None;
    }
    if tokio::fs::metadata(&real).await.ok()?.is_dir() {
        real = tokio::fs::canonicalize(real.join("index.html"))
            .await
            .ok()?;
        if !real.starts_with(root) {
            return None;
        }
    }
    tokio::fs::metadata(&real)
        .await
        .ok()?
        .is_file()
        .then_some(real)
}

fn percent_decode(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = std::str::from_utf8(bytes.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn content_type(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" | "cjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "ico" => "image/x-icon",
        "wasm" => "application/wasm",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn get(server: &StaticServer, path: &str) -> (u16, Option<String>, String) {
        let response = reqwest::get(server.base_url().join(path).unwrap())
            .await
            .unwrap();
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get("content-type")
            .map(|v| v.to_str().unwrap().to_owned());
        (status, content_type, response.text().await.unwrap())
    }

    #[test]
    fn request_paths_stay_below_the_root() {
        let ok = |raw: &str| request_path(raw).map(|p| p.to_string_lossy().into_owned());
        assert_eq!(ok("/").as_deref(), Some("index.html"));
        assert_eq!(ok("/sb/").as_deref(), Some("sb/index.html"));
        assert_eq!(ok("/a%20b.js").as_deref(), Some("a b.js"));
        assert_eq!(ok("//iframe.html").as_deref(), Some("iframe.html"));
        for bad in [
            "/../secret",
            "/a/%2e%2e/b",
            "/a%5cb",
            "/a%00b",
            "/a/./b",
            "/%zz",
            "/%ff",
        ] {
            assert_eq!(ok(bad), None, "{bad}");
        }
    }

    #[test]
    fn content_types_follow_the_extension() {
        assert_eq!(
            content_type(Path::new("iframe.html")),
            "text/html; charset=utf-8"
        );
        assert_eq!(
            content_type(Path::new("x.MJS")),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(content_type(Path::new("f.woff2")), "font/woff2");
        assert_eq!(content_type(Path::new("blob")), "application/octet-stream");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn serves_files_but_not_symlinks_that_escape_the_root() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("sb");
        std::fs::create_dir_all(root.join("assets")).unwrap();
        std::fs::write(root.join("index.html"), "<p>home</p>").unwrap();
        std::fs::write(root.join("assets/app.js"), "run()").unwrap();
        std::fs::write(dir.path().join("secret.txt"), "TOP SECRET").unwrap();
        symlink(dir.path().join("secret.txt"), root.join("leak.txt")).unwrap();
        symlink(dir.path(), root.join("up")).unwrap();
        symlink(root.join("assets/app.js"), root.join("alias.js")).unwrap();

        let server = StaticServer::start(&root).await.unwrap();
        let (code, ty, body) = get(&server, "assets/app.js").await;
        assert_eq!(
            (code, ty.as_deref(), body.as_str()),
            (200, Some("text/javascript; charset=utf-8"), "run()")
        );
        assert_eq!(get(&server, "").await.2, "<p>home</p>");
        assert_eq!(get(&server, "alias.js").await.2, "run()");
        for escape in ["leak.txt", "up/secret.txt", "up/sb/../secret.txt"] {
            let (code, _, body) = get(&server, escape).await;
            assert!(matches!(code, 403 | 404), "{escape}: {code}");
            assert!(!body.contains("TOP SECRET"), "{escape} leaked");
        }
        assert_eq!(get(&server, "missing.js").await.0, 404);
        let head = reqwest::Client::new()
            .head(server.base_url().join("assets/app.js").unwrap())
            .send()
            .await
            .unwrap();
        assert_eq!(head.status().as_u16(), 200);
        assert_eq!(
            head.headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok()),
            Some("5")
        );
        assert!(head.text().await.unwrap().is_empty());
        let post = reqwest::Client::new()
            .post(server.base_url().join("index.html").unwrap())
            .send()
            .await
            .unwrap();
        assert_eq!(post.status().as_u16(), 405);
    }
}
