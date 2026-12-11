use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::atomic::{AtomicUsize, Ordering};

use bytes::Bytes;
use storydiff_capture::{Browser, ShootError, Shot, Worker};
use storydiff_core::{
    CaptureError, CapturePhase, CompareConfigHash, DiffRecord, DiffStats, ImageRef, MatchTier,
    NavKind, NavPolicy, PixelHash, Rect, RunDefaults, SCHEMA_VERSION, SnapshotKey, SnapshotResult,
    SnapshotSpec, StoryEntry, Verdict,
};
use storydiff_image::{
    Comparison, RgbaImage, blob_id, compare_png, decode_png, image_ref, pixel_hash,
};
use storydiff_store::{BaselineView, Store};
use url::Url;

use crate::EngineError;

pub(crate) struct Ctx<'a> {
    pub browser: &'a Browser,
    pub base_url: &'a Url,
    pub store: &'a Store,
    pub baseline: Option<&'a BaselineView>,
    pub defaults: &'a RunDefaults,
    pub stability_attempts: u8,
}

enum Fail {
    Snapshot(CaptureError),
    Run(EngineError),
}

impl From<CaptureError> for Fail {
    fn from(err: CaptureError) -> Self {
        Self::Snapshot(err)
    }
}

impl From<ShootError> for Fail {
    fn from(err: ShootError) -> Self {
        match err {
            ShootError::Snapshot(err) => Self::Snapshot(err),
            ShootError::Infra(err) => Self::Run(err.into()),
        }
    }
}

impl<E: Into<EngineError>> From<E> for Fail {
    fn from(err: E) -> Self {
        Self::Run(err.into())
    }
}

struct Capture {
    png: Bytes,
    image: ImageRef,
    masked_pixels: PixelHash,
    ignore_rects: Vec<Rect>,
    truncated: bool,
}

/// A hot capture that could not prove sameness, kept so a matching cold capture can reuse it.
struct HotCompare {
    pixels: PixelHash,
    masked_pixels: PixelHash,
    ignore_rects: Vec<Rect>,
    outcome: Outcome,
}

enum Outcome {
    Same(MatchTier),
    Changed {
        stats: Box<DiffStats>,
        fresh_artifacts: Option<(Vec<u8>, Vec<u8>)>,
        config_hash: CompareConfigHash,
    },
}

impl Ctx<'_> {
    /// Pulls chunks of stories off the shared queue until it is empty.
    pub async fn run_worker(
        &self,
        chunks: &[&[StoryEntry]],
        next: &AtomicUsize,
    ) -> Result<Vec<SnapshotResult>, EngineError> {
        let mut worker = Worker::new(
            self.browser,
            self.base_url.clone(),
            self.defaults.recycle_every,
        );
        let mut rows = Vec::new();
        while let Some(chunk) = chunks.get(next.fetch_add(1, Ordering::Relaxed)) {
            for story in *chunk {
                rows.extend(self.story(&mut worker, story).await?);
            }
        }
        Ok(rows)
    }

    async fn story(
        &self,
        worker: &mut Worker,
        story: &StoryEntry,
    ) -> Result<Vec<SnapshotResult>, EngineError> {
        Ok(match worker.plan_story(story, self.defaults).await {
            Ok(plan) => match plan.skipped {
                Some(reason) => self.story_rows(story, Verdict::Skipped { reason }),
                None => {
                    let mut rows = Vec::with_capacity(plan.specs.len());
                    for spec in &plan.specs {
                        rows.push(self.snapshot(worker, spec).await?);
                    }
                    rows
                }
            },
            Err(ShootError::Snapshot(err)) => self.story_rows(story, Verdict::Errored(err)),
            Err(ShootError::Infra(err)) => return Err(err.into()),
        })
    }

    fn story_rows(&self, story: &StoryEntry, verdict: Verdict) -> Vec<SnapshotResult> {
        let mut rows: Vec<SnapshotResult> = self
            .baseline
            .into_iter()
            .flat_map(|b| b.images.iter())
            .filter(|(key, _)| key.story_id == story.id)
            .map(|(key, _)| row(key.clone(), Some(story), verdict.clone(), self.baseline))
            .collect();
        if rows.is_empty() {
            let key = SnapshotKey {
                story_id: story.id.clone(),
                mode: Default::default(),
                browser: self.defaults.browser,
            };
            rows.push(row(key, Some(story), verdict, None));
        }
        rows
    }

    async fn snapshot(
        &self,
        worker: &mut Worker,
        spec: &SnapshotSpec,
    ) -> Result<SnapshotResult, EngineError> {
        let mut row = row(spec.key(), Some(&spec.story), Verdict::New, self.baseline);
        row.verdict = match self.evaluate(worker, spec, &mut row).await {
            Ok(verdict) => verdict,
            Err(Fail::Snapshot(err)) => Verdict::Errored(err),
            Err(Fail::Run(err)) => return Err(err),
        };
        tracing::debug!(key = %row.key, verdict = ?row.verdict, ms = row.capture_ms, "snapshot");
        Ok(row)
    }

    async fn evaluate(
        &self,
        worker: &mut Worker,
        spec: &SnapshotSpec,
        row: &mut SnapshotResult,
    ) -> Result<Verdict, Fail> {
        let hybrid = self.defaults.nav == NavPolicy::Hybrid && !spec.capture.isolate;
        let mut hot = None;
        if let Some(base) = row.baseline.filter(|_| hybrid) {
            match worker.shoot_hot(spec).await {
                Ok(shot) => {
                    row.capture_ms = row.capture_ms.saturating_add(shot.capture_ms);
                    if blob_id(&shot.png) == base.blob {
                        return Ok(unchanged(
                            row,
                            &shot.ignore_rects,
                            shot.truncated,
                            MatchTier::FileHash,
                        ));
                    }
                    let capture = identify(shot, NavKind::Hot).await?;
                    let outcome = self.compare(&capture, &base, spec, &row.key).await?;
                    // A reused tab proves sameness only by an exact match; anything else,
                    // a tolerated difference included, is confirmed cold.
                    if let Outcome::Same(tier @ (MatchTier::FileHash | MatchTier::PixelHash)) =
                        outcome
                    {
                        return Ok(unchanged(
                            row,
                            &capture.ignore_rects,
                            capture.truncated,
                            tier,
                        ));
                    }
                    hot = Some(HotCompare {
                        pixels: capture.image.pixels,
                        masked_pixels: capture.masked_pixels,
                        ignore_rects: normalized(capture.ignore_rects),
                        outcome,
                    });
                }
                Err(ShootError::Snapshot(err)) => {
                    tracing::debug!(key = %row.key, %err.message, "hot capture failed; confirming cold")
                }
                Err(err @ ShootError::Infra(_)) => return Err(err.into()),
            }
        }

        let baseline = row.baseline;
        let cold = self.confirm_cold(spec, baseline.as_ref(), row).await?;
        let Some(base) = baseline else {
            row.ignore_rects = cold.ignore_rects;
            row.truncated = cold.truncated;
            self.store.put_blob(cold.png).await?;
            row.head = Some(cold.image);
            return Ok(Verdict::New);
        };
        row.hot_mismatch = hot
            .as_ref()
            .is_some_and(|hot| hot.masked_pixels != cold.masked_pixels);
        let outcome = match hot {
            Some(hot)
                if hot.pixels == cold.image.pixels
                    && hot.ignore_rects == normalized(cold.ignore_rects.clone()) =>
            {
                hot.outcome
            }
            _ => self.compare(&cold, &base, spec, &row.key).await?,
        };
        match outcome {
            Outcome::Same(tier) => Ok(unchanged(row, &cold.ignore_rects, cold.truncated, tier)),
            Outcome::Changed {
                stats,
                fresh_artifacts,
                config_hash,
            } => {
                if let Some((mask_png, overlay_png)) = fresh_artifacts {
                    let (mask_png, overlay_png) = (Bytes::from(mask_png), Bytes::from(overlay_png));
                    self.store.put_blob(mask_png.clone()).await?;
                    self.store.put_blob(overlay_png.clone()).await?;
                    let record = DiffRecord {
                        schema: SCHEMA_VERSION,
                        base: base.pixels,
                        head: cold.image.pixels,
                        config_hash,
                        options: spec.diff,
                        stats: (*stats).clone(),
                    };
                    self.store
                        .put_diff_cache(&record, mask_png, overlay_png)
                        .await?;
                }
                self.store.put_blob(cold.png).await?;
                row.ignore_rects = cold.ignore_rects;
                row.truncated = cold.truncated;
                row.head = Some(cold.image);
                Ok(Verdict::Changed(*stats))
            }
        }
    }

    async fn confirm_cold(
        &self,
        spec: &SnapshotSpec,
        base: Option<&ImageRef>,
        row: &mut SnapshotResult,
    ) -> Result<Capture, Fail> {
        let attempts = self.stability_attempts.max(1);
        let mut last: Option<Capture> = None;
        for _ in 0..attempts {
            let cold = identify(self.shoot_cold(spec, row).await?, NavKind::Cold).await?;
            let agrees = base.is_some_and(|base| cold.image.pixels == base.pixels)
                || last
                    .as_ref()
                    .is_some_and(|prev| prev.masked_pixels == cold.masked_pixels);
            if agrees {
                return Ok(cold);
            }
            last = Some(cold);
        }
        row.unstable = attempts > 1;
        Ok(last.expect("at least one attempt ran"))
    }

    async fn shoot_cold(
        &self,
        spec: &SnapshotSpec,
        row: &mut SnapshotResult,
    ) -> Result<Shot, ShootError> {
        let shot = Worker::shoot_cold(
            self.browser,
            self.base_url,
            spec,
            self.browser.options().is_chromatic_ua,
        )
        .await?;
        row.capture_ms = row.capture_ms.saturating_add(shot.capture_ms);
        Ok(shot)
    }

    async fn compare(
        &self,
        head: &Capture,
        base: &ImageRef,
        spec: &SnapshotSpec,
        key: &SnapshotKey,
    ) -> Result<Outcome, Fail> {
        if head.image.blob == base.blob {
            return Ok(Outcome::Same(MatchTier::FileHash));
        }
        if head.image.pixels == base.pixels {
            return Ok(Outcome::Same(MatchTier::PixelHash));
        }
        let mut rects = head.ignore_rects.clone();
        if let Some(base_rects) = self.baseline.and_then(|b| b.ignore_rects.get(key)) {
            rects.extend(base_rects);
        }
        let rects = normalized(rects);
        let opts = spec.diff;
        let config_hash = opts.cache_key(&rects);
        if let Some(cached) = self
            .store
            .get_diff_cache(base.pixels, head.image.pixels, config_hash)
            .await?
        {
            let stats = cached.record.stats;
            return Ok(if opts.tolerates(&stats) {
                Outcome::Same(MatchTier::WithinTolerance)
            } else {
                Outcome::Changed {
                    stats: Box::new(stats),
                    fresh_artifacts: None,
                    config_hash,
                }
            });
        }
        let base_png = self
            .store
            .get_blob(&base.blob)
            .await?
            .ok_or(EngineError::MissingBlob(base.blob))?;
        let head_png = head.png.clone();
        let base_ref = *base;
        let comparison = on_rayon(move || {
            compare_png(
                &head_png,
                &base_ref,
                &rects,
                &opts,
                || Ok(base_png.to_vec()),
            )
        })
        .await?;
        Ok(match comparison {
            Comparison::Unchanged { tier, .. } => Outcome::Same(tier),
            Comparison::Changed {
                stats,
                mask_png,
                overlay_png,
                ..
            } => Outcome::Changed {
                stats: Box::new(stats),
                fresh_artifacts: Some((mask_png, overlay_png)),
                config_hash,
            },
        })
    }
}

fn normalized(mut rects: Vec<Rect>) -> Vec<Rect> {
    rects.sort_by_key(|r| (r.y, r.x, r.height, r.width));
    rects.dedup();
    rects
}

/// A row for `key` carrying its baseline image and that image's ignore rects, if any.
pub(crate) fn row(
    key: SnapshotKey,
    story: Option<&StoryEntry>,
    verdict: Verdict,
    baseline: Option<&BaselineView>,
) -> SnapshotResult {
    SnapshotResult {
        baseline: baseline.and_then(|b| b.images.get(&key)).copied(),
        baseline_ignore_rects: baseline
            .and_then(|b| b.ignore_rects.get(&key))
            .cloned()
            .unwrap_or_default(),
        key,
        title: story.map(|s| s.title.clone()).unwrap_or_default(),
        name: story.map(|s| s.name.clone()).unwrap_or_default(),
        import_path: story.map(|s| s.import_path.clone()).unwrap_or_default(),
        verdict,
        head: None,
        ignore_rects: Vec::new(),
        hot_mismatch: false,
        unstable: false,
        truncated: false,
        capture_ms: 0,
    }
}

/// An unchanged row's head is the baseline image it matched, so nothing new is stored.
fn unchanged(
    row: &mut SnapshotResult,
    rects: &[Rect],
    truncated: bool,
    tier: MatchTier,
) -> Verdict {
    row.head = row.baseline;
    row.ignore_rects = rects.to_vec();
    row.truncated = truncated;
    Verdict::Unchanged { tier }
}

async fn identify(shot: Shot, nav: NavKind) -> Result<Capture, CaptureError> {
    let png = Bytes::from(shot.png);
    let rects = shot.ignore_rects;
    let (image, masked_pixels, ignore_rects) = {
        let png = png.clone();
        on_rayon(move || {
            let img = decode_png(&png)?;
            let image = image_ref(&png, &img);
            let masked_pixels = if rects.is_empty() {
                image.pixels
            } else {
                masked_pixel_hash(img, &rects)
            };
            Ok::<_, storydiff_image::ImageError>((image, masked_pixels, rects))
        })
        .await
        .map_err(|err| CaptureError {
            phase: CapturePhase::Screenshot,
            nav,
            message: format!("undecodable screenshot: {err}"),
        })?
    };
    Ok(Capture {
        png,
        image,
        masked_pixels,
        ignore_rects,
        truncated: shot.truncated,
    })
}

fn masked_pixel_hash(mut img: RgbaImage, rects: &[Rect]) -> PixelHash {
    let stride = img.width as usize * 4;
    for r in rects {
        let x0 = r.x.min(img.width) as usize * 4;
        let x1 = r.x.saturating_add(r.width).min(img.width) as usize * 4;
        for y in r.y.min(img.height)..r.y.saturating_add(r.height).min(img.height) {
            let start = y as usize * stride;
            img.data[start + x0..start + x1].fill(0);
        }
    }
    pixel_hash(&img)
}

pub(crate) async fn on_rayon<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = tokio::sync::oneshot::channel();
    rayon::spawn(move || {
        let _ = tx.send(catch_unwind(AssertUnwindSafe(work)));
    });
    match rx.await.expect("rayon dropped a job") {
        Ok(value) => value,
        Err(panic) => resume_unwind(panic),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn masked_hash_ignores_pixels_inside_rects() {
        let rect = Rect {
            x: 1,
            y: 1,
            width: 2,
            height: 2,
        };
        let a = RgbaImage::filled(4, 4, [10, 20, 30, 255]).unwrap();
        let mut b = a.clone();
        b.data[(4 + 1) * 4] = 99;
        assert_ne!(pixel_hash(&a), pixel_hash(&b));
        assert_eq!(
            masked_pixel_hash(a.clone(), &[rect]),
            masked_pixel_hash(b, &[rect])
        );
        let mut c = a.clone();
        c.data[0] = 99;
        assert_ne!(masked_pixel_hash(a, &[rect]), masked_pixel_hash(c, &[rect]));
    }
}
