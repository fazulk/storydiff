import { h } from "vue";

export default { title: "Motion" };

export const Spinner = {
  render: () => () =>
    h("div", { class: "sd-root" }, [
      h("div", { class: "sd-spinner", role: "progressbar" }),
      h("input", { class: "sd-input", value: "hello" }),
    ]),
  play: async ({ canvas }) => {
    canvas.getByRole("textbox").focus();
  },
};
