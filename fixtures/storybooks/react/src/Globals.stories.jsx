import { useState } from "react";
import { expect, waitFor } from "storybook/test";

function LocaleCard({ locale, played }) {
  const [on, setOn] = useState(played);
  return (
    <div className="sd-root">
      <span className="sd-status" data-testid="locale">
        {locale}
      </span>
      <span className="sd-status" data-testid="status" onClick={() => setOn(!on)}>
        {on ? "ON" : "OFF"}
      </span>
    </div>
  );
}

export default {
  title: "Globals",
  parameters: {
    chromatic: { modes: { en: { locale: "en-US" }, fr: { locale: "fr-FR.UTF-8" } } },
  },
};

export const Locale = {
  render: (_, { globals }) => <LocaleCard locale={globals.locale} played={false} />,
  play: async ({ canvas, userEvent }) => {
    await userEvent.click(canvas.getByTestId("status"));
    await waitFor(() => expect(canvas.getByTestId("status")).toHaveTextContent("ON"));
  },
};

export const LocaleExpected = {
  render: (_, { globals }) => <LocaleCard locale={globals.locale} played />,
};
