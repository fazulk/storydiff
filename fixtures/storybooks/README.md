# Storybook conformance fixtures

Three minimal Storybooks (React, Vue 3, Solid) that publish the same eleven stories with the same IDs and the same CSS (`shared/conformance.css`). storydiff tests run against their static builds.

```sh
./build-all.sh            # all three
./build-all.sh solid      # one framework
```

`build-all.sh` runs `npm install` and `storybook build` in each fixture, writing `<framework>/storybook-static/`. It then checks that `index.json` and `iframe.html` exist and that `index.json` lists every story ID below. `node_modules/` and `storybook-static/` are git-ignored. The committed `package-lock.json` files pin the transitive tree.

## Verified versions

Built on Node 22.22.1 and npm 10.9.4, 2026-12-10.

| Fixture | Storybook | Framework package | UI library | Vite plugin | Vite |
| --- | --- | --- | --- | --- | --- |
| `react/` | 11.0.4 | `@storybook/react-vite` 11.0.4 | `react` / `react-dom` 19.3.1 | `@vitejs/plugin-react` 6.3.1 | 8.4.2 |
| `vue/` | 11.0.4 | `@storybook/vue3-vite` 11.0.4 | `vue` 3.5.47 | `@vitejs/plugin-vue` 6.1.1 | 8.4.2 |
| `solid/` | 11.0.4 | `storybook-solidjs-vite` 11.0.1 | `solid-js` 1.9.20 | `vite-plugin-solid` 2.11.17 | 8.4.2 |

## Stories

| Story ID | What it proves |
| --- | --- |
| `button--primary` | Baseline: `#1d4ed8` background, white text, `12px 20px` padding, `8px` radius. Mutate it to force a diff. |
| `button--secondary` | Second story in the same CSF file, for switching stories within one module. |
| `interactive--play-toggle` | `play` clicks the toggle and waits for the label to go from `OFF` to `ON`. |
| `motion--spinner` | Infinite `@keyframes` spinner plus an `<input value="hello">` that `play` focuses. Tests animation freezing and caret hiding. |
| `dynamic--ignore-mask` | Static content beside a `data-chromatic="ignore"` box (`Date.now() + Math.random()`) and a `data-visual-test="transparent"` box (random text). |
| `chromatic-params--disabled` | `chromatic: { disableSnapshot: true }` |
| `chromatic-params--responsive` | `chromatic: { viewports: [375, 1200] }` |
| `chromatic-params--delayed` | `chromatic: { delay: 150 }`. Shows `Loading`, then `Ready` after 100 ms. |
| `broken--throws` | Throws `new Error("intentional render failure")` during render. Storybook shows its error display. |
| `globals--locale` | Modes `en` (`locale: en-US`) and `fr` (`locale: fr-FR.UTF-8`, which Storybook's URL parser rejects). Shows the locale; `play` clicks the status from `OFF` to `ON`. |
| `globals--locale-expected` | Same modes, rendering `ON` without `play`: the pixels `globals--locale` must match once its global applied and `play` ran. |
