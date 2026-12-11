import { useEffect, useState } from "react";

function DelayedStatus() {
  const [ready, setReady] = useState(false);
  useEffect(() => {
    const id = setTimeout(() => setReady(true), 100);
    return () => clearTimeout(id);
  }, []);
  return (
    <div className="sd-root">
      <span className="sd-status">{ready ? "Ready" : "Loading"}</span>
    </div>
  );
}

export default { title: "Chromatic/Params" };

export const Disabled = {
  parameters: { chromatic: { disableSnapshot: true } },
  render: () => (
    <div className="sd-root">
      <span>Snapshot disabled</span>
    </div>
  ),
};

export const Responsive = {
  parameters: { chromatic: { viewports: [375, 1200] } },
  render: () => <div className="sd-responsive">Responsive content</div>,
};

export const Delayed = {
  parameters: { chromatic: { delay: 150 } },
  render: () => <DelayedStatus />,
};
