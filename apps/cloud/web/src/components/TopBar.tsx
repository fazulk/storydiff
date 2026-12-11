import { Errored, For, Loading, Show, createMemo } from "solid-js";
import { useLocation, useNavigate } from "@solidjs/router";
import { useApp } from "../context";

export function TopBar() {
  const app = useApp();
  const location = useLocation();
  const navigate = useNavigate();

  const breadcrumbs = createMemo(() => {
    const parts = location.pathname.split("/").filter(Boolean);
    if (parts[0] === "projects" && parts.length >= 3) {
      const owner = decodeURIComponent(parts[1]!);
      const repo = decodeURIComponent(parts[2]!);
      const items: Array<{ label: string; href: string }> = [
        {
          label: `${owner}/${repo}`,
          href: `/projects/${encodeURIComponent(owner)}/${encodeURIComponent(repo)}`,
        },
      ];
      if (parts[3] === "builds" && parts[4]) {
        const buildId = decodeURIComponent(parts[4]);
        items.push({
          label: `Build ${buildId.slice(0, 10)}`,
          href: location.pathname,
        });
      }
      return items;
    }
    if (parts[0] === "connect") {
      return [{ label: "Connect repository", href: "/connect" }];
    }
    return [];
  });

  const signInHref = createMemo(() => {
    const next = `${location.pathname}${location.search}`;
    return `/auth/github?next=${encodeURIComponent(next)}`;
  });

  return (
    <header class="topbar">
      <div class="topbar-left">
        <a href="/" class="brand">
          <span class="brand-mark" aria-hidden="true">
            <span class="brand-half brand-half-l" />
            <span class="brand-half brand-half-r" />
          </span>
          <span class="brand-name">Storydiff</span>
          <span class="brand-tag">Cloud</span>
        </a>

        <Show when={breadcrumbs().length > 0}>
          <nav class="breadcrumbs" aria-label="Breadcrumb">
            <For each={breadcrumbs()}>
              {(item) => (
                <>
                  <span class="crumb-sep">/</span>
                  <a href={item.href} class="crumb-link">
                    {item.label}
                  </a>
                </>
              )}
            </For>
          </nav>
        </Show>
      </div>

      <div class="topbar-right">
        <a href="/connect" class="btn btn-ghost btn-sm">
          + Connect repo
        </a>

        <Errored
          fallback={(_err, reset) => (
            <button
              type="button"
              class="btn btn-ghost btn-xs"
              onClick={() => {
                app.refreshMe();
                reset();
              }}
            >
              Retry sign-in check
            </button>
          )}
        >
          <Loading fallback={<span class="auth-skeleton" />}>
            <Show
              when={app.me().user}
              fallback={
                <a href={signInHref()} target="_self" class="btn btn-primary btn-sm">
                  <svg class="gh-icon" viewBox="0 0 16 16" width="14" height="14" fill="currentColor">
                    <path d="M8 0C3.58 0 0 3.58 0 8a8 8 0 0 0 5.47 7.59c.4.07.55-.17.55-.38 0-.19-.01-.82-.01-1.49-2.01.37-2.53-.49-2.69-.94-.09-.23-.48-.94-.82-1.13-.28-.15-.68-.52-.01-.53.63-.01 1.08.58 1.23.82.72 1.21 1.87.87 2.33.66.07-.52.28-.87.51-1.07-1.78-.2-3.64-.89-3.64-3.95 0-.87.31-1.59.82-2.15-.08-.2-.36-1.02.08-2.12 0 0 .67-.21 2.2.82a7.5 7.5 0 0 1 4 0c1.53-1.04 2.2-.82 2.2-.82.44 1.1.16 1.92.08 2.12.51.56.82 1.27.82 2.15 0 3.07-1.87 3.75-3.65 3.95.29.25.54.73.54 1.48 0 1.07-.01 1.93-.01 2.2 0 .21.15.46.55.38A8 8 0 0 0 16 8c0-4.42-3.58-8-8-8Z" />
                  </svg>
                  <span>Sign in with GitHub</span>
                </a>
              }
            >
              {(u) => (
                <div class="user-chip">
                  <Show when={u().avatar_url}>
                    {(url) => <img src={url()} alt={u().login} class="user-avatar" />}
                  </Show>
                  <span class="user-login">@{u().login}</span>
                  <button
                    type="button"
                    class="btn btn-ghost btn-xs"
                    onClick={async () => {
                      await app.logout();
                      navigate("/", { replace: true });
                    }}
                  >
                    Sign out
                  </button>
                </div>
              )}
            </Show>
          </Loading>
        </Errored>
      </div>
    </header>
  );
}
