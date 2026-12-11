import {
  Errored,
  For,
  Loading,
  Show,
  createMemo,
  createSignal,
  onSettled,
  refresh,
} from "solid-js";
import { useNavigate } from "@solidjs/router";
import { api, type ProjectSummary } from "../api";
import { StatusPill, relativeTime } from "../components/StatusPill";
import { useApp } from "../context";

export default function ProjectsPage() {
  const navigate = useNavigate();
  const app = useApp();
  const [search, setSearch] = createSignal("");
  const data = createMemo(() => {
    app.authVersion();
    return api.listProjects();
  });

  // Redirect legacy v0.2.0 /#build=<ULID> URLs to the multi-repo route.
  onSettled(() => {
    const hash = window.location.hash || "";
    const m = /^#build=([0-9A-HJKMNP-TV-Z]{26})$/i.exec(hash);
    if (!m) return;
    void api
      .resolveLegacyBuild(m[1]!)
      .then((res) => {
        navigate(
          `/projects/${encodeURIComponent(res.owner)}/${encodeURIComponent(res.name)}/builds/${encodeURIComponent(res.build_id)}`,
          { replace: true },
        );
      })
      .catch(() => {
        // Leave user on directory if build no longer resolves.
      });
  });

  const filtered = createMemo<ProjectSummary[]>(() => {
    const q = search().trim().toLowerCase();
    const list = data().projects;
    if (!q) return list;
    return list.filter((p) => p.full_name.toLowerCase().includes(q));
  });

  return (
    <main class="page-container">
      <div class="page-header">
        <div>
          <h1 class="page-title">Projects</h1>
          <p class="page-subtitle">
            Visual regression builds synced with GitHub Check Runs across your connected repositories.
          </p>
        </div>
        <div class="page-actions">
          <input
            type="search"
            class="input input-search"
            placeholder="Filter repositories..."
            value={search()}
            onInput={(e) => setSearch(e.currentTarget.value)}
          />
          <a href="/connect" class="btn btn-primary">
            + Connect repository
          </a>
        </div>
      </div>

      <Errored
        fallback={(err, reset) => (
          <div class="error-banner">
            <div>
              <strong>Could not load projects</strong>
              <p class="muted">{String(err())}</p>
            </div>
            <button
              type="button"
              class="btn btn-secondary btn-sm"
              onClick={() => {
                refresh(data);
                reset();
              }}
            >
              Retry
            </button>
          </div>
        )}
      >
        <Loading fallback={<div class="grid-skeleton"><div class="card skeleton" /><div class="card skeleton" /><div class="card skeleton" /></div>}>
          <Show
            when={data().projects.length > 0}
            fallback={
              <section class="empty-hero">
                <div class="empty-hero-badge">Zero-config Storybook visual diffs</div>
                <h2>Connect your first repository</h2>
                <p class="muted">
                  Install the Storydiff GitHub App, copy a single <code>STORYDIFF_PROJECT_TOKEN</code> secret,
                  and get yellow pending Check Runs that turn green the moment you approve diffs.
                </p>
                <div class="steps-row">
                  <div class="step-card">
                    <span class="step-num">1</span>
                    <h3>Install GitHub App</h3>
                    <p class="muted">Grants native yellow in-progress Check Runs and sticky PR tables.</p>
                  </div>
                  <div class="step-card">
                    <span class="step-num">2</span>
                    <h3>Add 5-line Action</h3>
                    <p class="muted">No AWS keys or S3 buckets needed — snapshots stream directly to Cloud.</p>
                  </div>
                  <div class="step-card">
                    <span class="step-num">3</span>
                    <h3>Click Details &amp; Approve</h3>
                    <p class="muted">Inspect diffs in 4 modes and flip the PR check green in one click.</p>
                  </div>
                </div>
                <a href="/connect" class="btn btn-primary btn-lg">
                  Connect a repository
                </a>
              </section>
            }
          >
            <Show
              when={filtered().length > 0}
              fallback={<p class="muted center-note">No repositories match "{search()}".</p>}
            >
              <div class="project-grid">
                <For each={filtered()}>
                  {(project) => (
                    <a
                      href={`/projects/${encodeURIComponent(project.owner)}/${encodeURIComponent(project.name)}`}
                      class="project-card"
                    >
                      <div class="project-card-top">
                        <div>
                          <div class="project-owner">{project.owner}</div>
                          <div class="project-name">{project.name}</div>
                        </div>
                        <div class="project-badges">
                          <Show when={project.is_private}>
                            <span class="chip chip-muted">private</span>
                          </Show>
                          <Show when={project.latest_build}>
                            {(b) => <StatusPill status={b().status} compact />}
                          </Show>
                        </div>
                      </div>

                      <Show
                        when={project.latest_build}
                        fallback={
                          <div class="project-card-meta muted">
                            Waiting for first CI build &middot; token <code class="mono">{project.token_prefix}...</code>
                          </div>
                        }
                      >
                        {(b) => (
                          <div class="project-card-footer">
                            <div class="meta-row">
                              <Show when={b().pr_number}>
                                {(pr) => <span class="chip chip-accent">PR #{pr()}</span>}
                              </Show>
                              <Show when={b().branch}>
                                {(br) => <span class="mono truncate">{br()}</span>}
                              </Show>
                            </div>
                            <div class="meta-row meta-spread">
                              <span class="muted">
                                <Show when={b().counts}>
                                  {(c) => (
                                    <>
                                      {c().changed + c().new + c().removed} changed / {c().total} total
                                    </>
                                  )}
                                </Show>
                              </span>
                              <span class="muted">{relativeTime(b().created_at)}</span>
                            </div>
                          </div>
                        )}
                      </Show>
                    </a>
                  )}
                </For>
              </div>
            </Show>
          </Show>
        </Loading>
      </Errored>
    </main>
  );
}
