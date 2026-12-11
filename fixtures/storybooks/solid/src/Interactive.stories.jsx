import { createSignal } from "solid-js";
import { expect, waitFor } from "storybook/test";

function Toggle() {
  const [on, setOn] = createSignal(false);
  return (
    <div class="sd-root">
      <button type="button" class="sd-button sd-button--primary" onClick={() => setOn(!on())}>
        Toggle
      </button>
      <span class="sd-status" data-testid="status">
        {on() ? "ON" : "OFF"}
      </span>
    </div>
  );
}

export default { title: "Interactive" };

export const PlayToggle = {
  render: () => <Toggle />,
  play: async ({ canvas, userEvent }) => {
    await expect(canvas.getByTestId("status")).toHaveTextContent("OFF");
    await userEvent.click(canvas.getByRole("button", { name: "Toggle" }));
    await waitFor(() => expect(canvas.getByTestId("status")).toHaveTextContent("ON"));
  },
};
