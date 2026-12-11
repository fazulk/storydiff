import { For, Loading, Show } from "solid-js";
import { render } from "@solidjs/web";
import { TopBar } from "./components/TopBar";
import { AppContext, createAppContextValue, useApp } from "./context";
import { Router } from "./router";
import "./styles.css";

function ToastStack() {
  const app = useApp();
  return (
    <div class="toast-stack" role="status" aria-live="polite">
      <For each={app.toasts()}>
        {(toast) => (
          <div class={["toast", `toast-${toast.kind}`]}>
            <div class="toast-body">
              <div class="toast-title">{toast.title}</div>
              <Show when={toast.detail}>
                {(d) => <div class="toast-detail">{d()}</div>}
              </Show>
            </div>
            <button
              type="button"
              class="toast-close"
              aria-label="Dismiss"
              onClick={() => app.dismissToast(toast.id)}
            >
              &times;
            </button>
          </div>
        )}
      </For>
    </div>
  );
}

function App() {
  const ctx = createAppContextValue();
  return (
    <AppContext value={ctx}>
      <Router>
        {(props) => (
          <div class="app-root">
            <TopBar />
            <Loading
              fallback={
                <main class="page-container">
                  <div class="card skeleton" style={{ height: "240px" }} />
                </main>
              }
            >
              {props.children}
            </Loading>
            <ToastStack />
          </div>
        )}
      </Router>
    </AppContext>
  );
}

const mount = document.getElementById("app");
if (mount) {
  render(() => <App />, mount);
}
