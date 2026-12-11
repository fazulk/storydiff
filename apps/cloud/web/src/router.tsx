import { lazy } from "solid-js";
import { createRouter } from "@solidjs/router";

const ProjectsPage = lazy(() => import("./pages/ProjectsPage"));
const ConnectPage = lazy(() => import("./pages/ConnectPage"));
const ProjectBuildsPage = lazy(() => import("./pages/ProjectBuildsPage"));
const BuildReviewPage = lazy(() => import("./pages/BuildReviewPage"));

function NotFoundPage() {
  return (
    <main class="page-container page-narrow">
      <section class="empty-hero">
        <h2>Page not found</h2>
        <p class="muted">The URL you requested does not match a Storydiff project or build.</p>
        <a href="/" class="btn btn-primary">
          Back to projects
        </a>
      </section>
    </main>
  );
}

export const Router = createRouter({
  routes: [
    { path: "/", component: ProjectsPage },
    { path: "/connect", component: ConnectPage },
    { path: "/projects/:owner/:repo", component: ProjectBuildsPage },
    { path: "/projects/:owner/:repo/builds/:buildId", component: BuildReviewPage },
    { path: "*404", component: NotFoundPage },
  ],
});
