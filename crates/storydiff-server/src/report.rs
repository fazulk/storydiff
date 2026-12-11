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

fn refuse_symlink(path: &Path) -> Result<(), ServerError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(ServerError::Io {
            path: path.to_owned(),
            source: std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "refusing to write through a symlink in the report output directory",
            ),
        }),
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(ServerError::Io {
            path: path.to_owned(),
            source,
        }),
    }
}

fn validate_existing_out_dir(out_dir: &Path) -> Result<bool, ServerError> {
    match std::fs::symlink_metadata(out_dir) {
        Ok(meta) if meta.file_type().is_symlink() => Err(ServerError::Io {
            path: out_dir.to_owned(),
            source: std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "refusing to write through a symlinked report output directory",
            ),
        }),
        Ok(meta) if !meta.is_dir() => Err(ServerError::Io {
            path: out_dir.to_owned(),
            source: std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "report output path exists and is not a directory",
            ),
        }),
        Ok(_) => {
            for rel in [
                "index.html",
                "data.json",
                "data.js",
                "assets",
                "assets/blobs",
            ] {
                refuse_symlink(&out_dir.join(rel))?;
            }
            Ok(true)
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(ServerError::Io {
            path: out_dir.to_owned(),
            source,
        }),
    }
}

async fn write(path: PathBuf, contents: impl AsRef<[u8]>) -> Result<(), ServerError> {
    tokio::fs::write(&path, contents)
        .await
        .map_err(io_error(path))
}

/// Writes a self-contained, read-only review page for one build into `out_dir`: the UI, the
/// build's data as `data.json` and as the `data.js` script that `index.html` loads (so the page
/// also works from `file://`), and every image the build shows.
///
/// The report is staged in a fresh sibling directory before being swapped into `out_dir`, so
/// exports never follow preexisting symlinks inside `out_dir`, drop stale blobs automatically, and
/// leave any previous report intact if staging fails.
pub async fn export_static_report(
    store: &Store,
    build_id: &BuildId,
    out_dir: &Path,
) -> Result<ReportSummary, ServerError> {
    if out_dir.file_name().is_none() {
        return Err(ServerError::Io {
            path: out_dir.to_owned(),
            source: std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "report output path must name a directory",
            ),
        });
    }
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

    let _ = validate_existing_out_dir(out_dir)?;
    let parent = out_dir
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    tokio::fs::create_dir_all(parent)
        .await
        .map_err(io_error(parent.to_owned()))?;

    let stage_dir = tempfile::Builder::new()
        .prefix(".storydiff-report-stage-")
        .tempdir_in(parent)
        .map_err(io_error(parent.to_owned()))?;
    let stage = stage_dir.path();
    let blob_dir = stage.join("assets/blobs");
    tokio::fs::create_dir_all(&blob_dir)
        .await
        .map_err(io_error(blob_dir))?;

    stream::iter(&blobs)
        .map(|id| async move {
            let png = store
                .get_blob(id)
                .await?
                .ok_or(ServerError::MissingBlob(*id))?;
            write(stage.join(report_blob_path(id)), png).await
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
    write(stage.join("index.html"), index).await?;
    write(stage.join("assets/app.css"), APP_CSS).await?;
    write(stage.join("assets/app.js"), APP_JS).await?;
    write(stage.join("data.json"), json).await?;
    write(stage.join("data.js"), script).await?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(stage, std::fs::Permissions::from_mode(0o755))
            .map_err(io_error(stage.to_owned()))?;
    }

    let existed = validate_existing_out_dir(out_dir)?;
    let staged_path = stage_dir.keep();
    if existed {
        let backup_holder = tempfile::Builder::new()
            .prefix(".storydiff-report-old-")
            .tempdir_in(parent)
            .map_err(|source| {
                let _ = std::fs::remove_dir_all(&staged_path);
                ServerError::Io {
                    path: parent.to_owned(),
                    source,
                }
            })?;
        let backup = backup_holder.path().join("prev");
        if let Err(source) = tokio::fs::rename(out_dir, &backup).await {
            let _ = tokio::fs::remove_dir_all(&staged_path).await;
            return Err(ServerError::Io {
                path: out_dir.to_owned(),
                source,
            });
        }
        if let Err(source) = tokio::fs::rename(&staged_path, out_dir).await {
            let _ = tokio::fs::rename(&backup, out_dir).await;
            let _ = tokio::fs::remove_dir_all(&staged_path).await;
            return Err(ServerError::Io {
                path: out_dir.to_owned(),
                source,
            });
        }
        // `backup_holder` drops here and removes the previous export directory.
    } else if let Err(source) = tokio::fs::rename(&staged_path, out_dir).await {
        let _ = tokio::fs::remove_dir_all(&staged_path).await;
        return Err(ServerError::Io {
            path: out_dir.to_owned(),
            source,
        });
    }

    Ok(ReportSummary {
        build: *build_id,
        out_dir: out_dir.to_owned(),
        blobs_copied: blobs.len(),
        status,
    })
}
