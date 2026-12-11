export default { title: "Motion" };

export const Spinner = {
  render: () => (
    <div className="sd-root">
      <div className="sd-spinner" role="progressbar" />
      <input className="sd-input" defaultValue="hello" />
    </div>
  ),
  play: async ({ canvas }) => {
    canvas.getByRole("textbox").focus();
  },
};
