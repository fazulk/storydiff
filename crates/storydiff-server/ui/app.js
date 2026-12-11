(() => {
  'use strict';

  const STATIC_DATA = window.__STORYDIFF_STATIC_DATA__ || null;


  const VERDICT = {
    changed: { label: 'Changed', tone: 'amber' },
    new: { label: 'New', tone: 'sky' },
    removed: { label: 'Removed', tone: 'violet' },
    errored: { label: 'Errored', tone: 'rose' },
    unchanged: { label: 'Unchanged', tone: 'slate' },
    skipped: { label: 'Skipped', tone: 'slate' },
  };

  const STATUS_TONE = {
    passed: 'emerald',
    accepted: 'emerald',
    pending: 'amber',
    rejected: 'rose',
    failed: 'rose',
    incomplete: 'slate',
  };

  const DECISION = {
    accepted: { glyph: '✓', label: 'Accepted', tone: 'emerald' },
    rejected: { glyph: '✕', label: 'Rejected', tone: 'rose' },
    pending: { glyph: '●', label: 'Pending review', tone: 'amber' },
    none: { glyph: '', label: 'No review needed', tone: 'slate' },
  };

  const EVENT_TONE = { accept: 'emerald', reject: 'rose', reset: 'slate' };
  const EVENT_VERB = { accept: 'accepted', reject: 'rejected', reset: 'reset' };

  const FILTERS = [
    { id: 'review', label: 'Needs review', test: (r) => r.needs_review && r.decision === 'pending' },
    { id: 'changed', label: 'Changed', test: (r) => r.verdict.kind === 'changed' },
    { id: 'new', label: 'New', test: (r) => r.verdict.kind === 'new' },
    { id: 'removed', label: 'Removed', test: (r) => r.verdict.kind === 'removed' },
    { id: 'errored', label: 'Errored', test: (r) => r.verdict.kind === 'errored' },
    { id: 'all', label: 'All', test: () => true },
    {
      id: 'unchanged',
      label: 'Unchanged',
      title: 'Unchanged and skipped snapshots',
      test: (r) => r.verdict.kind === 'unchanged' || r.verdict.kind === 'skipped',
    },
  ];

  const VIEWS = [
    { id: 'side', key: '1', label: 'Side by side' },
    { id: 'swipe', key: '2', label: 'Swipe' },
    { id: 'diff', key: '3', label: 'Diff' },
    { id: 'onion', key: '4', label: 'Onion skin' },
  ];

  const ZOOMS = [
    { id: 'fit', label: 'Fit' },
    { id: '1', label: '100%' },
    { id: '2', label: '200%' },
  ];

  const LEGEND = [
    ['Changed', 'var(--diff-changed)'],
    ['Anti-aliased', 'var(--diff-aa)'],
    ['Overflow', 'var(--diff-overflow)'],
    ['Ignored', 'var(--diff-ignored)'],
  ];

  const MATCH_TIER = {
    file_hash: 'identical file',
    pixel_hash: 'identical pixels',
    within_tolerance: 'within tolerance',
  };

  const SKIP_REASON = {
    disabled: 'snapshots are disabled for this story',
    mode_disabled: 'this mode is disabled for the story',
    filtered: 'left out of this run by a filter; the baseline carries forward',
  };

  const SHORTCUTS = [
    [['j', '↓'], 'Next snapshot'],
    [['k', '↑'], 'Previous snapshot'],
    [['a'], 'Accept snapshot'],
    [['r'], 'Reject snapshot'],
    [['u'], 'Reset review'],
    [['1', '2', '3', '4'], 'Side by side · Swipe · Diff · Onion skin'],
    [['b'], 'Blink baseline and head (onion skin)'],
    [['m'], 'Toggle changed-region boxes'],
    [['z'], 'Toggle Fit and 100% zoom'],
    [['/'], 'Search stories'],
    [['?'], 'Show this help'],
  ];


  const $ = (sel) => document.querySelector(sel);

  function el(tag, props, ...children) {
    const node = document.createElement(tag);
    for (const [key, value] of Object.entries(props || {})) {
      if (value == null || value === false) continue;
      if (key === 'class') node.className = value;
      else if (key === 'style') {
        for (const [name, v] of Object.entries(value)) {
          if (name.startsWith('--')) node.style.setProperty(name, v);
          else node.style[name] = v;
        }
      }
      else if (key.startsWith('on')) node.addEventListener(key.slice(2), value);
      else if (key === 'value' || key === 'checked') node[key] = value;
      else node.setAttribute(key, value === true ? '' : String(value));
    }
    for (const child of children.flat(Infinity)) {
      if (child == null || child === false) continue;
      node.append(child instanceof Node ? child : String(child));
    }
    return node;
  }

  const px = (n) => `${Math.round(n)}px`;
  const clamp = (n, lo, hi) => Math.min(hi, Math.max(lo, n));
  const num = (n) => Number(n || 0).toLocaleString('en-US');

  function storage(kind) {
    try {
      return window[kind] || null;
    } catch {
      return null;
    }
  }

  function readPref(key, kind = 'localStorage') {
    try {
      return storage(kind)?.getItem(`storydiff.${key}`) ?? null;
    } catch {
      return null;
    }
  }

  function writePref(key, value, kind = 'localStorage') {
    try {
      const area = storage(kind);
      if (!area) return;
      if (value == null || value === '') area.removeItem(`storydiff.${key}`);
      else area.setItem(`storydiff.${key}`, value);
    } catch {}
  }

  function percent(ratio) {
    const pct = Number(ratio || 0) * 100;
    if (pct === 0) return '0%';
    return `${pct < 0.01 ? pct.toFixed(4) : pct.toFixed(2)}%`;
  }

  function relTime(iso) {
    const then = Date.parse(iso);
    if (Number.isNaN(then)) return '';
    const s = Math.max(0, (Date.now() - then) / 1000);
    if (s < 45) return 'just now';
    if (s < 3600) return `${Math.round(s / 60)}m ago`;
    if (s < 86400) return `${Math.round(s / 3600)}h ago`;
    if (s < 86400 * 30) return `${Math.round(s / 86400)}d ago`;
    return new Date(then).toLocaleDateString();
  }

  const absTime = (iso) => new Date(iso).toLocaleString();
  const dims = (img) => (img ? `${img.width}×${img.height}` : '');

  function shellQuote(value) {
    return /^[A-Za-z0-9@._:/=-]+$/.test(value) ? value : `'${value.replace(/'/g, `'\\''`)}'`;
  }

  async function copyText(text) {
    try {
      await navigator.clipboard.writeText(text);
    } catch {
      const area = el('textarea', { style: { position: 'fixed', opacity: '0' } }, text);
      document.body.append(area);
      area.select();
      document.execCommand('copy');
      area.remove();
    }
    toast(`Copied ${text.length > 64 ? 'command' : text}`);
  }

  function pill(text, tone, plain) {
    return el('span', { class: `pill tone-${tone}${plain ? ' plain' : ''}` }, text);
  }

  function cmdChip(command) {
    return el(
      'span',
      { class: 'cmd' },
      el('code', { title: command }, command),
      el('button', { type: 'button', onclick: () => copyText(command) }, 'Copy'),
    );
  }


  function knownPref(key, options, fallback) {
    const value = readPref(key);
    return options.some((o) => o.id === value) ? value : fallback;
  }

  const state = {
    live: !STATIC_DATA,
    health: null,
    builds: [],
    build: null,
    key: null,
    filter: 'all',
    query: '',
    view: knownPref('view', VIEWS, 'side'),
    zoom: knownPref('zoom', ZOOMS, '1'),
    regions: readPref('regions') !== 'off',
    mask: false,
    swipe: 50,
    onion: 50,
    blink: false,
    focusRegion: null,
    historyOpen: false,
    busy: false,
    reviewer: readPref('reviewer') || '',
    comment: '',
    token: readPref('token', 'sessionStorage') || '',
    error: null,
  };

  let blinkTimer = null;
  let lastScale = 1;
  let viewerWidth = 0;
  let lastRefresh = 0;

  const canReview = () => state.live && !!state.health && !state.health.read_only && !!state.build;
  const filterDef = (id) => FILTERS.find((f) => f.id === id) || FILTERS.find((f) => f.id === 'all');
  const currentRow = () => state.build?.rows.find((r) => r.key === state.key) || null;
  const buildId = () => state.build?.header.id;
  const rowsWith = (...decisions) => state.build?.rows.filter((r) => decisions.includes(r.decision)) || [];
  const isComparable = (row) => row.verdict.kind === 'changed' && !!row.baseline && !!row.head;

  function syncListItem(detail) {
    const item = state.builds.find((b) => b.id === detail.header.id);
    if (item) Object.assign(item, listItemFromDetail(detail));
  }

  function matchesQuery(row) {
    const terms = state.query.toLowerCase().split(/\s+/).filter(Boolean);
    if (!terms.length) return true;
    const hay = `${row.key} ${row.title} ${row.name} ${row.mode} ${row.import_path}`.toLowerCase();
    return terms.every((t) => hay.includes(t));
  }

  function visibleRows() {
    if (!state.build) return [];
    const { test } = filterDef(state.filter);
    return state.build.rows.filter((r) => test(r) && matchesQuery(r));
  }

  function defaultFilter(build) {
    for (const id of ['review', 'errored', 'changed']) {
      if (build.rows.some(filterDef(id).test)) return id;
    }
    return 'all';
  }

  function listItemFromDetail(detail) {
    const h = detail.header;
    return {
      id: h.id,
      created_at: h.created_at,
      git: h.git,
      status: detail.status,
      counts: detail.counts,
      review_count: detail.reviews.length,
      complete: detail.complete,
    };
  }


  function readRoute() {
    const params = new URLSearchParams(location.hash.slice(1));
    return { build: params.get('build'), key: params.get('key'), view: params.get('view') };
  }

  function writeRoute() {
    if (!state.build) return;
    const params = new URLSearchParams();
    params.set('build', buildId());
    if (state.key) params.set('key', state.key);
    params.set('view', state.view);
    const hash = `#${params}`;
    if (hash !== location.hash) {
      try {
        history.replaceState(null, '', hash);
      } catch {}
    }
  }


  async function api(path, options = {}) {
    const response = await fetch(path, {
      ...options,
      headers: { Accept: 'application/json', ...(options.headers || {}) },
      cache: 'no-store',
    });
    let body = null;
    try {
      body = await response.json();
    } catch {}
    if (!response.ok) {
      const error = new Error(body?.error || `${response.status} ${response.statusText}`);
      error.status = response.status;
      throw error;
    }
    return body;
  }

  function postReview(targetBuildId, body) {
    const headers = { 'Content-Type': 'application/json', 'X-Storydiff-Request': '1' };
    if (state.token) headers.Authorization = `Bearer ${state.token}`;
    return api(`/api/builds/${encodeURIComponent(targetBuildId)}/reviews`, {
      method: 'POST',
      headers,
      body: JSON.stringify(body),
    });
  }

  let buildLoadSeq = 0;

  async function loadBuilds() {
    const { builds } = await api('/api/builds');
    state.builds = builds;
  }

  async function loadBuild(id, preferKey) {
    const seq = ++buildLoadSeq;
    const detail = await api(`/api/builds/${encodeURIComponent(id)}`);
    if (seq !== buildLoadSeq) return;
    setBuild(detail, preferKey);
  }

  function setBuild(detail, preferKey) {
    const fresh = !state.build || state.build.header.id !== detail.header.id;
    state.build = detail;
    if (fresh) {
      state.filter = defaultFilter(detail);
      state.focusRegion = null;
    }
    const keep = preferKey && detail.rows.some((r) => r.key === preferKey) ? preferKey : null;
    if (keep && !visibleRows().some((r) => r.key === keep)) state.filter = 'all';
    state.key = keep || visibleRows()[0]?.key || detail.rows[0]?.key || null;
    syncListItem(detail);
    render();
  }


  async function submitReview(decision, keys, { advance = false, label, targetBuildId, requestBody } = {}) {
    if (!canReview() || state.busy || !keys.length) return;
    const target = targetBuildId || buildId();
    if (!target) return;
    const before = visibleRows().map((r) => r.key);
    const index = before.indexOf(state.key);
    const body = requestBody || {
      decision,
      keys,
      ...(state.reviewer.trim() ? { reviewer: state.reviewer.trim() } : {}),
      ...(state.comment.trim() ? { comment: state.comment.trim() } : {}),
    };
    state.busy = true;
    renderTopbar();
    renderReviewButtons();
    let retry = false;
    try {
      const result = await postReview(target, body);
      syncListItem(result.build);
      if (buildId() === target) {
        state.comment = '';
        const current = state.key;
        state.build = result.build;
        if (advance) {
          const after = new Set(visibleRows().map((r) => r.key));
          const next = before.slice(index + 1).find((k) => after.has(k));
          state.key = next || (after.has(current) ? current : [...after].pop() || current);
          state.focusRegion = null;
        }
      }
      toast(`${EVENT_VERB[decision][0].toUpperCase()}${EVENT_VERB[decision].slice(1)} ${label}`, EVENT_TONE[decision]);
      if (result.github?.error) {
        toast(`Saved review, but GitHub sync failed: ${result.github.error}`, 'rose');
      } else if (result.github?.synced) {
        toast(`GitHub PR status updated to ${result.github.state}`, 'emerald');
      } else if (result.github?.skipped_reason) {
        toast(`Saved review (GitHub sync skipped: ${result.github.skipped_reason})`, 'slate');
      }
    } catch (error) {
      if (error.status === 401) retry = await askToken(error.message);
      else toast(error.message, 'rose');
    } finally {
      state.busy = false;
      render();
    }
    if (retry) await submitReview(decision, keys, { advance, label, targetBuildId: target, requestBody: body });
  }

  function reviewCurrent(decision) {
    const row = currentRow();
    if (!row || !row.needs_review) return;
    if (!canReview()) {
      toast(state.live ? 'This server is read-only' : 'Static report: review with the CLI', 'slate');
      return;
    }
    submitReview(decision, [row.key], { advance: decision !== 'reset', label: row.key });
  }

  async function acceptAllPending() {
    const keys = rowsWith('pending').map((r) => r.key);
    if (!keys.length) return;
    if (keys.length > 1) {
      const ok = await confirmModal(
        `Accept ${keys.length} pending snapshots?`,
        'Each acceptance is pinned to the exact head pixels captured in this build, so later captures still need review.',
        'Accept all',
      );
      if (!ok) return;
    }
    submitReview('accept', keys, { label: `${keys.length} snapshot${keys.length === 1 ? '' : 's'}` });
  }

  async function resetAll() {
    const keys = rowsWith('accepted', 'rejected').map((r) => r.key);
    if (!keys.length) return;
    const ok = await confirmModal(
      `Reset ${keys.length} reviewed snapshot${keys.length === 1 ? '' : 's'}?`,
      'Each returns to its initial decision. Earlier review events stay in the history.',
      'Reset all',
    );
    if (ok) submitReview('reset', keys, { label: `${keys.length} snapshots` });
  }


  function render() {
    renderTopbar();
    renderBanner();
    renderFilters();
    renderList();
    renderStage();
    renderHistory();
    writeRoute();
  }

  function buildLabel(b) {
    const parts = [b.git?.branch || 'no branch'];
    if (b.git?.commit) parts.push(b.git.commit.slice(0, 7));
    if (b.git?.pr) parts.push(`#${b.git.pr}`);
    parts.push(b.status);
    parts.push(relTime(b.created_at));
    return parts.join(' · ');
  }

  function renderTopbar() {
    const select = $('#build-select');
    select.replaceChildren(
      ...state.builds.map((b) =>
        el('option', { value: b.id, selected: b.id === buildId(), title: `${b.id} · ${absTime(b.created_at)}` }, buildLabel(b)),
      ),
    );
    select.disabled = !state.live || state.busy || state.builds.length < 2;

    const status = $('#build-status');
    status.className = `pill tone-${STATUS_TONE[state.build?.status] || 'slate'}`;
    status.textContent = state.build?.status || '';
    const pending = rowsWith('pending').length;

    const counts = $('#build-counts');
    counts.replaceChildren();
    if (state.build) {
      const c = state.build.counts;
      const entries = [
        ['snapshots', c.total],
        ['changed', c.changed],
        ['new', c.new],
        ['removed', c.removed],
        ['errored', c.errored],
        ['pending', pending],
      ];
      for (const [label, value] of entries) {
        if (label !== 'snapshots' && !value) continue;
        counts.append(el('span', {}, el('b', {}, num(value)), ` ${label}`));
      }
    }

    const reviewed = rowsWith('accepted', 'rejected').length > 0;
    const acceptAll = $('#accept-all');
    acceptAll.hidden = !canReview();
    acceptAll.disabled = state.busy || pending === 0;
    acceptAll.textContent = pending ? `Accept all pending (${pending})` : 'Nothing pending';
    const reset = $('#reset-all');
    reset.hidden = !canReview();
    reset.disabled = state.busy || !reviewed;

    const historyToggle = $('#history-toggle');
    historyToggle.textContent = `History${state.build ? ` (${state.build.reviews.length})` : ''}`;
    historyToggle.setAttribute('aria-expanded', String(state.historyOpen));
  }

  function renderBanner() {
    const banner = $('#banner');
    banner.className = 'banner';
    banner.replaceChildren();
    if (state.error) {
      banner.classList.add('is-error');
      banner.append(
        el('strong', {}, 'Could not reach the storydiff server.'),
        el('span', {}, state.error),
        el('button', { class: 'btn btn-small', type: 'button', onclick: () => location.reload() }, 'Retry'),
      );
      banner.hidden = false;
      return;
    }
    if (!state.build) {
      banner.hidden = true;
      return;
    }
    const b = state.build;
    const notes = [];
    if (!b.complete) {
      notes.push(el('span', {}, el('strong', {}, 'Incomplete build. '), 'Some shards are still missing; rows from them will appear once they are written.'));
    }
    if (b.summary?.env_mismatch) {
      notes.push(el('span', {}, el('strong', {}, 'Environment mismatch. '), 'The baseline was captured with a different OS, browser, or storydiff version.'));
    }
    if (!state.live || state.health?.read_only) {
      const id = b.header.id;
      const row = currentRow();
      const commands = [];
      if (row?.needs_review) commands.push(`storydiff review accept --build ${id} --key ${shellQuote(row.key)}`);
      if (b.complete) commands.push(`storydiff review accept --build ${id} --all`);
      notes.push(
        el('span', {}, el('strong', {}, state.live ? 'Read-only server. ' : 'Static report. '), 'Approve from a checkout with the CLI:'),
        el('span', { class: 'cmds' }, commands.map(cmdChip)),
      );
    }
    banner.append(...notes);
    banner.hidden = notes.length === 0;
  }

  function renderFilters() {
    const root = $('#filters');
    root.replaceChildren();
    if (!state.build) return;
    for (const f of FILTERS) {
      const count = state.build.rows.filter((r) => f.test(r) && matchesQuery(r)).length;
      root.append(
        el(
          'button',
          {
            class: `filter${count ? '' : ' is-empty'}`,
            type: 'button',
            role: 'tab',
            title: f.title,
            'aria-selected': String(state.filter === f.id),
            onclick: () => setFilter(f.id),
          },
          f.label,
          el('span', { class: 'n' }, num(count)),
        ),
      );
    }
  }

  function storyButton(row) {
    const verdict = VERDICT[row.verdict.kind];
    const decision = DECISION[row.decision];
    const meta = [];
    if (row.mode !== 'default') meta.push(el('span', { class: 'tag' }, row.mode));
    meta.push(el('span', { class: 'mono' }, row.story_id));
    const right = [pill(verdict.label, verdict.tone, true)];
    if (row.verdict.kind === 'changed') right.push(el('span', { class: 'px' }, `${num(row.verdict.diff_pixels)} px`));
    const warnings = [];
    if (row.unstable) warnings.push(el('span', { class: 'warn-dot', title: 'Unstable: captures never converged' }));
    if (row.hot_mismatch) warnings.push(el('span', { class: 'warn-dot hot', title: 'Hot capture disagreed with a fresh one: state may leak between stories' }));
    return el(
      'button',
      {
        class: 'story',
        type: 'button',
        role: 'option',
        'data-key': row.key,
        'aria-selected': String(row.key === state.key),
        title: row.key,
        onclick: () => select(row.key),
      },
      el('span', { class: `decision ${row.decision}`, title: decision.label }, decision.glyph),
      el('span', { class: 'name' }, row.name || row.story_id),
      el('span', { class: 'right' }, right),
      el('span', { class: 'meta' }, meta, warnings),
    );
  }

  function renderList() {
    const list = $('#story-list');
    list.replaceChildren();
    if (!state.build) return;
    const rows = visibleRows();
    if (!rows.length) {
      const empty = el('div', { class: 'list-empty' }, el('div', {}, state.query ? 'No snapshots match your search.' : `No ${filterDef(state.filter).label.toLowerCase()} snapshots.`));
      if (state.filter !== 'all') empty.append(el('button', { class: 'btn btn-small', type: 'button', onclick: () => setFilter('all') }, 'Show all'));
      list.append(empty);
      return;
    }
    let group = null;
    for (const row of rows) {
      const title = row.title || row.import_path;
      if (title !== group) {
        group = title;
        list.append(el('div', { class: 'group-title', title }, title));
      }
      list.append(storyButton(row));
    }
    revealSelected();
  }

  function revealSelected() {
    const node = $('#story-list .story[aria-selected="true"]');
    node?.scrollIntoView({ block: 'nearest' });
  }


  function placeholder(title, text, extra) {
    return el('div', { class: 'placeholder' }, el('h2', {}, title), text ? el('p', {}, text) : null, extra);
  }

  function renderStage() {
    stopBlink();
    const stage = $('#stage');
    stage.replaceChildren();
    if (!state.build) {
      if (state.error) stage.append(placeholder('Server unavailable', state.error));
      else if (state.live && state.health) {
        stage.append(
          placeholder(
            'No builds yet',
            'Capture your Storybook to create the first build, then refresh this page.',
            cmdChip('storydiff run --storybook ./storybook-static'),
          ),
        );
      } else stage.append(placeholder('Loading builds…'));
      return;
    }
    const row = currentRow();
    if (!row) {
      stage.append(
        state.build.rows.length
          ? placeholder('Nothing selected', 'Pick a snapshot from the list.')
          : placeholder('This build has no snapshots yet', state.build.complete ? null : 'Its shards have not been written.'),
      );
      return;
    }
    stage.append(storyHead(row));
    const bar = reviewBar(row);
    if (bar) stage.append(bar);
    const kind = row.verdict.kind;
    if (isComparable(row)) {
      stage.append(viewToolbar(row));
    } else if (row.baseline || row.head) {
      stage.append(zoomOnlyToolbar());
    }
    const viewer = el('div', { class: 'viewer', id: 'viewer' });
    stage.append(viewer);
    if (kind === 'changed' && row.verdict.regions?.length) stage.append(regionPills(row));
    paintViewer();
  }

  function storyHead(row) {
    const verdict = VERDICT[row.verdict.kind];
    const decision = DECISION[row.decision];
    const badges = [pill(verdict.label, verdict.tone)];
    if (row.needs_review) badges.push(pill(decision.label, decision.tone));
    if (row.unstable) badges.push(pill('Unstable', 'amber'));
    if (row.hot_mismatch) badges.push(pill('Hot mismatch', 'violet'));
    if (row.truncated) badges.push(pill('Truncated', 'sky'));

    const sub = [
      el('code', { class: 'key', title: 'Copy snapshot key', onclick: () => copyText(row.key) }, row.key),
      el('code', {}, row.import_path),
      el('span', {}, `captured in ${num(row.capture_ms)} ms`),
    ];

    return el(
      'section',
      { class: 'story-head' },
      el(
        'div',
        { class: 'story-title-row' },
        el(
          'div',
          { class: 'story-title' },
          el('h1', {}, row.title ? el('span', { class: 'crumb' }, `${row.title} / `) : null, row.name || row.story_id),
          el('div', { class: 'story-sub' }, sub),
        ),
        el('div', { class: 'story-badges' }, badges),
      ),
      statsLine(row),
    );
  }

  function statsLine(row) {
    const v = row.verdict;
    const items = [];
    const stat = (label, value, cls) => el('span', { class: cls }, `${label} `, el('b', {}, value));
    if (v.kind === 'changed') {
      items.push(stat('diff', `${num(v.diff_pixels)} px`));
      items.push(stat('ratio', percent(v.diff_ratio)));
      items.push(stat('aa', num(v.aa_pixels)));
      if (v.overflow_pixels) items.push(stat('overflow', num(v.overflow_pixels)));
      if (v.ignored_pixels) items.push(stat('ignored', num(v.ignored_pixels)));
      items.push(stat('max Δ', Number(v.max_delta || 0).toFixed(3)));
      const dc = v.dimension_change;
      if (dc) {
        items.push(stat('size', `${dc.base_width}×${dc.base_height} → ${dc.head_width}×${dc.head_height}`, 'dim-change'));
      } else if (row.head) {
        items.push(stat('size', dims(row.head)));
      }
    } else if (row.head || row.baseline) {
      items.push(stat('size', dims(row.head || row.baseline)));
    }
    if (v.kind === 'unchanged') items.push(stat('match', MATCH_TIER[v.tier] || v.tier));
    if (row.ignore_rects?.length) items.push(stat('ignore regions', num(row.ignore_rects.length)));
    return items.length ? el('div', { class: 'stats' }, items) : null;
  }

  function reviewBar(row) {
    if (!row.needs_review) return null;
    if (!canReview()) return null;
    const button = (decision, label, key, cls) =>
      el(
        'button',
        {
          class: `btn ${cls}`,
          type: 'button',
          'data-decision': decision,
          onclick: () => reviewCurrent(decision),
        },
        label,
        el('kbd', {}, key),
      );
    const accept = button('accept', 'Accept', 'a', `btn-accept${row.decision === 'accepted' ? ' is-active' : ''}`);
    const reject = button('reject', 'Reject', 'r', `btn-reject${row.decision === 'rejected' ? ' is-active' : ''}`);
    const reset = button('reset', 'Reset', 'u', 'btn-ghost');
    const reviewer = el('input', {
      class: 'reviewer',
      name: 'reviewer',
      type: 'text',
      placeholder: 'Reviewer',
      'aria-label': 'Reviewer name',
      maxlength: '200',
      value: state.reviewer,
      oninput: (e) => {
        state.reviewer = e.target.value;
        writePref('reviewer', state.reviewer.trim());
      },
    });
    const comment = el('input', {
      class: 'comment',
      name: 'comment',
      type: 'text',
      placeholder: 'Comment (optional)',
      'aria-label': 'Review comment',
      maxlength: '10000',
      value: state.comment,
      oninput: (e) => {
        state.comment = e.target.value;
      },
      onkeydown: (e) => {
        if (e.key === 'Enter' && (e.metaKey || e.ctrlKey)) reviewCurrent('accept');
      },
    });
    const bar = el('section', { class: 'review-bar', id: 'review-bar' }, accept, reject, reset, el('div', { class: 'fields' }, reviewer, comment));
    renderReviewButtons(bar);
    return bar;
  }

  function renderReviewButtons(root = $('#review-bar')) {
    if (!root) return;
    for (const button of root.querySelectorAll('button[data-decision]')) button.disabled = state.busy;
  }

  function segmented(items, active, onPick) {
    return el(
      'div',
      { class: 'seg', role: 'group' },
      items.map((item) =>
        el(
          'button',
          {
            type: 'button',
            'aria-pressed': String(item.id === active),
            title: item.key ? `${item.label} (${item.key})` : item.label,
            onclick: () => onPick(item.id),
          },
          item.label,
          item.key ? el('span', { class: 'k' }, item.key) : null,
        ),
      ),
    );
  }

  function zoomOnlyToolbar() {
    return el('div', { class: 'toolbar' }, segmented(ZOOMS, state.zoom, setZoom));
  }

  function viewToolbar(row) {
    const parts = [
      segmented(VIEWS, state.view, setView),
      segmented(ZOOMS, state.zoom, setZoom),
      el(
        'label',
        { class: 'toggle', title: 'Changed-region boxes (m)' },
        el('input', { type: 'checkbox', checked: state.regions, onchange: (e) => setRegions(e.target.checked) }),
        'Regions',
      ),
      el('span', { class: 'spacer' }),
    ];
    if (state.view === 'swipe') {
      parts.push(
        el(
          'label',
          {},
          'Baseline',
          el('input', {
            id: 'swipe-range',
            type: 'range',
            min: '0',
            max: '100',
            step: '0.5',
            value: String(state.swipe),
            'aria-label': 'Swipe position',
            oninput: (e) => setSwipe(Number(e.target.value)),
          }),
          'Head',
        ),
      );
    } else if (state.view === 'onion') {
      parts.push(
        el(
          'label',
          {},
          'Head opacity',
          el('input', {
            id: 'onion-range',
            type: 'range',
            min: '0',
            max: '100',
            value: String(state.onion),
            'aria-label': 'Head opacity',
            disabled: state.blink,
            oninput: (e) => setOnion(Number(e.target.value)),
          }),
        ),
        el('button', { class: `btn btn-small${state.blink ? ' btn-primary' : ''}`, type: 'button', onclick: toggleBlink }, state.blink ? 'Stop blink' : 'Blink', el('kbd', {}, 'b')),
        el('span', { class: 'blink-state', id: 'blink-state' }),
      );
    } else if (state.view === 'diff') {
      parts.push(
        el(
          'label',
          { class: 'toggle', title: 'Show the 2-bit change mask over the head capture' },
          el('input', {
            type: 'checkbox',
            checked: state.mask,
            disabled: !row.urls.mask,
            onchange: (e) => {
              state.mask = e.target.checked;
              paintViewer();
            },
          }),
          'Mask on head',
        ),
        el(
          'span',
          { class: 'legend' },
          LEGEND.map(([label, color]) => el('span', {}, el('i', { style: { background: color } }), label)),
        ),
      );
    }
    return el('div', { class: 'toolbar' }, parts);
  }

  function regionPills(row) {
    const regions = row.verdict.regions;
    return el(
      'div',
      { class: 'regions' },
      el('span', { class: 'label' }, `${regions.length} changed region${regions.length === 1 ? '' : 's'}`),
      regions.map((r, i) =>
        el(
          'button',
          {
            class: `region-pill${state.focusRegion === i ? ' is-focus' : ''}`,
            type: 'button',
            title: 'Jump to this region',
            onclick: () => focusRegion(i),
          },
          `#${i + 1} ${r.x},${r.y} ${r.width}×${r.height}`,
        ),
      ),
    );
  }


  function contentWidth(node) {
    const style = getComputedStyle(node);
    return node.clientWidth - parseFloat(style.paddingLeft) - parseFloat(style.paddingRight);
  }

  function scaleFor(width, available) {
    lastScale = state.zoom === 'fit' ? clamp(available / Math.max(1, width), 0.02, 1) : Number(state.zoom);
    return lastScale;
  }

  const viewerScale = (viewer, width) => scaleFor(width, contentWidth(viewer) - 2);

  function image(url, size, scale, alt, props = {}) {
    const w = size.width * scale;
    const h = size.height * scale;
    return el('img', { src: url, alt, draggable: 'false', decoding: 'async', ...props, style: { width: px(w), height: px(h), ...(props.style || {}) } });
  }

  function frame(size, scale, cls, children) {
    return el(
      'div',
      { class: `frame ${cls || ''}${scale >= 2 ? ' pixelated' : ''}`, style: { width: px(size.width * scale), height: px(size.height * scale) } },
      children,
    );
  }

  function regionBoxes(row, scale) {
    const v = row.verdict;
    if (!state.regions || v.kind !== 'changed') return [];
    const box = (r, cls, i) =>
      el('div', {
        class: `region-box ${cls}${state.focusRegion === i ? ' is-focus' : ''}`,
        style: { left: px(r.x * scale), top: px(r.y * scale), width: px(Math.max(2, r.width * scale)), height: px(Math.max(2, r.height * scale)) },
      });
    if (v.regions?.length) return v.regions.map((r, i) => box(r, '', i));
    return v.bbox ? [box(v.bbox, 'bbox', -1)] : [];
  }

  const label = (text, side) => el('span', { class: `frame-label ${side}` }, text);

  function canvasSize(row) {
    const b = row.baseline;
    const h = row.head;
    return { width: Math.max(b.width, h.width), height: Math.max(b.height, h.height) };
  }

  function paintViewer() {
    const viewer = $('#viewer');
    const row = currentRow();
    if (!viewer || !row) return;
    stopBlink();
    viewer.replaceChildren();
    viewer.className = 'viewer';
    viewerWidth = viewer.clientWidth;
    const kind = row.verdict.kind;
    if (isComparable(row)) {
      ({ side: paintSide, swipe: paintSwipe, diff: paintDiff, onion: paintOnion })[state.view](viewer, row);
      return;
    }
    if (kind === 'errored') {
      const err = row.verdict;
      viewer.append(
        el(
          'div',
          { class: 'error-card' },
          el('header', {}, pill('Errored', 'rose'), el('span', { class: 'tag' }, `phase: ${err.phase}`), el('span', { class: 'tag' }, `navigation: ${err.nav}`)),
          el('pre', {}, err.message),
        ),
      );
      if (row.baseline) paintSingle(viewer, row.urls.baseline, row.baseline, 'Last accepted baseline');
      return;
    }
    if (kind === 'unchanged') {
      paintSingle(viewer, row.urls.head || row.urls.baseline, row.head || row.baseline, `Unchanged · ${MATCH_TIER[row.verdict.tier] || row.verdict.tier}`);
      return;
    }
    if (kind === 'skipped') {
      viewer.append(el('div', { class: 'info-card' }, `Skipped: ${SKIP_REASON[row.verdict.reason] || row.verdict.reason}.`));
      if (row.baseline) paintSingle(viewer, row.urls.baseline, row.baseline, 'Baseline carried forward');
      return;
    }
    if (kind === 'new' && row.head) {
      paintSingle(viewer, row.urls.head, row.head, 'New snapshot · no baseline yet');
      return;
    }
    if (kind === 'removed' && row.baseline) {
      paintSingle(viewer, row.urls.baseline, row.baseline, 'Removed from Storybook · accepting drops it from the baseline');
      return;
    }
    viewer.append(el('div', { class: 'info-card' }, 'No image was captured for this snapshot.'));
  }

  function paintSingle(viewer, url, size, caption) {
    const scale = viewerScale(viewer, size.width);
    viewer.append(
      el('div', { class: 'single' }, el('div', { class: 'caption' }, `${caption} · ${dims(size)}`), frame(size, scale, '', image(url, size, scale, caption))),
    );
  }

  function paintSide(viewer, row) {
    viewer.classList.add('is-split');
    const pane = (title, size) => {
      const scroll = el('div', { class: 'pane-scroll' });
      const node = el('div', { class: 'pane' }, el('div', { class: 'pane-head' }, el('span', {}, title), el('span', { class: 'mono' }, dims(size))), scroll);
      return { node, scroll };
    };
    const base = pane('Baseline', row.baseline);
    const head = pane('Head', row.head);
    viewer.append(base.node, head.node);
    const widest = Math.max(row.baseline.width, row.head.width);
    const scale = scaleFor(widest, base.scroll.clientWidth - 2);
    base.scroll.append(frame(row.baseline, scale, '', [image(row.urls.baseline, row.baseline, scale, 'Baseline'), regionBoxes(row, scale)]));
    head.scroll.append(frame(row.head, scale, '', [image(row.urls.head, row.head, scale, 'Head'), regionBoxes(row, scale)]));
    syncScroll(base.scroll, head.scroll);
  }

  function syncScroll(a, b) {
    let lock = null;
    const mirror = (from, to) => () => {
      if (lock && lock !== from) return;
      lock = from;
      to.scrollTop = from.scrollTop;
      to.scrollLeft = from.scrollLeft;
      requestAnimationFrame(() => {
        lock = null;
      });
    };
    a.addEventListener('scroll', mirror(a, b), { passive: true });
    b.addEventListener('scroll', mirror(b, a), { passive: true });
  }

  function paintSwipe(viewer, row) {
    const size = canvasSize(row);
    const scale = viewerScale(viewer, size.width);
    const baseLayer = el('div', { class: 'layer', style: { clipPath: `inset(0 ${100 - state.swipe}% 0 0)` } }, image(row.urls.baseline, row.baseline, scale, 'Baseline'));
    const headLayer = el('div', { class: 'layer', style: { clipPath: `inset(0 0 0 ${state.swipe}%)` } }, image(row.urls.head, row.head, scale, 'Head'));
    const divider = el('div', { class: 'swipe-divider', style: { left: `${state.swipe}%` } });
    const node = frame(size, scale, 'swipe-frame', [
      baseLayer,
      headLayer,
      divider,
      label('Baseline', 'left'),
      label('Head', 'right'),
      regionBoxes(row, scale),
    ]);
    const fromPointer = (e) => {
      const rect = node.getBoundingClientRect();
      setSwipe(((e.clientX - rect.left) / rect.width) * 100);
    };
    let dragging = false;
    node.addEventListener('pointerdown', (e) => {
      dragging = true;
      node.setPointerCapture(e.pointerId);
      fromPointer(e);
    });
    node.addEventListener('pointermove', (e) => {
      if (dragging) fromPointer(e);
    });
    const stop = () => {
      dragging = false;
    };
    node.addEventListener('pointerup', stop);
    node.addEventListener('pointercancel', stop);
    node.swipe = { baseLayer, headLayer, divider };
    viewer.append(node);
  }

  function setSwipe(value) {
    state.swipe = clamp(value, 0, 100);
    const node = $('#viewer .swipe-frame');
    if (node?.swipe) {
      node.swipe.baseLayer.style.clipPath = `inset(0 ${100 - state.swipe}% 0 0)`;
      node.swipe.headLayer.style.clipPath = `inset(0 0 0 ${state.swipe}%)`;
      node.swipe.divider.style.left = `${state.swipe}%`;
    }
    const range = $('#swipe-range');
    if (range && Number(range.value) !== state.swipe) range.value = String(state.swipe);
  }

  function paintDiff(viewer, row) {
    const size = canvasSize(row);
    const scale = viewerScale(viewer, size.width);
    const layers =
      state.mask && row.urls.mask
        ? [image(row.urls.head, row.head, scale, 'Head'), image(row.urls.mask, size, scale, 'Change mask', { style: { opacity: '0.9' } })]
        : [row.urls.overlay ? image(row.urls.overlay, size, scale, 'Diff overlay') : image(row.urls.head, row.head, scale, 'Head')];
    viewer.append(frame(size, scale, '', [layers, regionBoxes(row, scale)]));
  }

  function paintOnion(viewer, row) {
    const size = canvasSize(row);
    const scale = viewerScale(viewer, size.width);
    const alpha = state.onion / 100;
    const base = el('div', { class: 'layer onion-layer', id: 'onion-base', style: { opacity: String(1 - alpha) } }, image(row.urls.baseline, row.baseline, scale, 'Baseline'));
    const head = el('div', { class: 'layer onion-layer', id: 'onion-head', style: { opacity: String(alpha) } }, image(row.urls.head, row.head, scale, 'Head'));
    viewer.append(frame(size, scale, '', [base, head, regionBoxes(row, scale)]));
    if (state.blink) startBlink();
  }

  function setOnion(value) {
    state.onion = clamp(value, 0, 100);
    const base = $('#onion-base');
    const head = $('#onion-head');
    if (base && head && !state.blink) {
      const alpha = state.onion / 100;
      base.style.opacity = String(1 - alpha);
      head.style.opacity = String(alpha);
    }
  }

  function startBlink() {
    stopBlink();
    let showHead = true;
    const tick = () => {
      const base = $('#onion-base');
      const head = $('#onion-head');
      const status = $('#blink-state');
      if (!base || !head) return stopBlink();
      base.style.opacity = showHead ? '0' : '1';
      head.style.opacity = showHead ? '1' : '0';
      if (status) status.textContent = showHead ? '▶ showing head' : '▶ showing baseline';
      showHead = !showHead;
    };
    tick();
    blinkTimer = setInterval(tick, 500);
  }

  function stopBlink() {
    if (blinkTimer) clearInterval(blinkTimer);
    blinkTimer = null;
  }


  function renderHistory() {
    const drawer = $('#history');
    drawer.hidden = !state.historyOpen || !state.build;
    drawer.replaceChildren();
    if (drawer.hidden) return;
    const events = [...state.build.reviews].reverse();
    const list = el('ol', { class: 'history-list' });
    for (const event of events) {
      const scope =
        event.scope.kind === 'all'
          ? el('div', { class: 'event-scope' }, 'All snapshots')
          : el(
              'div',
              { class: 'event-scope' },
              event.scope.targets.map((t, i) => [i ? ', ' : '', el('button', { type: 'button', title: 'Show this snapshot', onclick: () => jumpTo(t.key) }, t.key)]),
            );
      list.append(
        el(
          'li',
          { class: 'event', style: { '--tone': `var(--${EVENT_TONE[event.decision]})` } },
          el(
            'div',
            { class: 'event-top' },
            el('span', { class: 'who' }, event.reviewer.name),
            event.reviewer.kind === 'ci' ? el('span', { class: 'tag' }, 'ci') : null,
            pill(EVENT_VERB[event.decision], EVENT_TONE[event.decision], true),
            el('time', { datetime: event.at, title: absTime(event.at) }, relTime(event.at)),
          ),
          scope,
          event.comment ? el('div', { class: 'event-comment' }, event.comment) : null,
        ),
      );
    }
    drawer.append(
      el(
        'div',
        { class: 'history-head' },
        el('span', {}, 'Review history'),
        el('button', { class: 'btn btn-ghost btn-icon', type: 'button', 'aria-label': 'Close history', onclick: () => toggleHistory(false) }, '✕'),
      ),
      events.length ? list : el('div', { class: 'history-empty' }, 'No reviews yet.'),
    );
  }


  function toast(text, tone = 'sky') {
    const node = el('div', { class: 'toast', style: { '--tone': `var(--${tone})` } }, text);
    $('#toasts').append(node);
    setTimeout(() => node.remove(), 2600);
  }

  let closeActiveModal = null;

  function openModal(title, body, actions) {
    return new Promise((resolve) => {
      const root = $('#modal-root');
      const previous = document.activeElement;
      const close = (value) => {
        closeActiveModal = null;
        root.replaceChildren();
        previous?.focus?.();
        resolve(value);
      };
      const footer = actions.map(([text, value, cls]) => el('button', { class: `btn ${cls || ''}`, type: 'button', onclick: () => close(value()) }, text));
      const backdrop = el(
        'div',
        { class: 'modal-backdrop', onclick: (e) => e.target === backdrop && close(null) },
        el(
          'div',
          { class: 'modal', role: 'dialog', 'aria-modal': 'true', 'aria-label': title },
          el('header', {}, el('h2', {}, title), el('button', { class: 'btn btn-ghost btn-icon', type: 'button', 'aria-label': 'Close', onclick: () => close(null) }, '✕')),
          el('div', { class: 'body' }, body),
          footer.length ? el('footer', {}, footer) : null,
        ),
      );
      closeActiveModal = close;
      root.replaceChildren(backdrop);
      (backdrop.querySelector('input') || backdrop.querySelector('.btn-primary') || backdrop.querySelector('button'))?.focus();
    });
  }

  function confirmModal(title, text, confirmLabel) {
    return openModal(title, el('p', {}, text), [
      ['Cancel', () => false, 'btn-ghost'],
      [confirmLabel, () => true, 'btn-primary'],
    ]).then(Boolean);
  }

  async function askToken(message) {
    const input = el('input', { type: 'password', placeholder: 'API token', autocomplete: 'off', 'aria-label': 'API token' });
    const form = el(
      'div',
      {},
      el('p', {}, message || 'This server requires an API token for reviews.'),
      el('p', {}, 'The token is kept for this browser tab only.'),
      input,
    );
    input.addEventListener('keydown', (e) => {
      if (e.key === 'Enter') form.closest('.modal').querySelector('.btn-primary').click();
    });
    const token = await openModal('API token required', form, [
      ['Cancel', () => null, 'btn-ghost'],
      ['Save and retry', () => input.value.trim() || null, 'btn-primary'],
    ]);
    if (!token) return false;
    state.token = token;
    writePref('token', token, 'sessionStorage');
    return true;
  }

  function showHelp() {
    const list = el(
      'dl',
      { class: 'shortcuts' },
      SHORTCUTS.map(([keys, text]) => [el('dt', {}, keys.map((k) => el('kbd', {}, k))), el('dd', {}, text)]),
    );
    openModal('Keyboard shortcuts', list, []);
  }


  function select(key) {
    if (!key || key === state.key) return;
    state.key = key;
    state.focusRegion = null;
    for (const node of document.querySelectorAll('#story-list .story')) {
      node.setAttribute('aria-selected', String(node.dataset.key === key));
    }
    revealSelected();
    renderBanner();
    renderStage();
    writeRoute();
  }

  function move(delta) {
    const rows = visibleRows();
    if (!rows.length) return;
    const index = rows.findIndex((r) => r.key === state.key);
    const next = index < 0 ? 0 : clamp(index + delta, 0, rows.length - 1);
    select(rows[next].key);
  }

  function jumpTo(key) {
    if (!state.build.rows.some((r) => r.key === key)) return;
    if (!visibleRows().some((r) => r.key === key)) {
      state.filter = 'all';
      state.query = '';
      $('#search').value = '';
      renderFilters();
      renderList();
    }
    select(key);
  }

  function setFilter(id) {
    state.filter = id;
    const rows = visibleRows();
    if (!rows.some((r) => r.key === state.key)) state.key = rows[0]?.key || state.key;
    renderFilters();
    renderList();
    renderBanner();
    renderStage();
    writeRoute();
  }

  function setView(id) {
    const row = currentRow();
    if (!row || !isComparable(row)) return;
    if (id !== 'onion') state.blink = false;
    state.view = id;
    writePref('view', id);
    renderStage();
    writeRoute();
  }

  function setZoom(id) {
    state.zoom = id;
    writePref('zoom', id);
    renderStage();
  }

  function setRegions(on) {
    state.regions = on;
    writePref('regions', on ? 'on' : 'off');
    renderStage();
  }

  function toggleBlink() {
    const row = currentRow();
    if (!row || !isComparable(row)) return;
    state.blink = !state.blink;
    state.view = 'onion';
    renderStage();
    writeRoute();
  }

  function focusRegion(index) {
    state.focusRegion = index;
    state.regions = true;
    if (state.zoom === 'fit' && lastScale < 1) state.zoom = '1';
    renderStage();
    const box = $('#viewer .region-box.is-focus');
    box?.scrollIntoView({ block: 'center', inline: 'center', behavior: 'smooth' });
  }

  function toggleHistory(open = !state.historyOpen) {
    state.historyOpen = open;
    renderTopbar();
    renderHistory();
    requestAnimationFrame(paintViewerIfResized);
  }

  function paintViewerIfResized() {
    const viewer = $('#viewer');
    if (viewer && state.zoom === 'fit' && Math.abs(viewer.clientWidth - viewerWidth) > 1) paintViewer();
  }

  async function refresh() {
    if (!state.live || state.busy || !state.build || Date.now() - lastRefresh < 5000) return;
    lastRefresh = Date.now();
    const requested = buildId();
    const seq = ++buildLoadSeq;
    try {
      const [list, detail] = await Promise.all([
        api('/api/builds'),
        api(`/api/builds/${encodeURIComponent(requested)}`),
      ]);
      state.builds = list.builds;
      if (seq === buildLoadSeq && buildId() === requested) setBuild(detail, state.key);
      else renderTopbar();
    } catch (error) {
      toast(`Refresh failed: ${error.message}`, 'rose');
    }
  }


  function onKey(e) {
    if (closeActiveModal) {
      if (e.key === 'Escape') closeActiveModal(null);
      return;
    }
    if (e.metaKey || e.ctrlKey || e.altKey) return;
    const target = e.target;
    if (target instanceof Element && target.closest('input, textarea, select, [contenteditable="true"]')) {
      if (e.key === 'Escape') target.blur();
      return;
    }
    if (e.repeat && (e.key === 'a' || e.key === 'r' || e.key === 'u')) {
      e.preventDefault();
      return;
    }
    const view = VIEWS.find((v) => v.key === e.key);
    const actions = {
      j: () => move(1),
      ArrowDown: () => move(1),
      k: () => move(-1),
      ArrowUp: () => move(-1),
      a: () => reviewCurrent('accept'),
      r: () => reviewCurrent('reject'),
      u: () => reviewCurrent('reset'),
      b: toggleBlink,
      m: () => setRegions(!state.regions),
      z: () => setZoom(state.zoom === 'fit' ? '1' : 'fit'),
      '/': () => $('#search').focus(),
      '?': showHelp,
      Escape: () => state.historyOpen && toggleHistory(false),
    };
    const action = view ? () => setView(view.id) : actions[e.key];
    if (!action) return;
    e.preventDefault();
    action();
  }

  function bindChrome() {
    document.addEventListener('keydown', onKey);
    $('#search').addEventListener('input', (e) => {
      state.query = e.target.value;
      const rows = visibleRows();
      if (rows.length && !rows.some((r) => r.key === state.key)) {
        state.key = rows[0].key;
        renderStage();
        renderBanner();
      }
      renderFilters();
      renderList();
      writeRoute();
    });
    $('#build-select').addEventListener('change', async (e) => {
      try {
        await loadBuild(e.target.value);
      } catch (error) {
        toast(error.message, 'rose');
      }
    });
    $('#accept-all').addEventListener('click', acceptAllPending);
    $('#reset-all').addEventListener('click', resetAll);
    $('#history-toggle').addEventListener('click', () => toggleHistory());
    $('#help-toggle').addEventListener('click', showHelp);
    document.addEventListener('visibilitychange', () => {
      if (document.visibilityState === 'visible') refresh();
    });
    let resizeFrame = 0;
    window.addEventListener('resize', () => {
      cancelAnimationFrame(resizeFrame);
      resizeFrame = requestAnimationFrame(paintViewerIfResized);
    });
  }

  async function boot() {
    bindChrome();
    const route = readRoute();
    if (VIEWS.some((v) => v.id === route.view)) state.view = route.view;
    if (!state.live) {
      state.builds = [listItemFromDetail(STATIC_DATA)];
      setBuild(STATIC_DATA, route.key);
      return;
    }
    try {
      state.health = await api('/api/health');
      if (!state.reviewer && state.health.default_reviewer) state.reviewer = state.health.default_reviewer;
      await loadBuilds();
      lastRefresh = Date.now();
      const id = state.builds.some((b) => b.id === route.build) ? route.build : state.builds[0]?.id;
      if (id) await loadBuild(id, route.key);
      else render();
    } catch (error) {
      state.error = error.message;
      render();
    }
  }

  boot();
})();
