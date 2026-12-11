import { h, ref } from "vue";
import { expect, waitFor } from "storybook/test";

const LocaleCard = {
  props: { locale: String, played: Boolean },
  setup(props) {
    const on = ref(props.played);
    return () =>
      h("div", { class: "sd-root" }, [
        h("span", { class: "sd-status", "data-testid": "locale" }, props.locale),
        h(
          "span",
          { class: "sd-status", "data-testid": "status", onClick: () => (on.value = !on.value) },
          on.value ? "ON" : "OFF",
        ),
      ]);
  },
};

export default {
  title: "Globals",
  parameters: {
    chromatic: { modes: { en: { locale: "en-US" }, fr: { locale: "fr-FR.UTF-8" } } },
  },
};

export const Locale = {
  render: (_, { globals }) => () => h(LocaleCard, { locale: globals.locale, played: false }),
  play: async ({ canvas, userEvent }) => {
    await userEvent.click(canvas.getByTestId("status"));
    await waitFor(() => expect(canvas.getByTestId("status")).toHaveTextContent("ON"));
  },
};

export const LocaleExpected = {
  render: (_, { globals }) => () => h(LocaleCard, { locale: globals.locale, played: true }),
};
