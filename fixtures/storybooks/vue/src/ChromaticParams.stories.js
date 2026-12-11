import { h, onMounted, onUnmounted, ref } from "vue";

const DelayedStatus = {
  setup() {
    const ready = ref(false);
    let id;
    onMounted(() => {
      id = setTimeout(() => (ready.value = true), 100);
    });
    onUnmounted(() => clearTimeout(id));
    return () => h("div", { class: "sd-root" }, [h("span", { class: "sd-status" }, ready.value ? "Ready" : "Loading")]);
  },
};

export default { title: "Chromatic/Params" };

export const Disabled = {
  parameters: { chromatic: { disableSnapshot: true } },
  render: () => () => h("div", { class: "sd-root" }, [h("span", "Snapshot disabled")]),
};

export const Responsive = {
  parameters: { chromatic: { viewports: [375, 1200] } },
  render: () => () => h("div", { class: "sd-responsive" }, "Responsive content"),
};

export const Delayed = {
  parameters: { chromatic: { delay: 150 } },
  render: () => DelayedStatus,
};
