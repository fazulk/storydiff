use std::time::Duration;

use globset::{Glob, GlobSet, GlobSetBuilder};
use storydiff_core::{FilterConfig, StoryEntry, StoryIndex, parse_story_index};
use url::Url;

use crate::CaptureInfraError;
use crate::server::{StaticServer, StorybookSource};

const ALWAYS_EXCLUDED_TAGS: [&str; 3] = ["!storydiff", "!chromatic", "!snapshot"];

/// A Storybook whose index was fetched and filtered; keeps its static server alive.
#[derive(Debug)]
pub struct DiscoveredStorybook {
    pub index: StoryIndex,
    /// Every story in the index before opt-out tags and the filter, so a story that opted out
    /// can be told apart from one that was deleted.
    pub all_entries: Vec<StoryEntry>,
    /// Root URL with a trailing slash; `iframe.html` and `index.json` resolve against it.
    pub base_url: Url,
    pub source_label: String,
    _server: Option<StaticServer>,
}

pub async fn discover(
    source: &StorybookSource,
    filter: &FilterConfig,
) -> Result<DiscoveredStorybook, CaptureInfraError> {
    let (server, base_url, source_label) = match source {
        StorybookSource::StaticDir(dir) => {
            let server = StaticServer::start(dir).await?;
            let base = server.base_url().clone();
            (Some(server), base, dir.display().to_string())
        }
        StorybookSource::Url(url) => (None, with_trailing_slash(url), url.to_string()),
    };
    let json = fetch_index(&base_url).await?;
    let parsed = parse_story_index(&json)?;
    let all_entries = parsed.entries.clone();
    let index = apply_filter(parsed, filter)?;
    Ok(DiscoveredStorybook {
        index,
        all_entries,
        base_url,
        source_label,
        _server: server,
    })
}

/// Keeps stories admitted by tags and by the `only` / `skip` globs, matched against the story
/// id or `title/name`.
pub fn apply_filter(
    mut index: StoryIndex,
    filter: &FilterConfig,
) -> Result<StoryIndex, CaptureInfraError> {
    let mut tags = filter.clone();
    tags.exclude_tags
        .extend(ALWAYS_EXCLUDED_TAGS.iter().map(|t| (*t).to_owned()));
    let only = glob_set(&filter.only)?;
    let skip = glob_set(&filter.skip)?;
    index.entries.retain(|story| {
        tags.admits_tags(&story.tags)
            && only.as_ref().is_none_or(|set| glob_matches(set, story))
            && !skip.as_ref().is_some_and(|set| glob_matches(set, story))
    });
    Ok(index)
}

fn glob_set(patterns: &[String]) -> Result<Option<GlobSet>, CaptureInfraError> {
    if patterns.is_empty() {
        return Ok(None);
    }
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        builder.add(Glob::new(pattern)?);
    }
    Ok(Some(builder.build()?))
}

fn glob_matches(set: &GlobSet, story: &StoryEntry) -> bool {
    set.is_match(story.id.as_str()) || set.is_match(format!("{}/{}", story.title, story.name))
}

fn with_trailing_slash(url: &Url) -> Url {
    let mut url = url.clone();
    if !url.path().ends_with('/') {
        let path = format!("{}/", url.path());
        url.set_path(&path);
    }
    url.set_query(None);
    url.set_fragment(None);
    url
}

/// Storybook 7+ serves `index.json`; Storybook 6 only serves `stories.json`.
async fn fetch_index(base: &Url) -> Result<String, CaptureInfraError> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| http_error(base, &e))?;
    let index = base.join("index.json")?;
    let response = get(&client, &index).await?;
    let (url, response) = if response.status() == reqwest::StatusCode::NOT_FOUND {
        let stories = base.join("stories.json")?;
        let response = get(&client, &stories).await?;
        (stories, response)
    } else {
        (index, response)
    };
    let status = response.status();
    if !status.is_success() {
        return Err(CaptureInfraError::HttpStatus {
            url: url.to_string(),
            status: status.as_u16(),
        });
    }
    response.text().await.map_err(|e| http_error(&url, &e))
}

async fn get(client: &reqwest::Client, url: &Url) -> Result<reqwest::Response, CaptureInfraError> {
    client
        .get(url.clone())
        .send()
        .await
        .map_err(|e| http_error(url, &e))
}

fn http_error(url: &Url, err: &reqwest::Error) -> CaptureInfraError {
    CaptureInfraError::Http {
        url: url.to_string(),
        message: err.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn story(id: &str, title: &str, name: &str, tags: &[&str]) -> StoryEntry {
        StoryEntry {
            id: id.parse().unwrap(),
            title: title.into(),
            name: name.into(),
            import_path: "./x.stories.ts".into(),
            tags: tags.iter().map(|t| (*t).to_owned()).collect(),
        }
    }

    fn index() -> StoryIndex {
        StoryIndex {
            version: 5,
            entries: vec![
                story("forms-button--primary", "Forms/Button", "Primary", &["dev"]),
                story(
                    "forms-button--ghost",
                    "Forms/Button",
                    "Ghost",
                    &["dev", "flaky"],
                ),
                story(
                    "forms-input--empty",
                    "Forms/Input",
                    "Empty",
                    &["!chromatic"],
                ),
                story("layout-card--plain", "Layout/Card", "Plain", &["visual"]),
                story("layout-card--wip", "Layout/Card", "WIP", &["!snapshot"]),
                story(
                    "layout-grid--dense",
                    "Layout/Grid",
                    "Dense",
                    &["!storydiff"],
                ),
            ],
        }
    }

    fn ids(filter: FilterConfig) -> Vec<String> {
        apply_filter(index(), &filter)
            .unwrap()
            .entries
            .into_iter()
            .map(|e| e.id.to_string())
            .collect()
    }

    #[test]
    fn default_filter_drops_opted_out_tags() {
        assert_eq!(
            ids(FilterConfig::default()),
            [
                "forms-button--primary",
                "forms-button--ghost",
                "layout-card--plain"
            ]
        );
    }

    #[test]
    fn only_matches_id_or_title_path() {
        let by_title = FilterConfig {
            only: vec!["Forms/**".into()],
            ..Default::default()
        };
        assert_eq!(
            ids(by_title),
            ["forms-button--primary", "forms-button--ghost"]
        );
        let by_id = FilterConfig {
            only: vec!["layout-*".into()],
            ..Default::default()
        };
        assert_eq!(ids(by_id), ["layout-card--plain"]);
    }

    #[test]
    fn skip_and_tags_compose() {
        let filter = FilterConfig {
            skip: vec!["*--primary".into(), "Layout/Card/Plain".into()],
            exclude_tags: vec!["flaky".into()],
            ..Default::default()
        };
        assert!(ids(filter).is_empty());
        let include = FilterConfig {
            include_tags: vec!["visual".into()],
            ..Default::default()
        };
        assert_eq!(ids(include), ["layout-card--plain"]);
    }

    #[test]
    fn invalid_glob_is_an_error() {
        let filter = FilterConfig {
            only: vec!["[".into()],
            ..Default::default()
        };
        assert!(matches!(
            apply_filter(index(), &filter),
            Err(CaptureInfraError::Glob(_))
        ));
    }

    #[tokio::test]
    async fn static_dir_falls_back_to_stories_json() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("stories.json"),
            r#"{"v":3,"stories":{"intro--page":{"id":"intro--page","name":"Page","importPath":"./Intro.mdx","kind":"Intro","parameters":{"docsOnly":true}},"header--plain":{"id":"header--plain","name":"Plain","importPath":"./Header.stories.jsx","kind":"Header"},"header--wip":{"id":"header--wip","name":"WIP","importPath":"./Header.stories.jsx","kind":"Header","tags":["!snapshot"]}}}"#,
        )
        .unwrap();
        let source = StorybookSource::StaticDir(dir.path().to_owned());
        let found = discover(&source, &FilterConfig::default()).await.unwrap();
        assert_eq!(found.index.version, 3);
        let ids: Vec<&str> = found.index.entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(ids, ["header--plain"]);
        let all: Vec<&str> = found.all_entries.iter().map(|e| e.id.as_str()).collect();
        assert_eq!(all, ["header--plain", "header--wip"]);
        assert_eq!(found.base_url.host_str(), Some("127.0.0.1"));
    }

    #[tokio::test]
    async fn missing_index_reports_http_status() {
        let dir = tempfile::tempdir().unwrap();
        let source = StorybookSource::StaticDir(dir.path().to_owned());
        let err = discover(&source, &FilterConfig::default())
            .await
            .unwrap_err();
        assert!(
            matches!(err, CaptureInfraError::HttpStatus { status: 404, ref url } if url.ends_with("/stories.json")),
            "{err}"
        );
        let missing = StorybookSource::StaticDir(dir.path().join("nope"));
        assert!(matches!(
            discover(&missing, &FilterConfig::default()).await,
            Err(CaptureInfraError::MissingStaticDir(_))
        ));
    }

    #[test]
    fn url_sources_get_a_directory_base() {
        let url = Url::parse("https://example.com/storybook?path=/story/x#top").unwrap();
        assert_eq!(
            with_trailing_slash(&url).as_str(),
            "https://example.com/storybook/"
        );
        let root = Url::parse("http://localhost:6006").unwrap();
        assert_eq!(
            with_trailing_slash(&root).as_str(),
            "http://localhost:6006/"
        );
    }
}
