import { createSignal, onCleanup, onMount } from "solid-js";

function DelayedStatus() {
  const [ready, setReady] = createSignal(false);
  onMount(() => {
    const id = setTimeout(() => setReady(true), 100);
    onCleanup(() => clearTimeout(id));
  });
  return (
    <div class="sd-root">
      <span class="sd-status">{ready() ? "Ready" : "Loading"}</span>
    </div>
  );
}

export default { title: "Chromatic/Params" };

export const Disabled = {
  parameters: { chromatic: { disableSnapshot: true } },
  render: () => (
    <div class="sd-root">
      <span>Snapshot disabled</span>
    </div>
  ),
};

export const Responsive = {
  parameters: { chromatic: { viewports: [375, 1200] } },
  render: () => <div class="sd-responsive">Responsive content</div>,
};

export const Delayed = {
  parameters: { chromatic: { delay: 150 } },
  render: () => <DelayedStatus />,
};
