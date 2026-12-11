const ThrowOnRender = {
  render() {
    throw new Error("intentional render failure");
  },
};

export default { title: "Broken" };

export const Throws = {
  render: () => ThrowOnRender,
};
