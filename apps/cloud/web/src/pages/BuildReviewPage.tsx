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
import { useLocation, useParams } from "@solidjs/router";
import {
  api,
  type BuildDetailResponse,
  type Decision,
  type GithubSyncResult,
  type ReviewRow,
} from "../api";
import { DiffViewer, type ViewMode } from "../components/DiffViewer";
import {
  DecisionBadge,
  StatusPill,
  VerdictChip,
  formatDuration,
  relativeTime,
} from "../components/StatusPill";
import { useApp } from "../context";

type RowFilter = "pending" | "changed" | "all" | "unchanged";

function priorityOf(row: ReviewRow): number {
  if (row.verdict.kind === "errored") return 0;
  if (row.decision === "pending") return 1;
  if (row.decision === "rejected") return 2;
  if (row.decision === "accepted") return 3;
  if (row.verdict.kind === "skipped") return 5;
  return 4;
}

export default function BuildReviewPage() {
  const params = useParams();
  const app = useApp();

  const owner = createMemo(() => params.owner ?? "");
  const repo = createMemo(() => params.repo ?? "");
  const buildId = createMemo(() => params.buildId ?? "");

  const buildQuery = createMemo(() => {
    app.authVersion();
    return api.getBuild(owner(), repo(), buildId());
  });

  return (
    <Errored
      fallback={(err, reset) => (
        <main class="page-container">
          <div class="error-banner">
            <div>
              <strong>Could not load build {buildId()}</strong>
              <p class="muted">{String(err())}</p>
            </div>
            <div class="row-gap">
              <a
                href={`/projects/${encodeURIComponent(owner())}/${encodeURIComponent(repo())}`}
                class="btn btn-ghost btn-sm"
              >
                Back to builds
              </a>
              <button
                type="button"
                class="btn btn-secondary btn-sm"
                onClick={() => {
                  refresh(buildQuery);
                  reset();
                }}
              >
                Retry
              </button>
            </div>
          </div>
        </main>
      )}
    >
      <Loading
        on={`${owner()}/${repo()}/${buildId()}`}
        fallback={
          <main class="page-container">
            <div class="card skeleton" style={{ height: "75vh" }} />
          </main>
        }
      >
        <BuildStudio
          owner={owner()}
          repo={repo()}
          buildId={buildId()}
          loaded={buildQuery()}
          onRefresh={() => refresh(buildQuery)}
        />
      </Loading>
    </Errored>
  );
}

function BuildStudio(props: {
  owner: string;
  repo: string;
  buildId: string;
  loaded: BuildDetailResponse;
  onRefresh: () => void;
}) {
  const location = useLocation();
  const app = useApp();

  // Temporary patched override while refresh(buildQuery) is in flight; cleared as soon as props.loaded catches up.
  const [override, setOverride] = createSignal<{
    key: string;
    lastReviewId: string;
    detail: BuildDetailResponse;
  } | null>(null);

  const routeKey = createMemo(() => `${props.owner}/${props.repo}/${props.buildId}`);

  const loadedLastReviewId = createMemo(() => {
    const list = props.loaded.reviews;
    return list.length > 0 ? list[list.length - 1]!.id : "";
  });

  const detail = createMemo<BuildDetailResponse>(() => {
    const ov = override();
    if (ov && ov.key === routeKey() && loadedLastReviewId() < ov.lastReviewId) {
      return ov.detail;
    }
    return props.loaded;
  });

  // Clear local override once the refreshed server query catches up or the user signs out.
  createEffect(
    () => ({ key: routeKey(), rev: loadedLastReviewId(), auth: app.authVersion() }),
    ({ key, rev }) => {
      const ov = override();
      if (ov && (ov.key !== key || rev >= ov.lastReviewId)) {
        setOverride(null);
      }
    },
  );

  const [filter, setFilter] = createSignal<RowFilter>("changed");
  const [search, setSearch] = createSignal("");
  const [selectedKey, setSelectedKey] = createSignal<string | null>(null);
  const [mode, setMode] = createSignal<ViewMode>("side");
  const [comment, setComment] = createSignal("");
  const [busy, setBusy] = createSignal(false);
  const [historyOpen, setHistoryOpen] = createSignal(false);
  const [helpOpen, setHelpOpen] = createSignal(false);
  const [acceptAllOpen, setAcceptAllOpen] = createSignal(false);
  const [lastSync, setLastSync] = createSignal<GithubSyncResult | null>(null);

  let searchInputEl: HTMLInputElement | undefined;

  const sortedRows = createMemo(() => {
    const rows = detail().rows.slice();
    rows.sort((a, b) => {
      const p = priorityOf(a) - priorityOf(b);
      return p !== 0 ? p : a.key.localeCompare(b.key);
    });
    return rows;
  });

  const pendingRows = createMemo(() =>
    sortedRows().filter((r) => r.needs_review && r.decision === "pending"),
  );
  const changedRows = createMemo(() =>
    sortedRows().filter((r) => r.verdict.kind !== "unchanged" && r.verdict.kind !== "skipped"),
  );

  // Reset local state when switching builds and auto-select "all" if there are zero changed snapshots.
  createEffect(
    () => ({ key: routeKey(), changed: changedRows().length, total: sortedRows().length }),
    ({ key, changed, total }, prev) => {
      if (!prev || prev.key !== key) {
        setSelectedKey(null);
        setComment("");
        setLastSync(null);
        setHistoryOpen(false);
        setAcceptAllOpen(false);
        setFilter(total > 0 && changed === 0 ? "all" : "changed");
      }
    },
  );

  const visibleRows = createMemo(() => {
    const f = filter();
    const q = search().trim().toLowerCase();
    let list = sortedRows();
    if (f === "pending") list = list.filter((r) => r.decision === "pending");
    else if (f === "changed")
      list = list.filter((r) => r.verdict.kind !== "unchanged" && r.verdict.kind !== "skipped");
    else if (f === "unchanged") list = list.filter((r) => r.verdict.kind === "unchanged");
    if (q) {
      list = list.filter(
        (r) =>
          r.story_id.toLowerCase().includes(q) ||
          r.title.toLowerCase().includes(q) ||
          r.name.toLowerCase().includes(q) ||
          r.mode.toLowerCase().includes(q),
      );
    }
    return list;
  });

  const selectedRow = createMemo<ReviewRow | null>(() => {
    const list = visibleRows();
    if (list.length === 0) return sortedRows()[0] ?? null;
    const key = selectedKey();
    if (key) {
      const match = list.find((r) => r.key === key);
      if (match) return match;
    }
    return list[0] ?? null;
  });

  const stepSelection = (delta: number) => {
    const list = visibleRows();
    if (list.length === 0) return;
    const cur = selectedRow();
    const idx = cur ? list.findIndex((r) => r.key === cur.key) : -1;
    const nextIdx = Math.min(list.length - 1, Math.max(0, (idx < 0 ? 0 : idx) + delta));
    const target = list[nextIdx];
    if (target) setSelectedKey(target.key);
  };

  const notifyGithubSync = (gh: GithubSyncResult, decision: Decision) => {
    setLastSync(gh);
    if (gh.synced) {
      const label = gh.mode === "check_run" ? "GitHub Check Run" : "GitHub status";
      app.pushToast({
        kind: gh.state === "success" ? "success" : gh.state === "failure" ? "warning" : "info",
        title: `Recorded ${decision}`,
        detail: `${label} updated to ${gh.state}.`,
      });
    } else if (gh.error) {
      app.pushToast({
        kind: "warning",
        title: `Saved ${decision}, GitHub sync failed`,
        detail: gh.error,
      });
    } else {
      app.pushToast({
        kind: "info",
        title: `Recorded ${decision}`,
        detail: gh.skipped_reason,
      });
    }
  };

  const runReview = async (
    decision: Decision,
    opts: { all?: boolean; keys?: string[] },
  ) => {
    if (busy()) return;
    const targetOwner = props.owner;
    const targetRepo = props.repo;
    const targetBuild = props.buildId;
    const snapshotRouteKey = `${targetOwner}/${targetRepo}/${targetBuild}`;
    const perms = detail().permissions;
    const note = comment().trim();

    setBusy(true);
    try {
      const res = await api.submitReview(targetOwner, targetRepo, targetBuild, {
        decision,
        all: opts.all,
        keys: opts.keys,
        comment: note || undefined,
      });
      if (routeKey() === snapshotRouteKey) {
        const lastRev =
          res.build.reviews.length > 0
            ? res.build.reviews[res.build.reviews.length - 1]!.id
            : res.event.id;
        setOverride({
          key: snapshotRouteKey,
          lastReviewId: lastRev,
          detail: {
            ...res.build,
            github_sync_status: res.github.synced ? "synced" : res.github.error ? "failed" : "skipped",
            github_sync_error: res.github.error ?? res.github.skipped_reason ?? null,
            permissions: perms,
          },
        });
        setComment("");
        notifyGithubSync(res.github, decision);

        if (opts.keys && opts.keys.length === 1 && decision !== "reset") {
          const nextPending = res.build.rows.find(
            (r) => r.needs_review && r.decision === "pending" && r.key !== opts.keys![0],
          );
          if (nextPending) setSelectedKey(nextPending.key);
        }
      }
      props.onRefresh();
    } catch (err) {
      app.pushToast({
        kind: "error",
        title: `Review failed (${decision})`,
        detail: err instanceof Error ? err.message : String(err),
      });
    } finally {
      setBusy(false);
    }
  };

  const reviewCurrent = (decision: Decision) => {
    const row = selectedRow();
    if (!row || !row.needs_review || !detail().permissions.canReview) return;
    void runReview(decision, { keys: [row.key] });
  };

  onSettled(() => {
    const onKeyDown = (e: KeyboardEvent) => {
      const target = e.target as HTMLElement | null;
      const inField =
        target &&
        (target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.isContentEditable);

      if (e.key === "Escape") {
        setHelpOpen(false);
        setHistoryOpen(false);
        setAcceptAllOpen(false);
        if (inField) target.blur();
        return;
      }
      if (inField || e.metaKey || e.ctrlKey || e.altKey) return;

      if (e.key === "/") {
        e.preventDefault();
        searchInputEl?.focus();
      } else if (e.key === "?") {
        e.preventDefault();
        setHelpOpen((v) => !v);
      } else if (e.key === "j" || e.key === "ArrowDown") {
        e.preventDefault();
        stepSelection(1);
      } else if (e.key === "k" || e.key === "ArrowUp") {
        e.preventDefault();
        stepSelection(-1);
      } else if (e.key === "1") {
        setMode("side");
      } else if (e.key === "2") {
        setMode("swipe");
      } else if (e.key === "3") {
        setMode("diff");
      } else if (e.key === "4") {
        setMode("onion");
      } else if ((e.key === "a" || e.key === "r" || e.key === "u") && !e.repeat) {
        e.preventDefault();
        if (e.key === "a") reviewCurrent("accept");
        else if (e.key === "r") reviewCurrent("reject");
        else reviewCurrent("reset");
      }
    };
    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  });

  const signInHref = createMemo(
    () => `/auth/github?next=${encodeURIComponent(`${location.pathname}${location.search}`)}`,
  );

  return (
    <div class="studio-shell">
      <header class="studio-header">
        <div class="studio-header-left">
          <StatusPill status={detail().status} />
          <div class="studio-meta">
            <Show when={detail().header.git.pr}>
              {(pr) => (
                <a
                  href={`https://github.com/${encodeURIComponent(props.owner)}/${encodeURIComponent(props.repo)}/pull/${pr()}`}
                  target="_blank"
                  rel="noreferrer"
                  class="chip chip-accent"
                >
                  PR #{pr()} &nearr;
                </a>
              )}
            </Show>
            <Show when={detail().header.git.branch}>
              {(br) => <span class="mono text-sm">{br()}</span>}
            </Show>
            <Show when={detail().header.git.pr_head_sha || detail().header.git.commit}>
              {(sha) => (
                <a
                  href={`https://github.com/${encodeURIComponent(props.owner)}/${encodeURIComponent(props.repo)}/commit/${sha()}`}
                  target="_blank"
                  rel="noreferrer"
                  class="mono text-xs muted"
                >
                  {sha().slice(0, 7)}
                </a>
              )}
            </Show>
            <span class="muted text-xs">
              {detail().counts.changed} changed &middot; {detail().counts.new} new &middot;{" "}
              {detail().counts.removed} removed &middot; {detail().counts.total} total &middot;{" "}
              {formatDuration(detail().summary?.duration_ms)}
            </span>
          </div>
        </div>

        <div class="studio-header-right">
          <Show when={lastSync()}>
            {(gh) => (
              <span
                class={[
                  "chip",
                  gh().synced
                    ? gh().state === "success"
                      ? "chip-green"
                      : gh().state === "failure"
                        ? "chip-red"
                        : "chip-amber"
                    : "chip-muted",
                ]}
              >
                GitHub: {gh().synced ? gh().state : "not synced"}
              </span>
            )}
          </Show>

          <Show
            when={
              detail().permissions.canReview &&
              (detail().github_sync_status === "failed" || Boolean(lastSync()?.error))
            }
          >
            <button
              type="button"
              class="btn btn-secondary btn-sm"
              disabled={busy()}
              onClick={async () => {
                setBusy(true);
                try {
                  const res = await api.syncBuildGithub(props.owner, props.repo, props.buildId);
                  setLastSync(res.github);
                  props.onRefresh();
                  app.pushToast({
                    kind: res.github.synced ? "success" : "warning",
                    title: res.github.synced ? "GitHub Check Run synced" : "GitHub sync incomplete",
                    detail: res.github.error ?? res.github.skipped_reason,
                  });
                } catch (err) {
                  app.pushToast({
                    kind: "error",
                    title: "Retry GitHub sync failed",
                    detail: err instanceof Error ? err.message : String(err),
                  });
                } finally {
                  setBusy(false);
                }
              }}
            >
              Retry GitHub sync
            </button>
          </Show>

          <Show when={detail().permissions.canReview && pendingRows().length > 0}>
            <button
              type="button"
              class="btn btn-accept btn-sm"
              disabled={busy()}
              onClick={() => setAcceptAllOpen(true)}
            >
              Accept all ({pendingRows().length})
            </button>
          </Show>

          <button
            type="button"
            class="btn btn-secondary btn-sm"
            onClick={() => setHistoryOpen(true)}
          >
            History ({detail().reviews.length})
          </button>

          <button
            type="button"
            class="btn btn-ghost btn-sm"
            title="Keyboard shortcuts (?)"
            onClick={() => setHelpOpen(true)}
          >
            ?
          </button>
        </div>
      </header>

      <div class="studio-body">
        <aside class="studio-sidebar">
          <div class="sidebar-controls">
            <input
              ref={(el) => {
                searchInputEl = el;
              }}
              type="search"
              class="input input-sm"
              placeholder="Search stories (/)..."
              value={search()}
              onInput={(e) => setSearch(e.currentTarget.value)}
            />
            <div class="filter-pills">
              <button
                type="button"
                class={["filter-pill", { active: filter() === "pending" }]}
                onClick={() => setFilter("pending")}
              >
                Pending ({pendingRows().length})
              </button>
              <button
                type="button"
                class={["filter-pill", { active: filter() === "changed" }]}
                onClick={() => setFilter("changed")}
              >
                Changed ({changedRows().length})
              </button>
              <button
                type="button"
                class={["filter-pill", { active: filter() === "all" }]}
                onClick={() => setFilter("all")}
              >
                All ({detail().rows.length})
              </button>
              <button
                type="button"
                class={["filter-pill", { active: filter() === "unchanged" }]}
                onClick={() => setFilter("unchanged")}
              >
                Same
              </button>
            </div>
          </div>

          <div class="story-list">
            <Show
              when={visibleRows().length > 0}
              fallback={<div class="empty-sidebar muted">No snapshots match this filter.</div>}
            >
              <For each={visibleRows()}>
                {(row) => (
                  <button
                    type="button"
                    class={["story-item", { selected: selectedRow()?.key === row.key }]}
                    onClick={() => setSelectedKey(row.key)}
                  >
                    <div class="story-item-top">
                      <span class="story-title">{row.title}</span>
                      <VerdictChip verdict={row.verdict} />
                    </div>
                    <div class="story-item-bottom">
                      <span class="story-name">
                        {row.name}
                        <Show when={row.mode !== "default"}>
                          <span class="mode-tag">{row.mode}</span>
                        </Show>
                      </span>
                      <DecisionBadge decision={row.decision} />
                    </div>
                  </button>
                )}
              </For>
            </Show>
          </div>
        </aside>

        <section class="studio-main">
          <Show
            when={selectedRow()}
            fallback={<div class="empty-frame">This build has no snapshots yet.</div>}
          >
            {(row) => (
              <>
                <div class="story-banner">
                  <div class="story-banner-left">
                    <h2 class="story-heading">
                      {row().title} / {row().name}
                    </h2>
                    <span class="mono text-xs muted">
                      {row().story_id} &middot; {row().mode} &middot; {row().browser}
                    </span>
                  </div>
                  <div class="story-banner-right">
                    <Show when={row().verdict.kind === "changed"}>
                      <span class="mono text-xs muted">
                        {(() => {
                          const v = row().verdict;
                          return v.kind === "changed"
                            ? `${v.diff_pixels.toLocaleString()} diff px (${(v.diff_ratio * 100).toFixed(3)}%)`
                            : "";
                        })()}
                      </span>
                    </Show>
                    <Show when={row().unstable}>
                      <span class="chip chip-amber">unstable</span>
                    </Show>
                    <Show when={row().hot_mismatch}>
                      <span class="chip chip-amber">hot mismatch</span>
                    </Show>
                    <DecisionBadge decision={row().decision} />
                  </div>
                </div>

                <DiffViewer row={row()} mode={mode()} onModeChange={setMode} />

                <footer class="review-bar">
                  <Show
                    when={detail().permissions.canReview}
                    fallback={
                      <div class="review-auth-prompt">
                        <Show
                          when={app.me().user}
                          fallback={
                            <>
                              <span class="muted">
                                Sign in with GitHub to approve or reject visual changes and update the PR Check Run.
                              </span>
                              <a href={signInHref()} target="_self" class="btn btn-primary btn-sm">
                                Sign in with GitHub
                              </a>
                            </>
                          }
                        >
                          <span class="muted">
                            Read-only view: GitHub write permission on{" "}
                            <code class="mono">
                              {props.owner}/{props.repo}
                            </code>{" "}
                            is required to submit reviews.
                          </span>
                        </Show>
                      </div>
                    }
                  >
                    <Show
                      when={row().needs_review}
                      fallback={
                        <div class="review-auth-prompt muted">
                          This snapshot is {row().verdict.kind} and does not require a review decision.
                        </div>
                      }
                    >
                      <div class="review-bar-inner">
                        <input
                          type="text"
                          class="input input-sm review-comment-input"
                          placeholder="Optional review note..."
                          value={comment()}
                          onInput={(e) => setComment(e.currentTarget.value)}
                        />
                        <div class="review-actions">
                          <button
                            type="button"
                            class="btn btn-accept"
                            disabled={busy()}
                            onClick={() => reviewCurrent("accept")}
                          >
                            <kbd>a</kbd> Accept
                          </button>
                          <button
                            type="button"
                            class="btn btn-reject"
                            disabled={busy()}
                            onClick={() => reviewCurrent("reject")}
                          >
                            <kbd>r</kbd> Reject
                          </button>
                          <Show when={row().decision !== "pending"}>
                            <button
                              type="button"
                              class="btn btn-secondary"
                              disabled={busy()}
                              onClick={() => reviewCurrent("reset")}
                            >
                              <kbd>u</kbd> Reset
                            </button>
                          </Show>
                        </div>
                      </div>
                    </Show>
                  </Show>
                </footer>
              </>
            )}
          </Show>
        </section>
      </div>

      <Show when={historyOpen()}>
        <div class="drawer-backdrop" onClick={() => setHistoryOpen(false)}>
          <aside class="drawer" onClick={(e) => e.stopPropagation()}>
            <div class="modal-head">
              <h2>Review history</h2>
              <button
                type="button"
                class="btn btn-ghost btn-xs"
                onClick={() => setHistoryOpen(false)}
              >
                Close
              </button>
            </div>
            <div class="drawer-body">
              <Show
                when={detail().reviews.length > 0}
                fallback={<p class="muted">No review decisions recorded for this build yet.</p>}
              >
                <For each={detail().reviews.slice().reverse()}>
                  {(ev) => (
                    <div class="history-item">
                      <div class="history-item-top">
                        <span class="mono">@{ev.reviewer.name}</span>
                        <span
                          class={[
                            "chip",
                            ev.decision === "accept"
                              ? "chip-green"
                              : ev.decision === "reject"
                                ? "chip-red"
                                : "chip-amber",
                          ]}
                        >
                          {ev.decision}
                        </span>
                        <span class="muted text-xs">{relativeTime(ev.at)}</span>
                      </div>
                      <div class="text-xs muted">
                        {ev.scope.kind === "all"
                          ? "All reviewable snapshots"
                          : `${ev.scope.targets.length} snapshot${ev.scope.targets.length === 1 ? "" : "s"}`}
                      </div>
                      <Show when={ev.comment}>{(c) => <p class="history-comment">{c()}</p>}</Show>
                    </div>
                  )}
                </For>
              </Show>
            </div>
          </aside>
        </div>
      </Show>

      <Show when={acceptAllOpen()}>
        <div class="modal-backdrop" onClick={() => setAcceptAllOpen(false)}>
          <div class="modal" onClick={(e) => e.stopPropagation()}>
            <div class="modal-head">
              <h2>Accept all pending changes</h2>
              <button
                type="button"
                class="btn btn-ghost btn-xs"
                onClick={() => setAcceptAllOpen(false)}
              >
                Close
              </button>
            </div>
            <div class="modal-body stack-md">
              <p class="muted">
                Accept all <strong>{pendingRows().length}</strong> pending snapshots in build{" "}
                <code class="mono">{props.buildId.slice(0, 10)}</code>? This appends a review event
                by <code class="mono">@{app.me().user?.login}</code> and flips the GitHub Check Run
                to <strong>success</strong>.
              </p>
              <div class="modal-actions">
                <button
                  type="button"
                  class="btn btn-ghost"
                  onClick={() => setAcceptAllOpen(false)}
                >
                  Cancel
                </button>
                <button
                  type="button"
                  class="btn btn-accept"
                  disabled={busy()}
                  onClick={() => {
                    setAcceptAllOpen(false);
                    void runReview("accept", { keys: pendingRows().map((r) => r.key) });
                  }}
                >
                  Accept {pendingRows().length} changes
                </button>
              </div>
            </div>
          </div>
        </div>
      </Show>

      <Show when={helpOpen()}>
        <div class="modal-backdrop" onClick={() => setHelpOpen(false)}>
          <div class="modal" onClick={(e) => e.stopPropagation()}>
            <div class="modal-head">
              <h2>Keyboard shortcuts</h2>
              <button
                type="button"
                class="btn btn-ghost btn-xs"
                onClick={() => setHelpOpen(false)}
              >
                Close
              </button>
            </div>
            <div class="modal-body shortcut-grid">
              <div>
                <kbd>j</kbd> / <kbd>k</kbd>
              </div>
              <div class="muted">Next / previous snapshot</div>
              <div>
                <kbd>1</kbd> <kbd>2</kbd> <kbd>3</kbd> <kbd>4</kbd>
              </div>
              <div class="muted">Side by side / Swipe / Diff / Onion</div>
              <div>
                <kbd>a</kbd>
              </div>
              <div class="muted">Accept selected snapshot</div>
              <div>
                <kbd>r</kbd>
              </div>
              <div class="muted">Reject selected snapshot</div>
              <div>
                <kbd>u</kbd>
              </div>
              <div class="muted">Reset selected snapshot to pending</div>
              <div>
                <kbd>/</kbd>
              </div>
              <div class="muted">Focus story search</div>
              <div>
                <kbd>?</kbd>
              </div>
              <div class="muted">Toggle this help modal</div>
              <div>
                <kbd>Esc</kbd>
              </div>
              <div class="muted">Close drawer or modal</div>
            </div>
          </div>
        </div>
      </Show>
    </div>
  );
}
