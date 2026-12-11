CREATE TABLE IF NOT EXISTS users (
  github_id INTEGER PRIMARY KEY,
  login TEXT NOT NULL,
  name TEXT,
  avatar_url TEXT,
  updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS sessions (
  id_hash TEXT PRIMARY KEY,
  user_id INTEGER NOT NULL REFERENCES users(github_id) ON DELETE CASCADE,
  gh_token_enc TEXT NOT NULL,
  gh_refresh_enc TEXT,
  gh_token_expires_at INTEGER,
  expires_at INTEGER NOT NULL,
  created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_sessions_user ON sessions(user_id);
CREATE INDEX IF NOT EXISTS idx_sessions_expires ON sessions(expires_at);

CREATE TABLE IF NOT EXISTS installations (
  installation_id INTEGER PRIMARY KEY,
  account_login TEXT NOT NULL,
  account_type TEXT NOT NULL,
  avatar_url TEXT,
  suspended_at TEXT,
  updated_at TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS projects (
  id TEXT PRIMARY KEY,
  github_repo_id INTEGER NOT NULL UNIQUE,
  owner TEXT NOT NULL,
  name TEXT NOT NULL,
  full_name TEXT NOT NULL,
  is_private INTEGER NOT NULL DEFAULT 0,
  visibility_checked_at INTEGER NOT NULL DEFAULT 0,
  default_branch TEXT NOT NULL DEFAULT 'main',
  installation_id INTEGER,
  storage_prefix TEXT NOT NULL UNIQUE,
  token_hash TEXT NOT NULL UNIQUE,
  token_prefix TEXT NOT NULL,
  check_context TEXT NOT NULL DEFAULT 'storydiff',
  created_by INTEGER REFERENCES users(github_id),
  created_at TEXT NOT NULL
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_projects_full_name_ci ON projects(LOWER(full_name));
CREATE INDEX IF NOT EXISTS idx_projects_installation ON projects(installation_id);

CREATE TABLE IF NOT EXISTS builds (
  project_id TEXT NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
  build_id TEXT NOT NULL,
  created_at TEXT NOT NULL,
  branch TEXT,
  commit_sha TEXT,
  pr_number INTEGER,
  pr_head_sha TEXT,
  baseline_id TEXT,
  status TEXT NOT NULL,
  counts_json TEXT NOT NULL,
  duration_ms INTEGER,
  review_count INTEGER NOT NULL DEFAULT 0,
  last_review_id TEXT NOT NULL DEFAULT '',
  complete INTEGER NOT NULL DEFAULT 0,
  check_run_id INTEGER,
  comment_id INTEGER,
  github_sync_status TEXT,
  github_sync_error TEXT,
  updated_at TEXT NOT NULL,
  PRIMARY KEY (project_id, build_id)
);

CREATE INDEX IF NOT EXISTS idx_builds_project_created ON builds(project_id, build_id DESC);
CREATE INDEX IF NOT EXISTS idx_builds_project_status ON builds(project_id, status, build_id DESC);
CREATE INDEX IF NOT EXISTS idx_builds_project_pr ON builds(project_id, pr_number, build_id DESC);
