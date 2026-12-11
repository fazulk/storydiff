export default { title: "Dynamic" };

export const IgnoreMask = {
  render: () => (
    <div className="sd-root">
      <div className="sd-box">Static deterministic content</div>
      <div className="sd-box" data-chromatic="ignore">
        {String(Date.now() + Math.random())}
      </div>
      <div className="sd-box" data-visual-test="transparent">
        {Math.random().toString(36).slice(2)}
      </div>
    </div>
  ),
};
