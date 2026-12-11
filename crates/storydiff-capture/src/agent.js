(() => {
  if (window.__storydiff) return;

  const STYLE_ID = '__storydiff_style';
  const STYLE = [
    '*, *::before, *::after { caret-color: transparent !important; scroll-behavior: auto !important; }',
    '[data-visual-test="transparent"] { visibility: hidden !important; }',
    '[data-visual-test="removed"] { display: none !important; }',
    '[data-visual-test="blackout"] { background: #000 !important; color: #000 !important; }',
  ].join('\n');
  const IGNORE_SELECTORS = ['[data-chromatic="ignore"]', '.chromatic-ignore', '[data-storydiff="ignore"]'];
  const INDEX_INVALIDATED = 'storyIndexInvalidated';
  const RENDER_FAILURES = ['storyThrewException', 'storyErrored', 'storyMissing'];
  const PLAY_FAILURES = ['playFunctionThrewException', 'unhandledErrorsWhilePlaying'];
  const RECORDED = [
    'storyRendered', 'storyFinished', 'storyArgsUpdated', 'setGlobals', 'globalsUpdated', 'storyUnchanged',
    INDEX_INVALIDATED, ...RENDER_FAILURES, ...PLAY_FAILURES,
  ];

  const state = {
    channel: null,
    events: [],
    wake: new Set(),
    initialGlobals: {},
    currentStoryId: null,
    currentGlobalsJson: null,
    argsDirty: false,
  };

  class AgentError extends Error {
    constructor(phase, message) {
      super(message);
      this.phase = phase;
    }
  }

  // The run must stop, not fall back: the index the run planned from no longer matches the page.
  function assertIndexValid() {
    if (api.indexInvalidated) {
      throw new AgentError('index_invalidated', 'Storybook story index was invalidated (HMR) during the run');
    }
  }

  // Lets an intermediate render's failure fall through to the remount that replaces it.
  function unlessFatal(error) {
    if (error && (error.phase === 'timeout' || error.phase === 'index_invalidated')) throw error;
  }

  const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));
  const frame = () => new Promise((resolve) => requestAnimationFrame(() => resolve()));
  const remaining = (deadline) => Math.max(0, deadline - Date.now());

  function bounded(promise, ms) {
    return Promise.race([Promise.resolve(promise).catch(() => {}), sleep(ms)]);
  }

  function stableJson(value) {
    if (Array.isArray(value)) return `[${value.map(stableJson).join(',')}]`;
    if (value && typeof value === 'object') {
      return `{${Object.keys(value).sort().map((k) => `${JSON.stringify(k)}:${stableJson(value[k])}`).join(',')}}`;
    }
    return JSON.stringify(value === undefined ? null : value);
  }

  function jsonSafeCopy(value, ancestors = new Set()) {
    if (value === null || typeof value === 'string' || typeof value === 'boolean') return value;
    if (typeof value === 'number') return Number.isFinite(value) ? value : null;
    if (typeof value !== 'object' || ancestors.has(value)) return undefined;
    if (typeof Node !== 'undefined' && value instanceof Node) return undefined;
    ancestors.add(value);
    let out;
    if (Array.isArray(value)) {
      out = value.map((item) => {
        const copy = jsonSafeCopy(item, ancestors);
        return copy === undefined ? null : copy;
      });
    } else {
      out = {};
      for (const key of Object.keys(value)) {
        const copy = jsonSafeCopy(value[key], ancestors);
        if (copy !== undefined) out[key] = copy;
      }
    }
    ancestors.delete(value);
    return out;
  }

  function record(name, payload) {
    if (name === 'storyArgsUpdated') state.argsDirty = true;
    if (name === INDEX_INVALIDATED) api.indexInvalidated = true;
    if (name === 'setGlobals' && payload && payload.globals) state.initialGlobals = jsonSafeCopy(payload.globals) || {};
    state.events.push({ name, payload });
    for (const wake of [...state.wake]) wake();
  }

  function attach(channel) {
    if (!channel || state.channel === channel || typeof channel.on !== 'function') return;
    state.channel = channel;
    for (const name of RECORDED) channel.on(name, (payload) => record(name, payload));
  }

  // Storybook assigns the channel during boot; hooking the assignment records events that fire
  // before any CDP call can reach the page, such as a cold render that finishes immediately.
  let channelValue = window.__STORYBOOK_ADDONS_CHANNEL__;
  try {
    Object.defineProperty(window, '__STORYBOOK_ADDONS_CHANNEL__', {
      configurable: true,
      enumerable: true,
      get: () => channelValue,
      set: (value) => {
        channelValue = value;
        attach(value);
      },
    });
  } catch (_) {}
  attach(channelValue);

  function injectStyle() {
    if (document.getElementById(STYLE_ID)) return;
    const parent = document.head || document.documentElement;
    if (!parent) return;
    const style = document.createElement('style');
    style.id = STYLE_ID;
    style.textContent = STYLE;
    parent.appendChild(style);
  }
  document.addEventListener('DOMContentLoaded', injectStyle);

  const preview = () => window.__STORYBOOK_PREVIEW__ || window.__STORYBOOK_STORY_STORE__;

  function supportsStoryFinished() {
    const events = window.__STORYBOOK_MODULE_CORE_EVENTS__;
    if (!events) return false;
    const values = [...Object.values(events), ...Object.values(events.default || {})];
    return values.includes('storyFinished');
  }

  function payloadStoryId(payload) {
    if (typeof payload === 'string') return payload;
    return payload && typeof payload.storyId === 'string' ? payload.storyId : null;
  }

  function errorMessage(name, payload) {
    if (!payload) return name;
    if (typeof payload === 'string') return `${name}: ${payload}`;
    const text = payload.message || payload.description || payload.title;
    if (text) return `${name}: ${text}`;
    if (Array.isArray(payload)) return `${name}: ${payload.map((e) => (e && e.message) || String(e)).join('; ')}`;
    return `${name}: ${JSON.stringify(jsonSafeCopy(payload))}`;
  }

  function waitFor(since, deadline, match, what) {
    return new Promise((resolve, reject) => {
      let cursor = since;
      let timer = null;
      const done = (fn, value) => {
        state.wake.delete(scan);
        clearTimeout(timer);
        fn(value);
      };
      function scan() {
        while (cursor < state.events.length) {
          const event = state.events[cursor++];
          try {
            if (match(event)) return done(resolve, event);
          } catch (error) {
            return done(reject, error);
          }
        }
      }
      state.wake.add(scan);
      timer = setTimeout(
        () => done(reject, new AgentError('timeout', `timed out after waiting for ${what}`)),
        remaining(deadline),
      );
      scan();
    });
  }

  function waitTerminal(storyId, since, deadline) {
    const terminal = supportsStoryFinished() ? 'storyFinished' : 'storyRendered';
    return waitFor(since, deadline, ({ name, payload }) => {
      if (name === INDEX_INVALIDATED) assertIndexValid();
      if (RENDER_FAILURES.includes(name)) throw new AgentError('render', errorMessage(name, payload));
      if (PLAY_FAILURES.includes(name)) throw new AgentError('play', errorMessage(name, payload));
      if (name !== terminal) return false;
      const id = payloadStoryId(payload);
      if (id !== null && id !== storyId) return false;
      if (payload && payload.status === 'error') throw new AgentError('play', `${name} reported status "error"`);
      return true;
    }, `${terminal} of ${storyId}`);
  }

  async function waitReady(timeoutMs) {
    const deadline = Date.now() + timeoutMs;
    while (!(preview() && window.__STORYBOOK_ADDONS_CHANNEL__)) {
      if (Date.now() > deadline) throw new AgentError('navigate', 'Storybook preview globals never appeared');
      await sleep(10);
    }
    attach(window.__STORYBOOK_ADDONS_CHANNEL__);
    const instance = window.__STORYBOOK_PREVIEW__;
    if (instance && typeof instance.ready === 'function') {
      await Promise.race([
        instance.ready(),
        sleep(remaining(deadline)).then(() => {
          throw new AgentError('navigate', 'Storybook preview.ready() timed out');
        }),
      ]);
    }
    injectStyle();
    return { storyFinished: supportsStoryFinished() };
  }

  async function loadStoryMeta(storyId) {
    assertIndexValid();
    const instance = window.__STORYBOOK_PREVIEW__;
    let story = null;
    if (instance && typeof instance.loadStory === 'function') {
      story = await instance.loadStory({ storyId });
    } else if (instance && instance.storyStore && typeof instance.storyStore.loadStory === 'function') {
      story = await instance.storyStore.loadStory({ storyId });
    } else {
      const store = window.__STORYBOOK_STORY_STORE__;
      if (store && typeof store.fromId === 'function') story = store.fromId(storyId);
    }
    if (!story) throw new AgentError('render', `story ${storyId} was not found in the Storybook store`);
    const p = story.parameters || {};
    return { parameters: jsonSafeCopy({ chromatic: p.chromatic, storydiff: p.storydiff, viewport: p.viewport, layout: p.layout }) };
  }

  function resetPage() {
    injectStyle();
    try { window.localStorage.clear(); } catch (_) {}
    try { window.sessionStorage.clear(); } catch (_) {}
    window.scrollTo(0, 0);
    const active = document.activeElement;
    if (active && active !== document.body && typeof active.blur === 'function') active.blur();
  }

  async function prepare(spec) {
    const deadline = Date.now() + spec.timeoutMs;
    const channel = state.channel;
    if (!channel) throw new AgentError('navigate', 'Storybook channel is not available');
    assertIndexValid();

    const globals = { ...state.initialGlobals, ...spec.globals };
    const globalsJson = stableJson(globals);
    const hasModeGlobals = Object.keys(spec.globals).length > 0;
    const urlStoryId = new URLSearchParams(window.location.search).get('id');
    const adoptsColdRender = state.currentStoryId === null && urlStoryId === spec.storyId && !hasModeGlobals;
    // A fresh page without mode globals is already pristine, and its story may have played
    // already: resetting here would blur the element that play() focused. Fresh pages with mode
    // globals boot without `?id=`, so globals apply before the story mounts and plays once.
    if (!adoptsColdRender) {
      resetPage();
      // resetStoryArgs and updateGlobals rerender without running play(). On the same story each
      // rerender finishes before the next step, so none races the forceRemount that runs play().
      const sameStory = state.currentStoryId === spec.storyId;
      const rerender = async (name, payload, ack) => {
        state.events.length = 0;
        channel.emit(name, payload);
        if (ack) {
          await waitFor(0, Math.min(deadline, Date.now() + 1000), (e) => e.name === ack, ack).catch(() => {});
        }
        if (sameStory) await waitTerminal(spec.storyId, 0, deadline).catch(unlessFatal);
      };
      if (state.argsDirty && state.currentStoryId) {
        await rerender('resetStoryArgs', { storyId: state.currentStoryId });
      }
      const untouched = state.currentGlobalsJson === null && !hasModeGlobals;
      if (state.currentGlobalsJson !== globalsJson && !untouched) {
        await rerender('updateGlobals', { globals }, 'globalsUpdated');
      }
      state.events.length = 0;
      if (sameStory) {
        channel.emit('forceRemount', { storyId: spec.storyId });
      } else {
        channel.emit('setCurrentStory', { storyId: spec.storyId, viewMode: 'story' });
      }
    }
    state.currentStoryId = spec.storyId;
    state.currentGlobalsJson = globalsJson;
    state.argsDirty = false;
    await waitTerminal(spec.storyId, 0, deadline);
    assertIndexValid();
    return { storyId: spec.storyId };
  }

  // The document plus every open shadow root under it.
  function allRoots() {
    const roots = [document];
    for (let i = 0; i < roots.length; i++) {
      for (const el of roots[i].querySelectorAll('*')) {
        if (el.shadowRoot) roots.push(el.shadowRoot);
      }
    }
    return roots;
  }

  const queryRoots = (roots, selector) => roots.flatMap((root) => [...root.querySelectorAll(selector)]);

  function freezeAnimations(pauseAtEnd, roots) {
    if (typeof document.getAnimations !== 'function') return;
    const animations = new Set();
    for (const root of roots) {
      if (typeof root.getAnimations === 'function') for (const a of root.getAnimations()) animations.add(a);
    }
    for (const anim of animations) {
      try {
        const timing = anim.effect && anim.effect.getComputedTiming ? anim.effect.getComputedTiming() : null;
        const finite = timing && Number.isFinite(timing.endTime);
        if (finite && pauseAtEnd) {
          anim.finish();
        } else {
          // Pausing at frame 0 rendered varying frames in Chromium; cancel() reverts to the
          // underlying style deterministically.
          anim.cancel();
        }
      } catch (_) {
        // Animations with a zero playback rate cannot finish; leave them as they are.
      }
    }
  }

  function measure(spec) {
    const root = document.documentElement;
    const body = document.body;
    const scrollX = window.scrollX;
    const scrollY = window.scrollY;
    for (const selector of spec.ignoreSelectors) {
      try {
        root.matches(selector);
      } catch (_) {
        throw new AgentError('settle', `invalid ignoreSelectors entry ${JSON.stringify(selector)}`);
      }
    }
    const ignoreRects = [];
    for (const el of queryRoots(allRoots(), [...IGNORE_SELECTORS, ...spec.ignoreSelectors].join(','))) {
      const r = el.getBoundingClientRect();
      if (r.width > 0 && r.height > 0) {
        ignoreRects.push({ x: r.left + scrollX, y: r.top + scrollY, width: r.width, height: r.height });
      }
    }
    return {
      scrollWidth: Math.max(root.scrollWidth, body ? body.scrollWidth : 0),
      scrollHeight: Math.max(root.scrollHeight, body ? body.scrollHeight : 0),
      dpr: window.devicePixelRatio || 1,
      ignoreRects,
    };
  }

  async function settle(spec) {
    const deadline = Date.now() + spec.timeoutMs;
    assertIndexValid();
    injectStyle();
    if (document.fonts && document.fonts.ready) await bounded(document.fonts.ready, remaining(deadline));
    const roots = allRoots();
    const images = queryRoots(roots, 'img');
    for (const img of images) {
      if (img.loading === 'lazy') img.loading = 'eager';
    }
    await Promise.all(images.map((img) => bounded(img.decode(), remaining(deadline))));
    for (const video of queryRoots(roots, 'video')) {
      video.pause();
      video.currentTime = 0;
    }
    if (spec.waitForAriaBusy) {
      while (queryRoots(allRoots(), '[aria-busy="true"]').length > 0) {
        if (Date.now() >= deadline) throw new AgentError('timeout', 'timed out waiting for aria-busy="true" to clear');
        await sleep(25);
      }
      if (Date.now() > deadline) throw new AgentError('timeout', 'timed out waiting for aria-busy="true" to clear');
    }
    freezeAnimations(spec.pauseAnimationAtEnd, roots);
    if (spec.delayMs > 0) {
      if (remaining(deadline) < spec.delayMs) {
        throw new AgentError('timeout', `delay ${spec.delayMs}ms exceeds remaining capture timeout`);
      }
      await sleep(spec.delayMs);
      if (Date.now() > deadline) {
        throw new AgentError('timeout', `delay ${spec.delayMs}ms exceeded capture timeout`);
      }
      freezeAnimations(spec.pauseAnimationAtEnd, allRoots());
    }
    await frame();
    await frame();
    if (Date.now() > deadline) throw new AgentError('timeout', 'settle exceeded capture timeout');
    assertIndexValid();
    return measure(spec);
  }

  function expose(phase, fn) {
    return async (...args) => {
      try {
        return { ok: true, value: await fn(...args) };
      } catch (error) {
        const message = error && error.message ? error.message : String(error);
        return { ok: false, phase: (error && error.phase) || phase, message };
      }
    };
  }

  const api = {
    indexInvalidated: false,
    waitReady: expose('navigate', waitReady),
    loadStoryMeta: expose('render', loadStoryMeta),
    prepare: expose('render', prepare),
    settle: expose('settle', settle),
    checkIndexValid: expose('render', async () => { assertIndexValid(); return true; }),
  };
  Object.defineProperty(window, '__storydiff', { value: api, configurable: false, enumerable: false });
})();
