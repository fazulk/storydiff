use std::path::PathBuf;
use std::process::Command;

use storydiff_core::GitInfo;

pub trait GitHistory: Send + Sync {
    fn current_info(&self) -> GitInfo;
    /// `HEAD` first, then its first-parent ancestors, newest to oldest.
    fn first_parent_ancestors(&self, limit: usize) -> Vec<String>;
}

/// Reads history from a checkout with the `git` binary; outside a repository every answer is empty.
#[derive(Debug, Clone)]
pub struct LocalGit {
    pub repo_dir: PathBuf,
}

impl LocalGit {
    pub fn new(repo_dir: impl Into<PathBuf>) -> Self {
        Self {
            repo_dir: repo_dir.into(),
        }
    }

    fn run(&self, args: &[&str]) -> Option<String> {
        let output = Command::new("git")
            .arg("-C")
            .arg(&self.repo_dir)
            .args(args)
            .output()
            .ok()?;
        output
            .status
            .success()
            .then(|| String::from_utf8(output.stdout).ok())
            .flatten()
    }

    fn line(&self, args: &[&str]) -> Option<String> {
        self.run(args)
            .map(|out| out.trim().to_owned())
            .filter(|line| !line.is_empty())
    }
}

impl GitHistory for LocalGit {
    fn current_info(&self) -> GitInfo {
        GitInfo {
            commit: self.line(&["rev-parse", "HEAD"]),
            branch: self
                .line(&["rev-parse", "--abbrev-ref", "HEAD"])
                .filter(|branch| branch != "HEAD"),
            pr: None,
            repo: None,
            pr_head_sha: None,
        }
    }

    fn first_parent_ancestors(&self, limit: usize) -> Vec<String> {
        let limit = limit.to_string();
        self.run(&["rev-list", "--first-parent", "-n", &limit, "HEAD"])
            .map(|out| out.lines().map(str::to_owned).collect())
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &std::path::Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }

    #[test]
    fn outside_a_repository_everything_is_empty() {
        let dir = tempfile::tempdir().unwrap();
        let git = LocalGit::new(dir.path());
        assert_eq!(git.current_info(), GitInfo::default());
        assert!(git.first_parent_ancestors(10).is_empty());
    }

    #[test]
    fn reads_head_branch_and_first_parent_chain() {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q", "-b", "trunk"]);
        for msg in ["one", "two", "three"] {
            git(dir.path(), &["commit", "-q", "--allow-empty", "-m", msg]);
        }
        let git = LocalGit::new(dir.path());
        let info = git.current_info();
        assert_eq!(info.branch.as_deref(), Some("trunk"));
        let chain = git.first_parent_ancestors(200);
        assert_eq!(chain.len(), 3);
        assert_eq!(Some(&chain[0]), info.commit.as_ref());
        assert_eq!(git.first_parent_ancestors(2), chain[..2]);
    }
}
