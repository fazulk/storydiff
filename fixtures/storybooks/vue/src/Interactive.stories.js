import { h, ref } from "vue";
import { expect, waitFor } from "storybook/test";

const Toggle = {
  setup() {
    const on = ref(false);
    return () =>
      h("div", { class: "sd-root" }, [
        h(
          "button",
          { type: "button", class: "sd-button sd-button--primary", onClick: () => (on.value = !on.value) },
          "Toggle",
        ),
        h("span", { class: "sd-status", "data-testid": "status" }, on.value ? "ON" : "OFF"),
      ]);
  },
};

export default { title: "Interactive" };

export const PlayToggle = {
  render: () => Toggle,
  play: async ({ canvas, userEvent }) => {
    await expect(canvas.getByTestId("status")).toHaveTextContent("OFF");
    await userEvent.click(canvas.getByRole("button", { name: "Toggle" }));
    await waitFor(() => expect(canvas.getByTestId("status")).toHaveTextContent("ON"));
  },
};
