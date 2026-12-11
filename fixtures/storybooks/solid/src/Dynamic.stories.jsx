export default { title: "Dynamic" };

export const IgnoreMask = {
  render: () => (
    <div class="sd-root">
      <div class="sd-box">Static deterministic content</div>
      <div class="sd-box" data-chromatic="ignore">
        {String(Date.now() + Math.random())}
      </div>
      <div class="sd-box" data-visual-test="transparent">
        {Math.random().toString(36).slice(2)}
      </div>
    </div>
  ),
};
