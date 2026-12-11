#!/usr/bin/env bash
# Builds the React, Vue 3, and Solid conformance Storybooks into <framework>/storybook-static/.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
if (($#)); then frameworks=("$@"); else frameworks=(react vue solid); fi

expected_ids=(
  button--primary
  button--secondary
  interactive--play-toggle
  motion--spinner
  dynamic--ignore-mask
  chromatic-params--disabled
  chromatic-params--responsive
  chromatic-params--delayed
  broken--throws
  globals--locale
  globals--locale-expected
)

for fw in "${frameworks[@]}"; do
  dir="$here/$fw"
  echo "==> $fw: install"
  (cd "$dir" && npm install --no-audit --no-fund --loglevel=error)

  echo "==> $fw: build"
  rm -rf "$dir/storybook-static"
  (cd "$dir" && STORYBOOK_DISABLE_TELEMETRY=1 npx storybook build --quiet --output-dir storybook-static)

  for f in index.json iframe.html; do
    [[ -s "$dir/storybook-static/$f" ]] || { echo "$fw: missing storybook-static/$f" >&2; exit 1; }
  done

  node -e '
    const [file, fw, ...expected] = process.argv.slice(1);
    const ids = Object.values(require(file).entries).filter((e) => e.type === "story").map((e) => e.id);
    const missing = expected.filter((id) => !ids.includes(id));
    if (missing.length) {
      console.error(`${fw}: index.json is missing ${missing.join(", ")}`);
      process.exit(1);
    }
    console.log(`==> ${fw}: ok, ${ids.length} stories`);
  ' "$dir/storybook-static/index.json" "$fw" "${expected_ids[@]}"
done
