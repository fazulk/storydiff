use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use serde_json::json;
use tokio::sync::oneshot;

use crate::CaptureInfraError;
use crate::cdp::Cdp;

const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
const CDP_TIMEOUT: Duration = Duration::from_secs(60);
const DEVTOOLS_PREFIX: &str = "DevTools listening on ";

/// A Chromium-family executable and what it reports from `--version`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowserBinary {
    pub path: PathBuf,
    pub name: String,
    pub version: String,
}

impl BrowserBinary {
    /// `chrome-headless-shell` is always headless, so it gets no `--headless` flag.
    pub fn is_headless_shell(&self) -> bool {
        self.path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| {
                let n = n.to_ascii_lowercase();
                n.contains("headless_shell") || n.contains("headless-shell")
            })
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BrowserOptions {
    pub binary: Option<PathBuf>,
    pub extra_args: Vec<String>,
    /// Appends `Chromatic` to the user agent so `isChromatic()` checks in stories return true.
    pub is_chromatic_ua: bool,
}

/// Locates Chromium: explicit path, `STORYDIFF_CHROME`, Playwright cache, macOS apps, then PATH.
pub fn find_browser(explicit: Option<&Path>) -> Result<BrowserBinary, CaptureInfraError> {
    if let Some(path) = explicit {
        return probe(path);
    }
    if let Some(path) = std::env::var_os("STORYDIFF_CHROME").filter(|p| !p.is_empty()) {
        return probe(Path::new(&path));
    }
    let candidates = candidate_paths();
    candidates
        .iter()
        .filter(|path| path.is_file())
        .find_map(|path| probe(path).ok())
        .ok_or_else(|| CaptureInfraError::BrowserNotFound {
            searched: candidates
                .iter()
                .map(|p| p.display().to_string())
                .collect::<Vec<_>>()
                .join(", "),
        })
}

fn candidate_paths() -> Vec<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut caches: Vec<PathBuf> = std::env::var_os("PLAYWRIGHT_BROWSERS_PATH")
        .map(PathBuf::from)
        .into_iter()
        .collect();
    if let Some(home) = &home {
        caches.push(home.join("Library/Caches/ms-playwright"));
        caches.push(home.join(".cache/ms-playwright"));
    }
    let mut out = Vec::new();
    for (prefix, layouts) in [
        ("chromium_headless_shell-", HEADLESS_SHELL_LAYOUTS),
        ("chromium-", CHROMIUM_LAYOUTS),
    ] {
        for cache in &caches {
            for revision in revisions_newest_first(cache, prefix) {
                out.extend(layouts.iter().map(|layout| revision.join(layout)));
            }
        }
    }
    out.extend(
        [
            "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
            "/Applications/Chromium.app/Contents/MacOS/Chromium",
        ]
        .map(PathBuf::from),
    );
    let path_dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    for name in [
        "chromium",
        "chromium-browser",
        "google-chrome",
        "google-chrome-stable",
    ] {
        out.extend(path_dirs.iter().map(|dir| dir.join(name)));
    }
    out
}

const HEADLESS_SHELL_LAYOUTS: &[&str] = &[
    "chrome-headless-shell-mac-arm64/chrome-headless-shell",
    "chrome-headless-shell-mac-x64/chrome-headless-shell",
    "chrome-headless-shell-linux64/chrome-headless-shell",
    "chrome-headless-shell-linux-arm64/chrome-headless-shell",
    "chrome-linux/headless_shell",
];

const CHROMIUM_LAYOUTS: &[&str] = &[
    "chrome-mac-arm64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
    "chrome-mac-x64/Google Chrome for Testing.app/Contents/MacOS/Google Chrome for Testing",
    "chrome-mac/Chromium.app/Contents/MacOS/Chromium",
    "chrome-linux64/chrome",
    "chrome-linux/chrome",
];

fn revisions_newest_first(cache: &Path, prefix: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(cache) else {
        return Vec::new();
    };
    let mut found: Vec<(u64, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let revision = name.strip_prefix(prefix)?.parse().ok()?;
            Some((revision, entry.path()))
        })
        .collect();
    found.sort_by_key(|(revision, _)| std::cmp::Reverse(*revision));
    found.into_iter().map(|(_, path)| path).collect()
}

fn probe(path: &Path) -> Result<BrowserBinary, CaptureInfraError> {
    let unusable = |message: String| CaptureInfraError::BrowserBinary {
        path: path.to_owned(),
        message,
    };
    let output = Command::new(path)
        .arg("--version")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| unusable(e.to_string()))?;
    if !output.status.success() {
        return Err(unusable(format!(
            "`--version` exited with {}",
            output.status
        )));
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let (name, version) = parse_version_output(&text)
        .ok_or_else(|| unusable(format!("unrecognized version {text:?}")))?;
    Ok(BrowserBinary {
        path: path.to_owned(),
        name,
        version,
    })
}

fn parse_version_output(text: &str) -> Option<(String, String)> {
    let line = text.lines().find(|l| !l.trim().is_empty())?.trim();
    let tokens: Vec<&str> = line.split_whitespace().collect();
    let at = tokens
        .iter()
        .position(|t| t.starts_with(|c: char| c.is_ascii_digit()) && t.contains('.'))?;
    let name = if at == 0 {
        "Chromium".to_owned()
    } else {
        tokens[..at].join(" ")
    };
    Some((name, tokens[at].to_owned()))
}

/// Chromium's sandbox rarely works inside containers.
fn sandbox_disabled() -> bool {
    env_disables_sandbox(std::env::var("STORYDIFF_NO_SANDBOX").ok().as_deref())
        || (cfg!(target_os = "linux") && Path::new("/.dockerenv").exists())
}

fn env_disables_sandbox(value: Option<&str>) -> bool {
    value.is_some_and(|v| v == "1" || v.eq_ignore_ascii_case("true"))
}

/// Returns true when Linux Chromium should get isolated HOME/XDG directories
/// inside the temporary profile (in Docker or when HOME is unset, `/`, or missing).
fn needs_isolated_linux_home(home: Option<&std::ffi::OsStr>, in_docker: bool) -> bool {
    if in_docker {
        return true;
    }
    match home {
        None => true,
        Some(h) if h.is_empty() || h == "/" => true,
        Some(h) => !Path::new(h).is_dir(),
    }
}

/// Prepares isolated HOME and XDG directories inside the temporary profile so
/// Linux Chromium's crashpad handler works under arbitrary container UIDs (`--user uid:gid`).
fn prepare_linux_env(profile: &Path) -> std::io::Result<[(&'static str, PathBuf); 3]> {
    let xdg_config = profile.join("xdg-config");
    let xdg_cache = profile.join("xdg-cache");
    std::fs::create_dir_all(&xdg_config)?;
    std::fs::create_dir_all(&xdg_cache)?;
    Ok([
        ("HOME", profile.to_path_buf()),
        ("XDG_CONFIG_HOME", xdg_config),
        ("XDG_CACHE_HOME", xdg_cache),
    ])
}

fn launch_args(
    binary: &BrowserBinary,
    profile: &Path,
    extra: &[String],
    no_sandbox: bool,
) -> Vec<String> {
    let mut args: Vec<String> = Vec::new();
    if !binary.is_headless_shell() {
        args.push("--headless=new".into());
    }
    args.extend(
        [
            "--hide-scrollbars",
            "--force-color-profile=srgb",
            "--font-render-hinting=none",
            "--disable-lcd-text",
            "--disable-background-timer-throttling",
            "--disable-renderer-backgrounding",
            "--disable-backgrounding-occluded-windows",
            "--mute-audio",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-extensions",
            "--use-mock-keychain",
            "--password-store=basic",
            "--remote-debugging-port=0",
        ]
        .map(String::from),
    );
    if cfg!(target_os = "linux") {
        // Docker's default 64 MB /dev/shm crashes Chromium's renderer on large pages.
        args.push("--disable-dev-shm-usage".into());
    }
    if no_sandbox {
        args.push("--no-sandbox".into());
        if cfg!(target_os = "linux") {
            args.push("--disable-setuid-sandbox".into());
        }
    }
    args.push(format!("--user-data-dir={}", profile.display()));
    args.extend(extra.iter().cloned());
    args.push("about:blank".into());
    args
}

/// Kills and reaps the Chromium process on drop, including when `launch` is cancelled mid-await.
#[derive(Debug)]
struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A running Chromium with its browser-level CDP connection.
///
/// Dropping it kills and reaps the process, then deletes the temporary profile.
#[derive(Debug)]
pub struct Browser {
    _child: ChildGuard,
    cdp: Cdp,
    binary: BrowserBinary,
    options: BrowserOptions,
    user_agent: String,
    index_invalidated: Arc<AtomicBool>,
    _profile: tempfile::TempDir,
}

impl Browser {
    pub async fn launch(options: BrowserOptions) -> Result<Self, CaptureInfraError> {
        let explicit = options.binary.clone();
        let binary = tokio::task::spawn_blocking(move || find_browser(explicit.as_deref()))
            .await
            .map_err(|e| CaptureInfraError::Launch(e.to_string()))??;
        let profile = tempfile::Builder::new()
            .prefix("storydiff-chrome-")
            .tempdir()?;
        let mut cmd = Command::new(&binary.path);
        cmd.args(launch_args(
            &binary,
            profile.path(),
            &options.extra_args,
            sandbox_disabled(),
        ))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
        if cfg!(target_os = "linux")
            && needs_isolated_linux_home(
                std::env::var_os("HOME").as_deref(),
                Path::new("/.dockerenv").exists(),
            )
        {
            for (key, value) in prepare_linux_env(profile.path())? {
                cmd.env(key, value);
            }
        }
        let mut child =
            ChildGuard(cmd.spawn().map_err(|e| {
                CaptureInfraError::Launch(format!("{}: {e}", binary.path.display()))
            })?);
        let (cdp, user_agent) = connect(&mut child.0).await?;
        Ok(Self {
            _child: child,
            cdp,
            binary,
            options,
            user_agent,
            index_invalidated: Arc::new(AtomicBool::new(false)),
            _profile: profile,
        })
    }

    pub(crate) fn cdp(&self) -> &Cdp {
        &self.cdp
    }

    pub fn is_index_invalidated(&self) -> bool {
        self.index_invalidated.load(Ordering::Relaxed)
    }

    pub(crate) fn invalidation_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.index_invalidated)
    }

    pub fn binary(&self) -> &BrowserBinary {
        &self.binary
    }

    pub fn options(&self) -> &BrowserOptions {
        &self.options
    }

    pub(crate) fn user_agent_override(&self, is_chromatic_ua: bool) -> Option<String> {
        is_chromatic_ua.then(|| format!("{} Chromatic", self.user_agent))
    }
}

async fn connect(child: &mut Child) -> Result<(Cdp, String), CaptureInfraError> {
    let ws_url = wait_for_devtools_url(child)
        .await
        .map_err(CaptureInfraError::Launch)?;
    let cdp = Cdp::connect(&ws_url, CDP_TIMEOUT).await?;
    let version = cdp.send("Browser.getVersion", json!({})).await?;
    let user_agent = version["userAgent"].as_str().unwrap_or_default().to_owned();
    Ok((cdp, user_agent))
}

/// Keeps draining stderr after the URL appears: a full pipe would block Chromium.
async fn wait_for_devtools_url(child: &mut Child) -> Result<String, String> {
    let stderr = child.stderr.take().ok_or("stderr was not captured")?;
    let (found, url) = oneshot::channel::<Result<String, String>>();
    std::thread::spawn(move || {
        let mut found = Some(found);
        let mut tail: Vec<String> = Vec::new();
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if let Some(url) = line.strip_prefix(DEVTOOLS_PREFIX) {
                if let Some(found) = found.take() {
                    let _ = found.send(Ok(url.trim().to_owned()));
                }
            } else if found.is_some() {
                tail.push(line);
            } else {
                tracing::trace!(target: "storydiff::chromium", "{line}");
            }
        }
        if let Some(found) = found.take() {
            let _ = found.send(Err(format!(
                "Chromium exited before printing its DevTools URL: {}",
                tail.join("\n")
            )));
        }
    });
    match tokio::time::timeout(STARTUP_TIMEOUT, url).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err("stderr reader stopped unexpectedly".into()),
        Err(_) => Err(format!(
            "Chromium did not print its DevTools URL within {}s",
            STARTUP_TIMEOUT.as_secs()
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_version_lines() {
        assert_eq!(
            parse_version_output("Google Chrome 159.0.8154.59 \n"),
            Some(("Google Chrome".into(), "159.0.8154.59".into()))
        );
        assert_eq!(
            parse_version_output("Chromium 120.0.6099.71 snap"),
            Some(("Chromium".into(), "120.0.6099.71".into()))
        );
        assert_eq!(
            parse_version_output("Google Chrome for Testing 153.0.8010.12"),
            Some(("Google Chrome for Testing".into(), "153.0.8010.12".into()))
        );
        assert_eq!(parse_version_output("garbage"), None);
    }

    #[test]
    fn headless_shell_omits_headless_flag() {
        let shell = BrowserBinary {
            path: "/x/chrome-headless-shell-mac-arm64/chrome-headless-shell".into(),
            name: "Chromium".into(),
            version: "1".into(),
        };
        let old_shell = BrowserBinary {
            path: "/x/chrome-linux/headless_shell".into(),
            ..shell.clone()
        };
        let chrome = BrowserBinary {
            path: "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome".into(),
            ..shell.clone()
        };
        let profile = Path::new("/tmp/profile");
        for binary in [&shell, &old_shell] {
            let args = launch_args(binary, profile, &[], false);
            assert!(
                !args.iter().any(|a| a.starts_with("--headless")),
                "{args:?}"
            );
        }
        let args = launch_args(&chrome, profile, &["--lang=en-US".into()], false);
        assert_eq!(args[0], "--headless=new");
        assert!(args.contains(&"--user-data-dir=/tmp/profile".to_owned()));
        assert!(args.contains(&"--lang=en-US".to_owned()));
        assert!(args.contains(&"--remote-debugging-port=0".to_owned()));
    }

    #[test]
    fn sandbox_and_shm_flags_follow_platform_and_request() {
        let chrome = BrowserBinary {
            path: "/usr/bin/chromium".into(),
            name: "Chromium".into(),
            version: "1".into(),
        };
        let has = |args: &[String], flag: &str| args.iter().any(|a| a == flag);
        let linux = cfg!(target_os = "linux");

        let sandboxed = launch_args(&chrome, Path::new("/p"), &[], false);
        assert!(!has(&sandboxed, "--no-sandbox"), "{sandboxed:?}");
        assert!(
            !has(&sandboxed, "--disable-setuid-sandbox"),
            "{sandboxed:?}"
        );
        assert_eq!(has(&sandboxed, "--disable-dev-shm-usage"), linux);

        let unsandboxed = launch_args(&chrome, Path::new("/p"), &[], true);
        assert!(has(&unsandboxed, "--no-sandbox"), "{unsandboxed:?}");
        assert_eq!(has(&unsandboxed, "--disable-setuid-sandbox"), linux);
        assert_eq!(unsandboxed.last().map(String::as_str), Some("about:blank"));
    }

    #[test]
    fn no_sandbox_env_accepts_one_or_true() {
        for on in ["1", "true", "TRUE", "True"] {
            assert!(env_disables_sandbox(Some(on)), "{on}");
        }
        for off in [None, Some(""), Some("0"), Some("false"), Some("yes")] {
            assert!(!env_disables_sandbox(off), "{off:?}");
        }
    }

    #[test]
    fn revisions_sort_numerically() {
        let dir = tempfile::tempdir().unwrap();
        for name in [
            "chromium-999",
            "chromium-1243",
            "chromium-1228",
            "chromium_headless_shell-2000",
            "ffmpeg-1011",
        ] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
        }
        let names: Vec<String> = revisions_newest_first(dir.path(), "chromium-")
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, ["chromium-1243", "chromium-1228", "chromium-999"]);
    }

    #[test]
    fn linux_env_creates_isolated_xdg_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let vars = prepare_linux_env(dir.path()).unwrap();
        assert_eq!(vars[0], ("HOME", dir.path().to_path_buf()));
        assert_eq!(vars[1], ("XDG_CONFIG_HOME", dir.path().join("xdg-config")));
        assert_eq!(vars[2], ("XDG_CACHE_HOME", dir.path().join("xdg-cache")));
        assert!(vars[1].1.is_dir());
        assert!(vars[2].1.is_dir());
        assert!(needs_isolated_linux_home(
            Some(dir.path().as_os_str()),
            true
        ));
        assert!(!needs_isolated_linux_home(
            Some(dir.path().as_os_str()),
            false
        ));
        assert!(needs_isolated_linux_home(None, false));
        assert!(needs_isolated_linux_home(
            Some(std::ffi::OsStr::new("/")),
            false
        ));
    }
}
