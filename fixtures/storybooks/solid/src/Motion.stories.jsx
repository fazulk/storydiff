export default { title: "Motion" };

export const Spinner = {
  render: () => (
    <div class="sd-root">
      <div class="sd-spinner" role="progressbar" />
      <input class="sd-input" value="hello" />
    </div>
  ),
  play: async ({ canvas }) => {
    canvas.getByRole("textbox").focus();
  },
};
