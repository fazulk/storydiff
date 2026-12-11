use std::collections::{BTreeMap, BTreeSet};

use storydiff_core::{
    BuildHeader, BuildId, BuildSummary, DiffRecord, ReviewEvent, ShardResult, StoreMeta, Verdict,
    compute_summary, duplicate_snapshot_keys,
};

use crate::StoreError;
use crate::repository::{
    DIFF_MASK, DIFF_OVERLAY, DIFF_RESULT, HEADER, STORE_META_KEY, SUMMARY, Store, blob_id_of,
    check_meta, diff_dir, parse_json, review_key, shard_file,
};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FsckReport {
    pub builds_checked: usize,
    pub blobs_checked: usize,
    pub reviews_checked: usize,
    pub errors: Vec<String>,
}

impl FsckReport {
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }
}

#[derive(Default)]
struct BuildFiles {
    header: Option<BuildHeader>,
    shards: Vec<(String, ShardResult)>,
    finalized: bool,
}

impl Store {
    /// Parses every document and checks that every blob is intact and every reference resolves.
    /// Orphan blobs and builds that never finished are not errors.
    pub async fn fsck(&self) -> Result<FsckReport, StoreError> {
        let mut report = FsckReport::default();
        let errors = &mut report.errors;

        match self.get_json::<StoreMeta>(STORE_META_KEY).await {
            Ok(Some(meta)) => {
                if let Err(e) = check_meta(&meta) {
                    errors.push(format!("{STORE_META_KEY}: {e}"));
                }
            }
            Ok(None) => errors.push(format!("{STORE_META_KEY}: missing")),
            Err(e) => errors.push(e.to_string()),
        }

        let mut blobs = BTreeSet::new();
        for key in self.backend.list("blobs").await? {
            let Some(bytes) = self.backend.get(&key).await? else {
                continue;
            };
            let actual = blob_id_of(&bytes);
            if Store::blob_key(&actual) == key {
                blobs.insert(actual);
            } else {
                errors.push(format!("{key}: content hashes to {actual}"));
            }
            report.blobs_checked += 1;
        }

        let mut diff_artifacts = BTreeSet::new();
        for key in self.backend.list("diffs").await? {
            let Some(dir) = key.strip_suffix(&format!("/{DIFF_RESULT}")) else {
                continue;
            };
            let Some(bytes) = self.backend.get(&key).await? else {
                continue;
            };
            match parse_json::<DiffRecord>(&key, &bytes) {
                Ok(record) if diff_dir(record.base, record.head, record.config_hash) == dir => {}
                Ok(_) => errors.push(format!("{key}: record does not match its path")),
                Err(e) => errors.push(e.to_string()),
            }
            for file in [DIFF_MASK, DIFF_OVERLAY] {
                match self.backend.get(&format!("{dir}/{file}")).await? {
                    Some(png) => {
                        diff_artifacts.insert(blob_id_of(&png));
                    }
                    None => errors.push(format!("{dir}: {DIFF_RESULT} without {file}")),
                }
            }
        }

        let mut builds: BTreeMap<BuildId, BuildFiles> = BTreeMap::new();
        for key in self.backend.list("builds").await? {
            let parts: Vec<&str> = key.split('/').collect();
            let Some(id) = parts.get(1).and_then(|id| id.parse::<BuildId>().ok()) else {
                errors.push(format!("{key}: not under a build id"));
                continue;
            };
            let Some(bytes) = self.backend.get(&key).await? else {
                continue;
            };
            let files = builds.entry(id).or_default();
            match parts[2..] {
                [HEADER] => match parse_json::<BuildHeader>(&key, &bytes) {
                    Ok(header) if header.id == id => files.header = Some(header),
                    Ok(_) => errors.push(format!("{key}: header id does not match its path")),
                    Err(e) => errors.push(e.to_string()),
                },
                ["shards", name] => match parse_json::<ShardResult>(&key, &bytes) {
                    Ok(shard)
                        if shard.build == id && shard_file(shard.index, shard.count) == name =>
                    {
                        files.shards.push((key, shard));
                    }
                    Ok(_) => errors.push(format!("{key}: shard does not match its path")),
                    Err(e) => errors.push(e.to_string()),
                },
                [SUMMARY] => match parse_json::<BuildSummary>(&key, &bytes) {
                    Ok(summary) if summary.build == id => files.finalized = true,
                    Ok(_) => errors.push(format!("{key}: summary build does not match its path")),
                    Err(e) => errors.push(e.to_string()),
                },
                _ => errors.push(format!("{key}: unexpected object")),
            }
        }

        let has_header = |id: &BuildId| builds.get(id).is_some_and(|b| b.header.is_some());
        for (id, files) in &builds {
            let Some(header) = &files.header else {
                errors.push(format!("builds/{id}: shards or summary without {HEADER}"));
                continue;
            };
            report.builds_checked += 1;
            if let Some(baseline) = header.baseline.filter(|b| !has_header(b)) {
                errors.push(format!("builds/{id}: baseline {baseline} does not exist"));
            }
            for (key, shard) in &files.shards {
                if shard.count != header.shard_count {
                    errors.push(format!(
                        "{key}: header expects {} shards",
                        header.shard_count
                    ));
                }
            }
            for dup in duplicate_snapshot_keys(
                files
                    .shards
                    .iter()
                    .filter(|(_, s)| s.count == header.shard_count)
                    .flat_map(|(_, s)| &s.rows),
            ) {
                errors.push(format!("builds/{id}: {dup} appears in more than one row"));
            }
            if files.finalized {
                let shards: Vec<ShardResult> =
                    files.shards.iter().map(|(_, s)| s.clone()).collect();
                let missing = compute_summary(header, &shards, false, 0).missing_shards;
                if !missing.is_empty() {
                    errors.push(format!(
                        "builds/{id}: finalized but shards {missing:?} missing"
                    ));
                }
            }
            for (key, row) in files
                .shards
                .iter()
                .flat_map(|(k, s)| s.rows.iter().map(move |r| (k, r)))
            {
                for image in [row.baseline, row.head].iter().flatten() {
                    if !blobs.contains(&image.blob) {
                        errors.push(format!(
                            "{key}: {} references missing blob {}",
                            row.key, image.blob
                        ));
                    }
                }
                if let Verdict::Changed(stats) = &row.verdict {
                    for artifact in [stats.overlay, stats.mask].iter().flatten() {
                        if !blobs.contains(artifact) && !diff_artifacts.contains(artifact) {
                            errors.push(format!(
                                "{key}: {} references missing diff artifact {artifact}",
                                row.key
                            ));
                        }
                    }
                }
            }
        }

        for key in self.backend.list("reviews").await? {
            let Some(bytes) = self.backend.get(&key).await? else {
                continue;
            };
            report.reviews_checked += 1;
            match parse_json::<ReviewEvent>(&key, &bytes) {
                Ok(event) if key == review_key(&event.build, &event.id) => {
                    if !has_header(&event.build) {
                        errors.push(format!("{key}: review of unknown build"));
                    }
                }
                Ok(_) => errors.push(format!("{key}: event does not match its path")),
                Err(e) => errors.push(e.to_string()),
            }
        }

        Ok(report)
    }
}
