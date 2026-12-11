import {
  Errored,
  For,
  Loading,
  Show,
  createEffect,
  createMemo,
  createSignal,
  refresh,
} from "solid-js";
import { useNavigate, useParams } from "@solidjs/router";
import { api, workflowYamlSnippet, type BuildListItem } from "../api";
import { StatusPill, formatDuration, relativeTime } from "../components/StatusPill";
import { useApp } from "../context";

const STATUS_TABS = ["all", "pending", "accepted", "passed", "rejected", "failed"] as const;

export default function ProjectBuildsPage() {
  const params = useParams();
  const navigate = useNavigate();
  const app = useApp();

  const owner = createMemo(() => params.owner ?? "");
  const repo = createMemo(() => params.repo ?? "");

  const [statusFilter, setStatusFilter] = createSignal<string>("all");
  const [branchDraft, setBranchDraft] = createSignal("");
  const [branchFilter, setBranchFilter] = createSignal("");
  const [settingsOpen, setSettingsOpen] = createSignal(false);
  const [rotatedToken, setRotatedToken] = createSignal<string | null>(null);
  const [busyAction, setBusyAction] = createSignal<string | null>(null);

  const projectData = createMemo(() => {
    app.authVersion();
    return api.getProject(owner(), repo());
  });
  const buildsData = createMemo(() => {
    app.authVersion();
    return api.listBuilds(owner(), repo(), {
      status: statusFilter(),
      branch: branchFilter() || undefined,
    });
  });

  // Clear any revealed token or open settings dialog when the user signs out.
  createEffect(
    () => app.authVersion(),
    () => {
      setRotatedToken(null);
      setSettingsOpen(false);
    },
    { defer: true },
  );

  const copyText = async (text: string) => {
    try {
      await navigator.clipboard.writeText(text);
      app.pushToast({ kind: "info", title: "Copied to clipboard" });
    } catch {
      app.pushToast({ kind: "error", title: "Clipboard write failed" });
    }
  };

  const handleSync = async () => {
    setBusyAction("sync");
    try {
      const res = await api.syncProject(owner(), repo());
      refresh(projectData);
      refresh(buildsData);
      app.pushToast({
        kind: "success",
        title: "Synced repository",
        detail: `Indexed ${res.synced} build${res.synced === 1 ? "" : "s"} from R2.`,
      });
    } catch (err) {
      app.pushToast({
        kind: "error",
        title: "Sync failed",
        detail: err instanceof Error ? err.message : String(err),
      });
    } finally {
      setBusyAction(null);
    }
  };

  const handleRotate = async () => {
    setBusyAction("rotate");
    try {
      const res = await api.rotateToken(owner(), repo());
      setRotatedToken(res.project_token);
      refresh(projectData);
      app.pushToast({
        kind: "success",
        title: "Project token rotated",
        detail: "Update STORYDIFF_PROJECT_TOKEN in GitHub Actions secrets.",
      });
    } catch (err) {
      app.pushToast({
        kind: "error",
        title: "Token rotation failed",
        detail: err instanceof Error ? err.message : String(err),
      });
    } finally {
      setBusyAction(null);
    }
  };

  const handleDelete = async () => {
    setBusyAction("delete");
    try {
      await api.deleteProject(owner(), repo());
      app.pushToast({ kind: "info", title: `Disconnected ${owner()}/${repo()}` });
      navigate("/", { replace: true });
    } catch (err) {
      app.pushToast({
        kind: "error",
        title: "Could not disconnect project",
        detail: err instanceof Error ? err.message : String(err),
      });
    } finally {
      setBusyAction(null);
    }
  };

  return (
    <main class="page-container">
      <Errored
        fallback={(err, reset) => (
          <div class="error-banner">
            <div>
              <strong>Could not load project {owner()}/{repo()}</strong>
              <p class="muted">{String(err())}</p>
            </div>
            <div class="row-gap">
              <a href="/" class="btn btn-ghost btn-sm">
                Back to projects
              </a>
              <button
                type="button"
                class="btn btn-secondary btn-sm"
                onClick={() => {
                  refresh(projectData);
                  refresh(buildsData);
                  reset();
                }}
              >
                Retry
              </button>
            </div>
          </div>
        )}
      >
        <Loading fallback={<div class="card skeleton" style={{ height: "140px" }} />}>
          <div class="page-header">
            <div>
              <div class="title-row">
                <h1 class="page-title">{projectData().project.full_name}</h1>
                <Show when={projectData().project.is_private}>
                  <span class="chip chip-muted">private</span>
                </Show>
                <Show
                  when={projectData().project.installation_id}
                  fallback={<span class="chip chip-amber">GitHub App not linked</span>}
                >
                  <span class="chip chip-green">GitHub App active</span>
                </Show>
              </div>
              <p class="page-subtitle">
                Default branch <code class="mono">{projectData().project.default_branch}</code> &middot; Check name{" "}
                <code class="mono">{projectData().project.check_context}</code>
              </p>
            </div>

            <div class="page-actions">
              <a
                href={`https://github.com/${encodeURIComponent(owner())}/${encodeURIComponent(repo())}`}
                target="_blank"
                rel="noreferrer"
                class="btn btn-ghost btn-sm"
              >
                GitHub &nearr;
              </a>
              <Show when={projectData().permissions.canReview}>
                <button
                  type="button"
                  class="btn btn-secondary btn-sm"
                  disabled={busyAction() === "sync"}
                  onClick={() => void handleSync()}
                >
                  {busyAction() === "sync" ? "Syncing..." : "Sync R2"}
                </button>
              </Show>
              <button
                type="button"
                class="btn btn-secondary btn-sm"
                onClick={() => {
                  setRotatedToken(null);
                  setSettingsOpen(true);
                }}
              >
                Setup &amp; settings
              </button>
            </div>
          </div>

          <div class="filter-bar">
            <div class="segmented segmented-sm">
              <For each={STATUS_TABS}>
                {(tab) => (
                  <button
                    type="button"
                    class={["seg-btn", { active: statusFilter() === tab }]}
                    onClick={() => setStatusFilter(tab)}
                  >
                    {tab}
                  </button>
                )}
              </For>
            </div>

            <form
              class="branch-filter-form"
              onSubmit={(e) => {
                e.preventDefault();
                setBranchFilter(branchDraft().trim());
              }}
            >
              <input
                type="text"
                class="input input-sm"
                placeholder="Filter by exact branch..."
                value={branchDraft()}
                onInput={(e) => setBranchDraft(e.currentTarget.value)}
              />
              <Show when={branchFilter()}>
                <button
                  type="button"
                  class="btn btn-ghost btn-xs"
                  onClick={() => {
                    setBranchDraft("");
                    setBranchFilter("");
                  }}
                >
                  Clear
                </button>
              </Show>
            </form>
          </div>

          <Loading fallback={<div class="card skeleton" style={{ height: "260px" }} />}>
            <Show
              when={buildsData().builds.length > 0}
              fallback={
                <section class="panel empty-table">
                  <h3>No builds yet</h3>
                  <p class="muted">
                    Push a branch or open a pull request with the Storydiff GitHub Action configured to see visual builds here.
                  </p>
                  <button
                    type="button"
                    class="btn btn-primary btn-sm"
                    onClick={() => setSettingsOpen(true)}
                  >
                    View workflow setup
                  </button>
                </section>
              }
            >
              <div class="builds-list">
                <For each={buildsData().builds}>
                  {(build) => <BuildRowCard owner={owner()} repo={repo()} build={build} />}
                </For>
              </div>
            </Show>
          </Loading>

          <Show when={settingsOpen()}>
            <div class="modal-backdrop" onClick={() => setSettingsOpen(false)}>
              <div class="modal modal-lg" onClick={(e) => e.stopPropagation()}>
                <div class="modal-head">
                  <h2>Project setup &amp; settings</h2>
                  <button
                    type="button"
                    class="btn btn-ghost btn-xs"
                    onClick={() => setSettingsOpen(false)}
                  >
                    Close
                  </button>
                </div>

                <div class="modal-body stack-md">
                  <div>
                    <strong>GitHub Actions workflow</strong>
                    <p class="muted text-sm">
                      Save as <code>.github/workflows/storydiff.yml</code> and configure repository secret{" "}
                      <code>STORYDIFF_PROJECT_TOKEN</code>.
                    </p>
                    <pre class="code-block mono">
                      {workflowYamlSnippet(projectData().cloud_url)}
                    </pre>
                    <button
                      type="button"
                      class="btn btn-secondary btn-sm"
                      onClick={() => void copyText(workflowYamlSnippet(projectData().cloud_url))}
                    >
                      Copy YAML
                    </button>
                  </div>

                  <Show when={projectData().permissions.canManage}>
                    <div class="divider" />
                    <div class="setting-row">
                      <div>
                        <strong>Project token</strong>
                        <p class="muted text-sm">
                          Active prefix <code class="mono">{projectData().project.token_prefix}...</code>. Rotating immediately invalidates the old CI token.
                        </p>
                      </div>
                      <button
                        type="button"
                        class="btn btn-secondary btn-sm"
                        disabled={busyAction() === "rotate"}
                        onClick={() => void handleRotate()}
                      >
                        {busyAction() === "rotate" ? "Rotating..." : "Rotate token"}
                      </button>
                    </div>

                    <Show when={rotatedToken()}>
                      {(tok) => (
                        <div class="token-reveal">
                          <div class="token-reveal-head">
                            <strong>New STORYDIFF_PROJECT_TOKEN (shown once)</strong>
                            <button
                              type="button"
                              class="btn btn-primary btn-xs"
                              onClick={() => void copyText(tok())}
                            >
                              Copy
                            </button>
                          </div>
                          <pre class="code-block mono">{tok()}</pre>
                        </div>
                      )}
                    </Show>

                    <Show when={projectData().install_url && !projectData().project.installation_id}>
                      <div class="divider" />
                      <div class="setting-row">
                        <div>
                          <strong>Install Storydiff GitHub App</strong>
                          <p class="muted text-sm">
                            Required for native yellow in-progress Check Runs and automatic PR comment updates.
                          </p>
                        </div>
                        <a
                          href={projectData().install_url!}
                          target="_blank"
                          rel="noreferrer"
                          class="btn btn-primary btn-sm"
                        >
                          Install App
                        </a>
                      </div>
                    </Show>

                    <div class="divider" />
                    <div class="setting-row">
                      <div>
                        <strong class="text-danger">Disconnect repository</strong>
                        <p class="muted text-sm">
                          Removes the project index and revokes its ingest token. Existing R2 objects remain untouched.
                        </p>
                      </div>
                      <button
                        type="button"
                        class="btn btn-danger btn-sm"
                        disabled={busyAction() === "delete"}
                        onClick={() => void handleDelete()}
                      >
                        {busyAction() === "delete" ? "Disconnecting..." : "Disconnect"}
                      </button>
                    </div>
                  </Show>
                </div>
              </div>
            </div>
          </Show>
        </Loading>
      </Errored>
    </main>
  );
}

function BuildRowCard(props: { owner: string; repo: string; build: BuildListItem }) {
  const diffCount = () =>
    (props.build.counts.changed ?? 0) +
    (props.build.counts.new ?? 0) +
    (props.build.counts.removed ?? 0);

  return (
    <a
      href={`/projects/${encodeURIComponent(props.owner)}/${encodeURIComponent(props.repo)}/builds/${encodeURIComponent(props.build.id)}`}
      class="build-row"
    >
      <div class="build-row-left">
        <StatusPill status={props.build.status} />
        <div class="build-row-meta">
          <div class="build-row-title">
            <Show when={props.build.pr_number}>
              {(pr) => <span class="chip chip-accent">PR #{pr()}</span>}
            </Show>
            <span class="mono">{props.build.branch || "detached"}</span>
            <Show when={props.build.pr_head_sha || props.build.commit_sha}>
              {(sha) => <span class="mono muted">{sha().slice(0, 7)}</span>}
            </Show>
          </div>
          <div class="muted text-xs mono">
            Build {props.build.id} &middot; {relativeTime(props.build.created_at)} &middot;{" "}
            {formatDuration(props.build.duration_ms)}
          </div>
        </div>
      </div>

      <div class="build-row-counts">
        <Show when={diffCount() > 0}>
          <span class="chip chip-amber">{diffCount()} changed</span>
        </Show>
        <Show when={(props.build.counts.errored ?? 0) > 0}>
          <span class="chip chip-red">{props.build.counts.errored} errored</span>
        </Show>
        <span class="chip chip-muted">{props.build.counts.total ?? 0} total</span>
        <Show when={props.build.review_count > 0}>
          <span class="muted text-xs">{props.build.review_count} reviews</span>
        </Show>
      </div>
    </a>
  );
}
