import { h } from "vue";

export default { title: "Button" };

export const Primary = {
  render: () => () =>
    h("div", { class: "sd-root" }, [
      h("button", { type: "button", class: "sd-button sd-button--primary" }, "Primary"),
    ]),
};

export const Secondary = {
  render: () => () =>
    h("div", { class: "sd-root" }, [
      h("button", { type: "button", class: "sd-button sd-button--secondary" }, "Secondary"),
    ]),
};
