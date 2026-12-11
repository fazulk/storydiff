use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use futures_util::{StreamExt, TryStreamExt, stream};
use serde::Serialize;
use storydiff_core::{BlobId, BuildId, BuildStatus};
use storydiff_store::{Store, StoreError};

use crate::ServerError;
use crate::assets::{APP_CSS, APP_JS, INDEX_HTML, STATIC_DATA_SLOT};
use crate::model::{BuildDetail, RowImages};

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ReportSummary {
    pub build: BuildId,
    pub out_dir: PathBuf,
    pub blobs_copied: usize,
    pub status: BuildStatus,
}

fn report_blob_path(id: &BlobId) -> String {
    format!("assets/blobs/{id}.png")
}

fn io_error(path: PathBuf) -> impl FnOnce(std::io::Error) -> ServerError {
    |source| ServerError::Io { path, source }
}

async fn write(path: PathBuf, contents: impl AsRef<[u8]>) -> Result<(), ServerError> {
    tokio::fs::write(&path, contents)
        .await
        .map_err(io_error(path))
}

/// Writes a self-contained, read-only review page for one build into `out_dir`: the UI, the
/// build's data as `data.json` and as the `data.js` script that `index.html` loads (so the page
/// also works from `file://`), and every image the build shows. Existing files are overwritten.
pub async fn export_static_report(
    store: &Store,
    build_id: &BuildId,
    out_dir: &Path,
) -> Result<ReportSummary, ServerError> {
    let build = store
        .load_build(build_id)
        .await?
        .ok_or(StoreError::BuildNotFound(*build_id))?;
    let blobs: BTreeSet<BlobId> = build
        .rows
        .iter()
        .flat_map(|row| RowImages::of(row).ids())
        .collect();
    let status = build.status;
    let detail = BuildDetail::new(build, report_blob_path);

    let blob_dir = out_dir.join("assets/blobs");
    tokio::fs::create_dir_all(&blob_dir)
        .await
        .map_err(io_error(blob_dir))?;
    stream::iter(&blobs)
        .map(|id| async move {
            let png = store
                .get_blob(id)
                .await?
                .ok_or(ServerError::MissingBlob(*id))?;
            write(out_dir.join(report_blob_path(id)), png).await
        })
        .buffer_unordered(16)
        .try_collect::<()>()
        .await?;

    let json = serde_json::to_string(&detail)?;
    // Escaping `<` keeps the script safe to inline into an HTML page as well.
    let script = format!(
        "window.__STORYDIFF_STATIC_DATA__ = {};\n",
        json.replace('<', "\\u003c")
    );
    let index = INDEX_HTML.replacen(STATIC_DATA_SLOT, r#"<script src="./data.js"></script>"#, 1);
    write(out_dir.join("index.html"), index).await?;
    write(out_dir.join("assets/app.css"), APP_CSS).await?;
    write(out_dir.join("assets/app.js"), APP_JS).await?;
    write(out_dir.join("data.json"), json).await?;
    write(out_dir.join("data.js"), script).await?;

    Ok(ReportSummary {
        build: *build_id,
        out_dir: out_dir.to_owned(),
        blobs_copied: blobs.len(),
        status,
    })
}
