export default { title: "Button" };

export const Primary = {
  render: () => (
    <div className="sd-root">
      <button type="button" className="sd-button sd-button--primary">
        Primary
      </button>
    </div>
  ),
};

export const Secondary = {
  render: () => (
    <div className="sd-root">
      <button type="button" className="sd-button sd-button--secondary">
        Secondary
      </button>
    </div>
  ),
};
