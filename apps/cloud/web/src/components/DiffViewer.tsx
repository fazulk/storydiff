import { For, Match, Show, Switch, createEffect, createMemo, createSignal, onSettled } from "solid-js";
import type { DiffRegion, ReviewRow } from "../api";

export type ViewMode = "side" | "swipe" | "diff" | "onion";
export type DiffLayer = "overlay" | "mask";

export function DiffViewer(props: {
  row: ReviewRow;
  mode: ViewMode;
  onModeChange: (mode: ViewMode) => void;
}) {
  const [diffLayer, setDiffLayer] = createSignal<DiffLayer>("overlay");
  const [swipePct, setSwipePct] = createSignal(50);
  const [onionAlpha, setOnionAlpha] = createSignal(50);
  const [blinking, setBlinking] = createSignal(false);
  const [blinkHead, setBlinkHead] = createSignal(true);
  const [zoomMode, setZoomMode] = createSignal<"fit" | "1" | "2">("fit");
  const [pan, setPan] = createSignal({ x: 0, y: 0 });
  const [activeRegion, setActiveRegion] = createSignal<number | null>(null);
  const [stageWidth, setStageWidth] = createSignal(900);

  let stageEl: HTMLDivElement | undefined;
  let swipeBoxEl: HTMLDivElement | undefined;
  let draggingPan = false;
  let panStart = { x: 0, y: 0, ox: 0, oy: 0 };
  let draggingSwipe = false;

  const naturalDims = createMemo(() => {
    const b = props.row.baseline;
    const h = props.row.head;
    const w = Math.max(b?.width ?? 0, h?.width ?? 0, 1);
    const ht = Math.max(b?.height ?? 0, h?.height ?? 0, 1);
    return { width: w, height: ht };
  });

  const regions = createMemo<DiffRegion[]>(() => {
    const v = props.row.verdict;
    if (v.kind !== "changed") return [];
    if (v.regions && v.regions.length > 0) return v.regions;
    if (v.bbox) return [v.bbox];
    return [];
  });

  const scale = createMemo(() => {
    const zm = zoomMode();
    if (zm === "1") return 1;
    if (zm === "2") return 2;
    const { width } = naturalDims();
    const avail = props.mode === "side" ? Math.max(240, (stageWidth() - 56) / 2) : Math.max(280, stageWidth() - 48);
    return Math.min(1, avail / width);
  });

  // Reset pan & active region whenever the selected row changes.
  createEffect(
    () => props.row.key,
    () => {
      setPan({ x: 0, y: 0 });
      setActiveRegion(null);
      setZoomMode("fit");
      setSwipePct(50);
    },
  );

  // Blink interval when Onion mode blink toggle is on.
  createEffect(
    () => ({ on: blinking(), mode: props.mode }),
    ({ on, mode }) => {
      if (!on || mode !== "onion") return;
      const id = window.setInterval(() => setBlinkHead((v) => !v), 550);
      return () => window.clearInterval(id);
    },
  );

  onSettled(() => {
    const measure = () => {
      if (stageEl) setStageWidth(stageEl.clientWidth || 900);
    };
    measure();
    const ro = new ResizeObserver(measure);
    if (stageEl) ro.observe(stageEl);

    const onMove = (e: PointerEvent) => {
      if (draggingSwipe && swipeBoxEl) {
        const rect = swipeBoxEl.getBoundingClientRect();
        if (rect.width > 0) {
          const pct = ((e.clientX - rect.left) / rect.width) * 100;
          setSwipePct(Math.min(100, Math.max(0, pct)));
        }
      } else if (draggingPan) {
        setPan({
          x: panStart.ox + (e.clientX - panStart.x),
          y: panStart.oy + (e.clientY - panStart.y),
        });
      }
    };
    const onUp = () => {
      draggingSwipe = false;
      draggingPan = false;
    };
    window.addEventListener("pointermove", onMove);
    window.addEventListener("pointerup", onUp);
    return () => {
      ro.disconnect();
      window.removeEventListener("pointermove", onMove);
      window.removeEventListener("pointerup", onUp);
    };
  });

  const startPan = (e: PointerEvent) => {
    if (e.button !== 0) return;
    if ((e.target as HTMLElement)?.closest(".swipe-handle")) return;
    draggingPan = true;
    const cur = pan();
    panStart = { x: e.clientX, y: e.clientY, ox: cur.x, oy: cur.y };
  };

  const focusRegion = (idx: number, region: DiffRegion) => {
    setActiveRegion(idx);
    setZoomMode("1");
    const cx = region.x + region.width / 2;
    const cy = region.y + region.height / 2;
    const dims = naturalDims();
    setPan({ x: Math.round(dims.width / 2 - cx), y: Math.round(dims.height / 2 - cy) });
  };

  const transformStyle = createMemo(() => {
    const p = pan();
    const s = scale();
    return `translate(${p.x}px, ${p.y}px) scale(${s})`;
  });

  const baseUrl = createMemo(() => props.row.urls.baseline);
  const headUrl = createMemo(() => props.row.urls.head);
  const diffUrl = createMemo(() =>
    diffLayer() === "mask"
      ? props.row.urls.mask || props.row.urls.overlay
      : props.row.urls.overlay || props.row.urls.mask,
  );

  const effectiveOnionOpacity = createMemo(() => {
    if (blinking()) return blinkHead() ? 1 : 0;
    return onionAlpha() / 100;
  });

  return (
    <div class="viewer-shell">
      <div class="viewer-toolbar">
        <div class="segmented" role="tablist" aria-label="Comparison mode">
          <button
            type="button"
            class={["seg-btn", { active: props.mode === "side" }]}
            onClick={() => props.onModeChange("side")}
          >
            <kbd>1</kbd> Side by side
          </button>
          <button
            type="button"
            class={["seg-btn", { active: props.mode === "swipe" }]}
            onClick={() => props.onModeChange("swipe")}
          >
            <kbd>2</kbd> Swipe
          </button>
          <button
            type="button"
            class={["seg-btn", { active: props.mode === "diff" }]}
            onClick={() => props.onModeChange("diff")}
          >
            <kbd>3</kbd> Diff
          </button>
          <button
            type="button"
            class={["seg-btn", { active: props.mode === "onion" }]}
            onClick={() => props.onModeChange("onion")}
          >
            <kbd>4</kbd> Onion
          </button>
        </div>

        <div class="toolbar-controls">
          <Show when={props.mode === "diff"}>
            <div class="segmented segmented-sm">
              <button
                type="button"
                class={["seg-btn", { active: diffLayer() === "overlay" }]}
                onClick={() => setDiffLayer("overlay")}
              >
                Overlay
              </button>
              <button
                type="button"
                class={["seg-btn", { active: diffLayer() === "mask" }]}
                onClick={() => setDiffLayer("mask")}
              >
                Mask
              </button>
            </div>
          </Show>

          <Show when={props.mode === "onion"}>
            <div class="onion-controls">
              <label class="slider-label">
                <span>Head {Math.round(effectiveOnionOpacity() * 100)}%</span>
                <input
                  type="range"
                  min="0"
                  max="100"
                  value={onionAlpha()}
                  onInput={(e) => {
                    setBlinking(false);
                    setOnionAlpha(Number(e.currentTarget.value));
                  }}
                />
              </label>
              <button
                type="button"
                class={["btn btn-ghost btn-xs", { "btn-active": blinking() }]}
                onClick={() => setBlinking((b) => !b)}
              >
                {blinking() ? "Stop blink" : "Blink"}
              </button>
            </div>
          </Show>

          <div class="segmented segmented-sm">
            <button
              type="button"
              class={["seg-btn", { active: zoomMode() === "fit" }]}
              onClick={() => {
                setZoomMode("fit");
                setPan({ x: 0, y: 0 });
              }}
            >
              Fit
            </button>
            <button
              type="button"
              class={["seg-btn", { active: zoomMode() === "1" }]}
              onClick={() => setZoomMode("1")}
            >
              100%
            </button>
            <button
              type="button"
              class={["seg-btn", { active: zoomMode() === "2" }]}
              onClick={() => setZoomMode("2")}
            >
              200%
            </button>
          </div>
        </div>
      </div>

      <Show when={regions().length > 0}>
        <div class="region-bar">
          <span class="region-bar-label">Changed regions</span>
          <For each={regions()}>
            {(region, idx) => (
              <button
                type="button"
                class={["region-chip", { active: activeRegion() === idx() }]}
                onClick={() => focusRegion(idx(), region)}
              >
                #{idx() + 1} ({region.width}x{region.height})
              </button>
            )}
          </For>
          <Show when={activeRegion() !== null}>
            <button
              type="button"
              class="btn btn-ghost btn-xs"
              onClick={() => {
                setActiveRegion(null);
                setZoomMode("fit");
                setPan({ x: 0, y: 0 });
              }}
            >
              Reset view
            </button>
          </Show>
        </div>
      </Show>

      <div
        class="viewer-stage"
        ref={(el) => {
          stageEl = el;
        }}
        onPointerDown={startPan}
      >
        <Switch>
          <Match when={props.row.verdict.kind === "errored"}>
            <div class="verdict-card verdict-card-error">
              <div class="verdict-card-title">Capture error</div>
              <pre class="verdict-error-pre">
                {props.row.verdict.kind === "errored"
                  ? `[${props.row.verdict.phase}] ${props.row.verdict.message}`
                  : ""}
              </pre>
            </div>
          </Match>

          <Match when={props.row.verdict.kind === "skipped"}>
            <div class="verdict-card">
              <div class="verdict-card-title">Snapshot skipped</div>
              <p class="muted">
                {props.row.verdict.kind === "skipped" ? props.row.verdict.reason : ""}
              </p>
            </div>
          </Match>

          <Match when={props.mode === "side"}>
            <div class="side-grid">
              <div class="side-pane">
                <div class="pane-label">
                  <span>Baseline</span>
                  <Show when={props.row.baseline}>
                    {(b) => (
                      <span class="mono muted">
                        {b().width}x{b().height}
                      </span>
                    )}
                  </Show>
                </div>
                <div class="pane-frame">
                  <Show when={baseUrl()} fallback={<div class="empty-frame">No baseline image</div>}>
                    {(url) => (
                      <div class="canvas-holder" style={{ transform: transformStyle() }}>
                        <img src={url()} alt="Baseline snapshot" class="snap-img" draggable={false} />
                      </div>
                    )}
                  </Show>
                </div>
              </div>

              <div class="side-pane">
                <div class="pane-label">
                  <span>Head (PR)</span>
                  <Show when={props.row.head}>
                    {(h) => (
                      <span class="mono muted">
                        {h().width}x{h().height}
                      </span>
                    )}
                  </Show>
                </div>
                <div class="pane-frame">
                  <Show when={headUrl()} fallback={<div class="empty-frame">Removed in head</div>}>
                    {(url) => (
                      <div class="canvas-holder" style={{ transform: transformStyle() }}>
                        <img src={url()} alt="Head snapshot" class="snap-img" draggable={false} />
                        <For each={regions()}>
                          {(r, idx) => (
                            <div
                              class={["region-box", { focused: activeRegion() === idx() }]}
                              style={{
                                left: `${r.x}px`,
                                top: `${r.y}px`,
                                width: `${r.width}px`,
                                height: `${r.height}px`,
                              }}
                            />
                          )}
                        </For>
                      </div>
                    )}
                  </Show>
                </div>
              </div>
            </div>
          </Match>

          <Match when={props.mode === "swipe"}>
            <Show
              when={baseUrl() && headUrl()}
              fallback={
                <div class="single-pane">
                  <Show when={headUrl() || baseUrl()} fallback={<div class="empty-frame">No image</div>}>
                    {(url) => (
                      <div class="canvas-holder" style={{ transform: transformStyle() }}>
                        <img src={url()} alt="Snapshot" class="snap-img" draggable={false} />
                      </div>
                    )}
                  </Show>
                </div>
              }
            >
              <div class="single-pane">
                <div
                  class="swipe-box"
                  ref={(el) => {
                    swipeBoxEl = el;
                  }}
                  style={{
                    width: `${naturalDims().width}px`,
                    height: `${naturalDims().height}px`,
                    transform: transformStyle(),
                  }}
                >
                  <img
                    src={baseUrl()!}
                    alt="Baseline"
                    class="snap-img swipe-layer"
                    style={{ "clip-path": `inset(0 ${100 - swipePct()}% 0 0)` }}
                    draggable={false}
                  />
                  <img
                    src={headUrl()!}
                    alt="Head"
                    class="snap-img swipe-layer"
                    style={{ "clip-path": `inset(0 0 0 ${swipePct()}%)` }}
                    draggable={false}
                  />
                  <div
                    class="swipe-handle"
                    style={{ left: `${swipePct()}%` }}
                    onPointerDown={(e) => {
                      e.stopPropagation();
                      draggingSwipe = true;
                    }}
                  >
                    <div class="swipe-knob" aria-hidden="true">
                      &lt;&gt;
                    </div>
                  </div>
                </div>
              </div>
            </Show>
          </Match>

          <Match when={props.mode === "diff"}>
            <div class="single-pane">
              <Show
                when={diffUrl() || headUrl() || baseUrl()}
                fallback={<div class="empty-frame">No diff image available</div>}
              >
                {(url) => (
                  <div class="canvas-holder" style={{ transform: transformStyle() }}>
                    <img src={url()} alt="Visual diff" class="snap-img" draggable={false} />
                    <For each={regions()}>
                      {(r, idx) => (
                        <div
                          class={["region-box", { focused: activeRegion() === idx() }]}
                          style={{
                            left: `${r.x}px`,
                            top: `${r.y}px`,
                            width: `${r.width}px`,
                            height: `${r.height}px`,
                          }}
                        />
                      )}
                    </For>
                  </div>
                )}
              </Show>
            </div>
          </Match>

          <Match when={props.mode === "onion"}>
            <div class="single-pane">
              <div
                class="onion-box"
                style={{
                  width: `${naturalDims().width}px`,
                  height: `${naturalDims().height}px`,
                  transform: transformStyle(),
                }}
              >
                <Show when={baseUrl()}>
                  {(url) => <img src={url()} alt="Baseline" class="snap-img onion-layer" draggable={false} />}
                </Show>
                <Show when={headUrl()}>
                  {(url) => (
                    <img
                      src={url()}
                      alt="Head"
                      class="snap-img onion-layer"
                      style={{ opacity: effectiveOnionOpacity() }}
                      draggable={false}
                    />
                  )}
                </Show>
              </div>
            </div>
          </Match>
        </Switch>
      </div>
    </div>
  );
}
