import {
  Errored,
  For,
  Loading,
  Show,
  createEffect,
  createMemo,
  createSignal,
  onSettled,
  refresh,
} from "solid-js";
import { useLocation } from "@solidjs/router";
import {
  api,
  workflowYamlSnippet,
  type ConnectProjectResponse,
  type ConnectableRepo,
} from "../api";
import { useApp } from "../context";

export default function ConnectPage() {
  const app = useApp();
  const location = useLocation();
  const [search, setSearch] = createSignal("");
  const [connecting, setConnecting] = createSignal<string | null>(null);
  const [created, setCreated] = createSignal<ConnectProjectResponse | null>(null);
  const [copiedKey, setCopiedKey] = createSignal<string | null>(null);

  createEffect(
    () => app.authVersion(),
    () => {
      setCreated(null);
    },
    { defer: true },
  );

  onSettled(() => {
    const params = new URLSearchParams(location.search);
    if (params.get("installed") === "1") {
      app.pushToast({
        kind: "success",
        title: "GitHub App installed",
        detail: "Select a repository below to generate its STORYDIFF_PROJECT_TOKEN.",
      });
    }
  });

  const copyText = async (key: string, text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      setCopiedKey(key);
      app.pushToast({ kind: "info", title: "Copied to clipboard" });
      window.setTimeout(() => {
        if (copiedKey() === key) setCopiedKey(null);
      }, 2200);
    } catch {
      app.pushToast({ kind: "error", title: "Clipboard write failed" });
    }
  };

  return (
    <main class="page-container page-narrow">
      <div class="page-header">
        <div>
          <h1 class="page-title">Connect repository</h1>
          <p class="page-subtitle">
            Install the Storydiff GitHub App on repositories you maintain, then connect them for one-click CI setup.
          </p>
        </div>
      </div>

      <Show when={created()}>
        {(res) => (
          <section class="onboarding-card">
            <div class="onboarding-head">
              <div>
                <span class="chip chip-green">Connected</span>
                <h2>{res().project.full_name}</h2>
              </div>
              <a
                href={`/projects/${encodeURIComponent(res().project.owner)}/${encodeURIComponent(res().project.name)}`}
                class="btn btn-primary"
              >
                Open project &rarr;
              </a>
            </div>

            <div class="token-box">
              <div class="token-box-head">
                <div>
                  <strong>1. Add repository secret <code>STORYDIFF_PROJECT_TOKEN</code></strong>
                  <p class="muted">
                    Shown once. Save it under GitHub Settings &rarr; Secrets and variables &rarr; Actions.
                  </p>
                </div>
                <div class="token-box-actions">
                  <a
                    href={`https://github.com/${encodeURIComponent(res().project.owner)}/${encodeURIComponent(res().project.name)}/settings/secrets/actions/new`}
                    target="_blank"
                    rel="noreferrer"
                    class="btn btn-secondary btn-sm"
                  >
                    Open GitHub Secrets
                  </a>
                  <button
                    type="button"
                    class="btn btn-primary btn-sm"
                    onClick={() => void copyText("token", res().project_token)}
                  >
                    {copiedKey() === "token" ? "Copied" : "Copy token"}
                  </button>
                </div>
              </div>
              <pre class="code-block mono">{res().project_token}</pre>
            </div>

            <div class="token-box">
              <div class="token-box-head">
                <div>
                  <strong>2. Add <code>.github/workflows/storydiff.yml</code></strong>
                  <p class="muted">
                    Captures Storybook on push to main and pull requests, then posts a native yellow Check Run.
                  </p>
                </div>
                <button
                  type="button"
                  class="btn btn-secondary btn-sm"
                  onClick={() => void copyText("yaml", workflowYamlSnippet(res().cloud_url))}
                >
                  {copiedKey() === "yaml" ? "Copied" : "Copy YAML"}
                </button>
              </div>
              <pre class="code-block mono">{workflowYamlSnippet(res().cloud_url)}</pre>
            </div>
          </section>
        )}
      </Show>

      <Loading fallback={<div class="card skeleton" style={{ height: "180px" }} />}>
        <Show
          when={app.me().user}
          fallback={
            <section class="empty-hero">
              <h2>Sign in with GitHub first</h2>
              <p class="muted">
                Storydiff verifies your GitHub repository permissions so only maintainers can connect repos and approve diffs.
              </p>
              <a href="/auth/github?next=%2Fconnect" target="_self" class="btn btn-primary btn-lg">
                Sign in with GitHub
              </a>
            </section>
          }
        >
          <AvailableReposPanel
            search={search()}
            onSearch={setSearch}
            connecting={connecting()}
            onConnect={async (repo) => {
              setConnecting(repo.full_name);
              try {
                const res = await api.connectProject(repo.owner, repo.name);
                setCreated(res);
                app.pushToast({
                  kind: "success",
                  title: `Connected ${repo.full_name}`,
                  detail: "Copy your STORYDIFF_PROJECT_TOKEN above.",
                });
                return true;
              } catch (err) {
                app.pushToast({
                  kind: "error",
                  title: `Could not connect ${repo.full_name}`,
                  detail: err instanceof Error ? err.message : String(err),
                });
                return false;
              } finally {
                setConnecting(null);
              }
            }}
          />
        </Show>
      </Loading>
    </main>
  );
}

function AvailableReposPanel(props: {
  search: string;
  onSearch: (v: string) => void;
  connecting: string | null;
  onConnect: (repo: ConnectableRepo) => Promise<boolean>;
}) {
  const reposData = createMemo(() => api.availableRepos());

  const filtered = createMemo(() => {
    const q = props.search.trim().toLowerCase();
    const list = reposData().repos;
    if (!q) return list;
    return list.filter((r) => r.full_name.toLowerCase().includes(q));
  });

  return (
    <Errored
      fallback={(err, reset) => (
        <div class="error-banner">
          <div>
            <strong>Could not load GitHub repositories</strong>
            <p class="muted">{String(err())}</p>
          </div>
          <button
            type="button"
            class="btn btn-secondary btn-sm"
            onClick={() => {
              refresh(reposData);
              reset();
            }}
          >
            Retry
          </button>
        </div>
      )}
    >
      <Loading fallback={<div class="card skeleton" style={{ height: "220px" }} />}>
        <section class="panel">
          <div class="panel-head">
            <input
              type="search"
              class="input input-search"
              placeholder="Search your GitHub repositories..."
              value={props.search}
              onInput={(e) => props.onSearch(e.currentTarget.value)}
            />
            <div class="panel-head-actions">
              <Show when={reposData().install_url}>
                {(url) => (
                  <a href={url()} target="_blank" rel="noreferrer" class="btn btn-secondary btn-sm">
                    Install / Configure GitHub App
                  </a>
                )}
              </Show>
              <button
                type="button"
                class="btn btn-ghost btn-sm"
                onClick={() => refresh(reposData)}
              >
                Refresh
              </button>
            </div>
          </div>

          <Show
            when={filtered().length > 0}
            fallback={
              <div class="empty-table">
                <p class="muted">
                  No repositories found yet. Click <strong>Install / Configure GitHub App</strong> above to grant access to a repo.
                </p>
              </div>
            }
          >
            <div class="repo-list">
              <For each={filtered()}>
                {(repo) => (
                  <div class="repo-row">
                    <div class="repo-row-info">
                      <div class="repo-row-title">
                        <span class="mono">{repo.full_name}</span>
                        <Show when={repo.private}>
                          <span class="chip chip-muted">private</span>
                        </Show>
                        <Show
                          when={repo.installed}
                          fallback={<span class="chip chip-amber">App not installed</span>}
                        >
                          <span class="chip chip-green">App installed</span>
                        </Show>
                      </div>
                      <div class="muted text-xs">default branch: {repo.default_branch}</div>
                    </div>

                    <div class="repo-row-action">
                      <Show
                        when={!repo.connected}
                        fallback={
                          <a
                            href={`/projects/${encodeURIComponent(repo.owner)}/${encodeURIComponent(repo.name)}`}
                            class="btn btn-ghost btn-sm"
                          >
                            View project &rarr;
                          </a>
                        }
                      >
                        <Show
                          when={repo.installed || !reposData().install_url}
                          fallback={
                            <a
                              href={reposData().install_url!}
                              target="_blank"
                              rel="noreferrer"
                              class="btn btn-secondary btn-sm"
                            >
                              Install App
                            </a>
                          }
                        >
                          <button
                            type="button"
                            class="btn btn-primary btn-sm"
                            disabled={props.connecting === repo.full_name}
                            onClick={async () => {
                              const ok = await props.onConnect(repo);
                              if (ok) refresh(reposData);
                            }}
                          >
                            {props.connecting === repo.full_name ? "Connecting..." : "Connect"}
                          </button>
                        </Show>
                      </Show>
                    </div>
                  </div>
                )}
              </For>
            </div>
          </Show>
        </section>
      </Loading>
    </Errored>
  );
}
