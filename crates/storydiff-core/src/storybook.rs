use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::id::{ParseIdError, StoryId};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoryEntry {
    pub id: StoryId,
    pub title: String,
    pub name: String,
    pub import_path: String,
    pub tags: Vec<String>,
}

/// Renderable stories from a Storybook index, sorted by `(import_path, id)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoryIndex {
    pub version: u32,
    pub entries: Vec<StoryEntry>,
}

#[derive(Debug, Error)]
pub enum StoryIndexError {
    #[error("malformed story index: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported story index version {0} (expected 3, 4 or 5)")]
    UnsupportedVersion(u32),
    #[error(transparent)]
    InvalidId(#[from] ParseIdError),
}

#[derive(Deserialize)]
struct VersionProbe {
    v: u32,
}

#[derive(Deserialize)]
struct IndexJson {
    entries: BTreeMap<String, IndexEntry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct IndexEntry {
    id: String,
    title: String,
    name: String,
    import_path: String,
    #[serde(rename = "type")]
    kind: String,
    subtype: Option<String>,
    #[serde(default)]
    tags: Vec<String>,
}

#[derive(Deserialize)]
struct StoriesJson {
    stories: BTreeMap<String, StoriesEntry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoriesEntry {
    id: String,
    title: Option<String>,
    kind: Option<String>,
    name: String,
    import_path: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    parameters: StoriesParameters,
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct StoriesParameters {
    #[serde(default)]
    docs_only: bool,
}

/// Parses Storybook 7+ `index.json` (v4, v5) or Storybook 6 `stories.json` (v3).
pub fn parse_story_index(json: &str) -> Result<StoryIndex, StoryIndexError> {
    let version = serde_json::from_str::<VersionProbe>(json)?.v;
    let mut entries = match version {
        4 | 5 => serde_json::from_str::<IndexJson>(json)?
            .entries
            .into_values()
            .filter(|e| e.kind == "story" && e.subtype.as_deref().is_none_or(|s| s == "story"))
            .map(|e| {
                Ok(StoryEntry {
                    id: e.id.parse()?,
                    title: e.title,
                    name: e.name,
                    import_path: e.import_path,
                    tags: e.tags,
                })
            })
            .collect::<Result<Vec<_>, ParseIdError>>()?,
        3 => serde_json::from_str::<StoriesJson>(json)?
            .stories
            .into_values()
            .filter(|e| !e.parameters.docs_only)
            .map(|e| {
                Ok(StoryEntry {
                    id: e.id.parse()?,
                    title: e.title.or(e.kind).unwrap_or_default(),
                    name: e.name,
                    import_path: e.import_path,
                    tags: e.tags,
                })
            })
            .collect::<Result<Vec<_>, ParseIdError>>()?,
        other => return Err(StoryIndexError::UnsupportedVersion(other)),
    };
    entries.sort_by(|a, b| (&a.import_path, &a.id).cmp(&(&b.import_path, &b.id)));
    Ok(StoryIndex { version, entries })
}

/// Story selection from `--only` / `--skip` globs and tag rules; glob matching lives in the engine.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FilterConfig {
    pub only: Vec<String>,
    pub skip: Vec<String>,
    pub include_tags: Vec<String>,
    pub exclude_tags: Vec<String>,
}

impl FilterConfig {
    pub fn admits_tags(&self, tags: &[String]) -> bool {
        let has = |wanted: &String| tags.contains(wanted);
        (self.include_tags.is_empty() || self.include_tags.iter().any(has))
            && !self.exclude_tags.iter().any(has)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(index: &StoryIndex) -> Vec<&str> {
        index.entries.iter().map(|e| e.id.as_str()).collect()
    }

    #[test]
    fn parses_index_v4_and_drops_docs() {
        let json = r#"{
          "v": 4,
          "entries": {
            "button--docs": {"id":"button--docs","title":"Button","name":"Docs","importPath":"./src/Button.mdx","type":"docs","tags":["autodocs"],"storiesImports":[]},
            "button--secondary": {"id":"button--secondary","title":"Button","name":"Secondary","importPath":"./src/Button.stories.tsx","type":"story","tags":["dev"]},
            "button--primary": {"id":"button--primary","title":"Button","name":"Primary","importPath":"./src/Button.stories.tsx","type":"story","tags":["dev","test"]},
            "avatar--basic": {"id":"avatar--basic","title":"Avatar","name":"Basic","importPath":"./src/Avatar.stories.tsx","type":"story"}
          }
        }"#;
        let index = parse_story_index(json).unwrap();
        assert_eq!(index.version, 4);
        assert_eq!(
            ids(&index),
            ["avatar--basic", "button--primary", "button--secondary"]
        );
        assert_eq!(index.entries[1].tags, ["dev", "test"]);
        assert!(index.entries[0].tags.is_empty());
    }

    #[test]
    fn parses_index_v5_and_keeps_only_story_subtype() {
        let json = r#"{
          "v": 5,
          "entries": {
            "card--default": {"id":"card--default","title":"Card","name":"Default","importPath":"./Card.stories.ts","type":"story","subtype":"story","tags":[]},
            "card--default:renders": {"id":"card--default:renders","title":"Card","name":"renders","importPath":"./Card.stories.ts","type":"story","subtype":"test","tags":[]},
            "card--plain": {"id":"card--plain","title":"Card","name":"Plain","importPath":"./Card.stories.ts","type":"story","tags":[]}
          }
        }"#;
        let index = parse_story_index(json).unwrap();
        assert_eq!(index.version, 5);
        assert_eq!(ids(&index), ["card--default", "card--plain"]);
    }

    #[test]
    fn parses_stories_v3_and_drops_docs_only() {
        let json = r#"{
          "v": 3,
          "stories": {
            "intro--page": {"id":"intro--page","title":"Intro","name":"Page","importPath":"./Intro.stories.mdx","kind":"Intro","story":"Page","parameters":{"docsOnly":true,"__id":"intro--page"}},
            "header--logged-in": {"id":"header--logged-in","name":"Logged In","importPath":"./Header.stories.jsx","kind":"Example/Header","story":"Logged In","parameters":{"__id":"header--logged-in"}}
          }
        }"#;
        let index = parse_story_index(json).unwrap();
        assert_eq!(index.version, 3);
        assert_eq!(ids(&index), ["header--logged-in"]);
        assert_eq!(index.entries[0].title, "Example/Header");
    }

    #[test]
    fn rejects_unknown_version_and_bad_ids() {
        assert!(matches!(
            parse_story_index(r#"{"v": 6, "entries": {}}"#),
            Err(StoryIndexError::UnsupportedVersion(6))
        ));
        assert!(matches!(
            parse_story_index(r#"{"entries": {}}"#),
            Err(StoryIndexError::Json(_))
        ));
        let bad = r#"{"v":4,"entries":{"x":{"id":"a@b","title":"T","name":"N","importPath":"p","type":"story"}}}"#;
        assert!(matches!(
            parse_story_index(bad),
            Err(StoryIndexError::InvalidId(_))
        ));
    }

    #[test]
    fn filter_tags() {
        let tags = vec!["dev".to_owned(), "flaky".to_owned()];
        assert!(FilterConfig::default().admits_tags(&tags));
        let exclude = FilterConfig {
            exclude_tags: vec!["flaky".into()],
            ..Default::default()
        };
        assert!(!exclude.admits_tags(&tags));
        let include = FilterConfig {
            include_tags: vec!["visual".into()],
            ..Default::default()
        };
        assert!(!include.admits_tags(&tags));
        assert!(include.admits_tags(&["visual".to_owned()]));
    }
}
