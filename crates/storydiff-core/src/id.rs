use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;
use ulid::Ulid;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("invalid {kind}: {input:?}")]
pub struct ParseIdError {
    pub kind: &'static str,
    pub input: String,
}

impl ParseIdError {
    fn new(kind: &'static str, input: &str) -> Self {
        Self {
            kind,
            input: input.to_owned(),
        }
    }
}

macro_rules! string_serde {
    ($($ty:ty),+ $(,)?) => {$(
        impl Serialize for $ty {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.collect_str(self)
            }
        }

        impl<'de> Deserialize<'de> for $ty {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let raw = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
                raw.parse().map_err(serde::de::Error::custom)
            }
        }
    )+};
}

fn write_hex(f: &mut fmt::Formatter<'_>, bytes: &[u8]) -> fmt::Result {
    bytes.iter().try_for_each(|b| write!(f, "{b:02x}"))
}

fn parse_hex<const N: usize>(kind: &'static str, input: &str) -> Result<[u8; N], ParseIdError> {
    let err = || ParseIdError::new(kind, input);
    let digits = input.as_bytes();
    if digits.len() != N * 2 {
        return Err(err());
    }
    let nibble = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        _ => None,
    };
    let mut out = [0u8; N];
    for (byte, pair) in out.iter_mut().zip(digits.chunks_exact(2)) {
        *byte = (nibble(pair[0]).ok_or_else(err)? << 4) | nibble(pair[1]).ok_or_else(err)?;
    }
    Ok(out)
}

/// A 32-byte BLAKE3 digest, rendered as 64 lowercase hex characters.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Digest([u8; 32]);

impl Digest {
    pub const fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Display for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_hex(f, &self.0)
    }
}

impl fmt::Debug for Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Digest({self})")
    }
}

impl FromStr for Digest {
    type Err = ParseIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse_hex("digest", s).map(Self)
    }
}

/// Content address of an encoded PNG file.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BlobId(pub Digest);

/// Hash of decoded RGBA pixels plus dimensions; equal pixels mean equal images.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct PixelHash(pub Digest);

impl fmt::Display for BlobId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl fmt::Display for PixelHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// Truncated hash of the diff options that affect a comparison result.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct CompareConfigHash([u8; 16]);

impl CompareConfigHash {
    pub const fn from_bytes(bytes: [u8; 16]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; 16] {
        &self.0
    }
}

impl fmt::Display for CompareConfigHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_hex(f, &self.0)
    }
}

impl fmt::Debug for CompareConfigHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "CompareConfigHash({self})")
    }
}

impl FromStr for CompareConfigHash {
    type Err = ParseIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        parse_hex("compare config hash", s).map(Self)
    }
}

fn is_valid_name(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(|c| c == '@' || c == '/' || c.is_control())
}

/// Storybook story id such as `button--primary`.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct StoryId(String);

impl StoryId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for StoryId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for StoryId {
    type Err = ParseIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if is_valid_name(s) {
            Ok(Self(s.to_owned()))
        } else {
            Err(ParseIdError::new("story id", s))
        }
    }
}

/// Name of a capture mode (viewport, globals, media); `default` when unset.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct ModeName(String);

impl ModeName {
    pub const DEFAULT: &str = "default";

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Default for ModeName {
    fn default() -> Self {
        Self(Self::DEFAULT.to_owned())
    }
}

impl fmt::Display for ModeName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for ModeName {
    type Err = ParseIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if is_valid_name(s) {
            Ok(Self(s.to_owned()))
        } else {
            Err(ParseIdError::new("mode name", s))
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct BuildId(pub Ulid);

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EventId(pub Ulid);

impl fmt::Display for BuildId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for BuildId {
    type Err = ParseIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ulid::from_string(s)
            .map(Self)
            .map_err(|_| ParseIdError::new("build id", s))
    }
}

impl fmt::Display for EventId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for EventId {
    type Err = ParseIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ulid::from_string(s)
            .map(Self)
            .map_err(|_| ParseIdError::new("event id", s))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug, Default)]
pub enum Browser {
    #[default]
    Chromium,
}

impl Browser {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Chromium => "chromium",
        }
    }
}

impl fmt::Display for Browser {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Browser {
    type Err = ParseIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "chromium" => Ok(Self::Chromium),
            _ => Err(ParseIdError::new("browser", s)),
        }
    }
}

/// Identity of one snapshot: `{story_id}@{mode}@{browser}`.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub struct SnapshotKey {
    pub story_id: StoryId,
    pub mode: ModeName,
    pub browser: Browser,
}

impl fmt::Display for SnapshotKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}@{}@{}", self.story_id, self.mode, self.browser)
    }
}

impl FromStr for SnapshotKey {
    type Err = ParseIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let err = || ParseIdError::new("snapshot key", s);
        let mut parts = s.split('@');
        let (Some(story), Some(mode), Some(browser), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(err());
        };
        Ok(Self {
            story_id: story.parse().map_err(|_| err())?,
            mode: mode.parse().map_err(|_| err())?,
            browser: browser.parse().map_err(|_| err())?,
        })
    }
}

string_serde!(
    Digest,
    CompareConfigHash,
    StoryId,
    ModeName,
    Browser,
    SnapshotKey
);

#[cfg(test)]
mod tests {
    use super::*;

    const HEX: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

    #[test]
    fn digest_hex_round_trips() {
        let d: Digest = HEX.parse().unwrap();
        assert_eq!(d.as_bytes()[31], 0x1f);
        assert_eq!(d.to_string(), HEX);
        let json = serde_json::to_string(&BlobId(d)).unwrap();
        assert_eq!(json, format!("\"{HEX}\""));
        assert_eq!(serde_json::from_str::<BlobId>(&json).unwrap(), BlobId(d));
    }

    #[test]
    fn digest_rejects_malformed_hex() {
        for bad in [
            "",
            &HEX[..62],
            &format!("{HEX}00"),
            &HEX.to_uppercase(),
            &format!("{}zz", &HEX[..62]),
            &format!("{}+1", &HEX[..62]),
        ] {
            assert!(bad.parse::<Digest>().is_err(), "accepted {bad:?}");
        }
        assert!(serde_json::from_str::<PixelHash>("\"abc\"").is_err());
        assert!(serde_json::from_str::<Digest>("42").is_err());
    }

    #[test]
    fn config_hash_is_32_hex_chars() {
        let h = CompareConfigHash::from_bytes([0xab; 16]);
        assert_eq!(h.to_string(), "ab".repeat(16));
        assert_eq!(h.to_string().parse::<CompareConfigHash>().unwrap(), h);
        assert!(HEX.parse::<CompareConfigHash>().is_err());
    }

    #[test]
    fn snapshot_key_formats_and_parses() {
        let key = SnapshotKey {
            story_id: "button--primary".parse().unwrap(),
            mode: "dark mobile".parse().unwrap(),
            browser: Browser::Chromium,
        };
        let text = "button--primary@dark mobile@chromium";
        assert_eq!(key.to_string(), text);
        assert_eq!(text.parse::<SnapshotKey>().unwrap(), key);
        assert_eq!(serde_json::to_string(&key).unwrap(), format!("\"{text}\""));
    }

    #[test]
    fn snapshot_key_rejects_bad_shapes() {
        for bad in [
            "button--primary",
            "button--primary@default",
            "button--primary@default@chromium@extra",
            "@default@chromium",
            "button--primary@@chromium",
            "button--primary@default@firefox",
        ] {
            assert!(bad.parse::<SnapshotKey>().is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn names_reject_separators() {
        assert!("a@b".parse::<StoryId>().is_err());
        assert!("a/b".parse::<ModeName>().is_err());
        assert!("".parse::<StoryId>().is_err());
        assert_eq!(ModeName::default().as_str(), "default");
    }

    #[test]
    fn ulid_ids_round_trip_as_strings() {
        let id = BuildId(Ulid::from_parts(1_700_000_000_000, 7));
        let json = serde_json::to_string(&id).unwrap();
        assert_eq!(json, format!("\"{id}\""));
        assert_eq!(serde_json::from_str::<BuildId>(&json).unwrap(), id);
        assert_eq!(id.to_string().parse::<BuildId>().unwrap(), id);
        assert!("not-a-ulid".parse::<EventId>().is_err());
    }
}
