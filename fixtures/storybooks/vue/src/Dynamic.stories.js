import { h } from "vue";

export default { title: "Dynamic" };

export const IgnoreMask = {
  render: () => () =>
    h("div", { class: "sd-root" }, [
      h("div", { class: "sd-box" }, "Static deterministic content"),
      h("div", { class: "sd-box", "data-chromatic": "ignore" }, String(Date.now() + Math.random())),
      h("div", { class: "sd-box", "data-visual-test": "transparent" }, Math.random().toString(36).slice(2)),
    ]),
};
