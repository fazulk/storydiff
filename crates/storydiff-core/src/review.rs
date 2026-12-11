use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::id::{BuildId, EventId, PixelHash, SnapshotKey};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Accept,
    Reject,
    Reset,
}

/// A review of one snapshot, pinned to the head pixels the reviewer saw (`None` for a removal).
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ReviewTarget {
    pub key: SnapshotKey,
    pub head: Option<PixelHash>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "targets", rename_all = "snake_case")]
pub enum ReviewScope {
    All,
    Targets(Vec<ReviewTarget>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewerKind {
    Human,
    Ci,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reviewer {
    pub kind: ReviewerKind,
    pub name: String,
}

/// `reviews/<build>/<id>.json`, append-only.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewEvent {
    pub schema: u32,
    pub id: EventId,
    pub build: BuildId,
    pub decision: Decision,
    pub scope: ReviewScope,
    pub reviewer: Reviewer,
    pub at: DateTime<Utc>,
    pub comment: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuildStatus {
    Incomplete,
    Failed,
    Passed,
    Pending,
    Accepted,
    Rejected,
}

impl BuildStatus {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Incomplete => "incomplete",
            Self::Failed => "failed",
            Self::Passed => "passed",
            Self::Pending => "pending",
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EffectiveDecision {
    NotRequired,
    Pending,
    Accepted,
    Rejected,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum ExitCode {
    Passed = 0,
    ChangesPending = 1,
    StoryErrored = 2,
    UsageOrConfig = 3,
    Infrastructure = 4,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::id::Digest;
    use ulid::Ulid;

    #[test]
    fn status_names_match_their_json() {
        use BuildStatus::*;
        for status in [Incomplete, Failed, Passed, Pending, Accepted, Rejected] {
            assert_eq!(serde_json::to_value(status).unwrap(), status.as_str());
        }
    }

    #[test]
    fn review_event_round_trips() {
        let event = ReviewEvent {
            schema: crate::SCHEMA_VERSION,
            id: EventId(Ulid::from_parts(5, 5)),
            build: BuildId(Ulid::from_parts(4, 4)),
            decision: Decision::Accept,
            scope: ReviewScope::Targets(vec![ReviewTarget {
                key: "a--b@default@chromium".parse().unwrap(),
                head: Some(PixelHash(Digest::from_bytes([3; 32]))),
            }]),
            reviewer: Reviewer {
                kind: ReviewerKind::Human,
                name: "jane".into(),
            },
            at: DateTime::from_timestamp(1_765_000_000, 0).unwrap(),
            comment: None,
        };
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["scope"]["kind"], "targets");
        assert_eq!(json["scope"]["targets"][0]["key"], "a--b@default@chromium");
        assert_eq!(serde_json::from_value::<ReviewEvent>(json).unwrap(), event);
        assert_eq!(
            serde_json::to_value(ReviewScope::All).unwrap(),
            serde_json::json!({"kind": "all"})
        );
    }
}
