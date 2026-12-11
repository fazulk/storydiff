import { useState } from "react";
import { expect, waitFor } from "storybook/test";

function Toggle() {
  const [on, setOn] = useState(false);
  return (
    <div className="sd-root">
      <button type="button" className="sd-button sd-button--primary" onClick={() => setOn(!on)}>
        Toggle
      </button>
      <span className="sd-status" data-testid="status">
        {on ? "ON" : "OFF"}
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
