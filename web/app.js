'use strict';

const sessionListTitle = document.title;
function setSessionPageTitle(title) {
  const next = title || sessionListTitle;
  if (document.title !== next) document.title = next;
}

let transferFrozenUids = new Set();
const transferFrozenReason = '会话正在迁移，已冻结修改操作';
function sessionTransferFrozen(uid) { return transferFrozenUids.has(uid); }

const SOURCES = Object.freeze(Object.fromEntries(
  [...Object.values(SESSIONDOCK_CLIS), {source: 'shell', name: 'SSH', icon: 'i-terminal', color: 'var(--muted)'}].map(cli => [cli.source, {
    name: cli.name, icon: cli.icon, color: cli.color,
  }])));

// 页面偏好落 localStorage；输入内容由服务端会话草稿保存。
// 读取缺失时回退到旧前缀下的同名键并一次性搬到新键；写只写新键。
const store = {
  get(k, d) {
    try {
      const saved = SessionDockCapabilities.stored(k, STORAGE_PREFIX);
      const v = saved === null && PROJECT_VIEW.cwd && PROJECT_VIEW.inheritPreference(k)
        ? SessionDockCapabilities.stored(k, STANDARD_STORAGE_PREFIX) : saved;
      return v === null ? d : JSON.parse(v);
    } catch { return d; }
  },
  set: (k, v) => localStorage.setItem(STORAGE_PREFIX + k, JSON.stringify(v)),
};

const toolbarPins = Object.fromEntries(Object.entries({
  view: ['date', 'directory'], sources: Object.keys(SOURCES), nest: ['hidden', 'nested', 'flat'],
}).map(([kind, defaults]) => {
  const saved = store.get(`toolbarPins.${kind}`, defaults);
  return [kind, new Set(Array.isArray(saved) ? saved : defaults)];
}));

const FONT_CHOICES = SessionDockTypography.choices;
const themeMedia = matchMedia('(prefers-color-scheme: dark)');

function applyTheme(choice = store.get('theme', 'system'), persist = false) {
  if (!['system', 'light', 'dark'].includes(choice)) choice = 'system';
  if (persist) store.set('theme', choice);
  document.documentElement.dataset.theme = choice === 'system'
    ? (themeMedia.matches ? 'dark' : 'light') : choice;
  if (typeof refreshTerminalPreferences === 'function') refreshTerminalPreferences(true);
}

function applyFont(choice = store.get('font', 'ubuntu'), persist = false) {
  if (!FONT_CHOICES[choice]) choice = 'ubuntu';
  if (persist) store.set('font', choice);
  document.documentElement.style.setProperty('--terminal-font', FONT_CHOICES[choice]);
  if (typeof refreshTerminalPreferences === 'function') refreshTerminalPreferences(false);
}

function normalizedInterfaceScale(value) {
  value = Number(value);
  // Preserve older 30–49% preferences at the new minimum.
  return Number.isFinite(value) && value >= 30 && value <= 150 ? Math.max(50, Math.round(value)) : 100;
}
function interfaceScale() {
  const saved = store.get('interfaceScale', 100);
  const value = normalizedInterfaceScale(saved);
  if (value === 50 && Number(saved) < 50) store.set('interfaceScale', value);
  return value;
}
function applyInterfaceScale(value = interfaceScale(), persist = false) {
  value = normalizedInterfaceScale(value);
  if (persist) store.set('interfaceScale', value);
  document.documentElement.style.setProperty('--compact-scale', value / 100);
  document.querySelector('#setting-scale').value = String(value);
  document.querySelector('#setting-scale-value').value = `${value}%`;
  if (typeof refreshTerminalScale === 'function') refreshTerminalScale(persist);
  // Resize listeners also update terminal fitting and the visible mobile viewport.
  if (persist) window.dispatchEvent(new Event('resize'));
}
applyInterfaceScale();

let scaleIndicatorTimer = 0, scaleIndicatorFade = 0;
function showScaleIndicator(value, active = false) {
  const indicator = document.querySelector('#scale-indicator');
  clearTimeout(scaleIndicatorTimer);
  clearTimeout(scaleIndicatorFade);
  indicator.textContent = `${normalizedInterfaceScale(value)}%`;
  // A manual popover stays above the settings dialog without taking focus.
  if (indicator.showPopover && !indicator.matches(':popover-open')) indicator.showPopover();
  indicator.classList.add('visible');
  if (!active) scaleIndicatorTimer = setTimeout(() => {
    indicator.classList.remove('visible');
    scaleIndicatorFade = setTimeout(() => indicator.hidePopover?.(), 180);
  }, 700);
}

// A widget with its own two-finger gesture explicitly owns that surface.
// Page pinch takes ownership until every finger lifts, cancelling child holds
// before capture prevents the second touch from reaching those children.
const SessionDockGestures = (() => {
  const app = document.querySelector('#app');
  let pinch = null, frame = 0, suppressTouchTail = false, pointerType = '';
  const isTouchEvent = event => {
    if (event.pointerType) return event.pointerType === 'touch';
    if (event.sourceCapabilities) return event.sourceCapabilities.firesTouchEvents;
    return pointerType === 'touch';
  };
  const distance = touches => Math.hypot(
    touches[0].clientX - touches[1].clientX, touches[0].clientY - touches[1].clientY);
  const consume = event => {
    if (event.cancelable) event.preventDefault();
    event.stopPropagation();
  };
  app.addEventListener('pointerdown', event => {
    pointerType = event.pointerType;
    if (pointerType !== 'touch') suppressTouchTail = false;
  }, true);
  app.addEventListener('keydown', () => { pointerType = 'keyboard'; }, true);
  app.addEventListener('touchstart', event => {
    pointerType = 'touch';
    if (pinch) { consume(event); return; }
    suppressTouchTail = false;
    if (event.touches.length !== 2 || [...event.touches].some(touch =>
      !app.contains(touch.target) || touch.target.closest('[data-pinch-owner], input[type="range"]'))) return;
    const startDistance = distance(event.touches);
    if (startDistance < 10) return;
    pinch = {distance: startDistance, scale: interfaceScale(), value: interfaceScale(),
      ids: [...event.touches].map(touch => touch.identifier)};
    showScaleIndicator(pinch.value, true);
    cancelLongPress();
    closeItemMenu();
    suppressItemClick = false;
    for (const target of new Set([...event.touches].map(touch => touch.target))) {
      target.dispatchEvent(new Event('sessiondock-pinch-start', {bubbles: true}));
    }
    consume(event);
  }, {capture: true, passive: false});
  app.addEventListener('touchmove', event => {
    if (!pinch) return;
    consume(event);
    const touches = pinch.ids.map(id => [...event.touches].find(touch => touch.identifier === id));
    if (event.touches.length !== 2 || touches.some(touch => !touch)) return;
    pinch.value = Math.round(Math.max(50, Math.min(150, pinch.scale * distance(touches) / pinch.distance)));
    if (!frame) frame = requestAnimationFrame(() => {
      frame = 0;
      if (pinch) {
        applyInterfaceScale(pinch.value);
        showScaleIndicator(pinch.value, true);
      }
    });
  }, {capture: true, passive: false});
  const finish = event => {
    if (!pinch) return;
    // Child holds were cancelled at handoff. Let renderers clean up their
    // original touch stream, but never turn remaining fingers back into a hold.
    if (event.cancelable) event.preventDefault();
    suppressTouchTail = true;
    if (event.touches.length) return;
    cancelAnimationFrame(frame); frame = 0;
    const value = pinch.value;
    pinch = null;
    applyInterfaceScale(value, true);
    showScaleIndicator(value);
  };
  app.addEventListener('touchend', finish, {capture: true, passive: false});
  app.addEventListener('touchcancel', finish, {capture: true, passive: false});
  app.addEventListener('pointermove', event => { if (pinch && event.pointerType === 'touch') consume(event); }, true);
  for (const type of ['click', 'contextmenu']) {
    app.addEventListener(type, event => {
      if ((pinch || suppressTouchTail) && isTouchEvent(event)) consume(event);
    }, true);
  }
  return {isTouchEvent, get pinching() { return pinch !== null; }};
})();

themeMedia.addEventListener('change', () => {
  if (store.get('theme', 'system') === 'system') applyTheme('system');
});
applyTheme();
applyFont();

// Keep explicit legacy nesting preferences; fresh profiles start collapsed.
const initialChildMode = store.get('childMode',
  store.get('nest', null) === null ? 'hidden' : store.get('nest', false) ? 'nested' : 'flat');
function directoryFilterKey(path) {
  if (typeof path === 'string' && (path === '/tmp' || path.startsWith('/tmp/'))) return '/tmp/...';
  return path;
}
const directoryFilterSelection = paths => new Set(paths.map(directoryFilterKey));
const savedDirectories = store.get('visibleDirectories', null);

const S = {
  sessions: [],
  catalogReady: false,
  view: store.get('view', 'date'),
  childMode: initialChildMode === 'hidden' && !PROJECT_VIEW.cwd ? 'hidden' : 'shown',
  lazyOpen: new Map(),  // 本页临时展开的父会话；刷新不预加载
  lazyPending: new Set(),
  nest: initialChildMode === 'hidden' ? false : store.get('nest', false),
  nestClosed: new Set(store.get('nestClosed', [])),  // 手动收起的发起者 uid（平铺收起子代理行，分层收起整棵子树）
  off: new Set(store.get('off', [])),
  directories: Array.isArray(savedDirectories) ? directoryFilterSelection(savedDirectories) : null,
  closed: new Set(store.get('closed', [])),
  searchClosed: new Set(),
  searchNestClosed: new Set(),
  sel: null,
  term: '',           // 当前要高亮的词 (= 搜索框内容)
  opts: Object.assign({ case: false, word: false, regex: false, mode: 'all' }, store.get('opts', {})),
  cur: -1,            // 匹配跳转游标
  results: null,      // 全文搜索结果, null 表示未处于搜索态
  agent: null,        // 当前查看的子代理 id；null = 主会话
  syncGap: 350,       // 当前会话的同步间隔, 随有无新内容自适应
  live: new Set(),    // 仍在运行的会话 uid
  liveExternalSdk: new Set(), // observed external ACP owners, no control authority
  retainedSdk: new Set(), // stopped native threads awaiting unload; display only
  liveSdkChildren: new Set(), // loaded Codex descendants and their owners
  liveSdk: new Set(), // threads loaded on the node’s live SDK bridge
  liveTmux: new Set(),// 其中运行在 tmux 里的会话 uid
  lastKnownLive: new Map(), // display-only markers during a failed Hub observation
  liveWorking: new Set(),// 有明确归属的后台命令进程仍在运行
  liveStarted: new Map(), // uid → 当前 CLI 主进程启动时间（Unix 秒）
  activeOnly: SessionDockCapabilities.allows('live') && store.get('activeOnly', false), // 未探测时不按空集合筛选
  compactTurns: store.get('compactTurns', true), // 已完成回合只保留过程合集与最终结论
  unread: new Map(store.get('unread', [])),   // viewKey(uid, agent) → {count}
  cursors: new Map(), // 主会话/子代理 EOF 游标；用于后台会话的精确未读增量
  starBusy: new Set(), // 正在持久化星标的会话，避免多个网页请求在服务端乱序
  picking: false,     // 左栏多选模式；刻意不持久化，刷新后回到普通浏览
  nestAttach: '',     // 附属点选：等待点击父会话的子会话 uid（多选时为第一条）；不持久化
  nestAttachUids: [], // 附属点选的全部子会话 uid（单条或多选）
  sig: null,          // 列表对应的磁盘签名
  lastSync: 0,
};

const $ = s => document.querySelector(s);
const MOBILE = matchMedia('(max-width: 720px)');
// 顶栏和会话头按三级宽度排版：窄屏 ≤720，中屏 721–1199，宽屏 ≥1200。断点与 style.css 一致。
const MEDIUM = matchMedia('(max-width: 1199px)');
function layoutTier() { return MOBILE.matches ? 'narrow' : MEDIUM.matches ? 'medium' : 'wide'; }
// 页面既可挂在站点根目录，也可由反代放到 /sessiondock/ 之类的子路径。
const APP_BASE = new URL('.', location.href);
// 深链：?sid=<source>:<sid> 或 ?sid=<sid>，打开指定会话（labdesk 的会话台账用它跳过来）。
// 用 CLI 原生会话号而不是 uid —— uid 是会话文件路径的散列，换目录就变。
const linkSid = params => (params.get('sid') || params.get('uid') || '').trim();
const DEEP_SID = linkSid(new URLSearchParams(location.search));
const deepNode = () => new URLSearchParams(location.search).get('node') || '';
const appUrl = path => {
  const url = new URL(String(path).replace(/^\//, ''), APP_BASE);
  if (HUB_MODE && !url.searchParams.has('nodes') && /\/api\/(search|trash|trash\/purge)$/.test(url.pathname)) {
    url.searchParams.set('nodes', selectedNodeIds().join(','));
  }
  if (HUB_MODE && /\/api\/term\/(complete-dir|models)$/.test(url.pathname)
      && !url.searchParams.get('node')) url.searchParams.set('node', newNodeId());
  return url.toString();
};
const BUILD_ID = document.querySelector('meta[name="sessiondock-build"]')?.content || '';
// One ephemeral page identity joins HTTP, SSE, terminal and final DOM receipts.
// It intentionally is not persisted: duplicated/restored tabs must remain distinct.
const AUDIT_PAGE_ID = window.__sessiondockPageId || globalThis.crypto?.randomUUID?.()
  || [...globalThis.crypto.getRandomValues(new Uint8Array(16))]
    .map(value => value.toString(16).padStart(2, '0')).join('');
window.__sessiondockPageId = AUDIT_PAGE_ID;
// Fresh id for one request, trace or connection; the fallback keeps insecure
// (plain HTTP) contexts working where crypto.randomUUID is unavailable.
function requestId() {
  if (globalThis.crypto?.randomUUID) return globalThis.crypto.randomUUID();
  const bytes = globalThis.crypto.getRandomValues(new Uint8Array(16));
  bytes[6] = (bytes[6] & 0x0f) | 0x40;
  bytes[8] = (bytes[8] & 0x3f) | 0x80;
  const hex = [...bytes].map(value => value.toString(16).padStart(2, '0')).join('');
  return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
}

function identifySdkStream(query, uid) {
  const traceId = requestId();
  query.set('_trace_id', traceId);
  query.set('_page_id', AUDIT_PAGE_ID);
  browserAuditEvent('sdk.stream.opening', {}, {uid, traceId});
}

let browserAuditQueue = [];
let browserAuditTimer = 0;
let browserAuditDue = 0;
let browserAuditRetryAt = 0;
let browserAuditSending = false;
let browserAuditFailCount = 0;
let browserAuditDropped = 0;
const browserAuditDelivery = {network: 0, http: 0, timeout: 0, beacon_rejected: 0, dropped: 0};
let browserAuditDeliveredStats = '';
const AUDIT_QUEUE_BYTES = 512 * 1024;
const browserAuditSummaries = new Map();
const AUDIT_BATCH_BYTES = 48 * 1024;
const AUDIT_BATCH_COUNT = 100;
const AUDIT_FLUSH_MS = 5000;

// 按 UTF-8 字节算：sendBeacon 的 64 KB 配额是字节数，中文一个字占 3 字节
const auditEncoder = new TextEncoder();
function auditEventBytes(event) {
  try { return auditEncoder.encode(JSON.stringify(event)).length; } catch { return AUDIT_BATCH_BYTES + 1; }
}

function spliceAuditBatch(queue, limit = AUDIT_BATCH_BYTES, count = AUDIT_BATCH_COUNT) {
  if (!queue.length) return [];
  if (auditEventBytes(queue[0]) > limit) return queue.splice(0, 1);
  const batch = [];
  let bytes = 0;
  while (queue.length && batch.length < count) {
    const size = auditEventBytes(queue[0]);
    if (bytes + size > limit) break;
    batch.push(queue.shift());
    bytes += size;
  }
  return batch;
}

function capAuditQueue() {
  let bytes = browserAuditQueue.reduce((n, event) => n + auditEventBytes(event), 0);
  while (browserAuditQueue.length > 500 || bytes > AUDIT_QUEUE_BYTES) {
    bytes -= auditEventBytes(browserAuditQueue.shift());
    browserAuditDropped++;
    browserAuditDelivery.dropped++;
  }
}

// Successful terminal traffic is counted per connection and kind, never per
// key, mouse report or output frame. The existing batch timer also flushes
// quiet tails; pagehide drains these summaries before sending its beacon.
function drainBrowserAuditSummaries() {
  const now = performance.now();
  for (const value of browserAuditSummaries.values()) {
    browserAuditQueue.push({...value.record, data: {...value.record.data,
      count: value.count, bytes: value.bytes, chunks: value.chunks,
      elapsed_ms: Math.round(now - value.started), summary: true}});
  }
  browserAuditSummaries.clear();
  capAuditQueue();
  if (browserAuditDropped) {
    const dropped = browserAuditDropped;
    browserAuditDropped = 0;
    browserAuditQueue.push({event: 'audit.dropped', ts: new Date().toISOString(),
      uid: '', severity: 'warning', data: {events: dropped, reason: 'queue_capacity'}, content: null});
    capAuditQueue();
  }
}

// Ordinary diagnostics share a batch across several polling cycles. Full
// batches and failures flush sooner; another info event never postpones a flush.
function scheduleBrowserAudit(delay = AUDIT_FLUSH_MS) {
  delay = Math.max(delay, browserAuditRetryAt - performance.now());
  const due = performance.now() + delay;
  if (browserAuditTimer && browserAuditDue <= due) return;
  clearTimeout(browserAuditTimer);
  browserAuditDue = due;
  browserAuditTimer = setTimeout(flushBrowserAudit, delay);
}

globalThis.SessionDockWatchdog?.setContext(() => ({
  uid:S.sel || '', view:typeof SessionContentView === 'undefined' ? 'list' : SessionContentView.kind || (S.sel ? 'chat' : 'list'),
  agent:S.agent || '', sdk_items:typeof SdkView === 'undefined' ? 0 : SdkView.items?.size ?? SdkView.raw?.items?.length ?? 0,
  sdk_history:typeof SdkView === 'undefined' ? 0 : SdkView.historyData?.messages?.length || 0,
  heap_mb:performance.memory ? Math.round(performance.memory.usedJSHeapSize / 1048576) : null,
  terminal:typeof T !== 'undefined' && !!T.name,
}));
function browserAuditEvent(event, data = {}, fields = {}) {
  if (!SessionDockCapabilities.allows('audit')) return;
  try {
    if (/^(http\.|sse\.|search\.|session\.opened$|detail\.rendered$|content_view\.changed$)/.test(event)) {
      globalThis.SessionDockWatchdog?.mark(event, {trace:fields.traceId || '', status:data.status,
        stage:event === 'detail.rendered' ? data.source : undefined},
        event === 'session.opened' || event === 'content_view.changed');
    }
    // The service stores metadata only; message/DOM/terminal bodies would
    // waste bandwidth and prematurely fill the byte-limited audit batches.
    const record = {
      event, ts: new Date().toISOString(), uid: fields.uid ?? S.sel ?? '',
      trace_id: fields.traceId || '', request_id: fields.requestId || '',
      connection_id: fields.connectionId || '', severity: fields.severity || 'info',
      data, content: null,
    };
    if ((event === 'terminal.frame.sent' && data.kind === 'ping')
        || (event === 'terminal.heartbeat.pong' && data.matched)) return;
    if (['terminal.input', 'terminal.frame.sent', 'terminal.output_received'].includes(event)) {
      const key = JSON.stringify([event, record.connection_id, data.kind || '', data.transport || '']);
      let summary = browserAuditSummaries.get(key);
      if (!summary) {
        if (browserAuditSummaries.size >= 64) { browserAuditDropped++; browserAuditDelivery.dropped++; return; }
        summary = {record, count: 0, bytes: 0, chunks: 0, started: performance.now()};
        browserAuditSummaries.set(key, summary);
      }
      summary.record = record;
      summary.count++;
      summary.bytes += Number(data.bytes) || 0;
      summary.chunks += Number(data.chunks) || 0;
      scheduleBrowserAudit();
      return;
    }
    browserAuditQueue.push(record);
    capAuditQueue();
    scheduleBrowserAudit(browserAuditQueue.length >= AUDIT_BATCH_COUNT ? 0
      : fields.severity === 'error' ? 100 : AUDIT_FLUSH_MS);
  } catch { /* diagnostics never change UI behavior */ }
}

const recentRequestTimings = [];
const historyTimingPrefix = appUrl('api/messages/');
const draftTimingUrl = appUrl('api/session/conversation');
function rememberRequestTimings(entries) {
  for (const entry of entries) {
    if (entry.initiatorType === 'fetch' && (entry.name.startsWith(historyTimingPrefix)
        || entry.name === draftTimingUrl || entry.name.startsWith(draftTimingUrl + '?'))) {
      recentRequestTimings.push(entry);
    }
  }
  if (recentRequestTimings.length > 64) {
    recentRequestTimings.splice(0, recentRequestTimings.length - 64);
  }
}
const requestTimingObserver = (() => {
  if (!SessionDockCapabilities.allows('audit')
      || !globalThis.PerformanceObserver?.supportedEntryTypes?.includes('resource')) return null;
  const observer = new PerformanceObserver(list => rememberRequestTimings(list.getEntries()));
  observer.observe({type: 'resource'});
  return observer;
})();

function browserRequestDeadline(callback, milliseconds) {
  let timer;
  return {
    lateness_ms: null,
    restart() {
      clearTimeout(timer);
      const due = performance.now() + milliseconds;
      timer = setTimeout(() => {
        this.lateness_ms = Math.max(0, Math.round(performance.now() - due));
        callback();
      }, milliseconds);
    },
    clear() { clearTimeout(timer); },
  };
}

function browserTimedFetch(url, options, timing) {
  const href = appUrl(url);
  if (!timing) return fetch(href, options);
  timing.url = href;
  timing.started = performance.now();
  try {
    return fetch(timing.url, options);
  } finally {
    timing.dispatched = performance.now();
  }
}

function auditBrowserTransportFailure(route, phase, error, timing, deadline, fields) {
  if (!SessionDockCapabilities.allows('audit')
      || !['TimeoutError', 'TypeError', 'NetworkError'].includes(error?.name)
      || !['headers', 'body'].includes(phase)) return;
  const observed = performance.now();
  const context = {
    route, phase, online: navigator.onLine, visibility: document.visibilityState,
    error_name: error.name,
    duration_ms: Math.round(observed - timing.started),
    deadline_lateness_ms: deadline?.lateness_ms ?? null,
  };
  // Resource Timing can be queued after fetch rejects. Keep the observer's
  // recent entries so a long-lived page does not depend on the browser buffer.
  setTimeout(() => {
    if (requestTimingObserver) rememberRequestTimings(requestTimingObserver.takeRecords());
    const matches = recentRequestTimings.filter(entry => entry.name === timing.url
      && entry.startTime >= timing.started - 1 && entry.startTime <= timing.dispatched + 1
      && entry.responseEnd <= observed + 1);
    let resource = null;
    if (matches.length === 1) {
      const entry = matches[0];
      const offset = value => value > 0 ? Math.round(value - entry.startTime) : null;
      resource = {
        protocol: entry.nextHopProtocol || null,
        fetch_start_ms: offset(entry.fetchStart),
        dns_start_ms: offset(entry.domainLookupStart), dns_end_ms: offset(entry.domainLookupEnd),
        connect_start_ms: offset(entry.connectStart), connect_end_ms: offset(entry.connectEnd),
        tls_start_ms: offset(entry.secureConnectionStart), request_start_ms: offset(entry.requestStart),
        response_start_ms: offset(entry.responseStart), response_end_ms: offset(entry.responseEnd),
      };
    }
    browserAuditEvent('http.transport.failed', {...context, resource,
      timing_status: resource ? 'matched' : matches.length ? 'ambiguous' : 'unavailable',
    }, {...fields, severity: 'warning'});
  }, 0);
}

function auditPayload(events) {
  return JSON.stringify({
    page_id: AUDIT_PAGE_ID, uid: S.sel || '', _build: BUILD_ID, events,
  });
}

async function flushBrowserAudit() {
  if (!SessionDockCapabilities.allows('audit')) return;
  clearTimeout(browserAuditTimer);
  browserAuditTimer = 0;
  if (SessionDockNetwork.paused) return;
  drainBrowserAuditSummaries();
  if (browserAuditSending || !browserAuditQueue.length) return;
  if (performance.now() < browserAuditRetryAt) { scheduleBrowserAudit(); return; }
  const events = spliceAuditBatch(browserAuditQueue, AUDIT_BATCH_BYTES, AUDIT_BATCH_COUNT - 1);
  if (!events.length) return;
  const stats = JSON.stringify(browserAuditDelivery);
  if (stats !== browserAuditDeliveredStats && Object.values(browserAuditDelivery).some(Boolean)) {
    events.push({event: 'audit.delivery', ts: new Date().toISOString(),
      data: {...browserAuditDelivery, cumulative: true}, content: null});
  }
  browserAuditSending = true;
  const controller = new AbortController();
  const timeout = setTimeout(() => controller.abort(), 10000);
  let failure = 'network';
  try {
    const response = await fetch(appUrl('api/audit/browser'), {
      method: 'POST',
      headers: {
        'Content-Type': 'application/json', 'X-SessionDock-Page': AUDIT_PAGE_ID,
        'X-SessionDock-Build': BUILD_ID,
      },
      body: auditPayload(events), signal: controller.signal,
    });
    // 必须把响应体读完：没读的 fetch 响应在渲染进程里各占着一条 2 MiB 共享内存
    // 数据管道（一个 fd），直到 GC 才释放。这里每秒一条，渲染进程 1024 个 fd 的
    // 上限十几分钟就满，之后 GPU 命令缓冲区拿不到共享内存，整页在原生代码里卡死。
    if (!response.ok) failure = 'http';
    await response.arrayBuffer();
    if (!response.ok) throw new Error(`HTTP ${response.status}`);
    browserAuditDeliveredStats = stats;
    browserAuditFailCount = 0;
    browserAuditRetryAt = 0;
  } catch (error) {
    browserAuditDelivery[controller.signal.aborted ? 'timeout' : failure]++;
    browserAuditRetryAt = performance.now() + AUDIT_FLUSH_MS;
    // 断网期间只是攒着，不算失败次数；连续三次在线失败才认定这一批本身有问题
    if (navigator.onLine) browserAuditFailCount += 1;
    if (browserAuditFailCount >= 3) {
      browserAuditFailCount = 0;
      browserAuditDelivery.dropped += events.length;
      const bytes = events.reduce((n, ev) => n + auditEventBytes(ev), 0);
      browserAuditQueue.push({
        event: 'audit.dropped', ts: new Date().toISOString(), uid: S.sel ?? '',
        trace_id: '', request_id: '', connection_id: '', severity: 'info',
        data: {events: events.length, bytes,
          reason: String(error?.message || error || '').slice(0, 200)},
        content: null,
      });
      capAuditQueue();
    } else {
      browserAuditQueue.unshift(...events);
      capAuditQueue();
    }
  } finally {
    clearTimeout(timeout);
    browserAuditSending = false;
    if (browserAuditQueue.length && !browserAuditTimer) {
      scheduleBrowserAudit(browserAuditQueue.length >= AUDIT_BATCH_COUNT ? 0 : AUDIT_FLUSH_MS);
    }
  }
}

// 卸载时整个页面只有 64 KB 的 beacon 配额（和 keepalive 同一个池），超出的包
// sendBeacon 直接返回 false。所以先把各事件的 content 丢掉保住事件本身，只给
// page.hidden 那条快照留 content；分两包发，合计不超过 60 KB。发不出去的留在
// 队列里，页面若只是进了 bfcache 还能补发。
function flushBrowserAuditBeacon() {
  if (SessionDockNetwork.paused) return;
  if (!SessionDockCapabilities.allows('audit')) return;
  drainBrowserAuditSummaries();
  clearTimeout(browserAuditTimer);
  browserAuditTimer = 0;
  if (!navigator.sendBeacon || !browserAuditQueue.length) return;
  const slim = browserAuditQueue.map(ev => ev.event === 'page.hidden' || ev.content == null ? ev
    : {...ev, content: null, data: {...ev.data, content_dropped: true}});
  browserAuditQueue = [];
  for (const budget of [40 * 1024, 20 * 1024]) {
    const events = spliceAuditBatch(slim, budget, 100);
    if (!events.length) break;
    let ok = false;
    try { ok = navigator.sendBeacon(appUrl('api/audit/browser'),
      new Blob([auditPayload(events)], {type: 'application/json'})); } catch { /* count below */ }
    if (!ok) { browserAuditDelivery.beacon_rejected++; slim.unshift(...events); break; }
  }
  if (slim.length) {
    browserAuditQueue.unshift(...slim);
    capAuditQueue();
  }
}

// ---- 主线程长帧归因 ----
// 页面偶发整体卡死，事后只能从审计日志看到轮询停摆，看不到是谁在跑。卡死前
// 通常先有几段逐步变长的长任务；long-animation-frame 由浏览器给出每段里跑了
// 哪个函数、在哪个文件的哪个位置、由谁触发、耗时和强制布局占比。这里对 ≥1 s
// 的帧各记一条 main_thread.long_frame，用 sendBeacon 直接交给浏览器进程发出，
// 随后主线程再卡死也不会丢。每页最多记 60 条，免得一个坏循环刷爆日志。
const LONG_FRAME_MIN_MS = 1000;
const LONG_FRAME_MAX_EVENTS = 60;
let longFrameCount = 0;
// LoAF does not always attribute promise continuations and observer callbacks.
// Keep only slow, synchronous application phases; never retain message bodies.
const browserWorkSamples = [];
function measureBrowserWork(phase, run, counts = {}) {
  if (!SessionDockCapabilities.allows('audit')) return run();
  const start = performance.now(), uid = S.sel, view = SessionContentView.kind || 'chat';
  // Keep the entry even when the synchronous snapshot never returns.
  if (phase.endsWith('.snapshot') || phase.endsWith('.commit') || phase === 'sdk.history')
    globalThis.SessionDockWatchdog?.mark('begin.' + phase, {}, true);
  try { return run(); }
  finally {
    const duration = performance.now() - start;
    if (duration >= 50) {
      globalThis.SessionDockWatchdog?.mark('end.' + phase, {duration_ms:Math.round(duration)});
      browserWorkSamples.push({phase, start_ms: start, duration_ms: duration, uid, view, ...counts});
      if (browserWorkSamples.length > 64) browserWorkSamples.shift();
    }
  }
}
function sdkDiagnosticState() {
  if (typeof SdkView === 'undefined' || SessionContentView.kind !== 'sdk' || !SdkView.pane) return null;
  return {source: String(SdkView.uid || '').split(':')[0], connected: !!SdkView.connected,
    items: SdkView.items?.size ?? SdkView.raw?.items?.length ?? 0,
    history_messages: SdkView.historyData?.messages?.length || 0,
    live_nodes: SdkView.live?.getElementsByTagName('*').length || 0,
    history_nodes: SdkView.history?.getElementsByTagName('*').length || 0};
}
function longFrameEvent(entry) {
  const base = APP_BASE.href;
  const scripts = [...(entry.scripts || [])].slice(0, 8).map(script => ({
    invoker: String(script.invoker || '').slice(0, 200), invoker_type: script.invokerType || '',
    function: String(script.sourceFunctionName || '').slice(0, 120),
    url: String(script.sourceURL || '').replace(base, ''), char: script.sourceCharPosition ?? null,
    duration_ms: Math.round(script.duration || 0),
    forced_layout_ms: Math.round(script.forcedStyleAndLayoutDuration || 0),
    pause_ms: Math.round(script.pauseDuration || 0),
  }));
  const end = entry.startTime + entry.duration;
  const memory = performance.memory;
  const term = typeof T === 'undefined' ? null
    : {name: T.name, views: T.views?.size ?? 0, connected: T.ws?.readyState ?? null};
  return {
    event: 'main_thread.long_frame',
    ts: new Date(performance.timeOrigin + entry.startTime).toISOString(),
    uid: S.sel ?? '', trace_id: '', request_id: '', connection_id: '', severity: 'warning',
    data: {
      duration_ms: Math.round(entry.duration), blocking_ms: Math.round(entry.blockingDuration || 0),
      render_ms: entry.renderStart ? Math.round(end - entry.renderStart) : 0,
      style_layout_ms: entry.styleAndLayoutStart ? Math.round(end - entry.styleAndLayoutStart) : 0,
      scripts,
      // Nested phases overlap: their durations must not be added together.
      work: browserWorkSamples.filter(sample => sample.start_ms < end
        && sample.start_ms + sample.duration_ms > entry.startTime).slice(-16).map(sample => ({
          ...sample, start_ms: Math.round(sample.start_ms - entry.startTime),
          duration_ms: Math.round(sample.duration_ms),
        })),
      heap_mb: memory ? [memory.usedJSHeapSize, memory.totalJSHeapSize, memory.jsHeapSizeLimit]
        .map(bytes => Math.round(bytes / 1048576)) : null,
      dom_nodes: document.getElementsByTagName('*').length,
      selected: S.sel, agent: S.agent, visibility: document.visibilityState,
      sdk: sdkDiagnosticState(),
      audit_queue: browserAuditQueue.length, terminal: term,
    },
    content: null,
  };
}
function observeLongFrames() {
  if (!SessionDockCapabilities.allows('audit')) return;
  if (!globalThis.PerformanceObserver?.supportedEntryTypes?.includes('long-animation-frame')) return;
  const observer = new PerformanceObserver(list => {
    if (SessionDockNetwork.paused) return;
    for (const entry of list.getEntries()) {
      if (entry.duration < LONG_FRAME_MIN_MS || longFrameCount >= LONG_FRAME_MAX_EVENTS) continue;
      longFrameCount += 1;
      try {
        const event = longFrameEvent(entry);
        const sent = navigator.sendBeacon?.(appUrl('api/audit/browser'),
          new Blob([auditPayload([event])], {type: 'application/json'}));
        if (!sent) { browserAuditDelivery.beacon_rejected++; browserAuditEvent(event.event, event.data, {severity: event.severity}); }
      } catch { /* 诊断不影响页面 */ }
    }
  });
  observer.observe({type: 'long-animation-frame', buffered: true});
}
observeLongFrames();

const nativeAlert = window.alert.bind(window);
const nativeConfirm = window.confirm.bind(window);
window.alert = message => {
  const text = String(message ?? '').slice(0, 500);
  browserAuditEvent('dialog.shown', {kind: 'alert', text});
  try { return nativeAlert(message); }
  finally { browserAuditEvent('dialog.closed', {kind: 'alert', result: null}); }
};
window.confirm = message => {
  const text = String(message ?? '').slice(0, 500);
  browserAuditEvent('dialog.shown', {kind: 'confirm', text});
  let result = null;
  try { return (result = nativeConfirm(message)); }
  finally { browserAuditEvent('dialog.closed', {kind: 'confirm', result}); }
};

function browserStateSnapshot(reason = '') {
  const box = $('#msgs');
  const nodes = box ? [...box.querySelectorAll('.msg, #activity')].slice(-40) : [];
  const entry = S.sel ? cache.get(viewKey(S.sel, S.agent)) : null;
  const termState = typeof T === 'undefined' ? null : {
    name: T.name, uid: T.uid, mode: T.mode,
    visible: contentElementState($('#termpane'))?.visible || false,
    connected: T.ws?.readyState ?? null,
    frozen: (T.list || []).find(row => row.uid === S.sel)?.frozen ?? null,
  };
  return {
    data: {
      reason, selected: S.sel, agent: S.agent, mobile: MOBILE.matches,
      mobile_detail: document.body.classList.contains('mobile-detail'),
      visibility: document.visibilityState, online: navigator.onLine,
      viewport: {width: innerWidth, height: innerHeight,
        visual_width: window.visualViewport?.width,
        visual_height: window.visualViewport?.height},
      cache: entry ? {messages: entry.msgs?.length || 0, end: entry.end,
        anchor: entry.anchor, activity: entry.activity?.state || ''} : null,
      dom_messages: nodes.length, terminal: termState, sdk: sdkDiagnosticState(),
      live_status: {aggregate: S.live.has(S.sel), aggregate_sdk: S.liveSdk.has(S.sel),
        ...sessionLiveStatus(S.sel), marker: $('#dlive')?.className || ''},
      cli: typeof queuedSendDiagnostics === 'function' ? queuedSendDiagnostics() : null,
      view: SessionContentView.kind || (termState?.visible ? 'terminal' : 'chat'),
      content_view: SessionContentView.kind ? SessionContentView.snapshot() : null,
      header: consoleButtonState(),
    },
  };
}

let browserSnapshotTimer = 0;
let lastBrowserSnapshot = '';
function scheduleBrowserSnapshot(reason = 'render') {
  if (!SessionDockCapabilities.allows('audit')) return;
  clearTimeout(browserSnapshotTimer);
  browserSnapshotTimer = setTimeout(() => {
    try {
      const snapshot = browserStateSnapshot(reason);
      const signature = JSON.stringify(snapshot);
      if (signature === lastBrowserSnapshot) return;
      lastBrowserSnapshot = signature;
      browserAuditEvent('dom.snapshot', snapshot.data);
    } catch { /* page can be between detail teardown and rebuild */ }
  }, 100);
}

// ---- 会话标题栏 / 控制台按钮的存在性审计 ----
// 控制台按钮"偶尔消失"一直没抓到现场：快照只看消息，不看标题栏。这里独立记录
// 按钮的三层状态——在不在 DOM、几何上有没有被裁掉/盖住（elementFromPoint）、
// #right 有没有被滚走——任何一层不成立就记一条 console.button.missing，附上
// 标题栏 HTML 和布局数据；恢复时记 console.button.restored。
// 常规状态变化（文案、接管态、灰态、位置）按签名去重记 console.button.state。
function consoleButtonState() {
  const button = $('#a-term');
  const right = $('#right');
  const detail = $('#detail');
  const head = detail?.querySelector(':scope > .dhead');
  const shown = !!right && right.offsetWidth > 0;   // 手机列表页 #right 整个 display:none
  const state = {
    present: !!button, head: !!head, shown,
    detail_children: detail ? [...detail.children].map(
      node => node.id || node.className.split(' ')[0] || node.tagName.toLowerCase()).slice(0, 8) : null,
    right_scroll: right ? [right.scrollLeft, right.scrollTop] : null,
    right_overflow: right ? [right.scrollWidth - right.clientWidth, right.scrollHeight - right.clientHeight] : null,
    tier: layoutTier(), mobile_detail: document.body.classList.contains('mobile-detail'),
  };
  if (button) {
    const style = getComputedStyle(button);
    state.label = button.ariaLabel || '';
    state.on = button.classList.contains('on');
    state.unavailable = button.dataset.unavailable === 'true';
    state.hidden = button.hidden || style.display === 'none' || style.visibility !== 'visible'
      || parseFloat(style.opacity) === 0;
  }
  if (button && shown) {
    const r = button.getBoundingClientRect(), rr = right.getBoundingClientRect();
    const hit = r.width && r.height && document.visibilityState === 'visible'
      ? document.elementFromPoint(r.x + r.width / 2, r.y + r.height / 2) : undefined;
    state.rect = [Math.round(r.x), Math.round(r.y), Math.round(r.width), Math.round(r.height)];
    state.in_right = r.width > 0 && r.right <= rr.right + .5 && r.left >= rr.left - .5
      && r.top >= rr.top - .5 && r.bottom <= rr.bottom + .5;
    // 页面不可见时 elementFromPoint 一律 null，不算被遮
    state.hit = hit === undefined ? null : !!hit && button.contains(hit);
    // SVG 元素的 className 是 SVGAnimatedString，只能从 classList 取
    state.hit_target = hit ? (hit.id ? '#' + hit.id : hit.classList?.[0] ? '.' + hit.classList[0]
      : hit.tagName.toLowerCase()) : null;
  }
  // Missing/hidden/clipped buttons are faults; a modal intentionally makes the page inert.
  state.occluded_by_modal = !!document.querySelector('dialog:modal') && state.hit === false;
  state.ok = state.present && (!shown || (!state.hidden && state.in_right
    && (state.hit !== false || state.occluded_by_modal)));
  return state;
}

let consoleButtonMissingSince = 0;
let consoleButtonSignature = '';
let consoleButtonTimer = 0;
function auditConsoleButton(reason = '') {
  let state;
  try { state = consoleButtonState(); } catch { return; }
  const term = typeof T === 'undefined' ? null : {
    name: T.name, uid: T.uid, mode: T.mode, views: [...T.views.keys()],
    visible: contentElementState($('#termpane'))?.visible || false,
  };
  if (!state.ok) {
    // 丢失期间最多 5 秒记一次，免得 MutationObserver/定时器把库刷爆
    const now = Date.now();
    if (consoleButtonMissingSince && now - consoleButtonMissingSince < 5000) return;
    consoleButtonMissingSince = consoleButtonMissingSince || now;
    browserAuditEvent('console.button.missing', {reason, ...state, selected: S.sel, agent: S.agent,
      terminal: term}, {severity: 'error'});
    return;
  }
  if (consoleButtonMissingSince) {
    browserAuditEvent('console.button.restored', {reason, ...state,
      missing_ms: Date.now() - consoleButtonMissingSince, terminal: term}, {severity: 'warning'});
    consoleButtonMissingSince = 0;
  }
  const signature = JSON.stringify([state.label, state.on, state.unavailable, state.rect, state.tier,
    state.hit_target, state.right_scroll]);
  if (signature === consoleButtonSignature) return;
  consoleButtonSignature = signature;
  browserAuditEvent('console.button.state', {reason, ...state, terminal: term});
}
function scheduleConsoleButtonAudit(reason = '') {
  clearTimeout(consoleButtonTimer);
  consoleButtonTimer = setTimeout(() => auditConsoleButton(reason), 150);
}
{
  // #detail 换内容（读取中/失败/正式渲染/新会话页）时重新盯住新的标题栏；标题栏
  // 内部的增删和 class/hidden/style 变化也触发检查。#msgs 的海量变动不在观察范围内。
  const headObserver = new MutationObserver(() => scheduleConsoleButtonAudit('head-mutation'));
  let observedHead = null;
  const watchHead = () => {
    const head = $('#detail > .dhead');
    if (head === observedHead) return;
    headObserver.disconnect();
    observedHead = head;
    if (head) headObserver.observe(head, {childList: true, subtree: true, attributes: true,
      attributeFilter: ['class', 'hidden', 'style', 'aria-label']});
  };
  new MutationObserver(() => { watchHead(); scheduleConsoleButtonAudit('detail-mutation'); })
    .observe($('#detail'), {childList: true});
  watchHead();
  // 裁切/滚走这类不改 DOM 的情况靠 #right 的 scroll 和低频巡检兜底
  $('#right')?.addEventListener('scroll', () => scheduleConsoleButtonAudit('right-scroll'), {passive: true});
  setInterval(() => { if (!document.hidden) auditConsoleButton('periodic'); }, 5000);
  document.addEventListener('visibilitychange', () => {
    if (!document.hidden) scheduleConsoleButtonAudit('visible');
  });
}

/** #detail 每次换内容都记一笔：谁换的、换完有没有标题栏和控制台按钮。 */
function auditDetailRendered(source, extra = {}) {
  const detail = $('#detail');
  browserAuditEvent('detail.rendered', {
    source, selected: S.sel, agent: S.agent, ...extra,
    has_head: !!detail?.querySelector(':scope > .dhead'), has_console_button: !!$('#a-term'),
    children: detail ? [...detail.children].map(
      node => node.id || node.className.split(' ')[0] || node.tagName.toLowerCase()).slice(0, 8) : null,
  });
}

queueMicrotask(() => browserAuditEvent('page.loaded', {
  url: location.pathname + location.search, referrer: document.referrer,
  user_agent: navigator.userAgent, language: navigator.language,
  viewport: {width: innerWidth, height: innerHeight}, theme: document.documentElement.dataset.theme,
}));
window.addEventListener('error', event => browserAuditEvent('error', {
  message: event.message, filename: event.filename, line: event.lineno, column: event.colno,
}, {severity: 'error'}));
window.addEventListener('unhandledrejection', event => browserAuditEvent('unhandledrejection', {
  reason: String(event.reason?.stack || event.reason || 'unknown'),
}, {severity: 'error'}));
window.addEventListener('online', () => browserAuditEvent('network.online'));
window.addEventListener('offline', () => browserAuditEvent('network.offline', {}, {severity: 'warning'}));
window.addEventListener('pagehide', () => {
  const snapshot = browserStateSnapshot('pagehide');
  browserAuditEvent('page.hidden', snapshot.data);
  flushBrowserAuditBeacon();
});
document.addEventListener('visibilitychange', () => {
  browserAuditEvent('visibility.changed', {visibility: document.visibilityState});
  if (!document.hidden) scheduleBrowserSnapshot('visible');
});
document.addEventListener('click', event => {
  const target = event.target?.closest?.(
    'button, a, [role="button"], .item, .ghead, summary, label, input, select, textarea, [data-action], [data-term-key], [data-term-modifier], .fold-preview, .turn-toolbar');
  if (!target) return;
  browserAuditEvent('ui.clicked', {
    tag: target.tagName, id: target.id || '', classes: target.className || '',
    uid: target.dataset?.uid || '',
    action: target.dataset?.v || target.dataset?.termKey || target.dataset?.attach || '',
    delay_ms: Math.max(0, Math.round(performance.now() - event.timeStamp)),
    x: Math.round(event.clientX), y: Math.round(event.clientY),
  });
}, true);
let auditResizeTimer = 0;
window.addEventListener('resize', () => {
  clearTimeout(auditResizeTimer);
  auditResizeTimer = setTimeout(() => {
    browserAuditEvent('viewport.resized', {
      width: innerWidth, height: innerHeight,
      visual_width: window.visualViewport?.width,
      visual_height: window.visualViewport?.height,
    });
    scheduleBrowserSnapshot('resized');
  }, 200);
});
const el = (tag, cls, text) => {
  const n = document.createElement(tag);
  if (cls) n.className = cls;
  if (text != null) n.textContent = text;
  return n;
};
// Use only for application markup whose interpolated values are escaped.
const htmlEl = (tag, cls, markup) => {
  const n = el(tag, cls);
  n.innerHTML = markup;
  return n;
};
const esc = s => String(s ?? '').replace(/[&<>"']/g, c => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
const icon = src => `<svg class="ico source-icon" data-source="${src}" aria-hidden="true" style="color:${SOURCES[src].color}"><use href="#${SOURCES[src].icon}"/></svg>`;
const uiIcon = name => `<svg class="ui-icon" aria-hidden="true"><use href="#i-${name}"/></svg>`;
async function postJson(path, body, {signal, headers, fallback, checkError = false} = {}) {
  const response = await fetch(appUrl(path), {
    method: 'POST', signal, headers: {'Content-Type': 'application/json', ...headers},
    body: JSON.stringify(body),
  });
  const data = await response.json().catch(() => ({}));
  if (!response.ok || (checkError && data.error)) {
    const message = data?.error?.message || data?.error
      || (typeof fallback === 'function' ? fallback(response.status) : fallback || `HTTP ${response.status}`);
    throw Object.assign(new Error(message), {status: response.status, ...(data?.code ? {code: data.code} : {})});
  }
  return data;
}

function fillAppFloat(target, {title = '', headNodes = [], body = '', bodyClass = '', extra = [], actions = []}) {
  const nodes = [];
  if (title || headNodes.length) {
    const head = el('div', 'app-float-head');
    if (title) head.append(el('strong', '', title));
    head.append(...headNodes.filter(Boolean));
    nodes.push(head);
  }
  if (body || bodyClass) nodes.push(el('span', bodyClass, body));
  nodes.push(...extra.filter(Boolean));
  if (actions.length) {
    const foot = el('div', 'app-float-actions');
    foot.append(...actions.filter(Boolean));
    nodes.push(foot);
  }
  target.replaceChildren(...nodes);
  return target;
}
function buildAppFloat({cls = 'app-float warn', id = '', role = 'alert', live = '', ...rest}) {
  const node = el('div', cls);
  if (id) node.id = id;
  if (role) node.setAttribute('role', role);
  if (live) node.setAttribute('aria-live', live);
  return fillAppFloat(node, rest);
}

let staleBuildShown = false;
function markStaleBuild(serverBuild = '') {
  if (staleBuildShown) {
    // “稍后”只收起提示；发送仍被禁用，回到页面时再提醒一次。
    const shown = $('.version-stale');
    if (shown?.hidden && !document.hidden) shown.hidden = false;
    return;
  }
  staleBuildShown = true;
  SessionDockNetwork.pause('stale');
  document.body.classList.add('stale-build');
  browserAuditEvent('build.stale', {server_build: serverBuild});
  const reload = el('button', 'btn primary', '重新加载');
  reload.dataset.act = 'reload';
  reload.type = 'button';
  reload.title = serverBuild ? `服务器版本 ${serverBuild}` : '加载新版本';
  // Use the browser's normal reload, including its beforeunload choice for
  // unsaved input. A failed draft request must not veto navigation.
  reload.onclick = () => location.reload();
  const later = el('button', 'btn', '稍后');
  later.type = 'button';
  const notice = buildAppFloat({
    cls: 'app-float warn version-stale', title: 'SessionDock 已更新',
    body: '自动同步已暂停，仍可编辑并自动保存草稿；发送前请重新加载。', actions: [later, reload],
  });
  later.onclick = () => { notice.hidden = true; };
  floatStack().appendChild(notice);
  for (const sel of ['#csend', '#bug-report-go', '#cadd', '#bug-report-add']) {
    const button = $(sel);
    if (button) button.disabled = true;
  }
}

let serverHostname = '';
async function checkServerBuild() {
  if (SessionDockNetwork.paused) return;
  try {
    const response = await fetch(appUrl('api/meta'), {cache: 'no-store'});
    const data = await response.json();
    if (data.hostname) serverHostname = data.hostname;
    if (data.build && BUILD_ID && data.build !== BUILD_ID) markStaleBuild(data.build);
  } catch { /* 网络恢复后再检查 */ }
}
// 隐藏页不轮询；visibilitychange 回到可见时立即检查。
setInterval(() => { if (!document.hidden) checkServerBuild(); }, 30000);
queueMicrotask(checkServerBuild);

// 登录环境：后端经 zshrc 之类的包装启动，新开的 CLI 继承后端的环境。启动文件改动后，
// 要重启后端才会进入新会话；后端比对出变化的变量名，这里按机器列成表。
const shellEnvIgnored = new Map();    // 机器 → 本页已忽略的变化（变量名列表）
const shellEnvRestarting = new Map(); // 机器 → {started_at: 发起重启前的启动时间, at: 发起时刻}
const SHELL_ENV_RESTART_WAIT_MS = 120000;
let shellEnvRun = 0;
let shellEnvShown = [];
function shellEnvTargets() {
  if (!HUB_MODE) return [{key: 'local', name: serverHostname || Nodes.list[0]?.name || '本机', prefix: ''}];
  // 正在重启的机器暂时离线也要继续问，直到它带着新的启动时间回来。
  return Nodes.list.filter(node => node.online !== false || shellEnvRestarting.has(node.id))
    .map(node => ({key: node.id, name: node.name || node.id, prefix: `api/nodes/${node.id}/`}));
}

async function checkShellEnv() {
  if (SessionDockNetwork.paused) return;
  const run = ++shellEnvRun;
  const targets = shellEnvTargets();
  const found = await Promise.all(targets.map(async target => {
    let data = null;
    try {
      const response = await fetch(appUrl(target.prefix + 'api/shell-env'), {cache: 'no-store'});
      if (response.ok) data = await response.json();   // 旧后端没有这个接口
    } catch { /* 机器重启或离线 */ }
    const restarting = shellEnvRestarting.get(target.key);
    if (restarting) {
      const back = data && data.started_at && data.started_at !== restarting.started_at;
      if (!back && Date.now() - restarting.at < SHELL_ENV_RESTART_WAIT_MS) {
        return {...target, data: data || {}, restarting: true};
      }
      shellEnvRestarting.delete(target.key);
    }
    if (!data?.configured || !data.stale) return null;
    return shellEnvIgnored.get(target.key) === (data.changed || []).join(',') ? null : {...target, data};
  }));
  if (run !== shellEnvRun) return;   // 更新的一轮检查会画出更新的结果
  renderShellEnvNotice(found.filter(Boolean));
}

function shellEnvButton(label, aria, onclick) {
  const button = el('button', 'btn', label);
  button.type = 'button';
  if (aria) button.setAttribute('aria-label', aria);
  button.onclick = onclick;
  return button;
}

function renderShellEnvNotice(items) {
  shellEnvShown = items;
  let notice = $('#shell-env-notice');
  if (!items.length) { notice?.remove(); return; }
  if (!notice) {
    notice = buildAppFloat({cls: 'app-float warn shell-env-stale', id: 'shell-env-notice', role: 'status'});
    floatStack().appendChild(notice);
  }
  const pending = items.filter(item => !item.restarting);
  const restartAll = pending.length > 1
    ? shellEnvButton(`全部重启 (${pending.length})`, '', event => restartShellEnv(pending, event.currentTarget)) : null;
  const close = shellEnvButton('×', '关闭', () => {
    for (const item of pending) shellEnvIgnored.set(item.key, (item.data.changed || []).join(','));
    renderShellEnvNotice(shellEnvShown.filter(item => item.restarting));
  });
  close.className = 'modal-close';
  close.title = '忽略这些变化';
  const table = el('table', 'shell-env-table');
  const header = table.createTHead().insertRow();
  for (const title of ['机器', '变化', '', '']) header.appendChild(el('th', '', title));
  const body = table.createTBody();
  for (const item of items) {
    const row = body.insertRow();
    row.dataset.node = item.key;
    row.appendChild(el('td', 'shell-env-node', item.name));
    const names = item.data.changed || [];
    row.appendChild(el('td', 'shell-env-changed', item.restarting ? '正在重启…' : names.join('、')));
    const restart = row.insertCell(), ignore = row.insertCell();
    if (item.restarting) continue;
    restart.appendChild(shellEnvButton('重启', `重启 ${item.name} 后端`, event => restartShellEnv([item], event.currentTarget)));
    ignore.appendChild(shellEnvButton('忽略', `忽略 ${item.name}`, () => {
      shellEnvIgnored.set(item.key, names.join(','));
      renderShellEnvNotice(shellEnvShown.filter(other => other.key !== item.key));
    }));
  }
  fillAppFloat(notice, {
    title: '登录环境（zshrc）已变化', headNodes: [restartAll, close],
    body: '新开的会话仍用旧环境，重启后端后生效；正在运行的会话不受影响。', extra: [table],
  });
}

async function restartShellEnv(items, button) {
  button.disabled = true;
  const failed = [];
  await Promise.all(items.map(async item => {
    try {
      const response = await fetch(appUrl(item.prefix + 'api/shell-env/restart'), {method: 'POST'});
      const data = await response.json().catch(() => ({}));
      if (!response.ok || data.error) throw new Error(data.error || `HTTP ${response.status}`);
      shellEnvRestarting.set(item.key, {started_at: item.data.started_at, at: Date.now()});
      browserAuditEvent('shell_env.restart', {node: item.key, changed: item.data.changed || []});
    } catch (error) {
      failed.push(`${item.name}: ${error.message || error}`);
    }
  }));
  // 先原地把这几行换成“正在重启…”，其他机器的行保持不动。
  renderShellEnvNotice(shellEnvShown.map(item =>
    shellEnvRestarting.has(item.key) ? {...item, restarting: true} : item));
  if (failed.length) appAlert(`重启后端失败:\n${failed.join('\n')}`);
  for (let i = 0; i < 60 && items.some(item => shellEnvRestarting.has(item.key)); i++) {
    await new Promise(resolve => setTimeout(resolve, 2000));
    await checkShellEnv();
  }
}
// 只在定时触发时跳过隐藏页；重启后的轮询等显式调用不受影响。
setInterval(() => { if (!document.hidden) checkShellEnv(); }, 60000);
setTimeout(checkShellEnv, 3000);
document.addEventListener('visibilitychange', () => {
  if (!document.hidden) checkShellEnv();
});
document.addEventListener('visibilitychange', () => {
  if (!document.hidden) checkServerBuild();
});

// Android 默认只缩小 visual viewport；iOS 也不会让 100dvh 可靠地避开软键盘。
// 把应用高度钉到真正可见区域，并在 Safari 产生 viewport 偏移时跟着移动。
// interactive-widget=resizes-content 时 innerHeight 也会跟着掉，所以不能靠
// innerHeight vs visualViewport 判断键盘。同一宽度下相对最近的满高度掉
// 120px 以上视为软键盘：网页让位，PTY 行列保持键盘收起时的尺寸。
const VISUAL_KEYBOARD_INSET_MIN = 120;
let visualLayoutWidth = 0;
let visualLayoutHeight = 0;
let visualKeyboardWasOpen = false;
function browserPinchZoomed() {
  return Math.abs((window.visualViewport?.scale || 1) - 1) > 0.01;
}
function visualKeyboardOpen() {
  if (!MOBILE.matches) return false;
  if (browserPinchZoomed()) return visualKeyboardWasOpen;
  const viewport = window.visualViewport;
  const width = Math.round(viewport?.width || window.innerWidth);
  const height = Math.max(1, Math.round(viewport?.height || window.innerHeight));
  if (width !== visualLayoutWidth) {
    visualLayoutWidth = width;
    visualLayoutHeight = height;
    return visualKeyboardWasOpen = false;
  }
  if (height > visualLayoutHeight) {
    visualLayoutHeight = height;
    return visualKeyboardWasOpen = false;
  }
  return visualKeyboardWasOpen = visualLayoutHeight - height >= VISUAL_KEYBOARD_INSET_MIN;
}
// PTY 行列按键盘收起时的布局测量：界面缩放等真实布局变化照常重排，
// 软键盘让出的高度不计入。临时写回满高度只影响这次同步测量，不会绘制。
function measureKeyboardClosedLayout(measure) {
  if (!visualKeyboardOpen()) return measure();
  const root = document.documentElement.style;
  const saved = root.getPropertyValue('--visual-viewport-height');
  root.setProperty('--visual-viewport-height', `${visualLayoutHeight}px`);
  try { return measure(); } finally {
    if (saved) root.setProperty('--visual-viewport-height', saved);
    else root.removeProperty('--visual-viewport-height');
  }
}
let viewportFrame = 0;
function syncMobileViewport() {
  cancelAnimationFrame(viewportFrame);
  viewportFrame = requestAnimationFrame(() => {
    const root = document.documentElement.style;
    if (!MOBILE.matches) {
      visualLayoutWidth = 0;
      visualLayoutHeight = 0;
      visualKeyboardWasOpen = false;
      root.removeProperty('--visual-viewport-height');
      root.removeProperty('--visual-viewport-top');
      return;
    }
    // Pinch changes the visible window onto the page, not its layout or PTY size.
    // Retain the last unzoomed keyboard geometry until native zoom returns to 1.
    if (browserPinchZoomed()) return;
    const viewport = window.visualViewport;
    const height = Math.max(1, Math.round(viewport?.height || window.innerHeight));
    const top = Math.max(0, Math.round(viewport?.offsetTop || 0));
    root.setProperty('--visual-viewport-height', `${height}px`);
    root.setProperty('--visual-viewport-top', `${top}px`);
    if (typeof layoutTermPane === 'function') {
      layoutTermPane();
      if (visualKeyboardOpen()) {
        try { currentTermViewObject()?.term?.scrollToBottom(); } catch { /* no view yet */ }
        if (typeof positionTermViewport === 'function') positionTermViewport(currentTermViewObject());
      } else if (typeof fitTerm === 'function') {
        fitTerm();
      }
    }
  });
}
window.visualViewport?.addEventListener('resize', syncMobileViewport);
window.visualViewport?.addEventListener('scroll', syncMobileViewport);
window.addEventListener('resize', syncMobileViewport);
syncMobileViewport();

function showMobileDetail() {
  if (MOBILE.matches) {
    closeDirectoryFilter();
    document.body.classList.add('mobile-detail');
    store.set('mobilePage', 'detail');
    layoutSessionHead();
  }
  syncSessionFreezeOverlay();
}

function showMobileList() {
  cancelSearchResultJump();
  if (!S.sel) setSessionPageTitle();
  SessionContentView.close();
  if (typeof T !== 'undefined' && !$('#termpane').classList.contains('hidden')) closeTermPane(true);
  document.body.classList.remove('mobile-detail');
  if (MOBILE.matches) {
    store.set('mobilePage', 'list');
    // The visible list is no longer a session deep link. Keep the detail entry
    // behind it for browser Back, and preserve unrelated query/hash state.
    const url = new URL(location.href);
    if (linkSid(url.searchParams)) {
      url.searchParams.delete('uid');
      url.searchParams.delete('record');
      url.searchParams.delete('sid');
      url.searchParams.delete('node');
      history.pushState(history.state, '', url);
    }
  }
  layoutSessionHead();
  layoutHeader();
  syncSessionNotices();
  PROJECT_VIEW.setListOpen(true);
}

function fmtSize(n) {
  if (n < 1024) return n + 'B';
  if (n < 1048576) return (n / 1024).toFixed(0) + 'K';
  return (n / 1048576).toFixed(1) + 'M';
}
const ISO_TIME_CACHE_LIMIT = 16384;
const parsedIsoTimes = new Map();
function parseIsoTime(value) {
  if (!value) return 0;
  if (typeof value !== 'string') return +new Date(value) || 0;
  let ts = parsedIsoTimes.get(value);
  if (ts !== undefined) return ts;
  ts = +new Date(value) || 0;
  if (parsedIsoTimes.size >= ISO_TIME_CACHE_LIMIT) {
    parsedIsoTimes.delete(parsedIsoTimes.keys().next().value);
  }
  parsedIsoTimes.set(value, ts);
  return ts;
}

let fmtTimeDayKey = '', fmtTimeState = null;
const FMT_TIME_CACHE_LIMIT = 8192;
const fmtTimeCache = new Map();
function currentFmtTimeState() {
  const nowMs = Date.now();
  if (fmtTimeState && nowMs >= fmtTimeState.startMs && nowMs < fmtTimeState.endMs) return fmtTimeState;
  const now = new Date(nowMs);
  const year = now.getFullYear(), month = now.getMonth(), date = now.getDate();
  const startMs = new Date(year, month, date).getTime();
  const endMs = new Date(year, month, date + 1).getTime();
  const yesterdayStart = new Date(year, month, date - 1).getTime();
  const dayKey = `${year}-${month}-${date}`;
  if (dayKey !== fmtTimeDayKey) {
    fmtTimeDayKey = dayKey;
    fmtTimeCache.clear();
  }
  fmtTimeState = {startMs, endMs, yesterdayStart, year};
  return fmtTimeState;
}
function fmtTime(iso) {
  if (!iso) return '';
  const state = currentFmtTimeState();
  const cacheable = typeof iso === 'string';
  if (cacheable) {
    const hit = fmtTimeCache.get(iso);
    if (hit !== undefined) return hit;
  }
  const d = new Date(iso), ts = d.getTime();
  const p = n => String(n).padStart(2, '0');
  let out;
  if (Number.isNaN(ts)) {
    out = `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`;
  } else {
    const hm = `${p(d.getHours())}:${p(d.getMinutes())}`;
    if (ts >= state.startMs && ts < state.endMs) out = '今天 ' + hm;
    else if (ts >= state.yesterdayStart && ts < state.startMs) out = '昨天 ' + hm;
    else if (d.getFullYear() === state.year) out = `${d.getMonth() + 1}-${p(d.getDate())} ${hm}`;
    else out = `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`;
  }
  if (cacheable && !Number.isNaN(ts)) {
    if (fmtTimeCache.size >= FMT_TIME_CACHE_LIMIT) {
      fmtTimeCache.delete(fmtTimeCache.keys().next().value);
    }
    fmtTimeCache.set(iso, out);
  }
  return out;
}
/** 起止时间：同一天只写一次日期前缀；没有结束时间就是还在跑。 */
function fmtSpan(start, end) {
  const from = fmtTime(start);
  if (!end) return from ? `${from} → 运行中` : '运行中';
  const to = fmtTime(end);
  if (!from) return to;   // 旧节点的列表项还没有开始时间
  const split = s => { const i = s.lastIndexOf(' '); return i < 0 ? [s, ''] : [s.slice(0, i), s.slice(i + 1)]; };
  const [fromDay, fromClock] = split(from), [toDay, toClock] = split(to);
  return fromClock && toClock && fromDay === toDay ? `${from} → ${toClock}` : `${from} → ${to}`;
}
/** 家目录缩成 ~; 过长的路径中间省略, 首尾都是有信息量的部分。
 *  不能用 CSS direction:rtl 来截左边 —— bidi 会把开头的 "/" 挪到末尾。 */
function shortCwd(p, max = 40) {
  p = (p || '(未知)').replace(/^\/home\/[^/]+/, '~');
  if (p.length <= max) return p;
  const seg = p.split('/');
  return seg.length > 3 ? `${seg[0]}/${seg[1]}/…/${seg.slice(-2).join('/')}` : p;
}

const TIMELINE_PATH_CACHE_LIMIT = 8192;
const timelinePathCache = new Map();
function timelinePath(cwd) {
  const key = cwd || '';
  let hit = timelinePathCache.get(key);
  if (hit !== undefined) return hit;
  hit = (key || '(未知)').replace(/^\/home\/[^/]+/, '~').replace(/\/+$/, '') || '/';
  if (timelinePathCache.size >= TIMELINE_PATH_CACHE_LIMIT) {
    timelinePathCache.delete(timelinePathCache.keys().next().value);
  }
  timelinePathCache.set(key, hit);
  return hit;
}
// Ordered so the first free colors on a fresh screen sit far apart in hue. The
// second sixteen are softer neighbours of the first, used only when every
// primary color is already on screen.
const TIMELINE_COLORS = [
  'blue', 'amber', 'teal', 'rose', 'violet', 'olive', 'rust', 'cyan',
  'fuchsia', 'jade', 'orange', 'sky', 'indigo', 'raspberry', 'brown', 'gold',
  'denim', 'ochre', 'pine', 'mauve', 'lavender', 'moss', 'brick', 'lagoon',
  'orchid', 'mint', 'apricot', 'steel', 'periwinkle', 'berry', 'tan', 'mustard',
];
const TIMELINE_PRIMARY_COLORS = 16;
const TIMELINE_COLOR_MEMORY = 256;
// path → preferred color, least recently shown first. A directory returning to
// the screen takes its preferred color again when no directory on screen holds
// it; a temporary substitute does not replace the preference.
let timelineColorMemory = new Map();
try {
  for (const [path, color] of store.get('timelineDirectoryColors', [])) {
    if (typeof path === 'string' && TIMELINE_COLORS.includes(color)) {
      timelineColorMemory.delete(path);
      timelineColorMemory.set(path, color);
    }
  }
} catch { /* Ignore invalid saved assignments. */ }
// A free color is taken in order of how long ago it was last on screen, so a
// directory that just scrolled away keeps its color available the longest.
let timelineColorTick = 0;
const timelineColorSeen = new Map(TIMELINE_COLORS.map(color => [color, 0]));
for (const color of timelineColorMemory.values()) timelineColorSeen.set(color, ++timelineColorTick);
let timelineScreen = {colors: new Map(), depths: new Map()};

/** Tint only the final directory, plus as many ancestors as it takes to tell
 *  apart directories on screen that share that final name. */
function timelineTintDepths(paths) {
  const byLeaf = new Map();
  for (const path of paths) {
    const parts = path === '/' ? ['/'] : path.split('/');
    if (!byLeaf.has(parts.at(-1))) byLeaf.set(parts.at(-1), []);
    byLeaf.get(parts.at(-1)).push([path, parts]);
  }
  const depths = new Map();
  const sameTail = (a, b, depth) => b.length >= depth
    && a.slice(-depth).every((part, i) => part === b[b.length - depth + i]);
  for (const peers of byLeaf.values()) {
    for (const [path, parts] of peers) {
      let depth = 1;
      while (depth < parts.length
        && peers.some(([other, otherParts]) => other !== path && sameTail(parts, otherParts, depth))) depth++;
      depths.set(path, depth);
    }
  }
  return depths;
}

/** Directories visible in the sidebar get distinct colors. A directory keeps
 *  its color for as long as it stays on screen, whatever scrolls in around it. */
function paintTimelineDirectories() {
  if (S.view !== 'date' && S.view !== 'directory') return;
  const side = $('#side');
  if (!side.clientHeight) return; // A hidden sidebar has no screen to keep.
  const elements = [...side.querySelectorAll('.cwd-path')];
  const box = side.getBoundingClientRect(), margin = side.clientHeight / 3;
  // Rows just below or above the viewport are colored before they scroll in.
  const rows = new Map();
  for (const element of elements) {
    const rect = element.getBoundingClientRect(), path = element.dataset.path;
    if (!rect.height || rect.bottom < box.top - margin || rect.top > box.bottom + margin) continue;
    if (path === '(未知)') continue;
    if (!rows.has(path)) rows.set(path, []);
    rows.get(path).push(rect.top);
  }
  const colors = new Map();
  for (const path of rows.keys()) {
    if (timelineScreen.colors.has(path)) colors.set(path, timelineScreen.colors.get(path));
  }
  let remembered = false;
  for (const [path, tops] of rows) {
    if (colors.has(path)) continue;
    const used = new Set(colors.values());
    let color = timelineColorMemory.get(path);
    if (!color || used.has(color)) {
      const free = TIMELINE_COLORS.slice(0, TIMELINE_PRIMARY_COLORS).filter(c => !used.has(c));
      if (!free.length) free.push(...TIMELINE_COLORS.slice(TIMELINE_PRIMARY_COLORS).filter(c => !used.has(c)));
      if (free.length) {
        color = free.reduce((a, b) => timelineColorSeen.get(b) < timelineColorSeen.get(a) ? b : a);
      } else {
        // More directories than colors: repeat the color whose rows are farthest away.
        const distance = candidate => Math.min(...[...colors].filter(([, c]) => c === candidate)
          .flatMap(([other]) => rows.get(other))
          .flatMap(y => tops.map(top => Math.abs(y - top))));
        color = TIMELINE_COLORS.reduce((a, b) => distance(b) > distance(a) ? b : a);
      }
    }
    colors.set(path, color);
    const preferred = timelineColorMemory.get(path) || color;
    remembered ||= !timelineColorMemory.has(path);
    timelineColorMemory.delete(path);
    timelineColorMemory.set(path, preferred);
  }
  timelineColorTick++;
  for (const color of colors.values()) timelineColorSeen.set(color, timelineColorTick);
  if (remembered) rememberTimelineColors();
  timelineScreen = {colors, depths: timelineTintDepths(rows.keys())};
  for (const element of elements) paintTimelinePath(element);
  paintHeadDirectory();
}

function rememberTimelineColors() {
  for (const path of timelineColorMemory.keys()) {
    if (timelineColorMemory.size <= TIMELINE_COLOR_MEMORY) break;
    timelineColorMemory.delete(path);
  }
  store.set('timelineDirectoryColors', [...timelineColorMemory]);
}

/** The session header shows its directory with the sidebar's color, also when
 *  the sidebar does not show it: a new directory gets a preferred color now. */
function timelineDirectoryColor(path) {
  if (path === '(未知)') return '';
  if (timelineScreen.colors.has(path)) return timelineScreen.colors.get(path);
  if (!timelineColorMemory.has(path)) {
    timelineColorMemory.set(path, TIMELINE_COLORS.slice(0, TIMELINE_PRIMARY_COLORS)
      .reduce((a, b) => timelineColorSeen.get(b) < timelineColorSeen.get(a) ? b : a));
    rememberTimelineColors();
  }
  return timelineColorMemory.get(path);
}

/** With FileDock configured the header directory opens it in a new tab; the
 *  adapter derives the node from the session UID and keeps only node and path. */
function headDirectoryMarkup(m) {
  const code = `<code class="cwd-path" data-path="${esc(timelinePath(m.cwd))}"></code>`;
  if (!m.cwd || !SessionDockCapabilities.integration('filedock')) return code;
  const href = appUrl('files.html') + '?' + new URLSearchParams({uid: m.uid, path: m.cwd});
  return `<a class="meta-cwd-link" href="${esc(href)}" target="_blank" rel="noopener noreferrer"
    title="在 FileDock 中打开 ${esc(m.cwd)}">${code}</a>`;
}

/** The header always shows the whole path; only its colors follow the sidebar. */
function paintHeadDirectory(root = $('#detail > .dhead')) {
  const element = root?.querySelector('.meta-cwd .cwd-path');
  if (!element) return;
  const path = element.dataset.path, color = timelineDirectoryColor(path);
  const markup = timelinePathMarkup(timelineFullLabel(path), timelineScreen.depths.get(path) || 1);
  if (element.dataset.cwdColor !== color) element.dataset.cwdColor = color;
  if (element.innerHTML !== markup) element.innerHTML = markup;
}

let timelinePaintFrame = 0;
function scheduleTimelinePaint() {
  cancelAnimationFrame(timelinePaintFrame);
  timelinePaintFrame = requestAnimationFrame(paintTimelineDirectories);
}
$('#side').addEventListener('scroll', scheduleTimelinePaint, {passive: true});

/** Count directories, not sessions: a busy project must not change which parts
 *  identify a path. Keep the full pool even while filtering the sidebar. */
let timelinePlanCache = {paths: new Set(), plans: new Map()};
function timelinePathPlans(rows) {
  const pathSet = rows instanceof Set ? rows : new Set(rows.map(s => timelinePath(s.cwd)));
  if (pathSet.size === timelinePlanCache.paths.size
      && [...pathSet].every(path => timelinePlanCache.paths.has(path))) return timelinePlanCache.plans;
  const paths = [...pathSet];
  const frequency = new Map(), peers = new Map();
  for (const path of paths) {
    const parts = path.split('/'), leaf = parts.at(-1);
    for (const part of new Set(parts)) frequency.set(part, (frequency.get(part) || 0) + 1);
    // Any matching abbreviation must contain every literal component. Index
    // those components so same-basename temporary directories do not require
    // an all-pairs regex scan (their distinguishing component is often unique).
    if (!peers.has(leaf)) peers.set(leaf, new Map());
    const components = peers.get(leaf);
    for (const part of new Set(parts)) {
      if (!components.has(part)) components.set(part, new Set());
      components.get(part).add(path);
    }
  }
  const plans = new Map(paths.map(path => {
    const parts = path === '/' ? ['/'] : path.split('/');
    const leaf = parts.at(-1), hidden = new Set(), labels = [timelineFullLabel(path)];
    // Repeated ancestors carry less information. Ties favor keeping the deeper
    // context. Never remove the root anchor or any part of the final directory.
    const order = parts.map((_, i) => i).slice(1, -1).sort((a, b) =>
      frequency.get(parts[b]) - frequency.get(parts[a]) || a - b);
    for (const i of order) {
      hidden.add(i);
      const tokens = parts.flatMap((part, j) => hidden.has(j)
        ? (hidden.has(j - 1) ? [] : [null]) : [part]);
      // An ellipsis represents whole directories. If it could also stand for
      // another path with the same basename, retain the distinguishing ancestor.
      const components = peers.get(leaf);
      const candidates = tokens.filter(token => token !== null)
        .map(token => components.get(token)).reduce((a, b) => a.size <= b.size ? a : b);
      const pattern = candidates.size > 1 ? new RegExp('^' + tokens.map(token => token === null
        ? '(?:[^/]+/)*[^/]+' : token.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')).join('/') + '$') : null;
      if (pattern && [...candidates].some(other => other !== path && pattern.test(other))) {
        hidden.delete(i);
        continue;
      }
      // `to` is the last original component a displayed part stands for, so a
      // tint can start at an ancestor even when the label abbreviates it.
      const shown = [];
      parts.forEach((part, j) => {
        if (!hidden.has(j)) shown.push({text: part, to: j});
        else if (hidden.has(j - 1)) shown.at(-1).to = j;
        else shown.push({text: '…', to: j});
      });
      labels.push({text: shown.map(part => part.text).join('/'), parts: shown});
    }
    return [path, {leaf, labels}];
  }));
  timelinePlanCache = {paths: pathSet, plans};
  return plans;
}

function timelineFullLabel(path) {
  const parts = path === '/' ? ['/'] : path.split('/');
  return {text: path, parts: parts.map((text, to) => ({text, to}))};
}

function timelinePathMarkup(label, depth = 1) {
  const start = label.parts.at(-1).to + 1 - depth;
  const split = label.parts.findIndex(part => part.to >= start);
  const prefix = label.parts.slice(0, split).map(part => part.text + '/').join('');
  return (prefix ? `<span class="cwd-rest">${esc(prefix)}</span>` : '')
    + `<span class="cwd-leaf">${esc(label.text.slice(prefix.length))}</span>`;
}

// List path display is an explicit appearance preference.
let timelineTintOnly = !!store.get('timelineDirectoryTintOnly', false);
document.body.classList.toggle('cwd-tint-only', timelineTintOnly);
function setTimelineTintOnly(value) {
  timelineTintOnly = value;
  store.set('timelineDirectoryTintOnly', timelineTintOnly);
  document.body.classList.toggle('cwd-tint-only', timelineTintOnly);
  renderSide();
}

function paintTimelinePath(element, label = element._cwdLabel) {
  const path = element.dataset.path;
  const color = timelineScreen.colors.get(path) || '', depth = timelineScreen.depths.get(path) || 1;
  if (element.dataset.cwdColor !== color) element.dataset.cwdColor = color;
  label ||= timelineFullLabel(path);
  if (element._cwdLabel === label && element._cwdDepth === depth) return;
  element._cwdLabel = label;
  element._cwdDepth = depth;
  const markup = timelinePathMarkup(label, depth);
  if (element.innerHTML !== markup) element.innerHTML = markup;
}

function timelineDirectoryMarkup(row) {
  const path = timelinePath(row.cwd);
  return (row.node_name ? `<span class="cwd-machine">${nodeBadge(row.node_name)}</span>` : '')
    + `<span class="cwd-path" data-path="${esc(path)}">${timelinePathMarkup(timelineFullLabel(path))}</span>`;
}

let timelineFitContext = null, timelineMeasureContext = null;
function currentTimelineFitContext() {
  const pending = pendingTmuxSessions();
  const pendingKey = pending.length ? pending.map(s => s.cwd || '').join('\0') : '';
  if (timelineFitContext
      && timelineFitContext.sessions === S.sessions
      && timelineFitContext.results === S.results
      && timelineFitContext.pendingKey === pendingKey) {
    return timelineFitContext;
  }
  const pathSet = new Set();
  for (const s of S.sessions) pathSet.add(timelinePath(s.cwd));
  for (const s of pending) pathSet.add(timelinePath(s.cwd));
  if (S.results) for (const s of S.results) pathSet.add(timelinePath(s.cwd));
  timelineFitContext = {
    sessions: S.sessions,
    results: S.results,
    pendingKey,
    plans: timelinePathPlans(pathSet),
  };
  return timelineFitContext;
}
function fitTimelineDirectories(elements = null, context = null) {
  if (S.view !== 'date' && S.view !== 'directory') return;
  elements ||= [...document.querySelectorAll('#side .cwd-path')];
  if (!elements.length) return;
  context ||= currentTimelineFitContext();
  const {plans} = context;
  const measure = timelineMeasureContext ||= document.createElement('canvas').getContext('2d');
  const font = getComputedStyle(elements[0]);
  measure.font = `${font.fontWeight} ${font.fontSize} ${font.fontFamily}`;
  const widths = new Map();
  // Batch layout reads before writes; repeated rows share measured labels.
  const updates = elements.map(element => {
    const plan = plans.get(element.dataset.path);
    if (!plan) return null;
    const width = element.clientWidth;
    if (!width) return {element}; // Fit a closed date group when opened.
    const measured = label => {
      if (!widths.has(label.text)) {
        widths.set(label.text, measure.measureText(label.text).width);
      }
      return widths.get(label.text);
    };
    // The tinted part of the whole path needs no ellipsis when shown alone.
    const label = timelineTintOnly ? plan.labels[0] : plan.labels.find(label => measured(label) <= width)
      || plan.labels.reduce((best, label) => measured(label) < measured(best) ? label : best);
    return {element, label};
  });
  // Rows created by scrolling take the colors already on screen immediately;
  // the paint pass then colors any directory that has just come into view.
  for (const update of updates) if (update) paintTimelinePath(update.element, update.label);
  scheduleTimelinePaint();
}

let timelineFitFrame = 0;
function scheduleTimelineFit() {
  cancelAnimationFrame(timelineFitFrame);
  timelineFitFrame = requestAnimationFrame(() => fitTimelineDirectories());
}
new ResizeObserver(scheduleTimelineFit).observe($('#side'));
document.fonts.ready.then(scheduleTimelineFit);

const DAY_KEY_CACHE_LIMIT = 16384;
let dayKeyTzOffset = new Date().getTimezoneOffset();
const dayKeyCache = new Map();
const dayKey = iso => {
  const tz = new Date().getTimezoneOffset();
  if (tz !== dayKeyTzOffset) {
    dayKeyTzOffset = tz;
    dayKeyCache.clear();
  }
  const cacheable = typeof iso === 'number' || typeof iso === 'string';
  if (cacheable) {
    const hit = dayKeyCache.get(iso);
    if (hit !== undefined) return hit;
  }
  const d = new Date(iso), p = n => String(n).padStart(2, '0');
  const key = `${d.getFullYear()}-${p(d.getMonth() + 1)}-${p(d.getDate())}`;
  if (cacheable && !Number.isNaN(d.getTime())) {
    if (dayKeyCache.size >= DAY_KEY_CACHE_LIMIT) {
      dayKeyCache.delete(dayKeyCache.keys().next().value);
    }
    dayKeyCache.set(iso, key);
  }
  return key;
};

// ---------------------------------------------------------------- 消息缓存
// 一次读完整个会话, 结果按 LRU 留在内存; 会话是 append-only 的,
// 再次打开时只向服务端要新追加的部分。
let cacheLimitMb = Math.max(0, +store.get('cacheMb', 256) || 0);
let CACHE_MAX_BYTES = cacheLimitMb ? cacheLimitMb * 1024 * 1024 : Infinity;
const RENDER_BATCH = 250;
const SYNC_MS = 10000;      // 没在运行的会话, 偶尔看一眼就行
const LIVE_MS = 3000;       // 活跃探测(扫 /proc)的间隔
// 正在看的活跃会话用自适应间隔: 有新内容就贴到最快, 静下来逐步退避
const FAST_MIN = 350;
const FAST_MAX = 3000;
const TICK_MS = 200;
const BACKUP_MS = 20000;    // SSE 正常时的兜底对账间隔
const LIST_MS = 8000;       // 会话列表跟进磁盘变化的间隔
// 主动增量读取可能因浏览器连接池、网络切换或代理半开而既不成功也不失败。
// 只要响应头或正文仍有进展就续期；真正静止到这个时长才中止，让下一次
// SSE/对账从同一游标重试。用 let 是为了浏览器 E2E 能把分钟级故障压缩到毫秒。
let SYNC_STALL_MS = 12000;
const cache = new Map();          // viewKey → {meta, msgs, version, end, bytes}
const messageIndexes = new WeakMap();
function messageIndex(messages) {
  let index = messageIndexes.get(messages);
  if (!index) {
    index = {length: 0, questions: new Set(), turnStart: -1, tailHasFinal: false};
    messageIndexes.set(messages, index);
  }
  for (let i = index.length; i < messages.length; i++) {
    const message = messages[i];
    if (message.role === 'question' && message.call_id) index.questions.add(message.call_id);
    if (isTurnStart(message) && !(i > 0 && isTurnStart(messages[i - 1])
        && sameNativeTurn(messages[i - 1], message))) {
      index.turnStart = i;
      index.tailHasFinal = false;
    }
    if (isFinalAssistant(message)) index.tailHasFinal = true;
  }
  index.length = messages.length;
  return index;
}
// 多题题卡会被 SSE、兜底对账和完整重绘反复替换 DOM。未提交选择必须独立于
// 节点保存，否则下一次后台刷新就会让用户刚点的答案消失。
const questionFormDrafts = new Map(); // `${uid}\0${tool id}` → option index[]
const viewKey = (uid, agent = null) => agent ? `${uid}::${agent}` : uid;
const INCOMING_ROLES = new Set([
  'assistant', 'assistant·subagent', 'thinking', 'tool', 'tool_result', 'question',
]);
const incomingCount = msgs => msgs.filter(m => m.counted !== false && INCOMING_ROLES.has(m.role)).length;
const messageCount = msgs => msgs.filter(m => m.counted !== false).length;
const entryTotal = entry => Number.isFinite(+entry?.total)
  ? +entry.total : messageCount(entry?.msgs || []);

function cacheGet(uid) {
  const e = cache.get(uid);
  if (e) { cache.delete(uid); cache.set(uid, e); }   // 命中即移到队尾
  return e;
}

function cacheEntryUid(key, entry) {
  // 子代理视图的 key 是 uid::agent，但它和主会话共用同一个 tmux 生命周期。
  return entry?.meta?.uid || String(key).split('::', 1)[0];
}

function cacheEntryPinned(key, entry) {
  const uid = cacheEntryUid(key, entry);
  // 详情 DOM 直接由当前缓存生成。若容量整理把正在看的这一份删掉，页面仍
  // 看似正常，却再也没有游标可供 SSE/outbox 补读，最终会留下永久 pending。
  return key === viewKey(S.sel, S.agent)
    || S.liveTmux.has(uid)
    || (typeof T !== 'undefined' && T.list?.some(x => x.uid === uid));
}

function trimCache() {
  // tmux 对话必须随时切回即见，因此不计入容量、也不参与淘汰。
  // 普通历史对话单独共享用户设置的容量，并延续“至少保留最新一份”的旧行为。
  const evictable = [...cache].filter(([key, entry]) => !cacheEntryPinned(key, entry));
  let total = evictable.reduce((n, [, entry]) => n + (+entry.bytes || 0), 0);
  let remaining = evictable.length;
  for (const [key, entry] of evictable) {
    if (total <= CACHE_MAX_BYTES || remaining <= 1) break;
    cache.delete(key);
    total -= +entry.bytes || 0;
    remaining--;
  }
}

function cachePut(uid, e) {
  if (!e.msgs?.some(m => m.interrupted || m.role === 'answer'))
    rememberPresentation(e.msgs, e.presentation);
  cache.delete(uid);
  cache.set(uid, e);
  trimCache();
  // Complete reads and resets carry the same catalog metadata as deltas.
  // Reconcile it before waiting for a later list invalidation or SSE packet.
  applyMigrationMeta(e.meta.uid, e.meta.agent_id || null, e, e.meta);
}

function cacheMessages(key, data, bytes, partial = data.partial || null) {
  cachePut(key, {meta: data.meta, msgs: data.messages, presentation: data.presentation, version: data.version,
    end: data.end, anchor: data.anchor, activity: data.activity, bytes,
    prompt: data.prompt || null, cli: data.cli ?? null,
    total: data.message_total, partial});
}
async function fetchMessages(uid, opts = {}) {
  const stall = new AbortController();
  const deadline = browserRequestDeadline(() => stall.abort(
    new DOMException('会话读取超时，请检查连接后重试。', 'TimeoutError')), SYNC_STALL_MS);
  const activity = () => {
    deadline.restart();
    opts.onActivity?.();
  };
  activity();
  try {
    const result = await fetchMessageBody(uid, {...opts,
      signal: AbortSignal.any([stall.signal, opts.signal].filter(Boolean)), onActivity: activity, deadline});
    noteNetworkIssue(viewKey(uid, opts.agent || null));
    return result;
  } catch (error) {
    if (opts.signal?.aborted) throw opts.signal.reason;
    if (!SessionDockNetwork.paused && (stall.signal.aborted || error.name === 'TypeError')) {
      noteNetworkIssue(viewKey(uid, opts.agent || null), '会话同步暂时中断；已保留当前内容，恢复后会继续同步。');
    }
    if (stall.signal.aborted) throw stall.signal.reason;
    throw error;
  } finally { deadline.clear(); }
}

async function fetchMessageBody(uid, opts = {}) {
  const p = new URLSearchParams();
  if (opts.start) {
    p.set('start', opts.start);
    p.set('head', opts.head);
    p.set('anchor', opts.anchor || '');     // 没有锚点服务端会拒绝续读, 直接给整份
  }
  if (opts.agent) p.set('agent', opts.agent);
  if (opts.appendOnly) p.set('append', '1');
  if (opts.windowed) p.set('window', '1');
  const traceId = requestId();
  const url = `api/messages/${encodeURIComponent(uid)}?${p}`;
  const started = performance.now();
  const timing = {};
  const recordFailure = (phase, error) => {
    const cause = opts.signal?.aborted ? opts.signal.reason : error;
    browserAuditEvent('http.request.failed', {
      url, phase, error: String(cause?.name || cause),
      duration_ms: Math.round((performance.now() - started) * 1000) / 1000,
    }, {uid, traceId, severity: cause?.name === 'AbortError' ? 'warning' : 'error'});
    auditBrowserTransportFailure('history', phase, cause, timing, opts.deadline, {uid, traceId});
  };
  browserAuditEvent('http.request.started', {
    url, method: 'GET', start: opts.start || 0, agent: opts.agent || '',
  }, {uid, traceId});
  let r;
  try {
    r = await browserTimedFetch(url, {
      signal: opts.signal,
      headers: {'X-SessionDock-Trace': traceId, 'X-SessionDock-Page': AUDIT_PAGE_ID,
        'X-SessionDock-Build': BUILD_ID},
    }, timing);
  } catch (error) {
    recordFailure('headers', error);
    throw error;
  }
  opts.onActivity?.();
  if (!r.ok) {
    browserAuditEvent('http.response.received', {url, status: r.status, ok: false},
      {uid, traceId, severity: 'warning'});
    const detail = await r.json().catch(() => null);
    const error = new Error(detail?.error || 'HTTP ' + r.status);
    error.status = r.status;
    error.code = detail?.code || '';
    throw error;
  }
  // Fetch 自动解压 gzip：reader.read() 统计的是解压后字节，而标准
  // Content-Length 仍可能是压缩后大小。优先用服务端给出的同口径长度；
  // 连到旧服务端时，压缩响应改显示不定进度，也不伪造一个较小的分母。
  const contentTotal = +r.headers.get('Content-Length') || 0;
  const decodedTotal = +r.headers.get('X-SessionDock-Decoded-Length') || 0;
  const encoded = !!r.headers.get('Content-Encoding');
  const total = decodedTotal || (encoded ? 0 : contentTotal);
  const reader = r.body.getReader();
  const chunks = [];
  let got = 0;
  for (;;) {
    let chunk;
    try {
      chunk = await reader.read();
    } catch (error) {
      recordFailure('body', error);
      throw error;
    }
    const { done, value } = chunk;
    if (done) break;
    chunks.push(value);
    got += value.length;
    opts.onActivity?.();
    if (encoded && contentTotal && decodedTotal) {
      // Fetch 不暴露实时压缩字节数。用解压进度映射到已知的
      // 压缩总量：中途值明确标为估算，最后一帧则精确等于响应体流量。
      const transferred = Math.min(contentTotal,
        Math.round(got / decodedTotal * contentTotal));
      opts.onProgress?.(transferred, contentTotal, {
        compressed: true, estimated: got < decodedTotal,
      });
    } else {
      opts.onProgress?.(got, total);
    }
  }
  const buf = new Uint8Array(got);
  let at = 0;
  for (const c of chunks) { buf.set(c, at); at += c.length; }
  const data = JSON.parse(new TextDecoder().decode(buf));
  rememberPresentation(data.messages, data.presentation);
  browserAuditEvent('http.response.parsed', {
    url, status: r.status, bytes: got, reset: !!data.reset,
    start: data.start, end: data.end, messages: data.messages?.length || 0,
    duration_ms: Math.round((performance.now() - started) * 1000) / 1000,
  }, {uid, traceId});
  return { data, bytes: got,
    networkBytes: encoded && contentTotal ? contentTotal : got };
}

// ---- 进度条 ----
function progress(done, total, label, detail = {}) {
  const bar = $('#prog');
  bar.classList.add('on');
  const pct = total ? Math.min(100, done / total * 100) : 0;
  bar.querySelector('.bar').style.width = (total ? pct : 12) + '%';
  bar.querySelector('.bar').classList.toggle('idle', !total);
  const estimate = detail.estimated ? '≈' : '';
  const compressed = detail.compressed ? '（压缩）' : '';
  bar.querySelector('.txt').textContent = total
    ? `${label} ${label === '渲染' ? `${done}/${total}`
      : estimate + fmtSize(done) + ' / ' + fmtSize(total) + compressed}`
    : `${label}…`;
}

function progressDone() {
  const bar = $('#prog');
  bar.classList.remove('on');
  bar.querySelector('.bar').style.width = '0%';
}

/** 把服务端给的一份 diff 应用到缓存和界面上。
 *  两种情况: 追加(接到末尾) 或 reset(整份重来) —— 和服务端的判定一一对应。 */
function normalizedQuestionAnswer(text) {
  const raw = String(text || '');
  if (/^aborted by user(?:\s|$)/i.test(raw.trim())
      || raw.startsWith("The user doesn't want to proceed with this tool use.")) {
    return '已取消回答';
  }
  try {
    const answers = JSON.parse(raw)?.answers;
    if (!answers || typeof answers !== 'object') return raw;
    const rows = Object.values(answers).map(answer => {
      const values = answer && typeof answer === 'object' ? answer.answers : answer;
      return Array.isArray(values) ? values.join('、') : String(values || '').trim();
    }).filter(Boolean);
    return rows.join('\n') || raw;
  } catch { return raw; }
}

/** 正文游标可能已经由并行 fetch 推进，但后到的 SSE 仍可能携带更新的活动态。
 *  活动态有自己的时间线：接收较新的状态，绝不让旧 Working 覆盖已中断。 */
function activityFollows(current, incoming) {
  if (!current) return true;
  if (!incoming) return ['working', 'waiting'].includes(current.state);
  const currentAt = Date.parse(current.ts || '');
  const incomingAt = Date.parse(incoming.ts || '');
  if (Number.isFinite(currentAt) && Number.isFinite(incomingAt)) {
    return incomingAt >= currentAt;
  }
  const currentBusy = ['working', 'waiting'].includes(current.state);
  const incomingBusy = ['working', 'waiting'].includes(incoming.state);
  if (currentBusy !== incomingBusy) return currentBusy && !incomingBusy;
  return true;
}

function applyCoveredActivity(uid, agent, entry, data) {
  if (!data.activity_changed || !activityFollows(entry.activity, data.activity)) return;
  entry.activity = data.activity;
  markInterruptedTurn(entry.msgs, entry.activity);
  if (S.sel !== uid || S.agent !== agent) return;
  const box = $('#msgs');
  if (SessionContentView.kind === 'sdk') {
    if (box && !box._sdkDeferred) box._sdkPendingMessages ||= [];
  } else paintConversationDiff(box, entry, []);
}

function applyMigrationMeta(uid, agent, entry, meta) {
  if (!meta
      || meta.uid !== uid || (meta.agent_id || null) !== agent) return;
  const key = m => JSON.stringify([m.title, m.parent_title, m.sid, m.agent_type,
    m.cwd, m.model, !!m.starred, m.fork_parent_visible, m.pending_delete,
    ['agy', 'kiro'].includes(m.source) ? (m.migration_warnings || []) : null,
    m.nest_parent || null, m.group || null,
    (m.agent_items || []).map(a => [a.id, a.title, a.type])]);
  const changed = key(entry.meta) !== key(meta);
  entry.meta = meta;
  let sidebarChanged = false;
  if (!agent) {
    const listed = indexedSessions().byUid.get(uid);
    // Detail metadata is not a compact catalog projection: child_count may
    // include unloaded (even remote) sessions, and agent_items is unfiltered.
    // Keep the catalog count and the current lazy branch scope when following
    // the selected conversation, until a list response updates them.
    const rowMeta = {...meta};
    delete rowMeta.background_timers;
    delete rowMeta.background_logs;
    delete rowMeta.background_commands;
    delete rowMeta.background_task_agents;
    if (listed && Object.hasOwn(listed, 'child_count')) rowMeta.child_count = listed.child_count;
    if (S.childMode === 'hidden' && !S.lazyOpen.has(uid)) delete rowMeta.agent_items;
    // Cursor/size updates do not change membership, ordering, nesting or
    // filters; migration_warnings 同样只出现在详情里，左栏从不展示（docs/history-pages.md）。
    // Keep the indexed row object used by the resolved sidebar tree;
    // replace the array normally for every other kind of metadata change.
    if (listed && JSON.stringify(listed) !== JSON.stringify(rowMeta)) {
      const local = Object.keys({...listed, ...rowMeta}).every(field =>
        field === 'cursor' || field === 'size' || field === 'migration_warnings'
          || JSON.stringify(listed[field]) === JSON.stringify(rowMeta[field]));
      if (local) {
        const sizeChanged = listed.size !== meta.size;
        for (const field of ['cursor', 'size', 'migration_warnings']) {
          if (Object.hasOwn(rowMeta, field)) listed[field] = rowMeta[field];
          else delete listed[field];
        }
        if (sizeChanged) {
          const node = $('#side').querySelector(`.item:not(.agent)[data-uid="${CSS.escape(uid)}"]`);
          if (node?._nestRow) {
            node._signature = null;
            if (!sidebarTextSelectionProtected()) patchSidebarRow(node, node._nestRow, node._highlightKey);
          }
        }
      } else {
        S.sessions = S.sessions.map(row => row.uid === uid ? rowMeta : row);
        sidebarChanged = true;
      }
    }
  }
  // A fresh detail snapshot may already carry the parent while the catalog
  // still has the old row. Reconcile that tree independently of header changes.
  if (!agent && (changed || sidebarChanged)) renderSide();
  if (!changed) {
    // The first native message changes an assigned launch from unused to
    // populated even when its title and other header fields stay the same.
    if (S.sel === uid && !S.agent) renderSessionAction(meta);
    return;
  }
  if (S.sel !== uid || S.agent !== agent) return;
  const oldHead = $('#detail > .dhead');
  if (!oldHead) return;
  replaceSessionHead(oldHead, meta, entryTotal(entry));

}

async function applyDiff(uid, data, bytes = 0, agent = null) {
  try { return await applyDiffPacket(uid, data, bytes, agent); }
  // activity 与 CLI 画面都随数据包到达，左栏和会话头的回合状态跟着重画。
  finally {
    if (!agent) paintTurn(uid);
    if (typeof SdkView !== 'undefined' && SdkView.uid === uid && SdkView.agent === agent)
      SdkView.useHistory(cache.get(viewKey(uid, agent)));
  }
}

async function applyDiffPacket(uid, data, bytes = 0, agent = null) {
  const key = viewKey(uid, agent);
  if (migrationReadPaused(uid, agent)) return 0;
  const e = cache.get(key);
  if (!e) return 0;
  if (data.prompt_only) {
    if (!agent && Object.prototype.hasOwnProperty.call(data, 'prompt')) {
      e.prompt = data.prompt || null;
      globalThis.revealConversationForPrompt?.(uid, e.prompt);
    }
    if (S.sel === uid && !S.agent) renderConversationTail(e.activity, uid);
    return 0;
  }
  if (data.cli_only) {
    // The session's CLI state changed (input readiness, editor text, queued
    // sends) without new records (docs/cli-state.md).
    if (!agent && Object.prototype.hasOwnProperty.call(data, 'cli')) {
      const priorPhase = e.cli?.instance?.phase;
      const priorBusy = e.cli?.instance?.busy;
      const priorInput = e.cli?.input?.state;
      const activityAt = Date.parse(e.activity?.ts) / 1000;
      const readyAfterTurn = Number.isFinite(activityAt)
        && Number(e.cli?.observed_at) < activityAt + 2
        && Number(data.cli?.observed_at) >= activityAt + 2;
      e.cli = data.cli || null;
      globalThis.applyCliState?.(uid, e.cli);
      if (S.sel === uid && !S.agent && (priorPhase !== e.cli?.instance?.phase
          || priorBusy !== e.cli?.instance?.busy || priorInput !== e.cli?.input?.state
          || readyAfterTurn)) {
        renderConversationTail(e.activity, uid);
        globalThis.renderQueuedSends?.(uid);
      }
    }
    return 0;
  }
  // 正文 diff 受游标约束。SSE 与兜底拉取可能同时从同一旧游标出发；
  // 乱序包必须在修改 outbox、prompt 或乐观消息之前丢弃，否则正文没被
  // 接收，发送占位却已先清掉。
  if (!data.reset && data.start !== e.end) {
    const packetStart = Number(data.start), packetEnd = Number(data.end);
    const currentEnd = Number(e.end);
    if (Number.isFinite(packetStart) && Number.isFinite(packetEnd)
        && Number.isFinite(currentEnd)
        && packetStart < currentEnd && packetEnd <= currentEnd) {
      // SSE 与主动 fetch 从同一旧游标出发时，后到者可能是一份已被前者
      // 完整覆盖的重复正文。活动态使用独立修订，仍须接收其中较新的
      // aborted/failed；否则页面要等兜底拉取才会清掉 Working。
      applyCoveredActivity(uid, agent, e, data);
      return 0;
    }
    scheduleDiffRecovery(uid, agent);
    return 0;
  }
  if (!agent && Object.prototype.hasOwnProperty.call(data, 'prompt')) {
    e.prompt = data.prompt || null;
    globalThis.revealConversationForPrompt?.(uid, e.prompt);
  }
  if (!agent && Object.prototype.hasOwnProperty.call(data, 'cli')) {
    e.cli = data.cli || null;
    globalThis.applyCliState?.(uid, e.cli);
  }
  const questionCalls = data.reset ? new Set() : messageIndex(e.msgs).questions;
  for (const message of data.messages || []) {
    if (message.role === 'question' && message.call_id) questionCalls.add(message.call_id);
  }
  data.messages = (data.messages || []).map(m => {
    if (m.role !== 'tool_result' || !questionCalls.has(m.call_id)) return m;
    return { ...m, role: 'answer', name: m.name || 'AskUserQuestion',
      text: normalizedQuestionAnswer(m.text) };
  });
  if (data.reset) {                         // 回滚 / 重写过, 缓存作废
    markInterruptedTurn(data.messages, data.activity);
    cacheMessages(key, data, bytes);
    S.cursors.set(key, { end: data.end, head: data.version.head, anchor: data.anchor });
    if (S.sel === uid && S.agent === agent) {
      // SSE stays live during explicit window reloads and native resets.
      // Publish the new snapshot together with any suffix/activity accepted
      // while this renderer yields; the existing render path is retained.
      await renderSession(data.meta, data.messages, data.activity, {historyPageEntry: cache.get(key)});
    }
    return data.messages.length;
  }
  e.version = data.version;
  e.end = data.end;
  e.anchor = data.anchor;
  S.cursors.set(key, { end: data.end, head: data.version.head, anchor: data.anchor });
  e.bytes += bytes;
  applyMigrationMeta(uid, agent, e, data.meta);
  if (data.activity_changed) {
    e.activity = data.activity;
    // turn_aborted 可能单独成为一个无正文的 SSE 包，也可能与末批正文一起
    // 到达；两边都补标，不能依赖恰好落在同一次 JSONL 增量读取中。
    markInterruptedTurn(e.msgs, e.activity);
    markInterruptedTurn(data.messages, e.activity);
  }
  else if (e.activity?.state === 'waiting' && data.messages.some(
      m => m.role === 'tool_result' || m.role === 'answer')) {
    // 问题和回答可能分属两次增量读取，第二次已没有 call_id 映射。
    const answerAt = data.messages.findIndex(m => m.role === 'tool_result');
    data.messages = data.messages.map((m, i) => i === answerAt && m.role === 'tool_result'
      ? { ...m, role: 'answer', text: normalizedQuestionAnswer(m.text) } : m);
    e.activity = { role: 'status', state: 'working', text: 'working', ts: new Date().toISOString() };
  }
  if (!data.messages.length) {
    if (S.sel === uid && S.agent === agent) {
      const box = $('#msgs');
      if (SessionContentView.kind === 'sdk') {
        if (box && !box._sdkDeferred) box._sdkPendingMessages ||= [];
      } else paintConversationDiff(box, e, []);
    }
    return 0;
  }
  e.total = entryTotal(e) + messageCount(data.messages);
  for (const message of data.messages) e.msgs.push(message);
  const incoming = incomingCount(data.messages);
  const detailVisible = S.sel === uid && S.agent === agent
    && (!MOBILE.matches || document.body.classList.contains('mobile-detail'));
  if (incoming && !detailVisible) addUnread(uid, agent, incoming);
  if (S.sel !== uid || S.agent !== agent) return data.messages.length;
  const box = $('#msgs');
  if (!box) return data.messages.length;
  if (SessionContentView.kind === 'sdk') {
    if (!box._sdkDeferred) {
      const pending = box._sdkPendingMessages ||= [];
      for (const message of data.messages) pending.push(message);
    }
  } else paintConversationDiff(box, e, data.messages);
  const c = $('#mcount-total');
  const total = entryTotal(e);
  if (c) c.textContent = `${total} 条消息`;
  const mc = $('.mobile-msg-count');
  if (mc) {
    mc.textContent = total;
    mc.setAttribute('aria-label', `${total} 条消息`);
  }
  return data.messages.length;
}

function paintConversationDiff(box, entry, messages) {
  // Limit tail cleanup to the ordinary pane when an SDK is being closed.
  box?.querySelector('#activity')?.remove();
  box?.querySelector('#queued-sends')?.remove();
  if (messages.length) {
    const built = appendMessages(box, messages, null, {openTail: entry.activity?.state === 'working'});
    if (!sealTurnTail(box, entry)) {
      built.forEach(markMatches);
      if (S.term) updateMatchNav();
    }
  } else if (box && entry.activity?.state !== 'working') sealTurnTail(box, entry);
  renderConversationTail(entry.activity, entry.meta.uid);
}

/** 兜底用的主动拉取。正常情况下更新由服务端 SSE 推过来, 这里只在
 *  连接还没建起来或断了的时候补一手。 */
const syncingViews = new Map();
const syncControllers = new Map();
// Migration-only failures stop background retries for this exact view. Keep
// the last good snapshot; only a successful explicit HTTP retry clears them.
const migrationReadFailures = new Map();
const migrationReadRetries = new Map();
const migrationReadProbes = new Map();

function migrationReadPaused(uid, agent = null) {
  return migrationReadFailures.has(viewKey(uid, agent));
}

/** 瞬时失败只影响这一次请求：网络层错误、中止、408/429、5xx（501 除外）。
 *  它们走退避重试，不暂停视图、不弹横幅、不关 SSE。 */
function transientReadFailure(error) {
  if (!error) return false;
  if (['AbortError', 'TimeoutError', 'TypeError'].includes(error.name)) return true;
  const status = Number(error.status) || 0;
  return status === 408 || status === 429 || (status >= 500 && status !== 501);
}

/** 只有服务端可能已修复的失败才给“重试读取”：4xx 是请求本身不成立（不存在、
 *  超预算、格式错），重试同一读取不会有不同结果。 */
function retryableReadFailure(failure) {
  const status = Number(failure?.status) || 0;
  return !status || status >= 500;
}

// 指数退避：1.5 s 起，每次翻倍，封顶 15 s；成功后归零。
const RETRY_BASE_MS = 1500;
const RETRY_MAX_MS = 15000;
const retryDelay = attempt => Math.min(RETRY_MAX_MS, RETRY_BASE_MS * 2 ** Math.max(0, attempt));

function renderMigrationReadFailure(uid, agent = null) {
  if (S.sel !== uid || S.agent !== agent) return;
  const detail = $('#detail');
  if (!detail) return;
  $('#migration-read-error')?.remove();
  const failure = migrationReadFailures.get(viewKey(uid, agent));
  if (!failure) { delete detail.dataset.migrationStale; return; }
  detail.dataset.migrationStale = 'true';
  // 没有快照时正文已经写了“读取失败: …”，不再重复一条横幅。
  if (!cache.has(viewKey(uid, agent))) return;
  const notice = document.createElement('div');
  notice.id = 'migration-read-error';
  notice.setAttribute('role', 'alert');
  notice.style.cssText = 'padding:8px 12px;flex:none;border-bottom:1px solid var(--border);font-size:13px';
  const text = document.createElement('span');
  text.textContent = '同步已暂停；当前保留的是先前快照，不代表最新历史。'
    + failure.message + (failure.status ? `（HTTP ${failure.status}）` : '') + ' ';
  const parts = [text];
  if (retryableReadFailure(failure)) {
    const retry = document.createElement('button');
    retry.type = 'button'; retry.className = 'btn';
    retry.textContent = failure.retrying ? '正在重试…' : '重试读取';
    retry.disabled = !!failure.retrying;
    retry.onclick = () => { void retryMigrationRead(uid, agent); };
    parts.push(retry);
  }
  notice.append(...parts);
  const heading = detail.querySelector(':scope > .dhead');
  if (heading) heading.after(notice); else detail.prepend(notice);
}

/** 不可恢复失败的登记：暂停该视图的后台读取与 SSE，保留先前快照。 */
function reportMigrationReadFailure(uid, agent, error) {
  const failure = {message: String(error?.message || error?.error || '无法确认最新历史，请重试。'),
    status: Number(error?.status) || 0, code: String(error?.code || '')};
  migrationReadFailures.set(viewKey(uid, agent), failure);
  if (S.sel === uid && S.agent === agent && _esUid === uid) closeWatch();
  renderMigrationReadFailure(uid, agent);
  return failure;
}

/** 请求失败的分流：瞬时失败不登记（返回 null，由调用方按退避重试），
 *  其余交给 reportMigrationReadFailure。 */
function reportReadFailure(uid, agent, error) {
  if (transientReadFailure(error)) return null;
  return reportMigrationReadFailure(uid, agent, error);
}

async function retryMigrationRead(uid, agent = null) {
  const key = viewKey(uid, agent);
  if (migrationReadRetries.has(key)) return migrationReadRetries.get(key);
  const task = (async () => {
    // Let an already-started request finish before authorizing fresh state.
    await Promise.allSettled([syncingViews.get(key), migrationReadProbes.get(key)].filter(Boolean));
    const failure = migrationReadFailures.get(key);
    if (!failure) return false;
    failure.retrying = true;
    renderMigrationReadFailure(uid, agent);
    const ac = new AbortController();
    const timer = setTimeout(() => ac.abort(), SYNC_STALL_MS);
    try {
      const {data, bytes} = await fetchMessages(uid, {agent, windowed: true, signal: ac.signal});
      if (!data?.meta || !data.version || !Array.isArray(data.messages)
          || !Number.isFinite(data.end)) throw new Error('服务端返回了无效的会话快照');
      cachePut(key, {meta: data.meta, msgs: data.messages, presentation: data.presentation, version: data.version,
        end: data.end, anchor: data.anchor, activity: data.activity, bytes,
        prompt: data.prompt || null, cli: data.cli ?? null, total: data.message_total, partial: data.partial || null});
      S.cursors.set(key, {end: data.end, head: data.version.head, anchor: data.anchor});
      migrationReadFailures.delete(key);
      if (S.sel === uid && S.agent === agent) {
        await renderSession(data.meta, data.messages, data.activity, {startWatch: false});
        renderMigrationReadFailure(uid, agent);
        if (S.sel === uid && S.agent === agent) watchSession(uid, agent);
      }
      return true;
    } catch (error) {
      reportMigrationReadFailure(uid, agent, error);
      return false;
    } finally { clearTimeout(timer); }
  })().finally(() => {
    if (migrationReadRetries.get(key) === task) migrationReadRetries.delete(key);
  });
  migrationReadRetries.set(key, task);
  return task;
}

/** 服务端明确的 migration-error 事件：不可恢复时暂停并保留快照。
 *  原生文件并发增长等情况也会以 migration-error 携带 503；它仍是瞬时失败，
 *  留给随后到来的 es.onerror 按退避策略重开。 */
function pauseMigrationWatch(es, uid, agent, error = null) {
  if (_es !== es
      || _esUid !== uid || S.sel !== uid || S.agent !== agent) return false;
  if (!error) return false;
  if (transientReadFailure(error)) return false;
  reportMigrationReadFailure(uid, agent, error);
  return true;
}

/** EventSource 藏起了 HTTP 拒绝的正文。流从未打开就失败时，用一次增量读取
 *  探明原因：不可恢复（501 等）就暂停并给出理由；瞬时失败或读取成功则说明
 *  只是流本身没建起来，交回退避重连。探测不改快照、不重开流。 */
function probeWatchRejection(uid, agent) {
  const key = viewKey(uid, agent);
  const current = migrationReadProbes.get(key);
  if (current) return current;
  const task = (async () => {
    const ac = new AbortController();
    const timer = setTimeout(() => ac.abort(), SYNC_STALL_MS);
    try {
      const entry = cache.get(key);
      await fetchMessages(uid, {agent, start: entry?.end, head: entry?.version?.head,
        anchor: entry?.anchor, signal: ac.signal});
      return false;
    } catch (reason) {
      return !!reportReadFailure(uid, agent, reason);
    } finally { clearTimeout(timer); }
  })().finally(() => {
    if (migrationReadProbes.get(key) === task) migrationReadProbes.delete(key);
  });
  migrationReadProbes.set(key, task);
  return task;
}

function syncSession(uid, agent = S.agent) {
  const key = viewKey(uid, agent);
  if (migrationReadPaused(uid, agent)) return Promise.resolve(0);
  const e = cache.get(key);
  if (!e) return Promise.resolve(0);
  const current = syncingViews.get(key);
  if (current) return current;
  const task = (async () => {
    const ac = new AbortController();
    syncControllers.set(key, ac);
    let stallTimer = null;
    const keepAlive = () => {
      clearTimeout(stallTimer);
      stallTimer = setTimeout(() => ac.abort(), SYNC_STALL_MS);
    };
    try {
      keepAlive();
      const { data, bytes } = await fetchMessages(uid, {
        agent, start: e.end, head: e.version.head, anchor: e.anchor,
        windowed: !!e.partial || (typeof SdkView !== 'undefined'
          && SdkView.uid === uid && SdkView.agent === agent),
        signal: ac.signal, onActivity: keepAlive });
      return await applyDiff(uid, data, bytes, agent);
    } catch (error) {
      // A silent connection can strand SSE as well as history. Replace the
      // subscriptions before waiting for another history poll.
      if (error.name === 'TimeoutError' && S.sel === uid && S.agent === agent && !document.hidden) {
        void recoverNetworkConnection();
      }
      // 瞬时失败不登记：tickSync 会按自适应间隔再来，SSE 也照常重连。
      reportReadFailure(uid, agent, error);
      return 0;
    } finally {
      clearTimeout(stallTimer);
      if (syncControllers.get(key) === ac) syncControllers.delete(key);
    }
  })().finally(() => {
    if (syncingViews.get(key) === task) syncingViews.delete(key);
  });
  syncingViews.set(key, task);
  return task;
}

// ---- 服务端推送 ----
// 服务端盯着会话文件, 一变就把 diff 推过来, 不用客户端反复问。
let _es = null, _esUid = null, _esRetry = null;
let _esRetryAttempt = 0;   // 连续未成功打开的次数，决定重连退避
const diffRecoveries = new Map();

/** 游标冲突或队列先于正文确认时，从当前已接受游标重新取一次并重建 watch。 */
function scheduleDiffRecovery(uid, agent = null) {
  const key = viewKey(uid, agent);
  if (diffRecoveries.has(key)) return;
  const timer = setTimeout(async () => {
    try {
      // 若冲突发生时已有主动拉取在途，先等旧请求收尾，再保证至少发出
      // 一次基于最新本地游标的新请求。
      const inFlight = syncingViews.get(key);
      if (inFlight) await inFlight;
      if (!cache.has(key)) return;
      await syncSession(uid, agent);
      if (S.sel === uid && S.agent === agent) watchSession(uid, agent);
    } finally {
      if (diffRecoveries.get(key) === timer) diffRecoveries.delete(key);
    }
  }, 0);
  diffRecoveries.set(key, timer);
}

function watchSession(uid, agent = S.agent) {
  closeWatch();
  // SDK streams already carry live output. Keep the existing incremental
  // polling for persisted history without a third long-lived HTTP/1 connection.
  const e = cache.get(viewKey(uid, agent));
  // watch 从当前缓存游标开始，建立过程中不需要 tickSync 立刻再发一条相同
  // 增量请求；SDK 视图虽然不建第三条 watch SSE，刚读完窗口后同样从此刻计时。
  if (e && S.sel === uid && S.agent === agent) S.lastSync = Date.now();
  if (typeof SdkView !== 'undefined' && SdkView.pane
      && SdkView.uid === uid && SdkView.agent === agent) return;
  if (SessionDockNetwork.paused) return;
  if (migrationReadPaused(uid, agent)) { renderMigrationReadFailure(uid, agent); return; }
  if (!e || !window.EventSource) return;
  const connectionId = requestId();
  const p = new URLSearchParams({ uid, start: e.end, head: e.version.head,
    anchor: e.anchor || '', page: AUDIT_PAGE_ID, connection: connectionId });
  if (agent) p.set('agent', agent);
  const es = new EventSource(appUrl('api/watch?' + p));
  _es = es;
  _esUid = uid;
  es.__sessiondockConnectionId = connectionId;
  let received = 0;
  browserAuditEvent('sse.connecting', {start: e.end, agent: agent || ''}, {uid, connectionId});
  let opened = false;
  es.onopen = () => {
    opened = true;
    if (_es === es) _esRetryAttempt = 0;
    browserAuditEvent('sse.opened', {ready_state: es.readyState}, {uid, connectionId});
  };
  es.addEventListener('migration-error', event => {
    let reason;
    try { reason = JSON.parse(event.data); }
    catch { reason = {error: '实时同步返回了无效的错误信息，请重试。'}; }
    pauseMigrationWatch(es, uid, agent, reason);
  });
  es.onmessage = ev => {
    // close() 后浏览器仍可能派发已经排队的旧事件，不能让旧 watch 改新视图。
    if (_es !== es || _esUid !== uid || S.agent !== agent) return;
    let data;
    try { data = JSON.parse(ev.data); }
    catch (error) {
      browserAuditEvent('sse.parse_failed', {error: String(error), bytes: ev.data.length},
        {uid, connectionId, severity: 'error'});
      return;
    }
    received++;
    const packetId = data._audit?.packet_id || `${connectionId}:client-${received}`;
    browserAuditEvent('sse.received', {
      packet_id: packetId, kind: data._audit?.kind || '', bytes: ev.data.length,
      reset: !!data.reset, start: data.start, end: data.end,
      messages: data.messages?.length || 0, outbox: data.outbox?.length || 0,
    }, {uid, traceId: packetId, connectionId});
    Promise.resolve(applyDiff(uid, data, 0, agent)).then(applied => {
      browserAuditEvent('sse.applied', {
        packet_id: packetId, applied_messages: applied,
        cache_end: cache.get(viewKey(uid, agent))?.end,
      }, {uid, traceId: packetId, connectionId});
      scheduleBrowserSnapshot('sse-applied');
    }).catch(error => browserAuditEvent('sse.apply_failed', {
      packet_id: packetId, error: String(error?.stack || error),
    }, {uid, traceId: packetId, connectionId, severity: 'error'}));
  };
  es.onerror = () => {
    // EventSource 自带的重连会沿用旧 URL(旧偏移), 所以自己关掉重开, 带上新偏移
    es.close();
    browserAuditEvent('sse.error', {ready_state: es.readyState, received, opened},
      {uid, connectionId, severity: 'warning'});
    if (_es !== es) return;
    _es = null;
    clearTimeout(_esRetry);
    // 断网、代理断开、服务重启、503 都是瞬时的——按 1.5 s 起的指数退避
    // 重开（封顶 15 s），不暂停视图。流从未打开过时先探一次 HTTP 原因，
    // 只有探到不可恢复的失败（如 501）才暂停。
    const attempt = opened ? 0 : _esRetryAttempt++;
    const delay = retryDelay(attempt);
    const reopen = () => {
      if (S.sel !== uid || S.agent !== agent || _es || migrationReadPaused(uid, agent)) return;
      watchSession(uid, agent);
    };
    const schedule = () => { clearTimeout(_esRetry); _esRetry = setTimeout(reopen, delay); };
    if (opened) schedule();
    else probeWatchRejection(uid, agent).then(paused => { if (!paused) schedule(); });
  };
}

function closeWatch() {
  clearTimeout(_esRetry);
  if (_es) {
    browserAuditEvent('sse.closed_by_page', {ready_state: _es.readyState},
      {uid: _esUid, connectionId: _es.__sessiondockConnectionId || ''});
    _es.close(); _es = null; _esUid = null;
  }
}

function unreadCount(uid, agent = null) {
  const value = S.unread.get(viewKey(uid, agent));
  return Math.max(0, (typeof value === 'number' ? value : +value?.count) || 0);
}

function saveUnread() {
  store.set('unread', [...S.unread].filter(([, row]) => (+row?.count || +row || 0) > 0));
}

function sessionFrozen(uid, liveIndex = null) {
  if (!uid) return false;
  if (liveIndex) return liveIndex.frozenUids.has(uid);
  return typeof T !== 'undefined' && (T.list || []).some(row => !row.stale
    && row.frozen === true && (row.uid === uid || row.current_uid === uid || `tmux:${row.name}` === uid));
}

const unconfirmedLiveLabel = '运行状态暂不可用 · 上次确认运行中';

function paintStatusMarker(badge, frozen, count = 0, attention = '', unconfirmed = false) {
  const question = !frozen && attention === 'question';
  badge.classList.toggle('frozen', frozen);
  badge.classList.toggle('live-unconfirmed', !!unconfirmed);
  badge.classList.toggle('input-attention', !frozen && !!attention);
  badge.classList.toggle('input-question', question);
  const marker = `${frozen}:${count}:${attention}`;
  if (badge.dataset.marker === marker) return;
  badge.dataset.marker = marker;
  const text = count > 99 ? '99+' : (count || '');
  if (frozen) badge.innerHTML = uiIcon('pause');
  else badge.textContent = question ? '?' : text;
}

function sessionInputAttention(uid) {
  if (!uid || (typeof sessionComposerEnded === 'function' && sessionComposerEnded(uid))) return '';
  const draft = typeof composerDrafts !== 'undefined'
    ? composerDrafts.get(composerDraftOwner(uid)) : null;
  const cli = cache.get(uid)?.cli;
  const current = typeof composerDrafts !== 'undefined'
    && composerDraftOwner(uid) === composerDraftOwner(composerUid);
  const input = current ? draft?.inputStatus || cli?.input : cli?.input;
  // Normal startup/screen synchronization/paste is not a request for help.
  if (input?.state === 'starting' || ['input_check_pending', 'cli_starting',
      'cli_catching_up', 'cli_pasting'].includes(input?.code)) return '';
  const turn = sessionTurn(uid);
  if (input?.code === 'cli_question' || turn === 'waiting') return 'question';
  return '';
}
const inputAttentionLabel = attention => attention === 'question' ? ' · 等待回答' : '';

const pendingRowRunning = row => !!row && !row.stale && pendingPhase(row) === 'running';

// Display evidence is independent of a fleet poll: an exact managed CLI
// observation or an attached SDK snapshot may arrive while that poll is stale.
function sessionLiveStatus(uid, liveIndex = null) {
  const draft = typeof composerDrafts !== 'undefined'
    ? composerDrafts.get(composerDraftOwner(uid)) : null;
  const initClaude = liveIndex ? liveIndex.initClaudeUids.has(uid)
    : (typeof T !== 'undefined' && T.list?.some(row => row.uid === uid && row.initializes_claude && !row.stale));
  const tmux = S.liveTmux.has(uid) || initClaude
    || (draft?.cli?.instance?.running === true && typeof takenOver === 'function' && !!takenOver(uid));
  const sdk = S.liveSdk.has(uid) || (typeof SdkView !== 'undefined'
    && SdkView.uid === uid && !SdkView.agent && SdkView.connected === true);
  const retained = S.retainedSdk.has(uid);
  return {live: S.live.has(uid) || tmux || sdk, tmux, sdk, retained, children: S.liveSdkChildren.has(uid)};
}

/** 角标颜色只说现在：绿 = 在跑，蓝 = 由受管终端或 SDK 连接承载，灰 = 已停止。
 *  颜色不随计数固化——以前把计数时的 tmux 态存进 localStorage，会话退出后角标还是蓝的。 */
function paintItemStatus(node, liveIndex = null) {
  if (!node) return;
  const badge = node.querySelector(':scope > .ico > .item-status');
  if (!badge) return;
  const uid = node.dataset.uid;
  const count = unreadCount(uid);
  // 临时会话没有 live 集合里的 uid，跑没跑以行上已算好的 live 类为准；已结束的行不亮点。
  const isPending = !!node.dataset.tmuxName;
  const pending = isPending && node.classList.contains('live');
  const status = sessionLiveStatus(uid, liveIndex);
  const active = isPending ? pending : status.live || status.children;
  const unconfirmed = !isPending && !active && S.lastKnownLive.get(uid);
  const retained = !active && status.retained;
  const tmux = isPending ? pending : status.tmux || unconfirmed === 'tmux';
  const frozen = sessionFrozen(uid, liveIndex);
  const attention = !frozen && active ? sessionInputAttention(uid) : '';
  paintStatusMarker(badge, frozen, count, attention, unconfirmed);
  badge.classList.toggle('visible', frozen || active || retained || !!unconfirmed || count > 0);
  badge.classList.toggle('counted', count > 0);
  badge.classList.toggle('tmux', tmux);
  badge.classList.toggle('sdk', status.sdk || status.children || unconfirmed === 'sdk');
  badge.classList.toggle('idle', !active && !unconfirmed);
  const turn = !active || frozen || pending ? '' : sessionTurn(uid);
  badge.classList.toggle('turn-working', turn === 'working' && !attention);
  badge.classList.toggle('turn-waiting', turn === 'waiting');
  const running = (status.children && !status.sdk ? '原生子代理仍在运行' : S.liveExternalSdk.has(uid) ? '外部 ACP 会话运行中' : status.sdk ? '受管 SDK 会话运行中' : tmux ? '受管会话运行中' : '会话运行中')
    + turnLabel(turn, uid) + (attention && turn !== 'waiting' ? inputAttentionLabel(attention) : '');
  const label = frozen ? '会话已暂停' : retained ? '已停止，等待原生卸载' : active ? running
    : unconfirmed ? unconfirmedLiveLabel : '会话已退出';
  badge.title = badge.ariaLabel = count ? `${count} 条新内容，${label}` : label;
}

function sessionBackgroundWorking(uid, includeActivity = true) {
  if (!uid || !S.live.has(uid)) return false;
  const row = indexedSessions().byUid.get(uid);
  return (includeActivity && S.liveWorking.has(uid)) || row?.background > 0
    || (row?.agent_items || []).some(item => agentRunning(uid, item));
}

function attachedNativeSdkTurn(uid) {
  const view = NativeSdkView;
  if (!uid || uid.startsWith('codex:') || view.uid !== uid || view.agent || !view.connected || !view.raw)
    return '';
  if (view.raw.requests?.length)
    return view.raw.requests.some(request => request.type === 'approval') ? 'approval' : 'waiting';
  if (view.raw.running) return 'working';
  if (view.raw.background_commands?.length
      || (uid.startsWith('droid:') && sessionBackgroundWorking(uid, !Array.isArray(view.raw.background_commands))))
    return 'background';
  return 'idle';
}

/** 回合状态只在进程还在跑时区分：working = 正在轮转，waiting = 等你回答，idle = 停在输入框。
 *  正在看的会话用最新的对话 activity 和 CLI 画面（cli.instance.busy，docs/cli-state.md），
 *  其他行用列表的 turn（docs/read-model.md）。缺字段的旧节点返回空串，只显示运行点。 */
function sessionTurn(uid) {
  const nativeTurn = attachedNativeSdkTurn(uid);
  if (nativeTurn) return {background: 'working', approval: 'waiting'}[nativeTurn] || nativeTurn;
  if (!uid || !S.live.has(uid)) return '';
  const entry = S.sel === uid ? cache.get(viewKey(uid)) : null;
  const row = indexedSessions().byUid.get(uid);
  // 列表 turn 与左栏同一规则；对话 activity 只补上更早到达的"等待回答"。
  let state = entry?.activity?.state === 'waiting' ? 'waiting' : row?.turn || '';
  const busy = entry?.cli?.instance?.busy;
  if (state !== 'waiting' && typeof busy === 'boolean') state = busy ? 'working' : 'idle';
  // 主回合结束但后台子代理或后台任务（Monitor、后台命令）还在跑：会话在等它们，仍算轮转中。
  if (state !== 'waiting' && sessionBackgroundWorking(uid)) state = 'working';
  return ['working', 'waiting'].includes(state) ? state : (state ? 'idle' : '');
}
function turnLabel(turn, uid) {
  const nativeTurn = attachedNativeSdkTurn(uid);
  if (turn === 'working' && nativeTurn === 'background') return ' · 后台运行';
  if (turn === 'waiting' && nativeTurn === 'approval') return ' · 等待批准';
  if (NativeSdkView.uid === uid && !NativeSdkView.agent && NativeSdkView.connected && NativeSdkView.running
      && uid.startsWith('agy:') && NativeSdkView.raw?.foreground_idle && !NativeSdkView.raw?.error)
    return ' · 前台就绪，等待回执';
  if (turn === 'working' && CodexSdkView.uid === uid && !CodexSdkView.agent && CodexSdkView.connected
      && !CodexSdkView.turn && !CodexSdkView.summary?.capacity_retry && sessionBackgroundWorking(uid))
    return ' · 后台运行';
  return ({working: ' · 正在处理', waiting: ' · 等待回答', idle: ' · 空闲'})[turn] || '';
}

function paintTurn(uid) {
  paintItemStatus(document.querySelector(`.item[data-uid="${CSS.escape(uid)}"]`));
  if (uid === S.sel) paintHeaderTurn();
}

function observedAgentItem(uid, agent, fallbackItems) {
  const items = indexedSessions().byUid.get(uid)?.agent_items || fallbackItems || [];
  return items.find(item => item.id === agent);
}

function agentSdkActive(uid, agent) {
  return S.liveSdk.has(`${uid}:${agent}`)
    || (SdkView.uid === uid && SdkView.agent === agent && SdkView.connected === true);
}

function codexAgentLoaded(uid, agent) {
  return !!agent && S.liveSdkChildren.has(`${uid}:${agent}`);
}

function paintAgentBadge(badge, uid, agent, item, count = 0) {
  const sdk = agentSdkActive(uid, agent);
  const running = sdk || agentRunning(uid, item);
  const selectedSdk = SdkView.uid === uid && SdkView.agent === agent && SdkView.connected;
  const working = selectedSdk ? !!(sessionSourceOf(uid) === 'codex' ? SdkView.turn : SdkView.running)
    : !!item?.active && running;
  paintStatusMarker(badge, false, count);
  badge.classList.toggle('visible', running || count > 0);
  badge.classList.toggle('counted', count > 0);
  badge.classList.toggle('idle', !running && count > 0);
  badge.classList.toggle('sdk', sdk);
  badge.classList.toggle('turn-working', working);
  const status = sdk ? '子代理受管 SDK 实例已连接' : running ? '子代理运行中' : '子代理未运行';
  badge.title = badge.ariaLabel = count ? `${count} 条新内容，${status}` : running ? status : '';
}

function paintSelectedAgentStatus(uid, agent) {
  if (!agent || uid !== S.sel || agent !== S.agent) return;
  paintHeaderTurn();
  const row = sidebarRowNode(uid, agent);
  if (row) paintAgentStatus(row);
}

function paintHeaderTurn(liveIndex = null) {
  SdkUI.syncTitleRename();
  syncSessionFreezeOverlay();
  const h = $('#dlive');
  if (!h) return;
  paintTransferAvailability($('#a-clone-group'), S.sel);
  if (S.agent) {
    const item = observedAgentItem(S.sel, S.agent, cache.get(viewKey(S.sel, S.agent))?.meta.agent_items);
    paintAgentBadge(h, S.sel, S.agent, item);
    return;
  }
  paintHeaderBadge(h, S.sel, liveIndex);
}

function paintHeaderBadge(h, uid, liveIndex = null) {
  const row = document.querySelector(`.item[data-uid="${CSS.escape(uid || '')}"]`);
  const status = sessionLiveStatus(uid, liveIndex);
  const tmux = status.tmux || !!row?.classList.contains('live-tmux');
  const frozen = sessionFrozen(uid, liveIndex);
  const pending = !!row?.dataset.tmuxName && row.classList.contains('live');
  const active = status.live || status.children || pending;
  const unconfirmed = !active && S.lastKnownLive.get(uid);
  const retained = !active && status.retained;
  const attention = !frozen && active ? sessionInputAttention(uid) : '';
  paintStatusMarker(h, frozen, 0, attention, unconfirmed);
  h.classList.toggle('visible', frozen || active || retained || !!unconfirmed);
  h.classList.toggle('tmux', tmux || unconfirmed === 'tmux');
  h.classList.toggle('sdk', status.sdk || status.children || unconfirmed === 'sdk');
  h.classList.toggle('idle', retained);
  const turn = !active || frozen || pending ? '' : sessionTurn(uid);
  h.classList.toggle('turn-working', turn === 'working' && !attention);
  h.classList.toggle('turn-waiting', turn === 'waiting');
  const running = status.children && !status.sdk ? '原生子代理仍在运行'
    : S.liveExternalSdk.has(uid) ? '外部 ACP 会话运行中'
    : status.sdk ? '运行于受管 SDK' : tmux ? '运行于受管终端' : '运行中';
  h.title = h.ariaLabel = frozen ? '会话已暂停' : retained ? '已停止，等待原生卸载'
    : !SessionDockCapabilities.allows('live') ? '运行状态未知，尚未实现进程探测'
    : active ? running + turnLabel(turn, uid) + (attention && turn !== 'waiting' ? inputAttentionLabel(attention) : '')
    : unconfirmed ? unconfirmedLiveLabel : '会话已退出';
}

function addUnread(uid, agent, count) {
  if (!uid || count <= 0) return;
  setUnread(uid, agent, unreadCount(uid, agent) + count);
}

function clearUnread(uid, agent = null) {
  setUnread(uid, agent, 0);
}

function setUnread(uid, agent, count) {
  if (!uid) return;
  const key = viewKey(uid, agent);
  if (count > 0) S.unread.set(key, {count});
  else if (!S.unread.delete(key)) return;
  saveUnread();
  const row = sidebarRowNode(uid, agent);
  if (row) (agent ? paintAgentStatus : paintItemStatus)(row);
}

/** 兜底轮询: SSE 连着的时候只是很慢地对一下账, 断了才回到自适应的快节奏。 */
function tickSync() {
  if (SessionDockNetwork.paused) return;
  if (!S.sel || document.hidden) return;
  if (migrationReadPaused(S.sel, S.agent)) return;
  refreshBackgroundTasks();
  const pushing = _es && _esUid === S.sel && _es.readyState === 1;
  const gap = pushing ? BACKUP_MS : (S.live.has(S.sel) ? S.syncGap : SYNC_MS);
  if (Date.now() - (S.lastSync || 0) < gap) return;
  S.lastSync = Date.now();
  const uid = S.sel;
  const agent = S.agent;
  syncSession(uid, agent).then(n => {
    if (uid !== S.sel || agent !== S.agent || pushing) return;
    S.syncGap = n ? FAST_MIN : Math.min(FAST_MAX, Math.round(S.syncGap * 1.5));
  });
}

setInterval(tickSync, TICK_MS);

// ---- 活跃会话 ----
function observationHeaders(token) {
  return token ? {'X-SessionDock-Observation': token} : undefined;
}
async function refreshLive(force = false, onlineOnly = false, observation) {
  if (!SessionDockCapabilities.allows('live')) return;
  const controller = new AbortController();
  const timeout = setTimeout(() => controller.abort(), 12000);
  let d;
  try {
    const query = new URLSearchParams();
    if (force) query.set('force', '1');
    if (HUB_MODE && onlineOnly) query.set('online_only', '1');
    const response = await fetch(appUrl('api/live' + (query.size ? '?' + query : '')), {signal:controller.signal, headers:observationHeaders(observation)});
    if (!response.ok) throw new Error(`HTTP ${response.status}`);
    d = await response.json();
  } finally { clearTimeout(timeout); }
  if (!Array.isArray(d.uids)) throw new Error('运行状态格式错误');
  applyNodeState(d, 'live');
  const nextChildren = new Set(d.sdk_child_uids || []);
  const nextRetained = new Set(d.retained_sdk_uids || []);
  const next = new Set(d.uids);
  const nextTmux = new Set((d.tmux_uids || []).filter(u => next.has(u)));
  const nextSdk = new Set((d.sdk_uids || []).filter(u => next.has(u)));
  const nextExternalSdk = new Set((d.external_sdk_uids || []).filter(u => next.has(u)));
  const nextWorking = new Set((d.working_uids || []).filter(u => next.has(u)));
  // Work another machine runs for a session, named by native node/source/sid.
  const remoteKey = (node, source, sid) => JSON.stringify([node || '', source, String(sid)]);
  const remote = new Set((Array.isArray(d.remote_working) ? d.remote_working : [])
    .map(r => remoteKey(r.node_id, r.source, r.sid)));
  if (remote.size) for (const s of S.sessions || []) {
    if (next.has(s.uid) && remote.has(remoteKey(s.node_id, s.source, s.sid))) nextWorking.add(s.uid);
  }
  const nextStarted = new Map(Object.entries(d.started_at || {}).map(([u, t]) => [u, +t]));
  const lastKnownLive = new Map();
  if (HUB_MODE) {
    // Errors may coexist with fresh answers for other nodes. Keep the failed
    // nodes' last markers separately from the live sets used by run controls.
    const missing = new Set((d.errors || []).map(error => error.node_id));
    // Expansion requests can omit offline nodes without an error entry.
    if (onlineOnly) for (const node of d.nodes || []) {
      if (node.online === false) missing.add(node.id);
    }
    if (missing.size) {
      for (const uid of new Set([...S.lastKnownLive.keys(), ...S.live, ...S.liveSdkChildren])) {
        if (!missing.has(nodeOf(uid)) || next.has(uid) || nextChildren.has(uid)) continue;
        const marker = S.liveSdk.has(uid) || S.liveSdkChildren.has(uid) ? 'sdk'
          : S.liveTmux.has(uid) ? 'tmux' : S.lastKnownLive.get(uid) || 'direct';
        lastKnownLive.set(uid, marker);
      }
    }
  }
  const setChanged = (a, b) => a.size !== b.size || [...a].some(u => !b.has(u));
  const mapChanged = (a, b) => a.size !== b.size
    || [...a].some(([u, t]) => b.get(u) !== t);
  const changed = setChanged(nextChildren, S.liveSdkChildren) || setChanged(nextRetained, S.retainedSdk) || setChanged(next, S.live) || setChanged(nextTmux, S.liveTmux)
    || setChanged(nextSdk, S.liveSdk)
    || setChanged(nextExternalSdk, S.liveExternalSdk)
    || setChanged(nextWorking, S.liveWorking)
    || mapChanged(lastKnownLive, S.lastKnownLive)
    || mapChanged(nextStarted, S.liveStarted);
  S.lastKnownLive = lastKnownLive;
  S.liveSdkChildren = nextChildren;
  S.retainedSdk = nextRetained;
  S.live = next;
  S.liveTmux = nextTmux;
  S.liveSdk = nextSdk;
  S.liveExternalSdk = nextExternalSdk;
  S.liveWorking = nextWorking;
  S.liveStarted = nextStarted;
  SdkView.syncRunning();
  trimCache();
  if (changed) {
    paintLive();
  }
  return d;
}

let livePollRequest = null;
function pollLive(force = false) {
  if (SessionDockNetwork.paused) return Promise.resolve();
  if (!SessionDockCapabilities.allows('live')) return Promise.resolve();
  if (document.hidden) return Promise.resolve();
  if (livePollRequest) {
    // Timer ticks share the current cycle; explicit refreshes still get a
    // fresh snapshot after it, and awaiters never observe a half-finished poll.
    return force ? livePollRequest.then(() => pollLive(true)) : livePollRequest;
  }
  livePollRequest = runLivePoll(force).finally(() => { livePollRequest = null; });
  return livePollRequest;
}

async function runLivePoll(force) {
  try {
    await refreshLive(force);
    if (typeof loadTermList === 'function') {   // tmux 会话可能在外部被结束
      // 首屏：term.js 自己已经发出了列表请求，复用它；列表从"未加载"变为有内容
      // 不算变化，否则每次打开页面都会多一轮强制 live 刷新。刚返回不到 1 秒的
      // 列表也不重拉（首屏 live 与 term.js 的初始请求前后脚到达）；显式强刷除外。
      const first = !T.listLoaded;
      const before = (T.list || []).map(x => x.name).join();
      const fresh = !force && T.listLoadedAt && performance.now() - T.listLoadedAt < 1000;
      if (first && T.listRequest) await T.listRequest;
      else if (!fresh) await loadTermList();
      if (!first && (T.list || []).map(x => x.name).join() !== before) {
        await refreshLive(true);                // 绕过 3 秒缓存，绿点立即跟着 tmux 消失
        renderTakeoverBtn();
        if (T.name && !T.list.some(x => x.name === T.name)) closeTermPane();
      }
      return !T.listError;
    }
    return true;
  } catch { return false; }
}

function liveTermIndex() {
  const pendingRunningNames = new Set(), frozenUids = new Set(), initClaudeUids = new Set();
  if (typeof T !== 'undefined') {
    for (const row of T.list || []) {
      if (pendingRowRunning(row)) pendingRunningNames.add(row.name);
      if (!row.stale) {
        if (row.frozen === true) {
          if (row.uid) frozenUids.add(row.uid);
          if (row.current_uid) frozenUids.add(row.current_uid);
          frozenUids.add(`tmux:${row.name}`);
        }
        if (row.initializes_claude) initClaudeUids.add(row.uid);
      }
    }
    for (const row of T.pending || []) {
      if (pendingRowRunning(row)) pendingRunningNames.add(row.name);
    }
  }
  return {pendingRunningNames, frozenUids, initClaudeUids};
}

/** 只改小圆点, 不重渲染整个列表 —— 否则每几秒就会打断滚动和选中。 */
function paintLive() {
  if (transferSidebarPaused()) { sidebarRenderDeferred = true; return; }
  const liveIndex = liveTermIndex();
  for (const n of document.querySelectorAll('.item.agent')) paintAgentStatus(n);
  for (const n of document.querySelectorAll('.item[data-uid]')) {
    const pendingRunning = n.dataset.tmuxName && liveIndex.pendingRunningNames.has(n.dataset.tmuxName);
    n.classList.toggle('live', n.dataset.tmuxName ? !!pendingRunning : S.live.has(n.dataset.uid));
    n.classList.toggle('live-tmux', n.dataset.tmuxName ? !!pendingRunning : S.liveTmux.has(n.dataset.uid));
    paintItemStatus(n, liveIndex);
  }
  if ($('#dlive')) paintHeaderTurn(liveIndex);
  const selected = indexedSessions().byUid.get(S.sel);
  if (selected) {
    renderSessionAction(selected);
    if (SdkView.active === CodexSdkView && CodexSdkView.connected && CodexSdkView.pane) CodexSdkView.paintStatus();
    renderComposerInputStatus();
    renderConversationTail(cache.get(viewKey(selected.uid, S.agent))?.activity, selected.uid);
  }
  paintTransferAvailability($('#a-clone-group'), S.sel);
  refreshSessionRunControls();
  paintTreeDeleteAvailability($('#a-delete-tree'), selected);
  if (menuUid) {
    const menuRow = sidebarSessions().find(row => row.uid === menuUid);
    paintItemDeleteAction(menuRow);
    paintTreeStopAvailability($('#item-menu [data-act="stop-tree"]'), menuRow);
    paintTransferAvailability($('#item-menu [data-act="clone"]'), menuUid);
    paintTreeDeleteAvailability($('#item-menu [data-act="delete-tree"]'), menuRow);
  }
  renderSessionCounts();
  renderChips();
  renderNodes();
  syncActiveOnlyList();
  if (S.picking) renderPickBar();
}

/** 活动筛选开启时，进程启停会改变列表成员；集合没变就不动 DOM。 */
function syncActiveOnlyList() {
  if (!S.activeOnly) return;
  const wanted = new Set(visible().map(s => s.uid));
  const shown = $('#side')?._sessionUids || new Set();
  if (wanted.size === shown.size && [...wanted].every(uid => shown.has(uid))) return;
  const side = $('#side'), top = side?.scrollTop || 0;
  renderSide();
  if (side) side.scrollTop = top;
}

function selectSessionScope(activeOnly) {
  if (activeOnly && !SessionDockCapabilities.allows('live')) {
    setControlUnavailable($('#livecount'), '运行状态未知，不能按活跃状态筛选。');
    return;
  }
  S.activeOnly = activeOnly;
  store.set('activeOnly', S.activeOnly);
  renderSide();
  paintLive();
}
$('#livecount').onclick = () => selectSessionScope(true);
$('#allcount').onclick = () => selectSessionScope(false);
$('#session-scope').onkeydown = e => {
  if (!['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown', 'Home', 'End'].includes(e.key)) return;
  e.preventDefault();
  const active = e.key === 'Home' ? true : e.key === 'End' ? false : !S.activeOnly;
  selectSessionScope(active);
  $(active ? '#livecount' : '#allcount').focus();
};

setInterval(() => { if (!uiEventsReady) pollLive(); }, LIVE_MS);
document.addEventListener('visibilitychange', () => {
  if (document.hidden) { closeWatch(); return; }
  pollLive();
  if (S.sel && cache.get(viewKey(S.sel, S.agent))) {
    syncSession(S.sel, S.agent).then(() => watchSession(S.sel, S.agent));
  }
});

// ---------------------------------------------------------------- 数据加载
function renderSessionCounts(sessions = null) {
  const pool = (sessions || sidebarSessions()).filter(s => !S.off.has(s.source) && nodeSelected(s) && directorySelected(s));
  const active = pool.filter(sessionScopeActive).length;
  const known = SessionDockCapabilities.allows('live');
  $('#session-active').textContent = known ? (S.catalogReady ? active : '–') : '?';
  if (!known) {
    $('#livecount').dataset.unknown = 'true';
    $('#livecount').title = '运行状态未知：Rust 后端尚未实现进程探测';
  }
  $('#session-total').textContent = S.catalogReady ? pool.length : '–';
  for (const [id, selected, label] of [
    ['#livecount', S.activeOnly, known ? (S.catalogReady ? `${active} 个活跃会话` : '活跃会话数待加载')
      : '运行状态未知，尚未实现进程探测'],
    ['#allcount', !S.activeOnly, S.catalogReady ? `${pool.length} 个总会话` : '总会话数待加载'],
  ]) {
    const button = $(id);
    button.classList.toggle('on', selected);
    button.setAttribute('aria-checked', String(selected));
    button.setAttribute('aria-label', label);
    button.tabIndex = selected ? 0 : -1;
  }
}

function showSessionCount() {
  renderSessionCounts();
  $('#stat').textContent = '';
}

const pendingUid = name => `tmux:${name}`;

// A draft saved before `session.started` existed has no start time. Pin the
// moment this page first listed it so the row does not move on every render.
const pendingDraftFirstSeen = new Map();
function pendingDraftStartedAt(uid, session) {
  const started = Number(session?.started);
  if (Number.isFinite(started) && started > 0) return started;
  if (!pendingDraftFirstSeen.has(uid)) pendingDraftFirstSeen.set(uid, Date.now() / 1000);
  return pendingDraftFirstSeen.get(uid);
}

/** SessionDock启动、但还没有对话文件的 tmux，也是一条可重新进入的临时会话。 */
function pendingTmuxSessions() {
  if (typeof T === 'undefined' || !Array.isArray(T.pending)) return [];
  const hasDrafts = typeof composerDrafts !== 'undefined' && composerDrafts.size > 0;
  if (!T.pending.length && !hasDrafts) return [];
  const pending = [...T.pending];
  // A CLI may exit before creating native history (for example after updating).
  // Keep its saved input reachable instead of removing the only recovery entry.
  if (typeof composerDrafts !== 'undefined') {
    const names = new Set(pending.map(row => row.name));
    for (const [uid, draft] of composerDrafts) {
      if (!uid.startsWith('tmux:') || !draft.session || names.has(draft.session.name)
          || (!draft.text && !draft.attachments.length && !draft.quotes.length)) continue;
      pending.push({ ...draft.session, stale: true, running: false,
        state: terminalListUncertain(uid) ? 'uncertain' : 'exited',
        started: pendingDraftStartedAt(uid, draft.session), unavailable_reason: '会话草稿已保留' });
    }
  }
  return pending.flatMap(t => {
    // A receipt whose binding the server confirmed is represented by
    // the native row it binds, exactly like a declared Claude identity.
    // A compact child catalog may omit that row. Its absence here is not
    // evidence that this confirmed launch is still waiting for history.
    const native = pendingNativeKey(t);
    if (!SOURCES[t.source] || (t.initializes_claude && T.sdkSessions.some(row => pendingNativeKey(row) === native))
        || (native && (t.binding?.state === 'confirmed'
        || indexedSessions().byNative.has(native)))) return [];
    const source = t.source;
    return [{
      node_id: t.node_id, node_name: t.node_name, stale: t.stale,
      uid: pendingUid(t.name), pending: true, name: t.name, tmuxName: t.name, source,
      record_id:t.record_id, launch_id:t.launch_id,
      instance_id:t.instance_id, running:t.running, state:t.state, unavailable_reason:t.unavailable_reason,
      native_binding:t.native_binding, binding:t.binding, final_screen:t.final_screen, grid:t.grid,
      title: t.title || `新建 ${SOURCES[source].name} 会话`,
      kind: t.kind || '', report_id: t.report_id || '', cwd: t.cwd || '(未知)',
      created: new Date(pendingDraftStartedAt(pendingUid(t.name), t) * 1000).toISOString(),
      updated: new Date(pendingDraftStartedAt(pendingUid(t.name), t) * 1000).toISOString(),
      size: 0,
    }];
  });
}

function pendingNativeKey(t) {
  const declared = t.sid || t.declared_sid || (t.binding?.state === 'confirmed' ? t.binding.sid : '');
  return declared ? JSON.stringify([t.node_id || '', t.source, String(declared)]) : '';
}

// A recorded row can hide older launch receipts in the terminal list.
// Remove those receipts as soon as native deletion is confirmed.
function forgetDeletedReceipts(rows) {
  if (typeof T === 'undefined') return;
  const keys = new Set(rows.filter(row => row.sid)
    .map(row => JSON.stringify([row.node_id || '', row.source, String(row.sid)])));
  if (keys.size) T.pending = T.pending.filter(t => !keys.has(pendingNativeKey(t)));
  const uids = new Set(rows.map(row => row.uid));
  const sdkSessions = T.sdkSessions.filter(row => !uids.has(row.uid) && !keys.has(pendingNativeKey(row)));
  if (sdkSessions.length !== T.sdkSessions.length) {
    T.sdkSessions = sdkSessions;
    void loadTermList(true);
  }
}

let sessionIndexRows = null, sessionIndex = null;
function indexedSessions() {
  if (sessionIndexRows !== S.sessions) {
    sessionIndexRows = S.sessions;
    const byUid = new Map(), byNative = new Map(), lastByNative = new Map(), forkChildren = new Map();
    const currentNative = new Set(), copies = new Set(), nativeKeyByRow = new WeakMap();
    for (const row of S.sessions) {
      byUid.set(row.uid, row);
      const key = JSON.stringify([row.node_id || '', row.source, String(row.sid)]);
      nativeKeyByRow.set(row, key);
      if (!byNative.has(key)) byNative.set(key, row);
      lastByNative.set(key, row);
      if (!row.continued_in) {
        if (currentNative.has(key)) copies.add(key);
        currentNative.add(key);
      }
      if (row.sid && row.forked_from_id) {
        const parent = JSON.stringify([row.node_id || '', row.source, String(row.forked_from_id)]);
        if (!forkChildren.has(parent)) forkChildren.set(parent, []);
        forkChildren.get(parent).push(row);
      }
    }
    sessionIndex = {byUid, byNative, lastByNative, forkChildren, copies, nativeKeyByRow};
  }
  return sessionIndex;
}
const sessionContinued = session =>
  !!(session?.continued_in && indexedSessions().byUid.has(session.continued_in));
const hiddenForkParent = session => !!session?.fork_parent && !session.fork_parent_visible;
const sessionHidden = session => !!session?.pending_delete || hiddenForkParent(session) || sessionContinued(session);
// 沿 forked_from_id 往上追整条父会话链（近的在前）。只在同来源、同机器内按
// 原生 sid 匹配；记录已不存在的一级保留占位并到此为止。
function forkAncestors(session) {
  const chain = [];
  const seen = new Set();
  let sid = String(session?.forked_from_id || '');
  while (sid && !seen.has(sid)) {
    seen.add(sid);
    const row = indexedSessions().byNative.get(JSON.stringify([session.node_id || '', session.source, sid]));
    chain.push({ sid, row: row || null });
    sid = String(row?.forked_from_id || '');
  }
  return chain;
}
// 沿 forked_from_id 往下追到最深的回退分支：Codex 双 Esc 后进程不变，新消息只写
// 进新分支的文件。同一级有多条分支时先取仍在运行的，再取最新创建的。
// 一条会话的直接子分支（同来源、同机器，forked_from_id 指向它）：仍在运行的
// 在前，其余按创建时间新的在前。
function forkChildren(session) {
  if (!session?.sid) return [];
  return [...(indexedSessions().forkChildren.get(JSON.stringify([session.node_id || '', session.source, String(session.sid)])) || [])]
    .sort((a, b) => (S.live.has(b.uid) - S.live.has(a.uid))
      || String(b.created || '').localeCompare(String(a.created || '')));
}
function rewindTarget(row, sessions = S.sessions) {
  if (!row?.rewind_sid) return null;
  const targets = sessions.filter(s => s.sid === row.rewind_sid && s.source === row.source
    && (s.node_id || '') === (row.node_id || '') && !s.agent_id);
  return targets.length === 1 ? targets[0] : null;
}
function forkLeaf(session) {
  const seen = new Set();
  let cur = session;
  while (cur && !seen.has(cur.uid)) {
    seen.add(cur.uid);
    if (cur.source === 'kiro' || cur.source === 'droid') {
      const next = rewindTarget(cur);
      if (!next) break;
      cur = next;
      continue;
    }
    const children = forkChildren(cur);
    if (!children.length) break;
    cur = children[0];
  }
  return cur;
}
function forkLeafUid(uid) {
  return forkLeaf(S.sessions.find(s => s.uid === uid))?.uid || uid;
}
let sidebarRowMutationRevision = 0;
let sidebarNativeCache = {
  sessions: null, childMode: null, openParentsKey: '', mutationRev: -1, openParents: null, rows: [],
};
function sidebarSessions() {
  const byUid = indexedSessions().byUid;
  const openParentsKey = S.childMode === 'hidden' && S.lazyOpen.size
    ? JSON.stringify(expandedSidebarParents()) : '';
  if (sidebarNativeCache.sessions !== S.sessions
      || sidebarNativeCache.childMode !== S.childMode
      || sidebarNativeCache.openParentsKey !== openParentsKey
      || sidebarNativeCache.mutationRev !== sidebarRowMutationRevision) {
    const openParents = openParentsKey ? expandedSidebarParentSet() : null;
    const rows = S.sessions.filter(s => !sessionHidden(s) && sidebarChildVisible(s, openParents));
    sidebarNativeCache = {
      sessions: S.sessions, childMode: S.childMode, openParentsKey,
      mutationRev: sidebarRowMutationRevision, openParents, rows,
    };
  }
  const openParents = sidebarNativeCache.openParents;
  const pending = pendingTmuxSessions();
  const sdk = typeof T === 'undefined' || !T.sdkSessions.length ? []
    : T.sdkSessions.filter(row => !byUid.has(row.uid) && !sessionHidden(row) && sidebarChildVisible(row, openParents));
  if (!pending.length && !sdk.length) return sidebarNativeCache.rows;
  const visiblePending = pending.length
    ? pending.filter(s => !sessionHidden(s) && sidebarChildVisible(s, openParents)) : [];
  if (!visiblePending.length && !sdk.length) return sidebarNativeCache.rows;
  return [...visiblePending, ...sdk, ...sidebarNativeCache.rows];
}
const sessionScopeActive = s => s.pending || s.sdk_pending || S.live.has(s.uid) || S.liveSdkChildren.has(s.uid);
const sessionInScope = s => !S.activeOnly || sessionScopeActive(s);

function cursorViews(sessions) {
  const rows = [];
  for (const session of sessions) {
    if (session.cursor) rows.push({uid: session.uid, agent: null, cursor: session.cursor});
    for (const item of session.agent_items || []) {
      if (item.cursor) rows.push({uid: session.uid, agent: item.id, cursor: item.cursor});
    }
  }
  return rows;
}

function cleanCursor(value) {
  return value && Number.isFinite(+value.end) && value.head
    ? {end: +value.end, head: String(value.head), anchor: String(value.anchor || '')}
    : null;
}

function seedSidebarCursors(sessions) {
  for (const row of cursorViews(sessions)) {
    const cursor = cleanCursor(row.cursor);
    if (cursor) S.cursors.set(viewKey(row.uid, row.agent), cursor);
  }
}

const sidebarSyncing = new Set(), sidebarPendingCursors = new Map();

// Background views only need unread counts, even when their old history is cached.
// Message bodies are refreshed on selection. Explicit node routes carry local UIDs.
const unreadBatches = new Map(), unreadBatchUnsupported = new Set();
function fetchUnreadSummary(uid, opts) {
  const node = nodeOf(uid);
  if (!SessionDockCapabilities.config.unread_batch || unreadBatchUnsupported.has(node))
    return Promise.resolve({data: {unsupported: true}});
  return new Promise((resolve, reject) => {
    let batch = unreadBatches.get(node);
    if (!batch) {
      batch = [];
      unreadBatches.set(node, batch);
      setTimeout(() => flushUnreadBatch(node, batch), 0);
    }
    batch.push({uid, opts, resolve, reject});
  });
}
async function flushUnreadBatch(node, batch) {
  unreadBatches.delete(node);
  const path = node ? `api/nodes/${node}/api/sessions/unread` : 'api/sessions/unread';
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), SYNC_STALL_MS);
  try {
    const response = await fetch(appUrl(path), {method: 'POST', signal: controller.signal,
      headers: {'Content-Type': 'application/json'},
      body: JSON.stringify({views: batch.map(({uid, opts}) => ({
        uid: node ? uid.replace(`:${node}~`, ':') : uid, agent: opts.agent || '',
        start: opts.start || 0, head: opts.head || '', anchor: opts.anchor || '',
      }))})});
    if ([404, 405, 501].includes(response.status)) {
      await response.arrayBuffer();
      unreadBatchUnsupported.add(node); // Old nodes during a rolling upgrade.
      for (const item of batch) item.resolve({data: {unsupported: true}});
      return;
    }
    const payload = await response.json();
    if (!response.ok || !Array.isArray(payload.results) || payload.results.length !== batch.length) {
      const error = new Error(payload.error || 'Invalid unread summary response');
      error.status = response.ok ? 502 : response.status;
      throw error;
    }
    payload.results.forEach((data, i) => {
      if (data.error) {
        const error = new Error(data.error); error.status = data.status;
        batch[i].reject(error);
      } else batch[i].resolve({data, bytes: 0});
    });
  } catch (error) {
    for (const item of batch) item.reject(error);
  } finally { clearTimeout(timer); }
}

async function syncSidebarView(row, base, latest, attempt = 0) {
  const key = viewKey(row.uid, row.agent);
  if (sidebarSyncing.has(key)) {
    sidebarPendingCursors.set(key, row.agent
      ? {uid: row.uid, agent_items: [{id: row.agent, cursor: latest}]}
      : {uid: row.uid, cursor: latest});
    return;
  }
  sidebarSyncing.add(key);
  try {
    const sameCheckpoint = () => {
      const current = cleanCursor(S.cursors.get(key));
      return current && current.end === base.end && current.head === base.head
        && current.anchor === base.anchor;
    };
    if (!sameCheckpoint()) return;
    const {data} = await fetchUnreadSummary(row.uid, {
      agent: row.agent, start: base.end, head: base.head, anchor: base.anchor,
      appendOnly: true,
    });
    // Selection or another accepted update owns the newer checkpoint. A delayed
    // summary must neither reintroduce unread badges nor rewind that checkpoint.
    if (!sameCheckpoint() || (S.sel === row.uid && S.agent === row.agent
        && (!MOBILE.matches || document.body.classList.contains('mobile-detail')))) return;
    if (data.unsupported) {
      // Old nodes cannot give an exact count without downloading history. Show
      // at least one unread item and defer the actual content until selection.
      if (!unreadCount(row.uid, row.agent)) addUnread(row.uid, row.agent, 1);
      S.cursors.set(key, latest);
      return;
    }
    if (data.reset) cache.delete(key);
    else if (data.incoming) addUnread(row.uid, row.agent, data.incoming);
    S.cursors.set(key, cleanCursor({end: data.end, head: data.version.head,
                                   anchor: data.anchor}) || latest);
  } catch (error) {
    // 列表签名可能不会再变化；瞬时失败（断网、503）按退避补三次（1.5/3/6 s），
    // 仍不影响其他会话；4xx 这类请求本身不成立的失败不重试。
    if (attempt < 3 && transientReadFailure(error)) {
      setTimeout(() => syncSidebarView(row, base, latest, attempt + 1), retryDelay(attempt));
    }
  }
  finally {
    sidebarSyncing.delete(key);
    const pending = sidebarPendingCursors.get(key);
    sidebarPendingCursors.delete(key);
    if (pending) syncSidebarUpdates([pending]);
  }
}

/** 列表发现其他会话文件增长时，只读取追加区间并累加左栏未读数。 */
function syncSidebarUpdates(sessions) {
  for (const row of cursorViews(sessions)) {
    const key = viewKey(row.uid, row.agent);
    const latest = cleanCursor(row.cursor);
    if (!latest) continue;
    const entry = cache.get(key);
    const base = cleanCursor(S.cursors.get(key)) || (entry
      ? cleanCursor({end: entry.end, head: entry.version?.head, anchor: entry.anchor})
      : null);
    if (!base) { S.cursors.set(key, latest); continue; }
    if (!S.cursors.has(key)) S.cursors.set(key, base);
    // 列表行的 cursor 只带物理部分 {end, head}；语义 anchor 只在该会话已被
    // 打开（服务端缓存有视图）时出现。两边都有 anchor 才比较它，缺失时以
    // 已有的 anchor 为准（docs/history-pages.md "列表 cursor"）。
    const anchorSame = !base.anchor || !latest.anchor || base.anchor === latest.anchor;
    if (base.end === latest.end && base.head === latest.head && anchorSame) {
      S.cursors.set(key, latest.anchor ? latest : {...latest, anchor: base.anchor});
      continue;
    }
    const detailVisible = S.sel === row.uid && S.agent === row.agent
      && (!MOBILE.matches || document.body.classList.contains('mobile-detail'));
    if (detailVisible) {                     // 当前正在看的新增内容直接视为已读
      S.cursors.set(key, latest);
      continue;
    }
    if (latest.end < base.end) {
      cache.delete(key);                      // 明确回滚，不尝试整份后台下载
      S.cursors.set(key, latest);
      continue;
    }
    void syncSidebarView(row, base, latest);
  }
}

function mergeSessionMetaEvent(entry, session) {
  if (entry.meta.agent_id || !session.renamed_at || !session.renamed_to) return false;
  const eventId = `rename:${session.sid}:${session.renamed_at}`;
  if (entry.msgs.some(m => m.event_id === eventId)) return false;
  const event = {
    role: 'command', text: `/rename ${session.renamed_to}`, ts: session.renamed_at,
    counted: false, inferred: true, event_id: eventId,
  };
  const at = entry.msgs.findIndex(m => m.ts && m.ts > event.ts);
  entry.msgs.splice(at < 0 ? entry.msgs.length : at, 0, event);
  messageIndexes.delete(entry.msgs);
  return true;
}

/** 列表元数据变更后同步缓存和当前详情标题，不重绘消息正文。 */
function refreshSessionMeta() {
  const sdk = SdkView.active;
  if (sdk.pane && sdk.uid === S.sel && !sdk.agent && sdk.pendingAtOpen && !sdk.pending(sdk.uid))
    sdk.scheduleHistory();
  const headerKey = m => JSON.stringify([
    m.title, m.parent_title, m.sid, m.agent_type, m.model, !!m.starred,
    m.nest_parent || null, m.group || null,
    (m.agent_items || []).map(a => [a.id, a.title, a.type]),
  ]);
  const before = cache.get(viewKey(S.sel, S.agent));
  const beforeKey = before ? headerKey(before.meta) : '';
  let currentEventAdded = false;
  for (const e of cache.values()) {
    const s = indexedSessions().byUid.get(e.meta.uid);
    if (s) {
      const agent = e.meta.agent_id;
      if (!agent) {
        e.meta = { ...e.meta, ...s };
        if (mergeSessionMetaEvent(e, s) && e === before) currentEventAdded = true;
        continue;
      }
      const item = (s.agent_items || []).find(a => a.id === agent);
      if (!item) continue;
      const childPath = e.meta.path;
      e.meta = {
        ...e.meta, ...s, path: childPath,
        cwd: item.cwd ?? e.meta.cwd, model: item.model ?? e.meta.model,
        created: item.created ?? e.meta.created,
        sid: agent, title: item.title, size: item.size, updated: item.updated,
        agent_id: agent, agent_type: item.type, parent_title: s.title,
      };
    }
  }
  const current = cache.get(viewKey(S.sel, S.agent));
  const oldHead = $('#detail > .dhead');
  if (currentEventAdded && current) {
    renderSession(current.meta, current.msgs, current.activity);
  } else if (current && oldHead && headerKey(current.meta) !== beforeKey) {
    replaceSessionHead(oldHead, current.meta, entryTotal(current));
    auditDetailRendered('meta-refresh');
  }
  if (S.agent) {
    paintHeaderTurn();
    refreshComposerRunControls();
  }
}

function expandedSidebarParents() {
  return [...S.lazyOpen].flatMap(([uid, parent]) => {
    const row = indexedSessions().byUid.get(uid);
    return [parent, ...(row?.rewind_ancestors || []).map(sid => ({...parent, sid}))];
  });
}
const sidebarParentKey = (nodeId, source, sid) =>
  JSON.stringify([nodeId || '', typeof source, source ?? null, typeof sid, sid ?? null]);
function expandedSidebarParentSet() {
  if (S.childMode !== 'hidden' || !S.lazyOpen.size) return null;
  return new Set(expandedSidebarParents().map(open =>
    sidebarParentKey(open.node_id, open.source, open.sid)));
}
function sidebarChildVisible(s, openParents) {
  if (S.childMode !== 'hidden') return true;
  if (s.agent_id) return false;
  const parent = s.nest_parent;
  if (!parent?.sid) return true;
  if (!S.lazyOpen.size) return false;
  const open = openParents instanceof Set ? openParents : expandedSidebarParentSet();
  return !!open?.has(sidebarParentKey(parent.node_id || s.node_id, parent.source, parent.sid));
}

const sidebarNested = () => S.nest || S.childMode === 'hidden';

function pruneLazyRows() {
  if (S.childMode !== 'hidden') return;
  // A removed ancestor also invalidates the temporary expansions below it.
  let previous;
  do {
    previous = S.sessions.length;
    const listed = new Set(S.sessions.map(s => s.uid));
    for (const uid of S.lazyOpen.keys()) if (!listed.has(uid)) S.lazyOpen.delete(uid);
    const openParents = expandedSidebarParentSet();
    S.sessions = S.sessions.filter(s => sidebarChildVisible(s, openParents));
  } while (S.sessions.length !== previous);
  S.sessions = S.sessions.map(s => {
    const normalized = s.source === 'kiro' && !s.title ? {...s, title: '新建 Kiro 会话'} : s;
    if (S.lazyOpen.has(normalized.uid) || !normalized.agent_items) return normalized;
    const {agent_items, ...main} = normalized;
    return main;
  });
}

function sessionListUrl(params = {}) {
  if (S.childMode === 'hidden') {
    params.children = 'hidden';
    if (S.lazyOpen.size) params.expanded = JSON.stringify(expandedSidebarParents());
  }
  const query = PROJECT_VIEW.scope(new URLSearchParams(params)).toString();
  return appUrl('api/sessions' + (query ? '?' + query : ''));
}

let sessionLoadRun = 0;
let sessionLoadRetry = null;
let sessionPollRequest = null, sessionPollController = null, sessionLoadActive = 0, sessionLoadDone = null;

async function loadSessions(force, preserveList = false) {
  if (SessionDockNetwork.paused) return false;
  const run = ++sessionLoadRun;
  sessionLoadActive = run;
  let settle;
  sessionLoadDone = new Promise(resolve => { settle = resolve; });
  sessionPollController?.abort();
  clearTimeout(sessionLoadRetry);
  const ac = new AbortController();
  const timeout = setTimeout(() => ac.abort(), 15000);
  let d;
  try {
    const {response, data} = await SessionDockNetwork.readList(
      sessionListUrl(force ? {force: '1'} : {}), {signal: ac.signal});
    if (!response.ok) throw new Error(`HTTP ${response.status}`);
    d = data;
    if (!Array.isArray(d.sessions)) throw new Error('会话列表格式错误');
    d.sessions = PROJECT_VIEW.rows(d.sessions);
  } catch (e) {
    if (run !== sessionLoadRun || SessionDockNetwork.paused) return false;
    if (preserveList) return false;
    $('#stat').textContent = ' 加载失败';
    $('#stat').classList.add('err');
    $('#side').innerHTML = `<div class="empty load-failed">
      <p>会话列表暂时无法加载</p><button class="btn load-retry">重试</button></div>`;
    $('.load-retry').onclick = () => loadSessions(false);
    sessionLoadRetry = setTimeout(() => loadSessions(false), 3000);
    return false;
  } finally {
    clearTimeout(timeout);
    if (sessionLoadActive === run) sessionLoadActive = 0;
    settle();
  }
  if (run !== sessionLoadRun) return false;
  $('#stat').classList.remove('err');
  const seedCursors = S.cursors.size === 0;
  const wasListed = commitSessionCatalog(d, () => applyNodeState(d, 'sessions'));
  renderSide();
  showSessionCount();
  seedCursors ? seedSidebarCursors(d.sessions) : syncSidebarUpdates(d.sessions);
  void followSelectedTimeline(wasListed);
  return true;
}

function commitSessionCatalog(d, syncNodes) {
  const wasListed = !hiddenForkParent(S.sessions.find(s => s.uid === S.sel));
  S.sig = d.sig;
  S.sessions = d.sessions;
  S.catalogReady = true;
  pruneLazyRows();
  syncNodes?.();
  refreshSessionMeta();
  renderChips();
  return wasListed;
}

/** 列表自动跟进磁盘变化。签名没变时服务端只回一个 unchanged, 成本为个位数毫秒。 */
let transferNavigationPending = false;
function transferSidebarPaused() { return transferNavigationPending || !!$('#clone-group-dialog')?.open || !!$('#delete-tree-dialog')?.open; }
function resumeTransferSidebar() {
  scheduleDeferredSidebarRender();
  // Reuse signature-based polling and its in-flight request coalescing.
  void pollSessions();
}
function pollSessions(observation) {
  if (transferSidebarPaused()) return Promise.resolve(true);
  if (SessionDockNetwork.paused) return Promise.resolve();
  if (document.hidden) return Promise.resolve();
  // An invalidation during the full load (the stream baseline at page start)
  // reconciles once that load is done instead of counting as a failed read.
  if (sessionLoadActive) return sessionLoadDone.then(() => pollSessions(observation));
  if (sessionPollRequest) return sessionPollRequest;
  sessionPollRequest = runSessionPoll(observation).finally(() => { sessionPollRequest = null; });
  return sessionPollRequest;
}
async function runSessionPoll(observation) {
  for (;;) {
    while (sessionLoadActive) await sessionLoadDone;
    if (SessionDockNetwork.paused || document.hidden || transferSidebarPaused()) return true;
    const result = await readSessionPoll(observation);
    // A newer load or deep-link scope superseded this read. Keep the same
    // reconciliation in flight so an obsolete reply cannot restart the stream.
    if (result !== null) return result;
  }
}

async function readSessionPoll(observation) {
  const run = sessionLoadRun, sig = S.sig;
  const superseded = () => run !== sessionLoadRun;
  const ac = new AbortController();
  sessionPollController = ac;
  const timeout = setTimeout(() => ac.abort(), 15000);
  try {
    const {response, data: d} = await SessionDockNetwork.readList(
      sessionListUrl(sig ? {sig} : {}), {signal: ac.signal, headers:observationHeaders(observation)});
    if (superseded()) return null;
    if (!response.ok || ac.signal.aborted) return false;
    applyNodeState(d, 'sessions');
    if (d.unchanged) return !!sig;
    if (!Array.isArray(d.sessions) || (!sig && !d.sig)) return false;
    d.sessions = PROJECT_VIEW.rows(d.sessions);
    const wasListed = commitSessionCatalog(d, renderNodes);
    syncSidebarUpdates(d.sessions);
    await followSelectedTimeline(wasListed);
    if (S.results) {
      // 搜索结果集合保持不变，只合入 rename 等最新元数据。
      const fresh = new Map(S.sessions.map(s => [s.uid, s]));
      S.results = S.results.map(r => {
        const latest = fresh.get(r.uid);
        if (!latest) return r;
        const agents = new Map((latest.agent_items || []).map(a => [a.id, a]));
        return {...r, ...latest, agent_items: (r.agent_items || []).map(a => ({
          ...a, ...agents.get(a.id), hits: a.hits, hits_capped: a.hits_capped, snippet: a.snippet,
        }))};
      });
      patchSide(visible());
      return true;
    }
    showSessionCount();
    patchSide(visible());
    return true;
  } catch { return superseded() ? null : false; }
  finally {
    clearTimeout(timeout);
    if (sessionPollController === ac) sessionPollController = null;
  }
}

setInterval(() => {
  if (uiEventsRecovering) void pollUiEventsFallback();
  else if (!uiEventsReady) void pollSessions();
}, LIST_MS);
document.addEventListener('visibilitychange', () => { if (!document.hidden) pollSessions(); });

// A single lightweight stream invalidates list state. Only the selected
// conversation has a separate body subscription; other views stay lazy.
let uiEvents = null, uiEventsReady = false, uiEventsRetry = 0, uiEventsWatchdog = 0;
let UI_EVENTS_STALL_MS = 30000;
let uiEventsRetryAttempt = 0;
let uiEventsRecovering = false, uiEventsFallback = null;
const networkIssues = new Map();
function noteNetworkIssue(channel, message = '') {
  if (message) networkIssues.set(channel, message); else networkIssues.delete(channel);
  renderNetworkNotice();
}
function renderNetworkNotice() {
  const issue = !navigator.onLine ? '网络已断开；当前显示的是先前内容。未保存的输入请保留在本页。'
    : networkIssues.get('events') || networkIssues.get(viewKey(S.sel, S.agent));
  let notice = $('#network-status');
  if (!issue || SessionDockNetwork.paused) { notice?.remove(); return; }
  if (!notice) {
    const reload = el('button', 'btn', '刷新页面');
    reload.type = 'button'; reload.onclick = () => location.reload();
    notice = buildAppFloat({id: 'network-status', role: 'status', live: 'polite', bodyClass: 'network-status-text', actions: [reload]});
    floatStack().append(notice);
  }
  notice.querySelector('.network-status-text').textContent = issue;
}

function pollUiEventsFallback() {
  if (!uiEventsRecovering || uiEventsFallback || document.hidden
      || !navigator.onLine || SessionDockNetwork.paused) return;
  uiEventsFallback = Promise.all([pollSessions(), pollLive()]).then(([sessions, live]) => {
    if (!uiEventsRecovering || document.hidden || SessionDockNetwork.paused) return;
    const stale = sessions === false || live === false;
    noteNetworkIssue('events', stale ? '实时同步中断，正在尝试恢复；当前内容可能尚未更新。' : '');
  }).finally(() => { uiEventsFallback = null; });
}

let networkRecovery = null;
function recoverNetworkConnection() {
  // A repeated timeout or online event must not cancel the stream that this
  // recovery just opened while its history read is still waiting.
  if (networkRecovery) return networkRecovery;
  networkRecovery = Promise.resolve().then(runNetworkRecovery).finally(() => {
    networkRecovery = null;
  });
  return networkRecovery;
}
async function runNetworkRecovery() {
  renderNetworkNotice();
  if (!navigator.onLine || SessionDockNetwork.paused) return;
  closeUiEvents(); startUiEvents();
  void pollSessions();
  if (typeof recoverComposerDrafts === 'function') void recoverComposerDrafts();
  if (S.sel) {
    const uid = S.sel, agent = S.agent;
    const key = viewKey(uid, agent);
    SdkUI.reconnectEvents(SdkView.active);
    closeWatch();
    // Recovery must replace the stalled read without waiting for its
    // deadline or mistake its old response for a new recovery attempt.
    const pending = syncingViews.get(key);
    syncControllers.get(key)?.abort();
    if (pending) await pending;
    if (S.sel !== uid || S.agent !== agent) return;
    if (cache.has(key)) {
      await syncSession(uid, agent);
      if (S.sel === uid && S.agent === agent) watchSession(uid, agent);
    } else if (!String(uid).startsWith('tmux:')) await openSession(uid, agent, {historyMode:'none'});
  }
}
addEventListener('offline', renderNetworkNotice);
addEventListener('online', () => { void recoverNetworkConnection(); });
let uiEventPending = null, uiEventApplying = false;
let indexedSearchRows = null, searchRowsByUid = new Map();

function sidebarCursorKeepsOrder(session, agent, before, after) {
  const oldTime = +new Date(before) || 0, newTime = +new Date(after) || 0;
  if (oldTime === newTime) return true;
  if (agent || S.term || newTime <= oldTime) return false;
  const firstGroup = $('#side').querySelector(':scope > .group');
  const first = firstGroup?._rows?.[0];
  if (first?.s !== session || first.agent || first.depth) return false;
  return S.view !== 'date' || (
    !sidebarNested() && dayKey(oldTime) === dayKey(newTime));
}

function paintSidebarCursorRows(updates) {
  if (sidebarTextSelectionProtected() || transferSidebarPaused()) {
    sidebarRenderDeferred = true;
    return;
  }
  for (const {uid, agent} of updates) {
    const node = sidebarRowNode(uid, agent), row = node?._nestRow;
    if (!row) continue;
    const meta = node.querySelector('.m');
    const text = row.agent ? agentMeta(uid, row.agent) : itemMeta(row.s);
    if (meta && meta.textContent !== text) meta.textContent = text;
  }
}

function queueUiChange(change, stream, disconnected) {
  if (!uiEventPending) uiEventPending = {
    stream, disconnected, initial:false, live:false, term:false, sessions:false, cursors:new Map(),
  };
  const pending = uiEventPending;
  pending.initial ||= !!change.initial;
  pending.observation = change.observation;
  for (const key of ['live', 'term', 'sessions']) pending[key] ||= !!(change.initial || change[key]);
  for (const row of change.cursors || []) pending.cursors.set(viewKey(row.uid, row.agent), row);
  void applyUiChanges();
  // Side panels (groups, transfer tasks) refresh on list invalidations and
  // (re)connect baselines instead of keeping their own fast timers.
  if (change.initial || change.sessions) dispatchEvent(new CustomEvent('sessiondock-ui-sessions'));
  // A (re)connect baseline also rereads: a draft change may have happened
  // while the stream was down.
  if ((change.drafts || change.initial) && typeof followPushedDraft === 'function') followPushedDraft();
}
async function applyUiChanges() {
  if (uiEventApplying) return;
  uiEventApplying = true;
  try {
    while (uiEventPending && !document.hidden) {
      const change = uiEventPending; uiEventPending = null;
      // An earlier poll may predate this invalidation. Wait for it, then
      // reconcile once more so its old response cannot consume the event.
      if (change.sessions && sessionPollRequest) await sessionPollRequest;
      const results = await Promise.allSettled([
        change.live ? refreshLive(false, false, change.observation) : null,
        change.term && typeof loadTermList === 'function'
          ? loadTermList(false, '', true, change.observation).then(() => !T.listError) : null,
        change.sessions ? pollSessions(change.observation) : null,
      ]);
      if (results.some(result => result.status === 'rejected' || result.value === false)) {
        // A delivered event is not an acknowledgement of a successful read.
        // Reconnect obtains a new baseline even if nothing changes afterward.
        change.disconnected('read_failed');
      } else if (uiEventsRecovering && change.initial && change.stream === uiEvents && uiEventsReady) {
        uiEventsRecovering = false;
        noteNetworkIssue('events');
      }
      // A full list read already supplied newer cursors and synchronized
      // unread state. Do not overwrite it with the preceding event snapshot.
      if (change.sessions) continue;
      const rows = [];
      if (!change.cursors.size) continue;
      const sessions = indexedSessions().byUid;
      if (indexedSearchRows !== S.results) {
        indexedSearchRows = S.results;
        searchRowsByUid = new Map((S.results || []).map(row => [row.uid, row]));
      }
      let reorder = false;
      const metadata = [];
      for (const update of change.cursors.values()) {
        const session = sessions.get(update.uid);
        if (!session) continue; // A later list invalidation introduces new rows.
        // Activity belongs to the list even while this conversation's body is
        // unopened. Apply it to main/agent rows and existing search results.
        const fields = {};
        for (const row of [session, searchRowsByUid.get(update.uid)]) {
          const target = update.agent ? row?.agent_items?.find(a => a.id === update.agent) : row;
          if (!target) continue;
          for (const field of ['updated', 'size']) {
            if (Object.hasOwn(update, field) && target[field] !== update[field]) {
              if (field === 'updated')
                reorder ||= !sidebarCursorKeepsOrder(session, update.agent, target.updated, update.updated);
              target[field] = update[field];
              fields[field] = update[field];
            }
          }
        }
        if (Object.keys(fields).length) {
          const entry = cache.get(viewKey(update.uid, update.agent));
          if (entry) Object.assign(entry.meta, fields);
          metadata.push(update);
        }
        if (update.agent) {
          const agent = session.agent_items?.find(row => row.id === update.agent);
          if (agent) agent.cursor = update.cursor;
          rows.push({uid:update.uid, agent_items:[{id:update.agent,cursor:update.cursor}]});
        } else {
          session.cursor = update.cursor;
          rows.push({uid:update.uid,cursor:update.cursor});
        }
      }
      if (rows.length) syncSidebarUpdates(rows);
      if (reorder) patchSide(visible());
      else if (metadata.length) paintSidebarCursorRows(metadata);
    }
  } finally { uiEventApplying = false; }
}
function closeUiEvents() {
  clearTimeout(uiEventsRetry);
  clearTimeout(uiEventsWatchdog);
  uiEvents?.close(); uiEvents = null; uiEventsReady = false;
  uiEventPending = null;
}
function startUiEvents() {
  if (SessionDockNetwork.paused) return;
  if (!SessionDockCapabilities.config.ui_events || !window.EventSource || document.hidden || !navigator.onLine || uiEvents) return;
  clearTimeout(uiEventsRetry);
  const scope = PROJECT_VIEW.scope(new URLSearchParams());
  const stream = new EventSource(appUrl('api/events' + (scope.size ? '?' + scope : '')));
  const openedAt = performance.now();
  uiEvents = stream;
  const disconnected = reason => {
    if (uiEvents !== stream) return;
    browserAuditEvent('sse.ui.disconnected', {reason, elapsed_ms: Math.round(performance.now() - openedAt)});
    closeUiEvents();
    uiEventsRecovering = true;
    void pollUiEventsFallback();
    if (!document.hidden && navigator.onLine) {
      uiEventsRetry = setTimeout(startUiEvents, retryDelay(uiEventsRetryAttempt++));
    }
  };
  const stalled = () => disconnected('heartbeat_timeout');
  const activity = () => {
    if (uiEvents !== stream) return;
    clearTimeout(uiEventsWatchdog);
    uiEventsWatchdog = setTimeout(stalled, UI_EVENTS_STALL_MS);
    // The initial baseline and heartbeat arrive together. A stream that
    // repeatedly closes after those frames must keep its reconnect backoff.
    if (performance.now() - openedAt >= UI_EVENTS_STALL_MS) uiEventsRetryAttempt = 0;
  };
  // Also expire a connection that never receives its initial baseline.
  uiEventsWatchdog = setTimeout(stalled, UI_EVENTS_STALL_MS);
  stream.addEventListener('heartbeat', activity);
  stream.addEventListener('change', event => {
    if (uiEvents !== stream) return;
    try {
      const change = JSON.parse(event.data);
      activity();
      uiEventsReady = !change.retry;
      if (!change.retry) queueUiChange(change, stream, disconnected);
    } catch {
      disconnected('invalid_change');
    }
  });
  stream.onerror = () => disconnected('stream_error');
}
document.addEventListener('visibilitychange', () => {
  if (document.hidden) closeUiEvents(); else startUiEvents();
});
addEventListener('pagehide', closeUiEvents);
addEventListener('pageshow', startUiEvents);
setTimeout(startUiEvents, 0);

addEventListener('sessiondock-network-paused', event => {
  closeUiEvents();
  closeWatch();
  sessionPollController?.abort();
  clearTimeout(sessionLoadRetry);
  if (event.detail !== 'login' || $('.login-expired')) return;
  const login = el('button', 'btn primary', '打开登录页');
  login.type = 'button'; login.onclick = () => window.open(APP_BASE, '_blank', 'noopener');
  floatStack().append(buildAppFloat({
    cls: 'app-float warn login-expired', title: '登录已失效',
    body: '自动同步已暂停。请在新窗口登录，再重新加载本页；未保存的输入仍保留在当前页面。', actions: [login],
  }));
});

addEventListener('sessiondock-network-resumed', async () => {
  await checkServerBuild();
  if (SessionDockNetwork.paused) return;
  startUiEvents();
  void loadSessions();
  void pollLive(true);
  void flushBrowserAudit();
  if (S.sel) {
    const uid = S.sel, agent = S.agent;
    await syncSession(uid, agent);
    if (S.sel === uid && S.agent === agent) watchSession(uid, agent);
  }
});

const sessionDirectoryFilterKey = s => directoryFilterKey(s.cwd || '');
const directorySelected = s => S.directories === null || S.directories.has(sessionDirectoryFilterKey(s));

function visible(sessions = null) {
  const openParents = S.results !== null ? null : expandedSidebarParentSet();
  const eligible = s => PROJECT_VIEW.match(s) && !s.pending_delete && (S.results !== null || sidebarChildVisible(s, openParents)) && (!sessionHidden(s) || s.uid === S.sel) && !S.off.has(s.source)
    && nodeSelected(s) && directorySelected(s) && (globalThis.SessionDockGroups?.matches(s) ?? true);
  const allSessions = S.results === null ? (sessions || sidebarSessions()) : null;
  const basePool = allSessions ? allSessions.filter(eligible) : null;
  let pool = S.results !== null ? S.results.filter(eligible) : basePool;
  if (S.activeOnly) {
    const active = sessionScopeActive;
    const children = sidebarNested() && S.view !== 'group' && !S.term
      ? nestEdges(pool).children : new Map();
    pool = pool.filter(active).map(s => {
      const inactive = (children.get(s.uid) || []).filter(child => !active(child)).length;
      return inactive ? {...s, sidebarInactiveChildren: inactive} : s;
    });
  }
  if (S.term && S.results === null) pool = pool.filter(s => sidebarMainMatches(s)
    || sidebarAgentItems(s).length > 0);
  if (S.term && sidebarNested() && S.view !== 'group') {
    // Retain only the ancestors needed to place matched rows in the tree.
    // They carry structural metadata, never a child's snippet or siblings.
    const found = new Map(pool.map(s => [s.uid, s]));
    const parents = new Map();
    const ancestry = new Map((basePool || (sessions || sidebarSessions()).filter(eligible)).map(s => [s.uid, s]));
    for (const row of pool) ancestry.set(row.uid, row);
    const {children} = nestEdges([...ancestry.values()]);
    for (const [uid, rows] of children) for (const row of rows) parents.set(row.uid, uid);
    const indexed = indexedSessions().byUid;
    for (const match of pool) {
      const seen = new Set([match.uid]);
      let uid = parents.get(match.uid);
      while (uid && !seen.has(uid)) {
        seen.add(uid);
        if (!found.has(uid)) {
          const parent = indexed.get(uid);
          if (parent) found.set(uid, {...parent, hits: 0, hits_capped: false, snippet: '', agent_items: []});
        }
        uid = parents.get(uid);
      }
    }
    pool = [...found.values()];
  }
  return pool;
}

// ---------------------------------------------------------------- 左栏
const sessionStarred = uid => !!indexedSessions().byUid.get(uid)?.starred;

/* ---------- 左栏多选操作 ---------- */
// 已有记录移入回收站；未落盘的新建会话停止并丢弃，正式运行会话由服务端拒绝删除。
const pickedSessions = new Set();
const sessionPickable = session => !session.fork_parent;
let sessionDeleteBusy = false;
let sessionStopBusy = false;
let sessionStopProgress = null;
function sessionStopConcurrency() {
  const value = Number(store.get('stopConcurrency', 6));
  return [1, 2, 4, 6, 8, 12, 16].includes(value) ? value : 6;
}

function pickedStopTargets() {
  return sidebarSessions().filter(s => pickedSessions.has(s.uid) && sessionPickable(s)
    && !sessionStopUnavailable(s)
    && (s.pending ? sessionStopCapable() && !!s.record_id && !!s.instance_id
      && !s.stale && !['exited', 'failed'].includes(s.state) && s.running !== false
      : sessionStoppable(s.uid)));
}

function pickedSessionIdentities() {
  return sidebarSessions().filter(row => pickedSessions.has(row.uid) && sessionPickable(row) && row.sid);
}

/** 列表会被 SSE/轮询整份重画，选择集合里只保留仍然存在且可删的会话。 */
function syncPickedSessions() {
  if (!S.picking) {
    pickedSessions.clear();
    return pickedSessions;
  }
  const alive = new Set(sidebarSessions().filter(sessionPickable).map(s => s.uid));
  for (const uid of [...pickedSessions]) if (!alive.has(uid)) pickedSessions.delete(uid);
  return pickedSessions;
}

function setPicking(on) {
  if (sessionStopBusy) return;
  sessionStopProgress = null;
  S.picking = !!on;
  if (!S.picking) pickedSessions.clear();
  const attaching = S.nestAttachUids.length;
  if (S.picking) { S.nestAttach = ''; S.nestAttachUids = []; }
  renderPickBar();
  if (attaching) {
    const side = $('#side'), top = side.scrollTop;
    renderSide();
    side.scrollTop = top;     // 进出选择模式不该把列表弹回顶部
    return;
  }
  // 进出多选只多一个勾选框：原地补上或拿掉，不重建整份列表（上千行时要半秒多）。
  const side = $('#side');
  for (const node of side.querySelectorAll('.item[data-uid]')) {
    if (node._nestRow && !node._nestRow.agent) syncRowPickBox(node, node._nestRow.s);
  }
  // 折叠的分组没有行对象，整组勾选的名单只在多选时收集，这里补上。
  const closed = new Map([...side.querySelectorAll(':scope > .group.closed')].map(group => [group.dataset.key, group]));
  if (S.picking && closed.size) {
    for (const [key, , summary] of groupBy(visible(), {skipClosed: true})) {
      if (summary && closed.has(key)) closed.get(key)._pickUids = summary.pickUids;
    }
  }
  for (const group of side.querySelectorAll(':scope > .group')) syncGroupPickBox(group);
}

/** 多选模式下的行勾选框与 picked 底色；退出多选时拿掉。 */
function syncRowPickBox(node, s) {
  const pickable = S.picking && sessionPickable(s);
  let box = node.querySelector(':scope > .item-pick');
  if (pickable && !box) {
    box = document.createElement('input');
    box.type = 'checkbox';
    box.className = 'item-pick';
    box.tabIndex = -1;
    node.insertBefore(box, node.querySelector(':scope > .ico'));
  } else if (!pickable && box) {
    box.remove();
    box = null;
  }
  if (box) {
    box.checked = pickedSessions.has(s.uid);
    box.ariaLabel = `选中「${s.title}」`;
  }
  node.classList.toggle('picked', pickable && pickedSessions.has(s.uid));
}

function groupPickUids(group) {
  if (!group) return [];
  if (group._pickUids) return group._pickUids;
  const uids = [];
  for (const row of group._rows || []) {
    if (!row.agent && sessionPickable(row.s)) uids.push(row.s.uid);
  }
  return group._pickUids = uids;
}

/** 分组标题上的“整组勾选”框，只在多选模式下出现。 */
function syncGroupPickBox(group) {
  if (!S.picking && !group._hasPickBox) return;
  const head = group._head?.parentElement === group ? group._head : (group._head = group.querySelector(':scope > .ghead'));
  if (!head) {
    group._hasPickBox = false;
    return;
  }
  let box = head.querySelector(':scope > .ghead-pick');
  if (S.picking && !box) {
    box = document.createElement('input');
    box.type = 'checkbox';
    box.className = 'ghead-pick';
    box.onclick = event => {
      event.stopPropagation();      // 勾整组，不要顺手把分组折叠了
      toggleGroupPick(groupPickUids(group), group);
    };
    head.prepend(box);
  } else if (!S.picking && box) {
    box.remove();
    box = null;
  }
  group._hasPickBox = Boolean(box);
  if (box) {
    box.ariaLabel = `选中「${head._pickLabel || ''}」下的全部会话`;
    paintGroupPick(group);
  }
}

function toggleSessionPick(uid) {
  if (sessionStopBusy) return;
  sessionStopProgress = null;
  pickedSessions.has(uid) ? pickedSessions.delete(uid) : pickedSessions.add(uid);
  const row = $(`#side .item[data-uid="${CSS.escape(uid)}"]`);
  if (row) {
    paintItemPick(row);
    paintGroupPick(row.closest('.group'));
  }
  renderPickBar();
}

/** 整组一起勾/取消：组内还有没选中的就补齐，已经全选才清空。 */
function toggleGroupPick(uids, group) {
  if (sessionStopBusy) return;
  sessionStopProgress = null;
  const all = uids.length && uids.every(uid => pickedSessions.has(uid));
  for (const uid of uids) all ? pickedSessions.delete(uid) : pickedSessions.add(uid);
  for (const row of group.querySelectorAll('.item[data-uid]')) paintItemPick(row);
  paintGroupPick(group);
  renderPickBar();
}

/** 多选模式下按住鼠标左键划过一片：按下的那条原来没选中就整片选中，原来已选中
 *  就整片取消；划回去恢复按下前的状态，划到列表上下边缘自动滚动。只动了一条时
 *  仍走普通点击。 */
let pickDrag = null, pickDragSwallowClick = false;
function pickDragRows() {
  return [...$('#side').querySelectorAll('.item[data-uid]')]
    .filter(row => row.querySelector('.item-pick') && row.getClientRects().length);
}
function pickDragTo(row) {
  const uid = row?.dataset.uid;
  if (!pickDrag || !uid || uid === pickDrag.last) return;
  // The run follows sidebar order, including rows the visible window has not rendered.
  const order = sidebarPickOrder();
  const from = order.indexOf(pickDrag.anchor), to = order.indexOf(uid);
  if (from < 0 || to < 0) return;
  pickDrag.last = uid;
  pickDrag.moved = true;
  sessionStopProgress = null;
  pickedSessions.clear();
  for (const kept of pickDrag.before) pickedSessions.add(kept);
  for (let i = Math.min(from, to); i <= Math.max(from, to); i++) {
    pickDrag.on ? pickedSessions.add(order[i]) : pickedSessions.delete(order[i]);
  }
  for (const r of pickDragRows()) paintItemPick(r);
  $('#side').querySelectorAll(':scope > .group').forEach(paintGroupPick);
  renderPickBar();
}
/** 指针所在高度上可见的那一行；落在组标题、间隙或列表外时取纵向最近的可见行。 */
function pickDragAt(y) {
  const side = $('#side').getBoundingClientRect();
  let best = null, gap = Infinity;
  for (const row of pickDragRows()) {
    const box = row.getBoundingClientRect();
    if (box.bottom <= side.top || box.top >= side.bottom) continue;
    const distance = y < box.top ? box.top - y : y > box.bottom ? y - box.bottom : 0;
    if (distance < gap) { best = row; gap = distance; }
    if (!distance) break;
  }
  return best;
}
function pickDragScroll() {
  if (!pickDrag) return;
  const side = $('#side'), box = side.getBoundingClientRect(), edge = 36;
  const over = pickDrag.y < box.top + edge ? pickDrag.y - box.top - edge
    : pickDrag.y > box.bottom - edge ? pickDrag.y - box.bottom + edge : 0;
  if (over) {
    side.scrollTop += Math.max(-24, Math.min(24, Math.round(over / 2)));
    pickDragTo(pickDragAt(pickDrag.y));
  }
  pickDrag.frame = requestAnimationFrame(pickDragScroll);
}
function endPickDrag() {
  if (!pickDrag) return;
  cancelAnimationFrame(pickDrag.frame);
  if (pickDrag.moved) {
    // 松手处的 click 不能再把按下那条切回去。
    pickDragSwallowClick = true;
    setTimeout(() => { pickDragSwallowClick = false; }, 0);
  }
  pickDrag = null;
}
$('#side').addEventListener('mousedown', event => {
  if (event.button !== 0 || event.shiftKey || event.ctrlKey || event.metaKey || event.altKey) return;
  if (!S.picking || S.nestAttach || sessionStopBusy) return;
  const row = event.target.closest('.item[data-uid]');
  if (!row?.querySelector('.item-pick') || event.target.closest('.item-star, .nest-caret')) return;
  event.preventDefault();   // 划选不拉出文字选区
  endPickDrag();
  pickDrag = {anchor: row.dataset.uid, last: row.dataset.uid, on: !pickedSessions.has(row.dataset.uid),
              before: new Set(pickedSessions), moved: false, y: event.clientY};
  pickDrag.frame = requestAnimationFrame(pickDragScroll);
});
addEventListener('mousemove', event => {
  if (!pickDrag) return;
  if (!(event.buttons & 1)) { endPickDrag(); return; }
  pickDrag.y = event.clientY;
  pickDragTo(pickDragAt(event.clientY));
});
addEventListener('mouseup', event => { if (event.button === 0) endPickDrag(); });
addEventListener('blur', endPickDrag);
// 多选时列表里不拉文字选区（含触屏长按）。不用 #side.picking 的 CSS：切换它要为
// 上千行重算样式，进出多选会多卡一两百毫秒。
$('#side').addEventListener('selectstart', event => {
  if (S.picking) event.preventDefault();
});
$('#side').addEventListener('click', event => {
  if (!pickDragSwallowClick) return;
  pickDragSwallowClick = false;
  event.stopPropagation();
  event.preventDefault();
}, true);

function paintItemPick(row) {
  const on = pickedSessions.has(row.dataset.uid);
  row.classList.toggle('picked', on);
  const box = row.querySelector('.item-pick');
  if (box) box.checked = on;
}

function paintGroupPick(group) {
  const box = group?.querySelector('.ghead-pick');
  if (!box) return;
  const rows = groupPickUids(group);
  const picked = rows.filter(uid => pickedSessions.has(uid)).length;
  box.checked = !!rows.length && picked === rows.length;
  box.indeterminate = picked > 0 && picked < rows.length;
}

function pickAllVisible() {
  if (sessionStopBusy) return;
  sessionStopProgress = null;
  const rows = visible().filter(sessionPickable);
  const all = rows.length && rows.every(s => pickedSessions.has(s.uid));
  pickedSessions.clear();
  if (!all) rows.forEach(s => pickedSessions.add(s.uid));
  const side = $('#side'), top = side.scrollTop;
  renderSide();
  side.scrollTop = top;              // 全选不该把列表弹回顶部
  renderPickBar();
}

function renderPickBar() {
  const attaching = !!S.nestAttach;
  $('#side-tools').hidden = !S.picking && !attaching;
  $('#side').classList.toggle('picking', S.picking);
  $('#side').classList.toggle('attaching', attaching);
  $('#side-pick-all').hidden = attaching;
  const progress = S.picking && !attaching ? sessionStopProgress : null;
  const stopStatus = $('#side-stop-status');
  stopStatus.hidden = !progress;
  stopStatus.setAttribute('aria-busy', String(sessionStopBusy));
  $('#side-stop-details').hidden = !progress?.details.length;
  if (progress) {
    const count = $('#side-stop-count');
    count.textContent = `已停止 ${progress.stopped}/${progress.total}`;
    count.title = `已返回 ${progress.settled}/${progress.total}，失败 ${progress.failed}，未确认 ${progress.uncertain}`;
    $('#side-stop-summary').textContent = [progress.failed ? `失败 ${progress.failed}` : '',
      progress.uncertain ? `未确认 ${progress.uncertain}` : '', progress.refreshError ? '状态刷新失败' : '']
      .filter(Boolean).join('，');
    $('#side-stop-errors').textContent = progress.details.join('\n');
  }
  if (!$('#pick-menu').hidden) {
    if (S.picking && !attaching) paintPickMenu();
    else closeItemMenu();
  }
  if (attaching) {
    const row = sidebarSessions().find(session => session.uid === S.nestAttach);
    $('#side-picked').textContent = S.nestAttachUids.length > 1
      ? `点击要附属的会话（当前：${S.nestAttachUids.length} 个会话）`
      : row ? `点击要附属的会话（当前：${row.title || S.nestAttach}）` : '点击要附属的会话';
    return;
  }
  const picked = S.picking ? pickedSessions.size : 0;
  $('#side-picked').textContent = picked ? `已选 ${picked} 项` : '点会话行勾选';
  const rows = S.picking ? visible().filter(sessionPickable) : [];
  $('#side-pick-all').disabled = !rows.length || sessionStopBusy;
  $('#side-pick-cancel').disabled = sessionStopBusy;
  $('#side-pick-all').textContent =
    rows.length && rows.every(s => pickedSessions.has(s.uid)) ? '全不选' : '全选';
}

async function deleteSessions(uids) {
  if (!uids.length || sessionDeleteBusy || sessionStopBusy) return null;
  // `.find` keeps the first row when a uid is listed twice; a Map built from
  // the array would keep the last one instead.
  const sessionsByUid = new Map();
  for (const session of sidebarSessions()) {
    if (!sessionsByUid.has(session.uid)) sessionsByUid.set(session.uid, session);
  }
  const requested = new Set(uids);
  const pending = [...pendingTmuxSessions(), ...T.sdkSessions.filter(row => SdkView.pending(row.uid))]
    .filter(session => requested.has(session.uid));
  const pendingIds = new Set(pending.map(session => session.uid));
  const recorded = uids.filter(uid => !pendingIds.has(uid));
  const action = pending.length ? (recorded.length ? '删除 / 丢弃' : '丢弃') : '删除';
  const only = uids.length === 1 ? (sessionsByUid.get(uids[0])?.title || '') : '';
  const running = recorded.filter(uid => S.live.has(uid) || S.liveSdkChildren.has(uid)).length;
  // OpenCode keeps sessions in its own database: they are deleted there,
  // with their child sessions, and never reach the recycle bin.
  const opencode = recorded.filter(uid => sessionsByUid.get(uid)?.source === 'opencode');
  const agy = recorded.filter(uid => sessionsByUid.get(uid)?.source === 'agy');
  const kiro = recorded.filter(uid => sessionsByUid.get(uid)?.source === 'kiro');
  // Unpersisted launches discard immediately. Recorded sessions still confirm
  // because they move into the recycle bin.
  if (recorded.length && !await appConfirm((uids.length === 1
      ? `${action}会话「${only}」?\n\n` : `${action}选中的 ${uids.length} 个会话?\n\n`)
    + (pending.length ? `${pending.length} 个新建会话将停止并丢弃，未发送的草稿也会清除；若已生成会话记录，记录会保留。\n` : '')
    + (opencode.length + agy.length + kiro.length < recorded.length ? trashLocationNote() : '')
    + (agy.length ? `\n其中 ${agy.length} 个 ${agyDeleteNote()}` : '')
    + (kiro.length ? (kiro.length === recorded.length ? '' : '\n')
      + (kiro.length === 1 && uids.length === 1 ? '' : `其中 ${kiro.length} 个 `) + kiroDeleteNote() : '')
    + (opencode.length ? (opencode.length === recorded.length ? '' : '\n')
      + (opencode.length === 1 && uids.length === 1 ? '' : `其中 ${opencode.length} 个 `) + opencodeDeleteNote() : '')
    + (running ? `\n其中 ${running} 个还在运行，会被跳过，需要先停止。` : '')))
    return null;
  sessionDeleteBusy = true;
  const watched = recorded.includes(S.sel) ? S.sel : null;
  if (watched) closeWatch();   // 文件即将移走，先停掉这条 SSE
  const d = { deleted: [], errors: [] };
  try {
    for (const info of pending) {
      try {
        if (info.sdk_pending) {
          const result = await post(String(info.uid).startsWith('codex:') ? 'api/codex-sdk/discard' : 'api/native-sdk/discard', {uid:info.uid});
          if (result.error) throw new Error(result.error);
          T.sdkSessions = T.sdkSessions.filter(row => row.uid !== info.uid);
        } else await discardPendingSession(info);
        d.deleted.push({ uid: info.uid });
      } catch (e) {
        d.errors.push({ uid: info.uid, title: info.title, error: e.message });
      }
    }
    if (recorded.length) {
      try {
        const result = await postJson('api/sessions/delete', { uids: recorded }, { checkError: true });
        d.deleted.push(...(result.deleted || []));
        d.errors.push(...(result.errors || []));
      } catch (e) {
        d.errors.push(...recorded.map(uid => ({ uid, error: e.message })));
      }
    }
    if (pending.length) await loadTermList();
  } finally {
    sessionDeleteBusy = false;
  }
  const gone = new Set((d.deleted || []).map(x => x.uid));
  const failed = d.errors || [];
  if (watched && S.sel === watched && !gone.has(watched)) watchSession(watched, S.agent);
  if (gone.size) {
    forgetDeletedReceipts(S.sessions.filter(x => gone.has(x.uid)));
    S.sessions = S.sessions.filter(x => !gone.has(x.uid));
    if (S.results) S.results = S.results.filter(x => !gone.has(x.uid));
    if (gone.has(S.sel)) {
      const discarded = pendingIds.has(S.sel);
      S.sel = null;
      store.set('sel', null);
      SessionContentView.close();
      const trashed = !discarded && !opencode.includes(watched || '') && !agy.includes(watched || '') && !kiro.includes(watched || '');
      $('#detail').innerHTML = discarded ? '<div class="empty">已丢弃会话</div>'
        : trashed ? '<div class="empty">已移入回收站'
        + '<br><button type="button" class="btn" id="detail-open-trash">打开回收站</button></div>'
        : `<div class="empty">会话已从 ${kiro.includes(watched || '') ? 'Kiro' : agy.includes(watched || '') ? 'Agy' : 'OpenCode'} 删除</div>`;
      if (trashed) $('#detail-open-trash').onclick = openTrash;
      ensureConsolePlaceholder();
      auditDetailRendered(discarded ? 'discarded' : 'trashed');
      showMobileList();
    }
  }
  renderChips();
  renderSide();
  if (failed.length === 1 && uids.length === 1) {
    await appAlert(`${action}失败: ` + failed[0].error);
  } else if (failed.length) {
    const lines = failed.slice(0, 5).map(x => `· ${x.title || x.uid}: ${x.error}`);
    await appAlert(`已${action} ${gone.size} 个，${failed.length} 个操作失败:\n\n`
      + lines.join('\n') + (failed.length > 5 ? '\n…' : ''));
  }
  return { gone, failed };
}

async function deletePickedSessions() {
  const result = await deleteSessions([...pickedSessions]);
  if (!result) return;
  // 删不掉的（多半还在运行）留在选择里，用户停掉会话后可以直接再点删除。
  pickedSessions.clear();
  result.failed.forEach(x => pickedSessions.add(x.uid));
  if (result.failed.length) { renderSide(); renderPickBar(); } else setPicking(false);
}

async function stopPickedSessions() {
  if (sessionStopBusy || sessionDeleteBusy) return;
  const targets = pickedStopTargets();
  if (!targets.length) return;
  // 全部停在输入框（空闲）时直接停；有在轮转、等回答或状态未知的才确认。
  if (!targets.every(s => !s.pending && sessionTurn(s.uid) === 'idle')
      && !await appConfirm(`停止所选的 ${targets.length} 个运行中会话?\n\n会话记录和草稿会保留，已结束的会话会跳过。`)) return;
  await stopSessionTargets(targets);
}

async function stopSessionTargets(targets, onProgress = () => {}) {
  sessionStopBusy = true;
  const progress = sessionStopProgress = {total: targets.length, stopped: 0, settled: 0,
    failed: 0, uncertain: 0, details: [], refreshError: false, phase: 'stopping',
    results: new Map(targets.map(row => [row.uid, {state: 'queued', message: ''}]))};
  const publish = () => {
    const results = [...progress.results.values()];
    progress.stopped = results.filter(result => result.state === 'stopped').length;
    progress.failed = results.filter(result => result.state === 'failed').length;
    progress.uncertain = results.filter(result => result.state === 'uncertain').length;
    progress.details = targets.flatMap(row => {
      const result = progress.results.get(row.uid);
      return ['failed', 'uncertain'].includes(result.state) ? [`「${row.title}」${result.message}`] : [];
    });
    if (progress.refreshError) progress.details.push(progress.refreshError);
    renderPickBar();
    onProgress(progress);
  };
  $('#side-stop-details').open = false;
  publish();
  let next = 0;
  const stopNext = async () => {
    while (next < targets.length) {
      const target = targets[next++], outcome = progress.results.get(target.uid);
      outcome.state = 'stopping';
      publish();
      try {
        if (target.pending) {
          const result = await post('api/term/kill', { record_id: target.record_id,
            instance_id: target.instance_id, ...(HUB_MODE ? { _node: target.node_id } : {}) });
          if (result.error) throw new Error(result.error);
          const current = T.pending.find(row => row.record_id === target.record_id && row.node_id === target.node_id);
          if (current) Object.assign(current, result);
          if (!['exited', 'failed'].includes(result.state)) {
            outcome.state = 'uncertain';
            outcome.message = '停止请求已发送，尚未确认退出';
            continue;
          }
          outcome.state = 'stopped';
        } else {
          const result = await requestSessionStop(target);
          if (result.stage === 'uncertain') {
            outcome.state = 'uncertain';
            outcome.message = STOP_STAGE_TEXT.uncertain;
          } else {
            // HTTP 200 can be a no-op (stopped:false), not exit evidence.
            outcome.state = result.stopped === true ? 'stopped' : 'verifying';
          }
        }
      } catch (error) {
        outcome.state = 'failed';
        outcome.message = `停止失败：${error.message || error}`;
      } finally {
        progress.settled++;
        paintLive();
        publish();
      }
    }
  };
  try {
    await Promise.all(Array.from({length: Math.min(sessionStopConcurrency(), targets.length)}, stopNext));
    progress.phase = 'verifying';
    publish();
    const live = await refreshLive(true);
    const liveUids = new Set([...(live?.uids || []), ...(live?.sdk_child_uids || [])]);
    for (const target of targets) {
      const outcome = progress.results.get(target.uid);
      if (target.pending || !['stopped', 'verifying'].includes(outcome.state)) continue;
      const known = live && live.known !== false && (!HUB_MODE
        || (Nodes.list.some(node => node.id === target.node_id && node.online !== false)
          && !(live.errors || []).some(error => error.node_id === target.node_id)));
      if (known && !liveUids.has(target.uid)) {
        outcome.state = 'stopped';
      } else if (liveUids.has(target.uid) || outcome.state === 'verifying') {
        outcome.state = 'uncertain';
        outcome.message = liveUids.has(target.uid)
          ? '停止后复查仍在运行，未确认退出；保留在列表中，不会自动重试'
          : '无法读取最新运行状态，尚未确认退出';
      }
    }
    publish();
    if (typeof loadTermList === 'function') await loadTermList();
    paintLive();
  } catch (error) {
    progress.refreshError = `停止请求已处理，刷新状态失败：${error.message || error}`;
    for (const outcome of progress.results.values()) if (outcome.state === 'verifying') {
      outcome.state = 'uncertain';
      outcome.message = '停止返回未确认退出，刷新状态失败';
    }
  } finally {
    sessionStopBusy = false;
    progress.phase = 'done';
    publish();
  }
}

/** 挂载子会话指附属关系（nest_parent）下的会话，不含会话内的子代理。
 *  按需模式收起的分支没有子行：child_count 含子代理数（agents），扣掉后才是挂载数。 */
function sessionHasMountedChildren(row) {
  if (!row?.uid || row.pending || row.agent_id) return false;
  if (nestDescendantUids(row.uid).size) return true;
  return sidebarLazy() && (row.child_count || 0) - (row.agents || 0) > 0;
}

function treeStopUnavailable(row) {
  if (!SessionDockCapabilities.allows('live')) return '运行状态未知，不能停止会话树。';
  if (sessionStopBusy || sessionDeleteBusy) return '正在停止或删除会话，请稍候。';
  // 按需模式可能有未加载的分支，点击时再读完整目录判断。
  if (row && !sidebarLazy() && ![row.uid, ...nestDescendantUids(row.uid)].some(sessionStoppable))
    return '会话树中没有运行中的会话。';
  return '';
}

function paintTreeStopAvailability(button, row) {
  if (!button) return;
  button.hidden = !sessionHasMountedChildren(row);
  setControlUnavailable(button, button.hidden ? '' : treeStopUnavailable(row));
}

async function fetchCatalogWithLive(force = false) {
  const query = force ? '?force=1' + (HUB_MODE ? '&online_only=1' : '') : (HUB_MODE ? '?online_only=1' : '');
  const [{response, data}, live] = await Promise.all([
    SessionDockNetwork.readList(appUrl('api/sessions' + query), {signal: AbortSignal.timeout(15000)}),
    refreshLive(true, true),
  ]);
  if (!response.ok) throw new Error(`HTTP ${response.status}`);
  if (!Array.isArray(data.sessions)) throw new Error('会话列表格式错误');
  applyNodeState(data, 'sessions');
  if (!live || live.known === false) throw new Error('运行状态未知');
  return {data, live};
}

/** 停止前读完整目录与运行状态：范围是此会话及所有挂载的下级会话，不受筛选和按需折叠影响。 */
async function sessionTreeStopTargets(uid) {
  const {data} = await fetchCatalogWithLive();
  const rows = data.sessions.filter(row => !row.agent_id);
  const byUid = new Map(rows.map(row => [row.uid, row]));
  const listed = rows.filter(row => !row.pending_delete && !hiddenForkParent(row)
    && !(row.continued_in && byUid.has(row.continued_in)));
  const root = byUid.get(uid);
  if (!root) throw new Error('会话已不在列表中');
  const descendants = nestDescendantUids(uid, listed, rows);
  return {root, mounted: descendants.size, targets: [root, ...listed.filter(row => descendants.has(row.uid))]
    .filter(row => sessionStoppable(row.uid) && !sessionStopUnavailable(row))};
}

async function stopSessionTree(uid) {
  if (sessionStopBusy || sessionDeleteBusy) return;
  let tree;
  try {
    tree = await sessionTreeStopTargets(uid);
  } catch (error) {
    await appAlert(`停止会话树失败：${error.message || error}`);
    return;
  }
  const {root, mounted, targets} = tree;
  if (!mounted) { await appAlert(`「${root.title}」当前没有挂载的子会话。`); return; }
  if (!targets.length) { await appAlert(`「${root.title}」及其 ${mounted} 个挂载子会话都没有在运行。`); return; }
  // 与多选停止相同：全部停在输入框（空闲）时直接停；有在轮转、等回答或状态未知的才确认。
  if (!targets.every(s => sessionTurn(s.uid) === 'idle')
      && !await appConfirm(`停止会话树「${root.title}」?\n\n将停止此会话及其 ${mounted} 个挂载子会话中运行中的 ${targets.length} 个会话。会话记录和草稿会保留。`)) return;
  let last = null;
  await stopSessionTargets(targets, progress => { last = progress; });
  if (last?.details.length) {
    await appAlert(`停止会话树未全部确认\n\n已停止 ${last.stopped}/${last.total}，失败 ${last.failed}，未确认 ${last.uncertain}\n\n${last.details.join('\n')}`);
  }
}

$('#side-pick-cancel').onclick = () => S.nestAttach ? setNestAttach('') : setPicking(false);
$('#side-pick-all').onclick = pickAllVisible;

// Read the complete catalog independently of lazy children, search and filters.
// Pending launches lack a last-update timestamp and remain outside this action.
let sessionCleanupBusy = false;
let sessionCleanupTargets = [];
let sessionCleanupDaysInDialog = 2;
// Only numeric age buckets survive a check; candidate rows belong to the open dialog.
const CLEANUP_INTERVAL_MS = 3 * 60 * 60 * 1000;
let cleanupCounts = null;
let cleanupCountTimer = 0;
let cleanupCountRequest = null;
let cleanupCountDue = 0;
function cleanupAgeDay(updated, now) {
  return Math.ceil((now - Date.parse(updated)) / 86400000) - 1;
}
function paintCleanupCount() {
  const button = $('#session-cleanup'), days = sessionCleanupDays();
  const known = cleanupCounts?.ready;
  const count = known ? Object.entries(cleanupCounts.days).reduce((sum, [age, n]) => sum + (+age >= days ? n : 0), 0) : null;
  $('#session-cleanup-count').textContent = known ? String(count) : '?';
  button.classList.toggle('cleanup-warn', known && count > 30 && count <= 100);
  button.classList.toggle('cleanup-danger', known && count > 100);
  button.title = `清扫：超过 ${days} 天未更新的活跃会话${known ? ` ${count} 个` : '，数量待检查'}`
    + (cleanupCounts?.checked_at ? `；上次检查 ${new Date(cleanupCounts.checked_at).toLocaleString()}` : '')
    + (cleanupCounts?.partial ? '；部分机器无法读取' : '')
    + (cleanupCounts?.error ? `；更新失败：${cleanupCounts.error}` : '')
    + '；每 3 小时更新，打开弹窗实时检查';
  button.ariaLabel = `清扫会话${known ? `，${count} 个` : '，数量未知'}`;
  const label = button.querySelector('.menu-label');
  if (label) label.textContent = button.ariaLabel;
}
function scheduleCleanupCount(delay) {
  clearTimeout(cleanupCountTimer);
  cleanupCountDue = Date.now() + delay;
  cleanupCountTimer = setTimeout(refreshCleanupCount, delay);
}
async function refreshCleanupCount() {
  if (SessionDockNetwork.paused || cleanupCountRequest || !SessionDockCapabilities.allows('cleanup_counts')) return;
  cleanupCountRequest = (async () => {
    try {
      const response = await fetch(appUrl('api/sessions/cleanup-counts'), {signal: AbortSignal.timeout(15000)});
      if (!response.ok) throw new Error(`HTTP ${response.status}`);
      const data = await response.json();
      if (data?.ready && data.days && (!cleanupCounts?.ready || data.checked_at > cleanupCounts.checked_at)) cleanupCounts = data;
      else if (data?.error) cleanupCounts = {...cleanupCounts, error: data.error};
      paintCleanupCount();
      // Startup and an in-progress scheduled scan need only a tiny summary read.
      scheduleCleanupCount(data?.next_check_at ? Math.max(5000, data.next_check_at - Date.now() + 1000) : 5000);
    } catch (error) {
      cleanupCounts = {...cleanupCounts, error: error.message || String(error)};
      paintCleanupCount();
      scheduleCleanupCount(CLEANUP_INTERVAL_MS);
    } finally { cleanupCountRequest = null; }
  })();
  return cleanupCountRequest;
}
addEventListener('sessiondock-network-resumed', () => {
  if (Date.now() >= cleanupCountDue) void refreshCleanupCount();
});
function sessionCleanupDays() {
  const days = Number(store.get('cleanupDays', 2));
  return Number.isInteger(days) && days > 0 ? days : 2;
}
async function staleActiveSessions(days) {
  const {data, live} = await fetchCatalogWithLive(true);
  const now = Date.now(), running = new Set(live.uids);
  const active = data.sessions.filter(row => !row.agent_id && !row.stale && running.has(row.uid)
    && !['sessions', 'live'].some(kind => Nodes.errors.get(kind)?.some(error => error.node_id === row.node_id))
    && (!HUB_MODE || Nodes.list.some(node => node.id === row.node_id && node.online !== false)));
  const buckets = {};
  for (const row of active) {
    const age = cleanupAgeDay(row.updated, now);
    if (Number.isFinite(age) && age >= 1) buckets[age] = (buckets[age] || 0) + 1;
  }
  cleanupCounts = {ready: true, checked_at: now, days: buckets, partial: !!cleanupUnavailableNote()};
  paintCleanupCount();
  return active.filter(row => Date.parse(row.updated) < now - days * 86400000);
}
function paintCleanupList(targets, progress = null) {
  const list = $('#session-cleanup-list');
  const existing = new Map([...list.querySelectorAll('[data-uid]')].map(row => [row.dataset.uid, row]));
  list.querySelector('.trash-empty')?.remove();
  const labels = {queued: '等待停止', stopping: '正在停止…', verifying: '正在确认是否退出…',
    failed: '停止失败', uncertain: '尚未确认退出'};
  for (const target of targets) {
    const result = progress?.results.get(target.uid);
    if (result?.state === 'stopped') continue;
    let row = existing.get(target.uid);
    existing.delete(target.uid);
    if (!row) {
      row = el('div', 'trash-item cleanup-item');
      row.dataset.uid = target.uid;
      row.append(el('div', 'trash-main cleanup-session-label'), el('div', 'cleanup-session-status'));
      list.append(row);
    }
    const label = row.querySelector('.cleanup-session-label');
    label.textContent =
      `${target.node_name ? target.node_name + ' · ' : ''}${SOURCES[target.source]?.name || target.source} · ${target.title || target.sid} · ${fmtTime(target.updated)}`;
    label.title = label.textContent;
    const status = row.querySelector('.cleanup-session-status');
    status.textContent = result ? result.message || labels[result.state] : '';
    status.title = status.textContent;
    row.dataset.state = result?.state || 'preview';
  }
  for (const row of existing.values()) row.remove();
  if (!list.children.length && progress) {
    list.append(el('div', 'trash-empty', progress.phase === 'done'
      ? progress.total ? '清扫完成，目标会话均已确认退出。' : '复查后没有需要停止的会话。'
      : '正在复核停止结果…'));
  }
}

function cleanupUnavailableNote() {
  const unavailable = HUB_MODE ? Nodes.list.filter(node => node.online === false
    || ['sessions', 'live'].some(kind => Nodes.errors.get(kind)?.some(error => error.node_id === node.id))) : [];
  return unavailable.length ? ` 无法读取的机器已跳过：${unavailable.map(node => node.name).join('、')}。` : '';
}
$('#session-cleanup').onclick = async () => {
  if (sessionCleanupBusy || sessionStopBusy || sessionDeleteBusy) return;
  const dialog = $('#session-cleanup-dialog'), status = $('#session-cleanup-status');
  sessionCleanupTargets = [];
  sessionCleanupDaysInDialog = sessionCleanupDays();
  $('#session-cleanup-description').textContent =
    `停止最后更新距今超过 ${sessionCleanupDaysInDialog} 天的活跃会话。范围为所有已启用机器及 Agent，不受当前筛选影响；会话记录和草稿保留。天数可在设置 → 功能中修改。`;
  sessionCleanupBusy = true;
  $('#session-cleanup-start').disabled = true;
  $('#session-cleanup-close').disabled = true;
  $('#session-cleanup-close').textContent = '取消';
  status.textContent = '正在检查活跃会话及最后更新时间…';
  paintCleanupList([]);
  dialog.showModal();
  try {
    if (!SessionDockCapabilities.allows('live')) throw new Error('运行状态未知，无法清扫会话。');
    sessionCleanupTargets = await staleActiveSessions(sessionCleanupDaysInDialog);
    status.textContent = (sessionCleanupTargets.length
      ? `找到 ${sessionCleanupTargets.length} 个超过 ${sessionCleanupDaysInDialog} 天未更新的活跃会话。`
      : `没有超过 ${sessionCleanupDaysInDialog} 天未更新的活跃会话。`) + cleanupUnavailableNote();
    paintCleanupList(sessionCleanupTargets);
    $('#session-cleanup-start').disabled = !sessionCleanupTargets.length;
  } catch (error) {
    status.textContent = `检查失败：${error.message || error}`;
  } finally {
    sessionCleanupBusy = false;
    $('#session-cleanup-close').disabled = false;
  }
};
$('#session-cleanup-close').onclick = () => {
  if (!sessionCleanupBusy) $('#session-cleanup-dialog').close();
};
$('#session-cleanup-dialog').addEventListener('close', () => {
  sessionCleanupTargets = [];
  $('#session-cleanup-list').replaceChildren();
});
$('#session-cleanup-dialog').addEventListener('cancel', event => {
  if (sessionCleanupBusy) event.preventDefault();
});
$('#session-cleanup-start').onclick = async () => {
  if (sessionCleanupBusy || sessionStopBusy || sessionDeleteBusy) return;
  sessionCleanupBusy = true;
  $('#session-cleanup-start').disabled = true;
  $('#session-cleanup-close').disabled = true;
  const status = $('#session-cleanup-status');
  status.textContent = '正在复查会话状态…';
  try {
    const confirmed = new Set(sessionCleanupTargets.map(row => row.uid));
    const targets = (await staleActiveSessions(sessionCleanupDaysInDialog)).filter(row => confirmed.has(row.uid));
    const skipped = confirmed.size - targets.length;
    const countsBeforeStop = cleanupCounts;
    await stopSessionTargets(targets, progress => {
      status.textContent = `已停止 ${progress.stopped}/${progress.total}，失败 ${progress.failed}，未确认 ${progress.uncertain}`
        + (skipped ? `；已更新或退出等会话跳过 ${skipped} 个` : '') + cleanupUnavailableNote();
      paintCleanupList(targets, progress);
      const remaining = {...countsBeforeStop.days};
      for (const target of targets) {
        if (progress.results.get(target.uid)?.state !== 'stopped') continue;
        const age = cleanupAgeDay(target.updated, countsBeforeStop.checked_at);
        if (remaining[age]) remaining[age]--;
      }
      cleanupCounts = {...countsBeforeStop, days: remaining, checked_at: Date.now()};
      paintCleanupCount();
      if (progress.refreshError) status.textContent += `；${progress.refreshError}`;
    });
  } catch (error) {
    status.textContent = `清扫失败：${error.message || error}`;
  } finally {
    sessionCleanupBusy = false;
    $('#session-cleanup-close').disabled = false;
    $('#session-cleanup-close').textContent = '完成';
  }
};

/** 选中的会话里能改附属关系的：真实会话行，不是待定启动或分叉父行。 */
function pickedNestable() {
  if (!SessionDockCapabilities.allows('metadata')) return [];
  const rows = new Map(sidebarSessions().map(session => [session.uid, session]));
  return [...pickedSessions].filter(uid => {
    const row = rows.get(uid);
    return !!row && !row.pending && !row.fork_parent;
  });
}

/* ---------- 会话行的右键 / 长按菜单 ---------- */
// 删除入口不再常驻占位：右键（手机长按）某条会话，才给出删除和进入多选。
const LONG_PRESS_MS = 480;
const LONG_PRESS_SLOP = 12;   // 手指按住时的自然微动不该算滑动
let menuUid = '';
let longPress = { timer: 0, x: 0, y: 0 };
let suppressItemClick = false;

function openItemMenu(uid, x, y) {
  const menu = $('#item-menu');
  closeItemMenu();
  menuUid = uid;
  const list = sidebarSessions();
  const row = list.find(session => session.uid === uid);
  const parent = !!row?.fork_parent;
  const nested = !!(row?.nest_parent?.source && row.nest_parent.sid);
  const nestable = SessionDockCapabilities.allows('metadata') && !!row && !row.pending && !parent;
  // Keep every action in its fixed position, with the same unavailable hints as
  // other controls. The shared capture handler blocks mouse, touch and keyboard clicks.
  const unavailable = {
    'copy-identity': !row?.sid ? '此会话尚无原生会话标识。' : '',
    hide: !parent ? '仅分叉父会话可隐藏。' : '',
    detach: !nestable || !nested ? '此会话当前没有附属关系。' : '',
    attach: !nestable ? '此会话当前不能设置附属关系。' : '',
    'delete-tree': treeDeleteUnavailable(row),
    group: !SessionDockCapabilities.allows('metadata') || !row || row.pending || !globalThis.SessionDockGroups?.available
      ? '此会话当前不能保存分组。' : '',
    pick: parent ? '分叉父会话不能加入多选。' : '',
  };
  for (const button of menu.querySelectorAll('button[data-act]')) {
    button.hidden = false;
    if (button.dataset.act !== 'clone') setControlUnavailable(button, unavailable[button.dataset.act]);
  }
  paintItemDeleteAction(row);
  paintSessionRunMenu(row);
  paintTreeStopAvailability(menu.querySelector('[data-act="stop-tree"]'), row);
  paintTransferAvailability(menu.querySelector('[data-act="clone"]'), uid);
  paintTransferFreezeControls();
  menu.hidden = false;
  placeFixedMenu(menu, x, y);
  menu.querySelector('button:not([aria-disabled="true"])')?.focus({ preventScroll: true });
}

function closeItemMenu() {
  globalThis.SessionDockGroups?.closeMenu();
  $('#item-menu').hidden = true;
  $('#pick-menu').hidden = true;
  menuUid = '';
}

function paintPickMenu() {
  const picked = pickedSessions.size;
  const pendingRows = [...pendingTmuxSessions(), ...(typeof T !== 'undefined' ? T.sdkSessions.filter(row => SdkView.pending(row.uid)) : [])];
  const pending = pendingRows.filter(row => pickedSessions.has(row.uid)).length;
  const action = pending ? (pending === picked ? '丢弃' : '删除 / 丢弃') : '删除';
  const busy = sessionStopBusy || sessionDeleteBusy ? '正在停止或删除会话。' : '';
  const group = globalThis.SessionDockGroups;
  const canAttach = SessionDockCapabilities.allows('metadata');
  const attachable = pickedNestable().length;
  const stoppable = pickedStopTargets().length;
  const setAction = (id, label, count, reason) => {
    const button = $(id);
    button.textContent = count ? `${label} (${count})` : label;
    setControlUnavailable(button, busy || (count ? '' : reason));
  };
  setControlUnavailable($('#side-pick-copy-identity'), pickedSessionIdentities().length ? '' : '所选会话中没有可复制的原生标识。');
  $('#side-pick-group').hidden = !group?.available;
  $('#pick-menu [role="separator"]').hidden = !group?.available && !canAttach;
  setControlUnavailable($('#side-pick-group'), group?.canAssign(pickedSessions) ? '' : '所选会话当前不能保存分组。');
  $('#side-pick-attach').hidden = !canAttach;
  setAction('#side-pick-attach', '附属到…', attachable, '所选会话当前不能设置附属关系。');
  setAction('#side-pick-stop', '停止', stoppable, '所选会话中没有可停止的会话。');
  setAction('#side-pick-delete', action, picked, '请先勾选会话。');
}

function openSidebarMenu(row, x, y) {
  if (!S.picking) {
    openItemMenu(row.dataset.uid, x, y);
    return;
  }
  closeItemMenu();
  const menu = $('#pick-menu');
  paintPickMenu();
  menu.hidden = false;
  placeFixedMenu(menu, x, y);
  (menu.querySelector('button:not([hidden]):not([aria-disabled="true"])') || menu.querySelector('button')).focus({preventScroll: true});
}

async function copySessionIdentities(rows) {
  if (!rows.length) return;
  const text = rows.map(row => {
    const machine = row.node_name || Nodes.list.find(node => node.id === row.node_id)?.name
      || (!HUB_MODE ? serverHostname : '') || '(未知)';
    return `机器：${machine}\n目录：${row.cwd || '(未知)'}\nagent：${row.source}\nSID：${row.sid}`;
  }).join('\n\n');
  try {
    await copyFileText(text);
  } catch (error) {
    await appAlert(`复制会话标识失败：${error.message || error}`);
  }
}

function cancelLongPress() {
  clearTimeout(longPress.timer);
  longPress.timer = 0;
}

const menuTarget = e => e.target.closest('#side .item');

// 桌面端允许从会话标题、目录和元信息里复制文字。拖选结束时浏览器仍会派发
// click；这不是打开会话的意图，而且重画左栏会立即销毁刚建立的 Selection。
// 自动列表更新也要等用户清掉选区后再画，否则活跃会话一刷新，蓝色选区就消失。
let sidebarRenderDeferred = false;
let sidebarRenderFlushTimer = 0;
let sidebarTextPointer = null;

function sidebarTextSelectionActive() {
  const selection = getSelection();
  const side = $('#side');
  return !!selection && !selection.isCollapsed && !!selection.toString()
    && !!side && side.contains(selection.anchorNode) && side.contains(selection.focusNode);
}

const sidebarTextSelectionProtected = () => !!sidebarTextPointer || sidebarTextSelectionActive();

function scheduleDeferredSidebarRender() {
  if (!sidebarRenderDeferred || sidebarTextSelectionProtected() || transferSidebarPaused() || sidebarRenderFlushTimer) return;
  sidebarRenderFlushTimer = setTimeout(flushDeferredSidebarRender, 0);
}

function flushDeferredSidebarRender() {
  sidebarRenderFlushTimer = 0;
  if (!sidebarRenderDeferred || sidebarTextSelectionProtected() || transferSidebarPaused()) return;
  const side = $('#side');
  const top = side?.scrollTop || 0;
  sidebarRenderDeferred = false;
  renderSide();
  if (side) side.scrollTop = top;
  paintLive();
}

document.addEventListener('selectionchange', () => {
  scheduleDeferredSidebarRender();
});

$('#side').addEventListener('pointerdown', event => {
  if (event.pointerType !== 'mouse' || event.button !== 0 || S.picking
      || !event.target.closest('.t, .m, .cwd, .snip, .gname')) return;
  sidebarTextPointer = {id: event.pointerId, x: event.clientX, y: event.clientY, moved: false};
});

document.addEventListener('pointermove', event => {
  if (!sidebarTextPointer || sidebarTextPointer.id !== event.pointerId) return;
  if (Math.abs(event.clientX - sidebarTextPointer.x) > 3
      || Math.abs(event.clientY - sidebarTextPointer.y) > 3) sidebarTextPointer.moved = true;
});

document.addEventListener('pointerup', event => {
  if (!sidebarTextPointer || sidebarTextPointer.id !== event.pointerId) return;
  const pointer = sidebarTextPointer;
  setTimeout(() => {
    if (sidebarTextPointer !== pointer) return;
    sidebarTextPointer = null;
    scheduleDeferredSidebarRender();
  }, 0);
});

document.addEventListener('pointercancel', event => {
  if (!sidebarTextPointer || sidebarTextPointer.id !== event.pointerId) return;
  sidebarTextPointer = null;
  scheduleDeferredSidebarRender();
});

$('#side').addEventListener('click', event => {
  const dragged = !!sidebarTextPointer?.moved;
  sidebarTextPointer = null;
  if (!dragged && !sidebarTextSelectionActive()) {
    scheduleDeferredSidebarRender();
    return;
  }
  event.stopPropagation();
  event.preventDefault();
}, true);

$('#side').addEventListener('contextmenu', e => {
  const row = menuTarget(e);
  if (!row?.dataset.uid || S.nestAttach) return;
  e.preventDefault();
  openSidebarMenu(row, e.clientX, e.clientY);
});

$('#side').addEventListener('pointerdown', e => {
  suppressItemClick = false;
  if (e.pointerType === 'mouse') return;             // 鼠标走 contextmenu
  const row = menuTarget(e);
  if (!row?.dataset.uid || S.nestAttach) return;
  cancelLongPress(); // A second finger must not leave the first hold timer alive.
  longPress = { timer: 0, x: e.clientX, y: e.clientY };
  longPress.timer = setTimeout(() => {
    longPress.timer = 0;
    suppressItemClick = true;                        // 长按不该顺手打开会话
    navigator.vibrate?.(12);
    openSidebarMenu(row, longPress.x, longPress.y);
  }, LONG_PRESS_MS);
});

$('#side').addEventListener('pointermove', e => {
  if (!longPress.timer) return;
  if (Math.abs(e.clientX - longPress.x) > LONG_PRESS_SLOP
      || Math.abs(e.clientY - longPress.y) > LONG_PRESS_SLOP) cancelLongPress();
});
for (const type of ['pointerup', 'pointercancel', 'pointerleave']) {
  $('#side').addEventListener(type, cancelLongPress);
}
$('#side').addEventListener('scroll', () => {
  cancelLongPress();
  if (!$('#item-menu').hidden) closeItemMenu();
});
$('#side').addEventListener('wheel', () => {
  if (!$('#pick-menu').hidden) closeItemMenu();
}, {passive: true});

// 长按结束时浏览器仍会补一次 click，必须在捕获阶段吃掉。
$('#side').addEventListener('click', e => {
  if (!suppressItemClick) return;
  suppressItemClick = false;
  e.stopPropagation();
  e.preventDefault();
}, true);

$('#item-menu').onclick = async e => {
  const button = e.target.closest('button[data-act]');
  if (!button || button.getAttribute('aria-disabled') === 'true') return;
  const uid = menuUid;
  if (button.dataset.act === 'group') { globalThis.SessionDockGroups?.showMenu([uid], button); return; }
  closeItemMenu();
  if (!uid) return;
  if (button.dataset.act === 'copy-identity') {
    const row = sidebarSessions().find(session => session.uid === uid);
    if (row?.sid) await copySessionIdentities([row]);
    return;
  }
  if (button.dataset.act === 'stop-tree') { await stopSessionTree(uid); return; }
  if (button.dataset.act === 'delete-tree') { await deleteSessionTree(uid); return; }
  if (button.dataset.act === 'clone') { await cloneSessionGroup(uid); return; }
  if (button.dataset.act === 'hide') {
    await setForkParentVisibility([uid], false);
    return;
  }
  if (button.dataset.act === 'detach') {
    await setSessionNest(uid, {parent_uid: null});
    return;
  }
  if (button.dataset.act === 'attach') {
    setNestAttach(uid);
    return;
  }
  if (button.dataset.act === 'pick') {
    pickedSessions.add(uid);       // 从哪条进入多选，就先勾上哪条
    setPicking(true);
    return;
  }
  if (button.dataset.runMode) {
    const row = S.sessions.find(x => x.uid === uid) || sidebarSessions().find(x => x.uid === uid);
    if (row) await toggleSessionRun(row, null, button.dataset.runIntent, button.dataset.runMode, true);
    return;
  }
  const row = sidebarSessions().find(session => session.uid === uid);
  const {launch, unavailable} = sessionDeleteState(row);
  if (unavailable) return;
  if (launch && typeof deletePendingSession === 'function') {
    await deletePendingSession(launch);
    return;
  }
  await deleteSessions([uid]);
};

$('#pick-menu').onclick = e => {
  const button = e.target.closest('button[data-act]');
  if (!S.picking || !button || button.getAttribute('aria-disabled') === 'true') return;
  const action = button.dataset.act;
  if (action === 'group') { globalThis.SessionDockGroups?.showMenu(pickedSessions, button); return; }
  if (action !== 'copy-identity' && (sessionStopBusy || sessionDeleteBusy)) return;
  closeItemMenu();
  if (action === 'copy-identity') void copySessionIdentities(pickedSessionIdentities());
  else if (action === 'attach') setNestAttach(pickedNestable());
  else if (action === 'stop') void stopPickedSessions();
  else if (action === 'delete') void deletePickedSessions();
};
$('#pick-menu').onkeydown = e => {
  if (!['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(e.key)) return;
  e.preventDefault();
  const buttons = [...$('#pick-menu').querySelectorAll('button:not([hidden])')];
  const index = buttons.indexOf(document.activeElement);
  buttons[e.key === 'Home' ? 0 : e.key === 'End' ? buttons.length - 1
    : (index + (e.key === 'ArrowDown' ? 1 : buttons.length - 1)) % buttons.length]?.focus();
};

document.addEventListener('pointerdown', e => {
  if ((!$('#item-menu').hidden || !$('#pick-menu').hidden)
      && !e.target.closest('#item-menu, #pick-menu, #session-group-menu')) closeItemMenu();
}, true);
addEventListener('resize', closeItemMenu);

function starButtonMarkup(uid, starred, cls = '', id = '') {
  const label = starred ? '取消星标' : '标为星标';
  return `<button type="button"${id ? ` id="${id}"` : ''}
    class="star-toggle ${cls}${starred ? ' on' : ''}" data-star-uid="${esc(uid)}"
    title="${label}" aria-label="${label}" aria-pressed="${starred}"
    ${S.starBusy.has(uid) ? 'disabled' : ''}>${uiIcon(starred ? 'star-filled' : 'star')}</button>`;
}

function paintStarButton(button, starred, busy = false) {
  if (!button) return;
  const label = starred ? '取消星标' : '标为星标';
  const changed = button.classList.contains('on') !== starred;
  button.classList.toggle('on', starred);
  button.title = button.ariaLabel = label;
  button.setAttribute('aria-pressed', String(starred));
  button.disabled = busy;
  if (changed) button.innerHTML = uiIcon(starred ? 'star-filled' : 'star');
  labelSessionAction(button);
}

function applySessionStar(uid, starred, starredAt = null) {
  for (const rows of [S.sessions, S.results || []]) {
    const row = rows.find(s => s.uid === uid);
    if (!row) continue;
    row.starred = starred;
    if (starredAt) row.starred_at = starredAt;
    else delete row.starred_at;
  }
  for (const entry of cache.values()) {
    if (entry.meta?.uid !== uid) continue;
    entry.meta.starred = starred;
    if (starredAt) entry.meta.starred_at = starredAt;
    else delete entry.meta.starred_at;
  }
}

function applyForkParentVisibility(uid, visible) {
  sidebarRowMutationRevision++;
  for (const rows of [S.sessions, S.results || []]) {
    const row = rows.find(session => session.uid === uid);
    if (row?.fork_parent) row.fork_parent_visible = visible;
  }
  for (const entry of cache.values()) {
    if (entry.meta?.uid === uid && entry.meta.fork_parent) {
      entry.meta.fork_parent_visible = visible;
    }
  }
}

async function setForkParentVisibility(uids, visible, button = null) {
  const unique = [...new Set(uids)].filter(Boolean);
  if (!unique.length) return {updated: [], errors: []};
  if (button) button.disabled = true;
  try {
    const data = await postJson('api/sessions/fork-visibility', {uids: unique, visible});
    for (const row of data.updated || []) {
      applyForkParentVisibility(row.uid, !!row.fork_parent_visible);
    }
    renderNodes();
    renderChips();
    renderSide();
    showSessionCount();
    const selected = S.sessions.find(session => session.uid === S.sel);
    if (selected) renderSessionAction(selected);
    renderForkChainMenu();
    if (data.errors?.length) {
      await appAlert(`父会话显示状态有 ${data.errors.length} 项未保存：${data.errors[0].error}`);
    }
    return data;
  } catch (error) {
    await appAlert('父会话显示状态保存失败: ' + error.message);
    return null;
  } finally {
    if (button) button.disabled = false;
  }
}

function refreshStarPresentation(uid) {
  const side = $('#side');
  const top = side?.scrollTop || 0;
  renderSide();
  if (side) side.scrollTop = top;
  if (S.sel === uid) paintStarButton($('#a-star'), sessionStarred(uid), S.starBusy.has(uid));
}

async function toggleSessionStar(uid) {
  if (!uid || S.starBusy.has(uid)) return;
  const before = sessionStarred(uid);
  const wanted = !before;
  S.starBusy.add(uid);
  applySessionStar(uid, wanted);
  refreshStarPresentation(uid);
  try {
    const data = await postJson('api/session/star', {uid, starred: wanted});
    applySessionStar(uid, !!data.starred, data.starred_at || null);
  } catch (error) {
    applySessionStar(uid, before);
    const stat = $('#stat');
    if (stat) {
      stat.textContent = ' 星标保存失败';
      stat.classList.add('err');
      setTimeout(() => { stat.classList.remove('err'); showSessionCount(); }, 1800);
    }
    console.error('星标保存失败', error);
  } finally {
    S.starBusy.delete(uid);
    refreshStarPresentation(uid);
  }
}

/* ---------- 跟随终端里的回滚 ----------
 * Claude 在自己的画面上回滚后，服务端固定显示到回滚点并在会话上标记 `cli`；
 * 下一条原生输入写入后自动失效。不写原生记录，也不给 CLI 发任何信号。 */
function renderTimelinePinNotice(meta) {
  $('#timeline-pin-notice')?.remove();
  if (!meta || meta.agent_id || !meta.timeline_pin
      || typeof meta.timeline_pin !== 'object') return;
  const detail = $('#detail');
  if (!detail) return;
  const pin = meta.timeline_pin;
  // The next native input settles a terminal rewind, so a retired one needs
  // no notice and an active one offers nothing to undo.
  if (!pin.cli || pin.retired) return;
  const notice = document.createElement('div');
  notice.id = 'timeline-pin-notice';
  notice.setAttribute('role', 'status');
  notice.dataset.cli = 'true';
  notice.style.cssText = 'display:flex;flex-wrap:wrap;align-items:center;gap:6px 10px;'
    + 'padding:8px 12px;flex:none;border-bottom:1px solid var(--border);font-size:13px';
  const text = document.createElement('span');
  text.textContent = '已同步终端里的回滚，显示到回滚点为止';
  notice.append(text);
  const heading = detail.querySelector(':scope > .dhead');
  if (heading) heading.after(notice); else detail.prepend(notice);
}

const filterShortcutHint = '点击选择或取消；右键或长按只选此项，再操作同一项恢复上次多选';

function rememberMultipleFilters(key, ids, off) {
  if (ids.filter(id => !off.has(id)).length > 1) {
    store.set(key + '.lastMultiple', [...off]);
  }
}

function shortcutFilterOff(key, ids, off, selected) {
  const others = ids.filter(id => id !== selected);
  if (!off.has(selected) && others.every(id => off.has(id))) {
    const saved = store.get(key + '.lastMultiple', null);
    if (!Array.isArray(saved)) return off;
    const restored = new Set(saved);
    return ids.filter(id => !restored.has(id)).length > 1 ? restored : off;
  }
  rememberMultipleFilters(key, ids, off);
  return new Set(others);
}

function applySourceFilterChange() {
  store.set('off', [...S.off]);
  renderChips(); renderSide();
  if (HUB_MODE && S.results !== null) void runSearch();
}

function shortcutSourceFilter(source) {
  if (!Object.hasOwn(SOURCES, source)) return false;
  const control = document.querySelector(`#chips button[data-source="${CSS.escape(source)}"]`);
  if (control?.dataset.unavailableReason) { return false; }
  S.off = shortcutFilterOff('off', Object.keys(SOURCES), S.off, source);
  applySourceFilterChange();
  return true;
}

function shortcutNodeFilter(id) {
  const node = Nodes.list.find(item => item.id === id);
  if (!node) return false;
  if (node.online === false) { return false; }
  Nodes.off = shortcutFilterOff('nodesOff', Nodes.list.map(item => item.id), Nodes.off, id);
  applyNodeFilterChange();
  return true;
}

function renderChips() {
  const box = $('#chips');
  const wanted = new Set(Object.keys(SOURCES));
  for (const old of box.querySelectorAll(':scope > .chip[data-source]')) {
    if (!wanted.has(old.dataset.source)) old.remove();
  }
  const counts = new Map();
  for (const row of sidebarSessions()) if (nodeSelected(row) && sessionInScope(row)) counts.set(row.source, (counts.get(row.source) || 0) + 1);
  for (const [k, v] of Object.entries(SOURCES)) {
    const n = counts.get(k) || 0;
    let c = box.querySelector(`:scope > .chip[data-source="${CSS.escape(k)}"]`);
    if (c && c.tagName !== 'BUTTON') { c.remove(); c = null; }
    if (!c) {
      c = htmlEl('button', 'chip', `${icon(k)}<span>${esc(v.name)}</span><b></b>`);
      c.type = 'button';
      c.dataset.source = k;
      c.onclick = () => {
        rememberMultipleFilters('off', Object.keys(SOURCES), S.off);
        S.off.has(k) ? S.off.delete(k) : S.off.add(k);
        applySourceFilterChange();
      };
      box.appendChild(c);
    }
    c.hidden = !toolbarPins.sources.has(k);
    let option = $(`#toolbar-sources-menu button[data-source="${CSS.escape(k)}"]`);
    if (!option) {
      option = c.cloneNode(true);
      option.hidden = false;
      option.classList.remove('chip');
      option.setAttribute('aria-label', v.name);
      option.onclick = c.onclick;
      toolbarOptionRow('sources', k, option);
    }
    for (const control of [c, option]) {
      control.classList.toggle('off', S.off.has(k));
      control.classList.toggle('on', !S.off.has(k));
      control.setAttribute('aria-pressed', String(!S.off.has(k)));
      control.querySelector('.ico').style.color = v.color;
      control.querySelector(':scope > b').textContent = S.catalogReady ? n : '–';
      control.title = `${v.name}：${filterShortcutHint}`;
      control.setAttribute('aria-label', `${v.name}，${S.catalogReady ? `${n} 个会话` : '会话数待加载'}`);
      setControlUnavailable(control, S.catalogReady && n === 0 ? `${v.name} 在当前选择的机器上没有会话。` : '');
    }
    option.parentElement.querySelector('input').checked = toolbarPins.sources.has(k);
  }
  box.hidden = ![...box.children].some(button => !button.hidden);
}

/* 右键或长按可在单选与最近的多选组合之间切换。 */
let filterLongPress = null;
let suppressFilterClick = null;

function runFilterShortcut(button) {
  if (button.dataset.unavailableReason) { return false; }
  if (button.dataset.node) return shortcutNodeFilter(button.dataset.node);
  if (button.dataset.source) return shortcutSourceFilter(button.dataset.source);
  return false;
}

function cancelFilterLongPress() {
  if (!filterLongPress) return;
  clearTimeout(filterLongPress.timer);
  filterLongPress = null;
}

function bindFilterShortcut(host, selector, shortcut) {
  const controlFor = target => {
    const control = target.closest?.(selector);
    return control && host.contains(control) ? control : null;
  };
  host.addEventListener('contextmenu', event => {
    const control = controlFor(event.target);
    if (!control) return;
    event.preventDefault();
    // A native touch context menu and the long-press timer are one gesture.
    if (event.pointerType === 'touch' || event.pointerType === 'pen'
        || event.sourceCapabilities?.firesTouchEvents) return;
    shortcut(control);
  });
  host.addEventListener('pointerdown', event => {
    if (event.pointerType === 'mouse' || event.button !== 0) return;
    const control = controlFor(event.target);
    if (!control) return;
    cancelFilterLongPress();
    const press = {control, pointerId: event.pointerId, x: event.clientX, y: event.clientY, timer: 0};
    press.timer = setTimeout(() => {
      if (filterLongPress !== press) return;
      filterLongPress = null;
      if (!host.contains(control) || !shortcut(control)) return;
      suppressFilterClick = press;
      navigator.vibrate?.(12);
      // 极少数容器长按后不派发 click，不能因此吞掉下一次真实点击。
      setTimeout(() => { if (suppressFilterClick === press) suppressFilterClick = null; }, 800);
    }, LONG_PRESS_MS);
    filterLongPress = press;
  });
  host.addEventListener('pointermove', event => {
    const press = filterLongPress;
    if (!press || press.pointerId !== event.pointerId) return;
    if (Math.abs(event.clientX - press.x) > LONG_PRESS_SLOP
        || Math.abs(event.clientY - press.y) > LONG_PRESS_SLOP) cancelFilterLongPress();
  });
  for (const type of ['pointerup', 'pointercancel', 'pointerleave']) {
    host.addEventListener(type, cancelFilterLongPress);
  }
  host.addEventListener('click', event => {
    const control = controlFor(event.target);
    if (!control || control !== suppressFilterClick?.control) return;
    suppressFilterClick = null;
    event.preventDefault();
    event.stopImmediatePropagation();
  }, true);
}

const nodeChips = $('#node-chips');
// 双击不触发旧的机器直选回调。
nodeChips.addEventListener('dblclick', event => {
  if (!event.target.closest('button[data-node]')) return;
  event.preventDefault();
  event.stopImmediatePropagation();
}, true);
bindFilterShortcut(nodeChips, 'button[data-node]', runFilterShortcut);
for (const host of [$('#chips'), $('#toolbar-sources-menu')]) {
  bindFilterShortcut(host, 'button[data-source]', runFilterShortcut);
}

/* ---------- 分层：附属关系 ---------- */
const spawnKey = (nodeId, source, sid) => JSON.stringify([nodeId || '', source, String(sid)]);

/** SessionDock stores only the user-selected sidebar parent. */
function nestSpecParent(session) {
  return session.nest_parent?.source && session.nest_parent.sid
    ? {parent: session.nest_parent} : null;
}

function nestParentOf(session, byKey, allByKey = indexedSessions().lastByNative) {
  const spec = nestSpecParent(session);
  if (!spec) return null;
  const key = spawnKey(spec.parent.node_id || session.node_id, spec.parent.source, spec.parent.sid);
  let row = byKey.get(key) || allByKey.get(key);
  const seen = new Set([session.uid]);
  while (row && !seen.has(row.uid)) {
    seen.add(row.uid);
    const visible = byKey.get(spawnKey(row.node_id, row.source, row.sid));
    if (visible) return visible;
    // 回退/续写隐藏旧父会话时，附属会话跟随它的可见后继；不改写历史发起关系。
    // 普通筛选或删除不意味着续写，找不到可见后继仍按孤立会话处理。
    if (sessionContinued(row)) {
      const next = indexedSessions().byUid.get(row.continued_in);
      row = next?.source === row.source && (next.node_id || '') === (row.node_id || '') ? next : null;
    } else if (hiddenForkParent(row)) {
      row = row.rewind_sid || row.source === 'kiro' || row.source === 'droid'
        ? rewindTarget(row) : forkChildren(row)[0];
    } else {
      return null;
    }
  }
  return null;
}

function nestEdges(list, all = S.sessions) {
  const children = new Map(), nested = new Set();
  if (!list.some(nestSpecParent)) return {children, nested};
  const index = indexedSessions();
  const rowNativeKey = s => index.nativeKeyByRow.get(s) ?? spawnKey(s.node_id, s.source, s.sid);
  const allByKey = all === S.sessions ? index.lastByNative
    : new Map(all.map(s => [rowNativeKey(s), s]));
  const byKey = list === S.sessions ? index.lastByNative
    : new Map(list.map(s => [rowNativeKey(s), s]));
  const parentOf = new Map();
  for (const s of list) {
    const spec = nestSpecParent(s);
    if (!spec) continue;
    const parent = nestParentOf(s, byKey, allByKey);
    if (!parent) continue;
    // A stored cycle must not swallow sessions from the sidebar.
    let cur = parent, looped = false;
    for (let i = 0; cur && i < list.length; i++) {
      if (cur === s) { looped = true; break; }
      cur = parentOf.get(cur.uid) || null;
    }
    if (looped) continue;
    parentOf.set(s.uid, parent);
    if (!children.has(parent.uid)) children.set(parent.uid, []);
    children.get(parent.uid).push(s);
    nested.add(s.uid);
  }
  return {children, nested};
}

/** 分层模式下的树：每条会话直接发起的会话，以及哪些会话已挂在别人下面。
 *  回退/续写隐藏的发起者沿后继解析；被筛掉或已删除且无可见后继的仍作根显示。 */
function nestTree(list) {
  if (!sidebarNested()) return {children: new Map(), nested: new Set()};
  return nestEdges(list);
}

function nestDescendantUids(uid, list = sidebarSessions(), all = S.sessions) {
  const {children} = nestEdges(list, all);
  const out = new Set();
  const walk = id => {
    for (const child of children.get(id) || []) {
      if (out.has(child.uid)) continue;
      out.add(child.uid);
      walk(child.uid);
    }
  };
  walk(uid);
  return out;
}

function applySessionNest(uid, nestParent) {
  sidebarRowMutationRevision++;
  for (const rows of [S.sessions, S.results || []]) {
    const row = rows.find(session => session.uid === uid);
    if (!row) continue;
    if (nestParent) row.nest_parent = nestParent;
    else delete row.nest_parent;
  }
}

function setNestAttach(value) {
  S.nestAttachUids = (Array.isArray(value) ? value : [value]).filter(Boolean);
  S.nestAttach = S.nestAttachUids[0] || '';
  if (S.nestAttach && S.picking) {
    S.picking = false;
    pickedSessions.clear();
  }
  const side = $('#side'), top = side.scrollTop;
  renderPickBar();
  renderSide();
  side.scrollTop = top;
}

async function setSessionNest(uid, {parent_uid = null} = {}) {
  try {
    const data = await postJson('api/session/nest', {uid, parent_uid});
    applySessionNest(uid, data.nest_parent || null);
    if (data.nest_parent && !S.nest) {
      setChildMode('nested');
    }
    const side = $('#side'), top = side?.scrollTop || 0;
    renderSide();
    if (side) side.scrollTop = top;
    return data;
  } catch (error) {
    await appAlert('会话附属关系保存失败: ' + error.message);
    return null;
  }
}

async function pickNestParent(target) {
  const listed = new Set(sidebarSessions().map(session => session.uid));
  const uids = S.nestAttachUids.filter(uid => listed.has(uid));
  if (!uids.length) { setNestAttach(''); return; }
  if (!target?.uid || uids.includes(target.uid)) return;
  if (uids.some(uid => nestDescendantUids(uid).has(target.uid))) {
    await appAlert('不能附属到自己的子会话下面');
    return;
  }
  // 逐条保存；失败的留在点选里（setSessionNest 已提示原因），可以再点一次。
  const failed = [];
  for (const uid of uids) {
    if (!await setSessionNest(uid, {parent_uid: target.uid})) failed.push(uid);
  }
  setNestAttach(failed);
}

/** 一条会话连同它的子代理和它发起的会话，按活动时间倒序、还在跑的在前。 */
function nestStamp(s, children, memo = new Map()) {
  if (memo.has(s.uid)) return memo.get(s.uid);
  let stamp = parseIsoTime(s.updated);
  memo.set(s.uid, stamp);   // 先占位，环再深也只算一遍
  for (const a of s.agent_items || []) stamp = Math.max(stamp, parseIsoTime(a.updated));
  for (const c of children.get(s.uid) || []) stamp = Math.max(stamp, nestStamp(c, children, memo));
  memo.set(s.uid, stamp);
  return stamp;
}

// Each new search starts open; its folds never read or write saved list folds.
const sidebarGroupFolds = () => S.term ? S.searchClosed : S.closed;
const sidebarNestFolds = () => S.term ? S.searchNestClosed : S.nestClosed;
const sidebarGroupClosed = key => sidebarGroupFolds().has(key);
// Fulltext results already contain the matched children, even when the ordinary
// catalog has not loaded their branch. Search folds never change lazyOpen.
const sidebarLazy = () => S.childMode === 'hidden' && S.results === null;
const sidebarNestClosed = uid => sidebarLazy() ? !S.lazyOpen.has(uid) : sidebarNestFolds().has(uid);

const sidebarSearchTextCache = new WeakMap();
function sidebarSearchText(s, agent = null) {
  const row = agent || s;
  const isAgent = Boolean(agent);
  const title = row.title, cwd = row.cwd || s.cwd, nodeName = s.node_name, source = s.source;
  const sourceName = SOURCES[source]?.name, model = row.model;
  const kind = isAgent ? agent.type : s.agent_type;
  const id1 = isAgent ? agent.id : s.sid, id2 = isAgent ? null : s.uid;
  const hit = sidebarSearchTextCache.get(row);
  if (hit && hit.isAgent === isAgent && hit.title === title && hit.cwd === cwd
      && hit.nodeName === nodeName && hit.source === source && hit.sourceName === sourceName
      && hit.model === model && hit.kind === kind && hit.id1 === id1 && hit.id2 === id2) {
    return hit.text;
  }
  const text = (isAgent
    ? [title, cwd, nodeName, source, sourceName, model, kind, id1]
    : [title, cwd, nodeName, source, sourceName, model, kind, id1, id2]).join('\n');
  sidebarSearchTextCache.set(row, {
    isAgent, title, cwd, nodeName, source, sourceName, model, kind, id1, id2, text,
  });
  return text;
}

function sidebarMainMatches(s) {
  if (!S.term) return true;
  return S.results !== null ? s.hits > 0
    : matchesSearch(sidebarSearchText(s));
}

function sidebarAgentItems(s) {
  if (sidebarLazy() && !S.lazyOpen.has(s.uid)) return [];
  const agents = s.agent_items;
  if (!agents || !agents.length) return [];
  if (!S.term) return agents;
  if (S.results !== null) return agents.filter(a => a.hits > 0);
  return agents.filter(a => matchesSearch(sidebarSearchText(s, a)));
}

function sidebarMatchCount(list) {
  return list.reduce((count, s) => count + Number(sidebarMainMatches(s)) + sidebarAgentItems(s).length, 0);
}

function sidebarRowSnippet(s, agent = null) {
  return agent ? agent.snippet : sidebarMainMatches(s) ? s.snippet : '';
}

// Count the rows a branch would expose without sorting or allocating row objects.
// A nested closed session contributes just its own row, matching expandRows.
function nestSize(s, children, memo = new Map()) {
  if (memo.has(s.uid)) return memo.get(s.uid);
  const size = {rows: 1 + sidebarAgentItems(s).length, sessions: 1};
  memo.set(s.uid, size);
  for (const child of children.get(s.uid) || []) {
    const sub = sidebarNestClosed(child.uid) ? {rows: 1, sessions: 1} : nestSize(child, children, memo);
    size.rows += sub.rows;
    size.sessions += sub.sessions;
  }
  return size;
}

function nestSearchMatches(s, children, memo) {
  if (memo.has(s.uid)) return memo.get(s.uid);
  memo.set(s.uid, false);
  const matched = sidebarAgentItems(s).length > 0 || (children.get(s.uid) || []).some(child =>
    sidebarMainMatches(child) || nestSearchMatches(child, children, memo));
  memo.set(s.uid, matched);
  return matched;
}

function expandRows(s, depth, children, out, seen, memo, sizes = new Map()) {
  const row = {s, agent: null, depth, kids: 0, closed: false, busy: S.lazyPending.has(s.uid), inactive: s.sidebarInactiveChildren || 0,
    matchingChildren: !!S.term && nestSearchMatches(s, children, sizes.searchMatches ||= new Map())};
  const showMain = sidebarMainMatches(s) || (sidebarNested() && S.view !== 'group');
  if (showMain) out.push(row);
  // 子代理行与分层开关无关，平铺模式同样挂在会话下面；children 在平铺时为空，
  // 发起的会话只在分层模式缩进。
  if (sidebarNestClosed(s.uid)) {
    row.kids = sidebarLazy() ? (s.child_count || 0) : nestSize(s, children, sizes).rows - 1;
    row.closed = row.kids > 0 || !!row.inactive;
    return;
  }
  const when = parseIsoTime;
  const kids = [
    ...sidebarAgentItems(s).map(agent => ({agent, running: agentRunning(s.uid, agent),
      when: when(agent.updated)})),
    ...(children.get(s.uid) || []).map(c => ({session: c, running: S.live.has(c.uid),
      when: nestStamp(c, children, memo)})),
  ].sort((a, b) => (b.running - a.running) || (b.when - a.when));
  row.closed = kids.length > 0 && sidebarNestClosed(s.uid);
  const start = out.length;
  for (const k of kids) {
    if (k.agent) out.push({s, agent: k.agent, depth: depth + Number(showMain)});
    else if (!seen.has(k.session.uid)) {
      seen.add(k.session.uid);
      expandRows(k.session, depth + Number(showMain), children, out, seen, memo, sizes);
    }
  }
  // 三角上写的是收起后消失的整棵子树行数。
  row.kids = out.length - start;
  if (sidebarLazy()) row.kids = Math.max(row.kids, s.child_count || 0);
}

const rowKey = row => row.agent ? `${row.s.uid}#${row.agent.id}` : row.s.uid;

/** 左栏分组：[组键, 行数组]。行 = {s, agent, depth}；子代理行在两种模式下都以 depth+1 挂在
 *  会话下面，平铺模式没有发起的会话行（children 为空）。
 *  分层模式按整棵子树的最新活动排位和归组，发起的孩子刚有动静时父亲跟着浮上来。 */
function groupBy(list, {skipClosed = false} = {}) {
  const {children, nested} = S.view === 'group' && S.childMode !== 'hidden'
    ? {children: new Map(), nested: new Set()} : nestTree(list);
  const memo = new Map();
  const stamp = s => sidebarNested() ? nestStamp(s, children, memo) : parseIsoTime(s.updated);
  const m = new Map(), latest = new Map(), dates = new Map();
  for (const s of list) {
    if (nested.has(s.uid) || (S.view === 'group' && (!s.group || (globalThis.SessionDockGroups?.available && !globalThis.SessionDockGroups.contains(s.group))))) continue;
    const updated = stamp(s);
    if (S.view === 'date' && !dates.has(updated)) dates.set(updated, dayKey(updated));
    const k = S.view === 'tree' ? (s.node_id ? JSON.stringify([s.node_id, s.cwd || '(未知)']) : (s.cwd || '(未知)'))
      : S.view === 'directory' ? (s.cwd || '(未知)')
      : S.view === 'group' ? `group:${s.group || ''}` : dates.get(updated);
    if (!m.has(k)) m.set(k, []);
    m.get(k).push(s);
    latest.set(k, Math.max(latest.get(k) ?? -Infinity, updated));
  }
  if (S.view === 'group' && !S.term) for (const name of globalThis.SessionDockGroups?.names || []) {
    const key = `group:${name}`; if (!m.has(key)) { m.set(key, []); latest.set(key, -Infinity); }
  }
  const keys = [...m.keys()];
  if (S.view === 'date') keys.sort().reverse();
  else keys.sort((a, b) => latest.get(b) - latest.get(a));
  const compare = (a, b) =>
    // 项目树的顺序只表达真实活动时间，点星不应让会话突然跳位。
    // 时间轴才在同一日期内将收藏置前；收藏时间不参与排序。
    (S.view === 'date' ? Number(!!b.starred) - Number(!!a.starred) : 0)
    || stamp(b) - stamp(a);
  const seen = new Set(), sizes = new Map();
  const groups = keys.map(k => {
    const roots = m.get(k);
    if (!roots.length) return [k, []];
    if (skipClosed && sidebarGroupClosed(k)) {
      // The heading needs a count and a representative, not sorted hidden rows.
      // Pick membership is collected only while selection mode is actually on.
      let first = roots[0], count = 0;
      for (const s of roots) {
        if (compare(s, first) < 0) first = s;
        count += !sidebarNested() || sidebarNestClosed(s.uid) ? 1 : nestSize(s, children, sizes).sessions;
      }
      const pickUids = [];
      if (S.picking) {
        const collect = s => {
          if (sessionPickable(s)) pickUids.push(s.uid);
          if (sidebarNested() && !sidebarNestClosed(s.uid)) {
            for (const child of children.get(s.uid) || []) collect(child);
          }
        };
        roots.forEach(collect);
      }
      return [k, [], {first, count, pickUids, roots}];
    }
    roots.sort(compare);
    const rows = [];
    for (const s of roots) {
      if (seen.has(s.uid)) continue;
      seen.add(s.uid);
      expandRows(s, 0, children, rows, seen, memo, sizes);
    }
    return [k, rows];
  });
  groups.children = children;
  return groups;
}

/** 列表项的元信息行。子代理数不在这里显示：它们就是挂在会话下面的缩进行，收起时计入三角数字。 */
// Receipt-backed pending rows carry the receipt state; a finished instance says so
// instead of "waiting" (its `stale` is the receipt flag, not a hub cache).
const pendingMeta = s => `${fmtTime(s.updated)} · ${typeof pendingStateLabel === 'function'
  ? pendingStateLabel(s) : '等待首条消息'}`;
const receiptPendingRow = s => !!s.pending && !!s.record_id;
// Explicitly shown ancestors can share the leaf's title. Keep their native
// relationship visible instead of making a fork chain look like duplicate rows.
const forkMeta = s => {
  if (s.agent_id) return '';
  const branch = s.forked_from_id
    ? (Number.isInteger(s.fork_depth) && s.fork_depth > 0 ? `分叉 ${s.fork_depth}` : '分叉会话')
    : '';
  return s.fork_parent ? `父会话（${branch || '原始'}）` : branch;
};
const itemMeta = s => (s.stale && !receiptPendingRow(s) ? '离线缓存 · ' : '') + (s.pending ? pendingMeta(s)
  : [forkMeta(s), fmtTime(s.updated), fmtSize(s.size), s.model || '',
                       s.hits ? `命中 ${s.hits}${s.hits_capped ? '+' : ''}` : '']
                      .filter(Boolean).join(' · '));

/** Sidebar render used by list updates. There is no failed-patch result. */
function patchSide(list) {
  renderSide(list);
  return true;
}

/* ---------- 子代理行 ---------- */
const agentMeta = (uid, a) => `子代理 · ${a.type} · ${fmtSpan(a.created, agentRunning(uid, a) || agentSdkActive(uid, a.id) ? null : a.updated)}`
  + (S.term && a.hits > 0 ? ` · 命中 ${a.hits}${a.hits_capped ? '+' : ''}` : '');

/** 每行前面的引导区：每一级祖先一根竖线，再一个放三角的槽位（叶子留空）。子代理行让
 *  平铺模式也有引导区；有子代理或发起的孩子就有三角，与分层开关无关。
 *  槽位与分组标题的三角同列，深一层的槽位正好落在上一层图标的下方。 */
function nestFoldCount(r) {
  return [r.kids ? `${r.kids} 项` : '', r.inactive ? `${r.inactive} 个不活跃会话` : '']
    .filter(Boolean).join('，另有 ');
}

function nestLeadMarkup(r) {
  const caret = r.kids || r.inactive ? `<button type="button" class="nest-caret${r.matchingChildren ? ' search-hit' : ''}" aria-expanded="${!r.closed}" aria-busy="${!!r.busy}"
      title="${r.closed ? '展开' : '收起'} ${nestFoldCount(r)}" aria-label="${r.closed ? '展开' : '收起'}「${esc(r.s.title)}」下的 ${nestFoldCount(r)}"></button>` : '';
  return `<span class="nest-lead" aria-hidden="${r.kids || r.inactive ? 'false' : 'true'}">${'<i class="nest-guide"></i>'.repeat(r.depth)}<span class="nest-slot">${caret}</span></span>`;
}

// Let modified clicks follow the link natively. Ordinary clicks (including
// Enter) use the row action, which also handles selection and pending sessions.
$('#side').addEventListener('click', event => {
  if (!event.target.closest('a.t')) return;
  if (event.ctrlKey || event.metaKey || event.shiftKey || event.altKey) event.stopPropagation();
  else event.preventDefault();
}, true);

function sidebarTitle(session, agent = null) {
  const title = agent ? agent.title : session.title;
  const url = rowSessionUrl(session, session.uid, agent?.id, session.pending);
  return `<a class="t" draggable="false" href="${esc(url.href)}" title="${esc(title)}">${hl(title)}</a>`;
}

function openSidebarSession(session, agent = null) {
  if (session.pending) return openPendingSession(session);
  if (S.results !== null && (agent || session).hits > 0)
    return openSearchResult(session.uid, agent?.id || null);
  return openSession(session.uid, agent?.id || null);
}

function agentRow(s, a, depth) {
  const it = htmlEl('div', 'item sd-session-card agent tree',
    `${nestLeadMarkup({s, agent: a, depth, kids: 0, closed: false})}
     <span class="ico">${icon(s.source)}<span class="item-status"></span><span class="agent-mark" title="子代理" aria-hidden="true">${uiIcon('tree')}</span></span>
     <div class="body">
       ${sidebarTitle(s, a)}
       <div class="m">${esc(agentMeta(s.uid, a))}</div>
       ${a.snippet ? `<div class="snip" title="${esc(a.snippet)}">${sidebarSnippet(a.snippet)}</div>` : ''}
     </div>`);
  it.dataset.key = rowKey({s, agent: a});
  it.dataset.owner = s.uid;
  it.dataset.agent = a.id;
  it.dataset.depth = depth;
  it.onclick = event => {
    if (sidebarTextSelectionActive()) { event.preventDefault(); return; }
    if (S.nestAttach || S.picking) return;
    openSidebarSession(it._nestRow?.s || s, it._nestRow?.agent || a);
  };
  paintAgentStatus(it);
  return it;
}

/** 子代理行的运行、未读和选中态。 */
function paintAgentStatus(node) {
  const uid = node.dataset.owner, id = node.dataset.agent;
  const item = observedAgentItem(uid, id);
  node.classList.toggle('live', agentRunning(uid, item) || agentSdkActive(uid, id));
  node.classList.toggle('sel', S.sel === uid && S.agent === id);
  const badge = node.querySelector(':scope > .ico > .item-status');
  if (!badge) return;
  paintAgentBadge(badge, uid, id, item, unreadCount(uid, id));
}

/** Move `.sel` without rebuilding `#side`. Clicking a row used to call
 *  `renderSide()`, which wipes the list and lets the scrollbar jump even when
 *  membership is unchanged — worst at the bottom of a long date/nest list. */
function paintSidebarSelection(uid, agent = null) {
  const side = $('#side');
  const row = !side ? null : agent
    ? side.querySelector(`.item.agent[data-owner="${CSS.escape(uid)}"][data-agent="${CSS.escape(agent)}"]`)
    : side.querySelector(`.item[data-uid="${CSS.escape(uid)}"]`);
  if (!row) {
    // A newly published transfer target may open before its list event arrives.
    // Rebuilding the old list cannot create that row.
    // Outside the visible window the row is created with S.sel when it scrolls in.
    if (!indexedSessions().byUid.has(uid) || sidebarWindowGroups(side).some(group =>
      group._rows.some(r => r.s.uid === uid && (agent ? r.agent?.id === agent : !r.agent)))) {
      side?.querySelectorAll('.item.sel').forEach(item => item.classList.remove('sel'));
      return false;
    }
    const top = side?.scrollTop || 0;
    renderSide();
    if (side) side.scrollTop = top;
    return false;
  }
  side.querySelectorAll('.item.sel').forEach(item => item.classList.remove('sel'));
  row.classList.add('sel');
  return true;
}

function exitSidebarSearch() {
  cancelSearch(true);
  showSessionCount();
  renderSide();
}

$('#side-search-exit').onclick = exitSidebarSearch;

function paintSearchMode(list) {
  const searching = !!S.term;
  $('#side').classList.toggle('search-mode', searching);
  $('#side-search-state').hidden = !searching;
  $('#side-search-submit').hidden = S.results !== null || !SessionDockCapabilities.allows('search');
  $('#side-search-label').textContent = S.results !== null ? '搜索结果' : '筛选结果';
  $('#side-search-query').textContent = S.term;
  $('#side-search-count').textContent = `${sidebarMatchCount(list)} 条`;
}

/** Update a row without discarding selection, focus or its existing elements. */
function patchSidebarRow(node, row, highlightKey) {
  const s = row.s, agent = row.agent;
  const titleText = agent ? agent.title : s.title;
  const title = node.querySelector('.t');
  if (title && (title.title !== titleText || node._highlightKey !== highlightKey)) {
    title.title = titleText;
    title.innerHTML = hl(titleText);
  }
  const meta = node.querySelector('.m');
  const metaText = agent ? agentMeta(s.uid, agent) : itemMeta(s);
  if (meta && meta.textContent !== metaText) meta.textContent = metaText;
  const snippet = node.querySelector('.snip'), snippetText = sidebarRowSnippet(s, agent);
  if (snippet && (snippet.title !== snippetText || node._highlightKey !== highlightKey)) {
    snippet.title = snippetText;
    snippet.innerHTML = sidebarSnippet(snippetText);
  }
  if (agent) {
    paintAgentStatus(node);
    return;
  }
  const className = sidebarItemClass(row);
  if (node.className !== className) node.className = className;
  const cwd = node.querySelector('.cwd');
  if (cwd && (cwd.title !== (s.cwd || '') || cwd.dataset.nodeName !== (s.node_name || ''))) {
    cwd.title = s.cwd || '';
    cwd.dataset.nodeName = s.node_name || '';
    cwd.innerHTML = timelineDirectoryMarkup(s);
  }
  globalThis.SessionDockGroups?.paintRow(node, s);
  paintStarButton(node.querySelector('.item-star'), !!s.starred, S.starBusy.has(s.uid));
  syncRowPickBox(node, s);
  const inactive = node.querySelector('.nest-inactive');
  if (inactive) {
    inactive.hidden = !row.inactive || row.closed;
    inactive.textContent = row.inactive ? `有 ${row.inactive} 个不活跃会话（已被筛选隐藏）` : '';
  }
  const caret = node.querySelector('.nest-caret');
  if (caret) {
    caret.classList.toggle('search-hit', !!row.matchingChildren);
    caret.setAttribute('aria-expanded', String(!row.closed));
    caret.setAttribute('aria-busy', String(!!row.busy));
    caret.title = `${row.closed ? '展开' : '收起'} ${nestFoldCount(row)}`;
    caret.ariaLabel = `${row.closed ? '展开' : '收起'}「${s.title}」下的 ${nestFoldCount(row)}`;
  }
  if (s.pending) node.dataset.tmuxName = s.tmuxName;
  node.onclick = event => handleSidebarRowClick(event, s);
  paintItemStatus(node);
}

function sidebarItemClass(row, picked = pickedSessions) {
  const s = row.s, pickable = S.picking && sessionPickable(s), selected = S.sel === s.uid && !S.agent;
  return 'item sd-session-card tree' + (selected ? ' sel' : '') + (row.closed ? ' nest-closed' : '')
    + (s.pending ? (pendingRowRunning(s) ? ' pending live live-tmux' : ' pending') : '')
    + (!s.pending && S.live.has(s.uid) ? ' live' : '')
    + (!s.pending && S.liveTmux.has(s.uid) ? ' live-tmux' : '')
    + (pickable && picked.has(s.uid) ? ' picked' : '')
    + (S.nestAttachUids.includes(s.uid) ? ' nest-source' : '');
}

function handleSidebarRowClick(event, s) {
  if (sidebarTextSelectionActive()) { event.preventDefault(); return; }
  if (S.nestAttach) { void pickNestParent(s); return; }
  if (S.picking) { if (sessionPickable(s)) toggleSessionPick(s.uid); return; }
  openSidebarSession(s);
}
function sidebarRowIdentity(r, picked, sessionSignatures) {
  if (!sessionSignatures.has(r.s.uid)) {
    const {agent_items, cursor, ...fields} = r.s;
    sessionSignatures.set(r.s.uid, JSON.stringify(fields));
  }
  const signature = JSON.stringify([sessionSignatures.get(r.s.uid), r.agent, r.depth, r.kids, r.closed, r.inactive, r.busy, r.matchingChildren,
    r.agent ? agentMeta(r.s.uid, r.agent) : itemMeta(r.s),
    S.view, S.nestAttachUids.includes(r.s.uid), S.term, S.opts,
    S.opts.regex ? regexResultRevision : 0,
    S.sel === r.s.uid && (r.agent ? S.agent === r.agent.id : !S.agent),
    S.starBusy.has(r.s.uid), S.live.has(r.s.uid), S.liveTmux.has(r.s.uid)]);
  const structure = JSON.stringify([!!r.agent, S.view, !!S.term,
    r.depth, !!(r.kids || r.inactive), !!r.s.pending, !!sidebarRowSnippet(r.s, r.agent), r.s.source]);
  return {signature, structure};
}

function createSidebarRow(r, picked = pickedSessions) {
  if (r.agent) return agentRow(r.s, r.agent, r.depth);
  const s = r.s;
  const snippet = sidebarRowSnippet(s);
  const meta = itemMeta(s);
  const it = htmlEl('div', sidebarItemClass(r, picked),
    `${nestLeadMarkup(r)}
     <span class="ico">${icon(s.source)}<span class="item-status"></span></span>
     <div class="body">
       ${sidebarTitle(s)}
       <div class="m">${esc(meta)}</div>
       <div class="nest-inactive"${!r.inactive || r.closed ? ' hidden' : ''}>${r.inactive ? `有 ${r.inactive} 个不活跃会话（已被筛选隐藏）` : ''}</div>
       ${S.view === 'date' || S.view === 'directory'
         ? `<div class="cwd" title="${esc(s.cwd)}" data-node-name="${esc(s.node_name || '')}">${timelineDirectoryMarkup(s)}</div>` : ''}
       ${snippet ? `<div class="snip" title="${esc(snippet)}">${sidebarSnippet(snippet)}</div>` : ''}
     </div>
     ${s.pending ? '' : starButtonMarkup(s.uid, !!s.starred, 'item-star')}`);
  globalThis.SessionDockGroups?.paintRow(it, s);
  it.dataset.uid = s.uid;
  it.dataset.key = s.uid;
  it.dataset.depth = r.depth;
  if (s.pending) it.dataset.tmuxName = s.tmuxName;
  syncRowPickBox(it, s);
  it.onclick = event => handleSidebarRowClick(event, s);
  const star = it.querySelector('.item-star');
  if (star) star.onclick = event => {
    event.stopPropagation();
    toggleSessionStar(s.uid);
  };
  const caret = it.querySelector('.nest-caret');
  if (caret) caret.onclick = event => {
    event.stopPropagation();
    toggleNestFold(s.uid);
  };
  paintItemStatus(it);
  return it;
}

/* ---------- 大列表可见区渲染 ----------
 * 全部展开时行数可达数千。超过 SIDE_WINDOW_MIN 行后，每个展开组的 .glist 只放视口及上下
 * 各 SIDE_WINDOW_OVERSCAN 像素内的行，其余用首尾两个占位块撑住高度；组标题照常全部在。
 * 逻辑顺序始终在 group._rows：多选范围、整组勾选、深链定位都按它算，不依赖 DOM 里有没有这行。
 * 行高按行键记住实测值，未渲染过的行用同类行的平均高度估计。 */
const SIDE_WINDOW_MIN = 400, SIDE_WINDOW_OVERSCAN = 600;
const sideRowHeights = new Map(), sideRowAverages = new Map();
const activeWindowGroups = new Set();
let sideWindowBusy = false, sideHeightRevision = 0, sideGeometryRevision = 0;
let sideMeasuredWidth = 0, sideMeasuredZoom = 0, sideGeometryCache = null;

const sideHeightScope = () => `${S.view}\u0000${S.term ? 1 : 0}\u0000${timelineTintOnly ? 1 : 0}`;
function sideKindEstimate(scope, isAgent) {
  const average = sideRowAverages.get(`${scope}\u0000${isAgent ? 'agent' : 'session'}`);
  return average ? Math.round(average.mean) : (isAgent ? 44 : 52);
}
function sideRowHeight(r, scope = sideHeightScope()) {
  return sideRowHeights.get(`${scope}\u0000${rowKey(r)}`)
    ?? sideKindEstimate(scope, Boolean(r.agent));
}

function sideWindowSpacer(ul, edge) {
  const name = edge === 'before' ? '_before' : '_after';
  if (!ul[name]) {
    ul[name] = el('div', 'glist-spacer');
    ul[name].setAttribute('aria-hidden', 'true');
  }
  return ul[name];
}

function setSideSpacerHeight(ul, edge, px) {
  const spacer = sideWindowSpacer(ul, edge);
  const height = `${px}px`;
  if (spacer._heightPx !== height) {
    spacer.style.height = height;
    spacer._heightPx = height;
  }
  return spacer;
}

function ensureEmptyWindowList(ul, total) {
  const before = setSideSpacerHeight(ul, 'before', 0);
  const after = setSideSpacerHeight(ul, 'after', total);
  if (ul._hasItems || before.parentElement !== ul || after.parentElement !== ul || ul.childElementCount !== 2) {
    ul.replaceChildren(before, after);
  }
  ul._hasItems = false;
  ul._placedTotal = total;
}

/** Reconcile one .glist with `rows` (a full list or a window of it). Unchanged
 *  rows keep their elements, selection, focus and handlers. */
function placeSidebarRows(ul, rows, context, spacing = null) {
  const {picked, sessionSignatures, highlightKey} = context;
  const before = spacing ? sideWindowSpacer(ul, 'before') : ul._before;
  const after = spacing ? sideWindowSpacer(ul, 'after') : ul._after;
  after?.remove();
  if (before && !spacing) before.remove();
  if (spacing && ul.firstElementChild !== before) ul.prepend(before);
  const previous = new Map(), wanted = new Set(rows.map(rowKey));
  // Drop departing rows first so kept rows are never moved: moving a node
  // collapses a text selection inside it.
  for (const node of [...ul.children]) {
    if (!node.classList.contains('item')) continue;
    if (wanted.has(node.dataset.key)) previous.set(node.dataset.key, node);
    else node.remove();
  }
  let nextRow = ul.firstElementChild;
  if (spacing && nextRow === before) nextRow = nextRow.nextElementSibling;
  for (const r of rows) {
    const {signature, structure} = sidebarRowIdentity(r, picked, sessionSignatures);
    const old = previous.get(rowKey(r));
    previous.delete(rowKey(r));
    const place = node => {
      node._nestRow = r;
      node._signature = signature;
      node._structure = structure;
      node._highlightKey = highlightKey;
      if (node === nextRow) nextRow = nextRow.nextElementSibling;
      else ul.insertBefore(node, nextRow);
    };
    if (old?._signature === signature) {
      if (!r.agent) syncRowPickBox(old, r.s);
      place(old);
      continue;
    }
    if (old?._structure === structure) {
      patchSidebarRow(old, r, highlightKey);
      place(old);
      continue;
    }
    if (old === nextRow) nextRow = old.nextElementSibling;
    old?.remove();
    if (r.agent) { place(agentRow(r.s, r.agent, r.depth)); continue; }
    place(createSidebarRow(r, picked));
  }
  for (const old of previous.values()) old.remove();
  if (spacing) {
    setSideSpacerHeight(ul, 'before', spacing.before);
    setSideSpacerHeight(ul, 'after', spacing.after);
    ul.appendChild(after);
    ul._placedTotal = spacing.total ?? null;
  } else {
    ul._placedTotal = null;
  }
  ul._hasItems = rows.length > 0;
}

/** Rows that must stay rendered: a text selection's ends and the focused control. */
function sidebarPinnedKeys(side) {
  const keys = new Set();
  const add = node => {
    const item = (node?.nodeType === 1 ? node : node?.parentElement)?.closest?.('.item');
    if (item && side.contains(item)) keys.add(item.dataset.key);
  };
  const selection = getSelection();
  if (selection && !selection.isCollapsed) { add(selection.anchorNode); add(selection.focusNode); }
  add(document.activeElement);
  return keys;
}

function sidebarWindowGroups(side) {
  if (!side._windowed) return [];
  if (side._openWindowGroups) return side._openWindowGroups;
  return side._openWindowGroups = [...side.querySelectorAll(':scope > .group:not(.closed)')]
    .filter(group => group._rows?.length);
}

function sameSidebarRowKeys(a, b) {
  if (a === b) return true;
  if (!a || !b || a.length !== b.length) return false;
  for (let i = 0; i < a.length; i++) {
    if (Boolean(a[i].agent) !== Boolean(b[i].agent) || rowKey(a[i]) !== rowKey(b[i])) return false;
  }
  return true;
}

function sidebarRowOffsets(group, scope) {
  const rows = group._rows;
  const groupRevision = group._heightRevision || 0;
  const cached = group._rowOffsets;
  if (cached?.rows === rows && cached.scope === scope
      && cached.revision === sideHeightRevision && cached.groupRevision === groupRevision) return cached;
  const offsets = [0], positions = new Map();
  for (const row of rows) {
    positions.set(rowKey(row), offsets.length - 1);
    offsets.push(offsets.at(-1) + sideRowHeight(row, scope));
  }
  return group._rowOffsets = {rows, scope, revision: sideHeightRevision, groupRevision, offsets, positions};
}

function sidebarOffsetIndex(offsets, y, after = false) {
  let low = 0, high = offsets.length - 1;
  while (low < high) {
    const mid = Math.floor((low + high) / 2);
    if (after ? offsets[mid] <= y : offsets[mid] < y) low = mid + 1;
    else high = mid;
  }
  return low;
}

function sideCreateRowState(side) {
  const row = side.querySelector(':scope > #session-group-create-row');
  return row ? `${row.childElementCount}:${row.firstElementChild?.tagName || ''}:${row.offsetHeight}` : '';
}

/** Place every windowed group's visible rows. `top` is the scroll position the
 *  caller will restore; `force` rerenders groups whose window still covers the
 *  viewport (their rows changed). Returns the groups that changed. */
function layoutSidebarWindow({force = false, top = null} = {}) {
  const side = $('#side');
  const groups = sidebarWindowGroups(side);
  if (!groups.length || sideWindowBusy) return [];
  sideWindowBusy = true;
  try {
    const width = side.clientWidth, height = side.clientHeight, zoom = side.currentCSSZoom || 1;
    const resized = width > 0 && (sideMeasuredWidth !== width || sideMeasuredZoom !== zoom);
    if (resized) {
      sideMeasuredWidth = width;
      sideMeasuredZoom = zoom;
      sideRowHeights.clear();
      sideRowAverages.clear();
      sideHeightRevision++;
      sideGeometryRevision++;
      sideGeometryCache = null;
    }
    const scope = sideHeightScope();
    const createRowKey = sideCreateRowState(side);
    let box = side.getBoundingClientRect();
    // Rects use scaled viewport pixels; scrollTop and row heights use layout pixels.
    // The row under the viewport top, read before any write (see the end).
    const anchor = force ? null : [...side.querySelectorAll('.glist > .item')]
      .find(node => node.getBoundingClientRect().bottom > box.top);
    const anchorTop = anchor?.getBoundingClientRect().top;

    const tempSizedUls = [];
    let geo = sideGeometryCache;
    const geoValid = Boolean(geo && !resized && height > 0
      && geo.scope === scope
      && geo.width === width && geo.zoom === zoom
      && geo.heightRevision === sideHeightRevision
      && geo.revision === sideGeometryRevision
      && geo.groups === groups
      && geo.childCount === side.childElementCount
      && geo.createRowKey === createRowKey);

    if (!geoValid) {
      for (const group of groups) {
        const ul = group._ul?.parentElement === group ? group._ul : (group._ul = group.querySelector(':scope > .glist'));
        const total = sidebarRowOffsets(group, scope).offsets.at(-1);
        if (!ul._hasItems) {
          ensureEmptyWindowList(ul, total);
          if (!group._window) group._window = {start: 0, end: 0};
        } else if (ul._placedTotal !== total) {
          const hPx = `${total}px`;
          if (ul.style.height !== hPx) ul.style.height = hPx;
          tempSizedUls.push(ul);
        }
      }
      box = side.getBoundingClientRect();
      const scrollTopNow = side.scrollTop;
      const listTops = new Float64Array(groups.length);
      const listBottoms = new Float64Array(groups.length);
      const groupIndex = new Map();
      for (let i = 0; i < groups.length; i++) {
        const group = groups[i];
        const ul = group._ul;
        const total = sidebarRowOffsets(group, scope).offsets.at(-1);
        const listTop = (ul.getBoundingClientRect().top - box.top) / zoom + scrollTopNow;
        listTops[i] = listTop;
        listBottoms[i] = listTop + total;
        groupIndex.set(group, i);
      }
      geo = height > 0 ? (sideGeometryCache = {
        groups, listTops, listBottoms, groupIndex, scope, width, zoom,
        heightRevision: sideHeightRevision, revision: sideGeometryRevision,
        childCount: side.childElementCount, createRowKey,
      }) : {groups, listTops, listBottoms, groupIndex};
      if (!height) sideGeometryCache = null;
    }

    const viewTop = top ?? side.scrollTop, viewBottom = viewTop + height;
    const minY = viewTop - SIDE_WINDOW_OVERSCAN, maxY = viewBottom + SIDE_WINDOW_OVERSCAN;
    const {listTops, listBottoms, groupIndex} = geo;
    let low = 0, high = groups.length;
    while (low < high) {
      const mid = (low + high) >> 1;
      if (listBottoms[mid] <= minY) low = mid + 1;
      else high = mid;
    }
    const firstGroup = low;
    high = groups.length;
    while (low < high) {
      const mid = (low + high) >> 1;
      if (listTops[mid] < maxY) low = mid + 1;
      else high = mid;
    }
    const endGroup = low;

    const candidateIndices = [];
    const seenGroups = new Set();
    for (let i = firstGroup; i < endGroup; i++) {
      candidateIndices.push(i);
      seenGroups.add(groups[i]);
    }
    for (const group of activeWindowGroups) {
      if (seenGroups.has(group)) continue;
      const idx = groupIndex.get(group);
      if (idx !== undefined) {
        candidateIndices.push(idx);
        seenGroups.add(group);
      } else {
        activeWindowGroups.delete(group);
      }
    }

    const pinned = sidebarPinnedKeys(side);
    const plans = candidateIndices.map(idx => {
      const group = groups[idx];
      const ul = group._ul?.parentElement === group ? group._ul : (group._ul = group.querySelector(':scope > .glist'));
      const rows = group._rows;
      const {offsets, positions} = sidebarRowOffsets(group, scope);
      const listTop = listTops[idx];
      const span = margin => {
        const first = viewTop - margin - listTop;
        const start = first >= offsets.at(-1) ? rows.length : Math.max(0, sidebarOffsetIndex(offsets, first, true) - 1);
        const end = sidebarOffsetIndex(offsets, viewBottom + margin - listTop);
        return [Math.min(start, end), end];
      };
      let [start, end] = span(SIDE_WINDOW_OVERSCAN);
      const window = group._window;
      if (!force && window) {
        const [needStart, needEnd] = span(SIDE_WINDOW_OVERSCAN / 2);
        const covered = needStart >= needEnd ? window.start >= window.end
          : needStart >= window.start && needEnd <= window.end && window.start >= start && window.end <= end;
        if (covered) {
          [start, end] = [window.start, window.end];
        }
      }
      for (const key of pinned) {
        const i = positions.get(key);
        if (i === undefined) continue;
        start = Math.min(start, i);
        end = Math.max(end, i + 1);
      }
      const changed = force || !window || window.start !== start || window.end !== end;
      return {group, ul, rows, offsets, start, end, changed};
    });
    const context = {picked: pickedSessions, sessionSignatures: new Map(),
      highlightKey: JSON.stringify([S.term, S.opts, S.opts.regex ? regexResultRevision : 0])};
    const changed = [], emptied = [];
    for (const plan of plans) {
      const {group, ul, rows, offsets, start, end} = plan;
      const total = offsets.at(-1);
      if (start === end) {
        const hadItems = Boolean(ul._hasItems);
        ensureEmptyWindowList(ul, total);
        activeWindowGroups.delete(group);
        if (hadItems) emptied.push(group);
      } else if (plan.changed) {
        const before = offsets[start], after = total - offsets[end];
        placeSidebarRows(ul, rows.slice(start, end), context, {before, after, total});
        activeWindowGroups.add(group);
        changed.push(plan);
      } else {
        // New measurements change the estimates even when the row range stays
        // unchanged. Keep its spacers in the geometry used by every plan.
        setSideSpacerHeight(ul, 'before', offsets[start]);
        setSideSpacerHeight(ul, 'after', total - offsets[end]);
        ul._placedTotal = total;
        activeWindowGroups.add(group);
      }
      group._window = {start, end};
    }
    // Abbreviating a timeline path can remove many wrapped lines. Measure
    // only its final layout, otherwise the window treats empty space as rows.
    if ((S.view === 'date' || S.view === 'directory') && changed.length) {
      fitTimelineDirectories(changed.flatMap(plan => [...plan.ul.querySelectorAll('.cwd-path')]),
        force ? null : timelineFitContext);
    }
    const prevHeightRev = sideHeightRevision;
    let calibratedNewKind = false;
    // Remember real heights; a hidden sidebar has none to measure.
    if (height) {
      for (const plan of resized ? plans : changed) {
        if (!plan.ul._hasItems) continue;
        let groupHeightDelta = false;
        for (const node of plan.ul.children) {
          if (!node._nestRow || !node.offsetHeight) continue;
          const row = node._nestRow;
          const key = `${scope}\u0000${rowKey(row)}`, h = node.offsetHeight;
          const prevKnown = sideRowHeights.get(key);
          if (prevKnown === h) continue;
          const isAgent = Boolean(row.agent);
          const prevEstimated = prevKnown ?? sideKindEstimate(scope, isAgent);
          sideRowHeights.set(key, h);
          if (h !== prevEstimated) groupHeightDelta = true;
          const prevKindEst = sideKindEstimate(scope, isAgent);
          const kind = `${scope}\u0000${isAgent ? 'agent' : 'session'}`;
          const average = sideRowAverages.get(kind) || {mean: 0, count: 0};
          const wasEmptyKind = average.count === 0;
          average.count = Math.min(average.count + 1, 200);
          average.mean += (h - average.mean) / average.count;
          sideRowAverages.set(kind, average);
          if (sideKindEstimate(scope, isAgent) !== prevKindEst) {
            sideHeightRevision++;
            if (wasEmptyKind) calibratedNewKind = true;
          }
        }
        if (groupHeightDelta) {
          plan.group._heightRevision = (plan.group._heightRevision || 0) + 1;
          sideGeometryRevision++;
          sideGeometryCache = null;
        }
      }
    }
    if (sideHeightRevision !== prevHeightRev) {
      sideGeometryRevision++;
      sideGeometryCache = null;
      if (calibratedNewKind) {
        for (const group of groups) {
          const ul = group._ul;
          const {offsets} = sidebarRowOffsets(group, scope);
          const total = offsets.at(-1);
          if (!ul._hasItems) {
            ensureEmptyWindowList(ul, total);
          } else if (group._window) {
            setSideSpacerHeight(ul, 'before', offsets[group._window.start]);
            setSideSpacerHeight(ul, 'after', total - offsets[group._window.end]);
            ul._placedTotal = total;
          }
        }
      }
    }
    for (const ul of tempSizedUls) {
      if (ul.style.height) ul.style.height = '';
    }
    // overflow-anchor is off for #side: keep the row under the viewport top
    // still when rows above it were measured at a different height.
    if (anchor?.isConnected && anchorTop !== undefined) {
      const delta = (anchor.getBoundingClientRect().top - anchorTop) / zoom;
      if (Math.abs(delta) >= 1) side.scrollTop += delta;
    }
    return emptied.length ? [...changed.map(plan => plan.group), ...emptied] : changed.map(plan => plan.group);
  } finally {
    sideWindowBusy = false;
  }
}

/** The logical row for `uid`/`agent`, rendered and scrolled into the window if needed. */
function sidebarRowNode(uid, agent = null, reveal = false) {
  const side = $('#side');
  const selector = agent ? `.item[data-owner="${CSS.escape(uid)}"][data-agent="${CSS.escape(agent)}"]`
    : `.item[data-uid="${CSS.escape(uid)}"]`;
  const found = side.querySelector(selector);
  if (found || !reveal || !side._windowed) return found;
  const key = agent ? `${uid}#${agent}` : uid;
  for (const group of sidebarWindowGroups(side)) {
    const scope = sideHeightScope();
    const index = sidebarRowOffsets(group, scope).positions.get(key);
    if (index === undefined) continue;
    const ul = group._ul?.parentElement === group ? group._ul : (group._ul = group.querySelector(':scope > .glist'));
    layoutSidebarWindow();
    const {offsets} = sidebarRowOffsets(group, scope);
    const box = side.getBoundingClientRect();
    const rowTop = (ul.getBoundingClientRect().top - box.top) / (side.currentCSSZoom || 1) + side.scrollTop + offsets[index];
    const height = offsets[index + 1] - offsets[index];
    const headNode = group._head?.parentElement === group ? group._head : (group._head = group.querySelector(':scope > .ghead'));
    const head = headNode?.offsetHeight || 0;
    if (rowTop - head < side.scrollTop) side.scrollTop = rowTop - head;
    else if (rowTop + height > side.scrollTop + side.clientHeight) side.scrollTop = rowTop + height - side.clientHeight;
    layoutSidebarWindow();
    return side.querySelector(selector);
  }
  return null;
}

/** Sessions a 多选 drag can cover, in sidebar order, rendered or not. */
function sidebarPickOrder() {
  const order = [];
  if (!S.picking) return order;
  for (const group of $('#side').querySelectorAll(':scope > .group:not(.closed)')) {
    for (const r of group._rows || []) if (!r.agent && sessionPickable(r.s)) order.push(r.s.uid);
  }
  return order;
}

let sidebarWindowFrame = 0;
function queueSidebarWindow() {
  if (sidebarWindowFrame || !$('#side')._windowed) return;
  sidebarWindowFrame = requestAnimationFrame(() => {
    sidebarWindowFrame = 0;
    layoutSidebarWindow();
  });
}
$('#side').addEventListener('scroll', queueSidebarWindow, {passive: true});
new ResizeObserver(queueSidebarWindow).observe($('#side'));

function renderSide(suppliedList = null) {
  globalThis.SessionDockWatchdog?.mark('sidebar.render');
  // Runtime receipts may arrive before the native catalog. Keep the loading
  // or retry state until the first catalog can be joined with those receipts.
  if (!S.catalogReady && S.results === null) return;
  if (sidebarTextSelectionProtected() || transferSidebarPaused()) {
    sidebarRenderDeferred = true;
    return;
  }
  sidebarRenderDeferred = false;
  const allSessions = sidebarSessions();
  renderSessionCounts(allSessions);
  const side = $('#side');
  const top = side.scrollTop;
  const list = suppliedList || visible(allSessions);
  side._sessionUids = new Set(list.map(row => row.uid));
  let geometryChanged = false;
  const oldGroups = new Map([...side.querySelectorAll(':scope > .group')].map(group => [group.dataset.key, group]));
  for (const child of [...side.children]) {
    if (!child.classList.contains('group') && child.id !== 'session-group-create-row') {
      child.remove();
      geometryChanged = true;
    }
  }
  paintSearchMode(list);
  const picked = syncPickedSessions();
  renderPickBar();
  if (!list.length && !(S.view === 'group' && globalThis.SessionDockGroups?.available)) {
    side._nestTree = null;
    side._windowed = false;
    side._openWindowGroups = null;
    activeWindowGroups.clear();
    sideGeometryRevision++;
    sideGeometryCache = null;
    side.replaceChildren();
    if (S.term) {
      const empty = el('div', 'empty search-empty',
        S.results !== null ? '当前搜索无匹配会话' : '当前筛选无匹配会话');
      const back = el('button', 'btn', '返回全部会话');
      back.type = 'button';
      back.onclick = exitSidebarSearch;
      empty.appendChild(back);
      side.appendChild(empty);
      side.scrollTop = top;
      return;
    }
    const text = S.activeOnly
      ? (S.results ? '没有活动的匹配会话' : '没有活动会话')
      : (S.results ? '没有匹配的会话' : '没有会话');
    side.appendChild(el('div', 'empty', text));
    side.scrollTop = top;
    return;
  }
  const highlightKey = JSON.stringify([S.term, S.opts, S.opts.regex ? regexResultRevision : 0]);
  const context = {picked, sessionSignatures: new Map(), highlightKey};
  const groups = groupBy(list, {skipClosed: true});
  side._nestTree = {children: groups.children, sessions: S.sessions, results: S.results,
    context: sidebarNestContext()};
  const wasWindowed = Boolean(side._windowed);
  side._windowed = groups.reduce((sum, [, rows]) => sum + rows.length, 0) > SIDE_WINDOW_MIN;
  if (wasWindowed !== side._windowed) geometryChanged = true;
  const wantedGroups = new Set(groups.map(([key]) => key));
  for (const [key, old] of oldGroups) {
    if (!wantedGroups.has(key)) {
      activeWindowGroups.delete(old);
      old.remove();
      oldGroups.delete(key);
      geometryChanged = true;
    }
  }
  let cursor = side.firstElementChild;
  const tail = document.createDocumentFragment();
  const nextOpenWindowGroups = side._windowed ? [] : null;
  for (const [key, rows, summary] of groups) {
    let first = summary?.first, mainCount = 0, matchCount = 0;
    if (!summary) {
      for (const row of rows) {
        if (!row.agent) {
          if (!first) first = row.s;
          mainCount++;
          if (S.term && sidebarMainMatches(row.s)) matchCount++;
        } else if (S.term) {
          matchCount++;
        }
      }
      if (!first) first = rows[0]?.s;
    }
    const count = summary ? summary.count : (S.term ? matchCount : mainCount);
    const existingGroup = oldGroups.get(key);
    const g = existingGroup || el('div', 'group');
    if (!existingGroup) geometryChanged = true;
    oldGroups.delete(key);
    const closed = sidebarGroupClosed(key);
    if (g.classList.contains('closed') !== closed) {
      g.classList.toggle('closed', closed);
      geometryChanged = true;
    }
    g.dataset.key = key;
    const label = S.view === 'tree' ? nodeDirectory(first) : S.view === 'directory' ? shortCwd(key, 999) : S.view === 'group' ? key.slice(6) : key;   // 分组标题不缩写, 只换 ~
    const headSignature = JSON.stringify([label, key, count, S.view, first?.node_name]);
    const oldHead = g._head?.parentElement === g ? g._head : g.querySelector(':scope > .ghead');
    const head = oldHead?._signature === headSignature ? oldHead : htmlEl('div', 'ghead',
      `<span class="caret">▼</span><span class="gname" title="${esc(key)}">${S.view === 'tree' ? nodeDirectoryMarkup(first) : esc(label)}</span>
       <span class="gcount">${count}</span>`);
    head.onclick = event => {
      if (sidebarTextSelectionActive()) { event.preventDefault(); return; }
      const folds = sidebarGroupFolds();
      folds.has(key) ? folds.delete(key) : folds.add(key);
      if (!S.term) store.set('closed', [...S.closed]);
      renderSide();
    };
    if (S.view === 'group') {
      const beforeGroupHead = head.childElementCount;
      globalThis.SessionDockGroups?.paintHeading(head, label);
      if (head.childElementCount !== beforeGroupHead) geometryChanged = true;
    }
    head._signature = headSignature;
    head._pickLabel = label;
    if (head !== oldHead) {
      if (oldHead) oldHead.replaceWith(head); else g.prepend(head);
      geometryChanged = true;
    }
    g._head = head;
    g._pickUids = summary && S.picking ? summary.pickUids : null;
    const prevOffsets = g._rowOffsets;
    g._rows = rows;
    if (prevOffsets && sameSidebarRowKeys(prevOffsets.rows, rows)) {
      prevOffsets.rows = rows;
    } else {
      g._rowOffsets = null;
      geometryChanged = true;
    }
    const ul = g._ul?.parentElement === g ? g._ul : (g.querySelector(':scope > .glist') || el('div', 'glist'));
    g._ul = ul;
    const open = !closed;
    if (side._windowed && open && rows.length) {
      nextOpenWindowGroups.push(g);
    } else {
      g._window = null;
      activeWindowGroups.delete(g);
      placeSidebarRows(ul, open ? rows : [], context);
    }
    if (ul.parentElement !== g) g.appendChild(ul);
    if (!cursor || cursor.id === 'session-group-create-row') {
      geometryChanged = true;
      if (!g.parentElement) tail.appendChild(g);
      else {
        if (tail.childNodes.length) side.insertBefore(tail, cursor);
        side.insertBefore(g, cursor);
      }
    } else if (cursor === g) {
      cursor = cursor.nextElementSibling;
    } else {
      geometryChanged = true;
      side.insertBefore(g, cursor);
    }
    syncGroupPickBox(g);
  }
  if (tail.childNodes.length) {
    side.insertBefore(tail, cursor);
    geometryChanged = true;
  }
  for (const old of oldGroups.values()) {
    activeWindowGroups.delete(old);
    old.remove();
    geometryChanged = true;
  }
  if (!side._windowed) {
    side._openWindowGroups = null;
    activeWindowGroups.clear();
  } else {
    const prevOpen = side._openWindowGroups;
    const sameOpen = Boolean(prevOpen && prevOpen.length === nextOpenWindowGroups.length
      && prevOpen.every((g, i) => g === nextOpenWindowGroups[i]));
    if (!sameOpen) {
      side._openWindowGroups = nextOpenWindowGroups;
      geometryChanged = true;
    }
  }
  if (geometryChanged) {
    sideGeometryRevision++;
    sideGeometryCache = null;
  }
  globalThis.SessionDockGroups?.paintSidebar(side);
  if (side._windowed) layoutSidebarWindow({force: true, top});
  if (!side._windowed) fitTimelineDirectories();
  if (S.term && S.opts.regex && regexFailed) {
    $('#stat').textContent = '正则匹配暂不可用，请按 Enter 重试或修改搜索内容。';
    $('#stat').classList.add('err');
  }
  side.scrollTop = top;
}

function searchTerms(text) {
  const terms = [], chars = Array.from(text);
  let term = '', quoted = false;
  for (let i = 0; i < chars.length; i++) {
    const c = chars[i];
    if (quoted && c === '\\' && (chars[i + 1] === '"' || chars[i + 1] === '\\')) {
      term += chars[++i];
    } else if (c === '"') {
      quoted = !quoted;
    } else if (!quoted && /[\s\u0085]/u.test(c)) {
      if (term) { terms.push(term); term = ''; }
    } else {
      term += c;
    }
  }
  if (term) terms.push(term);
  return [...new Set(terms)];
}

// 与 search.rs whole_word 一致：[\p{L}\p{N}_] 邻字挡住全词，但汉字/假名/谚文
// 与其它字母之间是边界。「无法识别的tag」能命中 tag，「猫猫」不能命中「猫」。
function literalSource(term) {
  const src = term.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  if (!S.opts.word) return src;
  const cjk = '\\p{Script=Han}\\p{Script=Hiragana}\\p{Script=Katakana}\\p{Script=Hangul}\\p{Script=Bopomofo}';
  // JS has no class intersection; a letter outside those scripts is the other side.
  const nonCjkLetter = `(?:(?![${cjk}])\\p{L})`;
  const split = `(?<=[${cjk}])(?=${nonCjkLetter})|(?<=${nonCjkLetter})(?=[${cjk}])`;
  const before = `(?:(?<![\\p{L}\\p{N}_])|${split})`;
  const after = `(?:(?![\\p{L}\\p{N}_])|${split})`;
  return `${before}(?:${src})${after}`;
}

// Individual message previews and highlighting match any term, even when
// the session-level AND is satisfied by terms in different messages.
let reTermCache = {term: null, cased: null, word: null, regex: null, single: null, global: null};
function reTerm(global) {
  const c = reTermCache, cased = !!S.opts.case, word = !!S.opts.word, regex = !!S.opts.regex;
  if (c.term !== S.term || c.cased !== cased || c.word !== word || c.regex !== regex) {
    let src = null, single = null, glob = null;
    if (regex) {
      src = S.term;
      if (word) src = `(?<!\\w)(?:${src})(?!\\w)`;
    } else {
      const terms = searchTerms(S.term).sort((a, b) => b.length - a.length);
      if (terms.length) src = terms.map(literalSource).join('|');
    }
    if (src !== null) {
      const base = (cased ? '' : 'i') + (regex ? '' : 'u');
      try {
        single = new RegExp(src, base);
        glob = new RegExp(src, base + 'g');
      } catch {
        single = glob = null;   // 正则写到一半是常态, 不该炸掉整个界面
      }
    }
    reTermCache = {term: S.term, cased, word, regex, single, global: glob};
  }
  const re = global ? reTermCache.global : reTermCache.single;
  if (re) re.lastIndex = 0;
  return re;
}

let regexWorker = null, regexGeneration = '', regexRequest = 0, regexPaintTimer = null;
let regexResultRevision = 0, regexSearchRevision = 0, regexFailed = false;
let regexFailureCount = 0, regexFailureLoggedAt = -Infinity;
const regexResults = new Map(), regexPending = new Map(), regexByText = new Map();
function resetRegexSearch() {
  regexSearchRevision++;
  regexFailed = false;
  regexWorker?.terminate();
  regexWorker = null;
  regexGeneration = '';
  regexResults.clear();
  for (const job of regexPending.values()) job.resolve([]);
  regexPending.clear();
  regexByText.clear();
  clearTimeout(regexPaintTimer);
  regexPaintTimer = null;
}

function regexMatches(text) {
  if (regexFailed) return Promise.resolve([]);
  const re = reTerm(true);
  if (!re) return Promise.resolve([]);
  const generation = `${re.source}\0${re.flags}`;
  if (regexGeneration !== generation) {
    resetRegexSearch();
    regexGeneration = generation;
  }
  text = String(text ?? '');
  if (regexResults.has(text)) return Promise.resolve(regexResults.get(text));
  if (regexByText.has(text)) return regexByText.get(text);
  if (!regexWorker) {
    regexWorker = new Worker(appUrl('regex-worker.js'));
    regexWorker.onmessage = ({data}) => {
      if (regexFailureCount) {
        browserAuditEvent('search.regex_worker_recovered', {failures: regexFailureCount});
        regexFailureCount = 0;
      }
      const job = regexPending.get(data.id);
      if (!job) return;
      regexPending.delete(data.id);
      regexByText.delete(job.text);
      data.ranges.matched = !!data.matched;
      regexResults.set(job.text, data.ranges);
      job.resolve(data.ranges);
      if (regexPaintTimer === null) regexPaintTimer = setTimeout(() => {
        regexPaintTimer = null;
        regexResultRevision++;
        renderSide();
      }, 50);
    };
    regexWorker.onerror = event => {
      event.preventDefault();
      resetRegexSearch();
      regexFailed = true;
      $('#stat').textContent = '正则匹配暂不可用，请按 Enter 重试或修改搜索内容。';
      $('#stat').classList.add('err');
      regexFailureCount++;
      if (performance.now() - regexFailureLoggedAt >= 10000) {
        regexFailureLoggedAt = performance.now();
        console.warn('正则匹配 worker 不可用；可按 Enter 重试。');
        browserAuditEvent('search.regex_worker_failed', {failures: regexFailureCount}, {severity: 'error'});
      }
    };
  }
  const id = ++regexRequest;
  let resolve;
  const promise = new Promise(done => { resolve = done; });
  regexPending.set(id, {text, promise, resolve});
  regexByText.set(text, promise);
  regexWorker.postMessage({id, text, source: re.source, flags: re.flags, limit: MARK_MAX});
  return promise;
}

function regexCached(text) {
  if (!reTerm(true)) return [];
  // Starting a request also invalidates results from a changed query/options.
  regexMatches(text);
  return regexResults.get(String(text ?? '')) || [];
}

// 本地过滤对每个会话和 agent 行都调用；按查询与影响编译结果的选项缓存（无 g 标志，test 无状态）。
const LITERAL_MATCH_CACHE_LIMIT = 16384;
let literalSearchCache = {term: null, cased: null, word: null, mode: null, res: [], matched: new Map()};
function literalSearchState() {
  const c = literalSearchCache, cased = !!S.opts.case, word = !!S.opts.word, mode = S.opts.mode || 'all';
  if (c.term !== S.term || c.cased !== cased || c.word !== word || c.mode !== mode) {
    const res = (c.term === S.term && c.cased === cased && c.word === word) ? c.res
      : searchTerms(S.term).map(term => new RegExp(literalSource(term), cased ? 'u' : 'iu'));
    literalSearchCache = {term: S.term, cased, word, mode, res, matched: new Map()};
  }
  return literalSearchCache;
}

function matchesSearch(text) {
  if (S.opts.regex) return hasTerm(text);
  const state = literalSearchState();
  let hit = state.matched.get(text);
  if (hit !== undefined) return hit;
  const test = re => re.test(text);
  hit = state.mode === 'any' ? state.res.some(test) : state.res.every(test);
  if (state.matched.size >= LITERAL_MATCH_CACHE_LIMIT) state.matched.clear();
  state.matched.set(text, hit);
  return hit;
}

function hasTerm(t) {
  if (!S.term) return false;
  if (S.opts.regex) return !!regexCached(t).matched;
  const re = reTerm(false);
  return re ? re.test(t) : false;
}

function hl(text) {
  text = String(text);
  if (S.term && S.opts.regex) {
    let html = '', last = 0;
    for (const [start, end] of regexCached(text)) {
      html += esc(text.slice(last, start)) + `<mark>${esc(text.slice(start, end))}</mark>`;
      last = end;
    }
    return html + esc(text.slice(last));
  }
  const re = S.term && reTerm(true);
  if (!re) return esc(text);
  let html = '', last = 0;
  for (const match of text.matchAll(re)) {
    if (!match[0]) continue;
    html += esc(text.slice(last, match.index)) + `<mark>${esc(match[0])}</mark>`;
    last = match.index + match[0].length;
  }
  return html + esc(text.slice(last));
}

// The server's 40-character context can hide the hit below the sidebar's
// two-line clamp. Keep a short Unicode-safe lead-in; the title retains the
// full excerpt. Apply this to both newly created and reconciled rows.
function sidebarSnippet(text) {
  const start = S.opts.regex ? regexCached(text)[0]?.[0] : reTerm(false)?.exec(text)?.index;
  if (start !== undefined) {
    const before = Array.from(text.slice(0, start));
    if (before.length > 8) text = '…' + before.slice(-8).join('') + text.slice(start);
  }
  return hl(text);
}

function activeSearchBox() {
  return SessionContentView.kind === 'sdk' ? SdkView.box : $('#msgs');
}

let hasActiveSearchMarks = false, hasActiveSearchHashits = false;
const searchMarkCounts = new WeakMap();
// Repainting or switching panes must not give the same query another quota.
const searchExpansionStates = new WeakMap();
const searchHighlightKey = () => JSON.stringify([S.term, S.opts.case, S.opts.word, S.opts.regex]);

function bindSearchDisclosure(node, text, expanded, open) {
  node.dataset.searchDisclosure = '';
  node._searchDisclosure = key => {
    const box = node.closest('.msgs');
    if (!box || !node.isConnected || node.closest('.turn-process-body[hidden]')) return;
    if (expanded() || node._searchManuallyCollapsed) return;
    const source = text();
    let run = node._searchDisclosureRun;
    if (run?.key !== key || run.source !== source
        || (S.opts.regex && run.regexRevision !== regexSearchRevision)) {
      const texts = Array.isArray(source) ? source : [source];
      const result = S.opts.regex
        ? Promise.all(texts.map(regexMatches)).then(ranges => ranges.some(matches => matches.matched))
        : texts.some(hasTerm);
      run = node._searchDisclosureRun = {key, source, result, regexRevision: regexSearchRevision};
    }
    const apply = matched => {
      if (key !== searchHighlightKey() || node._searchDisclosureRun !== run
          || (S.opts.regex && run.regexRevision !== regexSearchRevision)
          || !node.isConnected || node.closest('.msgs') !== box
          || expanded() || node._searchManuallyCollapsed) return;
      if (!matched) { node.classList.remove('hashit'); return; }
      let state = searchExpansionStates.get(box);
      if (state?.key !== key) {
        state = {key, opened: new Set()};
        searchExpansionStates.set(box, state);
      }
      if (state.opened.size >= AUTO_OPEN_MAX) {
        for (const prior of state.opened) if (!box.contains(prior)) state.opened.delete(prior);
      }
      if (state.opened.size >= AUTO_OPEN_MAX && !state.opened.has(node)) {
        hasActiveSearchHashits = true;
        node.classList.add('hashit');
      } else {
        state.opened.add(node);
        node.classList.remove('hashit');
        open();
      }
    };
    if (typeof run.result === 'boolean') apply(run.result);
    else return run.result.then(apply);
  };
}

function prepareSearchDisclosures(root, key) {
  const pending = [];
  for (const node of [root, ...root.querySelectorAll('[data-search-disclosure]')]) {
    if (!node.hasAttribute?.('data-search-disclosure')) continue;
    const work = node._searchDisclosure?.(key);
    if (work) pending.push(work);
  }
  return pending;
}

function stampDiffViewSearchKey(root, value) {
  if (root.parentElement?.classList.contains('file-change-body')) root._searchHighlightKey = value;
  else for (const viewNode of root.querySelectorAll('.file-change-body > *')) viewNode._searchHighlightKey = value;
}

function clearSearchAnnotations(root) {
  for (const mark of root.querySelectorAll('mark')) {
    const parent = mark.parentNode;
    mark.replaceWith(document.createTextNode(mark.textContent));
    parent.normalize();
    const slice = parent.closest('sd-syntax-slice');
    if (slice) queueSyntaxSlice(slice, slice._visible);
  }
  root.querySelectorAll('.hashit').forEach(node => node.classList.remove('hashit'));
  stampDiffViewSearchKey(root, '');
}

function searchMarkBudget(root) {
  const box = root.closest('.msgs');
  if (!box) return MARK_MAX - root.querySelectorAll('mark').length;
  let state = searchMarkCounts.get(box);
  if (!state) {
    const marks = new Set(box.querySelectorAll('mark'));
    const update = mark => {
      if (box.contains(mark)) marks.add(mark);
      else marks.delete(mark);
    };
    const visit = node => {
      if (node.nodeType !== 1) return;
      if (node.matches('mark')) update(node);
      node.querySelectorAll('mark').forEach(update);
    };
    const apply = records => {
      for (const {addedNodes, removedNodes} of records) {
        addedNodes.forEach(visit);
        removedNodes.forEach(visit);
      }
    };
    state = {marks, apply, observer: new MutationObserver(apply)};
    searchMarkCounts.set(box, state);
    state.observer.observe(box, {childList: true, subtree: true});
  }
  state.apply(state.observer.takeRecords());
  return Math.max(0, MARK_MAX - state.marks.size);
}

// Query changes only repaint annotations. Keep the opened conversation, its
// disclosure choices and scroll position, including the hidden ordinary view.
function refreshSearchHighlights() {
  S.cur = -1;
  if (hasActiveSearchMarks || hasActiveSearchHashits || S.term) {
    const boxes = document.querySelectorAll('#msgs, .sdk-msgs');
    if (hasActiveSearchMarks || hasActiveSearchHashits) {
      for (const box of boxes) clearSearchAnnotations(box);
      hasActiveSearchMarks = false;
      hasActiveSearchHashits = false;
    }
    if (S.term) {
      for (const box of boxes) markMatches(box);
    }
  }
  updateMatchNav();
}

/** 在已渲染的 DOM 里给命中词套 <mark>, 走文本节点所以不会破坏标签。 */
function markMatches(root) {
  if (!S.term) return 0;
  const key = searchHighlightKey();
  const budget = searchMarkBudget(root);
  if (!budget) return 0;
  const history = root.closest('.sdk-history');
  if (history) history._searchHighlightKey = key;
  stampDiffViewSearchKey(root, '__partial__');
  const disclosures = prepareSearchDisclosures(root, key);
  if (S.opts.regex) return markRegexMatches(root, key, disclosures);
  const re = reTerm(true);
  if (!re) return 0;
  // 只高亮正文: 折叠预览是正文副本, 高亮在那里会造成重复计数。
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT, {
    acceptNode: n => {
      const msg = n.parentElement.closest('.msg');
      return n.parentElement.closest('mark, .hashit, .turn-process-body[hidden], .mb[hidden], .fold-preview, .thinking-disclosure, .katex, .mermaid-toolbar')
        || !msg || !SEARCH_ROLES.has(msg.dataset.role)
        ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT;
    },
  });
  let count = 0;
  // Advance the walker before replacing its current node.
  for (let t = walker.nextNode(); t && count < budget;) {
    const frag = document.createDocumentFragment();
    let last = 0, m;
    re.lastIndex = 0;
    while ((m = re.exec(t.nodeValue))) {
      if (!m[0]) { re.lastIndex += re.unicode && t.nodeValue.codePointAt(re.lastIndex) > 0xffff ? 2 : 1; continue; }
      frag.append(t.nodeValue.slice(last, m.index));
      const mk = document.createElement('mark');
      mk.textContent = m[0];
      frag.appendChild(mk);
      hasActiveSearchMarks = true;
      last = m.index + m[0].length;
      if (++count >= budget) break;
    }
    const next = count < budget ? walker.nextNode() : null;
    if (last) {
      frag.append(t.nodeValue.slice(last));
      t.replaceWith(frag);
    }
    t = next;
  }
  if (count < budget) stampDiffViewSearchKey(root, key);
  return count;
}

async function markRegexMatches(root, key, disclosures) {
  if (disclosures.length) await Promise.all(disclosures);
  if (key !== searchHighlightKey() || !root.isConnected) return;
  if (!searchMarkBudget(root)) { updateMatchNav(); return; }
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT, {
    acceptNode: n => {
      const msg = n.parentElement?.closest('.msg');
      return n.parentElement?.closest('mark, .hashit, .turn-process-body[hidden], .mb[hidden], .fold-preview, .thinking-disclosure, .katex, .mermaid-toolbar')
        || !msg || !SEARCH_ROLES.has(msg.dataset.role)
        ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT;
    },
  });
  const targets = [];
  for (let node = walker.nextNode(); node; node = walker.nextNode()) targets.push(node);
  let capped = false;
  for (const node of targets) {
    const text = node.nodeValue;
    const ranges = await regexMatches(text);
    if (key !== searchHighlightKey() || !root.isConnected) return;
    if (!node.isConnected || node.nodeValue !== text || node.parentElement.closest('mark')) continue;
    const budget = searchMarkBudget(root);
    if (budget <= 0) { capped = true; break; }
    if (!ranges.length) continue;
    const fragment = document.createDocumentFragment();
    let last = 0;
    for (const [start, end] of ranges.slice(0, budget)) {
      fragment.append(text.slice(last, start));
      const mark = document.createElement('mark');
      mark.textContent = text.slice(start, end);
      fragment.append(mark);
      hasActiveSearchMarks = true;
      last = end;
    }
    fragment.append(text.slice(last));
    node.replaceWith(fragment);
    if (ranges.length >= budget) { capped = true; break; }
  }
  if (!capped) stampDiffViewSearchKey(root, key);
  updateMatchNav();
}

function visibleSearchMarks(box) {
  return [...(box?.querySelectorAll('mark') || [])].filter(mark =>
    mark.checkVisibility ? mark.checkVisibility({visibilityProperty: true}) : mark.offsetParent);
}

function jumpMark(delta) {
  const box = activeSearchBox(), marks = visibleSearchMarks(box);
  if (!marks.length) return;
  const index = marks.findIndex(mark => mark.classList.contains('cur'));
  const next = index < 0 ? (delta > 0 ? 0 : marks.length - 1) : (index + delta + marks.length) % marks.length;
  focusSearchMark(box, marks[next]);
}

function focusSearchMark(box, mark) {
  box.querySelector('mark.cur')?.classList.remove('cur');
  mark.classList.add('cur');
  jumpWithinConversation(mark);
  updateMatchNav();
}

function updateMatchNav({jump = false} = {}) {
  const c = $('#mcount');
  if (!c) return 0;
  c.parentElement.hidden = !S.term;
  if (!S.term) {
    if (c.textContent !== '本页无匹配') c.textContent = '本页无匹配';
    c.classList.remove('capped');
    c.removeAttribute('title');
    if (!c._navBound) {
      $('#m-prev').onclick = () => jumpMark(-1);
      $('#m-next').onclick = () => jumpMark(1);
      c._navBound = true;
    }
    return 0;
  }
  const box = activeSearchBox();
  const hits = box?.querySelectorAll('mark').length || 0;
  const markCapped = hits >= MARK_MAX;
  const current = box?.querySelector('mark.cur');
  const marks = current ? visibleSearchMarks(box) : null;
  const index = marks?.indexOf(current) ?? -1;
  S.cur = index;
  c.textContent = index >= 0 ? `${index + 1}/${marks.length}${markCapped ? '+' : ''} 处匹配`
    : hits ? `${hits}${markCapped ? '+' : ''} 处匹配` : '本页无匹配';
  const capped = markCapped || Boolean(box?.querySelector('.hashit'));
  c.classList.toggle('capped', capped);
  if (capped) {
    c.title = `命中过多：只标注前 ${MARK_MAX} 处、自动展开前 ${AUTO_OPEN_MAX} 条，其余标 ● 需手动展开`;
  } else {
    c.removeAttribute('title');
  }
  $('#m-prev').onclick = () => jumpMark(-1);
  $('#m-next').onclick = () => jumpMark(1);
  c._navBound = true;
  if (jump && hits) jumpMark(1);
  return hits;
}

let searchResultJump = null;
function cancelSearchResultJump() {
  searchResultJump?.abort();
  searchResultJump = null;
}

async function openSearchResult(uid, agent) {
  const opening = openSession(uid, agent, {exact: true});
  const view = inflight, key = searchHighlightKey();
  const jump = searchResultJump = new AbortController();
  const signal = AbortSignal.any([jump.signal, view.signal]);
  const current = () => !signal.aborted && key === searchHighlightKey()
    && S.sel === uid && S.agent === agent;
  $('#detail').addEventListener('click', event => {
    if (event.target.closest('.session-views button')) jump.abort();
  }, {capture: true, signal});
  try {
    await opening;
    if (!current()) return;
    // A saved console layout can cover the conversation. Keep its layout
    // preference while revealing the history this result belongs to.
    if (typeof T !== 'undefined' && !$('#termpane').classList.contains('hidden')) closeTermPane(true);
    if (!SessionContentView.kind && !sessionHasChatView(uid) && SdkView.available(uid, agent))
      SessionContentView.open('sdk', uid, agent);
    const kind = SessionContentView.kind, generation = kind === 'sdk' ? SdkView.generation : null;
    const samePane = () => current() && SessionContentView.kind === kind
      && (generation == null || SdkView.current(generation));
    let box = activeSearchBox();
    if (!box) return;
    await markMatches(box);
    if (!samePane()) return;
    const first = visibleSearchMarks(box)[0];
    const gap = box.querySelector('.history-gap');
    const button = gap?.querySelector('.history-gap-load');
    if (button && historyPagesEnabled() && !(first?.compareDocumentPosition(gap) & Node.DOCUMENT_POSITION_FOLLOWING)) {
      // The first match may be in the omitted middle even when the tail has
      // matches. Read forward only as far as the first matching page.
      const re = reTerm(false);
      const until = async messages => {
        for (const message of messages) {
          if (!samePane()) break;
          if (!SEARCH_ROLES.has(message.role) || !message.text) continue;
          if (S.opts.regex ? (await regexMatches(message.text)).length : re?.test(message.text)) return true;
        }
        return false;
      };
      const located = await loadHistoryPage(uid, agent, button, 'all', {signal, current: samePane, until});
      if (!located || !samePane()) return;
      box = activeSearchBox();
      if (!box) return;
      await markMatches(box);
    }
    if (!samePane() || box !== activeSearchBox()) return;
    const mark = visibleSearchMarks(box)[0];
    if (mark) focusSearchMark(box, mark);
  } finally {
    jump.abort();
    if (searchResultJump === jump) searchResultJump = null;
  }
}

// ---------------------------------------------------------------- 详情
let inflight = null;
let pendingSessionOpen = null;

function ensureConsolePlaceholder(title = '控制台') {
  if ($('#a-term')) return;
  const heading = el('div', 'dhead');
  heading.innerHTML = `<div class="dtitle"><button class="mobile-back" type="button"
    title="返回会话列表" aria-label="返回会话列表">←</button><h2><span>${esc(title)}</span></h2>
    <div class="dhead-actions">${consoleButtonMarkup()}</div></div>`;
  PROJECT_VIEW.bindListButton(heading.querySelector('.mobile-back'), showMobileList);
  $('#detail').prepend(heading);
  bindConsoleButton(heading.querySelector('#a-term'), S.sel, S.agent);
}

function followContinuedSession(uid, sessions = S.sessions) {
  const byUid = sessions === S.sessions ? indexedSessions().byUid
    : new Map(sessions.map(row => [row.uid, row]));
  const seen = new Set();
  let cur = uid;
  while (cur && !seen.has(cur)) {
    seen.add(cur);
    const row = byUid.get(cur), next = byUid.get(row?.continued_in);
    if (!next || next.source !== row.source || (next.node_id || '') !== (row.node_id || '')) return cur;
    cur = next.uid;
  }
  return uid;
}

// 首次打开时的瞬时失败（503、断网）：正文保留“读取失败”，按退避自动重试
// 三次（1.5/3/6 s），期间可手动重试；仍失败则停在可点击重试的提示上。
const openRetries = new Map();
function scheduleOpenRetry(uid, agent, ac) {
  const key = viewKey(uid, agent);
  const attempt = (openRetries.get(key) || 0) + 1;
  const box = SessionContentView.kind === 'sdk'
    ? SdkView.history?.querySelector('.empty') : $('#detail .empty');
  const retry = () => {
    if (S.sel !== uid || S.agent !== agent || inflight !== ac) return;
    if (MOBILE.matches && !document.body.classList.contains('mobile-detail')) return;
    openRetries.set(key, attempt);
    openSession(uid, agent, {historyMode:'none'});
  };
  if (box) {
    const button = document.createElement('button');
    button.type = 'button'; button.className = 'btn';
    button.textContent = '重试读取';
    button.onclick = retry;
    box.append(' ', button);
  }
  if (attempt <= 3) {
    const timer = setTimeout(retry, retryDelay(attempt - 1));
    if (box) box.append(document.createTextNode(` 正在自动重试（${attempt}/3）…`));
    ac.signal.addEventListener('abort', () => clearTimeout(timer), {once: true});
  } else openRetries.delete(key);
}

// 原生续接或 Codex 回退换了叶子时，对话页和控制台一起跟随，同一个 pty 保持连接。
// 用户主动打开的 fork 父会话（父会话链、显示父会话）不自动跟随分支。
async function followSelectedTimeline(followFork = true, operation = null) {
  const current = S.sessions.find(s => s.uid === S.sel);
  if (!current || S.agent) return false;
  // Revert owns the transition until its refreshed inventory is ready. Do not
  // let a background poll detach the editor before the action restores text.
  const pending = typeof CodexSdkActions !== 'undefined' && CodexSdkActions.pending;
  if (pending?.timelineUid === current.uid && pending !== operation) return false;
  // 手机停在列表页时不把人拽进详情；父会话已从列表消失，点开分支即可。
  if (MOBILE.matches && store.get('mobilePage', 'list') !== 'detail') return false;
  const heading = $('#detail > .dhead');
  if (heading?.dataset.uid === current.uid && heading.dataset.sdkPending === 'true'
      && typeof T !== 'undefined'
      && T.pending.some(row => row.initializes_claude && pendingNativeKey(row) === pendingNativeKey(current))) {
    await openSession(current.uid, null, {exact: true, historyMode: 'none', follow: true});
    return true;
  }
  const route = new URL(location.href).searchParams;
  if (route.get('record') === current.path && route.get('sid') === `${current.source}:${current.sid}`) return false;
  const continued = followContinuedSession(current.uid);
  const leaf = continued !== current.uid ? S.sessions.find(row => row.uid === continued)
    : followFork && hiddenForkParent(current) ? forkLeaf(current) : null;
  if (!leaf || leaf.uid === S.sel) return false;
  browserAuditEvent(continued !== current.uid ? 'session.continuation_followed' : 'session.fork_followed',
    {from_uid: S.sel}, {uid: leaf.uid});
  if (typeof migrateComposerDraft === 'function') migrateComposerDraft(S.sel, leaf.uid);
  if (typeof T !== 'undefined' && T.uid === S.sel) T.uid = leaf.uid;
  await openSession(leaf.uid, null, {exact: true});
  return true;
}

/** One shareable route for sidebar navigation and external research links. */
function sessionUrl(uid, agent = null) {
  // A launch can follow its native history before the catalog lists that row;
  // its terminal row already names the native SID.
  const row = S.sessions.find(s => s.uid === uid)
    || (typeof T !== 'undefined' ? (T.list || []).find(item => item.uid === uid && item.sid)
      || (T.sdkSessions || []).find(item => item.uid === uid && item.sid) : null);
  const pending = !row?.sid && typeof T !== 'undefined'
    ? T.pending.find(item => pendingUid(item.name) === uid) : null;
  if (!row?.sid && !pending) return null;
  return rowSessionUrl(pending || row, uid, agent, !!pending);
}

function rowSessionUrl(row, uid, agent, pending) {
  const node = row.node_id;
  const url = new URL(location.href);
  url.searchParams.delete('uid');
  url.searchParams.set('sid', pending
    ? uid.replace(`tmux:${node}~`, 'tmux:')
    : `${row.source}:${row.sid}${agent ? '/agent:' + agent : ''}`);
  url.searchParams.delete('record');
  const copies = indexedSessions().copies;
  if (row.path && (row.rewind_sid || row.continued_in || copies.has(JSON.stringify([node || '', row.source, String(row.sid)])))) {
    url.searchParams.set('record', row.path);
  }
  if (node) url.searchParams.set('node', node);
  else url.searchParams.delete('node');
  return url;
}
function updateSessionUrl(uid, agent, mode) {
  const url = sessionUrl(uid, agent);
  if (!url || mode === 'none' || url.href === location.href) return;
  const method = mode === 'replace' ? 'replaceState' : 'pushState';
  history[method](history.state, '', url);
  if (PROJECT_VIEW.cwd) showSessionLinkNotice('');
}
function revealSessionInSidebar(uid, agent, catalog = null) {
  const target = sidebarRowNode(uid, agent, true);
  // Selecting an existing row opens its conversation, not its descendants.
  // In particular, do not clear a fold the user set with this row's caret.
  if (target) {
    target.scrollIntoView({block: 'nearest'});
    return;
  }
  const row = (catalog || S.sessions).find(s => s.uid === uid);
  // Opening a conversation directly can still leave its directory hidden in the list.
  if (!row || !directorySelected(row)) return;
  // Link lookup may need the full inventory; retain only the opened branches
  // afterwards so ordinary polling keeps the compact catalog contract.
  let rebase = !!catalog, changed = rebase;
  if (catalog) S.sessions = catalog;
  if (S.term || S.results) { cancelSearch(true); changed = true; }
  if (S.view === 'group' && !globalThis.SessionDockGroups?.matches(row)) {
    S.view = 'tree'; store.set('view', S.view); changed = true;
  }
  if (!visible().some(s => s.uid === uid)) {
    if (S.term || S.results) cancelSearch(true);
    if (S.off.delete(row.source)) store.set('off', [...S.off]);
    if (HUB_MODE && Nodes.off.delete(row.node_id)) store.set('nodesOff', [...Nodes.off]);
    if (S.activeOnly) { S.activeOnly = false; store.set('activeOnly', false); }
    changed = true;
  }
  // 按需模式也沿祖先链展开，但保留用户选择的显示模式和目标自身的折叠。
  const byKey = indexedSessions().lastByNative;
  const seen = new Set();
  for (let current = row; current && !seen.has(current.uid);
       current = sidebarNested() ? nestParentOf(current, byKey) : null) {
    seen.add(current.uid);
    // A hidden link target needs its ancestors, but not its own children.
    if (current.uid !== uid || agent) {
      if (sidebarLazy() && !S.lazyOpen.has(current.uid)) {
        S.lazyOpen.set(current.uid, {source: current.source, sid: current.sid, node_id: current.node_id || ''});
        rebase = changed = true;
      }
      if (sidebarNestFolds().delete(current.uid)) changed = true;
    }
  }
  if (sidebarLazy()) pruneLazyRows();
  if (rebase) {
    S.sig = '';
    ++sessionLoadRun;
    sessionPollController?.abort();
    // The full lookup signature does not cover this compact expanded scope.
    // Fetch its baseline even when the stream already delivered its initial event.
    void pollSessions();
  }
  if (changed && !S.term) store.set('nestClosed', [...S.nestClosed]);
  const groups = groupBy(visible(), {skipClosed: true});
  const contains = session => session.uid === uid
    || (groups.children.get(session.uid) || []).some(contains);
  for (const [key, rows, summary] of groups) {
    const found = summary ? summary.roots.some(contains) : rows.some(r => r.s.uid === uid);
    if (found && sidebarGroupFolds().delete(key)) {
      if (!S.term) store.set('closed', [...S.closed]);
      changed = true;
    }
  }
  if (changed) { renderView(); renderChips(); if (HUB_MODE) renderNodes(); renderSide(); }
  sidebarRowNode(uid, agent, true)?.scrollIntoView({block: 'nearest'});
}

async function openSession(uid, agent = null, {exact = false, historyMode = 'push', follow = false, sidebarCatalog = null} = {}) {
  cancelSearchResultJump();
  const selectedAgent = agent || null;
  if (!selectedAgent && !exact) uid = followContinuedSession(uid, sidebarCatalog || S.sessions);
  if (!selectedAgent && !exact && hiddenForkParent(S.sessions.find(s => s.uid === uid))) {
    uid = forkLeafUid(uid);
  }
  if (!follow && (historyMode === 'push' || uid !== S.sel || selectedAgent !== S.agent)) {
    PROJECT_VIEW.setListOpen(false);
  }
  const key = viewKey(uid, selectedAgent);
  const pending = pendingSessionOpen;
  // Another click on the current loading view shares its ownership and history
  // reads. Recovery, internal reopens and returning from the mobile list still
  // go through selection again.
  if (!follow && historyMode === 'push' && pending?.key === key
      && S.sel === uid && S.agent === selectedAgent
      && inflight === pending.controller && !pending.controller.signal.aborted
      && (!MOBILE.matches || document.body.classList.contains('mobile-detail'))) {
    updateSessionUrl(uid, selectedAgent, historyMode);
    return pending.task;
  }
  const task = openSelectedSession(uid, selectedAgent, {historyMode, follow, sidebarCatalog})
    .finally(() => { if (pendingSessionOpen?.task === task) pendingSessionOpen = null; });
  pendingSessionOpen = {key, task, controller: inflight};
  return task;
}

/** `follow` continues the page already on screen (a new launch reaching its
 *  native history): keep the composer and its focus, and leave the launch
 *  stage up until the conversation replaces it instead of flashing a spinner. */
async function openSelectedSession(uid, selectedAgent, {historyMode, follow, sidebarCatalog}) {
  browserAuditEvent('session.opened', {agent: selectedAgent || '', cached: cache.has(viewKey(uid, selectedAgent))},
    {uid});
  inflight?.abort();            // 连点列表时, 放弃上一个还没回来的请求
  const ac = inflight = new AbortController();
  closeWatch();
  ++renderSeq;                 // Cancel detached render batches before the next fetch completes.
  syntaxRequest?.abort();
  syntaxQueue.clear();
  formulaRoots.clear();
  if (typeof T !== 'undefined') {
    if (T.uid && (T.uid !== uid || selectedAgent)) closeTermPane(true);
    if (!follow) $('#composer').classList.add('hidden');    // 先收起, 渲染完再按新会话的状态决定
  }
  S.sel = uid;
  S.agent = selectedAgent;
  SessionContentView.sync();
  renderNetworkNotice();
  syncSessionNotices();
  clearUnread(uid, selectedAgent);
  store.set('sel', uid);
  store.set('agent', S.agent ? { uid, id: S.agent } : null);
  revealSessionInSidebar(uid, selectedAgent, sidebarCatalog);
  paintSidebarSelection(uid, selectedAgent);
  updateSessionUrl(uid, selectedAgent, historyMode);

  const row = S.sessions.find(row => row.uid === uid);
  const title = selectedAgent ? row?.agent_items?.find(item => item.id === selectedAgent)?.title : row?.title;
  setSessionPageTitle(title);
  if (!follow) {
    // Retire the previous view before ownership discovery can yield, including
    // cache hits. Selection, visible title and actions must name the same view.
    disposeMessageObservers($('#msgs'));
    $('#detail').innerHTML = '<div class="spin">正在读取会话…</div>';
    ensureConsolePlaceholder(title || '控制台');
    auditDetailRendered('loading');
  }
  showMobileDetail();
  const key = viewKey(uid, selectedAgent);
  let historyReady;
  const readHistory = () => historyReady ||= fetchMessages(uid, {
    agent: selectedAgent, signal: ac.signal, windowed: true,
  }).then(result => {
    if (ac.signal.aborted || S.sel !== uid || S.agent !== selectedAgent || inflight !== ac) return null;
    const {data, bytes} = result;
    cacheMessages(key, data, bytes);
    S.lastSync = Date.now();
    return result;
  }, error => {
    // Both the detail and SDK views await this read. Superseding the selection
    // cancels the shared result without reporting a history failure.
    if (ac.signal.aborted) return null;
    throw error;
  });
  if (!follow) {
    const selectionReady = SdkView.selectFor(uid, selectedAgent);
    let remembered = cacheGet(key);
    const mode = SdkView.views.get(viewKey(uid, selectedAgent))
      || savedSessionView(uid, selectedAgent) || defaultSessionView(uid);
    // Cold history is read-only too. Start its finite window alongside runtime
    // discovery and show it if it arrives first, just like a warm cache hit.
    // Keep the original promise for normal error handling and final rendering.
    if (!remembered && (selectedAgent || !SdkView.pending(uid))) {
      const early = await Promise.race([
        selectionReady.then(() => null),
        readHistory().catch(() => null),
      ]);
      if (S.sel !== uid || S.agent !== selectedAgent || inflight !== ac) return;
      if (early) remembered = cacheGet(key);
    }
    // Reading cached history does not require fresh runtime ownership. Keep
    // actions disconnected until discovery has selected the current owner.
    if (remembered) {
      if (SessionContentView.kind === 'sdk') SessionContentView.close();
      await renderSession(remembered.meta, remembered.msgs, remembered.activity,
        {startWatch: false, preview: true, sdkPreview: mode === 'sdk' && SdkView.available(uid, selectedAgent)});
      if (S.sel !== uid || S.agent !== selectedAgent || inflight !== ac) return;
    }
    await selectionReady;
    if (S.sel !== uid || S.agent !== selectedAgent || inflight !== ac) return;
    if (SdkView.discovering && !SdkView.finishDiscovery()) SessionContentView.close();
  }
  if (S.sel !== uid || S.agent !== selectedAgent || inflight !== ac) return;
  if (SessionContentView.kind === 'sdk') {
    if (SdkView.defaultFor(uid, selectedAgent)) SdkView.retryOpen();
    else SessionContentView.close();
  }

  const sdkPending = !selectedAgent && SdkView.pending(uid);
  if (sdkPending) {
    await renderSession(sdkPending, [], null, {startWatch:false});
    return;
  }
  const hit = cacheGet(key);
  if (hit && !historyReady) {
    // 先把缓存立即画出来，但暂不占一个长期 SSE 连接。补齐缓存游标之后再
    // 建 watch，避免 HTTP/1 连接池紧张时增量 fetch 永远排在 EventSource 后。
    await renderSession(hit.meta, hit.msgs, hit.activity, { startWatch: false });
    if (S.sel === uid && S.agent === selectedAgent) {
      await syncSession(uid, selectedAgent);
      if (SdkView.uid === uid && SdkView.agent === selectedAgent && SdkView.pane)
        await SdkView.refreshHistory(SdkView.generation);
      if (S.sel === uid && S.agent === selectedAgent) watchSession(uid, selectedAgent);
    }
    return;
  }

  // Following a launch is background synchronization of the page already on
  // screen. Keep its header/composer intact until the native view is ready.
  let res;
  try {
    readHistory();
    // Choose the requested surface before waiting for history. Its independent
    // SDK connection can start now; history reuses this read once cached.
    if (!SessionContentView.kind && SdkView.defaultFor(uid, selectedAgent))
      SessionContentView.open('sdk', uid, selectedAgent, {historyReady});
    else if (SessionContentView.kind === 'sdk') {
      SdkView.historyReady = historyReady;
      SdkView.refreshHistory(SdkView.generation);
    }
    res = await historyReady;
  } catch (e) {
    if (ac.signal.aborted || inflight !== ac || S.sel !== uid || S.agent !== selectedAgent) return;
    progressDone();
    $('#detail').innerHTML = `<div class="empty">读取失败: ${esc(e.message)}</div>`;
    const fallbackSource = SOURCES[sessionSourceOf(uid)]?.name;
    ensureConsolePlaceholder(SdkView.defaultFor(uid, selectedAgent)
      ? S.sessions.find(row => row.uid === uid)?.title || `${fallbackSource || 'Agent'} SDK` : '控制台');
    if (!reportReadFailure(uid, selectedAgent, e)) scheduleOpenRetry(uid, selectedAgent, ac);
    auditDetailRendered('load-failed', {error: String(e.message || e).slice(0, 300)});
    return;
  }
  if (!res || ac.signal.aborted || inflight !== ac || S.sel !== uid || S.agent !== selectedAgent) return;
  const { data } = res;
  migrationReadFailures.delete(key); openRetries.delete(key);

  // A visible preview may already have received a newer tail while ownership
  // was pending. Finalizing selection must not rewind that accepted history.
  const current = cacheGet(key);
  const checkpoint = current || data;
  S.cursors.set(key, {end: checkpoint.end, head: checkpoint.version.head, anchor: checkpoint.anchor});
  await renderSession(current?.meta || data.meta, current?.msgs || data.messages,
    current ? current.activity : data.activity);
}

// ---- 保持贴底 ----
// 只要用户没有主动往上翻, 消息区就一直停在最新一条: 新消息追加、消息展开/折叠、
// 图片或表格撑高、窗口缩放, 都要跟着走。
const BOTTOM_SLACK = 48;
// Each conversation surface owns its follow state; SDK and CLI use the same policy.
function messageScrollState(box) {
  return box._messageScroll ||= {stick: true, lastTop: 0, lockUntil: 0, selfScroll: false, settleTick: 0};
}

/** 窗口缩放会让浏览器自己调整滚动位置, 那一小段时间内的滚动不算用户意图。
 *  只在 window resize 时用 —— 别在内容变化时也锁, 否则锁会被不断续期,
 *  用户主动往上翻都会被忽略。 */
function lockStick(box, ms = 300) { messageScrollState(box).lockUntil = performance.now() + ms; }

function atBottom(box) {
  return box.scrollHeight - box.scrollTop - box.clientHeight <= BOTTOM_SLACK;
}

function stickBottom(box, force) {
  const scroll = messageScrollState(box);
  if (force) scroll.stick = true;
  if (!scroll.stick) return;
  scroll.selfScroll = true;
  box.scrollTop = box.scrollHeight;
  // 必须读回来: 浏览器会把它夹到 maxScroll, 直接记 scrollHeight 的话
  // 下一次 scroll 事件会把这当成"用户往上翻了一大截", 跟随就断了
  scroll.lastTop = box.scrollTop;
  requestAnimationFrame(() => { scroll.selfScroll = false; });
}

/** 展开/收起大块内容时把触发控件钉在原来的视口坐标。用户点开过程是在看
 *  这一段，不再属于“持续跟随最底部”；否则 ResizeObserver 会把按钮直接
 *  推出屏幕。补两帧可覆盖语法高亮等紧随其后的同步布局变化。 */
function mutateKeepingMessageAnchor(anchor, mutate) {
  const box = anchor?.closest('.msgs');
  if (!box || !box.contains(anchor)) return mutate();
  const scroll = messageScrollState(box);
  const top = anchor.getBoundingClientRect().top;
  scroll.stick = false;
  scroll.lastTop = box.scrollTop;
  const restore = () => {
    if (!anchor.isConnected || box !== anchor.closest('.msgs')) return;
    const delta = anchor.getBoundingClientRect().top - top;
    if (Math.abs(delta) < .5) return;
    scroll.selfScroll = true;
    box.scrollTop += delta;
    scroll.lastTop = box.scrollTop;
    requestAnimationFrame(() => { scroll.selfScroll = false; });
  };
  const result = mutate();
  restore();
  requestAnimationFrame(() => {
    restore();
    requestAnimationFrame(restore);
  });
  return result;
}

function jumpWithinConversation(target, block = 'center') {
  const box = target?.closest('.msgs');
  if (!target || !box?.contains(target)) return;
  const scroll = messageScrollState(box);
  scroll.stick = false;
  scroll.lastTop = box.scrollTop;
  target.scrollIntoView({block, behavior: 'smooth'});
}

function disposeMessageObservers(box) {
  box?._ro?.disconnect();
  box?._mo?.disconnect();
  box?._previewObserver?.disconnect();
}

function watchBottom(box) {
  const scroll = messageScrollState(box);
  scroll.stick = true;
  scroll.lastTop = box.scrollTop;
  box._scrollBindings?.abort();
  const {signal} = box._scrollBindings = new AbortController();
  // 按滚动"方向"判断意图, 而不是按当前是否贴底 —— 窗口缩小、内容展开都会让
  // "是否贴底"瞬间变假, 那不是用户想离开底部。
  // 直接听用户的动作来判断"想离开底部"。不能只靠 scroll 事件推方向:
  // 布局重排、程序自身的滚动都会产生 scroll, 混在一起分不清谁是谁。
  const leave = () => { scroll.stick = false; };
  box.addEventListener('wheel', e => { if (e.deltaY < 0) leave(); }, { passive: true, signal });
  box.addEventListener('touchmove', leave, { passive: true, signal });
  box.addEventListener('keydown', e => {
    if (['PageUp', 'ArrowUp', 'Home'].includes(e.key)) leave();
  }, {signal});
  box.addEventListener('scroll', () => {
    const top = box.scrollTop;
    // 拖滚动条没有 wheel 事件, 靠方向补一手 (排除程序自己滚的那些)
    if (!scroll.selfScroll && performance.now() >= scroll.lockUntil && top < scroll.lastTop - 2) scroll.stick = false;
    else if (atBottom(box)) {
      scroll.stick = true;                               // 回到底部就恢复跟随
      if (box._turnSealPending) queueMicrotask(() => flushPendingTurnSeal(box));
    }
    scroll.lastTop = top;
  }, {signal});
  observeMessageLayout(box, () => settle(box));
}

// Both conversation surfaces need height-based expansion after insertion and resize.
function observeMessageLayout(box, onLayout = () => {}) {
  // 内容高度变化 (展开消息、渲染完成、字体加载…) 时跟随
  if (window.ResizeObserver) {
    disposeMessageObservers(box);
    const ro = new ResizeObserver(entries => measureBrowserWork('conversation.resize', () => {
      for (const {target} of entries) {
        target._refreshClip?.();
        queueScrollFade(target.closest(BUBBLE_SCROLL_PREVIEW));
      }
      onLayout();
    }, {entries: entries.length}));
    ro.observe(box);
    // 普通消息只盯底部 30 条，避免上万节点的观察成本；但图片、公式、表格即使
    // 位于很早的消息里，加载或窄屏重排也会改变总高度，必须额外观察。
    const rich = new Set(), ordinary = new Set();
    const richSelector = `img, .katex, .tw, ${BUBBLE_SCROLL_PREVIEW}`;
    const previews = window.IntersectionObserver && new IntersectionObserver(entries => {
      for (const {target, isIntersecting} of entries) {
        if (!rich.has(target)) continue;
        if (isIntersecting) ro.observe(target);
        else if (!ordinary.has(target)) ro.unobserve(target);
      }
    }, {root: box, rootMargin: '400px 0px'});
    box._previewObserver = previews;
    const visitRich = (root, visit) => {
      if (root.matches?.(richSelector)) visit(root);
      root.querySelectorAll?.(richSelector).forEach(visit);
    };
    const observeRich = root => visitRich(root, node => {
      if (rich.has(node)) return;
      rich.add(node);
      if (previews && node.matches(BUBBLE_SCROLL_PREVIEW)) previews.observe(node);
      else ro.observe(node);
    });
    const syncTail = () => {
      const tail = new Set();
      for (let node = box.lastElementChild; node && tail.size < 30; node = node.previousElementSibling) tail.add(node);
      for (const node of ordinary) if (!tail.has(node)) { ordinary.delete(node); if (!rich.has(node)) ro.unobserve(node); }
      for (const node of tail) if (!ordinary.has(node)) { ordinary.add(node); ro.observe(node); }
    };
    const isContainerTarget = target => target === box
      || Boolean(target?.matches?.('.sdk-live, .sdk-history, .sdk-queue, .turn-process, .turn-process-body, .grp:not(.sdk-tool-group), .tool-group'));
    syncTail();
    ConversationUI.refreshToolTails(box);
    observeRich(box);
    box._ro = ro;
    const mo = new MutationObserver(ms => measureBrowserWork('conversation.mutations', () => {
      let boxChildrenChanged = false, containerElementsChanged = false;
      for (const m of ms) {
        queueScrollFade(m.target.closest?.(BUBBLE_SCROLL_PREVIEW));
        let addedEl = false, removedEl = false;
        for (const n of m.addedNodes) {
          if (n.nodeType === 1) {
            addedEl = true;
            if (box.contains(n)) observeRich(n);
          }
        }
        for (const n of m.removedNodes) {
          if (n.nodeType !== 1) continue;
          removedEl = true;
          if (box.contains(n)) continue;
          visitRich(n, node => {
            if (!box.contains(node) && rich.delete(node)) {
              previews?.unobserve(node);
              if (!ordinary.has(node)) ro.unobserve(node);
            }
          });
        }
        if (addedEl || removedEl) {
          if (m.target === box) boxChildrenChanged = true;
          if (isContainerTarget(m.target)) containerElementsChanged = true;
        }
      }
      if (boxChildrenChanged) syncTail();
      if (containerElementsChanged) ConversationUI.refreshToolTails(box);
      onLayout();
    }, {mutations: ms.length}));
    mo.observe(box, { childList: true, subtree: true });
    box._mo = mo;
  }
}

// ---- 跟随中的底部留白 ----
// 回合进行中，新气泡会让视口下方的内容变矮：末尾独立露出的工具并入摘要、
// 运行中的输出被收起。贴底跟随时这会把整屏内容往下拽，紧接着新内容又把它
// 推上去，看起来就是上下跳。视口顶端的内容没动时，用 .msgs::after 的留白
// 补上变矮的高度，后续增长先吃掉留白；回合结束、离开底部或上方结构变化时释放。
const FOLLOW_SPACE_MAX = .6;          // 留白最多占视口高度的比例

function firstVisibleChildBelow(children, targetBottom) {
  let lo = 0, hi = children.length - 1, found = null;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    let probe = mid, el = children[probe], rect = el.getBoundingClientRect();
    if (el.hidden || (rect.height === 0 && rect.width === 0)) {
      let r = mid + 1;
      while (r <= hi) {
        const cand = children[r], cr = cand.getBoundingClientRect();
        if (!cand.hidden && (cr.height !== 0 || cr.width !== 0)) {
          probe = r; el = cand; rect = cr;
          break;
        }
        r++;
      }
      if (r > hi) { hi = mid - 1; continue; }
    }
    if (rect.bottom <= targetBottom) lo = probe + 1;
    else { found = el; hi = mid - 1; }
  }
  return found;
}

function followAnchorAt(box) {
  const r = box.getBoundingClientRect();
  if (r.height === 0 && r.width === 0) return null;
  const targetBottom = r.top + 8, maxTop = r.top + 80;
  const prev = box._messageScroll?.anchor;
  if (prev?.isConnected && box.contains(prev) && !prev.hidden
      && (!prev.classList.contains('turn-process') || prev.classList.contains('folded'))) {
    const pr = prev.getBoundingClientRect();
    if ((pr.height !== 0 || pr.width !== 0) && pr.top <= targetBottom && pr.bottom > targetBottom) return prev;
  }
  let hit = null;
  if (box.classList.contains('sdk-msgs') || box.firstElementChild?.matches('.sdk-history, .sdk-live, .sdk-queue')) {
    for (const child of box.children) {
      if (child.hidden) continue;
      if (child.matches('.sdk-history, .sdk-live, .sdk-queue')) {
        if (!child.children.length) continue;
        const sr = child.getBoundingClientRect();
        if ((sr.height === 0 && sr.width === 0) || sr.bottom <= targetBottom) continue;
        hit = firstVisibleChildBelow(child.children, targetBottom);
        if (hit) break;
      } else {
        const cr = child.getBoundingClientRect();
        if ((cr.height !== 0 || cr.width !== 0) && cr.bottom > targetBottom) { hit = child; break; }
      }
    }
  } else {
    hit = firstVisibleChildBelow(box.children, targetBottom);
  }
  if (!hit || hit.getBoundingClientRect().top > maxTop) return null;
  if (hit.classList.contains('turn-process') && !hit.classList.contains('folded')) {
    const body = hit.querySelector(':scope > .turn-process-body');
    if (body && !body.hidden) {
      const inner = firstVisibleChildBelow(body.children, targetBottom);
      if (inner && inner.getBoundingClientRect().top <= maxTop) hit = inner;
    }
  }
  return hit.closest('.msg, [data-sdk-item], .turn-process') || hit;
}

function followAnchorOffset(box, node) {
  return node.getBoundingClientRect().top - box.getBoundingClientRect().top + box.scrollTop;
}

function setFollowSpace(box, scroll, space) {
  if (space === (scroll.space || 0)) return;
  scroll.space = space;
  if (space) box.style.setProperty('--follow-space', `${space}px`);
  else box.style.removeProperty('--follow-space');
}

/** 在贴底之前调用：按上一次贴底后的内容高度和视口顶端锚点决定留白。 */
function holdFollowSpace(box) {
  const scroll = messageScrollState(box);
  const space = scroll.space || 0;
  const natural = box.scrollHeight - space;
  const live = scroll.stick && !!box._followLive?.();
  // 刚回到底部时没有可比的基线：保留现有留白，从这里重新记。
  let next = live ? space : 0;
  if (live && scroll.natural != null) {
    const change = natural - scroll.natural;
    if (change >= 0) next = Math.max(0, space - change);
    else {
      const anchor = scroll.anchor;
      const still = anchor?.isConnected && box.contains(anchor)
        && Math.abs(followAnchorOffset(box, anchor) - scroll.anchorOffset) < 1;
      next = still ? Math.min(space - change, Math.round(box.clientHeight * FOLLOW_SPACE_MAX)) : 0;
    }
  }
  setFollowSpace(box, scroll, next);
  scroll.natural = live ? natural : null;
}

function recordFollowAnchor(box) {
  const scroll = messageScrollState(box);
  scroll.anchor = scroll.natural == null ? null : followAnchorAt(box);
  scroll.anchorOffset = scroll.anchor ? followAnchorOffset(box, scroll.anchor) : 0;
}

/** 布局要好几帧才稳: 窗口变窄会让消息重新折行, scrollHeight 一路涨,
 *  只修一次会差一截。补几帧, 直到不再变化。 */

function settle(box) {
  const scroll = messageScrollState(box);
  if (!scroll.stick) {
    scroll.natural = null;
    if (!box._followLive?.()) setFollowSpace(box, scroll, 0);   // 回合结束后不留空白
    return;
  }
  holdFollowSpace(box);
  stickBottom(box);
  recordFollowAnchor(box);
  if (scroll.settleTick) return;                   // 已经有补偿在跑, 别叠加
  let n = 0, last = box.scrollHeight;
  const tick = () => {
    scroll.settleTick = 0;
    // 布局稳定(高度不再变)就收手 —— 一直空转的话 scroll.selfScroll 长期为真,
    // 用户主动往上翻会被当成程序自己滚的而忽略掉
    if (!scroll.stick || n++ > 10 || !box.isConnected || box.scrollHeight === last) return;
    holdFollowSpace(box);
    last = box.scrollHeight;
    stickBottom(box);
    recordFollowAnchor(box);
    scroll.settleTick = requestAnimationFrame(tick);
  };
  scroll.settleTick = requestAnimationFrame(tick);
}

addEventListener('resize', () => {
  for (const box of document.querySelectorAll('.msgs')) {
    if (!box._messageScroll) continue;
    lockStick(box);
    settle(box);
    setTimeout(() => { if (box.isConnected) settle(box); }, 160);
    setTimeout(() => { if (box.isConnected) settle(box); }, 400);
  }
});

/** 整份渲染。消息可能上万条, 分批交还主线程, 否则页面会卡住不动。 */
let renderSeq = 0;

function historyGapNode(info) {
  const gap = el('div', 'history-gap');
  const partial = cache.get(viewKey(info.uid, info.agent))?.partial;
  const batch = partial?.batch || 200;
  const allLabel = `载入全部${Number(info.omitted || 0).toLocaleString()}条`;
  const choices = historyPagesEnabled()
    ? [['forward', `↓ 载入${batch}条`], ['all', allLabel], ['backward', `↑ 载入${batch}条`]]
    : [['all', allLabel]];
  for (const [mode, label] of choices) {
    const button = el('button', `history-gap-button history-gap-${mode === 'all' ? 'load' : mode}`, label);
    button.type = 'button';
    button.dataset.mode = mode;
    button.dataset.label = label;
    button.title = mode === 'all' ? '载入中间所有未显示的消息'
      : `从中间未载入消息中，读取时间${mode === 'forward' ? '最早，紧接上方内容' : '最近，紧邻下方内容'}的最多 ${batch} 条`;
    button.onclick = () => historyPagesEnabled()
      ? loadHistoryPage(info.uid, info.agent, button, mode)
      : loadFullHistory(info.uid, info.agent, button);
    gap.appendChild(button);
  }
  const pending = historyPageRequests.get(viewKey(info.uid, info.agent));
  if (pending?.mode && currentHistoryPage(pending)) paintHistoryPageControls(gap, pending);
  return gap;
}

function paintHistoryPageControls(gap, request) {
  for (const button of gap.querySelectorAll('.history-gap-button')) {
    const active = button.dataset.mode === request.mode;
    button.disabled = !active || !request.chain;
    if (active) button.textContent = request.chain
      ? `${request.seeking ? '正在定位匹配' : '正在加载历史'}… ${(request.loaded || 0).toLocaleString()} / ${request.target.toLocaleString()} 条 · 点击中止`
      : '正在读取这一页…';
  }
}

function historyPagesEnabled() {
  return SessionDockCapabilities.config.history_pages === true;
}

const historyPageRequests = new Map();
// “载入全部”连续翻页直到缺口填满；向下/向上按钮只取一批。
// 按钮显示进度，再点一次中止。用 let 是为了浏览器 E2E
// 能关掉连续翻页，逐页检验竞争。
let HISTORY_PAGE_CHAIN = true;

function currentHistoryPage(request) {
  return currentHistoryPageEntry(request)
    && (request.basePartial ? request.entry.partial === request.basePartial
      : request.entry.partial?.cursor === request.cursor);
}

function sdkHistoryPageGeneration(uid, agent, button) {
  return typeof SdkView !== 'undefined' && SdkView.uid === uid
    && SdkView.agent === agent && SdkView.history?.contains(button)
    ? SdkView.generation : null;
}

function historyPageRoot(request) {
  return request.sdkGeneration != null ? SdkView.history : $('#msgs');
}

function historyPageBox(request) {
  return request.sdkGeneration != null ? SdkView.box : $('#msgs');
}

function validateHistoryPage(data, partial, cursor, backward = false) {
  const page = data?.page;
  const integer = value => Number.isSafeInteger(value) && value >= 0;
  const token = value => typeof value === 'string' && /^[0-9a-f]{32}$/.test(value);
  if (!Array.isArray(data?.messages) || !page || !token(cursor) || page.cursor !== cursor
      || !data.messages.every(message => message && typeof message === 'object' && !Array.isArray(message)
        && typeof message.role === 'string' && typeof message.text === 'string'
        && (message.media == null || (Array.isArray(message.media)
          && message.media.every(item => item && typeof item === 'object' && !Array.isArray(item)))))
      || !integer(partial.head) || !integer(partial.omitted)
      || !['start', 'end', 'stop', 'remaining'].every(key => integer(page[key]))
      || page.stop !== partial.head + partial.omitted
      || (backward ? page.end !== page.stop || page.start < partial.head : page.start !== partial.head)
      || page.end < page.start || page.end > page.stop
      || page.end - page.start !== data.messages.length || !data.messages.length
      || page.remaining !== partial.omitted - data.messages.length
      || (page.remaining === 0 ? page.next !== null : !token(page.next) || page.next === cursor)) {
    throw new Error('历史分页响应与当前缺口不匹配；请重新载入当前历史。');
  }
  return page;
}

async function readStreamedPageResponse(response, maxBytes = Infinity) {
  if (!response.ok) {
    const detail = await response.json().catch(() => null);
    throw Object.assign(new Error(detail?.error || `HTTP ${response.status}`), {status: response.status});
  }
  const reader = response.body.getReader(), chunks = [];
  let bytes = 0;
  try {
    for (;;) {
      const {done, value} = await reader.read();
      if (done) break;
      bytes += value.length;
      if (bytes > maxBytes) throw new Error('图片分页响应超过浏览器读取预算。');
      chunks.push(value);
    }
  } catch (error) { await reader.cancel().catch(() => {}); throw error; }
  const buffer = new Uint8Array(bytes);
  let offset = 0;
  for (const chunk of chunks) { buffer.set(chunk, offset); offset += chunk.length; }
  const data = JSON.parse(new TextDecoder().decode(buffer));
  rememberPresentation(data.messages, data.presentation);
  return {data, bytes};
}

async function fetchHistoryPage(uid, agent, cursor, signal, partial, mode = 'all') {
  const query = new URLSearchParams({cursor});
  if (mode !== 'all') {
    query.set('direction', mode);
    query.set('limit', partial?.batch || 200);
  }
  if (agent) query.set('agent', agent);
  if (partial?.resume) {
    query.set('resume', JSON.stringify(partial.resume));
    query.set('next', partial.head);
  }
  const url = `api/messages/${encodeURIComponent(uid)}/page`;
  const traceId = requestId();
  browserAuditEvent('http.request.started', {url, method: 'GET', agent: agent || '',
    page_start: partial?.head, page_remaining: partial?.omitted, resumable: !!partial?.resume}, {uid, traceId});
  let response;
  try {
    response = await fetch(appUrl(`${url}?${query}`), {signal, cache: 'no-store',
      headers: {'X-SessionDock-Trace': traceId, 'X-SessionDock-Page': AUDIT_PAGE_ID,
        'X-SessionDock-Build': BUILD_ID}});
  } catch (error) {
    browserAuditEvent('http.request.failed', {url, error: String(error?.name || error)},
      {uid, traceId, severity: 'warning'});
    throw error;
  }
  browserAuditEvent('http.response.received', {url, status: response.status, ok: response.ok},
    {uid, traceId, severity: response.ok ? 'info' : 'warning'});
  return readStreamedPageResponse(response);
}

function historyPageFailure(request, button, error) {
  if (!currentHistoryPage(request) || !button?.isConnected) return;
  const gap = button.parentElement;
  gap.classList.add('history-gap-failed');
  gap.querySelector('.history-page-error')?.remove();
  gap.querySelector('.history-gap-reload')?.remove();
  const notice = el('div', 'history-page-error');
  notice.setAttribute('role', 'alert');
  notice.textContent = `未改变当前历史快照。${error.message || '历史分页读取失败。'}`;
  gap.appendChild(notice);
  button.disabled = false;
  button.textContent = '重试加载这一页';
  const reload = el('button', 'history-gap-reload', '重新载入当前历史');
  reload.type = 'button';
  reload.onclick = () => reloadHistoryWindow(request.uid, request.agent, reload);
  gap.appendChild(reload);
}

function restoreHistoryPageScroll(top, scrollTop, entry, request) {
  const box = historyPageBox(request);
  if (!box) return;
  const scroll = messageScrollState(box);
  const restore = () => {
    if (!currentHistoryPageEntry(request) || box !== historyPageBox(request)) return;
    scroll.stick = false; scroll.selfScroll = true;
    const gap = box.querySelector('.history-gap');
    box.scrollTop = gap ? box.scrollTop + gap.getBoundingClientRect().top - top : scrollTop;
    scroll.lastTop = box.scrollTop;
    requestAnimationFrame(() => { scroll.selfScroll = false; });
  };
  restore();
  requestAnimationFrame(() => { restore(); requestAnimationFrame(restore); });
}

async function loadHistoryPage(uid, agent, button, mode = 'all', seek = null) {
  agent = agent || null;
  const key = viewKey(uid, agent), entry = cache.get(key);
  if (!historyPagesEnabled() || !entry?.partial) return;
  const previous = historyPageRequests.get(key);
  if (previous && currentHistoryPage(previous)) {
    // 连续翻页进行中再点一次 = 中止；已取到的页保留。
    if (previous.chain && previous.ac) { previous.aborted = true; previous.ac.abort(); }
    return;
  }
  if (previous) { previous.ac?.abort(); historyPageRequests.delete(key); }
  const request = {key, uid, agent, entry, cursor: entry.partial.cursor, viewRequest: inflight,
    sdkGeneration: sdkHistoryPageGeneration(uid, agent, button), mode,
    chain: mode === 'all' && (!!seek || HISTORY_PAGE_CHAIN), aborted: false, seeking: !!seek,
    basePartial: entry.partial, target: Number(entry.partial.omitted || 0), loaded: 0};
  if (!currentHistoryPage(request)) return;
  const ac = new AbortController();
  const signal = seek ? AbortSignal.any([ac.signal, seek.signal]) : ac.signal;
  request.ac = ac;
  let timer = setTimeout(() => ac.abort(), SYNC_STALL_MS);
  historyPageRequests.set(key, request);
  const gap = button.parentElement, box = historyPageBox(request);
  const top = gap.getBoundingClientRect().top, scrollTop = box?.scrollTop || 0;
  // 连续翻页时按钮保持可点（用于中止），并显示进度。
  paintHistoryPageControls(gap, request);
  const pages = [];
  let partial = request.basePartial, pageBytes = 0, changed = false, failure = null;
  try {
    for (;;) {
      if (!/^[0-9a-f]{32}$/.test(request.cursor || '')) throw new Error('历史分页凭据缺失，请重新载入当前历史。');
      const {data, bytes} = await fetchHistoryPage(uid, agent, request.cursor, signal, partial, mode);
      if (!currentHistoryPage(request)) return;
      const backward = mode === 'backward';
      const page = validateHistoryPage(data, partial, request.cursor, backward);
      pages.push(data.messages);
      pageBytes += bytes;
      const at = partial.head;
      partial = page.remaining ? {...partial,
        head: backward ? at : page.end,
        tail: partial.tail + (backward ? data.messages.length : 0),
        omitted: page.remaining, cursor: page.next,
        resume: partial.resume ? {...partial.resume, stop: backward ? page.start : page.stop} : undefined} : null;
      request.loaded += data.messages.length;
      request.cursor = partial?.cursor || null;
      if (!request.chain || !partial || (seek && await seek.until(data.messages))) break;
      if (seek && !seek.current()) break;
      const currentGap = historyPageRoot(request)?.querySelector('.history-gap');
      if (currentGap) paintHistoryPageControls(currentGap, request);
      clearTimeout(timer);
      timer = setTimeout(() => ac.abort(), SYNC_STALL_MS);
    }
  } catch (error) {
    // 用户中止连续翻页：已取到的页保留，按钮回到剩余数；其余失败照常提示。
    if (!(error?.name === 'AbortError' && (request.aborted || seek?.signal.aborted))) failure = error;
  } finally {
    clearTimeout(timer);
    // Publish accepted pages together. Live appends can continue to update
    // the original tail and checkpoints while the gap is being filled.
    if (pages.length && (!seek || seek.current()) && cache.get(key) === entry && entry.partial === request.basePartial) {
      const at = request.basePartial.head;
      const merged = entry.msgs.slice(0, at);
      for (const page of pages) for (const message of page) merged.push(message);
      for (let i = at; i < entry.msgs.length; i++) merged.push(entry.msgs[i]);
      entry.msgs = merged;
      entry.partial = partial;
      entry.bytes = (entry.bytes || 0) + pageBytes;
      markInterruptedTurn(entry.msgs, entry.activity);
      changed = true;
    }
    const currentGap = currentHistoryPageEntry(request) ? historyPageRoot(request)?.querySelector('.history-gap') : null;
    for (const control of currentGap?.querySelectorAll('.history-gap-button') || []) {
      control.disabled = false;
      control.textContent = control.dataset.label;
    }
    if (historyPageRequests.get(key) === request) historyPageRequests.delete(key);
  }
  if (changed && currentHistoryPageEntry(request)) {
    trimCache();
    await renderSession(entry.meta, entry.msgs, entry.activity, {startWatch: false, historyPageEntry: entry});
    if (currentHistoryPageEntry(request)) {
      if (request.sdkGeneration != null) SdkView.useHistory(entry, true);
      if (!seek?.current() || request.aborted || failure) restoreHistoryPageScroll(top, scrollTop, entry, request);
      if (failure) historyPageFailure(request, historyPageRoot(request)?.querySelector(`[data-mode="${mode}"]`), failure);
    }
  } else if (failure) historyPageFailure(request,
    historyPageRoot(request)?.querySelector(`[data-mode="${mode}"]`) || button, failure);
  return !request.aborted && !failure;
}

/** 页已取到、只等渲染：视图与缓存条目仍是发起时的那份即可（游标已推进）。 */
function currentHistoryPageEntry(request) {
  return S.sel === request.uid && S.agent === request.agent
    && inflight === request.viewRequest && cache.get(request.key) === request.entry
    && (request.sdkGeneration == null || (SdkView.current(request.sdkGeneration)
      && SdkView.uid === request.uid && SdkView.agent === request.agent));
}

async function reloadHistoryWindow(uid, agent, button) {
  agent = agent || null;
  const key = viewKey(uid, agent), entry = cache.get(key), viewRequest = inflight;
  if (!historyPagesEnabled() || !entry?.partial || S.sel !== uid || S.agent !== agent || historyPageRequests.has(key)) return;
  const request = {key, uid, agent, entry, cursor: entry?.partial?.cursor, viewRequest,
    sdkGeneration: sdkHistoryPageGeneration(uid, agent, button)};
  // Unlike a gap page, a window reset replaces the complete cached snapshot.
  // An SSE update accepted after this request started must never be rolled back.
  const observed = {msgs: entry.msgs, version: entry.version, end: entry.end, anchor: entry.anchor,
    activity: entry.activity, meta: entry.meta, prompt: entry.prompt};
  const ac = new AbortController(), timer = setTimeout(() => ac.abort(), SYNC_STALL_MS);
  request.ac = ac;
  historyPageRequests.set(key, request);
  button.disabled = true;
  try {
    const {data, bytes} = await fetchMessages(uid, {agent, windowed: true, signal: ac.signal});
    if (!currentHistoryPage(request)) return;
    if (entry.msgs !== observed.msgs || entry.version !== observed.version
        || entry.end !== observed.end || entry.anchor !== observed.anchor
        || entry.activity !== observed.activity || entry.meta !== observed.meta || entry.prompt !== observed.prompt) {
      throw new Error('实时历史已更新；已保留新内容，请再次重新载入当前历史。');
    }
    if (!data?.reset || !data.meta || !data.version || !Array.isArray(data.messages)) throw new Error('服务端没有返回有效的当前历史窗口。');
    await applyDiff(uid, data, bytes, agent);
  } catch (error) { historyPageFailure(request, historyPageRoot(request)?.querySelector('.history-gap-load'), error); }
  finally {
    clearTimeout(timer);
    button.disabled = false;
    if (historyPageRequests.get(key) === request) historyPageRequests.delete(key);
  }
}

async function loadFullHistory(uid, agent, button) {
  const key = viewKey(uid, agent);
  const old = cache.get(key);
  if (!old?.partial) return;
  inflight?.abort();
  const ac = inflight = new AbortController();
  closeWatch();
  button.disabled = true;
  button.textContent = '正在载入完整历史…';
  progress(0, 0, '下载完整历史');
  try {
    const {data, bytes} = await fetchMessages(uid, {
      agent, signal: ac.signal,
      onProgress: (a, b, detail) => progress(a, b, '下载完整历史', detail),
    });
    cacheMessages(key, data, bytes, null);
    S.cursors.set(key, {end: data.end, head: data.version.head, anchor: data.anchor});
    if (S.sel === uid && S.agent === agent) {
      await renderSession(data.meta, data.messages, data.activity, {showProgress: true});
      if (SdkView.uid === uid && SdkView.agent === agent)
        SdkView.useHistory(cache.get(key), true);
    }
  } catch (e) {
    if (e.name !== 'AbortError') {
      button.disabled = false;
      button.textContent = '载入失败，点击重试';
    }
  } finally {
    progressDone();
    const current = cache.get(key);
    if (S.sel === uid && S.agent === agent && current?.partial && !_es) {
      watchSession(uid, agent);
    }
  }
}

// Ordinary navigation and background updates use the conversation's own loading
// state. Global progress is reserved for an explicit full-history request.
async function renderSession(meta, msgs, activity = null, { startWatch = true, historyPageEntry = null, showProgress = false, preview = false, sdkPreview = false } = {}) {
  const seq = ++renderSeq;
  const uid = meta.uid;
  const agent = meta.agent_id || null;
  if (S.sel !== uid || S.agent !== agent) return;
  const renderedLength = msgs.length;
  const d = $('#detail');
  disposeMessageObservers($('#msgs'));
  d.replaceChildren();
  const entry = cache.get(viewKey(uid, agent));
  d.appendChild(head(meta, entryTotal(entry || {msgs})));
  syncSessionNotices();
  layoutSessionHead();
  renderTimelinePinNotice(meta);
  const box = el('div', 'msgs');
  box.id = 'msgs';
  box._followLive = () => cache.get(viewKey(uid, agent))?.activity?.state === 'working';
  d.appendChild(box);
  auditDetailRendered('render', {messages: msgs.length, seq});
  S.cur = -1;

  // SDK owns the visible history. Building a second, hidden conversation tree
  // on every selection doubles parsing/layout and is immediately discarded.
  if (sdkPreview || (!preview && (SessionContentView.kind === 'sdk'
      || (!SessionContentView.kind && SdkView.defaultFor(uid, agent))))) {
    box._sdkDeferred = {uid, agent};
    SessionContentView.open('sdk', uid, agent, {discovering: preview});
    if (entry) SdkView.useHistory(entry);
    progressDone();
    if (!preview) {
      renderMigrationReadFailure(uid, agent);
      if (startWatch) watchSession(uid, agent);
      scheduleBrowserSnapshot('rendered');
    }
    return;
  }

  // 关键: 建在游离的 fragment 里, 最后一次性挂上。
  // 若逐批插入已在文档中的容器, 每批都会触发一次全量 layout, 上万条时是 O(n²) —— 实测 0.2s 变 14s。
  // 批间让出主线程用 setTimeout 而不是 rAF: rAF 会等一次绘制, 又把 layout 成本引回来。
  const partial = entry?.partial;
  const split = partial ? Math.min(+partial.head || 0, msgs.length) : 0;
  const openTail = activity?.state === 'working';
  const tailComplete = (activity && !['working', 'waiting'].includes(activity.state))
    || (!activity && !S.live.has(uid));
  const plan = partial
    ? [...planTurns(msgs.slice(0, split), {tailComplete: false, foldTail: true}),
       {gap: {uid, agent, omitted: partial.omitted}},
       ...planTurns(msgs.slice(split), {openTail, tailComplete})]
    : planTurns(msgs, {openTail, tailComplete});
  const frag = document.createDocumentFragment();
  for (let i = 0; i < plan.length; i += RENDER_BATCH) {
    buildPlan(frag, plan.slice(i, i + RENDER_BATCH), null);
    if (i + RENDER_BATCH < plan.length) {
      if (showProgress) progress(i + RENDER_BATCH, plan.length, '渲染');
      await new Promise(r => setTimeout(r, 0));
      if (seq !== renderSeq || S.sel !== uid || S.agent !== agent) return;
    }
  }
  if (historyPageEntry) {
    // SSE continues while batched rendering yields. Its cache updates are
    // authoritative; discard any transient DOM append and add the new suffix
    // once, after publishing this page's captured prefix/tail fragment.
    box.replaceChildren(frag);
    const latest = cache.get(viewKey(uid, agent));
    if (latest === historyPageEntry) {
      if (latest.msgs !== msgs || latest.msgs.length !== renderedLength) {
        appendMessages(box, latest.msgs.slice(renderedLength), null,
          {openTail: latest.activity?.state === 'working'});
      }
      // Activity-only packets can mark the last assistant interrupted in-place;
      // neither array identity nor an appended suffix reveals that transition.
      if (activity !== latest.activity) {
        const tail = lastRenderedTurnStart(box);
        if (tail) tail._turnSealed = false;
      }
      activity = latest.activity;
      if (activity?.state !== 'working') sealTurnTail(box, latest, {defer: false});
    }
  } else box.appendChild(frag);
  scheduleSyntax();            // Resume jobs held while this fragment was detached.
  renderConversationTail(activity, uid);
  stickBottom(box, true);                // 默认停在最新的一条
  watchBottom(box);
  progressDone();

  markMatches(box);
  updateMatchNav({jump: !searchResultJump || searchResultJump.signal.aborted});
  if (!preview && typeof renderComposer === 'function') {
    if (S.agent) $('#composer').classList.add('hidden');
    else renderComposer();
  }
  if (!preview && seq === renderSeq && S.sel === uid && S.agent === agent) {
    renderMigrationReadFailure(uid, agent);
    if (startWatch) watchSession(meta.uid, agent); // 之后的更新由服务端推过来
    if (!SessionContentView.kind && SdkView.defaultFor(uid, agent)) SessionContentView.open('sdk', uid, agent);
    if (!SessionContentView.kind && typeof restoreTermPane === 'function') restoreTermPane(uid, agent);
    scheduleBrowserSnapshot('rendered');
  }
}

/** Dropdown keyboard model shared by the session and header ⋯ menus:
 *  ArrowDown/ArrowUp on the trigger opens the menu and focuses its first/last
 *  item; inside the menu the arrows, Home and End rove among `items()`. */
function bindMenuKeyboard(button, menu, items, open) {
  button.onkeydown = event => {
    if (!['ArrowDown', 'ArrowUp'].includes(event.key)) return;
    event.preventDefault();
    open();
    const rows = items();
    (event.key === 'ArrowUp' ? rows.at(-1) : rows[0])?.focus();
  };
  menu.onkeydown = event => {
    if (event.target.type === 'search' || event.isComposing) return;
    const rows = items(), index = rows.indexOf(document.activeElement);
    const next = {ArrowDown: (index + 1) % rows.length,
      ArrowUp: (index - 1 + rows.length) % rows.length, Home: 0, End: rows.length - 1}[event.key];
    if (next === undefined) return;
    event.preventDefault();
    rows[next]?.focus();
  };
}

function labelSessionAction(button) {
  if (!button?.classList.contains('session-menu-action')) return;
  let label = button.querySelector('span');
  if (!label) button.appendChild(label = el('span'));
  label.textContent = button.ariaLabel;
}

function sessionActionsMarkup(actions, metadata = '') {
  return `<div class="session-actions">
    <button class="iconbtn" id="a-more" type="button" title="更多会话操作"
      aria-label="更多会话操作" aria-haspopup="menu" aria-expanded="false"
      aria-controls="session-actions-menu"><span aria-hidden="true">⋯</span></button>
    <div id="session-actions-menu" class="session-actions-menu" hidden>
      <div role="menu" aria-label="会话操作">${actions}</div>${metadata}
    </div>
  </div>`;
}

function setMenuExpanded(button, menu, open, restoreFocus = false) {
  if (menu) menu.hidden = !open;
  button?.setAttribute('aria-expanded', String(!!open));
  if (!open && restoreFocus) button?.focus();
}

function closeSessionActions(restoreFocus = false) {
  const menu = $('#session-actions-menu');
  if (!menu || menu.hidden) return;
  const button = $('#a-more');
  setMenuExpanded(button, menu, false);
  // Apply any folding deferred while the user was interacting with the menu.
  layoutSessionHead(menu.closest('.dhead'));
  if (restoreFocus) button?.focus();
}

function bindSessionActions(heading) {
  syncSessionNotices();
  const button = heading.querySelector('#a-more');
  const menu = heading.querySelector('#session-actions-menu');
  if (!button || !menu) return;
  menu.querySelectorAll('button').forEach(item => {
    item.setAttribute('role', 'menuitem');
    labelSessionAction(item);
  });
  // 记住菜单里的原始顺序，layoutSessionHead 在各级排版之间搬动后还能按它归位
  [...menu.querySelector('[role="menu"]').children].forEach((node, i) => { node.dataset.order = i; });
  [...menu.querySelector('.dmeta')?.children || []].forEach((item, i) => { item.dataset.order = i; });
  const items = () => [...menu.querySelectorAll('button:not(:disabled):not([hidden])')];
  const open = () => {
    setMenuExpanded(button, menu, true);
    setMenuExpanded(heading.querySelector('#a-view-switch'), heading.querySelector('#session-view-menu'), false);
    closeForkChainMenu();
    placeDropdown(menu, button);
  };
  button.onclick = () => menu.hidden ? open() : closeSessionActions();
  bindMenuKeyboard(button, menu, items, open);
  menu.onclick = event => {
    if (event.target.closest('button')) closeSessionActions(true);
  };
  button.parentElement.addEventListener('focusout', event => {
    // 在菜单的元信息上按下鼠标选字时焦点落到 body（relatedTarget 为空），不算离开菜单；
    // 点到菜单外面由 document 的 click 兜底关闭
    if (event.relatedTarget && !button.parentElement?.contains(event.relatedTarget)) closeSessionActions();
  });
  layoutSessionHead(heading);
}

// 会话头任何宽度都只占一行，且不因折叠留白。一行上的重要程度：标题 → 操作按钮（按菜单顺序：
// 星标、折叠过程、搜索、启动/停止与冻结/恢复及接续、迁移会话树、报告、删除）→ 元信息（消息数、大小、起止时间、机器、目录、来源、
// 模型、会话号、分支）。宽屏/中屏长标题让到标题行的 40%（不少于 8em）为止，窄屏标题不让位；
// 标题之后先按顺序平铺操作，全放下了再把元信息按顺序跟在标题后面（.dbrief）；从放不下的那一项起
// 后面的全部收进 ⋯ 菜单（放不下某个按钮时元信息也不放，免得次要的露着、重要的反而折了）；
// 菜单空了 ⋯ 不显示。
// 消息数会随新消息变宽，留一点余量免得刚好放下的一项被裁掉
const HEAD_BRIEF_SLACK = 24;
// Keep the original controls as the single action/capability authority. The
// session toolbar gets lightweight entries that invoke those same controls.
function syncSessionGlobalActions(heading, list) {
  if (heading && !heading.isConnected) return;
  const dock = !!list && (document.body.classList.contains('side-collapsed')
    || (MOBILE.matches && document.body.classList.contains('mobile-detail')));
  let changed = false;
  for (const [index, id] of ['new-session', 'settings', 'page-reload', 'transfer-tasks'].entries()) {
    const source = document.getElementById(id);
    if (!source) continue;
    const enabled = dock && !source.hidden && !source.classList.contains('hidden');
    const proxyId = 'a-global-' + id;
    let proxy = heading?.querySelector('#' + proxyId);
    if (!enabled) proxy?.remove();
    else {
      if (!proxy) {
        proxy = el('button', 'session-menu-action');
        proxy.id = proxyId;
        proxy.type = 'button';
        proxy.dataset.order = index - 4;
        proxy.setAttribute('role', 'menuitem');
        proxy.appendChild(source.querySelector('svg').cloneNode(true));
        proxy.onclick = () => source.click();
        list.appendChild(proxy);
      }
      proxy.title = proxy.ariaLabel = source.ariaLabel || source.title;
      proxy.disabled = source.disabled;
      proxy.toggleAttribute('data-menu-only', source.hasAttribute('data-menu-only'));
      labelSessionAction(proxy);
    }
    if (source.hasAttribute('data-session-docked') !== enabled) {
      source.toggleAttribute('data-session-docked', enabled);
      changed = true;
    }
  }
  if (changed) {
    // Restore header order before measuring it again, including controls that
    // had been folded into its menu before the sidebar was hidden.
    closeHeaderMenu();
    for (const id of HEADER_ACTIONS) {
      const button = document.getElementById(id);
      button.querySelector(':scope > .menu-label')?.remove();
      button.removeAttribute('role');
      $('#header-more').before(button);
    }
    $('#header-more').hidden = !$('#header-menu').children.length;
    layoutHeader();
  }
}

function layoutSessionHead(heading = $('#detail .dhead')) {
  SdkUI.syncTitleRename(heading);
  const wrap = heading?.querySelector('.session-actions');
  const menu = heading?.querySelector('#session-actions-menu');
  const list = menu?.querySelector('[role="menu"]');
  syncSessionGlobalActions(heading, list);
  if (!wrap || !menu || !list) return;
  // Background capability/task refreshes can request layout even when no
  // geometry changed. Keep an open menu and its focused/selected contents in
  // place; moving its children would also discard focus and text selection.
  // Explicit dismissal (including resize) applies the latest layout on close.
  if (!menu.hidden) return;
  const actions = wrap.parentElement;
  const tier = layoutTier();
  const menuButtons = node => node.matches('button') ? [node] : [...node.querySelectorAll('button')];
  // 先把平铺出去的操作和元信息都收回菜单（保持原始顺序），量过宽度再按顺序往外放
  for (const node of actions.querySelectorAll(':scope > [data-from-menu]')) {
    delete node.dataset.fromMenu;
    for (const item of menuButtons(node)) {
      item.setAttribute('role', 'menuitem');
      labelSessionAction(item);
    }
    list.appendChild(node);
  }
  list.replaceChildren(...[...list.children].sort((a, b) => a.dataset.order - b.dataset.order));
  const more = wrap.querySelector('#a-more');
  if (more) more.hidden = false;   // 量宽度时按 ⋯ 在场算，免得它的显隐反过来改变放得下的项数
  const meta = menu.querySelector('.dmeta');
  let brief = heading.querySelector('.dbrief');
  if (meta && !brief) {
    brief = el('div', 'dbrief');
    actions.before(brief);
  }
  const items = meta ? [...meta.children, ...brief.children]
    .sort((a, b) => a.dataset.order - b.dataset.order) : [];
  for (const item of items) meta.appendChild(item);
  if (brief) brief.hidden = true;
  let keep = 0;
  if (heading.isConnected) {
    const title = heading.querySelector('.dtitle');
    const h2 = title.querySelector('h2');
    const gap = parseFloat(getComputedStyle(title).columnGap) || 0;
    // 宽屏/中屏长标题最多占标题行的 40%（不少于 8em），其余让给操作和元信息；短标题只占自己的宽度。
    // 窄屏标题优先，操作和元信息只填标题右边剩下的空白
    const titleMax = tier === 'narrow' ? Infinity
      : Math.max(8 * parseFloat(getComputedStyle(h2).fontSize), title.clientWidth * 0.4);
    const titleWidth = Math.min(h2.getBoundingClientRect().width, titleMax);
    const room = actions.getBoundingClientRect().left - h2.getBoundingClientRect().left
      - titleWidth - gap * 2 - HEAD_BRIEF_SLACK;
    let used = 0;
    // 操作按钮先放：按菜单顺序逐个平铺，到放不下的那一个为止，它和后面的都留在菜单里
    const actionsGap = parseFloat(getComputedStyle(actions).columnGap) || 0;
    // Measure the candidates together. Inserting and measuring each button
    // separately forces one document layout per action on every refresh.
    // Deletion scope must stay readable; keep menu-only actions in the menu.
    const candidates = [...list.children].filter(node => !node.hasAttribute('data-menu-only'));
    for (const node of candidates) {
      node.dataset.fromMenu = '1';
      actions.insertBefore(node, wrap);
    }
    const widths = candidates.map(node => node.getBoundingClientRect().width + actionsGap);
    let shown = 0;
    for (const width of widths) {
      if (used + width > room) break;
      used += width;
      shown++;
    }
    const overflow = candidates.slice(shown);
    for (const node of overflow) delete node.dataset.fromMenu;
    if (overflow.length) list.replaceChildren(...[...list.children, ...overflow]
      .sort((a, b) => a.dataset.order - b.dataset.order));
    for (const node of candidates.slice(0, shown)) {
      for (const item of menuButtons(node)) item.removeAttribute('role');
    }
    // 操作全放下了，元信息再按固定顺序往标题后放，放不下的留在菜单里
    if (brief && !list.querySelector(':scope > :not([data-menu-only])')) {
      brief.hidden = false;
      for (const item of items) brief.appendChild(item);
      const briefGap = parseFloat(getComputedStyle(brief).columnGap) || 0;
      for (const item of items) {
        const width = item.getBoundingClientRect().width + (keep ? briefGap : 0);
        if (used + width > room) break;
        used += width;
        keep++;
      }
      for (const item of items.slice(keep)) meta.appendChild(item);
    }
  }
  if (brief) brief.hidden = !keep;
  heading.classList.toggle('head-flat', !list.children.length);
  if (more) {
    const menuEmpty = !list.children.length;
    more.title = more.ariaLabel = menuEmpty ? '会话信息' : '更多会话操作';
    more.hidden = menuEmpty && !meta?.children.length;
  }
  for (const [menuId, anchorId] of [['session-view-menu', 'a-view-switch'], ['fork-chain-menu', 'a-fork-chain'], ['session-actions-menu', 'a-more']]) {
    const dropdown = heading.querySelector('#' + menuId), anchor = heading.querySelector('#' + anchorId);
    if (dropdown && !dropdown.hidden && anchor) placeDropdown(dropdown, anchor);
  }
  auditHeaderLayout(heading, tier, actions);
}

// 排版结果按签名去重记 header.layout：档位、平铺了哪些操作、标题后放了几项元信息、
// 标题行有没有横向溢出（溢出就意味着右侧按钮会被 #right 裁掉）。
let headerLayoutSignature = '';
function auditHeaderLayout(heading, tier, actions) {
  if (!heading.isConnected) return;   // head() 构建时先量一次，挂上之后才是真实排版
  try {
    const title = heading.querySelector('.dtitle');
    const brief = heading.querySelector('.dbrief');
    const data = {
      tier,
      inline: [...actions.querySelectorAll('button')].filter(b => !b.hidden && b.offsetWidth)
        .map(b => b.id || (b.dataset.reportBug !== undefined ? 'report-bug' : b.className.split(' ')[0])),
      brief: brief && !brief.hidden ? brief.children.length : 0,
      menu_meta: heading.querySelector('#session-actions-menu .dmeta')?.children.length ?? null,
      title_overflow: title ? title.scrollWidth - title.clientWidth : null,
      width: title?.clientWidth ?? null, head_height: heading.offsetHeight,
    };
    const signature = JSON.stringify(data);
    if (signature === headerLayoutSignature) return;
    headerLayoutSignature = signature;
    browserAuditEvent('header.layout', data);
  } catch { /* 审计不能影响排版 */ }
}

document.addEventListener('click', event => {
  if (!event.target.closest('.session-actions')) closeSessionActions();
}, true);
document.addEventListener('keydown', event => {
  if (event.key === 'Escape' && $('#session-actions-menu')?.hidden === false) {
    event.preventDefault();
    event.stopImmediatePropagation();
    closeSessionActions(true);
  }
}, true);
addEventListener('resize', () => closeSessionActions());
for (const media of [MOBILE, MEDIUM]) media.addEventListener('change', () => layoutSessionHead());
// 拖分割线、开合左栏、改窗口都会改变详情区宽度，元信息随之在标题后和 ⋯ 之间进出
{
  let detailWidth = -1;
  new ResizeObserver(entries => {
    const width = entries.at(-1)?.contentRect.width ?? -1;
    if (width === detailWidth) return;
    detailWidth = width;
    layoutSessionHead();
  }).observe($('#detail'));
  new MutationObserver(() => layoutSessionHead()).observe($('#detail'), {childList: true});
  document.fonts?.ready.then(() => layoutSessionHead());   // 字体换过之后文字宽度会变
}

function toolbarOptionRow(kind, value, button) {
  const row = el('div', 'toolbar-option');
  const pin = el('label', 'toolbar-pin'), input = document.createElement('input');
  input.type = 'checkbox';
  input.checked = toolbarPins[kind].has(value);
  input.setAttribute('aria-label', `在工具栏显示${button.ariaLabel || button.title}`);
  pin.title = input.ariaLabel;
  pin.appendChild(input);
  row.append(pin, button);
  $(`#toolbar-${kind}-menu`).appendChild(row);
  input.onchange = () => {
    input.checked ? toolbarPins[kind].add(value) : toolbarPins[kind].delete(value);
    store.set(`toolbarPins.${kind}`, [...toolbarPins[kind]]);
    renderView();
    renderChips();
  };
  return row;
}
function closeToolbarMenus(restoreFocus = false) {
  for (const trigger of document.querySelectorAll('#header-menu [data-toolbar-menu]')) {
    const menu = document.getElementById(trigger.getAttribute('aria-controls'));
    if (restoreFocus && !menu.hidden) trigger.focus();
    setMenuExpanded(trigger, menu, false);
  }
}
function openToolbarMenu(trigger) {
  closeDirectoryFilter();
  closeToolbarMenus();
  const menu = document.getElementById(trigger.getAttribute('aria-controls'));
  setMenuExpanded(trigger, menu, true);
  positionToolbarMenu(trigger);
}
function positionToolbarMenu(trigger) {
  const menu = document.getElementById(trigger.getAttribute('aria-controls'));
  placeSubmenu(menu, trigger);
}

function bindDirectoryFilter() {
  const button = $('#directory-filter'), menu = $('#directory-filter-menu');
  const list = $('#directory-filter-list'), all = $('#directory-filter-all'), none = $('#directory-filter-none');
  const query = $('#directory-filter-query'), empty = $('#directory-filter-empty');
  let paths = [], optionRows = [];
  const filterRows = () => {
    const term = query.value.trim().toLowerCase();
    let matches = 0;
    for (let i = 0; i < optionRows.length; i++) {
      const entry = optionRows[i];
      const nextHidden = term ? !entry.lowerText.includes(term) : false;
      if (entry.row.hidden !== nextHidden) entry.row.hidden = nextHidden;
      if (!nextHidden) matches++;
    }
    empty.hidden = matches > 0;
    if (!empty.hidden) empty.textContent = optionRows.length ? '没有匹配的目录' : '暂无会话目录';
    list.scrollTop = 0;
  };
  const updateButton = () => {
    button.classList.toggle('on', S.directories !== null);
    button.setAttribute('aria-description', S.directories === null ? '显示所有文件夹'
      : S.directories.size ? `已选择 ${S.directories.size} 个文件夹` : '未选择文件夹');
  };
  const apply = directories => {
    const previous = S.directories;
    if (previous === null || previous.size > 1) {
      store.set('visibleDirectories.lastMultiple', previous === null ? null : [...previous]);
    }
    S.directories = directories;
    store.set('visibleDirectories', directories === null ? null : [...directories]);
    for (let i = 0; i < optionRows.length; i++) {
      const checkbox = optionRows[i].checkbox;
      const nextChecked = directories === null || directories.has(checkbox.value);
      if (checkbox.checked !== nextChecked) checkbox.checked = nextChecked;
    }
    updateButton();
    renderSide();
  };
  bindFilterShortcut(list, '.directory-filter-row', label => {
    if (menu.hidden) return false;
    const path = label.querySelector('input').value;
    if (S.directories?.size === 1 && S.directories.has(path)) {
      const saved = store.get('visibleDirectories.lastMultiple', undefined);
      if (saved === null) apply(null);
      else if (Array.isArray(saved)) {
        const directories = directoryFilterSelection(saved);
        if (directories.size > 1) apply(directories);
      }
    } else {
      apply(new Set([path]));
    }
    return true;
  });
  const items = () => {
    const controls = [query, all, none];
    for (let i = 0; i < optionRows.length; i++) {
      if (!optionRows[i].row.hidden) controls.push(optionRows[i].checkbox);
    }
    return controls;
  };
  const listPaths = () => {
    const latest = new Map();
    for (const session of sidebarSessions()) {
      const path = sessionDirectoryFilterKey(session);
      const time = parseIsoTime(session.updated);
      if (time > (latest.get(path) ?? -Infinity)) latest.set(path, time);
    }
    return [...latest.keys()].sort((a, b) => latest.get(b) - latest.get(a) || a.localeCompare(b));
  };
  const renderOptions = () => {
    const rows = document.createDocumentFragment();
    const nextRows = new Array(paths.length);
    for (let i = 0; i < paths.length; i++) {
      const path = paths[i];
      const display = path || '(未知)';
      const label = el('label', 'directory-filter-row');
      label.title = filterShortcutHint;
      const checkbox = document.createElement('input');
      checkbox.type = 'checkbox';
      checkbox.value = path;
      checkbox.checked = S.directories === null || S.directories.has(path);
      label.append(checkbox, el('span', '', display));
      rows.appendChild(label);
      nextRows[i] = {row: label, checkbox, lowerText: display.toLowerCase()};
    }
    optionRows = nextRows;
    list.replaceChildren(rows);
  };
  list.onchange = event => {
    const checkbox = event.target;
    const directories = new Set(S.directories ?? paths);
    if (checkbox.checked) directories.add(checkbox.value);
    else directories.delete(checkbox.value);
    apply(directories);
  };
  const open = focusTarget => {
    if (!menu.hidden) return;
    closeHeaderMenu();
    // The open menu keeps this snapshot even when list sync changes the sidebar.
    paths = measureBrowserWork('directory.catalog', listPaths, {sessions: S.sessions.length});
    query.value = '';
    optionRows = [];
    list.replaceChildren();
    empty.hidden = paths.length > 0;
    if (!empty.hidden) empty.textContent = '暂无会话目录';
    setMenuExpanded(button, menu, true);
    // Focus only needs the controls. Laying out the checkboxes as part of the
    // focus call would make opening synchronously lay out the entire list.
    if (focusTarget) measureBrowserWork('directory.focus', () => focusTarget.focus({preventScroll: true}));
    else list.scrollTop = 0;
    measureBrowserWork('directory.options', renderOptions, {directories: paths.length});
  };
  query.oninput = filterRows;
  all.onclick = () => apply(null);
  none.onclick = () => apply(new Set());
  button.onclick = event => {
    if (!menu.hidden) closeDirectoryFilter(true);
    else open(event.pointerType === 'touch' ? all : query);
  };
  bindMenuKeyboard(button, menu, items, open);
  menu.addEventListener('focusout', event => {
    if (event.relatedTarget && event.relatedTarget !== button && !menu.contains(event.relatedTarget)) {
      closeDirectoryFilter();
    }
  });
  updateButton();
}

function closeDirectoryFilter(restoreFocus = false) {
  const menu = $('#directory-filter-menu');
  if (!menu.hidden) setMenuExpanded($('#directory-filter'), menu, false, restoreFocus);
}

// 顶栏按空间逐级收，任何一级都不因折叠留白：
//   1. Agent / 组织方式 / 分层 的文字标签
//   2. 主机标题（.brand-name）
//   3. 机器 chip 缩成首字母（首字母相同则前两个字母），不显示会话数（仅中央站、机器筛选可见时）
//   4. 右侧按钮从末尾折进 ⋯
// 筛选条被挤压或整条顶栏横向溢出才进入下一级；放得下就按相反顺序展开。
const HEADER_ACTIONS = ['new-session', 'page-reload', 'transfer-tasks', 'session-cleanup', 'trash', 'report-bug', 'settings']
  .filter(id => !PROJECT_VIEW.cwd || id !== 'new-session');
const HEADER_FOLD_LABELS = 'header-fold-labels';
const HEADER_FOLD_BRAND = 'header-fold-brand';
const HEADER_FOLD_NODES = 'header-fold-nodes';
function closeHeaderMenu(restoreFocus = false) {
  closeDirectoryFilter();
  closeToolbarMenus();
  const menu = $('#header-menu');
  if (!menu || menu.hidden) return;
  const button = $('#header-more-btn');
  setMenuExpanded(button, menu, false);
  layoutHeader();
  if (restoreFocus) button?.focus();
}
function layoutHeader() {
  const header = $('header'), filters = header?.querySelector('.header-filters');
  const more = $('#header-more'), menu = $('#header-menu');
  if (!filters || !more || !menu || !menu.hidden) return;
  if (getComputedStyle(header).display === 'none') return;
  const squeezed = () => filters.scrollWidth > filters.clientWidth
    || header.scrollWidth > header.clientWidth;
  const picker = $('#node-picker');
  const canFoldNodes = !!(picker && !picker.hidden);
  const nextActionIn = (button, container) => HEADER_ACTIONS.slice(HEADER_ACTIONS.indexOf(button.id) + 1)
    .map(id => document.getElementById(id)).find(other => other.parentElement === container);
  const restoreButton = button => {
    button.querySelector(':scope > span.menu-label')?.remove();
    button.removeAttribute('role');
    button.removeAttribute('data-folded-menu-only');
    (nextActionIn(button, more.parentElement) || more).before(button);
  };
  const foldButton = button => {
    let label = button.querySelector(':scope > span.menu-label');
    if (!label) button.appendChild(label = el('span', 'menu-label'));
    label.textContent = button.ariaLabel || button.title;
    button.setAttribute('role', 'menuitem');
    button.toggleAttribute('data-folded-menu-only', button.hasAttribute('data-menu-only'));
    menu.insertBefore(button, nextActionIn(button, menu) || menu.querySelector('[data-toolbar-menu]'));
  };
  for (const button of menu.querySelectorAll(':scope > [data-folded-menu-only]:not([data-menu-only])')) {
    restoreButton(button);
  }
  const inlineButtons = () => HEADER_ACTIONS.map(id => document.getElementById(id))
    .filter(button => button && !button.hidden && !button.hasAttribute('data-session-docked') && button.parentElement !== menu);
  for (const button of inlineButtons()) {
    if (button.hasAttribute('data-menu-only')) foldButton(button);
  }
  more.hidden = !menu.children.length;
  if (MOBILE.matches && canFoldNodes) header.classList.add(HEADER_FOLD_NODES);
  if (squeezed()) {
    if (!header.classList.contains(HEADER_FOLD_LABELS)) {
      header.classList.add(HEADER_FOLD_LABELS);
      if (!squeezed()) return;
    }
    if (!header.classList.contains(HEADER_FOLD_BRAND)) {
      header.classList.add(HEADER_FOLD_BRAND);
      if (!squeezed()) return;
    }
    if (canFoldNodes && !header.classList.contains(HEADER_FOLD_NODES)) {
      header.classList.add(HEADER_FOLD_NODES);
      if (!squeezed()) return;
    }
    const buttons = inlineButtons();
    // ⋯ 常驻；从末尾移入动作，直到筛选条放得下。
    for (let i = buttons.length - 1; i >= 0 && squeezed(); i--) {
      more.hidden = false;
      foldButton(buttons[i]);
    }
    more.hidden = !menu.children.length;
    return;
  }
  // 没被挤压：按相反顺序展开。同步试探并立刻收回放不下的那一级，避免中间态闪一下。
  const foldedButtons = [...menu.querySelectorAll(':scope > button:not([data-menu-only])')];
  for (const button of foldedButtons) {
    restoreButton(button);
    more.hidden = !menu.children.length;
    if (!squeezed()) continue;
    foldButton(button);
    more.hidden = false;
    return;
  }
  if (MOBILE.matches) return;
  if (header.classList.contains(HEADER_FOLD_NODES)) {
    header.classList.remove(HEADER_FOLD_NODES);
    if (squeezed()) {
      header.classList.add(HEADER_FOLD_NODES);
      return;
    }
  }
  if (header.classList.contains(HEADER_FOLD_BRAND)) {
    header.classList.remove(HEADER_FOLD_BRAND);
    if (squeezed()) {
      header.classList.add(HEADER_FOLD_BRAND);
      return;
    }
  }
  if (header.classList.contains(HEADER_FOLD_LABELS)) {
    header.classList.remove(HEADER_FOLD_LABELS);
    if (squeezed()) header.classList.add(HEADER_FOLD_LABELS);
  }
}
{
  const button = $('#header-more-btn'), menu = $('#header-menu');
  const items = () => [...menu.querySelectorAll('button:not(:disabled):not(.hidden)')];
  const open = () => {
    closeDirectoryFilter();
    setMenuExpanded(button, menu, true);
  };
  button.onclick = () => menu.hidden ? open() : closeHeaderMenu();
  bindMenuKeyboard(button, menu, items, open);
  menu.addEventListener('click', event => {
    if (event.target.closest('button') && !event.target.closest('[data-toolbar-menu]')) closeHeaderMenu(true);
  });
  $('#header-more').addEventListener('focusout', event => {
    if (event.relatedTarget && !$('#header-more').contains(event.relatedTarget)
        && !event.relatedTarget.closest('.toolbar-options')) closeHeaderMenu();
  });
  document.addEventListener('click', event => {
    if (!event.target.closest('#header-more, .toolbar-options, #directory-filter')) closeHeaderMenu();
  }, true);
  document.addEventListener('keydown', event => {
    if (event.key !== 'Escape' || event.isComposing) return;
    if (!$('#directory-filter-menu').hidden || !menu.hidden) {
      event.preventDefault();
      event.stopImmediatePropagation();
      if (!$('#directory-filter-menu').hidden) closeDirectoryFilter(true);
      else if ($('.toolbar-options:not([hidden])')) closeToolbarMenus(true);
      else closeHeaderMenu(true);
    }
  }, true);
  addEventListener('resize', () => closeHeaderMenu());
  for (const media of [MOBILE, MEDIUM]) media.addEventListener('change', layoutHeader);
  // 视口、断点换挡、机器/来源筛选增减、会话计数变宽都会改变筛选条的内容宽度。
  // 收标签/标题会改 chips 和 brand 的宽度，observer 会再进来一次；layoutHeader
  // 只在仍被挤压时加下一级、放得下才展开，同步试探并收回，不会收-放循环。
  // 新建按钮随终端能力出现/消失时由 term.js 直接调 layoutHeader()。
  const observer = new ResizeObserver(() => {
    layoutHeader();
    const trigger = $('#header-menu [data-toolbar-menu][aria-expanded="true"]');
    if (trigger) positionToolbarMenu(trigger);
  });
  for (const node of [$('header'), $('.brand'), ...$('.header-filters').children]) observer.observe(node);
  bindDirectoryFilter();
  layoutHeader();
}

/** 将子代理自己的开放回合与原生线程加载或主会话进程证据结合。 */
const agentRunning = (uid, item) => !!item?.active && (uid.startsWith('codex:')
  ? codexAgentLoaded(uid, item.id) || S.live.has(uid) && !S.liveSdk.has(uid)
  : S.live.has(uid));

/** 主会话/子代理下拉的行：主会话固定在前，子代理按结束时间倒序，还在跑的没有结束时间、排最前并带绿点。 */
function sessionViewRows(m) {
  const row = S.sessions.find(s => s.uid === m.uid);
  const items = [...(row?.agent_items || m.agent_items || [])];
  const running = a => agentRunning(m.uid, a) || agentSdkActive(m.uid, a.id);
  const when = value => Date.parse(value || '') || 0;
  items.sort((a, b) => (running(b) - running(a)) || (when(b.updated) - when(a.updated)));
  const mainTitle = m.parent_title || m.title;
  return `
      <button type="button" data-agent="" class="${m.agent_id ? '' : 'on'}" role="menuitem">
        <small><span class="view-kind">主会话</span></small><b>${esc(mainTitle)}</b>
      </button>
      ${items.map(a => `<button type="button" data-agent="${esc(a.id)}"
        class="${m.agent_id === a.id ? 'on' : ''}${running(a) ? ' running' : ''}" role="menuitem">
        <small><span class="view-kind">${running(a)
          ? `<i class="view-live${agentSdkActive(m.uid, a.id) ? ' sdk' : ''}" title="运行中" aria-label="运行中"></i>` : ''}子代理 · ${esc(a.type)}</span>
          <span class="view-span">${esc(fmtSpan(a.created, running(a) ? null : a.updated))}</span></small>
        <b>${esc(a.title)}</b>
      </button>`).join('')}`;
}

function bugReportsEnabled() {
  return HUB_MODE ? Nodes.list.some(n => n.online !== false && observedNodeCapabilities.get(n.id)?.bug_report === true)
    : SessionDockCapabilities.config.bug_report === true;
}
// The native catalog can render before the later deferred terminal script.
// Keep markup available here; terminal initialization reveals supported actions.
function continueSessionButtonMarkup(info) {
  if (!info.sid || info.source === 'shell') return '';
  const enabled = typeof continueSessionEnabled === 'function' && continueSessionEnabled();
  return `<button class="session-menu-action" data-continue-session ${enabled ? '' : 'hidden'}
    type="button" title="接续会话" aria-label="接续会话">${uiIcon('continue')}</button>`;
}

// Metadata refreshes keep the operation the user has already opened available.
function replaceSessionHead(previous, meta, total) {
  const menus = [['session-view-menu', 'a-view-switch'], ['session-actions-menu', 'a-more']]
    .filter(([id]) => previous.querySelector('#' + id)?.hidden === false);
  const focused = previous.contains(document.activeElement) ? document.activeElement?.id : null;
  const next = head(meta, total);
  previous.replaceWith(next);
  for (const [id, anchor] of menus) {
    const menu = next.querySelector('#' + id);
    if (!menu) continue;
    menu.hidden = false;
    next.querySelector('#' + anchor)?.setAttribute('aria-expanded', 'true');
  }
  layoutSessionHead(next);
  for (const [id, anchor] of menus) {
    const menu = next.querySelector('#' + id), button = next.querySelector('#' + anchor);
    if (menu && button) placeDropdown(menu, button);
  }
  if (focused) next.querySelector('#' + CSS.escape(focused))?.focus({preventScroll: true});
}

function sessionHeaderIcon(source) {
  return `<span class="ico">${icon(source)}<span class="item-status" id="dlive"></span></span>`;
}

function head(m, total) {
  const h = el('div', 'dhead');
  h.dataset.uid = m.uid;
  if (m.sdk_pending) h.dataset.sdkPending = 'true';
  const titleIcon = sessionHeaderIcon(m.source);
  const hasAgents = (m.agent_items || []).length > 0;
  const canToggleRun = !m.agent_id
    || (SdkView.available(m.uid, m.agent_id) && !SdkView.historyOnlyReason(m.uid, m.agent_id));
  const displayTitle = m.title || (SOURCES[m.source]?.name ? `新建 ${SOURCES[m.source].name} 会话` : '');
  setSessionPageTitle(displayTitle);
  const parent = !m.agent_id && nestSpecParent(m)?.parent;
  const parentNode = parent?.node_id || m.node_id || '';
  const parentSpec = parent ? `${parent.source}:${parent.sid}` : '';
  const parentRow = parent && indexedSessions().byUid.get(uidOfDeepLink(parentSpec, S.sessions, parentNode));
  const parentLabel = parent ? `上级会话 · ${parentRow?.title || parentSpec}` : '';
  const viewSwitch = hasAgents ? `
    <button class="session-view-switch" id="a-view-switch" type="button"
      title="切换主会话/子代理" aria-label="切换主会话/子代理"
      aria-haspopup="menu" aria-controls="session-view-menu" aria-expanded="false">
      <i aria-hidden="true">⌄</i>
    </button>` : '';
  const menuView = hasAgents ? `
    <div class="session-view-menu" id="session-view-menu" hidden role="menu">${sessionViewRows(m)}</div>` : '';
  h.innerHTML = `
    <div class="dtitle">
      <button class="mobile-back" title="返回会话列表" aria-label="返回会话列表">←</button>
      <h2>${titleIcon}<span id="a-session-title">${esc(displayTitle)}</span>${viewSwitch}</h2>
      ${menuView}
      <div class="dhead-actions" aria-label="会话操作">
        ${consoleButtonMarkup()}
        ${forkChainButtonMarkup(m)}
        ${sessionActionsMarkup(`
        ${parent ? `<button class="session-menu-action" id="a-nest-parent" type="button" data-menu-only
          title="${esc(parentLabel)}" aria-label="${esc(parentLabel)}">${uiIcon('tree')}</button>` : ''}
        ${starButtonMarkup(m.uid, !!m.starred, 'session-menu-action', 'a-star')}
        <button class="session-menu-action turn-mode${S.compactTurns ? '' : ' on'}" id="a-turns"
          title="${S.compactTurns ? '展开所有过程' : '折叠已完成过程'}"
          aria-label="${S.compactTurns ? '展开所有过程' : '折叠已完成过程'}"
          aria-pressed="${!S.compactTurns}">${uiIcon('process')}</button>
        <div class="session-menu-search" ${S.term ? '' : 'hidden'}><b id="mcount">…</b>
          <button class="session-menu-action" id="m-prev" title="上一处" aria-label="上一处匹配">↑</button>
          <button class="session-menu-action" id="m-next" title="下一处" aria-label="下一处匹配">↓</button></div>
        <div class="session-menu-diagnostics session-run-actions">
          ${canToggleRun ? '<button class="session-menu-action" id="a-session-toggle" type="button"></button>' : ''}
          ${m.agent_id ? '' : '<button class="session-menu-action" id="a-session-freeze" hidden></button>'}
          ${continueSessionButtonMarkup(m)}
        </div>
        ${SessionDockCapabilities.config.session_clone_local_codex === true ? `<button class="session-menu-action" id="a-clone-group" type="button" title="迁移会话树" aria-label="迁移会话树">${uiIcon('transfer')}</button>` : ''}
        <button class="session-menu-action" data-report-bug ${bugReportsEnabled() ? '' : 'hidden'} title="报告当前会话问题"
          aria-label="报告当前会话问题">${uiIcon('bug')}</button>
        ${SessionDockCapabilities.config.session_delete_tree === true ? `<button class="session-menu-action danger" id="a-delete-tree" data-menu-only type="button" title="删除会话树" aria-label="删除会话树">${uiIcon('tree')}</button>` : ''}
        ${m.agent_id ? '' : '<button class="session-menu-action danger" id="a-session-action" data-menu-only></button>'}
        `, `
    <div class="dmeta">
      <span id="mcount-total">${total} 条消息</span>
      <span class="meta-secondary">${fmtSize(m.size)}</span>
      <span class="meta-secondary">${esc(fmtTime(m.created))} → ${esc(fmtTime(m.updated))}</span>
      ${m.node_name ? `<span class="meta-node node-badge" data-node-color="${nodeColor(m.node_name)}">${esc(m.node_name)}</span>` : ''}
      <span class="meta-secondary meta-cwd">${headDirectoryMarkup(m)}</span>
      <span class="meta-source">${esc(m.agent_type || SOURCES[m.source].name)}</span>
      ${m.model ? `<span class="meta-secondary">${esc(m.model)}</span>` : ''}
      <span class="meta-secondary session-id"><code>${esc(m.sid)}</code></span>
    </div>`)}
      </div>
    </div>`;
  if (m.agent_id) {
    const item = observedAgentItem(m.uid, m.agent_id, m.agent_items);
    paintAgentBadge(h.querySelector('#dlive'), m.uid, m.agent_id, item);
  } else paintHeaderBadge(h.querySelector('#dlive'), m.uid);
  paintHeadDirectory(h);
  if (['agy', 'kiro'].includes(m.source) && Array.isArray(m.migration_warnings)) {
    for (const warning of m.migration_warnings) {
      const notice = el('div', 'tool-change-warning native-history-warning', warning);
      notice.setAttribute('role', 'status');
      h.append(notice);
    }
  }
  PROJECT_VIEW.bindListButton(h.querySelector('.mobile-back'), showMobileList);
  h.querySelector('#a-nest-parent')?.addEventListener('click', async () => {
    if (!await openExternalSession(parentSpec, 'push', parentNode)) {
      await appAlert('暂时无法找到上级会话。');
    }
  });
  h.querySelector('#a-star').onclick = () => toggleSessionStar(m.uid);
  h.querySelector('#a-clone-group')?.addEventListener('click', () => cloneSessionGroup(m.uid));
  paintTransferAvailability(h.querySelector('#a-clone-group'), m.uid);
  const treeDelete = h.querySelector('#a-delete-tree');
  if (treeDelete) {paintTreeDeleteAvailability(treeDelete, m); treeDelete.onclick = () => deleteSessionTree(m.uid);}
  const turnMode = h.querySelector('#a-turns');
  turnMode.onclick = () => {
    S.compactTurns = !S.compactTurns;
    store.set('compactTurns', S.compactTurns);
    turnMode.classList.toggle('on', !S.compactTurns);
    turnMode.setAttribute('aria-pressed', String(!S.compactTurns));
    const label = S.compactTurns ? '展开所有过程' : '折叠已完成过程';
    turnMode.title = turnMode.ariaLabel = label;
    labelSessionAction(turnMode);
    if (SessionContentView.kind === 'sdk') {
      SdkView.active?.processChoices?.clear();
      SdkView.applyHistoryFoldPreference?.();
    }
    const boxes = SessionContentView.kind === 'sdk' ? [SdkView.history, SdkView.live] : [$('#msgs')];
    for (const box of boxes) {
      box?.querySelectorAll(':scope > .turn-process').forEach(
        node => S.compactTurns ? node._fold?.() : node._open?.());
    }
    if (SessionContentView.kind !== 'sdk') settle(boxes[0]);
  };
  const viewButton = h.querySelector('#a-view-switch');
  const viewMenu = h.querySelector('#session-view-menu');
  if (viewButton && viewMenu) {
    const close = () => {
      viewMenu.hidden = true;
      viewButton.setAttribute('aria-expanded', 'false');
    };
    viewButton.onclick = e => {
      e.stopPropagation();
      // 起止时间和运行点按打开时的列表数据重画；列表刷新不重建标题栏，
      // 否则正在看的菜单会被换掉。
      if (viewMenu.hidden) viewMenu.innerHTML = sessionViewRows(m);
      viewMenu.hidden = !viewMenu.hidden;
      viewButton.setAttribute('aria-expanded', String(!viewMenu.hidden));
      if (!viewMenu.hidden) placeDropdown(viewMenu, viewButton);
      if (!viewMenu.hidden) setTimeout(() => document.addEventListener('click', close, { once: true }), 0);
    };
    viewMenu.onclick = e => {
      e.stopPropagation();
      const b = e.target.closest('button[data-agent]');
      if (!b) return;
      close();
      openSession(m.uid, b.dataset.agent || null);
    };
  }
  bindForkChainMenu(h, m);
  const tb = h.querySelector('#a-term');
  bindConsoleButton(tb, m.uid, m.agent_id);
  if (typeof renderTakeoverBtn === 'function') setTimeout(renderTakeoverBtn, 0);
  renderSessionAction(m, h.querySelector('#a-session-action'));
  bindSessionActions(h);
  queueMicrotask(paintTransferFreezeControls);
  return h;
}

/* ---------- 回退父会话链 ---------- */
// Codex 回退会生成子会话，原会话默认从左栏隐藏。子会话标题栏给一个图标，
// 下拉列出整条父会话链，每一级可单独显示到左栏或再次隐藏。父会话本身
// 也给同一个图标，列出它的子分支：从链上进入隐藏的父会话后能原路回去。
function forkChainButtonMarkup(m) {
  if (m.agent_id || !(m.forked_from_id || m.fork_parent || forkChildren(m).length)) return '';
  const label = m.forked_from_id ? '父会话链' : '子会话';
  return `<button class="iconbtn" id="a-fork-chain" type="button" title="${label}"
      aria-label="${label}" aria-haspopup="menu" aria-expanded="false"
      aria-controls="fork-chain-menu">${uiIcon('fork')}</button>
    <div class="session-view-menu fork-chain-menu" id="fork-chain-menu" hidden role="menu"
      aria-label="${label}"></div>`;
}

function closeForkChainMenu() {
  const menu = $('#fork-chain-menu');
  if (menu && !menu.hidden) setMenuExpanded($('#a-fork-chain'), menu, false);
}

function renderForkChainMenu() {
  const menu = $('#fork-chain-menu');
  if (!menu || menu.hidden) return;
  const current = S.sessions.find(session => session.uid === S.sel)
    || (S.results || []).find(session => session.uid === S.sel) || menu._meta;
  const chain = current ? forkAncestors(current) : [];
  const children = current ? forkChildren(current) : [];
  const chainRow = (level, row) => {
    if (row.pending_delete) return `<div class="chain-row gone" role="none"><span><small>${level} · 待删除，可从回收站恢复</small><b>${esc(row.title || row.sid)}</b></span></div>`;
    const shown = !row.fork_parent || !!row.fork_parent_visible;
    const when = `${esc(fmtTime(row.created))} → ${esc(fmtTime(row.updated))}`;
    return `<div class="chain-row${shown ? ' shown' : ''}" role="none" data-uid="${esc(row.uid)}">
        <button type="button" class="chain-open" role="menuitem" title="打开这条会话">
          <small>${level} · ${when}${shown ? ' · 已在左栏' : ''}</small><b>${esc(row.title || row.sid)}</b>
        </button>
        ${row.fork_parent ? `<button type="button" class="btn chain-toggle" role="menuitem"
          data-visible="${shown ? 0 : 1}">${shown ? '隐藏' : '显示'}</button>` : ''}
      </div>`;
  };
  const rows = chain.map(({ sid, row }, i) => {
    const level = i === 0 ? '父会话' : `上 ${i + 1} 级父会话`;
    if (!row) return `<div class="chain-row gone" role="none">
        <span><small>${level} · 记录已不存在</small><b><code>${esc(sid)}</code></b></span>
      </div>`;
    return chainRow(level, row);
  }).concat(children.map((row, i) => chainRow(children.length > 1 ? `子会话 ${i + 1}` : '子会话', row)));
  menu.innerHTML = rows.join('')
    || '<div class="chain-row gone" role="none"><span><small>没有父会话或子会话</small></span></div>';
  placeDropdown(menu, $('#a-fork-chain'));
}

function bindForkChainMenu(heading, m) {
  const button = heading.querySelector('#a-fork-chain');
  const menu = heading.querySelector('#fork-chain-menu');
  if (!button || !menu) return;
  menu._meta = m;
  const open = () => {
    closeSessionActions();
    setMenuExpanded(heading.querySelector('#a-view-switch'), heading.querySelector('#session-view-menu'), false);
    setMenuExpanded(button, menu, true);
    renderForkChainMenu();
  };
  button.onclick = e => {
    e.stopPropagation();
    menu.hidden ? open() : closeForkChainMenu();
  };
  menu.onclick = async e => {
    e.stopPropagation();
    const row = e.target.closest('.chain-row[data-uid]');
    if (!row) return;
    const toggle = e.target.closest('.chain-toggle');
    if (toggle) {
      const visible = toggle.dataset.visible === '1';
      await setForkParentVisibility([row.dataset.uid], visible, toggle);
      if (visible) {
        // 新显示的会话在左栏滚到可见处，让“显示”有个看得见的结果
        sidebarRowNode(row.dataset.uid, null, true)?.scrollIntoView({ block: 'nearest' });
      }
      return;
    }
    if (e.target.closest('.chain-open')) {
      closeForkChainMenu();
      openSession(row.dataset.uid, null, {exact: true});
    }
  };
}
document.addEventListener('click', event => {
  if (!event.target.closest('#fork-chain-menu, #a-fork-chain')) closeForkChainMenu();
}, true);
document.addEventListener('keydown', event => {
  if (event.key === 'Escape' && $('#fork-chain-menu')?.hidden === false) {
    event.preventDefault();
    event.stopImmediatePropagation();
    closeForkChainMenu();
    $('#a-fork-chain')?.focus();
  }
}, true);

function newAssignedLaunchFor(session) {
  if (typeof T === 'undefined' || !session?.sid) return null;
  return (T.pending || []).find(row => row.launch_kind === 'new_assigned'
    && row.source === session.source
    && String(row.declared_sid || '') === String(session.sid)) || null;
}

function unusedNewAssignedLaunch(session) {
  const launch = newAssignedLaunchFor(session);
  if (!launch) return null;
  // A catalog/header snapshot can predate the accepted conversation window.
  // Its zero cursor cannot make an already populated launch unused again.
  const accepted = cache.get(viewKey(session.uid, null));
  if (Number(session.cursor?.end) > 0 || Number(accepted?.end) > 0) return null;
  return launch;
}

// 两个菜单按同一份当前状态区分丢弃启动与删除记录；旧 sdk_pending
// 快照不能把已落盘会话重新变成可丢弃的启动。
function sessionDeleteState(row) {
  if (!row) return {discard: false, launch: null, unavailable: '会话状态尚未读取。'};
  if (sessionTransferFrozen(row.uid)) return {discard: false, launch: null, unavailable: transferFrozenReason};
  const launch = !row.pending && unusedNewAssignedLaunch(row);
  const discard = !!(SdkView.pending(row.uid) || launch || (row.pending && row.source !== 'shell'));
  const running = row.pending ? pendingShellRunning(row) : sessionStoppable(row.uid);
  return {discard, launch, unavailable: running && !discard ? '请先停止会话再删除。' : ''};
}

function paintItemDeleteAction(row) {
  const button = $('#item-menu [data-act="delete"]');
  const state = sessionDeleteState(row);
  button.textContent = state.discard ? '丢弃会话' : '删除会话';
  setControlUnavailable(button, state.unavailable);
}

function paintSessionDeleteAction(row, button) {
  const state = sessionDeleteState(row);
  button.innerHTML = uiIcon('trash');
  button.title = button.ariaLabel = state.discard ? '丢弃当前会话' : row.pending ? '删除会话' : '删除当前会话';
  labelSessionAction(button);
  setControlUnavailable(button, state.unavailable);
  button.onclick = () => {
    const current = sessionRunRow(row.uid) || row;
    const latest = sessionDeleteState(current);
    if (latest.unavailable) return;
    if (latest.launch || current.pending) return deletePendingSession(latest.launch || current, button);
    return del(current);
  };
}

function renderSessionFreeze(m, button = $('#a-session-freeze')) {
  if (!button || m.uid !== S.sel) return;
  const row = typeof T !== 'undefined' && (T.list || []).find(row => row.uid === m.uid);
  const reason = typeof T === 'undefined' || !T.listLoaded
    ? '正在读取会话运行状态，请稍后重试。'
    : !HUB_MODE && SessionDockCapabilities.config.session_freeze !== true
      ? '当前节点不支持冻结现场；此功能仅适用于已启用会话管理的 Linux 节点。'
      : row?.stale ? '会话运行状态已失效，请等待所属节点恢复连接。'
      : !row?.instance_id ? '当前会话没有可验证的运行实例，无法冻结现场。'
      : typeof row.frozen !== 'boolean'
        ? '当前节点不支持冻结现场；此功能仅适用于已启用会话管理的 Linux 节点。' : '';
  const frozen = !reason && row.frozen;
  const label = frozen ? '恢复运行' : '冻结现场';
  button.hidden = false;
  button.innerHTML = uiIcon(frozen ? 'play' : 'pause');
  button.title = button.ariaLabel = label;
  button.setAttribute('aria-pressed', String(!!frozen));
  setControlUnavailable(button, reason);
  labelSessionAction(button);
  button.onclick = null;
  if (reason) return;
  button.onclick = async () => {
    button.disabled = true;
    try {
      const result = await post('api/session/freeze', {uid:m.uid,
        instance_id:row.instance_id, frozen:!row.frozen});
      if (result.error || !result.ok) throw new Error(result.error || '请求失败');
      // A list refresh may have replaced the row while POST was in flight.
      // Apply the receipt to the current verified instance and render it now;
      // a slow follow-up observation must not hide an acknowledged outcome.
      row.frozen = result.frozen;
      for (const current of T.list || []) {
        if (current.uid === m.uid && current.instance_id === row.instance_id)
          current.frozen = result.frozen;
      }
      ++termListRequestSeq; // pre-operation observations cannot undo this receipt
      paintTurn(m.uid);
      renderSessionFreeze(m);
      browserAuditEvent('session.freeze', {uid:m.uid, instance_id:row.instance_id,
        frozen:result.frozen, process_count:result.process_count});
      syncSessionFreezeOverlay();
    } catch (error) {
      await appAlert(`冻结 / 恢复失败：${error.message || error}`);
    } finally {
      await loadTermList();
      paintTurn(m.uid);
      renderSessionFreeze(m);
      button.disabled = false;
    }
  };
}

function sessionStartUnavailable(row, mode) {
  if (sessionTransferFrozen(row?.uid)) return transferFrozenReason;
  if (!row || row.pending) return sessionRunUnavailable(row);
  const historyOnly = SdkView.historyOnlyReason(row.uid, row.agent_id);
  if (historyOnly) return historyOnly;
  if (ConsoleUI.busy.has(row.uid)) return '正在启动或连接会话，请稍候。';
  if (mode === 'sdk') return SdkView.available(row.uid, row.agent_id || null)
    && (!HUB_MODE || agentSdkAvailable(sessionSourceOf(row.uid), nodeOf(row.uid)))
    ? '' : '此会话没有可用的 SDK 启动方式。';
  return consoleUnavailableReason(row.uid, row.agent_id || null, false, true);
}
function sessionRunRow(uid) {
  return sidebarSessions().find(row => row.uid === uid)
    || (typeof sessionTermMeta === 'function' ? sessionTermMeta(uid) : null);
}
function sessionRunActive(row) {
  if (row?.agent_id) return agentSdkActive(row.uid, row.agent_id);
  return !!row && (row.pending ? !!row.running && !row.stale : sessionStoppable(row.uid));
}
function sessionStopUnavailable(row) {
  if (sessionTransferFrozen(row?.uid)) return transferFrozenReason;
  return row?.pending && row.source !== 'shell'
    ? '新会话尚未保存会话记录，停止后无法续接。可继续使用或丢弃会话。' : '';
}
function sessionRunUnavailable(row, mode = agentStartMode(row?.source)) {
  if (sessionTransferFrozen(row?.uid)) return transferFrozenReason;
  if (!row) return '会话状态尚未读取。';
  if (S.liveExternalSdk.has(row.uid)) return '外部 ACP 会话仅可查看，请在原程序中操作。';
  if (typeof ConsoleUI !== 'undefined' && ConsoleUI.busy.has(row.uid)) return '正在切换会话运行状态，请稍候。';
  if (sessionRunActive(row)) return sessionStopUnavailable(row);
  if (row.pending) return row.source === 'shell'
    ? '已结束的 SSH 会话不能续接，请新建 SSH 会话。'
    : '此启动记录尚无可续接的原生会话，请从新建会话重新启动。';
  if (mode === 'sdk') return sessionStartUnavailable(row, 'sdk');
  const reason = consoleUnavailableReason(row.uid, row.agent_id || null, false);
  if (reason) return reason;
  const capabilities = HUB_MODE ? Nodes.capabilities[nodeOf(row.uid)] : T;
  if (!capabilities?.resume_sources?.[row.source]) return '此会话没有可用的原生续接启动项。';
  return '';
}
function sessionModeActive(row, mode) {
  if (!row) return false;
  if (row.agent_id) return mode === 'sdk' && sessionRunActive(row);
  if (row.pending) return mode === 'cli' && sessionRunActive(row);
  const live = sessionLiveStatus(row.uid);
  return mode === 'sdk' ? live.sdk || live.children || sessionHasRunningSdk(row.uid)
    : (typeof takenOver === 'function' && !!takenOver(row.uid)) || live.tmux || live.live && !live.sdk;
}
function sessionModesExclusive(row) {
  return ['claude', 'grok', 'agy', 'kiro', 'codebuddy', 'droid', 'omp'].includes(row?.source);
}
function currentSessionRunMode(row) {
  if (row?.pending || row?.source === 'shell') return 'cli';
  if (SessionContentView.kind === 'sdk' || row?.agent_id) return 'sdk';
  if (SessionContentView.kind === 'info' || SessionContentView.kind === 'resources')
    return SdkView.preferredMode(row?.uid, row?.agent_id || null) === 'sdk' ? 'sdk' : 'cli';
  return 'cli';
}
function sessionModeUnavailable(row, mode, intent) {
  if (!row) return '会话状态尚未读取。';
  if (S.liveExternalSdk.has(row.uid)) return '外部 ACP 会话仅可查看，请在原程序中操作。';
  if (ConsoleUI.busy.has(row.uid)) return '正在切换会话运行状态，请稍候。';
  if (intent === 'stop') return !sessionModeActive(row, mode) ? `${mode.toUpperCase()} 模式未运行。` : sessionStopUnavailable(row);
  if (sessionModeActive(row, mode)) return `${mode.toUpperCase()} 模式已运行。`;
  return sessionStartUnavailable(row, mode);
}
function paintSessionRunMenu(row) {
  for (const button of document.querySelectorAll('#item-menu [data-run-mode]')) {
    const mode = button.dataset.runMode;
    const intent = sessionModeActive(row, mode) ? 'stop' : 'start';
    setControlUnavailable(button, '');
    button.dataset.runIntent = intent;
    button.dataset.act = `${intent}-${mode}`;
    button.textContent = `${intent === 'stop' ? '停止' : '启动'}${mode.toUpperCase()}模式`;
    setControlUnavailable(button, sessionModeUnavailable(row, mode, intent));
  }
}

function paintSessionRunControl(button, row) {
  if (!button) return;
  const mode = currentSessionRunMode(row), running = sessionModeActive(row, mode);
  const intent = running ? 'stop' : 'start';
  const action = running ? '停止' : mode === 'sdk' && codexAgentLoaded(row?.uid, row?.agent_id) ? '连接' : '启动';
  setControlUnavailable(button, '');
  button.title = `${action}${mode.toUpperCase()}模式`;
  button.ariaLabel = `${action}会话`;
  button.innerHTML = uiIcon('power');
  button.classList.toggle('danger', running);
  button.dataset.runMode = mode;
  button.dataset.runIntent = intent;
  labelSessionAction(button);
  button.onclick = () => toggleSessionRun(row?.agent_id ? row : sessionRunRow(row?.uid) || row,
    button, button.dataset.runIntent, button.dataset.runMode);
  setControlUnavailable(button, sessionModeUnavailable(row, mode, intent));
}
function refreshSessionRunControls() {
  const button = $('#a-session-toggle');
  const row = S.agent ? {...sessionRunRow(S.sel), agent_id: S.agent} : sessionRunRow(S.sel);
  // A bound launch can leave the sidebar before resolveNewSession follows it.
  // Missing from that projection does not mean its running host has stopped.
  if (row && button?.closest('.dhead')?.dataset.uid === S.sel)
    paintSessionRunControl(button, row);
  if (menuUid) paintSessionRunMenu(sessionRunRow(menuUid));
  refreshComposerRunControls();
}
function composerExternalCli(uid, agent = null) {
  const live = sessionLiveStatus(uid);
  return !agent && live.live && !live.tmux && !live.sdk && !(typeof takenOver === 'function' && takenOver(uid));
}
function composerRunState(uid, agent, mode, view = null) {
  const row = agent ? {...sessionRunRow(uid), agent_id:agent} : sessionRunRow(uid);
  const historyOnly = SdkView.historyOnlyReason(uid, agent);
  const observingAgent = agent && (mode === 'cli' || view?.readOnly);
  const external = composerExternalCli(uid, agent);
  const externalAcp = S.liveExternalSdk.has(uid);
  const busy = ConsoleUI.busy.has(uid);
  const idle = mode === 'sdk' ? view?.readOnly || view?.openFailed
    : !agent && !sessionModeActive(row, 'cli');
  const discovering = mode === 'sdk' && SdkView.discovering;
  const status = !discovering && idle && !agent && S.lastKnownLive.has(uid)
    ? {text: '状态待确认', kind: 'warning'}
    : !discovering && !observingAgent && !externalAcp
    && (external || idle && !busy && !view?.openFailed)
    ? external ? {text: '正在外部CLI运行', kind: 'neutral'} : {text: '未运行', kind: 'idle'}
    : null;
  return {row, historyOnly, observingAgent, external, externalAcp, busy, idle, discovering, status};
}
function paintComposerRunControl(notice, uid, agent, mode, state) {
  if (!notice || !uid) return;
  const {row, historyOnly, external, externalAcp, busy, idle, discovering} = state;
  let button = notice.parentElement.querySelector('.composer-run-action');
  if (!button) {
    button = el('button', 'btn composer-run-action');
    button.type = 'button';
    button.onmousedown = event => event.preventDefault();
    notice.after(button);
  } else notice.after(button);
  button.hidden = discovering || !!historyOnly || !!(agent && mode === 'cli') || externalAcp || (!external && !idle && !busy);
  if (discovering) return;
  notice.classList.toggle('external-cli-status', external && !state.observingAgent);
  const action = external ? '接管' : mode === 'sdk' && codexAgentLoaded(uid, agent) ? '连接' : '启动';
  button.textContent = action;
  button.setAttribute('aria-label', action);
  button.setAttribute('aria-busy', String(busy));
  const reason = S.liveExternalSdk.has(uid) ? '外部 ACP 会话仅可查看，请在原程序中操作。'
    : external && mode === 'sdk' && !sessionStopCapable() ? '此节点不支持停止外部 CLI。'
    : sessionStartUnavailable(row, mode);
  button.disabled = busy || !!reason;
  button.title = reason || `${action}${mode === 'sdk' ? ' SDK' : ' CLI'}会话`;
  button.onclick = () => runComposerSession(uid, agent, mode, external);
}
function paintComposerAgentStatus(notice, uid, agent, {row, historyOnly}) {
  paintAgentHistoryStatus(notice, uid, agent, observedAgentItem(uid, agent,
    row?.agent_items || cache.get(viewKey(uid, agent))?.meta.agent_items), historyOnly);
}
function refreshComposerRunControls() {
  if (S.sel && $('#conversation-status'))
    renderActivity(cache.get(viewKey(S.sel, S.agent))?.activity);
  const view = SdkView.active;
  if (view?.pane && view.baseNotice) {
    if (view.notice?.dataset.turnProgress) {
      const state = composerRunState(view.uid, view.agent, 'sdk', view);
      if (state.status) view.setNotice(...view.baseNotice);
      else paintComposerRunControl(view.notice, view.uid, view.agent, 'sdk', state);
    } else {
      view.setNotice(...view.baseNotice);
    }
  }
}
async function runComposerSession(uid, agent, mode, takeoverExternal = false) {
  if (!uid || S.sel !== uid || S.agent !== agent || ConsoleUI.busy.has(uid)) return;
  const base = sessionRunRow(uid);
  const row = agent ? {...base, agent_id:agent} : base;
  if (!row || sessionStartUnavailable(row, mode) || S.liveExternalSdk.has(uid)) return;
  if (!takeoverExternal) {
    // A delayed click must not silently replace an external process.
    if (composerExternalCli(uid, agent)) { refreshComposerRunControls(); return; }
    await toggleSessionRun(row, null, 'start', mode);
  } else {
    ConsoleUI.busy.add(uid);
    refreshSessionRunControls();
    try {
      const target = mode === 'sdk' ? 'SDK' : 'CLI';
      if (!await appConfirm(`接管会停止当前外部 CLI，并由 SessionDock 以 ${target} 模式重新启动此会话。\n\n外部 CLI 未保存的输入和正在执行的任务会被中断；已保存的历史和网页草稿保留。\n\n是否继续？`)) return;
      if (S.sel !== uid || S.agent !== agent) return;
      if (mode === 'cli') {
        await takeover(uid, null, true, true);
      } else {
        // Use the existing exact native-session stop contract, then confirm
        // liveness before opening SDK. A failed/uncertain stop never launches.
        const result = await requestSessionStop(row);
        if (result.stage === 'uncertain') throw new Error('停止结果不确定，请核对外部 CLI 后重试。');
        await refreshLive(true);
        await loadTermList();
        if (sessionLiveStatus(uid).live || takenOver(uid))
          throw new Error('外部会话仍在运行，尚未启动 SDK。');
        if (S.sel !== uid || S.agent !== agent) return;
        await SdkView.startSession(uid, agent);
      }
    } catch (error) {
      await appAlert(`接管失败：${error.message || error}`);
    } finally {
      ConsoleUI.busy.delete(uid);
      if (typeof renderTakeoverBtn === 'function') renderTakeoverBtn();
      else refreshSessionRunControls();
      renderComposer();
    }
  }
  if (S.sel === uid && S.agent === agent)
    (mode === 'sdk' ? SdkView.input : $('#cinput'))?.focus({preventScroll:true});
}
async function toggleSessionRun(row, button = null, intent = null, mode = null, fromMenu = false) {
  mode ||= currentSessionRunMode(row);
  intent ||= sessionModeActive(row, mode) ? 'stop' : 'start';
  if (sessionModeUnavailable(row, mode, intent)) return;
  ConsoleUI.busy.add(row.uid);
  ConsoleUI.errors.delete(row.uid);
  refreshSessionRunControls();
  try {
    if (intent === 'stop') {
      if (row.pending) await stopPendingSession(row, button);
      else await stopSession(row, button, mode);
      return;
    }
    const other = mode === 'sdk' ? 'cli' : 'sdk';
    const replacing = sessionModesExclusive(row) && sessionModeActive(row, other);
    // External CLI ownership also always requires explicit takeover consent.
    const external = mode === 'sdk' && composerExternalCli(row.uid, row.agent_id || null);
    if (replacing || external) {
      if (!await appConfirm(`启动${mode.toUpperCase()}模式会先停止当前${other.toUpperCase()}模式。\n\n${replacing ? '此 agent 不支持两种模式同时运行。' : '当前会话正在外部 CLI 运行。'}正在执行的任务和未保存的外部输入会被中断，已保存历史和网页草稿保留。\n\n是否继续？`)) return;
      const result = await requestSessionStop(row, other);
      if (result.stage === 'uncertain') throw new Error('停止结果不确定，未启动新模式。');
      await refreshLive(true);
      await loadTermList();
      if (sessionModeActive(row, other)) throw new Error('原模式仍在运行，未启动新模式。');
    }
    if (fromMenu) await openSession(row.uid, row.agent_id || null);
    if (mode === 'sdk') await SdkView.startSession(row.uid, row.agent_id || null);
    else {
      if (fromMenu) {
        SdkView.selectMode(row.uid, null, 'terminal');
        SessionContentView.close();
      }
      await takeover(row.uid, null, !fromMenu && $('#a-chat')?.getAttribute('aria-pressed') === 'true');
    }
  } catch (error) {
    await appAlert(`${intent === 'stop' ? '停止' : '启动'}失败：${error.message || error}`);
  } finally {
    ConsoleUI.busy.delete(row.uid);
    refreshSessionRunControls();
    renderTakeoverBtn();
  }
}

function renderSessionAction(m, button = $('#a-session-action')) {
  const heading = button?.closest('.dhead');
  // During automatic follow the native UID is selected before its messages
  // arrive. Do not paint native actions into the still-visible launch header.
  if (heading && heading.dataset.uid !== m.uid) return;
  renderSessionFreeze(m, heading?.querySelector('#a-session-freeze'));
  paintSessionRunControl(heading?.querySelector('#a-session-toggle'), m);
  if (!button || m.uid !== S.sel) return;
  paintSessionDeleteAction(m, button);
}

// `session_stop` capability: the server stops only a managed host instance (Ctrl-D,
// then the host's guarded stop); an unmanaged/external CLI is a typed refusal.
// Without process detection `S.live` only holds sessions this page launched or
// took over, so a listed managed instance also makes the session stoppable.
const sessionStopCapable = () => SessionDockCapabilities.config.session_stop === true;
// A native continuation can be displayed in its predecessor's still-running
// console. The host keeps the predecessor's guarded UID, so stop that exact
// instance when the user stops the continuation shown in its pane.
function sessionStopUid(uid) {
  const linked = typeof linkedTermSession === 'function' ? linkedTermSession(uid) : null;
  if (!linked || typeof T === 'undefined') return uid;
  const hosts = (T.list || []).filter(row => row.name === linked.name
    && row.instance_id && !row.stale);
  if (hosts.length !== 1) return uid;
  const bound = hosts[0];
  return bound.uid !== uid && followContinuedSession(bound.uid) === uid
    ? bound.uid : uid;
}
function sessionStoppable(uid) {
  if (S.live.has(uid) || S.liveSdkChildren.has(uid)) return true;
  const boundUid = sessionStopUid(uid);
  return sessionStopCapable() && typeof T !== 'undefined'
    && (T.list || []).some(row => row.uid === boundUid && !!row.instance_id && !row.stale);
}
let sessionLinkNotice = null;
// Keep the frozen scene inside the selected session pane, never in global floats.
function syncSessionFreezeOverlay() {
  const right = $('#right');
  if (!right) return;
  let overlay = $('#session-freeze-overlay');
  const visible = sessionFrozen(S.sel)
    && (!MOBILE.matches || document.body.classList.contains('mobile-detail'));
  if (!overlay && visible) {
    overlay = el('div', 'session-freeze-overlay');
    overlay.id = 'session-freeze-overlay';
    overlay.innerHTML = `<div class="app-float session-freeze-line" role="status" aria-live="polite">
      <span>会话已暂停</span>
      <button class="btn" type="button" data-freeze-resume title="恢复运行" aria-label="恢复运行">${uiIcon('play')}</button>
    </div>`;
    overlay.querySelector('[data-freeze-resume]').onclick = () => $('#a-session-freeze')?.click();
    right.appendChild(overlay);
  }
  if (overlay) {
    overlay.hidden = !visible;
    overlay.dataset.uid = visible ? S.sel : '';
  }
}
function syncSessionNotices() {
  syncSessionFreezeOverlay();
  if (!sessionLinkNotice) return;
  const {node, uid, selection, actionable} = sessionLinkNotice;
  if ((uid && uid !== S.sel) || (!uid && selection !== S.sel)) {
    node.remove();
    sessionLinkNotice = null;
    return;
  }
  if (!actionable) {
    const heading = $('#detail > .dhead');
    if (heading) heading.after(node);
    else $('#detail').prepend(node);
  }
  node.hidden = !!uid && MOBILE.matches && !document.body.classList.contains('mobile-detail');
}
function showSessionLinkNotice(text, uid = '', actions = []) {
  sessionLinkNotice?.node.remove();
  sessionLinkNotice = null;
  if (!text) return;
  const node = el('div', actions.length ? 'app-float' : 'session-link-notice');
  node.id = 'session-link-notice';
  node.setAttribute('role', 'status');
  node.setAttribute('aria-live', 'polite');
  node.append(document.createTextNode(text));
  for (const {label, detail, open} of actions) {
    const button = el('button', 'btn session-link-choice');
    button.append(el('span', '', label));
    if (detail) button.append(el('small', '', detail));
    button.type = 'button'; button.onclick = open;
    node.append(button);
  }
  sessionLinkNotice = {node, uid, selection:S.sel, actionable:!!actions.length};
  if (actions.length) floatStack().append(node);
  // A failed deep link still needs a readable detail page and mobile back navigation.
  if (!actions.length && !S.sel) {
    const heading = el('div', 'dhead');
    heading.innerHTML = '<div class="dtitle"><button class="mobile-back" type="button" title="返回会话列表" aria-label="返回会话列表">←</button><h2>会话链接</h2></div>';
    PROJECT_VIEW.bindListButton(heading.querySelector('button'), showMobileList);
    $('#detail').replaceChildren(heading);
  }
  if (!actions.length && MOBILE.matches) showMobileDetail();
  syncSessionNotices();
}
const STOP_STAGE_TEXT = {
  graceful: 'CLI 已在收到 Ctrl-D 后退出',
  stopped: 'CLI 未响应 Ctrl-D，已由宿主停止并确认退出',
  already_exited: '该受管实例此前已退出',
  uncertain: '已发送 Ctrl-D 与宿主停止指令，但限时内未观察到退出；结果不确定，不会自动重试',
};

async function requestSessionStop(m, mode = null) {
  const sdk = mode ? mode === 'sdk' : m.agent_id || sessionLiveStatus(m.uid).sdk;
  const stopUid = sdk ? m.uid : sessionStopUid(m.uid);
  const body = { uid: stopUid, ...(mode === 'cli' ? {mode:'cli'} : {}), ...(m.agent_id ? {agent:m.agent_id} : {}) };
  if (sessionStopCapable()) body.request_id = requestId();
  const endpoint = !sdk ? 'api/session/stop' : !String(m.uid).startsWith('codex:') ? 'api/native-sdk/stop'
    : mode === 'sdk' || m.agent_id || SdkView.pending(m.uid) ? 'api/codex-sdk/stop' : 'api/session/stop';
  const result = await postJson(endpoint, body, {checkError: true, fallback: String});
  if (sessionStopCapable() && result.stopped && !m.agent_id) {
    S.live.delete(stopUid);
    S.live.delete(m.uid);
  }
  if (sdk && (result.stopped || result.raw?.stopped)) SdkView.stopped(m.uid, m.agent_id || null);
  return result;
}

async function stopSession(m, button = null, mode = null) {
  // 空闲会话停止不打断任何工作，不再确认；轮转中、等回答或状态未知仍确认。
  if (sessionTurn(m.uid) !== 'idle' && !await appConfirm(`停止会话「${m.title}」?\n\n停止后才可以删除会话记录。`)) return;
  if (button) button.disabled = true;
  try {
    const d = await requestSessionStop(m, mode);
    if (sessionStopCapable() && d.stage === 'uncertain') {
      await appAlert(`停止结果不确定\n\n「${m.title}」${STOP_STAGE_TEXT.uncertain}`);
    }
    await refreshLive(true);
    if (typeof loadTermList === 'function') await loadTermList();
    paintLive();
  } catch (error) {
    await appAlert(`停止失败：${error.message || error}`);
  } finally {
    if (button) button.disabled = false;
  }
}

// 回收站能力：文件进服务端显式配置的回收站目录。
const trashCapable = () => SessionDockCapabilities.config.trash === true;
const trashLocationNote = () => '文件会移入服务端回收站，不会永久删除。';
async function requestSessionDelete(uid) {
  const response = await fetch(appUrl('api/session/' + encodeURIComponent(uid)), { method: 'DELETE' });
  return { response, data: await response.json().catch(() => ({})) };
}

// OpenCode 会话在它自己的数据库里：直接删除（连同子会话），不进回收站。
const opencodeDeleteNote = () => 'OpenCode 会话会从 OpenCode 直接删除（连同子会话），不进回收站，无法恢复。';
const agyDeleteNote = () => 'Agy 会话会永久删除，不进回收站，无法恢复。';
const kiroDeleteNote = () => 'Kiro 会话会通过原生接口永久删除，不进回收站，无法恢复。';

async function del(m) {
  if (SdkView.pending(m.uid)) return deleteSessions([m.uid]);
  const opencode = m.source === 'opencode';
  const agy = m.source === 'agy';
  const kiro = m.source === 'kiro';
  if (!await appConfirm(`删除会话「${m.title}」?\n\n${opencode ? opencodeDeleteNote() : agy ? agyDeleteNote() : kiro ? kiroDeleteNote() : (m.fork_parent || forkChildren(m).length) ? '父会话将标记待删除并隐藏，可从回收站恢复。子会话仍可使用；最后一个子会话彻底删除后，父会话也会彻底删除。' : trashLocationNote()}`)) return;
  closeWatch();                         // 先停 SSE，避免文件移走后 EventSource 自动重连 404
  const { response, data } = await requestSessionDelete(m.uid);
  if (!response.ok) {
    watchSession(m.uid);                // 删除失败，会话仍在，恢复实时同步
    return appAlert('删除失败: ' + (data.error || response.status));
  }
  forgetDeletedReceipts([m]);
  S.sessions = S.sessions.filter(x => x.uid !== m.uid);
  if (S.results) S.results = S.results.filter(x => x.uid !== m.uid);
  S.sel = null;
  store.set('sel', null);
  renderChips(); renderSide();
  if (opencode || agy || kiro) {
    $('#detail').innerHTML = `<div class="empty">会话已从 ${kiro ? 'Kiro' : agy ? 'Agy' : 'OpenCode'} 删除</div>`;
  } else {
    $('#detail').innerHTML = `<div class="empty">${data.deferred ? '已标记待删除；子会话依赖的历史暂时保留，可从回收站恢复。' : '已移入回收站'}<br><code>${esc(data.trash)}</code>`
      + `<br><button type="button" class="btn" id="detail-open-trash">打开回收站</button></div>`;
    $('#detail-open-trash').onclick = openTrash;
  }
  ensureConsolePlaceholder();
  auditDetailRendered('trashed');
  showMobileList();
}

// 连续工具调用/输出合并为摘要组；末尾尚未完成的调用露出全文，结果到达后收进摘要。
const TOOL_ROLES = new Set(['tool', 'tool_result']);
const SEARCH_ROLES = new Set(['user', 'assistant', 'user·subagent', 'assistant·subagent',
                              'thinking', 'question', 'answer', 'command']);
const TURN_START_ROLES = new Set(['user', 'user·subagent']);
const GROUP_MIN = 1;

const isGroupableTool = m => TOOL_ROLES.has(m?.role) && !m.changes?.length;

/** 调用与其输出按 call_id 就近配对成一个视觉单元(对标 codex TUI 的 `$ 命令 + 输出`)。
 *  只在本批消息内配对；增量批里落单的输出保持原样渲染，不会丢。 */
function pairTools(msgs) {
  const out = [], open = new Map();
  for (const m of msgs) {
    if (m.role === 'tool') {
      const copy = { ...m };
      out.push(copy);
      if (m.call_id) open.set(m.call_id, copy);
      continue;
    }
    if (m.role === 'tool_result' && m.call_id && open.has(m.call_id)) {
      const owner = open.get(m.call_id);
      open.delete(m.call_id);
      owner.result = m;
      continue;
    }
    out.push(m);
  }
  return out;
}

/** 先算分组(纯计算, 很快), 再分批建 DOM —— 分批不会把一个组切成两半。 */
function planMessages(msgs, { openTail = false } = {}) {
  const plan = [];
  let run = [];
  const flush = open => {
    if (run.length >= GROUP_MIN) plan.push({ g: run, open: !!open });
    else for (const m of run) plan.push({ m });
    run = [];
  };
  for (const m of pairTools(msgs)) {
    // 调用与结果跨增量批次时，空结果配不到上面的调用。它仍参与消息计数，
    // 但不能凭空生成一块黑色空卡片。
    if (m.role === 'tool_result' && !String(m.text || '').trim()
        && !m.media?.length && !m.native_files?.length && !m.changes?.length) {
      flush(false);
      plan.push({ m: { ...m, silent: true } });
      continue;
    }
    // 文件修改本身是用户关心的工作记录，始终作为可见卡片留在时间线；
    // 普通工具协议继续按原规则合并折叠。
    if (isGroupableTool(m)) { run.push(m); continue; }
    flush(false);
    plan.push({ m });
  }
  flush(openTail);
  return plan;
}

const baseMessageRole = role => String(role || '').split('·', 1)[0];
const isTurnStart = m => TURN_START_ROLES.has(m?.role);
const isTurnSettingsNotice = m => m?.role === 'system'
  && m?.native_type === 'USER_SETTINGS_CHANGE';
const sameNativeTurn = (a, b) => a?.turn_id != null && b?.turn_id != null
  && String(a.turn_id) === String(b.turn_id);
const isTurnAssistant = m => baseMessageRole(m?.role) === 'assistant';
const isFinalAssistant = m => isTurnAssistant(m)
  && ['final', 'final_answer', 'end_turn'].includes(m?.phase);
// rename/compact 等不计入消息数的辅助记录可能写在 final 之后；它们继续留在
// 时间线，但不应让前面的原生最终答复失去“结论”资格。
const isPassiveTurnTail = m => m?.counted === false;

/** 增量中断状态来自 activity 包，可能与最后一条 commentary 分批到达。 */
function markInterruptedTurn(messages, activity) {
  const turnId = activity?.state === 'aborted' && activity?.turn_id != null
    ? String(activity.turn_id) : '';
  if (!turnId) return false;
  for (let i = (messages || []).length - 1; i >= 0; i--) {
    const message = messages[i];
    if (String(message?.turn_id || '') !== turnId || !isTurnAssistant(message)) continue;
    if (!isFinalAssistant(message)) {
      const binding = backendPresentation.get(message)?.binding;
      if (binding) binding.invalid = true;
      message.interrupted = true;
      message.interrupt_reason = activity.reason || '本轮在最终答复前被中断';
      return true;
    }
    return false;
  }
  return false;
}

/** 找一轮中需要永久露出的结论块。原生 final 标记优先；明确中断的轮次
 *  保留最后一条 commentary 作为末次状态。老会话只有在回合已确定结束、
 *  且最后一个有效节点就是 assistant 时才回退到“最后一条”。 */
function turnConclusion(body, { complete = false, interrupted = false } = {}) {
  let meaningfulEnd = body.length;
  while (meaningfulEnd && isPassiveTurnTail(body[meaningfulEnd - 1])) meaningfulEnd--;
  if (!meaningfulEnd) return null;
  // 主助手的第一条原生 final 就是它对本轮输入的答复。final 之后同一轮里还会
  // 出现内容的只有两种情形：Claude 的后台 task-notification（时间线里转成不
  // 打扰主线的 task 事件，后面跟一条监控短报），以及 Stop hook 拒绝收尾后被
  // 逼出的工具调用和一条短补充。两者都不能反过来把前面的 final 降成可折叠
  // 的“进展”——否则真正的结论被折进过程合集，页面只露出末尾几行补充。
  // final 之后的部分标记 continued，交给调用方作为一段新的过程继续规划。
  for (let i = 0; i < meaningfulEnd; i++) {
    if (body[i]?.role !== 'assistant' || !isFinalAssistant(body[i])) continue;
    let end = i + 1;
    while (end < meaningfulEnd && isFinalAssistant(body[end])) end++;
    return {start: i, end, continued: end < meaningfulEnd};
  }
  const last = body[meaningfulEnd - 1];
  if (isFinalAssistant(last)) {
    let start = meaningfulEnd - 1;
    while (start > 0 && isFinalAssistant(body[start - 1])) start--;
    return {start, end: meaningfulEnd};
  }
  if (complete && interrupted) {
    for (let i = meaningfulEnd - 1; i >= 0; i--) {
      if (!isTurnAssistant(body[i]) || !body[i]?.interrupted) continue;
      return {start: i, end: i + 1, tailStart: meaningfulEnd,
              inferred: true, interrupted: true};
    }
  }
  if (complete && !interrupted && isTurnAssistant(last) && !last.phase) {
    return {start: meaningfulEnd - 1, end: meaningfulEnd, inferred: true};
  }
  return null;
}

function visiblePlanSize(plan) {
  return plan.reduce((n, item) => n + (item.m?.silent ? 0 : (item.m || item.g ? 1 : 0)), 0);
}

function turnKey(messages, conclusion) {
  const values = [...messages, ...(conclusion || [])];
  const native = values.find(m => m?.turn_id)?.turn_id;
  if (native) return native;
  const first = messages[0] || conclusion?.[0] || {};
  const preview = String(first.text || '').match(/^.{0,80}/su)[0];
  return `${first.ts || 'turn'}:${preview}`;
}

/** 单轮外层折叠。用户输入和最终结论仍是普通顶层气泡，中间过程才进入合集；
 *  合集内部继续复用 planMessages 的工具配对/分组规则。 */
function planTurnSegment(messages, promptEnd,
                         {complete = false, foldable = complete, openTail = false} = {}) {
  // A child's invocation failure is its outcome, not an internal tool step.
  // Keep the native reason visible even when its preceding work is folded.
  const outcome = messages.at(-1);
  if (outcome?.role === 'event' && outcome.subtask_outcome) {
    return [...planTurnSegment(messages.slice(0, -1), promptEnd,
      {complete: true, foldable: true}), {m: outcome}];
  }
  const prompts = messages.slice(0, promptEnd);
  const body = messages.slice(promptEnd);
  const conclusion = turnConclusion(body, {
    complete, interrupted: messages.some(m => m?.interrupted),
  });
  // 历史段可能因用户在同一次原生 turn 中追加要求，或上一轮被中断，而没有
  // 自己的 final。它已经被后续 user 明确封口，仍应作为过程折叠；只是不能
  // 把最后一条 commentary 猜成结论。尚在增长的尾段继续完整铺开。
  if (!conclusion && !foldable) return planMessages(messages, {openTail});
  // 中断时最后一条助手状态后面还可能有工具结果。它们仍属于过程；把这条
  // 状态提升到合集后作为“末次进展”，既不丢工具，也不把工具散回顶层。
  const steps = conclusion?.interrupted
    ? [...body.slice(0, conclusion.start),
       ...body.slice(conclusion.end, conclusion.tailStart)]
    : conclusion ? body.slice(0, conclusion.start) : body;
  const images = steps.filter(m => m.event_kind === 'generated_image');
  const process = images.length ? steps.filter(m => m.event_kind !== 'generated_image') : steps;
  const processPlan = planMessages(process);
  const finalBlock = conclusion ? body.slice(conclusion.start, conclusion.end) : [];
  const rest = conclusion ? body.slice(conclusion.tailStart ?? conclusion.end) : [];
  // 原生 final 之后被追加的部分（task 监控短报、Stop hook 逼出的工具调用与
  // 补充说明）自成一段过程：够长就折成第二个合集并露出它自己的收尾，只有
  // 一两项时平铺。中断轮与 rename/compact 之类的被动尾巴仍按原样平铺。
  const tail = conclusion?.continued
    ? planTurnSegment(rest, 0, {complete, foldable, openTail})
    : planMessages(rest);
  // 一项换成一项不会节省空间，还会徒增一次点击。
  const processSize = visiblePlanSize(processPlan);
  // 思考例外：它在主线上整段铺开，折进合集才只占一行摘要。OpenCode 这类
  // 显示推理原文的 CLI 常见“一段思考 + 结论”的回合，不能让思考散在主线。
  const loneThinking = processSize === 1
    && processPlan.some(item => item.m?.role === 'thinking' && !item.m.silent);
  // 中断轮已经要保留末次状态；即便只剩一个工具单元，也应进过程合集，
  // 否则恰好较短的中断轮会再次把工具卡散在对话主线里。
  if (!processSize || (processSize < 2 && !conclusion?.interrupted && !loneThinking)) {
    if (!conclusion?.continued) return planMessages(messages);
    return [...planMessages(messages.slice(0, promptEnd + conclusion.end)), ...tail];
  }
  return [
    ...prompts.map((m, i) => ({m, sealedTurnHead: i === 0})),
    {turn: {items: process, plan: processPlan,
            key: turnKey(messages, finalBlock), hasConclusion: !!conclusion,
            inferred: !!conclusion?.inferred,
            interrupted: !!conclusion?.interrupted},
     open: !S.compactTurns},
    ...planMessages(images),
    ...planMessages(finalBlock),
    ...tail,
  ];
}

function planTurn(messages, options = {}) {
  if (!messages.length || !isTurnStart(messages[0])) {
    return planMessages(messages, {openTail: options.openTail});
  }
  // Claude 会把同一次含文字/图片的 user 记录拆成多个规范化气泡。相邻且
  // turn_id 相同的部分是一份输入，全部留在顶层，不能把图片折进“过程”。
  // Agy 同一 USER_INPUT 步骤附带的 USER_SETTINGS_CHANGE（如模型切换）同样属于
  // 本轮输入头，保留在顶层时间线，不收进折叠的“本轮过程”。
  let promptEnd = 1;
  while (promptEnd < messages.length
         && ((isTurnStart(messages[promptEnd]) && sameNativeTurn(messages[0], messages[promptEnd]))
             || isTurnSettingsNotice(messages[promptEnd]))) promptEnd++;
  return planTurnSegment(messages, promptEnd, options);
}

/** 历史缺口两侧会分别调用，绝不跨缺口猜轮次。answer 是代理提问的回答，
 *  留在同一轮过程内；只有真正的 user/user·subagent 开新轮。 */
const backendPresentation = new WeakMap();
function rememberPresentation(messages, presentation) {
  if (presentation?.version !== 1 || !Array.isArray(messages)) return;
  for (const span of presentation.spans || []) {
    const binding = {messages, span};
    for (let index = span.start; index < span.end; index++) {
      if (messages[index]) backendPresentation.set(messages[index], {binding, index});
    }
  }
}

function backendPlan(messages, {tailComplete = false, foldTail = tailComplete, openTail = false} = {}) {
  if (!messages.length) return [];
  const first = backendPresentation.get(messages[0]);
  if (!first) return null;
  const {binding} = first, indices = new Set();
  if (binding.invalid) return null;
  let last = -1;
  for (const message of messages) {
    const row = backendPresentation.get(message);
    if (row?.binding !== binding || row.index <= last) return null;
    last = row.index; indices.add(last);
  }
  if (last + 1 < binding.span.end && !isTurnStart(binding.messages[last + 1])) return null;
  const wire = binding.span[tailComplete ? 'complete' : foldTail ? 'fold' : 'active'];
  if (!Array.isArray(wire)) return null;
  let partial = false;
  const message = entry => {
    const original = binding.messages[entry.index];
    return entry.result != null || entry.silent ? {...original,
      ...(entry.result != null ? {result: binding.messages[entry.result]} : {}),
      ...(entry.silent ? {silent: true} : {})} : original;
  };
  const hydrate = plan => plan.flatMap(p => {
    if (p.m) {
      if (!indices.has(p.m.index)) return [];
      if (p.m.result != null && !indices.has(p.m.result)) { partial = true; return []; }
      return [{m: message(p.m), sealedTurnHead: p.sealedTurnHead}];
    }
    const members = p.g ? p.g.flatMap(m => [m.index, ...(m.result != null ? [m.result] : [])]) : p.turn.items;
    const included = members.filter(index => indices.has(index)).length;
    if (!included) return [];
    if (included !== members.length) {partial = true; return [];}
    if (p.g) return [{g: p.g.map(message), open: !!p.tail && openTail}];
    return [{turn: {...p.turn, items: p.turn.items.map(index => binding.messages[index]),
      plan: hydrate(p.turn.plan)}, open: !S.compactTurns}];
  });
  const result = hydrate(wire);
  return partial ? null : result;
}

function planTurns(messages, options = {}) {
  return backendPlan(messages, options) || planTurnsLocal(messages, options);
}

function planTurnsLocal(msgs, {
  openTail = false, tailComplete = false, foldTail = tailComplete,
} = {}) {
  const out = [];
  let start = msgs.findIndex(isTurnStart);
  // 窗口缺口可能截在一轮正中：缺口前的尾段可以折叠，但不能据此猜结论；
  // 缺口后的前缀若被下一条 user 封口，也按无输入的历史过程片段处理。
  if (start < 0) {
    return planTurnSegment(msgs, 0, {
      complete: tailComplete, foldable: foldTail, openTail,
    });
  }
  out.push(...planTurnSegment(msgs.slice(0, start), 0, {
    complete: true, foldable: true,
  }));
  while (start < msgs.length) {
    let next = start + 1;
    while (next < msgs.length && isTurnStart(msgs[next])
           && sameNativeTurn(msgs[start], msgs[next])) next++;
    while (next < msgs.length && !isTurnStart(msgs[next])) next++;
    const historical = next < msgs.length;
    out.push(...planTurn(msgs.slice(start, next), {
      complete: historical || tailComplete,
      foldable: historical || foldTail,
      openTail: !historical && openTail,
    }));
    start = next;
  }
  return out;
}

function buildPlan(box, plan, before, buildGroup = groupNode) {
  const built = [];
  for (let i = 0; i < plan.length; i++) {
    const p = plan[i];
    const n = p.gap ? historyGapNode(p.gap)
      : (p.turn ? turnProcessNode(p.turn, p.open, buildGroup)
        : (p.g ? buildGroup(p.g, p.open) : msgNode(p.m)));
    // 整页渲染出来的已折叠回合已经封口。后续只带 activity 的 SSE 不应
    // 再把它拆掉重建；否则搜索时刚自动展开并高亮的懒加载正文会被替换掉。
    if (p.sealedTurnHead || (p.m && isTurnStart(p.m) && plan[i + 1]?.turn)) {
      n._turnSealed = true;
    }
    if (p.m?.turn_id != null) n.dataset.turnId = String(p.m.turn_id);
    before ? box.insertBefore(n, before) : box.appendChild(n);
    built.push(n);
  }
  return built;
}

function trailingToolNodes(box, before = null) {
  before ||= box.querySelector(':scope > #conversation-question.hidden');
  const nodes = [];
  let node = before ? before.previousElementSibling : box.lastElementChild;
  while (node && Array.isArray(node._toolItems)) {
    nodes.unshift(node);
    node = node.previousElementSibling;
  }
  return nodes;
}

function trailingGroupOpenState(trailing) {
  return {
    userOpened: trailing.some(node => node._userOpened),
    wasOpen: trailing.some(node => node.matches('.grp') && !node.classList.contains('folded')),
  };
}

function restoreGroupOpen(nodes, {userOpened = false} = {}) {
  if (!userOpened) return;
  for (const node of nodes) {
    if (node.matches?.('.grp')) { node._userOpened = true; node._open?.(); }
  }
}

/** 增量批次可能把同一段工具输出切开。把现有尾段取回来一起规划，保证它们
 *  仍是一组；一旦本批出现普通消息，这个尾段立即变成已完成的折叠组。
 *  用户亲手展开过的组不能因为后续工具结果或封口而被拆掉重建成折叠态。 */
function appendMessages(box, msgs, before = null, { openTail = false } = {}) {
  // An empty question slot is UI scaffolding, not a break in consecutive tools.
  before ||= box.querySelector(':scope > #conversation-question.hidden');
  let rest = [...msgs];
  const trailing = trailingToolNodes(box, before);
  let lead = 0;
  while (lead < rest.length && isGroupableTool(rest[lead])) lead++;
  const built = [];
  if (trailing.length) {
    const extra = rest.slice(0, lead);
    const combined = [...trailing.flatMap(node => node._toolItems), ...extra];
    const onlyTools = lead === rest.length;
    const {userOpened, wasOpen} = trailingGroupOpenState(trailing);
    const keepOpen = onlyTools && (openTail || wasOpen || userOpened);
    const planned = planMessages(combined, {openTail: keepOpen});
    const grp = trailing.length === 1 && trailing[0].matches('.grp') ? trailing[0] : null;
    if (grp && planned.length === 1 && planned[0].g) {
      syncGroupNode(grp, planned[0].g);
      if (userOpened) grp._open?.();
      if (userOpened) grp._userOpened = true;
      built.push(grp);
    } else {
      const anchor = before || trailing[trailing.length - 1].nextElementSibling;
      trailing.forEach(node => node.remove());
      const nodes = buildPlan(box, planned, anchor);
      restoreGroupOpen(nodes, {userOpened});
      built.push(...nodes);
    }
    rest = rest.slice(lead);
  }
  built.push(...buildPlan(box, planMessages(rest, {openTail}), before));
  return built;
}

function sealToolTail(box) {
  const trailing = trailingToolNodes(box);
  if (!trailing.length) return [];
  if (trailing.length === 1 && trailing[0].matches('.grp')) {
    if (!trailing[0]._userOpened) trailing[0]._fold?.();
    return trailing;
  }
  const items = trailing.flatMap(node => node._toolItems);
  if (items.length < GROUP_MIN) return trailing;
  const {userOpened} = trailingGroupOpenState(trailing);
  const anchor = trailing[trailing.length - 1].nextElementSibling;
  trailing.forEach(node => node.remove());
  const nodes = buildPlan(box, planMessages(items), anchor);
  restoreGroupOpen(nodes, {userOpened});
  return nodes;
}

function lastRawTurn(messages) {
  const start = messageIndex(messages).turnStart;
  return start < 0 ? [] : messages.slice(start);
}

function lastRenderedTurnStart(box) {
  const children = [...box.children];
  for (let i = children.length - 1; i >= 0; i--) {
    const node = children[i];
    if (!node.matches?.('.msg') || !TURN_START_ROLES.has(node.dataset.role)) continue;
    // 同一原生 user 记录可能是相邻的“文字 + 图片”多个气泡；重建回合时
    // 从第一块开始移除，避免把文字留在旧 DOM、图片再复制一份。
    let head = node, j = i;
    const turnId = node.dataset.turnId;
    while (turnId && j > 0) {
      const k = j - 1;
      const previous = children[k];
      if (!previous?.matches?.('.msg')
          || !TURN_START_ROLES.has(previous.dataset.role)
          || previous.dataset.turnId !== turnId) break;
      head = previous;
      j = k;
    }
    return head;
  }
  return null;
}

const isConversationTailNode = node => node?.id === 'activity'
  || node?.classList?.contains('live-question');

/** 增量期间先按现有方式铺开活动回合；final/idle 到达后只重建最后一轮。
 *  用户正在上翻时延迟封口，避免阅读中的内容突然从脚下消失。 */
function sealTurnTail(box, entry, {defer = true} = {}) {
  if (!box || !entry?.msgs?.length) return false;
  const index = messageIndex(entry.msgs);
  if (['working', 'waiting'].includes(entry.activity?.state) && !index.tailHasFinal) return false;
  const raw = lastRawTurn(entry.msgs);
  if (!raw.length) {
    if (entry.activity?.state !== 'working') sealToolTail(box);
    return false;
  }
  const state = entry.activity?.state;
  const tailComplete = (state && !['working', 'waiting'].includes(state))
    || (!entry.activity && !S.live.has(entry.meta?.uid));
  const plan = planTurn(raw, {complete: tailComplete, openTail: state === 'working'});
  if (!plan.some(item => item.turn)) {
    if (state !== 'working') sealToolTail(box);
    return false;
  }
  const start = lastRenderedTurnStart(box);
  if (!start || start._turnSealed) return false;
  if (defer && !messageScrollState(box).stick) {
    box._turnSealPending = true;
    return false;
  }
  let anchor = start;
  while (anchor && !isConversationTailNode(anchor)) anchor = anchor.nextElementSibling;
  for (let node = start; node && node !== anchor;) {
    const next = node.nextElementSibling;
    node.remove();
    node = next;
  }
  const built = buildPlan(box, plan, anchor);
  const rebuiltStart = built.find(node => TURN_START_ROLES.has(node.dataset?.role));
  if (rebuiltStart) rebuiltStart._turnSealed = true;
  built.forEach(markMatches);
  if (S.term) updateMatchNav();
  box._turnSealPending = false;
  settle(box);
  return true;
}

function flushPendingTurnSeal(box) {
  if (!box?._turnSealPending || box !== $('#msgs')) return;
  box._turnSealPending = false;
  const entry = cache.get(viewKey(S.sel, S.agent));
  if (!entry) return;
  // 离开底部期间可能完成了不止一轮；此时用户已经主动回到底部，整页按缓存
  // 重新规划可一次补齐所有轮次，并仍然停在最新结论。
  renderSession(entry.meta, entry.msgs, entry.activity, {startWatch: false});
}

// 折叠工具组只显示语义提纲，不显示角色/时间 header。
function addFoldPreview(n, text, aria) {
  const preview = el('div', 'fold-preview');
  const toggle = el('button', 'fold-toggle');
  toggle.type = 'button';
  toggle.title = `展开${aria}`;
  toggle.setAttribute('aria-label', toggle.title);
  toggle.setAttribute('aria-expanded', 'false');
  const peek = el('span', 'peek');
  peek.textContent = text;
  preview.append(toggle, peek);
  n.appendChild(preview);
  return preview;
}

function addAction(n) {
  const action = el('button', 'more disclosure');
  action.type = 'button';
  action.hidden = true;
  n.appendChild(action);
  return (label, fn, expanded = null) => {
    action.hidden = !label;
    action.textContent = label || '';
    action.onclick = fn || null;
    if (label) {
      action.title = label;
      action.setAttribute('aria-label', label);
    } else {
      action.removeAttribute('title');
      action.removeAttribute('aria-label');
    }
    if (expanded === null) action.removeAttribute('aria-expanded');
    else action.setAttribute('aria-expanded', String(expanded));
  };
}

// 长输出默认显示可滚动的末尾；展开后完整铺开。
const OUT_LINES = 8;
const OUT_CHARS = 1600;
function outputStats(t) {
  const body = String(t || '').replace(/\n+$/, '');
  return { lines: body ? body.split('\n').length : 0, chars: String(t || '').length };
}

function toolOutputPath(m) {
  const name = String(m?.name || '').toLowerCase();
  if (!/(?:^|[_:./-])(?:read|read_file|notebookread|open)$/.test(name)) return '';
  const raw = String(m?.text || '');
  try {
    const value = JSON.parse(raw);
    for (const key of ['file_path', 'path', 'filename']) {
      if (typeof value?.[key] === 'string') return value[key];
    }
  } catch { /* 某些适配器传的是 Python repr 或纯命令，继续用文本提取 */ }
  const field = raw.match(/["'](?:file_path|path|filename)["']\s*[:=]\s*["']([^"']+)["']/);
  if (field) return field[1];
  const summary = String(m?.summary || '');
  const match = summary.match(/(?:^|\s)([.~\w/-]+\.[A-Za-z0-9]+)(?=\s|$|[,:;)]|$)/);
  return match?.[1] || '';
}

function clearSyntaxPaint(node) {
  delete node.dataset.syntaxDone;
  delete node.dataset.detected;
  delete node.dataset.codeLanguage;
  delete node.dataset.syntaxLanguages;
  node.classList.remove('hljs');
  for (const cls of [...node.classList]) if (cls.startsWith('language-')) node.classList.remove(cls);
}

function setToolOutput(pre, text) {
  clearSyntaxPaint(pre);
  pre.textContent = text;
  paintToolOutputDiff(pre);
  paintSyntax(pre);
}

function toolWrapButton(pre) {
  pre.classList.add('wrap');
  const button = el('button', 'tool-wrap on', '保持原行');
  button.type = 'button';
  button.setAttribute('aria-pressed', 'true');
  button.onclick = () => {
    const on = pre.classList.toggle('wrap');
    button.classList.toggle('on', on);
    button.setAttribute('aria-pressed', String(on));
    button.textContent = on ? '保持原行' : '自动换行';
    if (pre.matches(BUBBLE_SCROLL_PREVIEW)) queueScrollFade(pre);
  };
  return button;
}

// Only a real text caret/selection opts a bubble into nested vertical scrolling.
// Keep history read-only: never use contenteditable to manufacture a caret.
let textScrollBubble = null;
const textScrollOwner = node => (node?.nodeType === Node.ELEMENT_NODE ? node : node?.parentElement)
  ?.closest('.event-detail-body, .tool-entry, .file-change-card, .msg, .sdk-queued');
function setTextScrollBubble(bubble) {
  if (bubble === textScrollBubble) return;
  textScrollBubble?.classList.remove('text-scroll-active');
  textScrollBubble = bubble;
  textScrollBubble?.classList.add('text-scroll-active');
}
document.addEventListener('selectionchange', () => {
  const selection = getSelection();
  const focused = document.activeElement;
  if (!selection?.rangeCount || focused?.matches('input, textarea, [contenteditable="true"]')) {
    setTextScrollBubble(null);
    return;
  }
  const bubble = textScrollOwner(selection.anchorNode);
  setTextScrollBubble(bubble && bubble === textScrollOwner(selection.focusNode) ? bubble : null);
});
document.addEventListener('pointerdown', event => {
  if (textScrollOwner(event.target) !== textScrollBubble) setTextScrollBubble(null);
}, true);
document.addEventListener('focusin', event => {
  if (event.target.matches('input, textarea, [contenteditable="true"]')) setTextScrollBubble(null);
});

const BUBBLE_SCROLL_PREVIEW = '.content-preview, .tool-out, .event-detail-body, .sdk-queued > .mb';
const pendingScrollFades = new Set();
function queueScrollFade(body) {
  if (!body) return;
  if (!pendingScrollFades.size) requestAnimationFrame(() => {
    // Read all scrollports before changing styles. Content can grow without
    // resizing the scrollport, so also refresh on content and wrap changes.
    const edges = [];
    for (const preview of pendingScrollFades) {
      if (!preview.isConnected) continue;
      const height = preview.clientHeight;
      const top = preview.scrollTop;
      const bottom = preview.scrollHeight - height - top;
      const startFade = height && top > 1;
      const endFade = height && bottom > 1;
      edges.push([preview, startFade ? (endFade ? 'top bottom' : 'top') : (endFade ? 'bottom' : '')]);
    }
    pendingScrollFades.clear();
    for (const [preview, fade] of edges) {
      if (fade) {
        if (preview.dataset.scrollFade !== fade) preview.dataset.scrollFade = fade;
      } else if (preview.hasAttribute('data-scroll-fade')) {
        preview.removeAttribute('data-scroll-fade');
      }
    }
  });
  pendingScrollFades.add(body);
}
document.addEventListener('scroll', event => {
  if (event.target.matches?.(BUBBLE_SCROLL_PREVIEW)) queueScrollFade(event.target);
}, {capture: true, passive: true});

const pendingPreviewTails = new Set();
let previewTailFrame = null, previewTailTimestamp = null;
function schedulePreviewTails() {
  if (previewTailFrame !== null || !pendingPreviewTails.size) return;
  previewTailFrame = requestAnimationFrame(timestamp => {
    previewTailFrame = null;
    if (!pendingPreviewTails.size) return;
    if (timestamp === previewTailTimestamp) { schedulePreviewTails(); return; }
    previewTailTimestamp = timestamp;
    scrollPreviewsToTail();
  });
}

function queuePreviewTail(body) {
  if (!body) return;
  body.dataset.tailPending = 'true';
  pendingPreviewTails.add(body);
  schedulePreviewTails();
}

function scrollPreviewsToTail() {
  if (!pendingPreviewTails.size) return;
  const ready = [];
  for (const pre of pendingPreviewTails) {
    if (!pre.dataset.tailPending) {
      pendingPreviewTails.delete(pre);
      continue;
    }
    if (!pre.isConnected) {
      if (pre.getRootNode().nodeType !== Node.DOCUMENT_FRAGMENT_NODE) pendingPreviewTails.delete(pre);
      continue;
    }
    if (!pre.clientHeight) continue;
    ready.push([pre, pre.scrollHeight]);
  }
  for (const [pre, scrollHeight] of ready) {
    pre.scrollTop = scrollHeight;
    delete pre.dataset.tailPending;
    pendingPreviewTails.delete(pre);
    queueScrollFade(pre);
  }
}
// A preview can first become visible when its enclosing tool/turn is opened.
document.addEventListener('click', schedulePreviewTails);

// Keep vertical breathing room outside the scrolling text viewport.
function toolTextFrame(pre) {
  const frame = el('div', 'tool-text-frame' + (pre.classList.contains('err') ? ' err' : ''));
  frame.appendChild(pre);
  return frame;
}

function eventDetailFrame(body) {
  const frame = el('div', 'event-detail-frame');
  frame.appendChild(body);
  return frame;
}

function addClippedPre(entry, cls, text, codePath = '', streaming = false) {
  const pre = el('pre', cls);
  if (codePath) pre.dataset.codePath = codePath;
  if (streaming) { initToolStream(pre); appendToolStream(pre, text); }
  else setToolOutput(pre, text);
  entry.appendChild(toolTextFrame(pre));
  const actions = el('div', 'tool-out-actions');
  actions.appendChild(toolWrapButton(pre));
  entry.appendChild(actions);
  if (text.length > OUT_CHARS || outputStats(text).lines > OUT_LINES) addToolExpansion(pre, actions);
  return pre;
}

function addToolExpansion(pre, actions) {
  const expandLabel = '展开全文';
  pre.classList.add('collapsed-output');
  queuePreviewTail(pre);
  const more = el('button', 'more', expandLabel);
  let expanded = false;
  more.onclick = () => {
    expanded = !expanded;
    pre.classList.toggle('collapsed-output', !expanded);
    if (!expanded) queuePreviewTail(pre);
    more.textContent = expanded ? '收起' : expandLabel;
    more.setAttribute('aria-expanded', String(expanded));
  };
  more.setAttribute('aria-expanded', 'false');
  actions.appendChild(more);
}

function toolEntry(m) {
  const entry = el('div', 'tool-entry');
  entry.dataset.role = m.role;
  if (m.counted === false) entry.dataset.counted = 'false';
  if (m.role !== 'tool') {
    // 落单的工具输出(没配到调用): 保持独立块
    if (!appendAgyOutputPreview(entry, m)) {
      if (m.name) {
        entry.classList.add('tool-result-card');
        const head = el('div', 'tool-head');
        head.appendChild(el('code', '', m.name));
        entry.appendChild(head);
      }
      addClippedPre(entry, 'tool-out' + (m.error ? ' err' : ''),
                    m.text, toolOutputPath(m));
    }
    if (m.media?.length) entry.insertAdjacentHTML('beforeend', mediaGallery(m.media, m.media_more));
    entry.insertAdjacentHTML('beforeend', nativeFileLinks(m.native_files));
    return entry;
  }
  // 摘要是可选文本；只有独立按钮切换参数，拖选/双击不触发折叠。
  const head = el('div', 'tool-head');
  head.innerHTML = `<code>${esc(m.summary || m.name || 'tool')}</code>`
    + (m.name && m.summary ? `<span class="tool-meta">${esc(m.name)}</span>` : '');
  const headCode = head.querySelector(':scope > code');
  const toggle = el('button', 'tool-toggle');
  toggle.type = 'button';
  if (m.native_type === 'PLANNER_RESPONSE' && m.call_id) {
    const native = m.result?.ts || m.tool_ts;
    const stamp = native || m.tool_received_at;
    const date = new Date(stamp);
    if (Number.isFinite(date.getTime())) {
      const time = el('time', 'tool-meta message-time', ConversationUI.messageTimeFormatter.format(date));
      time.dateTime = date.toISOString();
      time.title = `${native ? '原生步骤创建时间' : '后台接收时间'} · 本地时间 · ${stamp}`;
      head.appendChild(time);
    }
  }
  head.appendChild(toggle);
  if (/^\s*(?:\$|❯)\s+/.test(m.summary || '')) headCode.classList.add('tool-command');
  paintSyntax(head);
  entry.appendChild(head);
  if (m.changes_unavailable_reason) {
    entry.appendChild(el('div', 'tool-change-warning tool-meta',
      `未生成文件差异：${m.changes_unavailable_reason}；可展开原始参数查看。`));
  }
  const args = el('pre', 'tool-args');
  const argsFrame = toolTextFrame(args);
  args.hidden = !!m.summary;   // 识别不了的工具直接铺参数, 不藏
  const argsActions = el('div', 'tool-out-actions');
  argsActions.appendChild(toolWrapButton(args));
  const closeArgs = el('button', 'tool-args-close', '收起参数');
  closeArgs.type = 'button';
  closeArgs.hidden = args.hidden;
  let painted = false;
  const paintArgs = () => { if (!painted) { args.textContent = m.text; painted = true; } };
  const setArgsOpen = open => {
    if (open) paintArgs();
    args.hidden = argsFrame.hidden = !open;
    closeArgs.hidden = !open;
    argsActions.hidden = !open;
    entry.classList.toggle('args-open', open);
    toggle.setAttribute('aria-expanded', String(open));
    toggle.title = toggle.ariaLabel = open ? '收起原始参数' : '展开原始参数';
  };
  if (!args.hidden) paintArgs();
  toggle.onclick = () => setArgsOpen(args.hidden);
  closeArgs.onclick = () => setArgsOpen(false);
  entry.appendChild(argsFrame);
  argsActions.appendChild(closeArgs);
  entry.appendChild(argsActions);
  setArgsOpen(!args.hidden);
  if (m.media?.length) entry.insertAdjacentHTML('beforeend', mediaGallery(m.media, m.media_more));
  entry.insertAdjacentHTML('beforeend', nativeFileLinks(m.native_files));
  appendToolResult(entry, m.result, m);
  // A live Agy step joined to history can arrive before it has any output.
  if (!m.result && (m.native_type === 'PLANNER_RESPONSE' || String(m.id || '').startsWith('agy:'))
      && m.status === 'in_progress')
    entry.appendChild(el('div', 'tool-status', '运行中…'));
  return entry;
}

// Native protocol headers remain available in a closed disclosure; the useful
// output gets the same eight-line preview as every other tool result.
function appendAgyOutputPreview(entry, m) {
  if (m.native_type !== 'GENERIC') return false;
  const text = String(m.text || '').replace(/\r\n/g, '\n');
  const header = text.match(/^Created At: ([^\n]+)\nCompleted At: ([^\n]+)\n/);
  if (!header || !header.slice(1).every(stamp => Number.isFinite(Date.parse(stamp)))) return false;
  const rest = text.slice(header[0].length);
  let output = '', label = '', codePath = '';
  const command = rest.match(/^\nThe command exited with code (-?\d+)\.\nOutput:\n?/);
  const file = rest.match(/^File Path: `([^`\n]+)`\nTotal Lines: (\d+)\nTotal Bytes: (\d+)\nShowing lines (\d+) to (\d+)\nThe following code has been modified to include a line number before every line, in the format: <line_number>: <original_line>\. Please note that any changes targeting the original code should remove the line number, colon, and leading space\.\n/);
  if (command && Number.isInteger(m.exit_code) && +command[1] === m.exit_code) {
    output = rest.slice(command[0].length);
    label = `${m.error ? '✗ 出错' : '✓ 完成'} · exit ${m.exit_code}`;
  } else if (file) {
    output = rest.slice(file[0].length);
    codePath = file[1];
    let filename = codePath.split('/').pop();
    try { filename = decodeURIComponent(filename); } catch { /* 保留原始文件名 */ }
    label = `文件内容 · ${filename} · 行 ${file[4]}–${file[5]} / ${file[2]}`;
  } else return false;
  const status = el('div', 'tool-status' + (m.error ? ' err' : ''), label);
  if (codePath) status.title = codePath;
  entry.appendChild(status);
  if (output.trim()) addClippedPre(entry, 'tool-out' + (m.error ? ' err' : ''), output, codePath);
  const raw = el('details', 'event-details');
  raw.appendChild(el('summary', '', '原始记录'));
  raw.ontoggle = () => {
    if (raw.open && !raw.querySelector('pre')) {
      const body = el('div', 'event-detail-body');
      raw.appendChild(eventDetailFrame(body));
      addClippedPre(body, 'tool-out', m.text);
    }
  };
  entry.appendChild(raw);
  return true;
}

function toolResultLabel(r, complete, stats) {
  const status = [complete ? (r.error ? '✗ 出错' : '✓ 完成') : '运行中…'];
  if (Number.isInteger(r.exit_code)) status.push(`exit ${r.exit_code}`);
  if (Number.isFinite(+r.duration_s)) status.push(formatDuration(+r.duration_s * 1000));
  status.push(stats.lines > 1 ? `${stats.lines.toLocaleString()} 行`
    : `${stats.chars.toLocaleString()} 字符`);
  return status.join(' · ');
}

function appendToolResult(entry, r, m) {
  if (!entry || !r || entry.dataset.result === '1') return;
  entry._toolComplete = ConversationUI.toolComplete({...m, result: r});
  if (r.counted !== false) entry.dataset.result = '1'; // 吸收的结果单独补入计数
  if (!appendAgyOutputPreview(entry, r)) {
    entry.appendChild(el('div', 'tool-status' + (r.error ? ' err' : ''), toolResultLabel(r, entry._toolComplete, outputStats(r.text || ''))));
    if (String(r.text || '').trim()) {
      const pre = addClippedPre(entry, 'tool-out' + (r.error ? ' err' : ''), r.text, toolOutputPath(m), m.streamOutput);
      if (m.name === 'shell') pre._outputCommand = m.text;
    }
  }
  if (r.media?.length) entry.insertAdjacentHTML('beforeend', mediaGallery(r.media, r.media_more));
  entry.insertAdjacentHTML('beforeend', nativeFileLinks(r.native_files));
}

const CHANGE_LABEL = {
  add: '新建', update: '修改', delete: '删除', edit: '修改', write: '写入',
};

function diffKind(line) {
  if (/^(diff --git |index |---|\+\+\+|\*\*\*)/.test(line)) return 'meta';
  if (line.startsWith('@@')) return 'hunk';
  if (line.startsWith('+')) return 'add';
  if (line.startsWith('-')) return 'del';
  return 'ctx';
}

function diffCodePath(lines) {
  for (const prefix of ['+++ ', '--- ']) {
    const header = lines.find(line => line.startsWith(prefix));
    if (!header) continue;
    const path = header.slice(prefix.length).split('\t', 1)[0].trim().replace(/^(?:a|b)\//, '');
    if (path && path !== '/dev/null') return path;
  }
  return '';
}

function diffCodeParts(line, kind) {
  if (kind === 'add' || kind === 'del') return {marker: line[0], source: line.slice(1)};
  if (kind === 'ctx') return {marker: line.startsWith(' ') ? ' ' : '', source: line.startsWith(' ') ? line.slice(1) : line};
  return null;
}

/** 给普通工具输出里夹带的 unified/git diff 上色；前置命令状态仍按原样显示。 */
function paintToolOutputDiff(pre) {
  if (!(pre instanceof HTMLElement) || pre.querySelector(':scope > .tool-diff-line')) return;
  const lines = pre.textContent.split('\n');
  const first = lines.findIndex(line => line.startsWith('diff --git '));
  const unified = first >= 0 ? first : lines.findIndex((line, i) =>
    line.startsWith('--- ') && lines.slice(i + 1, i + 4).some(x => x.startsWith('+++ ')));
  if (unified < 0) return;
  const path = diffCodePath(lines.slice(unified));
  const fragment = document.createDocumentFragment();
  lines.forEach((line, i) => {
    const complete = !pre._toolStream || pre._toolStream.final || i < lines.length - 1;
    fragment.appendChild(toolDiffRow(line, i >= unified ? diffKind(line) : '', complete ? path : ''));
  });
  pre.replaceChildren(fragment);
  if (pre._toolStream) pre._toolStream.diff = {path, tail: lines.at(-1)};
}

function toolDiffRow(line, kind, path) {
  const row = el('span', 'tool-diff-line');
  if (kind) row.classList.add(kind);
  const parts = path && diffCodeParts(line, kind);
  if (parts) {
    row.classList.add('code');
    row.appendChild(el('i', '', parts.marker));
    const code = el('code');
    code.textContent = parts.source || ' ';
    code.dataset.codePath = path;
    row.appendChild(code);
  } else {
    row.textContent = line || ' ';
  }
  return row;
}

function appendToolDiff(pre, delta, final) {
  const diff = pre._toolStream.diff;
  if (!final && !delta.includes('\n')) {
    if (!delta) return;
    const row = pre.lastElementChild;
    if (!diff.tail) row.textContent = '';
    diff.tail += delta;
    row.className = 'tool-diff-line ' + diffKind(diff.tail);
    row.append(delta);
    return;
  }
  const lines = (diff.tail + delta).split('\n');
  const last = pre.lastElementChild;
  const fragment = document.createDocumentFragment();
  for (let i = 0; i < lines.length; i++) {
    const line = lines[i], complete = i < lines.length - 1 || final;
    if (complete && /^(?:---|\+\+\+) /.test(line)) {
      const path = diffCodePath([line]);
      if (path && path !== '/dev/null') diff.path = path;
    }
    const row = toolDiffRow(line, diffKind(line), complete ? diff.path : '');
    fragment.appendChild(row);
    if (complete) paintSyntax(row);
  }
  last.replaceWith(fragment);
  diff.tail = lines.at(-1);
}

function diffRows(lines, path) {
  return lines.map(line => {
    const kind = diffKind(line);
    const parts = diffCodeParts(line, kind);
    const attr = parts && path ? ` data-code-path="${esc(path)}"` : '';
    return `<div class="diff-line ${kind}"><i>${esc(parts?.marker ?? line[0] ?? ' ')}</i>`
      + `<code${attr}>${esc(parts?.source ?? line)}</code></div>`;
  }).join('');
}

function diffSides(change) {
  const before = [], after = [];
  for (const line of String(change.patch || '').split('\n')) {
    if (/^(---|\+\+\+|\*\*\*)/.test(line)) continue;
    if (line.startsWith('@@')) {
      before.push({ text: line, kind: 'meta' });
      after.push({ text: line, kind: 'meta' });
    } else if (line.startsWith('+')) {
      after.push({ text: line.slice(1), kind: 'add' });
    } else if (line.startsWith('-')) {
      before.push({ text: line.slice(1), kind: 'del' });
    } else {
      const text = line.startsWith(' ') ? line.slice(1) : line;
      before.push({ text, kind: 'ctx' });
      after.push({ text, kind: 'ctx' });
    }
  }
  return { before, after };
}

function sideRows(rows, unavailable, path) {
  if (unavailable) return '<div class="diff-unavailable">原内容没有记录，无法可靠还原</div>';
  return rows.map(row => {
    const attr = row.kind === 'meta' ? '' : ` data-code-path="${esc(path)}"`;
    return `<div class="diff-line ${row.kind}"><code${attr}>${esc(row.text)}</code></div>`;
  }).join('')
    || '<div class="diff-empty">（空文件）</div>';
}

function fileDiffMarkup(change, view) {
  const path = change.new_path || change.path || '';
  if (view === 'unified') {
    return `<div class="diff-unified">${diffRows(String(change.patch || '').split('\n'), path)}</div>`;
  }
  const sides = diffSides(change);
  return `<div class="diff-split">
    <section><b>修改前${change.before_complete ? '（完整）' : '（片段）'}</b>
      <div>${sideRows(sides.before, !change.before_available, change.path || path)}</div></section>
    <section><b>修改后${change.after_complete ? '（完整）' : '（片段）'}</b>
      <div>${sideRows(sides.after, !change.after_available, path)}</div></section>
  </div>`;
}

function paintInlineFileDiff(card, change, view) {
  card.dataset.diffView = view;
  for (const button of card.querySelectorAll('[data-diff-view]')) {
    const on = button.dataset.diffView === view;
    button.classList.toggle('on', on);
    button.setAttribute('aria-pressed', String(on));
  }
  const body = card.querySelector('.file-change-body');
  const views = card._diffViews ||= new Map();
  let viewNode = views.get(view);
  const cached = Boolean(viewNode);
  if (!viewNode) {
    const template = document.createElement('template');
    template.innerHTML = fileDiffMarkup(change, view).trim();
    viewNode = template.content.firstElementChild;
    views.set(view, viewNode);
  }
  const prev = body.firstElementChild;
  if (prev && prev !== viewNode) {
    for (const cur of prev.querySelectorAll('mark.cur')) cur.classList.remove('cur');
  }
  const wantedSearchKey = card.isConnected && S.term ? searchHighlightKey() : '';
  const staleSearch = card.isConnected && (viewNode._searchHighlightKey || '') !== wantedSearchKey;
  if (cached && staleSearch && viewNode._searchHighlightKey) {
    clearSearchAnnotations(viewNode);
  }
  if (prev !== viewNode || body.childElementCount !== 1) body.replaceChildren(viewNode);
  paintSyntax(viewNode);
  if (card.isConnected) {
    if (staleSearch) {
      if (S.term) {
        const pending = markMatches(viewNode);
        if (pending && typeof pending.then === 'function') pending.then(() => updateMatchNav());
        else updateMatchNav();
      } else {
        viewNode._searchHighlightKey = '';
        updateMatchNav();
      }
    } else if (cached && S.term && prev !== viewNode) {
      updateMatchNav();
    }
  }
  body._refreshClip?.();
}

function setInlineFileDiffWrap(card, on) {
  on = !!on;
  card.classList.toggle('diff-wrap', on);
  card.dataset.diffWrap = String(on);
  queueScrollFade(card.querySelector('.file-change-body'));
  const button = card.querySelector('[data-diff-wrap]');
  if (!button) return;
  button.classList.toggle('on', on);
  button.setAttribute('aria-pressed', String(on));
  button.textContent = on ? '原行' : '换行';
  button.title = on ? '保持 diff 原始行宽' : '长行自动换行';
}

function fileChangeNode(m) {
  const n = el('div', 'msg file-change-msg');
  n.dataset.role = 'tool';
  if (m.result && m.result.counted !== false) n.dataset.result = '1'; // 修改确认输出并入卡片
  if (m.counted === false) n.dataset.counted = 'false';
  // Agy keeps the complete native call beside the derived diff. Reuse the
  // existing summary/argument toggle so all native fields remain inspectable.
  if (m.native_type === 'PLANNER_RESPONSE') n.appendChild(toolEntry(m));
  const body = el('div', 'file-change-list');
  for (const change of m.changes) {
    const card = el('section', 'file-change-card');
    const path = change.new_path ? `${change.path} → ${change.new_path}` : change.path;
    const complete = change.before_complete || change.after_complete;
    const scope = complete ? '包含可确定的完整文件内容' : '会话只记录了修改片段';
    card.innerHTML = `<div class="file-change-head"><b title="${esc(path)}">${esc(path)}</b>
      <span class="file-change-meta"><em title="${esc(scope)}">${esc(CHANGE_LABEL[change.operation] || '修改')} · ${complete ? '完整' : '片段'}</em>
      <i class="add">+${change.added || 0}</i><i class="del">−${change.removed || 0}</i>
      <span class="file-change-toolbar" role="group" aria-label="Diff 显示选项">
        <button type="button" data-diff-view="unified" aria-pressed="true">统一</button>
        <button type="button" data-diff-view="split" aria-pressed="false">并排</button>
        <button type="button" data-diff-wrap aria-pressed="false" title="长行自动换行">换行</button>
      </span></span></div>
      <div class="file-change-body content-preview clip"></div>`;
    const diffBody = card.querySelector('.file-change-body');
    const more = el('button', 'more file-diff-more', '展开全部差异');
    more.type = 'button';
    more.hidden = true;
    more.setAttribute('aria-expanded', 'false');
    diffBody._refreshClip = () => {
      if (card.isConnected && diffBody.classList.contains('clip')) {
        more.hidden = diffBody.scrollHeight <= diffBody.clientHeight + 1;
      }
    };
    more.onclick = () => {
      const anchor = diffBody.classList.contains('clip') ? card.querySelector('.file-change-head') : more;
      mutateKeepingMessageAnchor(anchor, () => {
        const clipped = diffBody.classList.toggle('clip');
        more.textContent = clipped ? '展开全部差异' : '收起差异';
        more.setAttribute('aria-expanded', String(!clipped));
        diffBody._refreshClip();
        if (clipped) queuePreviewTail(diffBody);
      });
    };
    card.appendChild(more);
    card.querySelector('.file-change-toolbar').onclick = e => {
      const wrap = e.target.closest('button[data-diff-wrap]');
      if (wrap) {
        setInlineFileDiffWrap(card, !card.classList.contains('diff-wrap'));
        return;
      }
      const button = e.target.closest('[data-diff-view]');
      if (button) paintInlineFileDiff(card, change, button.dataset.diffView);
    };
    setInlineFileDiffWrap(card, true);
    paintInlineFileDiff(card, change, 'unified');
    queuePreviewTail(diffBody);
    body.appendChild(card);
  }
  n.appendChild(body);
  return n;
}

function turnProcessSummary(items) {
  const assistant = items.filter(isTurnAssistant).length;
  const thinking = items.filter(m => m.role === 'thinking').length;
  const calls = items.filter(m => m.role === 'tool').length;
  const orphanResults = calls ? 0 : items.filter(m => m.role === 'tool_result').length;
  const questions = items.filter(m => m.role === 'question').length;
  const changes = items.flatMap(m => Array.isArray(m.changes) ? m.changes : []);
  const paths = [...new Set(changes.map(change => change.path).filter(Boolean))];
  const added = changes.reduce((n, change) => n + (+change.added || 0), 0);
  const removed = changes.reduce((n, change) => n + (+change.removed || 0), 0);
  const errors = items.filter(m => m.error || m.result?.error || (Number.isFinite(+m.exit_code) && +m.exit_code !== 0)).length;
  const times = items.flatMap(m => {
    const value = Date.parse(m.ts || '');
    return Number.isFinite(value) ? [value] : [];
  });
  const duration = times.length > 1 ? Math.max(...times) - Math.min(...times) : 0;
  const stats = [];
  if (assistant) stats.push(`${assistant} 条进展`);
  if (thinking) stats.push(`${thinking} 段思考`);
  if (calls || orphanResults) stats.push(`🔧 ${calls || orphanResults}`);
  if (paths.length) stats.push(`修改 ${paths.length} 个文件${added || removed ? ` +${added} −${removed}` : ''}`);
  if (questions) stats.push(`${questions} 次确认`);
  if (errors) stats.push(`调用报错 ${errors}`);
  if (duration >= 1000) stats.push(formatDuration(duration));
  if (!stats.length) stats.push(`${items.length} 条记录`);
  return {stats, paths, errors};
}

/** 已完成回合的外层过程合集。折叠态只造摘要 DOM；第一次展开才渲染 Markdown、
 *  diff 和现有工具组，大会话既减少高度，也避免为不可见过程支付首屏成本。 */
function turnProcessNode(turn, initiallyOpen = false, buildGroup = groupNode) {
  const items = turn.items || [];
  const summary = turn.summary || turnProcessSummary(items);
  const n = el('div', 'msg turn-process folded');
  n.dataset.role = 'process';
  // 这是多个原始消息的虚拟容器，不能让 DOM 计数把容器本身再算一条。
  n.dataset.counted = 'false';
  if (turn.key) n.dataset.turnId = turn.key;
  n._turnItems = items;
  const toolbar = el('div', 'turn-toolbar');
  n.appendChild(toolbar);
  const preview = addFoldPreview(toolbar, '', '本轮过程');
  preview.classList.add('turn-preview');
  const toggle = preview.querySelector('.fold-toggle');
  const peek = preview.querySelector('.peek');
  peek.classList.add('turn-peek');
  const label = htmlEl('b', 'turn-label', uiIcon('process'));
  const stats = el('span', 'turn-stats');
  summary.stats.forEach(value => stats.appendChild(el('span', '', value)));
  peek.replaceChildren(label, stats);
  const nav = el('div', 'turn-nav');
  const toStart = el('button', 'turn-nav-btn turn-to-start', '↑ 开头');
  const toConclusion = el('button', 'turn-nav-btn turn-to-conclusion', '结论 ↓');
  for (const button of [toStart, toConclusion]) button.type = 'button';
  toStart.title = toStart.ariaLabel = '回到本轮过程开头';
  if (turn.interrupted) {
    n.dataset.interrupted = 'true';
    toConclusion.textContent = '末次进展 ↓';
  }
  toConclusion.title = toConclusion.ariaLabel = turn.interrupted
    ? '跳到本轮中断前的末次进展' : '跳到本轮最终结论';
  toConclusion.hidden = turn.hasConclusion === false;
  nav.append(toStart, toConclusion);
  nav.hidden = true;
  toolbar.appendChild(nav);
  const expandTitle = summary.paths.length
    ? `展开过程\n修改文件：${summary.paths.join('\n')}` : '展开过程';
  if (turn.inferred) n.dataset.inferred = 'true';
  const body = el('div', 'turn-process-body');
  body.hidden = true;
  n.appendChild(body);
  let materialized = false;
  const materialize = () => {
    if (materialized) return false;
    materialized = true;
    if (turn.materialize) { turn.materialize(); return true; }
    const plan = turn.plan || planMessages(items), generation = renderSeq;
    let offset = 0;
    const paint = () => {
      if (generation !== renderSeq && !n.isConnected) return;
      const started = performance.now(), fragment = document.createDocumentFragment();
      while (offset < plan.length && performance.now() - started < 8) {
        buildPlan(fragment, [plan[offset++]], null, buildGroup);
      }
      body.appendChild(fragment);
      if (S.term && !body.hidden && n.isConnected) { markMatches(body); updateMatchNav(); }
      if (offset < plan.length) setTimeout(paint, 0);
    };
    paint();
    return true;
  };
  const fold = () => {
    n.classList.add('folded');
    body.hidden = true;
    nav.hidden = true;
    toggle.setAttribute('aria-expanded', 'false');
    toggle.setAttribute('aria-label', '展开本轮过程');
    toggle.title = expandTitle;
  };
  const open = () => {
    materialize();
    n.classList.remove('hashit');
    n.classList.remove('folded');
    body.hidden = false;
    nav.hidden = false;
    toggle.setAttribute('aria-expanded', 'true');
    toggle.setAttribute('aria-label', '收起本轮过程');
    toggle.title = '收起过程';
    if (n.isConnected && S.term) {
      markMatches(body);
      updateMatchNav();
    }
  };
  n._fold = fold;
  n._open = open;
  const foldAtAnchor = () => mutateKeepingMessageAnchor(toolbar, fold);
  const openAtAnchor = () => mutateKeepingMessageAnchor(toolbar, open);
  toggle.onclick = () => {
    const expanded = n.classList.contains('folded');
    n._onFoldChoice?.(expanded);
    n._searchManuallyCollapsed = !expanded;
    if (expanded) openAtAnchor(); else foldAtAnchor();
  };
  toStart.onclick = () => jumpWithinConversation(n, 'start');
  toConclusion.onclick = () => {
    let target = n.nextElementSibling;
    while (target && !target.matches?.('.msg')) target = target.nextElementSibling;
    jumpWithinConversation(target);
  };
  let searchItems, searchText;
  bindSearchDisclosure(n, () => {
    if (searchItems !== n._turnItems) {
      searchItems = n._turnItems;
      searchText = searchItems.filter(m => SEARCH_ROLES.has(m.role)).map(m => m.text);
    }
    return searchText;
  }, () => !n.classList.contains('folded'), open);
  if (initiallyOpen) open(); else fold();
  return n;
}

function paintGroupPreview(peek, items, commands = null) {
  const calls = commands ? null : items.filter(m => m.role === 'tool');
  const visible = calls?.length ? calls : items;
  const length = commands?.length ?? visible.length;
  const heads = visible.slice(0, Math.min(3, length)).map(m => m.summary || m.name || 'tool');
  const hasErr = commands?.hasErr ?? items.some(m => m.result?.error || (m.role === 'tool_result' && m.error));
  if (!peek._groupPreview) {
    const count = el('span', 'group-count');
    const outline = el('span', 'group-outline');
    peek.replaceChildren(count, outline);
    peek._groupPreview = {count, outline, rows: []};
  }
  const {count, outline, rows} = peek._groupPreview;
  const agyResults = calls?.length ? items.filter(m => m.role === 'tool_result' && m.native_type === 'GENERIC').length : 0;
  const label = `🔧 ×${length}${agyResults ? ` · ${agyResults} 项结果` : ''}${hasErr ? ' ⚠' : ''}`;
  if (count.textContent !== label) count.textContent = label;
  heads.forEach((head, i) => {
    if (rows[i]?.head === head) return;
    const row = el('span');
    row.appendChild(el('i', 'group-index', `${i + 1}.`));
    row.append(' ');
    const code = el('code', /^\s*(?:\$|❯)\s+/.test(head) ? 'tool-command' : '');
    code.textContent = head;
    row.appendChild(code);
    if (rows[i]) rows[i].node.replaceWith(row);
    else outline.insertBefore(row, peek._groupPreview.rest || null);
    rows[i] = {head, node: row};
    paintSyntax(row);
  });
  while (rows.length > heads.length) rows.pop().node.remove();
  const remaining = length - heads.length;
  let rest = peek._groupPreview.rest;
  if (remaining > 0) {
    if (!rest) outline.appendChild(rest = peek._groupPreview.rest = el('span', 'group-rest'));
    const text = `… 另有 ${remaining} 项`;
    if (rest.textContent !== text) rest.textContent = text;
  } else if (rest) {
    rest.remove(); peek._groupPreview.rest = null;
  }
}

/** 同一组继续增长时复用现有 DOM，避免拆掉重建把用户展开和内部“展开全文”冲掉。 */
function syncGroupNode(n, items, equalContent = null) {
  if (n._toolsBuilding) { n._pendingToolItems = items; n._toolItems = items; return; }
  if (!n._toolsMaterialized) {
    n._toolItems = items;
    n._refreshToolTail?.();
    return;
  }
  const old = n._renderedToolItems || n._toolItems || [];
  const entries = [...n.querySelectorAll(':scope > .tool-entry')];
  const byId = new Map();
  old.forEach((m, i) => {
    if (!entries[i]) return;
    byId.set(m.call_id || `#${i}`, {m, entry: entries[i]});
  });
  const action = n.querySelector(':scope > .disclosure');
  const next = [];
  const reused = new Set();
  items.forEach((m, i) => {
    const prev = byId.get(m.call_id || `#${i}`);
    if (prev?.entry && prev.m.role === m.role && !reused.has(prev.entry)
        && (!equalContent || equalContent(prev.m, m))) {
      if (m.role === 'tool' && m.result && !prev.m.result) {
        appendToolResult(prev.entry, m.result, m);
      }
      reused.add(prev.entry);
      next.push(prev.entry);
    } else {
      const entry = toolEntry(m);
      if (m.native_type === 'PLANNER_RESPONSE' && m.call_id && prev?.m.call_id === m.call_id)
        ConversationUI.restoreToolState(entry, ConversationUI.toolState(prev.entry));
      next.push(entry);
    }
  });
  entries.forEach(entry => { if (!reused.has(entry)) entry.remove(); });
  let anchor = action;
  for (let i = next.length - 1; i >= 0; i--) {
    const entry = next[i];
    if (entry.parentElement !== n || entry.nextElementSibling !== anchor) n.insertBefore(entry, anchor);
    anchor = entry;
  }
  n._toolItems = items;
  n._renderedToolItems = items;
  n._refreshToolTail?.();
}

function groupNode(items, initiallyOpen = false, externalNodes = null) {
  // 摘要复用历史工具组；仅在消息流以工具结束时保留独立可见的尾调用。
  const n = el('div', 'msg grp' + (initiallyOpen ? '' : ' folded'));
  n.dataset.role = 'toolgroup';
  n._toolItems = items;
  const preview = addFoldPreview(n, '', '工具调用组');
  preview.classList.add('group-preview');
  const toggle = preview.querySelector('.fold-toggle');
  const peek = preview.querySelector('.peek');
  peek.classList.add('group-peek');
  n._toolsMaterialized = !!externalNodes;
  const deferredExternalTools = externalNodes?.some(node => node._sdkMaterializeTool || node._sdkReleaseToolBody);
  if (externalNodes) for (const node of externalNodes) {
    node.classList.remove('tool-active-tail');
    n.appendChild(node);
  }
  const fold = () => {
    n.classList.add('folded');
    toggle.setAttribute('aria-expanded', 'false');
    toggle.title = '展开工具调用组';
    toggle.setAttribute('aria-label', toggle.title);
  };
  let externalPaint = 0, externalOpened = false, externalTail = null;
  let commandTools = false, commandErrors = 0;
  const indexCommands = nodes => {
    commandTools = Boolean(nodes?.length && nodes.every(node => node._sdkCommand));
    commandErrors = 0;
    nodes?.forEach((node, index) => {
      node._sdkToolIndex = index;
      if (commandTools) commandErrors += Number(Boolean(n._toolItems[index].result?.error));
    });
  };
  indexCommands(externalNodes);
  const paintExternalTools = () => {
    if (externalPaint || !n.querySelector(':scope > .sdk-tool-placeholder')) return;
    const paint = () => {
      externalPaint = 0;
      if (!n.isConnected || n.classList.contains('folded')) return;
      const started = performance.now();
      for (const stub of n.querySelectorAll(':scope > .sdk-tool-placeholder')) {
        stub._sdkMaterializeTool();
        if (performance.now() - started >= 8) { paintExternalTools(); break; }
      }
    };
    externalPaint = setTimeout(paint, 0);
  };
  const open = () => {
    if (!n._toolsMaterialized) {
      n._toolsMaterialized = true;
      n._toolsBuilding = true;
      const generation = renderSeq;
      const action = n.querySelector(':scope > .disclosure');
      const pending = n._toolItems;
      let offset = 0;
      const paint = () => {
        if (generation !== renderSeq && !n.isConnected) return;
        const started = performance.now();
        const fragment = document.createDocumentFragment();
        while (offset < pending.length && performance.now() - started < 8) {
          const item = pending[offset++];
          fragment.appendChild(item === n._activeItem && n._activeEntry ? n._activeEntry : toolEntry(item));
        }
        n.insertBefore(fragment, action);
        if (offset < pending.length) setTimeout(paint, 0);
        else {
          n._toolsBuilding = false;
          n._renderedToolItems = pending;
          n._refreshToolTail?.();
          if (n._pendingToolItems) {
            const latest = n._pendingToolItems;
            n._pendingToolItems = null;
            syncGroupNode(n, latest);
          }
        }
      };
      paint();
    }
    n.classList.remove('folded');
    if (deferredExternalTools) { externalOpened = true; paintExternalTools(); }
    for (const child of n.children) resumeToolSyntax(child);
    toggle.setAttribute('aria-expanded', 'true');
    toggle.title = '收起工具调用组';
    toggle.setAttribute('aria-label', toggle.title);
  };
  n._refreshToolTail = () => {
    const all = n._toolItems;
    if (commandTools) {
      const tail = n._tailAtEnd === false ? null : n.lastElementChild;
      if (externalTail !== tail) externalTail?.classList.remove('tool-active-tail');
      externalTail = tail;
      if (tail) { tail.classList.add('tool-active-tail'); resumeToolSyntax(tail); }
      n.classList.toggle('has-active-tool', !!tail);
      const hasErr = commandErrors > Number(Boolean(tail && all.at(-1)?.result?.error));
      paintGroupPreview(peek, all, {length: all.length - Number(Boolean(tail)), hasErr});
      preview.hidden = !!tail && all.length === 1;
      return;
    }
    const observed = all.findLast(item => item.native_type === 'PLANNER_RESPONSE' && item.call_id
      && item.status === 'in_progress');
    const last = observed || all.at(-1);
    const active = !!last && (!!observed || n._tailAtEnd !== false);
    if (!n._toolsMaterialized) {
      if (!active || n._activeItem !== last) {
        n._activeEntry?.remove();
        n._activeEntry = null;
      }
      if (active && !n._activeEntry) {
        n._activeEntry = toolEntry(last);
        n.insertBefore(n._activeEntry, n.querySelector(':scope > .disclosure'));
      }
      n._activeItem = active ? last : null;
    }
    if (deferredExternalTools) {
      let tail = active ? n.lastElementChild : null;
      if (tail && tail.dataset.sdkItem === undefined) tail = tail.previousElementSibling;
      if (externalTail && externalTail !== tail && externalTail.parentElement === n) {
        externalTail.classList.remove('tool-active-tail');
        if (!externalOpened) externalTail._sdkReleaseToolBody?.();
      }
      externalTail = tail?._sdkMaterializeTool?.() || tail;
      externalTail?.classList.add('tool-active-tail');
      if (externalTail) resumeToolSyntax(externalTail);
      if (!n.classList.contains('folded')) paintExternalTools();
    } else {
      const children = [...n.children].filter(child => child.matches('.tool-entry, [data-sdk-item]'));
      const activeEntry = n._toolsMaterialized ? children[all.indexOf(last)] : n._activeEntry;
      children.forEach(child => {
        const tail = !!active && child === activeEntry;
        child.classList.toggle('tool-active-tail', tail);
        if (tail || !n.classList.contains('folded')) resumeToolSyntax(child);
      });
    }
    n.classList.toggle('has-active-tool', !!active);
    paintGroupPreview(peek, active ? all.filter(item => item !== last) : all);
    preview.hidden = active && all.length === 1;
  };
  n._syncExternalTools = (items, nodes) => {
    let changed = n._toolItems.length !== items.length || n._toolItems.some((item, index) => item !== items[index]);
    n._toolItems = items;
    indexCommands(nodes);
    const action = n.querySelector(':scope > .disclosure');
    const members = new Set(nodes);
    for (const child of [...n.children]) {
      if (child.dataset.sdkItem !== undefined && !members.has(child)) { child.remove(); changed = true; }
    }
    let before = action;
    for (let index = nodes.length - 1; index >= 0; index--) {
      const node = nodes[index];
      if (node.parentElement !== n || node.nextElementSibling !== before) {
        if (node.parentElement !== n) node.classList.remove('tool-active-tail');
        n.insertBefore(node, before);
        changed = true;
      }
      before = node;
    }
    if (changed) n._refreshToolTail();
  };
  n._appendExternalTool = node => {
    node._sdkToolIndex = n._toolItems.length;
    if (commandTools && node._sdkCommand) {
      commandErrors += Number(Boolean(node._sdkToolMessage.result?.error));
    } else commandTools = false;
    n._toolItems.push(node._sdkToolMessage);
    node.classList.remove('tool-active-tail');
    n.append(node);
    n._refreshToolTail();
  };
  n._updateExternalTool = (node, message) => {
    const index = node._sdkToolIndex;
    if (index === undefined) return false;
    if (commandTools) commandErrors += Number(Boolean(message.result?.error))
      - Number(Boolean(n._toolItems[index]?.result?.error));
    n._toolItems[index] = message;
    n._refreshToolTail();
    return true;
  };
  n._setTailAtEnd = enabled => {
    if (n._tailAtEnd === enabled) return;
    n._tailAtEnd = enabled;
    n._refreshToolTail();
  };
  n._fold = () => { fold(); n._refreshToolTail(); };
  n._open = open;
  toggle.onclick = () => {
    mutateKeepingMessageAnchor(preview, () => {
      n._userOpened = n.classList.contains('folded');
      n._userOpened ? open() : fold();
    });
  };
  fold();
  n._refreshToolTail();
  return n;
}

function safeMediaSrc(src) {
  src = String(src || '');
  if (/^\/api\/media\/[0-9a-f]{32}$/.test(src)) return appUrl(src);
  if (SessionDockCapabilities.config.media_lazy === true) return '';
  if (HUB_MODE && /^\/api\/nodes\/[0-9a-f]{32}\/api\/media\/[0-9a-f]{32}$/.test(src)) return appUrl(src);
  // Native history is untrusted: the server's local media capability does not grant
  // permission for the browser to contact URLs mentioned in that history.
  if (!SessionDockCapabilities.allows('media_remote')) return '';
  if (!/^https?:\/\//i.test(src)) return '';
  try {
    const u = new URL(src);
    return (u.protocol === 'http:' || u.protocol === 'https:') ? u.href : '';
  } catch { return ''; }
}

function lazyMediaEnabled() {
  return SessionDockCapabilities.config.media_lazy === true;
}

function mediaContinuationEnabled() {
  return SessionDockCapabilities.config.media_continuation === true;
}

// Error-only diagnostics never materialize an image body. Completed results
// are bounded/deduplicated; in-flight work owns its slot even across eviction.
const mediaDiagnostics = new Map();
let mediaDiagnosticActive = 0;

async function diagnoseMedia(path) {
  if (!lazyMediaEnabled() || !/^\/api\/media\/[0-9a-f]{32}$/.test(path)) {
    return {status: 0, message: '图片地址不可用。'};
  }
  if (mediaDiagnostics.has(path)) return mediaDiagnostics.get(path);
  if (mediaDiagnosticActive >= 4) return {status: 0, message: '图片错误诊断繁忙，请手动重试。'};
  mediaDiagnosticActive++;
  const ac = new AbortController(), timer = setTimeout(() => ac.abort(), 5000);
  const pending = (async () => {
    try {
      const response = await fetch(safeMediaSrc(path), {signal: ac.signal, cache: 'no-store',
        redirect: 'error', headers: {Accept: 'application/json'}});
      if (response.ok) {
        await response.body?.cancel();
        return {status: response.status, message: '图片读取已恢复或浏览器无法解码；请手动重试图片。'};
      }
      const result = {status: response.status, message: '图片读取失败。'};
      if (Number(response.headers.get('content-length')) > 4096) {
        await response.body?.cancel();
        return result;
      }
      if (!/^application\/json(?:;|$)/i.test(response.headers.get('content-type') || '')) {
        await response.body?.cancel();
        return result;
      }
      const reader = response.body?.getReader();
      if (!reader) return result;
      const chunks = [];
      let bytes = 0;
      try {
        for (;;) {
          const {value, done} = await reader.read();
          if (done) break;
          bytes += value.byteLength;
          if (bytes > 4096) { await reader.cancel(); return result; }
          chunks.push(value);
        }
        const buffer = new Uint8Array(bytes);
        let offset = 0;
        for (const chunk of chunks) { buffer.set(chunk, offset); offset += chunk.byteLength; }
        const detail = JSON.parse(new TextDecoder().decode(buffer));
        if (typeof detail?.error === 'string') result.message = detail.error.slice(0, 512);
      } finally { reader.releaseLock(); }
      return result;
    } catch (error) {
      return {status: 0, message: error.name === 'AbortError' ? '图片错误诊断超时，请手动重试。' : '图片请求失败，请检查连接后手动重试。'};
    } finally { clearTimeout(timer); mediaDiagnosticActive--; }
  })();
  mediaDiagnostics.set(path, pending);
  while (mediaDiagnostics.size > 128) mediaDiagnostics.delete(mediaDiagnostics.keys().next().value);
  return pending;
}

async function reloadMediaSession(view, button, notice) {
  if (!view.current()) return;
  const key = viewKey(view.uid, view.agent), entry = cache.get(key);
  if (!entry || historyPageRequests.has(key)) {
    notice.textContent = '当前历史请求尚未结束，请稍后手动重新载入。';
    return;
  }
  const observed = Object.fromEntries(['msgs','version','end','anchor','activity','meta','prompt','partial']
    .map(field => [field, entry[field]]));
  const ac = new AbortController(), timer = setTimeout(() => ac.abort(), SYNC_STALL_MS);
  const request = {key, entry, ac};
  historyPageRequests.set(key, request);
  button.disabled = true;
  try {
    const {data, bytes} = await fetchMessages(view.uid, {agent: view.agent, windowed: true, signal: ac.signal});
    if (!view.current() || cache.get(key) !== entry) return;
    if (Object.entries(observed).some(([field, value]) => entry[field] !== value)) {
      throw new Error('实时历史已更新；已保留新内容，请再次手动重新载入。');
    }
    if (!data?.reset || !data.meta || !data.version || !Array.isArray(data.messages)) {
      throw new Error('未收到有效历史窗口；当前快照保持不变。');
    }
    await applyDiff(view.uid, data, bytes, view.agent);
  } catch (error) {
    if (view.current()) notice.textContent = `重新载入失败：${error.message || '请求未完成'}。当前快照保持不变。`;
  } finally {
    clearTimeout(timer);
    button.disabled = false;
    if (historyPageRequests.get(key) === request) historyPageRequests.delete(key);
  }
}

async function mediaImageFailed(event) {
  const img = event.target;
  if (!lazyMediaEnabled() || img?.tagName !== 'IMG' || img.dataset.mediaLazy !== 'true') return;
  const path = img.dataset.mediaPath, wrapper = img.closest('.media-load');
  if (!/^\/api\/media\/[0-9a-f]{32}$/.test(path || '') || !wrapper?.isConnected
      || !$('#msgs')?.contains(wrapper)) return;
  const src = safeMediaSrc(path);
  if (img.src !== new URL(src, location.href).href) return;
  const generation = wrapper._mediaGeneration = (wrapper._mediaGeneration || 0) + 1;
  const view = {uid: S.sel, agent: S.agent, request: inflight};
  view.current = () => wrapper.isConnected && $('#msgs')?.contains(wrapper)
    && wrapper._mediaGeneration === generation && S.sel === view.uid && S.agent === view.agent
    && inflight === view.request;
  const link = img.closest('.media-link');
  link.hidden = true;
  wrapper.querySelector('.media-load-error')?.remove();
  const panel = el('span', 'media-error media-load-error');
  panel.setAttribute('role', 'status');
  const notice = el('span', '', '图片加载失败；正在读取错误说明…');
  panel.appendChild(notice);
  wrapper.appendChild(panel);
  const detail = await diagnoseMedia(path);
  if (!view.current()) return;
  notice.textContent = `图片不可用${detail.status ? `（HTTP ${detail.status}）` : ''}：${detail.message}`;
  const retry = el('button', 'media-load-retry', '重试图片');
  retry.type = 'button';
  retry.onclick = () => {
    if (!view.current()) return;
    wrapper._mediaGeneration++;
    mediaDiagnostics.delete(path);
    panel.remove();
    link.hidden = false;
    img.src = src;
  };
  panel.appendChild(retry);
  if ([404, 409].includes(detail.status)) {
    const reason = el('span', '', '图片凭据已失效或内容已变化；可手动重新载入当前会话获取新凭据。');
    const reload = el('button', 'media-load-reload', '重新载入当前会话');
    reload.type = 'button';
    reload.onclick = () => reloadMediaSession(view, reload, notice);
    panel.append(reason, reload);
  }
}

document.addEventListener('error', mediaImageFailed, true);
document.addEventListener('error', event => {
  const img = event.target;
  if (img?.tagName !== 'IMG' || img.dataset.attachmentPreview !== 'true' || img._attachmentRecovering) return;
  img._attachmentRecovering = true;
  const src = img.src, info = new URL(src);
  info.searchParams.set('mode', 'info');
  // SDK user items can precede the native history/mirror that grants a file
  // reference. Wait for that grant; never bypass it or resend the attachment.
  const recover = async () => {
    if (!img.isConnected) return;
    try {
      const response = await fetch(info, {cache: 'no-store', signal: AbortSignal.timeout(5000)});
      if (!img.isConnected) return;
      if (response.ok) {
        img.src = src;
        return;
      }
      const detail = await response.json();
      if (detail.code === 'file_not_referenced') setTimeout(recover, 1000);
    } catch { /* Keep the caption/link available for the actual file error. */ }
  };
  void recover();
}, true);
document.addEventListener('load', event => {
  const img = event.target;
  if (lazyMediaEnabled() && img?.tagName === 'IMG' && img.dataset.mediaLazy === 'true'
      && img.naturalWidth > 0) mediaDiagnostics.delete(img.dataset.mediaPath);
}, true);

function imageHtml(m, inline = false) {
  if (m?.error) {
    const reason = esc(String(m.error.message || '图片不可用'));
    return `<span class="media-error${inline ? ' inline' : ''}" role="status">图片不可用：${reason}</span>`;
  }
  const src = safeMediaSrc(m?.src);
  if (!src) return '';
  const alt = esc(m.alt || '图片');
  const w = Number.isFinite(+m.width) && +m.width > 0 ? ` width="${Math.round(+m.width)}"` : '';
  const h = Number.isFinite(+m.height) && +m.height > 0 ? ` height="${Math.round(+m.height)}"` : '';
  const lazy = lazyMediaEnabled() && m.lazy === true;
  const tracking = lazy ? ` data-media-lazy="true" data-media-path="${esc(m.src)}"` : '';
  const html = `<a class="media-link${inline ? ' inline' : ''}" href="${esc(src)}" target="_blank" rel="noopener noreferrer">
    <img loading="lazy" decoding="async" referrerpolicy="no-referrer" src="${esc(src)}" alt="${alt}"${w}${h}${tracking}>
    ${inline ? '' : `<span>${alt}</span>`}
  </a>`;
  return lazy ? `<span class="media-load${inline ? ' inline' : ''}">${html}</span>` : html;
}

// Per-message continuation: a message carries at most 16 typed
// images plus `media_more`. When it is absent, markup is unchanged.
function mediaMoreInfo(more) {
  if (!more || typeof more !== 'object' || Array.isArray(more)) return null;
  const {remaining, total, cursor} = more;
  if (!Number.isSafeInteger(remaining) || remaining <= 0 || !Number.isSafeInteger(total) || total < remaining) return null;
  if (cursor !== null && !(typeof cursor === 'string' && /^[0-9a-f]{32}$/.test(cursor))) return null;
  return {remaining, total, cursor};
}

function mediaMoreHtml(more) {
  const info = mediaContinuationEnabled() ? mediaMoreInfo(more) : null;
  if (!info) return '';
  const count = info.remaining.toLocaleString(), title = ` title="共 ${info.total.toLocaleString()} 张图片"`;
  return info.cursor
    ? `<button type="button" class="media-more" data-media-cursor="${info.cursor}"${title}>还有 ${count} 张图片，加载下一批</button>`
    : `<button type="button" class="media-more" disabled${title}>还有 ${count} 张图片暂不可加载</button>`;
}

function mediaGallery(items, more) {
  const html = (items || []).filter(x => x.gallery || !x.ref).map(x => imageHtml(x)).filter(Boolean);
  const pending = mediaMoreHtml(more);
  if (pending) html.push(pending);
  return html.length ? `<div class="media-gallery">${html.join('')}</div>` : '';
}

const mediaPageRequests = new Map();

function currentMediaPage(request) {
  return S.sel === request.uid && S.agent === request.agent
    && inflight === request.viewRequest && cache.get(request.key) === request.entry
    && request.message.media_more?.cursor === request.cursor;
}

function validateMediaPage(data, more, cursor) {
  const page = data?.page, info = mediaMoreInfo(more);
  const integer = value => Number.isSafeInteger(value) && value >= 0;
  const token = value => typeof value === 'string' && /^[0-9a-f]{32}$/.test(value);
  if (!Array.isArray(data?.media) || data.media.length > 16 || !data.media.length || !page || !info
      || !token(cursor) || page.cursor !== cursor
      || !data.media.every(item => item && typeof item === 'object' && !Array.isArray(item))
      || !['start', 'end', 'total', 'remaining'].every(key => integer(page[key]))
      || page.total !== info.total || page.start !== info.total - info.remaining
      || page.end <= page.start || page.end > page.total
      || page.end - page.start !== data.media.length
      || page.remaining !== page.total - page.end
      || (page.remaining === 0 ? page.next !== null : !token(page.next) || page.next === cursor)) {
    throw new Error('图片分页响应与当前消息不匹配；请重新载入当前会话。');
  }
  return page;
}

async function fetchMediaPage(uid, agent, cursor, signal) {
  const query = new URLSearchParams({cursor});
  if (agent) query.set('agent', agent);
  const response = await fetch(appUrl(`api/messages/${encodeURIComponent(uid)}/media-page?${query}`),
    {signal, cache: 'no-store'});
  return readStreamedPageResponse(response, 1024 * 1024);
}

function mediaPageFailure(request, button, error) {
  if (!currentMediaPage(request) || !button?.isConnected) return;
  const gallery = button.parentElement;
  gallery.querySelector('.media-page-error')?.remove();
  const notice = el('span', 'media-page-error');
  notice.setAttribute('role', 'alert');
  notice.textContent = `已加载的图片保持不变${error.status ? `（HTTP ${error.status}）` : ''}：${error.message || '图片分页读取失败。'}`;
  button.before(notice);
  button.disabled = false;
  button.textContent = '重试加载图片';
}

async function loadMediaContinuation(uid, agent, cursor, button) {
  agent = agent || null;
  const key = viewKey(uid, agent), entry = cache.get(key);
  if (!mediaContinuationEnabled() || !entry?.msgs || !/^[0-9a-f]{32}$/.test(cursor || '')) return;
  const message = entry.msgs.find(m => m?.media_more?.cursor === cursor);
  if (!message || !mediaMoreInfo(message.media_more)) return;
  const previous = mediaPageRequests.get(cursor);
  if (previous && currentMediaPage(previous)) return;
  if (previous) { previous.ac?.abort(); mediaPageRequests.delete(cursor); }
  const request = {key, uid, agent, entry, message, cursor, viewRequest: inflight};
  if (!currentMediaPage(request)) return;
  const ac = new AbortController();
  request.ac = ac;
  const timer = setTimeout(() => ac.abort(), SYNC_STALL_MS);
  mediaPageRequests.set(cursor, request);
  button.disabled = true;
  button.textContent = '正在读取图片…';
  try {
    const {data} = await fetchMediaPage(uid, agent, cursor, ac.signal);
    if (!currentMediaPage(request)) return;
    const page = validateMediaPage(data, message.media_more, cursor);
    // Only this message changes. Live cursor fields, message order and any
    // SSE tail accepted while HTTP was pending stay exactly as observed.
    message.media = [...(message.media || []), ...data.media];
    if (page.remaining) message.media_more = {remaining: page.remaining, total: page.total, cursor: page.next};
    else delete message.media_more;
    const box = $('#msgs');
    const target = button.isConnected && box?.contains(button) ? button
      : box?.querySelector(`.media-more[data-media-cursor="${cursor}"]`);
    if (!target) return;
    target.parentElement.querySelector('.media-page-error')?.remove();
    target.insertAdjacentHTML('beforebegin', data.media.map(item => imageHtml(item)).join(''));
    if (page.remaining) {
      target.dataset.mediaCursor = page.next;
      target.disabled = false;
      target.textContent = `还有 ${page.remaining.toLocaleString()} 张图片，加载下一批`;
    } else target.remove();
  } catch (error) { mediaPageFailure(request, button, error); }
  finally {
    clearTimeout(timer);
    if (mediaPageRequests.get(cursor) === request) mediaPageRequests.delete(cursor);
  }
}

document.addEventListener('click', event => {
  const button = event.target?.closest?.('.media-more');
  if (!button || button.disabled || !mediaContinuationEnabled() || !$('#msgs')?.contains(button)) return;
  event.preventDefault();
  loadMediaContinuation(S.sel, S.agent, button.dataset.mediaCursor, button);
});

let formulaLoading = null;
let formulaReady = false;
const formulaRoots = new Set();
const formulaEnds = {'$$': '$$', '\\[': '\\]', '\\(': '\\)', '$': '$'};
const formulaIgnoredTags = new Set(['SCRIPT', 'NOSCRIPT', 'STYLE', 'TEXTAREA', 'PRE', 'CODE']);

function* formulaRanges(text) {
  let open = null, depth = 0;
  const tokens = /\\[\s\S]|\$\$?|[{}]/g;
  let match;
  while ((match = tokens.exec(text))) {
    let [token] = match;
    const {index} = match;
    // Adjacent inline formulas can share a run of two dollar signs.
    if (token === '$$' && open?.close === '$' && depth <= 0 && !/\s/.test(text[index - 1])) {
      token = '$';
      tokens.lastIndex = index + 1;
    }
    if (open && token === open.close && depth <= 0) {
      const after = index + token.length;
      // A single dollar cannot close before another amount or after a space.
      // An invalid closer may be the start of the next formula.
      if (token !== '$' || (!/\s/.test(text[index - 1]) && !/\d/.test(text[after]))) {
        yield {...open, end: index, after};
        open = null;
        continue;
      }
      open = null;
    }
    const close = formulaEnds[token];
    if (!open || (open.close === '$' && depth <= 0 && close && token !== '$')) {
      if (close && (token !== '$' || (text[index + 1] && !/\s/.test(text[index + 1])))) {
        open = {start: index, body: index + token.length, close, display: token === '$$' || token === '\\['};
        depth = 0;
      }
    } else if (token === '{') depth++;
    else if (token === '}') depth--;
  }
}

function paintFormulaText(root) {
  const macros = {};
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_ELEMENT | NodeFilter.SHOW_TEXT, node => {
    if (node.nodeType === Node.TEXT_NODE) return NodeFilter.FILTER_ACCEPT;
    if (formulaIgnoredTags.has(node.tagName) || node.classList.contains('katex') || node.classList.contains('katex-error'))
      return NodeFilter.FILTER_REJECT;
    return NodeFilter.FILTER_SKIP;
  });
  let next = walker.nextNode();
  while (next) {
    const first = next;
    let last = first, text = first.data;
    next = walker.nextNode();
    while (next?.previousSibling === last) {
      last = next;
      text += last.data;
      next = walker.nextNode();
    }
    let fragment, offset = 0;
    for (const {start, body, end, after, display} of formulaRanges(text)) {
      const span = document.createElement('span');
      try {
        katex.render(text.slice(body, end), span, {
          displayMode: display, throwOnError: false, strict: 'ignore', trust: false, macros,
        });
      } catch { continue; }
      fragment ||= document.createDocumentFragment();
      fragment.append(text.slice(offset, start), span);
      offset = after;
    }
    if (!fragment) continue;
    fragment.append(text.slice(offset));
    while (last !== first) {
      const previous = last.previousSibling;
      last.remove();
      last = previous;
    }
    first.replaceWith(fragment);
  }
}

function renderFormulae(root) {
  if (!/\$|\\[([]/.test(root.textContent || '')) return;
  if (!formulaReady) {
    formulaRoots.add(root);
    if (!formulaLoading) {
      formulaLoading = Promise.all([
        SessionDockAssets.style('vendor/katex/katex.min.css'),
        SessionDockAssets.script('vendor/katex/katex.min.js'),
      ]).then(() => {
        formulaReady = true;
        const roots = [...formulaRoots];
        formulaRoots.clear();
        for (const pending of roots) {
          if (pending.isConnected || pending.getRootNode().nodeType === Node.DOCUMENT_FRAGMENT_NODE)
            paintFormulaText(pending);
        }
      }).catch(() => { formulaRoots.clear(); })
        .finally(() => { formulaLoading = null; });
    }
    return;
  }
  paintFormulaText(root);
}

function msgNode(m) {
  const node = messageBodyNode(m);
  if (!node.classList.contains('msg') || node.hidden) return node;
  const bubble = el('div', 'message-bubble');
  bubble.append(...node.childNodes);
  node.append(bubble);
  node.classList.add('message-with-header');
  const updateHeader = ConversationUI.messageHeader(node, m);
  const updateBody = node._updateMessage;
  if (updateBody) node._updateMessage = next => { updateHeader(next); updateBody(next); };
  return node;
}

function messageBodyNode(m) {
  // A complete native shell envelope is a user action, not an assistant tool
  // call. Keep its turn boundary while reusing the command/result presentation.
  if (m.role === 'user' && String(S.sel || '').startsWith('codex:') && !m.media?.length) {
    const shell = String(m.text || '').match(/^\s*<user_shell_command>\s*<command>\s*([\s\S]*?)\s*<\/command>\s*<result>\s*Exit code: (-?\d+)\s*\r?\nDuration: ([\d.]+) seconds\s*\r?\nOutput:\r?\n([\s\S]*?)\s*<\/result>\s*<\/user_shell_command>\s*$/);
    if (shell && Number.isFinite(Number(shell[3]))) {
      const n = el('div', 'msg tool-msg user-shell-command');
      n.dataset.role = 'user';
      n.appendChild(toolEntry({role: 'tool', name: 'shell', summary: `$ ${shell[1]}`, text: shell[1],
        result: {role: 'tool_result', text: shell[4], exit_code: Number(shell[2]),
          duration_s: Number(shell[3]), error: Number(shell[2]) !== 0}}));
      return n;
    }
  }
  if (m.silent) {
    const n = el('span', 'silent-tool-result');
    n.hidden = true;
    n.dataset.role = m.role;
    if (m.counted === false) n.dataset.counted = 'false';
    return n;
  }
  if (m.role === 'event') return eventNode(m);
  if (String(S.sel || '').startsWith('agy:') && m.role === 'system' && m.native_type === 'SYSTEM_MESSAGE') {
    const task = String(m.text || '').match(/^Task id "([^"\r\n]+\/(task-\d+))" finished with result:\s*Command exited with code (-?\d+)\.(?:\r?\n|$)/);
    if (task && m.system_sender === task[1]) {
      // Native task completion is independent of the SDK connection/turn.
      // Reuse the task disclosure without changing the underlying system role.
      const completed = Number(task[3]) === 0;
      const n = eventNode({event_kind: 'task', event_status: completed ? 'completed' : 'failed',
        text: `${completed ? '后台任务已完成' : '后台任务失败'} · ${task[2]} · 退出码 ${task[3]}`,
        details: m.text, details_plain: true});
      n.classList.add('native-task-notice');
      n.dataset.role = 'system';
      n.dataset.nativeType = m.native_type;
      n.title = [m.system_sender, m.system_priority, m.system_timestamp].filter(Boolean).join('\n');
      return n;
    }
  }
  if (m.role === 'system' && m.native_type === 'USER_SETTINGS_CHANGE') {
    const setting = String(m.text || '').match(/^The user changed setting `([^`]+)` from (.*?) to (.*?)\. No need to comment on this change if the user doesn't ask about it\./s);
    if (setting) {
      const label = setting[1] === 'Model Selection' ? '模型' : setting[1];
      const before = setting[2] === 'None' ? '未设置' : setting[2];
      const summary = `${label}：${before} → ${setting[3]}`;
      const n = el('div', 'msg native-settings');
      n.dataset.role = 'system';
      n.dataset.nativeType = m.native_type;
      n.dataset.counted = 'false';
      const details = el('details', 'event-details');
      const heading = el('summary', '', summary);
      heading.title = summary;
      details.appendChild(heading);
      details.ontoggle = () => {
        if (!details.open || details.querySelector('.event-detail-body')) return;
        const body = el('div', 'event-detail-body');
        body.innerHTML = md(m.text, true);
        details.appendChild(eventDetailFrame(body));
      };
      n.appendChild(details);
      return n;
    }
  }
  if (m.role === 'system' && !m.error && !m.interrupted) {
    const card = systemCardNode(m);
    if (card) return card;
  }
  if (m.changes?.length) return fileChangeNode(m);
  if (m.role === 'question') return questionNode(m);
  if (TOOL_ROLES.has(m.role)) {
    // 单发工具调用与组内同款紧凑卡片: 摘要头 + 状态 + 输出预览
    const n = el('div', 'msg tool-msg');
    n.dataset.role = m.role;
    n._toolItems = [m];
    if (m.counted === false) n.dataset.counted = 'false';
    n.appendChild(toolEntry(m));
    return n;
  }
  // 命中的消息展开且不截断, 保证高亮可见; 但设上限, 否则搜 "a" 会把整个会话全量展开
  const collapsible = !['assistant', 'assistant·subagent'].includes(m.role);
  const thinkingTitle = m.role === 'thinking' && m.text.trim() && ![m.id, m.native_id].includes('plan-1')
    ? (S.sel?.startsWith('codex:') ? '思考摘要' : '思考记录') : '';
  let long = Boolean(thinkingTitle) || (collapsible && m.text.length > CLIP);
  const n = el('div', 'msg');
  n.dataset.role = m.role;
  if (m.native_type) n.dataset.nativeType = m.native_type;
  if (m.counted === false) n.dataset.counted = 'false';
  const body = el('div', collapsible ? 'mb content-preview' : 'mb');
  const linkContext = {uid: S.sel, agent: S.agent, attachments: m.role === 'user',
    cwd: labdeskBase ? labdeskSessionCwd() : ''};
  const mdCache = {prefix: '', html: ''};
  const stableBoundary = document.createComment('');
  let plainTextNode = null;
  const plainProse = /^[\p{L}\p{N} \t]+$/u;
  const paint = full => {
    const attachmentRefs = new Set();
    const cache = full && !linkContext.attachments && !m.media?.length ? mdCache : null;
    const html = md(m.text, full, m.media, {...linkContext, attachmentRefs}, cache);
    const extras = mediaGallery(m.media?.filter(item => !attachmentRefs.has(item.ref)), m.media_more)
      + nativeFileLinks(m.native_files, linkContext);
    const keepPrefix = cache?.reused && stableBoundary.parentNode === body;
    const next = document.createElement('template');
    const advance = cache?.prefix && (!keepPrefix || cache.added);
    const nextHtml = (advance
      ? (keepPrefix ? cache.added : cache.html) + '<!--stable-->' + cache.tail
      : keepPrefix ? cache.tail : html) + extras;
    const mayHaveSyntax = nextHtml.includes('<code') || nextHtml.includes('<pre');
    const mayHaveFormula = /\$|\\[([]/.test(m.text || '');
    next.innerHTML = nextHtml;
    const oldTail = [];
    for (let node = keepPrefix ? stableBoundary.nextSibling : body.firstChild;
      node; node = node.nextSibling) oldTail.push(node);
    // Keep the completed fence and its presentation as later prose arrives.
    const retained = [];
    if (mayHaveSyntax && oldTail.length) {
      const previous = oldTail.flatMap(node => [...node.querySelectorAll?.('pre > code.code-block') || []]);
      if (previous.length) {
        next.content.querySelectorAll('pre > code.code-block').forEach((code, index) => {
          const old = previous[index];
          const preview = code.closest('sd-mermaid');
          if (!old || old.textContent !== code.textContent
              || old.dataset.codeLang !== code.dataset.codeLang
              || Boolean(old.closest('sd-mermaid')) !== Boolean(preview)) return;
          const pre = old.parentElement;
          const oldPreview = pre.closest('sd-mermaid');
          const scrollport = oldPreview?.querySelector('.mermaid-preview');
          retained.push([pre, pre.scrollLeft, pre.scrollTop]);
          if (scrollport) retained.push([scrollport, scrollport.scrollLeft, scrollport.scrollTop]);
          (preview || code.parentElement).replaceWith(oldPreview || pre);
        });
      }
    }
    if (advance) {
      const marker = [...next.content.childNodes].find(node => node.nodeType === Node.COMMENT_NODE);
      marker?.replaceWith(stableBoundary);
    }
    const published = (mayHaveFormula || mayHaveSyntax) ? [...next.content.children] : null;
    for (const node of oldTail) if (node.parentNode === body && node !== stableBoundary) node.remove();
    if (!cache?.prefix) stableBoundary.remove();
    body.append(next.content);
    for (const [pre, left, top] of retained) { pre.scrollLeft = left; pre.scrollTop = top; }
    if (published) {
      for (const node of published) {
        if (mayHaveFormula) renderFormulae(node);
        if (mayHaveSyntax) paintSyntax(node);
      }
    }
    const p = body.firstElementChild;
    plainTextNode = cache && !extras && p?.tagName === 'P' && p === body.lastElementChild
      && p.firstChild === p.lastChild && p.firstChild?.nodeType === Node.TEXT_NODE
      && plainProse.test(m.text) ? p.firstChild : null;
  };
  n.appendChild(body);
  const setAction = addAction(n);
  const thinkingAction = thinkingTitle ? n.lastElementChild : null;
  const thinkingPreview = thinkingAction && el('span', 'thinking-preview');
  if (thinkingAction) {
    thinkingAction.classList.add('thinking-disclosure');
    thinkingAction.append(el('span', 'thinking-label', thinkingTitle), thinkingPreview);
    n.prepend(thinkingAction);
  }
  let expanded = false, needsMore = long, bodyPainted = false;
  const paintThinking = () => {
    const label = `${expanded ? '收起' : '展开'}${thinkingTitle}`;
    thinkingAction.hidden = false;
    thinkingAction.onclick = expanded ? collapse : full;
    thinkingAction.setAttribute('aria-label', label);
    thinkingAction.setAttribute('aria-expanded', String(expanded));
    thinkingPreview.hidden = expanded;
    const preview = expanded ? '' : m.text.trim().split(/\r?\n/, 1)[0];
    if (thinkingPreview.textContent !== preview) thinkingPreview.textContent = preview;
    body.hidden = !expanded;
  };
  const full = (mark = true) => {
    expanded = true;
    n.classList.remove('hashit');
    body.classList.remove('clip'); paint(true); bodyPainted = true;
    if (thinkingAction) paintThinking();
    else setAction(needsMore ? '收起' : '', needsMore ? collapse : null, needsMore ? true : null);
    if (mark) n._searchManuallyCollapsed = false;
    if (mark && n.isConnected && S.term) { markMatches(n); updateMatchNav(); }
  };
  const clipped = () => {
    expanded = false;
    if (thinkingAction) {
      if (!bodyPainted) body.textContent = m.text;
      paintThinking();
    } else {
      body.classList.add('clip'); paint(true); bodyPainted = true;
      queuePreviewTail(body);
      setAction(`展开全文 (${m.text.length.toLocaleString()} 字符)`, full, false);
    }
  };
  const collapse = () => {
    n._searchManuallyCollapsed = true;
    clipped();
  };
  const searchable = collapsible && SEARCH_ROLES.has(m.role);
  if (searchable) {
    bindSearchDisclosure(n, () => m.text, () => expanded, () => full(false));
    n.toggleAttribute('data-search-disclosure', needsMore);
  }
  if (!collapsible) full(false);
  else if (long) clipped();
  else { body.classList.add('clip'); paint(true); queuePreviewTail(body); }
  body._refreshClip = () => {
    if (!body.isConnected || expanded || thinkingAction) return;
    const wasClipped = needsMore;
    needsMore = long || body.scrollHeight > body.clientHeight + 1;
    if (searchable) n.toggleAttribute('data-search-disclosure', needsMore);
    if (needsMore && !wasClipped) queuePreviewTail(body);
    body.classList.toggle('has-overflow', needsMore);
    setAction(needsMore ? `展开全文 (${m.text.length.toLocaleString()} 字符)` : '',
      needsMore ? full : null, needsMore ? false : null);
    if (needsMore && !wasClipped && searchable && S.term) markMatches(n);
  };
  const steerLabels = {
    queued: '引导已排队，等待 Kiro 处理',
    injected: '引导已注入回合',
    cleared: '引导已移出队列',
    unconfirmed: '引导处理结果待核对',
  };
  const steerState = m.steered === true && String(S.sel || '').startsWith('kiro:')
    && el('small', 'native-message-state');
  const paintSteerState = message => {
    steerState.textContent = Object.hasOwn(steerLabels, message.steer_status)
      ? steerLabels[message.steer_status] : steerLabels.unconfirmed;
  };
  if (steerState) {
    paintSteerState(m);
    n.append(steerState);
  }
  // Preserve the disclosure button and its state while SDK text keeps arriving.
  n._updateMessage = next => {
    if (steerState && next.steer_status !== m.steer_status) paintSteerState(next);
    if (next.text === m.text && JSON.stringify(next.media) === JSON.stringify(m.media)
        && JSON.stringify(next.media_more) === JSON.stringify(m.media_more)
        && JSON.stringify(next.native_files) === JSON.stringify(m.native_files)) {
      m = next;
      return;
    }
    const previousText = m.text;
    const appendedText = plainTextNode ? next.text.slice(previousText.length) : '';
    // A streamed number can complete a bare experiment ID across chunks.
    const plainAppend = plainTextNode && (!thinkingAction || expanded) && !S.term && !next.media?.length && !next.media_more
      && !next.native_files?.length && next.text.startsWith(previousText)
      && plainProse.test(appendedText) && (!linkContext.cwd || !/[ED]\d/i.test(previousText.slice(-1) + appendedText));
    m = next;
    long = Boolean(thinkingTitle) || (collapsible && m.text.length > CLIP);
    needsMore = collapsible && (needsMore || long);
    if (searchable) n.toggleAttribute('data-search-disclosure', needsMore);
    if (plainAppend) {
      const follow = body.scrollHeight - body.clientHeight - body.scrollTop < 2;
      plainTextNode.appendData(appendedText);
      if (!expanded && thinkingAction) paintThinking();
      else if (!expanded) {
        body._refreshClip();
        if (follow) queuePreviewTail(body);
      }
    } else if (expanded) full();
    else if (thinkingAction) {
      if (!bodyPainted && body.firstChild?.nodeType === Node.TEXT_NODE
          && body.firstChild === body.lastChild && m.text.startsWith(previousText)) {
        body.firstChild.appendData(m.text.slice(previousText.length));
      } else {
        if (bodyPainted) {
          bodyPainted = false;
          mdCache.prefix = '';
          mdCache.html = '';
          plainTextNode = null;
          stableBoundary.remove();
        }
        body.textContent = m.text;
      }
      paintThinking();
    } else {
      const follow = body.scrollHeight - body.clientHeight - body.scrollTop < 2;
      const top = body.scrollTop;
      paint(true); body._refreshClip();
      if (follow) queuePreviewTail(body);
      else body.scrollTop = top;
    }
  };
  if (m.interrupted) {
    n.classList.add('native-interrupted');
    const state = el('small', 'native-message-state', '已中断');
    if (m.interrupt_reason) state.title = m.interrupt_reason;
    n.appendChild(state);
  }
  if (m.role === 'system' && m.native_type) {
    const labels = {SYSTEM_MESSAGE: '系统消息', USER_SETTINGS_CHANGE: '设置变更',
      AGY_USER_METADATA: '附加信息'};
    const state = el('small', 'native-message-state', labels[m.native_type] || `附加信息 · ${m.native_type}`);
    state.title = [m.native_type, m.system_sender && `来源：${m.system_sender}`,
      m.system_priority && `优先级：${m.system_priority}`,
      m.system_timestamp].filter(Boolean).join('\n');
    n.appendChild(state);
  }
  return n;
}

const SYSTEM_ENVELOPE_LABELS = {
  'system-reminder': '系统提醒',
  'system-notice': '系统通知',
  'environment_context': '环境上下文',
  'user_instructions': '规则与指令',
  'project_instructions': '项目指令',
  'INSTRUCTIONS': '规则与指令',
  'user_info': '用户信息',
  'local-command-caveat': '本地命令',
  'local-command-stdout': '命令输出',
  'recommended_plugins': '插件提示',
  'task-notification': '任务通知',
};

function parseSystemEnvelope(text) {
  const trimmed = String(text || '').trim();
  const match = /^<([A-Za-z][A-Za-z0-9_-]*)>\r?\n?([\s\S]*?)\r?\n?<\/\1>$/.exec(trimmed);
  if (!match || !Object.hasOwn(SYSTEM_ENVELOPE_LABELS, match[1])) return null;
  const tag = match[1];
  const body = match[2].trim();
  let label = SYSTEM_ENVELOPE_LABELS[tag];
  let preview = '';
  if (tag === 'system-notice' && (/^Background job\b/i.test(body) || body.includes('<task-result'))) {
    label = '后台任务通知';
  }
  for (const line of body.split(/\r?\n/)) {
    const clean = line.trim();
    if (clean && !/^<\/?[A-Za-z][A-Za-z0-9_-]*(?:\s[^>]*)?\/?>$/.test(clean)) {
      preview = clean;
      break;
    }
  }
  return {tag, label, body, preview: preview || body.slice(0, 120)};
}

function systemCardNode(m) {
  const rawText = String(m.text || '');
  if (!rawText.trim()) return null;
  // Keep explicit error prefixes prominently expanded.
  if (/^\[(?:OMP|Agy|Claude|Codex|Grok|Kiro|Droid|CodeBuddy|OpenCode)\s*(?:错误|Error)/i.test(rawText.trim())) {
    return null;
  }
  const env = parseSystemEnvelope(rawText);
  const nativeType = m.native_type || '';
  const knownLabels = {
    SYSTEM_MESSAGE: '系统消息',
    USER_SETTINGS_CHANGE: '设置变更',
    AGY_USER_METADATA: '附加信息',
    ADDITIONAL_METADATA: '附加信息',
    branch_summary: '分支摘要',
    custom_message: env ? env.label : '系统消息',
  };
  const displayBody = env ? env.body : rawText;
  const label = nativeType
    ? (knownLabels[nativeType] || `附加信息 · ${nativeType}`)
    : (env ? env.label : '系统消息');
  const previewText = env
    ? env.preview
    : (displayBody.trim().split(/\r?\n/).find(line => line.trim()) || '').trim();

  const n = el('div', 'msg system-card');
  n.dataset.role = 'system';
  if (nativeType) n.dataset.nativeType = nativeType;
  if (m.counted === false) n.dataset.counted = 'false';
  if (env) n.dataset.systemTag = env.tag;

  const toggle = el('button', 'system-card-toggle');
  toggle.type = 'button';
  toggle.setAttribute('aria-expanded', 'false');
  const badge = el('span', 'system-card-badge native-message-state', label);
  const tip = [nativeType, m.custom_type && `类型：${m.custom_type}`, env && `<${env.tag}>`,
    m.system_sender && `来源：${m.system_sender}`,
    m.system_priority && `优先级：${m.system_priority}`,
    m.system_timestamp].filter(Boolean).join('\n');
  if (tip) badge.title = tip;
  const preview = el('span', 'system-card-preview', previewText);
  const caret = el('span', 'system-card-caret', '▸');
  caret.setAttribute('aria-hidden', 'true');
  toggle.append(badge, preview, caret);

  const body = el('div', 'mb system-card-body');
  body.hidden = true;
  body.textContent = displayBody;
  let expanded = false, painted = false;
  const linkContext = {uid: S.sel, agent: S.agent, attachments: false, cwd: labdeskBase ? labdeskSessionCwd() : ''};
  const setOpen = (open, mark = true) => {
    expanded = Boolean(open);
    toggle.setAttribute('aria-expanded', String(expanded));
    n.classList.toggle('open', expanded);
    caret.textContent = expanded ? '▾' : '▸';
    body.hidden = !expanded;
    if (expanded && !painted) {
      body.innerHTML = md(displayBody, true, m.media, linkContext);
      painted = true;
    }
    if (mark) n._searchManuallyCollapsed = !expanded;
    if (mark && expanded && n.isConnected && S.term) { markMatches(n); updateMatchNav(); }
  };
  toggle.onclick = () => setOpen(!expanded, true);
  bindSearchDisclosure(n, () => displayBody, () => expanded, () => setOpen(true, false));
  n.toggleAttribute('data-search-disclosure', true);
  n.append(toggle, body);
  n._updateMessage = next => {
    const nextEnv = parseSystemEnvelope(next.text);
    const nextBody = nextEnv ? nextEnv.body : String(next.text || '');
    preview.textContent = nextEnv
      ? nextEnv.preview
      : (nextBody.trim().split(/\r?\n/).find(line => line.trim()) || '').trim();
    if (expanded) body.innerHTML = md(nextBody, true, next.media, linkContext);
    else { body.textContent = nextBody; painted = false; }
  };
  return n;
}

function formatDuration(ms) {
  let seconds = Math.max(0, Number(ms) || 0) / 1000;
  if (seconds < 10) return `${seconds.toFixed(seconds < 1 ? 1 : 0)} 秒`;
  seconds = Math.round(seconds);
  const hours = Math.floor(seconds / 3600);
  const minutes = Math.floor((seconds % 3600) / 60);
  const rest = seconds % 60;
  return [hours ? `${hours} 小时` : '', minutes ? `${minutes} 分` : '',
          rest || (!hours && !minutes) ? `${rest} 秒` : ''].filter(Boolean).join(' ');
}

function eventNode(m) {
  if (m.event_kind === 'generated_image') {
    const node = el('div', 'generated-image');
    node.dataset.role = 'event';
    node.dataset.counted = 'false';
    node.innerHTML = mediaGallery(m.media?.map(item => ({...item, alt: m.text})), m.media_more);
    return node;
  }
  if (m.subtask_outcome && m.event_status === 'failed') {
    const n = el('div', 'msg tool-msg subtask-outcome');
    n.dataset.role = 'event';
    n.dataset.counted = 'false';
    const entry = toolEntry({role: 'tool_result', text: m.text, error: true});
    n.appendChild(entry);
    return n;
  }
  const kind = m.event_kind || 'session';
  const n = el('div', `timeline-event ${kind}${m.event_status ? ` ${m.event_status}` : ''}`);
  n.dataset.role = 'event';
  n.dataset.counted = 'false';
  if (kind === 'duration') {
    n.innerHTML = `<span>耗时 ${esc(formatDuration(m.duration_ms))}</span>`;
    return n;
  }
  const label = kind === 'recap' ? '回顾'
    : (kind === 'task' ? '任务' : (kind === 'compact' ? '上下文' : '会话'));
  n.innerHTML = `<b>${label}</b><span>${esc(m.text || '')}</span>`;
  if (m.details) {
    n.classList.add('has-details');
    const disclosure = el('details', 'event-details');
    const stats = outputStats(m.details);
    disclosure.appendChild(el('summary', '', `查看结果 · ${stats.lines.toLocaleString()} 行`));
    disclosure.ontoggle = () => {
      if (!disclosure.open || disclosure.querySelector('.event-detail-body')) return;
      const body = el(m.details_plain ? 'pre' : 'div', 'event-detail-body');
      if (m.details_plain) body.textContent = m.details;
      else {
        body.innerHTML = md(m.details, true);
        renderFormulae(body); paintSyntax(body);
      }
      disclosure.appendChild(eventDetailFrame(body));
    };
    n.appendChild(disclosure);
  }
  return n;
}

const screenMenuTextDrafts = new Map();

// Use the same question card as native history/hooks, while preserving each
// screen menu's own toggle, text, and explicit Submit/Next semantics.
function screenMenuControls(body, m, {answer, cancel, action, textAnswer}) {
  const waiting = (m.state || 'waiting') === 'waiting';
  const options = m.questions?.[0]?.options || [];
  body.querySelectorAll('[data-question-option]').forEach(button => {
    const option = options[+button.dataset.questionOption];
    button.disabled = !waiting || !option?.keys?.length;
    button.classList.toggle('selected', !!option?.selected);
    button.setAttribute('aria-pressed', String(!!option?.selected));
    button.onclick = () => answer(m.uid, +button.dataset.questionOption);
  });
  const actions = el('div', 'question-actions');
  if (m.text && typeof m.text === 'object') {
    const owner = composerDraftOwner(m.uid);
    const key = `${owner}\0${m.id}`;
    for (const saved of screenMenuTextDrafts.keys()) {
      if (saved.startsWith(`${owner}\0`) && saved !== key) screenMenuTextDrafts.delete(saved);
    }
    const form = el('form', 'question-text-form');
    const label = el('label', '', m.text.label || '回答');
    const input = el(m.text.multiline ? 'textarea' : 'input', 'question-text-input');
    if (!m.text.multiline) input.type = 'text';
    input.setAttribute('aria-label', m.text.label || '回答');
    input.value = screenMenuTextDrafts.get(key) ?? m.text.value ?? '';
    input.disabled = !waiting;
    input.oninput = () => screenMenuTextDrafts.set(key, input.value);
    const submit = el('button', 'question-submit', m.text.submit_label || '提交文字');
    submit.type = 'submit';
    submit.disabled = !waiting;
    form.onsubmit = event => {
      event.preventDefault();
      textAnswer?.(m.uid, input.value);
    };
    label.appendChild(input);
    form.append(label, submit);
    body.appendChild(form);
  }
  if (!waiting) actions.appendChild(el('small', 'question-settling', '正在处理，等待终端画面…'));
  for (const [index, item] of (m.actions || []).entries()) {
    const button = el('button', 'question-submit', item.label);
    button.type = 'button';
    button.dataset.questionAction = index;
    button.disabled = !waiting || !item.keys?.length;
    button.onclick = () => action?.(m.uid, index);
    actions.appendChild(button);
  }
  const terminal = el('button', '', '打开终端');
  terminal.type = 'button';
  terminal.onclick = () => revealNativeTerminal(m.uid);
  actions.appendChild(terminal);
  if (m.cancel_keys?.length) {
    const button = el('button', 'question-cancel', '取消');
    button.type = 'button';
    button.disabled = !waiting;
    button.onclick = () => cancel(m.uid);
    actions.appendChild(button);
  }
  body.appendChild(actions);
}

function questionNode(m, {answer = answerCliQuestion, cancel: cancelAnswer = cancelCliQuestion,
  action, textAnswer} = {}) {
  const n = el('div', 'msg question');
  n.dataset.role = 'question';
  if (m.counted === false) n.dataset.counted = 'false';
  if (m.call_id) n.dataset.callId = m.call_id;
  const live = !!m.live;
  if (live) n.classList.add('live-question');
  const promptState = m.state || 'waiting';
  if (live && promptState !== 'waiting') n.classList.add('settling');
  const body = el('div', 'mb question-body');
  const rows = Array.isArray(m.questions) && m.questions.length
    ? m.questions : [{ question: m.text, options: [] }];
  body.innerHTML = rows.map((q, i) => `
    <section class="question-item">
      ${q.header ? `<div class="question-header">${esc(q.header)}</div>` : ''}
      <div class="question-text">${esc(q.question || m.text)}</div>
      ${q.multiple ? '<div class="question-multiple">可多选</div>' : ''}
      ${(q.options || []).length ? `<div class="question-options">${q.options.map((o, j) => `
        <${live ? 'button' : 'div'} ${live ? `type="button" data-question-index="${i}" data-question-option="${j}" aria-pressed="false"` : ''}
          class="question-option"><span>${j + 1}</span><div><b>${esc(o.label)}</b>
          ${o.description ? `<small>${esc(o.description)}</small>` : ''}</div></${live ? 'button' : 'div'}>`).join('')}</div>` : ''}
    </section>`).join('');
  if (live && m.kind === 'screen_menu') {
    screenMenuControls(body, m, {answer, cancel: cancelAnswer, action, textAnswer});
  } else if (live) {
    const cli = sessiondockCli(m.source || m.uid);
    const cliName = cli?.name || 'CLI';
    const waiting = promptState === 'waiting';
    const direct = waiting && rows.length === 1 && !rows[0].multiple
      && !!rows[0].options?.length;
    const formDirect = waiting && cli?.canAnswerQuestionForm({...m, questions: rows});
    const draftKey = formDirect && m.uid && m.call_id ? `${m.uid}\0${m.call_id}` : '';
    let selections = draftKey ? questionFormDrafts.get(draftKey) : null;
    const validDraft = Array.isArray(selections) && selections.length === rows.length
      && selections.every((optionIndex, questionIndex) => optionIndex === null
        || (Number.isInteger(optionIndex) && !!rows[questionIndex]?.options?.[optionIndex]));
    if (!validDraft) {
      selections = Array(rows.length).fill(null);
      if (draftKey) {
        questionFormDrafts.delete(draftKey);
        if (questionFormDrafts.size >= 200) questionFormDrafts.delete(questionFormDrafts.keys().next().value);
        questionFormDrafts.set(draftKey, selections);
      }
    }
    let formSubmit = null;
    body.querySelectorAll('[data-question-option]').forEach(button => {
      button.disabled = !direct && !formDirect;
      const questionIndex = +button.dataset.questionIndex;
      const optionIndex = +button.dataset.questionOption;
      const selected = formDirect && selections[questionIndex] === optionIndex;
      button.classList.toggle('selected', selected);
      button.setAttribute('aria-pressed', String(selected));
      button.onclick = async () => {
        if (formDirect) {
          selections[questionIndex] = optionIndex;
          body.querySelectorAll(`[data-question-index="${questionIndex}"]`).forEach(x => {
            const selected = +x.dataset.questionOption === optionIndex;
            x.classList.toggle('selected', selected);
            x.setAttribute('aria-pressed', String(selected));
          });
          if (formSubmit) formSubmit.disabled = selections.some(x => x === null);
          return;
        }
        body.querySelectorAll('button').forEach(x => { x.disabled = true; });
        button.classList.add('submitting');
        const ok = await answer(m.uid, optionIndex);
        if (!ok) body.querySelectorAll('button').forEach(x => { x.disabled = false; });
      };
    });
    const actions = el('div', 'question-actions');
    if (!waiting) {
      actions.appendChild(el('small', 'question-settling',
        promptState === 'cancelled' ? `正在取消，等待 ${cliName} 记录…`
          : `答案已提交，等待 ${cliName} 记录…`));
    } else if (formDirect) {
      actions.appendChild(el('small', '', '请为每题选择一个答案'));
      formSubmit = el('button', 'question-submit', '提交答案');
      formSubmit.type = 'button';
      formSubmit.disabled = selections.some(x => x === null);
      formSubmit.onclick = async () => {
        body.querySelectorAll('button').forEach(x => { x.disabled = true; });
        formSubmit.classList.add('submitting');
        const ok = await answerCliQuestionForm(m.uid, selections);
        if (!ok) {
          body.querySelectorAll('[data-question-option]').forEach(
            x => { x.disabled = false; });
          formSubmit.disabled = selections.some(x => x === null);
          terminal.disabled = false;
          cancel.disabled = false;
        }
      };
      actions.appendChild(formSubmit);
    } else if (!direct) {
      actions.appendChild(el('small', '', '多选或多题请在原生终端回答'));
    }
    const terminal = el('button', '', '打开终端');
    terminal.type = 'button';
    terminal.onclick = () => revealNativeTerminal(m.uid);
    const cancel = el('button', 'question-cancel', '取消');
    cancel.type = 'button';
    cancel.disabled = !waiting;
    cancel.onclick = () => cancelAnswer(m.uid);
    actions.append(terminal, cancel);
    body.appendChild(actions);
  }
  n.appendChild(body);
  return n;
}

function renderConversationBalances(holder, quota) {
  const balances = (quota?.buckets || []).filter(bucket =>
    bucket.id === 'credits' || bucket.id?.endsWith(':credits'));
  for (const bucket of quota?.buckets || []) {
    const credits = bucket.id === 'credits' || bucket.id?.endsWith(':credits');
    const cards = bucket.id === 'reset-credits';
    const raw = bucket.remaining_text;
    if ((!credits && !cards) || raw == null || String(raw).trim() === '') continue;
    const number = Number(raw);
    const value = credits && Number.isFinite(number)
      ? number.toLocaleString(undefined, {maximumFractionDigits: 0})
      : String(raw).replace('不限量', '无限');
    const label = credits ? '金币' : '重置卡';
    const group = credits && balances.length > 1 ? `${bucket.group || bucket.id} ` : '';
    const node = el('span', credits ? 'sdk-credits' : 'sdk-gauge');
    node.dataset.balance = bucket.id;
    node.textContent = `${group}${credits ? '🪙' : label} ${value}`;
    node.setAttribute('aria-label', `${group}${label} ${value}`);
    node.title = `${bucket.group || label}：${value}`
      + (bucket.expires_at ? `；最近到期 ${new Date(bucket.expires_at).toLocaleString()}` : '')
      + (quota.captured_at ? `；记录于 ${new Date(quota.captured_at).toLocaleString()}` : '');
    if(Array.isArray(bucket.credit_sources)) {
      node.title=UsageUI.creditTitle(bucket,quota);
      node.setAttribute('aria-description',node.title);
    }
    holder.append(node);
  }
}

function backgroundCommandNames(entry) {
  const names = new Map();
  for (const message of entry?.msgs || []) {
    for (const file of message.native_files || []) {
      if (!file.task) continue;
      const description = /^Task Description: ([\s\S]*?)\r?\nTask logs are available at: /m.exec(message.text);
      if (description) names.set(file.ref, description[1].trim());
    }
  }
  return names;
}

async function readBackgroundTaskData(operation, body, signal) {
  const result = await postJson('api/native-sdk/' + operation, body, {signal, fallback: '无法读取后台任务'});
  if (!result.ok) throw new Error(result.error || '无法读取后台任务');
  return result.raw;
}

function openTaskOutput(log, meta, command, trigger, menu) {
  const dialog = el('dialog', 'app-dialog task-output-dialog');
  dialog.id = 'task-output-dialog';
  dialog.setAttribute('aria-label', '后台输出');
  const panel = el('div');
  dialog.append(panel);
  document.body.append(dialog);
  const close = () => dialog.close();
  const readOutput = async signal => {
    if (log.output_available) {
      return readBackgroundTaskData('background_output', {
        uid: meta.uid, agent: meta.agent_id || '', task: log.task,
      }, signal);
    }
    const selected = menu._entry?.meta;
    if (selected?.uid !== meta.uid || selected.agent_id !== meta.agent_id) return null;
    const current = menu._commands.find(task => task.task === log.task);
    return typeof current?.output === 'string'
      ? {output: current.output, clipped: current.output_truncated}
      : null;
  };
  const stop = TaskOutput.mount(panel, {...log, uid: meta.uid, agent: meta.agent_id, command}, {
    close, readOutput,
    back: menu?._isList ? () => dialog.close('list') : null,
  });
  if (menu?._isList) menu._returnButton = panel.querySelector('.task-output-back');
  if (trigger?.getAttribute('aria-controls') === dialog.id) trigger.setAttribute('aria-expanded', 'true');
  dialog.addEventListener('close', () => {
    if (menu) delete menu._returnButton;
    if (trigger?.getAttribute('aria-controls') === dialog.id) trigger.setAttribute('aria-expanded', 'false');
    stop();
    dialog.remove();
    if (!trigger?.isConnected || !trigger.getClientRects().length) return;
    trigger.focus({preventScroll: true});
    if (dialog.returnValue === 'list' && menu?._isList) {
      trigger.click();
      [...menu.querySelectorAll('button[data-key]')].find(button => button.dataset.key === backgroundTaskKey(log))?.focus();
    }
  }, {once: true});
  dialog.showModal();
}

function backgroundTaskKey(log) {
  return JSON.stringify([log.task, log.ref, TaskOutput.readable(log)]);
}

function recordedBackgroundCommands(meta) {
  if (meta?.source === 'claude' && !sessionLiveStatus(meta.uid).live) return [];
  return meta?.background_commands;
}

function paintBackgroundCommands(row, entry) {
  const meta = entry?.meta;
  const commands = meta?.background_commands || meta?.background_logs || [];
  const timers = meta?.background_timers || [];
  const count = commands.length + timers.length;
  const direct = count === 1 && TaskOutput.readable(commands[0]);
  let trigger = row.querySelector('.background-commands');
  let menu = row.querySelector('.background-command-list');
  if (menu?._returnButton) menu._returnButton.hidden = !count || direct;
  if (!count) {
    if (!trigger) return false;
    menu._entry = entry;
    menu._commands = commands;
    if (menu.matches(':popover-open')) menu.hidePopover();
    trigger.remove();
    menu.remove();
    return true;
  }
  if (!trigger) {
    trigger = htmlEl('button', 'btn background-commands', uiIcon('list') + '<span>后台任务</span> <b></b>');
    trigger.type = 'button';
    menu = el('div', 'new-model-menu sdk-toolbar-menu background-command-list');
    menu.id = (row.id || 'sdk') + '-background-tasks';
    menu.innerHTML = '<h3>后台任务</h3><div class="sdk-timer-body"><section class="task-commands"><h4>后台命令</h4><div class="sdk-timer-list"></div></section><section class="task-timers"><h4>定时提醒</h4><ul class="sdk-timer-list"></ul></section><details class="task-overdue"><summary></summary><ul class="sdk-timer-list"></ul></details></div>';
    menu.setAttribute('popover', 'auto');
    menu.setAttribute('role', 'dialog');
    menu.setAttribute('aria-label', '后台任务');
    trigger.setAttribute('aria-expanded', 'false');
    trigger.setAttribute('aria-haspopup', 'dialog');
    row.querySelector('.sdk-gauges').before(trigger, menu);
    ConversationUI.bindPopover(trigger, menu, row);
    const toggleList = trigger.onclick;
    trigger.onclick = event => {
      if (menu._isList) { toggleList(event); return; }
      const log = menu._commands[0], {meta} = menu._entry;
      openTaskOutput(log, meta, log.command || backgroundCommandNames(menu._entry).get(log.ref) || log.description, trigger, menu);
    };
    menu.addEventListener('beforetoggle', event => {
      clearTimeout(menu._dueTimer);
      if (event.newState === 'open') paintBackgroundTaskList(menu);
    });
    menu.querySelector('details').addEventListener('toggle', () => {
      if (menu.matches(':popover-open')) ConversationUI.placePopover(menu, trigger);
    });
  }
  menu._entry = entry;
  menu._commands = commands;
  menu._isList = !direct;
  const resized = trigger.querySelector('b').textContent !== String(count);
  if (resized) {
    trigger.querySelector('b').textContent = count;
    trigger.setAttribute('aria-label', '后台任务 ' + count);
  }
  trigger.setAttribute('aria-controls', direct ? 'task-output-dialog' : menu.id);
  trigger.title = direct ? '查看后台命令输出' : '查看后台任务';
  const key = JSON.stringify([meta.uid, meta.agent_id, commands.map(log => [
    backgroundTaskKey(log), log.command, log.description,
  ]), timers]);
  if (key !== menu._logKey && menu.matches(':popover-open')) {
    paintBackgroundTaskList(menu);
    ConversationUI.placePopover(menu, trigger);
  }
  menu._logKey = key;
  return resized;
}

function paintBackgroundTaskList(menu) {
  const {meta} = menu._entry, commands = menu._commands;
  const names = commands.some(c => !c.command) ? backgroundCommandNames(menu._entry) : null;
  const section = menu.querySelector('.task-commands'), list = section.querySelector('.sdk-timer-list');
  const previous = new Map([...list.children].map(item => [item.dataset.key, item]));
  for (const log of commands) {
    const key = backgroundTaskKey(log);
    const readable = TaskOutput.readable(log);
    let item = previous.get(key);
    if (!item) {
      item = htmlEl(readable ? 'button' : 'div', 'sdk-timer-item command-option',
        '<span class="command-name"></span><small class="sdk-timer-origin"></small>');
      item.dataset.key = key;
      if (readable) {
        item.type = 'button';
        item.append(el('i', '', '›'));
        item.lastChild.setAttribute('aria-hidden', 'true');
        item.onclick = () => {
          menu.hidePopover();
          openTaskOutput(item._log, menu._entry.meta, item._command, menu._trigger, menu);
        };
      }
      list.append(item);
    }
    previous.delete(key);
    const command = log.command || names?.get(log.ref) || log.description, number = TaskOutput.number(log.task);
    item._log = log;
    item._command = command;
    const lines = command?.split(/\r?\n/);
    item.firstChild.textContent = lines ? lines.slice(0, 3).join('\n') : number;
    item.querySelector('small').textContent = [lines ? number : '',
      lines?.length > 3 ? '共 ' + lines.length + ' 行' : '', readable ? '' : '未登记输出日志'].filter(Boolean).join(' · ');
  }
  for (const stale of previous.values()) stale.remove();
  section.hidden = !commands.length;
  const timers = NativeSdkControls.scheduledTimers(meta.background_timers || []);
  const now = Date.now(), upcoming = [], overdue = [];
  for (const timer of timers) (timer.due <= now ? overdue : upcoming).push(timer);
  section.querySelector('h4').hidden = !timers.length;
  const paintTimers = (group, entries) => {
    group.hidden = !entries.length;
    group.querySelector('ul').replaceChildren(...entries.map(timer => NativeSdkControls.timerItem(timer, true)));
  };
  paintTimers(menu.querySelector('.task-timers'), upcoming);
  const older = menu.querySelector('details');
  older.querySelector('summary').textContent = '已到期，待回执 · ' + overdue.length;
  paintTimers(older, overdue);
  clearTimeout(menu._dueTimer);
  if (Number.isFinite(upcoming[0]?.due)) {
    menu._dueTimer = setTimeout(() => {
      if (!menu.matches(':popover-open')) return;
      paintBackgroundTaskList(menu);
      ConversationUI.placePopover(menu, menu._trigger);
    }, Math.min(upcoming[0].due - now, 0x7fffffff));
  }
}

let observedBackgroundTasks = null;

function refreshBackgroundTasks() {
  const {sel: uid, agent} = S;
  const row = $('#conversation-status');
  const source = uid.split(':')[0];
  const chat = row && !SessionContentView.kind && !row.classList.contains('hidden');
  const readOnlySdk = SessionContentView.kind === 'sdk' && SdkView.readOnly
    && SdkView.uid === uid && SdkView.agent === agent;
  if ((!chat && !readOnlySdk) || !['codex', 'grok', 'droid'].includes(source)) return;
  if (observedBackgroundTasks?.uid !== uid || observedBackgroundTasks.agent !== agent) {
    observedBackgroundTasks?.active?.abort();
    observedBackgroundTasks = {uid, agent, next: 0};
  }
  const current = observedBackgroundTasks;
  if (current.active || current.next > Date.now()) return;
  const read = new AbortController();
  current.active = read;
  readBackgroundTaskData('background_tasks', {uid, agent: agent || ''}, read.signal).then(data => {
    if (current !== observedBackgroundTasks || uid !== S.sel || agent !== S.agent) return;
    current.data = data && {
      background_commands: data.background_commands ?? current.data?.background_commands,
      background_timers: data.background_timers ?? current.data?.background_timers,
    };
    if (row?.isConnected && !SessionContentView.kind) paintConversationBackgroundTasks(row);
    if (SessionContentView.kind === 'sdk' && SdkView.readOnly
        && SdkView.uid === uid && SdkView.agent === agent) SdkView.updateBackgroundTasks(current.data || {});
  }).catch(() => { /* Keep the last observation during a transient read failure. */ }).finally(() => {
    current.active = null;
    current.next = Date.now() + 4000;
  });
}

function paintConversationBackgroundTasks(row) {
  const entry = cache.get(viewKey(S.sel, S.agent));
  const observed = observedBackgroundTasks;
  const live = observed && observed.uid === S.sel && observed.agent === S.agent ? observed.data : null;
  if (!entry) return paintBackgroundCommands(row, entry);
  const meta = {
    ...entry.meta,
    background_commands: live?.background_commands ?? recordedBackgroundCommands(entry.meta),
    background_timers: live?.background_timers ?? entry.meta.background_timers,
  };
  return paintBackgroundCommands(row, {...entry, meta});
}

function renderConversationUsage(row, uid) {
  const source = String(uid || '').split(':')[0];
  const paint = agent => {
    if (!row.isConnected || uid !== S.sel) return;
    const gauges = row.querySelector('.sdk-gauges');
    gauges.replaceChildren();
    let menu=row.querySelector('#conversation-quota-menu'),trigger=row.querySelector('#conversation-quota-more');
    if(!menu) {
      trigger=el('button','btn','⋯');trigger.id='conversation-quota-more';trigger.type='button';
      trigger.title='其他额度';trigger.setAttribute('aria-label','其他额度');
      menu=el('div','new-model-menu sdk-toolbar-menu');menu.id='conversation-quota-menu';
      menu.setAttribute('popover','auto');menu.setAttribute('aria-label','其他额度');
      row.append(trigger,menu);ConversationUI.bindPopover(trigger,menu,row);
    }
    const model=cache.get(viewKey(uid,S.agent))?.meta?.model || '';
    const selection=UsageUI.quotaSelection(agent,source,model);
    UsageUI.appendQuotas(gauges,agent,source,selection.inline);
    UsageUI.paintQuotaMenu(menu,agent,selection.other);
    trigger.hidden=!selection.other.length;
    if(trigger.hidden && menu.matches(':popover-open'))menu.hidePopover();
    else if(menu.matches(':popover-open'))ConversationUI.placePopover(menu,trigger);
    row.querySelectorAll(':scope > .sdk-credits[data-balance]').forEach(node=>node.remove());
    if(source==='kiro') {
      const balances=document.createDocumentFragment();
      renderConversationBalances(balances,agent);gauges.after(balances);
    } else renderConversationBalances(gauges, agent);
    if (!gauges.childElementCount && !selection.other.length && !row.querySelector(':scope > .sdk-credits')) gauges.append(el('span', '', '用量暂无数据'));
  };
  UsageUI.watchQuota(row,UsageUI.accountKey(uid),paint);
  paint(UsageUI.quota(uid));
  if (!source || source === 'shell' || source === 'tmux') return;
  const account = UsageUI.accountKey(uid);
  const now = Date.now();
  const readKey = `${account}:read`, refreshKey = `${account}:refresh`;
  if (row._quotaFetchedFor === uid && now - (UsageUI.lastReads.get(readKey) || 0) < 15000) return;
  row._quotaFetchedFor = uid;
  void (async()=>{
    let observed = UsageUI.quota(uid);
    if (now - (UsageUI.lastReads.get(readKey) || 0) >= 15000) {
      if(!row.isConnected || uid !== S.sel)return;
      try { observed = await UsageUI.readQuota(uid,AbortSignal.timeout(30000),false); paint(observed); }
      catch(error) { paint(UsageUI.quota(uid)); }
    }
    if ((UsageUI.quotaSources.has(source) || observed)
        && Date.now() - (UsageUI.lastReads.get(refreshKey) || 0) >= 15000) {
      if(!row.isConnected || uid !== S.sel)return;
      try { paint(await UsageUI.readQuota(uid,AbortSignal.timeout(30000),true)); }
      catch(error) { paint(UsageUI.quota(uid)); }
    }
  })();
}

function observedConversationActivity(activity, uid, agent = null) {
  const compacting = !agent && S.live.has(uid)
    && cache.get(viewKey(uid, agent))?.cli?.instance?.phase === 'compacting';
  if (compacting) activity = {state: 'working'};
  if (activity?.state === 'working' && !compacting) {
    const cli = !agent && cache.get(viewKey(uid, agent))?.cli;
    const processStart = S.liveStarted.get(uid);
    const activityAt = Date.parse(activity.ts) / 1000;
    if (!S.live.has(uid)) activity = null;
    else if (uid.startsWith('codex:') && !S.liveWorking.has(uid)
        && cli?.instance?.running === true && cli.instance.busy === false
        && cli.input?.state === 'ready' && Number.isFinite(activityAt)
        && Number(cli.observed_at) >= activityAt + 2) {
      // Codex can stop a turn without writing turn_aborted to its rollout.
      // A newer, ready CLI observation closes the stale native working label.
      activity = {...activity, state: 'aborted', reason: '终端已回到输入状态，原生回合未写入结束事件'};
    } else if (Number.isFinite(processStart) && Number.isFinite(activityAt)
        && activityAt < processStart - 2) activity = null;
  }
  return {activity, compacting};
}

function renderActivity(activity) {
  const box = $('#msgs');
  if (!box) return;
  let row = $('#conversation-status');
  if (!row) {
    row = el('div', 'sdk-status-row');
    row.id = 'conversation-status';
    const gauges = el('div', 'sdk-gauges');
    gauges.setAttribute('aria-label', '用量');
    gauges.tabIndex = 0;
    row.append(gauges);
    box.after(row);
  }
  for (const stale of document.querySelectorAll('#activity, #conversation-idle-status')) {
    if (stale.parentElement !== row) stale.remove();
  }
  row.classList.toggle('hidden', !!SessionContentView.kind || !S.agent && $('#composer').classList.contains('hidden'));
  const observed = observedConversationActivity(S.agent ? null : activity, S.sel, S.agent);
  activity = observed.activity;
  const compacting = observed.compacting;
  const labels = {working: '处理中', waiting: '待回答', aborted: '已中断', failed: '执行失败'};
  const state = composerRunState(S.sel, S.agent, 'cli');
  const label = state.status?.text || (compacting ? '压缩中' : labels[activity?.state]
    || (S.live.has(S.sel) && !S.agent ? '就绪' : '未运行'));
  let details = row.querySelector('#conversation-status-menu');
  if (!details) {
    details = el('div', 'new-model-menu sdk-toolbar-menu sdk-status-menu');
    details.id = 'conversation-status-menu'; details.setAttribute('popover', 'auto');
    details.setAttribute('role', 'dialog'); details.setAttribute('aria-label', '完整状态');
    row.append(details);
  }
  let n = row.querySelector(':scope > .sdk-status');
  if (!n) {
    n = el('button', 'sdk-status');
    n.type = 'button';
    const summary = el('span', '');
    summary.setAttribute('role', 'status'); summary.setAttribute('aria-live', 'polite');
    n.append(summary);
    ConversationUI.bindPopover(n, details, row);
    row.prepend(n);
  } else if (row.firstElementChild !== n) {
    row.prepend(n);
  }
  if (S.agent && !n.querySelector('.sdk-turn-metric')) {
    const metric = el('span', 'sdk-turn-metric');
    metric.hidden = true;
    metric.setAttribute('aria-hidden', 'true');
    n.append(metric);
  }
  n.id = compacting || labels[activity?.state] ? 'activity' : 'conversation-idle-status';
  n.dataset.state = state.status?.kind || (compacting ? 'maintenance' : ({failed: 'blocked', aborted: 'warning'}[activity?.state]
    || (labels[activity?.state] ? activity.state : S.live.has(S.sel) && !S.agent ? 'ready' : 'idle')));
  n.classList.toggle('blocked', n.dataset.state === 'blocked');
  n.hidden = false;
  if (state.observingAgent && ['idle', 'connecting', 'ready', 'neutral'].includes(n.dataset.state)) {
    paintComposerAgentStatus(n, S.sel, S.agent, state);
  } else {
    clearTimeout(n._agentStatusTimer);
    n.querySelector('[role=status]').textContent = label;
    const knownDetail = activity?.error || activity?.reason;
    n.title = state.status && knownDetail ? [label, knownDetail].join('\n') : knownDetail || label;
  }
  if (!S.agent) {
    SdkUI.paintBackgroundStatus(n);
    n.querySelector('.sdk-turn-metric')?.remove();
    delete details.dataset.statusLayout;
    details._statusDetail = null;
    details.textContent = n.title;
  }
  paintConversationBackgroundTasks(row);
  renderConversationUsage(row, S.sel);
  paintComposerRunControl(n, S.sel, S.agent, 'cli', state);
  ConversationUI.updateStatusDisclosure(n, details);
}

function pendingHistoryQuestion(entry) {
  if (entry?.meta?.source !== 'codex' || entry?.activity?.state !== 'waiting') return null;
  const answered = new Set((entry.msgs || [])
    .filter(m => ['answer', 'tool_result'].includes(m.role) && m.call_id)
    .map(m => m.call_id));
  return (entry.msgs || []).findLast(
    m => m.role === 'question' && m.call_id && !answered.has(m.call_id)) || null;
}

function pruneQuestionFormDrafts(uid, activeId = '') {
  const prefix = `${uid}\0`;
  const keep = activeId ? `${prefix}${activeId}` : '';
  for (const key of questionFormDrafts.keys()) {
    if (key.startsWith(prefix) && key !== keep) questionFormDrafts.delete(key);
  }
}

function renderTerminalThreadNotice(uid = S.sel) {
  const box = $('#msgs');
  if (!box) return;
  box.querySelectorAll('.terminal-thread-notice').forEach(node => node.remove());
  if (S.agent || uid !== S.sel || sessiondockCli(uid)?.source !== 'codex'
      || !globalThis.codexSideThreadVisible?.(uid)) return;
  const notice = el('div', 'terminal-thread-notice');
  notice.setAttribute('role', 'status');
  const copy = el('div', 'terminal-thread-copy');
  copy.appendChild(el('strong', '', '终端当前位于 Codex side thread'));
  copy.appendChild(el('span', '',
    '此会话框仍跟随 main thread，因此不会显示 side 内容。在终端按 Ctrl+/ 可切回 main thread。'));
  const inspect = el('button', '', '查看 side thread');
  inspect.type = 'button';
  inspect.onclick = () => globalThis.revealNativeTerminal?.(uid);
  notice.append(copy, inspect);
  box.appendChild(notice);
}

function questionMatchesScreen(questions, screen) {
  if (screen?.kind !== 'screen_menu' || screen.questions?.length !== 1) return false;
  const compact = value => String(value || '').replace(/\s+/gu, '');
  const visible = screen.questions[0];
  return questions?.some(q => compact(q.question) === compact(visible.question)
    && q.options?.length > 0 && q.options.every((option, index) =>
      compact(option.label) === compact(visible.options?.[index]?.label)));
}

// All live questions share the conversation's scroll area. CHECK supplies the
// current terminal page; a matching hook may supply the complete questionnaire.
function renderConversationQuestion(uid = S.sel) {
  const box = $('#msgs');
  if (!box || uid !== S.sel || S.agent) return;
  const entry = cache.get(viewKey(uid));
  const draft = typeof composerDraft === 'function' && uid === composerUid
    ? composerDraft(uid, false) : null;
  const screen = draft?.inputPrompt;
  const native = entry?.prompt?.questions?.length ? entry.prompt : pendingHistoryQuestion(entry);
  const matches = questionMatchesScreen(native?.questions, screen);
  const answerable = (native?.state || 'waiting') === 'waiting'
    && (native?.questions?.length === 1 ? !native.questions[0].multiple
      : sessiondockCli(uid)?.canAnswerQuestionForm(native));
  const useScreen = !!screen && !(matches && answerable);
  const prompt = useScreen ? screen : native;
  const id = prompt?.id || prompt?.call_id || '';
  pruneQuestionFormDrafts(uid, prompt && (prompt.state || 'waiting') === 'waiting' ? id : '');

  box.querySelectorAll('.question-live-shadowed').forEach(
    node => node.classList.remove('question-live-shadowed'));
  const answered = new Set((entry?.msgs || [])
    .filter(m => ['answer', 'tool_result'].includes(m.role) && m.call_id).map(m => m.call_id));
  for (const node of box.querySelectorAll('.msg[data-role="question"][data-call-id]')) {
    if (node.closest('#conversation-question')) continue;
    const history = entry?.msgs?.find(m => m.role === 'question' && m.call_id === node.dataset.callId);
    if (prompt && (node.dataset.callId === id || (useScreen && history
        && !answered.has(history.call_id) && questionMatchesScreen(history.questions, screen)))) {
      node.classList.add('question-live-shadowed');
    }
  }
  let slot = $('#conversation-question');
  if (!slot) {
    slot = el('div', 'hidden');
    slot.id = 'conversation-question';
  }
  if (slot !== box.lastElementChild) box.appendChild(slot);
  const signature = JSON.stringify([uid, prompt, useScreen, useScreen ? draft?.inputAnswer : null]);
  if (slot.dataset.signature === signature) return;
  const focused = slot.querySelector('.question-text-input');
  const restore = focused && document.activeElement === focused
    ? {start: focused.selectionStart, end: focused.selectionEnd} : null;
  if (draft && !screen && (draft.inputStatus?.state === 'ready' || sessionComposerEnded(uid))) {
    const prefix = `${composerDraftOwner(uid)}\0`;
    for (const key of screenMenuTextDrafts.keys()) {
      if (key.startsWith(prefix)) screenMenuTextDrafts.delete(key);
    }
  }
  const liveQuestion = prompt && {...prompt, role: 'question', call_id: id, live: true, uid,
    state: useScreen && draft.inputAnswer ? 'submitted' : prompt.state,
    ts: prompt.ts || prompt.created_at};
  const controls = useScreen ? {
    answer: (uid, index) => answerComposerQuestion(uid, id, index),
    cancel: uid => screen.kind === 'screen_menu'
      ? answerComposerScreenMenu(uid, id, 'cancel') : answerComposerQuestion(uid, id, 1),
    action: (uid, index) => answerComposerScreenMenu(uid, id, 'action', index),
    textAnswer: (uid, value) => answerComposerScreenMenu(uid, id, 'text', value),
  } : {};
  const next = prompt ? questionNode(liveQuestion, controls)
    : el('div', 'hidden');
  next.id = 'conversation-question';
  next.setAttribute('aria-label', 'CLI 选择题');
  next.dataset.signature = signature;
  slot.replaceWith(next);
  slot = next;
  if (prompt) renderActivity({state: 'waiting'});
  if (restore) {
    const input = slot.querySelector('.question-text-input');
    if (input && !input.disabled) {
      input.focus({preventScroll: true});
      input.setSelectionRange(restore.start, restore.end);
    }
  }
  settle(box);
}

function renderConversationTail(activity, uid = S.sel) {
  const box = $('#msgs');
  if (!box || SessionContentView.kind) return;
  $('#activity')?.remove();
  renderConversationQuestion(uid);
  renderActivity($('#conversation-question.live-question') ? {state: 'waiting'} : activity);
  renderTerminalThreadNotice(uid);
  if (typeof syncComposerSendState === 'function') syncComposerSendState();
  scheduleBrowserSnapshot('conversation-tail');
}

const CLIP = 4000;
const AUTO_OPEN_MAX = 40;    // 最多自动展开这么多条命中消息, 其余只标记
const MARK_MAX = 3000;       // 单页高亮节点上限
const clipText = t => t.length > CLIP ? t.slice(0, CLIP) + '\n… (点下方按钮展开全文)' : t;

let syntaxRequest = null, syntaxFrame = null;
const syntaxQueue = new Set();
const syntaxGenerations = new WeakMap();

// Folded SDK groups retain live tool cards so incoming events can update them.
// Keep only a flag on the card, so opening it highlights its latest contents.
function deferFoldedToolSyntax(code) {
  const card = code.closest('.sdk-tool-group.folded > [data-sdk-item]:not(.tool-active-tail)');
  if (!card) return false;
  card._syntaxDeferred = true;
  return true;
}

function resumeToolSyntax(card) {
  if (!card._syntaxDeferred) return;
  delete card._syntaxDeferred;
  paintSyntax(card);
}

// Long blocks always contain their complete plain text. Only the portions in
// view need token elements. Element lifecycle also covers cached SDK panes.
const pendingSyntaxSlices = new Map();
let syntaxSliceFrame = null;
function paintSyntaxSlices() {
  measureBrowserWork('syntax.viewport', paintPendingSyntaxSlices, {blocks: pendingSyntaxSlices.size});
}
function paintPendingSyntaxSlices() {
  syntaxSliceFrame = null;
  const start = performance.now();
  let matchesChanged = false;
  for (const [slice, visible] of pendingSyntaxSlices) {
    pendingSyntaxSlices.delete(slice);
    if (slice.isConnected && slice._painted !== visible) {
      const selection = window.getSelection();
      if ((!selection?.isCollapsed && selection?.containsNode(slice, true))
          || slice.querySelector('mark')) continue;
      if (visible) {
        slice._plain ??= slice.textContent;
        slice.innerHTML = slice._html;
      }
      else slice.textContent = slice._plain;
      slice._painted = visible;
      if (visible && S.term) { markMatches(slice); matchesChanged = true; }
    }
    if (performance.now() - start >= 4) break;
  }
  if (matchesChanged) updateMatchNav();
  if (pendingSyntaxSlices.size) syntaxSliceFrame = requestAnimationFrame(paintSyntaxSlices);
}
function queueSyntaxSlice(slice, visible) {
  slice._visible = visible;
  if (!slice._html) return;
  if (slice._painted === visible) {
    pendingSyntaxSlices.delete(slice);
    return;
  }
  pendingSyntaxSlices.set(slice, visible);
  if (syntaxSliceFrame === null) syntaxSliceFrame = requestAnimationFrame(paintSyntaxSlices);
}
const syntaxSliceObserver = typeof IntersectionObserver === 'function' && new IntersectionObserver(entries => {
  for (const entry of entries) queueSyntaxSlice(entry.target, entry.isIntersecting);
});
customElements.define('sd-syntax-slice', class extends HTMLElement {
  connectedCallback() {
    this._painted ??= false;
    if (syntaxSliceObserver) syntaxSliceObserver.observe(this);
    else queueSyntaxSlice(this, true);
  }
  disconnectedCallback() {
    if (syntaxSliceObserver) syntaxSliceObserver.unobserve(this);
    pendingSyntaxSlices.delete(this);
    this._visible = false;
  }
});

function mountSyntaxChunks(code, source, chunks) {
  const existing = code.children;
  if (existing.length === chunks.length && chunks.every(({end}, i) =>
    existing[i].localName === 'sd-syntax-slice' && Number(existing[i].dataset.end) === end)) {
    for (let i = 0; i < chunks.length; i++) {
      const slice = existing[i];
      slice._html = chunks[i].html;
      if (slice._visible) queueSyntaxSlice(slice, true);
    }
    return;
  }
  const selection = window.getSelection();
  if (!selection?.isCollapsed && selection?.containsNode(code, true)) return;
  const fragment = document.createDocumentFragment();
  let start = 0;
  for (const {end, html} of chunks) {
    const slice = document.createElement('sd-syntax-slice');
    slice._html = html;
    slice._plain = slice.textContent = source.slice(start, end);
    slice._painted = false;
    fragment.appendChild(slice);
    start = end;
  }
  code.replaceChildren(fragment);
}

function applySyntaxBlock(job, result) {
  if (job.state) { applyToolStream(job, result); return; }
  const {code, block} = job;
  if (!code.isConnected || deferFoldedToolSyntax(code) || code.textContent !== block.source
      || (code.dataset.codeLang || '') !== block.language || (code.dataset.codePath || '') !== block.path) return;
  code.dataset.syntaxDone = '1';
  if (result?.chunks?.length && result.chunks.at(-1).end === block.source.length) {
    mountSyntaxChunks(code, block.source, result.chunks);
  } else if (result?.html) code.innerHTML = result.html;
  else return;
  code.classList.add('hljs');
  if (result.language) code.classList.add(`language-${result.language}`);
  if (result.languages?.length) code.dataset.syntaxLanguages = result.languages.join(',');
  if (result.detected) code.dataset.detected = result.language;
  const host = code.tagName === 'PRE' ? code
    : (code.classList.contains('code-block') && code.parentElement?.tagName === 'PRE'
      ? code.parentElement : null);
  if (result.language && host) host.dataset.codeLanguage = result.language;
  if (S.term) markMatches(code);
}

const SYNTAX_BATCH_LIMIT = 256;
const SYNTAX_CHAR_LIMIT = 65536;
const SYNTAX_CACHE_LIMIT = 8192;
const SYNTAX_CACHE_MAX_SOURCE = 512;
const syntaxCache = new Map();
const SYNTAX_SELECTOR = 'code.code-block:not([data-syntax-done]), '
  + 'code.tool-command:not([data-syntax-done]), '
  + 'pre.tool-out:not([data-syntax-done]), '
  + '.diff-line > code[data-code-path]:not([data-syntax-done]), '
  + '.tool-diff-line > code[data-code-path]:not([data-syntax-done])';

function syntaxCacheKey(block) {
  return `${block.kind}\0${block.language}\0${block.path}\0${block.command || ''}\0${block.source}`;
}

function readSyntaxCache(key) {
  if (!syntaxCache.has(key)) return undefined;
  const value = syntaxCache.get(key);
  syntaxCache.delete(key);
  syntaxCache.set(key, value);
  return value;
}

function writeSyntaxCache(key, value) {
  if (syntaxCache.has(key)) syntaxCache.delete(key);
  else if (syntaxCache.size >= SYNTAX_CACHE_LIMIT) {
    syntaxCache.delete(syntaxCache.keys().next().value);
  }
  syntaxCache.set(key, value ?? null);
}

function scheduleSyntax() {
  if (syntaxRequest || syntaxFrame !== null || !syntaxQueue.size) return;
  syntaxFrame = requestAnimationFrame(flushSyntax);
}

async function flushSyntax() {
  syntaxFrame = null;
  const entries = [], blocks = [], waiting = [], batchIndices = new Map();
  let characters = 0, whitespaceMatched = false;
  for (const code of syntaxQueue) {
    syntaxQueue.delete(code);
    if (code.dataset.syntaxDone) continue;
    if (!code.isConnected) {
      // A yielded history render publishes this fragment in a later batch.
      if (syntaxGenerations.get(code) === renderSeq
          && code.getRootNode().nodeType === Node.DOCUMENT_FRAGMENT_NODE) waiting.push(code);
      continue;
    }
    if (deferFoldedToolSyntax(code)) continue;
    if (code._toolStream) {
      const job = streamSyntaxJob(code);
      if (!job) continue;
      blocks.push(job.block);
      entries.push({job, index: blocks.length - 1});
      characters += job.block.source.length;
    } else {
      const source = code.textContent;
      if (!source.trim()) {
        code.dataset.syntaxDone = '1';
        if (S.term && source) { markMatches(code); whitespaceMatched = true; }
        continue;
      }
      const kind = code.matches('code.tool-command') ? 'command'
        : code.matches('pre.tool-out') ? 'tool' : 'code';
      const block = {kind, source, language: code.dataset.codeLang || '', path: code.dataset.codePath || '', command: code._outputCommand, chunked: true};
      const job = {code, block};
      const key = source.length <= SYNTAX_CACHE_MAX_SOURCE ? syntaxCacheKey(block) : '';
      if (key) {
        const cached = readSyntaxCache(key);
        if (cached !== undefined) {
          entries.push({job, index: -1, result: cached});
        } else {
          let index = batchIndices.get(key);
          if (index === undefined) {
            index = blocks.length;
            blocks.push(block);
            batchIndices.set(key, index);
            characters += source.length;
          }
          entries.push({job, index});
        }
      } else {
        blocks.push(block);
        entries.push({job, index: blocks.length - 1});
        characters += source.length;
      }
    }
    // Batch small diff lines into one round trip. Large blocks travel whole.
    if (entries.length >= SYNTAX_BATCH_LIMIT || characters >= SYNTAX_CHAR_LIMIT) break;
  }
  if (whitespaceMatched && S.term) updateMatchNav();
  const hasRemaining = syntaxQueue.size > 0;
  for (const code of waiting) syntaxQueue.add(code);
  if (!entries.length) return;
  const waitingSet = waiting.length ? new Set(waiting) : null;
  const request = syntaxRequest = new AbortController();
  try {
    let fetched = null;
    if (blocks.length) {
      try {
        const response = await fetch(appUrl('api/syntax/highlight'), {
          method: 'POST', headers: {'Content-Type': 'application/json'},
          body: JSON.stringify(blocks), signal: request.signal,
        });
        if (response.ok) {
          const payload = await response.json();
          if (Array.isArray(payload) && payload.length === blocks.length) {
            fetched = payload;
            for (const [key, index] of batchIndices) writeSyntaxCache(key, fetched[index]);
          }
        }
      } catch {
        // Plain text remains readable. A later paint can retry a transient failure.
      }
    }
    const ready = fetched ? entries : entries.filter(entry => entry.index < 0);
    let i = 0;
    while (i < ready.length && !request.signal.aborted) {
      const counts = {blocks: 0, characters: 0, html_characters: 0};
      measureBrowserWork('syntax.apply', () => {
        const start = performance.now();
        do {
          const entry = ready[i];
          const result = entry.index < 0 ? entry.result : fetched[entry.index];
          counts.blocks++;
          counts.characters += entry.job.block.source.length;
          counts.html_characters += result?.html?.length
            || result?.chunks?.reduce((sum, chunk) => sum + chunk.html.length, 0) || 0;
          applySyntaxBlock(entry.job, result);
          i++;
        } while (i < ready.length && performance.now() - start < 8);
        if (S.term) updateMatchNav();
      }, counts);
      if (i < ready.length) await new Promise(resolve => requestAnimationFrame(resolve));
    }
  } finally {
    syntaxRequest = null;
    if (!request.signal.aborted) for (const {job} of entries) retryToolStream(job);
    if (hasRemaining || (syntaxQueue.size && (!waitingSet || [...syntaxQueue].some(node => !waitingSet.has(node))))) {
      scheduleSyntax();
    }
  }
}

function paintSyntax(root = document) {
  let queued = false;
  const enqueue = code => {
    if (code.tagName === 'PRE' && code.querySelector(':scope > .tool-diff-line')) return;
    syntaxQueue.add(code);
    syntaxGenerations.set(code, renderSeq);
    queued = true;
  };
  if (root.matches?.(SYNTAX_SELECTOR)) enqueue(root);
  for (const code of root.querySelectorAll(SYNTAX_SELECTOR)) enqueue(code);
  if (queued) scheduleSyntax();
}

// Keep the original line groups in place while the server prepares colours.
// The final newline of each group belongs to the source and stays copyable.
function fenceContent(lines, first, last) {
  if (last - first <= 48) return esc(lines.slice(first, last).join('\n'));
  const parts = [];
  let end = 0;
  for (let i = first; i < last; i += 48) {
    const next = Math.min(i + 48, last);
    const plain = lines.slice(i, next).join('\n') + (next < last ? '\n' : '');
    end += plain.length;
    parts.push(`<sd-syntax-slice class="syntax-lines" data-end="${end}" style="--syntax-lines:${next - i}">${esc(plain)}</sd-syntax-slice>`);
  }
  return parts.join('');
}

// 轻量 markdown: 代码块 / 表格 / 列表 / 引用 / 标题 / 行内标记
function md(text, full, media = [], context = {}, cache = null) {
  const canCache = Boolean(cache && full && !context.attachments && !media?.length);
  const reuse = canCache && cache.prefix && text.length >= cache.prefix.length && text.startsWith(cache.prefix);
  const baseOffset = reuse ? cache.prefix.length : 0;
  if (canCache && !reuse) { cache.prefix = ''; cache.html = ''; }
  const saved = canCache ? cache.html : '';
  if (canCache) { cache.reused = Boolean(reuse); cache.added = ''; }
  const source = reuse ? text.slice(baseOffset) : (full ? text : clipText(text));
  const lines = source.split('\n');
  const lineStarts = canCache ? new Array(lines.length) : null;
  if (lineStarts) {
    let pos = baseOffset;
    for (let k = 0; k < lines.length; k++) { lineStarts[k] = pos; pos += lines[k].length + 1; }
  }
  const output = [], prose = [];
  let hadUnclosedFence = false;
  const save = (line, html) => {
    if (!canCache || hadUnclosedFence || lineStarts[line] <= cache.prefix.length) return;
    cache.prefix = text.slice(0, lineStarts[line]);
    cache.added = output.join('') + html;
  };
  const flush = (end = lines.length) => {
    if (!prose.length) return;
    const first = end - prose.length;
    output.push(blocks(prose.join('\n'), media, context, canCache && !hadUnclosedFence
      ? (line, html) => save(first + line, html) : null));
    prose.length = 0;
  };
  for (let i = 0; i < lines.length;) {
    const attachment = context.attachments && messageAttachmentHtml(lines[i], media, context);
    if (attachment) {
      flush(i);
      output.push(attachment);
      i++;
      continue;
    }
    // 只有独立行上的 Markdown 围栏才是代码块。旧的 split(/```/)
    // 会把句子里提到的 ```python 也当成开头，后半条消息全吞进 pre。
    const open = lines[i].match(/^\s{0,3}(`{3,}|~{3,})[^\S\n]*(.*)$/);
    if (!open || (open[1][0] === '`' && open[2].includes('`'))) {
      prose.push(lines[i++]);
      continue;
    }
    const marker = open[1][0], width = open[1].length;
    let close = i + 1;
    for (; close < lines.length; close++) {
      const found = lines[close].match(/^\s{0,3}(`+|~+)\s*$/);
      if (found && found[1][0] === marker && found[1].length >= width) break;
    }
    // 未闭合围栏只在“展开全文”预览恰好截断时按代码处理；
    // 原文本本身未闭合时保留原样，不再把整条消息误判为代码。
    if (close === lines.length && (full || text.length <= CLIP)) {
      hadUnclosedFence = true;
      prose.push(lines[i++]);
      continue;
    }
    flush(i);
    const info = open[2].trim();
    const language = info.match(/^[\w+.-]+/)?.[0] || '';
    const code = fenceContent(lines, i + 1, close);
    const fence = `<pre><code class="code-block" data-code-lang="${esc(language)}">${code}</code></pre>`;
    if (close < lines.length && language.toLowerCase() === 'mermaid') {
      const vertical = /^\s*(?:flowchart|graph)\s+(?:TD|TB|BT)\b/i.test(lines[i + 1] || '');
      const grouped = lines.slice(i + 1, close).some(line => /^\s*subgraph\b/i.test(line));
      const height = Math.min(vertical || grouped ? 560 : 320,
        Math.max(94, 54 + (close - i - 1) * (vertical ? 41 : grouped ? 23 : 12)));
      const wide = /^\s*(?:flowchart|graph)\s+LR\b/i.test(lines[i + 1] || '');
      output.push(`<sd-mermaid${wide ? ' data-left-to-right' : ''} style="--diagram-height:${height}px">${fence}</sd-mermaid>`);
    } else output.push(fence);
    if (canCache && !hadUnclosedFence && close < lines.length - 1) {
      save(close + 1, '');
    }
    i = close < lines.length ? close + 1 : close;
  }
  flush();
  const rendered = output.join('');
  if (canCache) {
    cache.html = saved + cache.added;
    cache.tail = rendered.slice(cache.added.length);
  }
  return (saved + rendered) || '<p></p>';
}

// SEND keeps attachments as textual paths in every CLI/SDK. Recognize that
// envelope in user prose, including live items and reloaded native history.
function messageAttachmentHtml(line, media, context) {
  const match = line.match(/^(附件[1-9]\d*): (\.\/sessiondock_attachments\/\d+\/[^\r\n]+|\.\\sessiondock_attachments\\\d+\\[^\r\n]+)\r?$/);
  if (!match || !context.uid) return '';
  const [, label, ref] = match;
  const name = ref.split(/[/\\]/).pop();
  const query = new URLSearchParams({uid: context.uid, ref});
  if (context.agent) query.set('agent', context.agent);
  // The node resolves the reference and applies its existing file checks. Do
  // not interpret a path in history as a browser URL or a native image input.
  const src = appUrl('/api/session/file') + '?' + query;
  if (/\.(png|jpe?g|gif|webp|avif|bmp|apng|ico|svg)$/i.test(name)) {
    const caption = esc(`${label}: ${name}`);
    const known = media?.find(item => item.ref === ref);
    if (known) {
      const preview = imageHtml({...known, alt: `${label}: ${name}`});
      if (preview) {
        context.attachmentRefs?.add(ref);
        return `<div class="media-gallery">${preview.replace('<a ', `<a data-file-ref="${esc(ref)}" data-file-href="${esc(src)}" `)}</div>`;
      }
    }
    const image = `<img loading="lazy" decoding="async" referrerpolicy="no-referrer" data-attachment-preview="true" src="${esc(src)}" alt="${caption}"><span>${caption}</span>`;
    const link = referenceLink(ref, image, context, true).replace('<a ', '<a class="media-link" ');
    return `<div class="media-gallery">${link}</div>`;
  }
  return `<p>${esc(label)}: ${referenceLink(ref, esc(name), context, true)}</p>`;
}

const RE_LIST = /^\s*([-*+]|\d+[.)])\s+/;
const RE_HEAD = /^\s*(#{1,6})\s+(.*)$/;
const RE_QUOTE = /^\s*>\s?/;
const RE_HR = /^\s*([-*_])\s*(\1\s*){2,}$/;
// 表格分隔行: |---|:--:|  至少一个竖线和一串短横
const isSep = s => /^\s*\|?[\s:|-]+\|[\s:|-]*$/.test(s) && s.includes('-');
const cells = s => s.trim().replace(/^\||\|$/g, '').split('|').map(x => x.trim());
const isTable = (ls, i) => ls[i].includes('|') && i + 1 < ls.length && isSep(ls[i + 1]);

function blocks(src, media = [], context = {}, checkpoint = null) {
  const ls = src.split('\n');
  let out = '', i = 0;
  const boundaries = [];
  const emit = html => {
    out += html;
    if (checkpoint) {
      boundaries.push({line: i, bytes: out.length});
      if (boundaries.length > 3) boundaries.shift();
    }
  };
  while (i < ls.length) {
    const line = ls[i];
    if (!line.trim()) { i++; continue; }

    if (isTable(ls, i)) {
      const head = cells(line);
      const align = cells(ls[i + 1]).map(c =>
        /^:-+:$/.test(c) ? 'center' : /-+:$/.test(c) ? 'right' : 'left');
      const at = j => `style="text-align:${align[j] || 'left'}"`;
      i += 2;
      const rows = [];
      while (i < ls.length && ls[i].trim() && ls[i].includes('|')) rows.push(cells(ls[i++]));
      emit(`<div class="tw"><table><thead><tr>${head.map((c, j) => `<th ${at(j)}>${inline(c, media, context)}</th>`).join('')}</tr></thead>`
        + `<tbody>${rows.map(r => `<tr>${r.map((c, j) => `<td ${at(j)}>${inline(c, media, context)}</td>`).join('')}</tr>`).join('')}</tbody></table></div>`);
      continue;
    }

    const h = line.match(RE_HEAD);
    if (h) { i++; emit(`<h3 class="h${h[1].length}">${inline(h[2], media, context)}</h3>`); continue; }

    if (RE_HR.test(line)) { i++; emit('<hr>'); continue; }

    if (RE_LIST.test(line)) {
      const tag = /^\s*\d/.test(line) ? 'ol' : 'ul';
      const start = tag === 'ol' ? parseInt(line.trim(), 10) : 1;
      const sameList = value => RE_LIST.test(value) && (/^\s*\d/.test(value) ? 'ol' : 'ul') === tag;
      const items = [];
      while (i < ls.length && sameList(ls[i])) {
        let item = ls[i++].replace(RE_LIST, '');
        while (i < ls.length && ls[i].trim() && !RE_LIST.test(ls[i]) && /^\s{2,}/.test(ls[i])) {
          item += '\n' + ls[i++].trim();     // 续行并入当前条目
        }
        items.push(`<li>${inline(item, media, context)}</li>`);
        // Blank lines between items make a loose list, not a new counter.
        // Only cross them when the next block is another item of this kind.
        let next = i;
        while (next < ls.length && !ls[next].trim()) next++;
        if (next < ls.length && sameList(ls[next])) i = next;
      }
      emit(`<${tag}${tag === 'ol' && start !== 1 ? ` start="${start}"` : ''}>${items.join('')}</${tag}>`);
      continue;
    }

    if (RE_QUOTE.test(line)) {
      const qs = [];
      while (i < ls.length && RE_QUOTE.test(ls[i])) qs.push(ls[i++].replace(RE_QUOTE, ''));
      emit(`<blockquote>${inline(qs.join('\n'), media, context)}</blockquote>`);
      continue;
    }

    const para = [];
    while (i < ls.length && ls[i].trim() && !RE_LIST.test(ls[i]) && !RE_HEAD.test(ls[i])
           && !RE_QUOTE.test(ls[i]) && !RE_HR.test(ls[i]) && !isTable(ls, i)) {
      para.push(ls[i++]);
    }
    if (para.length) emit(`<p>${inline(para.join('\n'), media, context)}</p>`);
    else i++;                                 // 兜底: 保证 i 一定前进
  }
  // Two blocks remain mutable: an unfinished line can still become a
  // table separator or merge into the preceding loose list.
  if (boundaries.length === 3) checkpoint(boundaries[0].line, out.slice(0, boundaries[0].bytes));
  return out;
}

const RE_MD_IMAGE = /!\[([^\]]*)\]\(\s*(<[^>]+>|[^\s)]+)(?:\s+["'][^"']*["'])?\s*\)/g;

function replaceInlineCodeSpans(s, onSpan) {
  if (!s.includes('`')) return s;
  let out = '', lineStart = 0;
  for (let nl = 0; nl <= s.length; nl++) {
    if (nl < s.length && s.charCodeAt(nl) !== 10) continue;
    const runs = [];
    const byLen = new Map();
    for (let p = lineStart; p < nl;) {
      if (s.charCodeAt(p) !== 96) { p++; continue; }
      let end = p + 1;
      while (end < nl && s.charCodeAt(end) === 96) end++;
      const len = end - p, idx = runs.length;
      runs.push({start: p, end, len});
      let bucket = byLen.get(len);
      if (!bucket) { bucket = {indices: [], pos: 0}; byLen.set(len, bucket); }
      bucket.indices.push(idx);
      p = end;
    }
    if (runs.length < 2) {
      out += s.slice(lineStart, nl);
    } else {
      let cursor = lineStart;
      for (let r = 0; r < runs.length;) {
        const open = runs[r], bucket = byLen.get(open.len);
        while (bucket.pos < bucket.indices.length && bucket.indices[bucket.pos] <= r) bucket.pos++;
        if (bucket.pos >= bucket.indices.length) { r++; continue; }
        const closeIdx = bucket.indices[bucket.pos];
        const close = runs[closeIdx];
        out += s.slice(cursor, open.start) + onSpan(s.slice(open.end, close.start));
        cursor = close.end;
        r = closeIdx + 1;
      }
      out += s.slice(cursor, nl);
    }
    if (nl < s.length) out += '\n';
    lineStart = nl + 1;
  }
  return out;
}

const RE_REFERENCE = /(?<![A-Za-z0-9_@/\\:.-])(?:(?:https?:\/\/|www\.)[^\s<>"'`\u0000，。；、！？]+|[A-Za-z]:[/\\][^\s<>"'`\u0000，。；、！？()[\]{}]*|(?:~\/|\.\.?\/|\/|[A-Za-z0-9_.-]+\/)[^\s<>"'`\u0000，。；、！？()[\]{}]+|[A-Za-z0-9_-][A-Za-z0-9_.-]*\.[A-Za-z][A-Za-z0-9_-]*(?::\d+(?::\d+)?|#L\d+(?:C\d+)?)?)/gi;
// Prose web addresses also link outside parentheses. Keep Markdown emphasis
// and Chinese prose delimiters outside the destination.
const RE_WEB_REFERENCE = /(?<![A-Za-z0-9_@/\\:.-])(?:https?:\/\/|www\.)[^\s<>"'`*\u0000，。；、！？（）【】“”‘’：]+/gi;
const labdeskBase = SessionDockCapabilities.integration('labdesk');
const experimentIdPattern = String.raw`(?:([A-Z0-9][A-Z0-9_-]*)-)?([ED]\d+)(?:[ \t]*/[ \t]*(S\d+))?`;
const RE_EXPERIMENT_ID = new RegExp(`^${experimentIdPattern}$`, 'i');
const RE_EXPERIMENT_REFERENCE = new RegExp(String.raw`(?<![\w@/\\:.#?&=%-])${experimentIdPattern}(?![\w@/\\#-]|\.\w|:\d)`, 'gi');
const labdeskNormalizeDir = (path, windows) => `/${windows ? path.toLowerCase() : path}/`
  .replace(windows ? /[/\\]+/g : /\/+/g, '/');
const LABDESK_CWD_CACHE_LIMIT = 2048;
let labdeskProjects = new Map();
let labdeskProjectsByPrefix = new Map();
const labdeskProjectByCwd = new Map();
let labdeskRefreshTimer = null;

function labdeskSessionCwd() {
  const row = indexedSessions().byUid.get(S.sel);
  return cache.get(viewKey(S.sel, S.agent))?.meta?.cwd
    || (S.agent ? row?.agent_items?.find(item => item.id === S.agent)?.cwd
      : row?.cwd || currentSessionCwd());
}

function labdeskProjectForCwd(cwd) {
  if (!cwd || !labdeskProjects.size) return;
  if (labdeskProjectByCwd.has(cwd)) return labdeskProjectByCwd.get(cwd);
  const windows = isWindowsDrivePath(cwd) || cwd.startsWith('\\\\');
  const path = labdeskNormalizeDir(cwd, windows);
  let match, lastEnd = -1, lastLength = 0;
  for (const [project, entry] of labdeskProjects) {
    const dir = windows ? entry.winDir : entry.posixDir;
    const start = path.lastIndexOf(dir);
    if (start < 0) continue;
    const end = start + dir.length;
    // Prefer the closest project directory, and the most specific path at that depth.
    if (end > lastEnd || (end === lastEnd && dir.length > lastLength)) {
      match = project;
      lastEnd = end;
      lastLength = dir.length;
    } else if (end === lastEnd && dir.length === lastLength) {
      match = undefined;
    }
  }
  if (labdeskProjectByCwd.size >= LABDESK_CWD_CACHE_LIMIT) {
    labdeskProjectByCwd.delete(labdeskProjectByCwd.keys().next().value);
  }
  labdeskProjectByCwd.set(cwd, match);
  return match;
}

function scheduleLabdeskProjects() {
  if (labdeskRefreshTimer === null && !document.hidden && !SessionDockNetwork.paused
      && document.querySelector('sd-labdesk-ref')) {
    labdeskRefreshTimer = setTimeout(refreshLabdeskProjects, 0);
  }
}

async function refreshLabdeskProjects() {
  if (document.hidden || SessionDockNetwork.paused || !document.querySelector('sd-labdesk-ref')) {
    labdeskRefreshTimer = null;
    return;
  }
  try {
    const response = await fetch(new URL('api/overview', labdeskBase), {
      cache: 'no-store', credentials: 'same-origin', signal: AbortSignal.timeout(8000),
    });
    if (!response.ok) return;
    const {research_projects, projects_meta} = await response.json();
    if (!Array.isArray(research_projects) || !projects_meta || typeof projects_meta !== 'object') return;
    const projects = new Map(), byPrefix = new Map();
    for (const project of new Set(research_projects)) {
      if (typeof project !== 'string' || !project || !Object.hasOwn(projects_meta, project)) continue;
      const {short, dir} = projects_meta[project] || {};
      if (typeof short !== 'string' || !/^[A-Z0-9][A-Z0-9_-]*$/i.test(short)) continue;
      const prefix = short.toUpperCase();
      const directory = typeof dir === 'string' && dir ? dir : project;
      projects.set(project, {
        prefix,
        directory,
        posixDir: labdeskNormalizeDir(directory, false),
        winDir: labdeskNormalizeDir(directory, true),
      });
      // Ambiguous abbreviations cannot safely identify a Labdesk route.
      byPrefix.set(prefix, byPrefix.has(prefix) ? null : project);
    }
    if (projects.size === labdeskProjects.size
        && [...projects].every(([project, {prefix, directory}]) => {
          const previous = labdeskProjects.get(project);
          return previous?.prefix === prefix && previous.directory === directory;
        })) return;
    labdeskProjects = projects;
    labdeskProjectsByPrefix = byPrefix;
    labdeskProjectByCwd.clear();
    document.querySelectorAll('sd-labdesk-ref').forEach(ref => ref.updateLink());
  } catch {
    // Preserve the last successful list when Labdesk is unavailable.
  } finally {
    labdeskRefreshTimer = setTimeout(refreshLabdeskProjects, 60000);
  }
}

if (labdeskBase) {
  customElements.define('sd-labdesk-ref', class extends HTMLElement {
    connectedCallback() {
      this.updateLink();
      scheduleLabdeskProjects();
    }

    updateLink() {
      const match = this.getAttribute('data-ref')?.match(RE_EXPERIMENT_ID);
      if (!match) return;
      const [, prefix, id, step] = match;
      const project = prefix ? labdeskProjectsByPrefix.get(prefix.toUpperCase())
        : labdeskProjectForCwd(this.dataset.cwd);
      const link = this.firstElementChild?.matches('a') ? this.firstElementChild : null;
      if (!project) {
        if (link) link.replaceWith(...link.childNodes);
        return;
      }
      const short = labdeskProjects.get(project).prefix;
      const url = new URL('experiments', labdeskBase);
      url.search = new URLSearchParams({eid: `${short}-${id.toUpperCase()}`, project});
      if (step) url.searchParams.set('step', step.toUpperCase());
      if (link) {
        if (link.href !== url.href) link.href = url.href;
        return;
      }
      const anchor = document.createElement('a');
      anchor.href = url.href;
      anchor.dataset.referenceKind = 'web';
      anchor.target = '_blank';
      anchor.rel = 'noopener noreferrer';
      anchor.append(...this.childNodes);
      this.append(anchor);
    }
  });
  document.addEventListener('visibilitychange', scheduleLabdeskProjects);
  addEventListener('sessiondock-network-resumed', scheduleLabdeskProjects);
}

function labdeskExperimentReference(ref, label, cwd) {
  const directory = cwd ? ` data-cwd="${esc(cwd)}"` : '';
  return `<sd-labdesk-ref data-ref="${esc(ref)}"${directory}>${label}</sd-labdesk-ref>`;
}

const isWindowsDrivePath = path => /^[A-Za-z]:[/\\]/.test(path);
function fileParentDirectory(path) {
  const slash = Math.max(path.lastIndexOf('/'), path.lastIndexOf('\\'));
  // A drive root includes its separator: X: alone is drive-relative.
  return isWindowsDrivePath(path) && slash === 2 ? path.slice(0, 3) : path.slice(0, slash) || '/';
}

function trimReference(raw) {
  let ref = raw.replace(/[.,;:!?]+$/, '');
  for (const [left, right] of [['(', ')'], ['[', ']']]) {
    while (ref.endsWith(right) && ref.split(right).length > ref.split(left).length) ref = ref.slice(0, -1);
  }
  return ref;
}

function taskOutputUrl(log, uid, agent) {
  const query = new URLSearchParams({uid, ref: log.ref, task: log.task});
  if (agent) query.set('agent', agent);
  return appUrl('file.html') + '?' + query;
}

document.addEventListener('click', event => {
  const link = event.target.closest?.('a.task-output-link');
  if (!link || event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) return;
  event.preventDefault();
  const query = new URL(link.href).searchParams;
  const uid = query.get('uid'), agent = query.get('agent'), ref = query.get('ref');
  const command = backgroundCommandNames(cache.get(viewKey(uid, agent))).get(ref);
  openTaskOutput({ref, task: query.get('task')}, {uid, agent_id: agent}, command, link);
});

function nativeFileLinks(files, context = {uid: S.sel, agent: S.agent}) {
  return (files || []).map(file => {
    if (typeof file.ref !== 'string') return '';
    if (file.task && context.uid) {
      const href = taskOutputUrl(file, context.uid, context.agent);
      return `<div class="mb native-file"><a class="task-output-link" href="${esc(href)}" target="_blank" rel="noopener noreferrer">${uiIcon('terminal')}查看后台输出 · ${esc(TaskOutput.number(file.task))}</a></div>`;
    }
    let name = file.ref.split(/[/\\]/).pop() || file.ref;
    if (/^file:\/\//i.test(file.ref)) {
      try { name = decodeURIComponent(name); } catch { /* 保留原始文件名 */ }
    }
    const link = referenceLink(file.ref, esc(name), context, true);
    return `<div class="mb native-file">附件：${link || esc(name)}</div>`;
  }).join('');
}

function referenceLink(ref, label, context, explicit = false) {
  let href = '';
  if (/^(https?:\/\/|www\.)/i.test(ref)) {
    try {
      const url = new URL(/^www\./i.test(ref) ? 'https://' + ref : ref);
      if (!['http:', 'https:'].includes(url.protocol)) return '';
      href = url.href;
    } catch { return ''; }
  } else {
    // Browser file:// navigation cannot reach a remote node. Resolve only
    // references present in this session, through its authenticated API.
    const withoutLine = ref.replace(/(?::\d+(?::\d+)?|#L\d+(?:C\d+)?)$/, '');
    const windowsDrive = isWindowsDrivePath(withoutLine);
    const fileUri = /^file:\/\//i.test(withoutLine);
    if (!context.uid || (!windowsDrive && !fileUri && /^[a-z][a-z0-9+.-]*:/i.test(withoutLine)) || ref.startsWith('//')) return '';
    if (/^[A-Z0-9]+(?:\/[A-Z0-9]+)+$/.test(ref)) return '';
    // Rendering is lexical only. Resolve history, existence and ambiguity on
    // explicit navigation/menu actions, never once per render or SSE update.
    // Require an ASCII first component for inferred POSIX paths so a slash
    // between phrases cannot turn the second phrase into an absolute path.
    if (!explicit && withoutLine.startsWith('/') && !/^\/[A-Za-z][A-Za-z0-9._+-]*(?:\/|$)/.test(withoutLine)) return '';
    const filename = /^[^\s/<>"'`=;|{}\[\]]+\.[a-zA-Z][\w.-]*$/.test(withoutLine);
    const path = windowsDrive || fileUri || /^(?:~\/|\.\.?\/|\/)[^\n]+$/.test(withoutLine)
      || (!/[\s<>"'`=;|{}\[\]]/.test(withoutLine) && withoutLine.includes('/')
          && (withoutLine.endsWith('/') || /^[^/]+\.[a-zA-Z][\w.-]*$/.test(withoutLine.split('/').pop())))
      || filename;
    if (!path && !explicit) return '';
    const query = new URLSearchParams({uid: context.uid, ref});
    if (context.agent) query.set('agent', context.agent);
    href = appUrl('/api/session/file') + '?' + query;
    const open = appUrl('file.html') + '?' + query + '&open=1';
    return `<a href="${esc(open)}" data-file-ref="${esc(ref)}" data-file-href="${esc(href)}" target="_blank" rel="noopener noreferrer">${label}</a>`;
  }
  return `<a href="${esc(href)}" data-reference-kind="web" target="_blank" rel="noopener noreferrer">${label}</a>`;
}

const fileMenu = document.createElement('div');
fileMenu.id = 'file-menu'; fileMenu.className = 'ctx-menu'; fileMenu.hidden = true;
fileMenu.setAttribute('role', 'menu'); fileMenu.setAttribute('aria-label', '文件操作');
const fileMenuTargetText = document.createElement('div');
fileMenuTargetText.id = 'file-menu-target'; fileMenuTargetText.className = 'ctx-menu-target';
fileMenuTargetText.dir = 'auto';
fileMenu.appendChild(fileMenuTargetText);
fileMenu.setAttribute('aria-describedby', fileMenuTargetText.id);
for (const [action, label] of [['copy-path', '复制完整路径'],
  ['copy-directory', '复制所在目录路径'], ['download', '下载'],
  ['copy-url', '复制链接地址'], ['open-web', '在新标签页打开']]) {
  const button = document.createElement('button');
  button.type = 'button'; button.dataset.action = action; button.textContent = label;
  button.setAttribute('role', 'menuitem'); fileMenu.appendChild(button);
}
document.body.appendChild(fileMenu);
let fileMenuTarget = null;
function closeFileMenu() { fileMenu.hidden = true; fileMenuTarget = null; }

async function copyFileText(text) {
  if (navigator.clipboard?.writeText) {
    try { await navigator.clipboard.writeText(text); return; } catch { /* HTTP fallback */ }
  }
  const input = document.createElement('textarea');
  input.value = text; input.style.cssText = 'position:fixed;left:-10000px;top:0';
  document.body.appendChild(input); input.select();
  try { if (!document.execCommand('copy')) throw new Error('复制失败'); }
  finally { input.remove(); }
}

document.addEventListener('contextmenu', async event => {
  const link = event.target.closest('.mb a[data-file-ref], .mb a[data-local-path], .mb a[data-reference-kind="web"]');
  if (!link) return;
  event.preventDefault(); closeItemMenu();
  const target = fileMenuTarget = {path: link.dataset.localPath, href: link.dataset.fileHref || link.href,
    kind: link.dataset.referenceKind === 'web' ? 'web' : link.dataset.fileKind};
  const place = () => {
    fileMenu.hidden = false;
    placeFixedMenu(fileMenu, event.clientX, event.clientY);
  };
  if (link.dataset.fileRef) {
    fileMenuTargetText.textContent = '正在读取文件信息…';
    for (const button of fileMenu.querySelectorAll('button')) button.hidden = true;
    place();
    try {
      if (!SessionDockCapabilities.allows('files')) throw new Error('Rust 后端尚未实现文件解析与文件操作。');
      const query = new URL(target.href).searchParams, ref = query.get('ref');
      const data = await postJson('/api/session/resolve-files',
        {uid:query.get('uid'), agent:query.get('agent') || '', refs:[ref]}, {fallback: '无法读取文件信息'});
      const detail = data.targets?.find(item => item.ref === ref);
      const path = detail?.path || data.resolved?.[ref];
      if (typeof path !== 'string' || !(path.startsWith('/') || path.startsWith('\\\\') || isWindowsDrivePath(path))) {
        const failure = data.errors?.find(item => item.ref === ref);
        throw new Error(failure?.error || '文件不存在或有多个同名文件，请使用完整路径。');
      }
      if (fileMenuTarget !== target || !link.isConnected) return;
      target.path = path;
      target.kind = ['file', 'directory'].includes(detail?.kind) ? detail.kind : 'unknown';
    } catch (error) {
      if (fileMenuTarget === target) { fileMenuTargetText.textContent = error.message || '无法读取文件信息'; place(); }
      return;
    }
  }
  fileMenuTargetText.textContent = fileMenuTarget.kind === 'web' ? fileMenuTarget.href : fileMenuTarget.path;
  // 目录和类型未确认的目标不能下载，直接不显示该项，不留灰色菜单项。
  const actions = fileMenuTarget.kind === 'web'
    ? ['copy-url', 'open-web']
    : fileMenuTarget.kind === 'file' ? ['copy-path', 'copy-directory', 'download']
    : ['copy-path'];
  fileMenu.setAttribute('aria-label', fileMenuTarget.kind === 'web' ? '链接操作' : '文件操作');
  for (const button of fileMenu.querySelectorAll('button')) {
    button.hidden = !actions.includes(button.dataset.action);
  }
  place();
  fileMenu.querySelector('button:not([hidden])').focus({preventScroll: true});
});
document.addEventListener('pointerdown', event => {
  if (!fileMenu.contains(event.target)) closeFileMenu();
}, true);
addEventListener('resize', closeFileMenu);
document.addEventListener('scroll', event => {
  if (!fileMenu.contains(event.target)) closeFileMenu();
}, true);
fileMenu.addEventListener('keydown', event => {
  const buttons = [...fileMenu.querySelectorAll('button:not([hidden])')];
  const index = buttons.indexOf(document.activeElement);
  if (event.key === 'Escape') { event.preventDefault(); closeFileMenu(); }
  if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
    event.preventDefault();
    buttons[(index + (event.key === 'ArrowDown' ? 1 : buttons.length - 1)) % buttons.length].focus();
  }
});
fileMenu.addEventListener('click', async event => {
  const action = event.target.closest('button')?.dataset.action;
  const target = fileMenuTarget;
  if (!action || !target) return;
  closeFileMenu();
  try {
    if (action === 'copy-path') await copyFileText(target.path);
    else if (action === 'copy-directory' && target.kind === 'file') {
      await copyFileText(fileParentDirectory(target.path));
    }
    else if (action === 'copy-url') await copyFileText(target.href);
    else if (action === 'open-web') window.open(target.href, '_blank', 'noopener,noreferrer');
    else if (action === 'download') {
      const url = new URL(target.href); url.searchParams.set('download', '1');
      const link = document.createElement('a'); link.href = url.href;
      link.download = ''; document.body.appendChild(link); link.click(); link.remove();
    }
  } catch (error) { await appAlert(error.message || '文件操作失败'); }
});

function inline(s, media = [], context = {}) {
  s = String(s).replace(/\u0000/g, '');
  const codeSpans = [], codeLabels = [], codeText = [];
  s = replaceInlineCodeSpans(s, raw => {
    // Markdown 代码跨度允许内容中出现更长的反引号串，例如用单反引号
    // 包住 ```python。先占位再处理图片/粗体，避免代码内容被二次解析。
    const content = raw.startsWith(' ') && raw.endsWith(' ') && /\S/.test(raw)
      ? raw.slice(1, -1) : raw;
    const code = `<code>${esc(content)}</code>`;
    codeText.push(content);
    codeLabels.push(code);
    codeSpans.push(code);
    return `\u0000CODE${codeSpans.length - 1}\u0000`;
  });
  const images = [];
  s = s.replace(RE_MD_IMAGE, (_, alt, raw) => {
    const ref = raw.replace(/^<|>$/g, '');
    const found = media.find(x => x.ref === ref);
    const src = found?.src || ref;
    const html = imageHtml({ ...(found || {}), src, alt: alt || found?.alt || '图片' }, true);
    if (!html) return `[图片: ${alt || ref}]`;
    images.push(html);
    return `\u0000IMG${images.length - 1}\u0000`;
  });
  const links = [];
  const keepLink = html => {
    links.push(html);
    return `\u0000LINK${links.length - 1}\u0000`;
  };
  const keepCodeReference = (_raw, i) => {
    const ref = codeText[+i], code = codeLabels[+i];
    const match = labdeskBase && ref.match(RE_EXPERIMENT_ID);
    if (match && (match[1] || context.cwd)) {
      return keepLink(labdeskExperimentReference(ref, code, match[1] ? '' : context.cwd));
    }
    return keepLink(referenceLink(ref, code, context) || code);
  };
  const emphasis = text => text
    .replace(/\*\*([^*\n]+)\*\*/g, '<b>$1</b>')
    .replace(/(^|[^*\w])\*([^*\n]+)\*(?!\w)/g, '$1<i>$2</i>');
  // Standard Markdown links display their label only. Keep the destination
  // in link metadata for navigation/menu actions, never append it to the label.
  s = s.replace(/\[([^\]\n]+)\]\(\s*(<[^>\n]+>|(?:[^\s()]|\([^\s()]*\))+)(?:\s+["']([^"']*)["'])?\s*\)/g,
    (_raw, label, target, title) => {
      const content = emphasis(esc(label)).replace(/\u0000CODE(\d+)\u0000/g,
        (_, i) => codeLabels[+i] || '');
      const ref = target.replace(/^<|>$/g, '');
      let html = referenceLink(ref, content, context, true) || content;
      if (title !== undefined && html.startsWith('<a ')) html = html.replace('<a ', `<a title="${esc(title)}" `);
      return keepLink(html);
    });
  const linkCandidate = (raw, offset, source) => {
    // Do not link a suffix of a scheme, identifier or email address.
    if (offset && /[\w@/\\:.-]/.test(source[offset - 1])) return raw;
    const ref = trimReference(raw);
    const html = referenceLink(ref, esc(ref), context);
    return html ? keepLink(html) + raw.slice(ref.length) : raw;
  };
  // Existing Markdown links, images and code spans are already placeholders,
  // so web linkification cannot rewrite their labels or destinations.
  s = s.replace(RE_WEB_REFERENCE, linkCandidate);
  if (labdeskBase) {
    s = s.replace(RE_EXPERIMENT_REFERENCE, (ref, prefix) => prefix || context.cwd
      ? keepLink(labdeskExperimentReference(ref, esc(ref), prefix ? '' : context.cwd)) : ref);
  }
  // Parentheses opt file references in prose into linkification. Code spans
  // are explicit references too, including outside parentheses.
  const parenthesized = (part, explicit) => {
    // A complete target may itself contain balanced parentheses. Do not split
    // a URL or a filename such as report(final).pdf into several links.
    // Preserve every delimiter, space and optional Markdown title. Only wrap
    // the existing target substring; never synthesize a label or new text.
    const match = part.match(/^(\s*)(<([^<>\n]+)>|(?:[^\s()]|\([^\s()]*\))+)(\s+(?:["'][^"']*["'])\s*|\s*)$/);
    if (match && !match[2].includes('\u0000')) {
      const ref = match[3] || match[2];
      const html = referenceLink(ref, esc(ref), context, explicit);
      if (html) return match[1] + (match[3] ? '<' : '') + keepLink(html)
        + (match[3] ? '>' : '') + match[4];
    }
    return part.replace(/\u0000CODE(\d+)\u0000/g, keepCodeReference).replace(RE_REFERENCE, linkCandidate);
  };
  const parts = [], stack = [];
  let start = 0, open = -1;
  for (let i = 0; i < s.length; i++) {
    if (s[i] === '(' || s[i] === '（') {
      if (!stack.length) open = i;
      stack.push(s[i] === '(' ? ')' : '）');
    } else if (stack.length && s[i] === stack[stack.length - 1]) {
      stack.pop();
      if (!stack.length) {
        parts.push(s.slice(start, open + 1), parenthesized(s.slice(open + 1, i), s[open - 1] === ']'), s[i]);
        start = i + 1;
      }
    }
  }
  parts.push(s.slice(start));
  s = parts.join('');
  s = s.replace(/\u0000CODE(\d+)\u0000/g, keepCodeReference);
  return emphasis(esc(s))
    .replace(/\u0000LINK(\d+)\u0000/g, (_, i) => links[+i] || '')
    .replace(/\u0000CODE(\d+)\u0000/g, (_, i) => codeSpans[+i] || '')
    .replace(/\u0000IMG(\d+)\u0000/g, (_, i) => images[+i] || '');
}

// ---------------------------------------------------------------- 事件
function selectSidebarView(view) {
  S.view = view;
  store.set('view', S.view);
  renderView();
  renderSide();
}
$('#view').onclick = e => {
  const button = e.target.closest('button[data-v]');
  if (button) selectSidebarView(button.dataset.v);
};

function renderView() {
  for (const b of $('#view').querySelectorAll('button[data-v]')) {
    const allowed = b.dataset.v !== 'group' || SessionDockCapabilities.allows('metadata');
    b.hidden = !allowed || !toolbarPins.view.has(b.dataset.v);
    const option = $(`#toolbar-view-menu button[data-v="${b.dataset.v}"]`);
    for (const button of [b, option].filter(Boolean)) {
      button.classList.toggle('on', button.dataset.v === S.view);
      button.setAttribute('aria-pressed', String(button.dataset.v === S.view));
    }
    if (option) {
      option.parentElement.hidden = !allowed;
      option.parentElement.querySelector('input').checked = toolbarPins.view.has(b.dataset.v);
    }
  }
  const mode = S.childMode === 'hidden' ? 'hidden' : S.nest ? 'nested' : 'flat';
  for (const button of $('#nest').querySelectorAll('button[data-mode]')) {
    button.hidden = !toolbarPins.nest.has(button.dataset.mode);
    const selected = button.dataset.mode === mode;
    button.classList.toggle('on', selected);
    button.setAttribute('aria-pressed', String(selected));
    const option = $(`#toolbar-nest-menu button[data-mode="${button.dataset.mode}"]`);
    if (option) {
      option.classList.toggle('on', selected);
      option.setAttribute('aria-pressed', String(selected));
      option.parentElement.querySelector('input').checked = toolbarPins.nest.has(button.dataset.mode);
    }
  }
  for (const id of ['view', 'nest', 'chips']) {
    const box = document.getElementById(id);
    box.hidden = ![...box.children].some(button => !button.hidden);
  }
}
function setChildMode(mode) {
  const wasHidden = S.childMode === 'hidden';
  if (wasHidden !== (mode === 'hidden')) {
    lazyFoldRun++;
    S.lazyOpen.clear();
    S.lazyPending.clear();
  }
  S.childMode = mode === 'hidden' ? 'hidden' : 'shown';
  S.nest = mode === 'nested';
  store.set('childMode', mode);
  store.set('nest', S.nest);
  pruneLazyRows();
  renderView();
  renderSide();
  // Invalidate in-flight list/poll responses when switching response shapes.
  if (wasHidden !== (S.childMode === 'hidden')) void loadSessions(false);
}
$('#nest').onclick = event => {
  const button = event.target.closest('button[data-mode]');
  if (button) setChildMode(button.dataset.mode);
};

for (const kind of ['view', 'nest']) {
  const box = document.getElementById(kind);
  for (const original of box.querySelectorAll('button')) {
    const button = original.cloneNode(true);
    button.removeAttribute('id');
    button.hidden = false;
    const value = kind === 'view' ? button.dataset.v : button.dataset.mode;
    toolbarOptionRow(kind, value, button);
    button.onclick = () => {
      kind === 'view' ? selectSidebarView(value) : setChildMode(value);
      closeHeaderMenu(true);
    };
  }
}
for (const trigger of document.querySelectorAll('#header-menu [data-toolbar-menu]')) {
  const menu = document.getElementById(trigger.getAttribute('aria-controls'));
  const items = () => [...menu.querySelectorAll('.toolbar-option:not([hidden]) button:not(:disabled)')];
  trigger.onclick = () => openToolbarMenu(trigger);
  trigger.onmouseenter = () => openToolbarMenu(trigger);
  bindMenuKeyboard(trigger, menu, items, () => openToolbarMenu(trigger));
  trigger.addEventListener('keydown', event => {
    if (event.key !== 'ArrowRight') return;
    event.preventDefault(); event.stopPropagation();
    openToolbarMenu(trigger); items()[0]?.focus();
  });
  // Up/Down on the parent continues navigating the first-level menu.
  trigger.onkeydown = null;
  menu.addEventListener('focusout', event => {
    if (event.relatedTarget && !event.relatedTarget.closest('#header-more, .toolbar-options')) closeHeaderMenu();
  });
  menu.addEventListener('keydown', event => {
    if (event.key !== 'ArrowLeft') return;
    event.preventDefault(); event.stopPropagation();
    closeToolbarMenus(true);
  });
}
$('#header-menu').addEventListener('mouseover', event => {
  if (event.target.closest('button:not([data-toolbar-menu])')) closeToolbarMenus();
});
renderView();

// A full render resolves filtering and hidden-parent successors. Folding only
// changes the visible rows within that same display tree, never its membership.
function sidebarNestContext() {
  return JSON.stringify([S.view, S.nest, S.childMode, S.picking, S.nestAttachUids, S.term, S.opts,
    S.activeOnly, [...S.off], HUB_MODE ? [...Nodes.off] : [], S.directories && [...S.directories]]);
}

/** Group checkbox membership and count after a branch opened or closed in place. */
function patchNestFoldGroup(group) {
  let sessionCount = 0, matchCount = 0;
  for (const row of group._rows) {
    if (!row.agent) {
      sessionCount++;
      if (S.term && sidebarMainMatches(row.s)) matchCount++;
    } else if (S.term) {
      matchCount++;
    }
  }
  group._pickUids = null;
  const head = group._head?.parentElement === group ? group._head : (group._head = group.querySelector(':scope > .ghead'));
  const count = head?.querySelector('.gcount');
  const rowCount = S.term ? matchCount : sessionCount;
  if (count && count.textContent !== String(rowCount)) {
    count.textContent = rowCount;
    head._signature = null;
  }
  paintGroupPick(group);
}

function patchNestFold(uid) {
  const side = $('#side'), tree = side?._nestTree;
  if (sidebarTextSelectionProtected() || !tree
      || tree.sessions !== S.sessions || tree.results !== S.results
      || tree.context !== sidebarNestContext()) return false;
  const node = side.querySelector(`.item[data-uid="${CSS.escape(uid)}"]`);
  const current = node?._nestRow, group = node?.closest('.group');
  const index = group?._rows?.indexOf(current) ?? -1;
  if (!current || index < 0 || !node.querySelector('.nest-caret')) return false;
  const top = side.scrollTop;
  const rows = [];
  if (sidebarNestClosed(uid)) rows.push({...current, closed: true});
  else expandRows(current.s, current.depth, tree.children, rows, new Set([uid]), new Map());
  let end = index + 1;
  while (end < group._rows.length && group._rows[end].depth > current.depth) end++;
  const oldCount = end - index - 1, delta = rows.length - 1 - oldCount;
  const highlightKey = JSON.stringify([S.term, S.opts, S.opts.regex ? regexResultRevision : 0]);
  const signatures = new Map();
  const stamp = (element, row) => {
    element._nestRow = row;
    const {signature, structure} = sidebarRowIdentity(row, pickedSessions, signatures);
    element._signature = signature;
    element._structure = structure;
    element._highlightKey = highlightKey;
  };
  const updateAncestors = patchDom => {
    let depth = current.depth;
    for (let i = index - 1; depth > 0 && i >= 0; i--) {
      const ancestor = group._rows[i];
      if (ancestor.depth >= depth || ancestor.agent) continue;
      depth = ancestor.depth;
      ancestor.kids += delta;
      if (patchDom) {
        const element = group.querySelector(`.item[data-uid="${CSS.escape(ancestor.s.uid)}"]`);
        if (element) { patchSidebarRow(element, ancestor, highlightKey); stamp(element, ancestor); }
      }
    }
    patchNestFoldGroup(group);
  };
  if (side._windowed) {
    // Windowed lists change the logical rows; reconciliation keeps unchanged elements.
    group._rows = group._rows.slice(0, index).concat(rows, group._rows.slice(end));
    group._rowOffsets = null;
    sideGeometryRevision++;
    sideGeometryCache = null;
    updateAncestors(false);
    layoutSidebarWindow({force: true, top});
    side.scrollTop = top;
    return true;
  }
  // Read the next sibling before deleting descendants; unrelated rows remain
  // connected and keep focus, text selection and all event handlers.
  let next = node.nextElementSibling;
  for (let count = 0; count < oldCount; count++) {
    const removed = next;
    next = next.nextElementSibling;
    removed.remove();
  }
  const fragment = document.createDocumentFragment();
  for (const row of rows.slice(1)) {
    const child = createSidebarRow(row);
    stamp(child, row);
    fragment.appendChild(child);
  }
  const paths = [...fragment.querySelectorAll('.cwd-path')];
  node.parentElement.insertBefore(fragment, next);
  patchSidebarRow(node, rows[0], highlightKey);
  stamp(node, rows[0]);
  group._rows = group._rows.slice(0, index).concat(rows, group._rows.slice(end));
  // Ancestor carets and the group count describe currently visible descendants,
  // including the folds nested inside the branch just opened or closed.
  updateAncestors(true);
  if (paths.length) fitTimelineDirectories(paths, timelineFitContext);
  side.scrollTop = top;
  return true;
}

let lazyFoldRun = 0;
async function toggleLazyFold(uid) {
  const session = S.sessions.find(s => s.uid === uid);
  if (!session) return;
  const opening = !S.lazyOpen.has(uid), run = ++lazyFoldRun;
  if (opening) {
    S.lazyOpen.set(uid, {source: session.source, sid: session.sid, node_id: session.node_id || ''});
    S.lazyPending.add(uid);
  } else {
    for (const child of nestDescendantUids(uid, S.sessions)) S.lazyOpen.delete(child);
    S.lazyOpen.delete(uid);
    S.lazyPending.delete(uid);
    pruneLazyRows();
  }
  renderSide();
  const loaded = await loadSessions(false, true);
  if (run !== lazyFoldRun || S.childMode !== 'hidden') return;
  if (!loaded) {
    for (const pending of S.lazyPending) S.lazyOpen.delete(pending);
    pruneLazyRows();
  }
  S.lazyPending.clear();
  renderSide();
  if (!loaded) await appAlert('子会话加载失败，请点击箭头重试');
}

/** Change only the clicked subtree; changed data or filters use the full path. */
function toggleNestFold(uid) {
  if (sidebarLazy()) { void toggleLazyFold(uid); return; }
  const folds = sidebarNestFolds();
  folds.has(uid) ? folds.delete(uid) : folds.add(uid);
  if (!S.term) store.set('nestClosed', [...S.nestClosed]);
  if (!patchNestFold(uid)) renderSide();
}

// ---------------------------------------------------------------- 栏宽拖动
const SIDE_DEFAULT = 340;

function setSideWidth(px, save) {
  if (MOBILE.matches) {
    $('#left').style.removeProperty('width');
    return;
  }
  const w = Math.round(Math.max(200, Math.min(px, window.innerWidth - 320)));
  $('#left').style.width = w + 'px';
  document.documentElement.style.setProperty('--side-width',
    document.body.classList.contains('side-collapsed') ? '0px' : w + 'px');
  if (save) store.set('width', Math.max(200, w));
}

function setSideCollapsed(collapsed, save = true) {
  collapsed = !!collapsed && !MOBILE.matches;
  if (collapsed) closeDirectoryFilter();
  document.body.classList.toggle('side-collapsed', collapsed);
  const button = $('#side-toggle');
  const label = collapsed ? '展开会话列表' : '收起会话列表';
  button.title = button.ariaLabel = label;
  button.setAttribute('aria-expanded', String(!collapsed));
  if (save) store.set('sideCollapsed', collapsed);
  const width = parseInt($('#left').style.width, 10) || store.get('width', SIDE_DEFAULT);
  document.documentElement.style.setProperty('--side-width', collapsed ? '0px' : width + 'px');
  layoutSessionHead();
  requestAnimationFrame(() => {
    if (typeof fitTerm === 'function' && T?.term) fitTerm();
  });
}

$('#side-toggle').onclick = () => setSideCollapsed(
  !document.body.classList.contains('side-collapsed'));

// 横屏手机和平板也走这套桌面分栏；手指拖动只产生 pointer/touch 事件，
// 浏览器不会为触摸合成 mousemove，所以和 #tgrip 一样用 pointer 事件加捕获。
let dragging = false;
let dragPointer = null, dragWidth = 0, dragStartWidth = 0, dragFrame = 0;
const sideDragHandle = $('#drag');
sideDragHandle.addEventListener('pointerdown', e => {
  if (e.button !== 0 || dragging) return;
  dragging = true;
  dragPointer = e.pointerId;
  dragWidth = dragStartWidth = $('#left').getBoundingClientRect().width;
  e.currentTarget.setPointerCapture?.(e.pointerId);
  document.body.classList.add('dragging');
  e.preventDefault();
});
document.addEventListener('pointermove', e => {
  if (!dragging || e.pointerId !== dragPointer) return;
  dragWidth = Math.round(Math.max(200, Math.min(e.clientX, window.innerWidth - 320)));
  if (!dragFrame) dragFrame = requestAnimationFrame(() => {
    dragFrame = 0;
    // Move only the compositor-backed guide; leave thousands of rows and the
    // terminal at their current size until the gesture finishes.
    sideDragHandle.style.transform = `translateX(${dragWidth - dragStartWidth}px)`;
  });
});
function finishSideDrag(e) {
  if (!dragging || e.pointerId !== dragPointer) return;
  const commit = e.type === 'pointerup';
  dragging = false;
  dragPointer = null;
  cancelAnimationFrame(dragFrame);
  dragFrame = 0;
  sideDragHandle.style.removeProperty('transform');
  document.body.classList.remove('dragging');
  if (commit) setSideWidth(dragWidth, true);
}
document.addEventListener('pointerup', finishSideDrag);
document.addEventListener('pointercancel', finishSideDrag);
sideDragHandle.addEventListener('lostpointercapture', finishSideDrag);
$('#drag').addEventListener('dblclick', () => setSideWidth(SIDE_DEFAULT, true));
window.addEventListener('resize', () => setSideWidth(
  parseInt($('#left').style.width, 10) || store.get('width', SIDE_DEFAULT)));
MOBILE.addEventListener?.('change', e => {
  if (e.matches) {
    const detailVisible = !!S.sel && (PROJECT_VIEW.cwd || store.get('mobilePage', 'list') === 'detail');
    // 桌面终端跨进手机断点、而手机上次停在列表时，右栏即将被 CSS 隐藏。
    // 走与返回列表相同的暂存/停用流程，详情重新出现后由 restoreTermPane
    // 按可见尺寸激活；不能把仍活跃的终端视图留在 display:none 的祖先下面。
    if (!detailVisible && typeof T !== 'undefined'
        && !$('#termpane').classList.contains('hidden')) closeTermPane(true);
    document.body.classList.toggle('mobile-detail', detailVisible);
  } else {
    document.body.classList.remove('mobile-detail');
  }
  syncSessionNotices();
  syncMobileViewport();
  setSideWidth(store.get('width', SIDE_DEFAULT));
  setSideCollapsed(store.get('sideCollapsed', false), false);
});

const searchController = SessionDockSearch.create({
  state: S, select: $, capabilities: SessionDockCapabilities, store,
  hub: HUB_MODE, sources: SOURCES, nodes: Nodes, appUrl, esc,
  resetRegexSearch, reTerm, renderSide, showSessionCount, sidebarMatchCount, refreshSearchHighlights, cancelSearchResultJump,
  renderNodes, selectedNodeIds, applyNodeState, selectSessionScope, visible,
  audit: browserAuditEvent, requestId,
  requestHeaders: trace => ({'X-SessionDock-Trace': trace, 'X-SessionDock-Page': AUDIT_PAGE_ID}),
});
// Existing sidebar and terminal callers use the same public actions.
function cancelSearch(clearQuery = false) { return searchController.cancel(clearQuery); }
function runSearch() { return searchController.run(); }
function renderOpts() { return searchController.renderOptions(); }

const appDisplayMode = matchMedia('(display-mode: standalone)');
function syncPageReload() {
  const button = $('#page-reload');
  button.hidden = !(appDisplayMode.matches || navigator.standalone === true);
  if (button.hidden && button.parentElement === $('#header-menu')) {
    button.querySelector('.menu-label')?.remove();
    button.removeAttribute('role');
    $('#header-more').before(button);
    $('#header-more').hidden = !$('#header-menu').children.length;
  }
  layoutHeader();
}
$('#page-reload').onclick = () => location.reload();
appDisplayMode.addEventListener('change', syncPageReload);
for (const id of ['new-session', 'settings', 'page-reload', 'transfer-tasks']) {
  new MutationObserver(() => layoutSessionHead()).observe(document.getElementById(id),
    {attributes: true, attributeFilter: ['hidden', 'class', 'disabled']});
}
syncPageReload();

/* ---------- 回收站 ---------- */
// 删除只是把会话文件移进 ~/.local/share/sessiondock/trash/，这里是它唯一的出口：
// 看还剩什么、放回原处、或者真的删掉。
let trashItems = [];
let trashBusy = false;
let trashScope = [];

function openTrash() {
  const dlg = $('#trash-dialog');
  if (!dlg.open) dlg.showModal();
  loadTrash();
}

async function loadTrash({ keepNote = false } = {}) {
  if (!keepNote) setTrashNote('');   // 刷新列表不能把刚做完那件事的回执抹掉
  $('#trash-list').innerHTML = '<div class="trash-empty">正在读取回收站…</div>';
  try {
    const scope = selectedNodeIds();
    const r = await fetch(appUrl('api/trash' + (HUB_MODE ? '?nodes=' + scope.join(',')
      : trashCapable() ? '?limit=200' : '')));
    const d = await r.json();
    if (!r.ok) throw new Error(d.error || r.status);
    applyNodeState(d, 'trash');
    trashScope = scope;
    trashItems = Array.isArray(d.items) ? d.items : [];
    renderTrash(d);
    return true;
  } catch (e) {
    trashItems = [];
    $('#trash-list').innerHTML = '<div class="trash-empty">读取失败</div>';
    setTrashNote('读取回收站失败: ' + e.message, true);
    return false;
  }
}

function renderTrash(info) {
  const dir = info?.dir || '';
  const total = Number.isInteger(info?.count) ? info.count : trashItems.length;
  $('#trash-sub').textContent = trashItems.length
    ? `${total} 个已删除会话 · 共 ${fmtSize(info?.size || 0)} · ${dir}`
      + (info?.next_cursor ? ` · 仅显示最近 ${trashItems.length} 条` : '')
    : `回收站是空的 · ${dir}`;
  $('#trash-purge-all').disabled = !trashItems.length;
  $('#trash-list').innerHTML = trashItems.length
    ? trashItems.map(trashRow).join('')
    : '<div class="trash-empty">没有已删除的会话</div>';
}


function trashTreeSize(it) { const count = new Set((it.sessions || []).map(m => `${m.source}:${m.sid}`)).size; return count > 1 ? count : 0; }
function trashCascadeUids(items) {
  return [...new Set(items.filter(it => it.deferred).flatMap(it => [...(it.sessions || []), ...(it.cascade_sessions || [])].map(row => row.uid)))];
}
function trashCascadeWarning(items) {
  const key = row => `${nodeOf(row.uid) || ''}:${row.source}:${row.sid}`;
  const children = [...new Map(items.filter(it => it.deferred).flatMap(it => {
    const parents = new Set((it.sessions || []).map(key));
    return (it.cascade_sessions || []).filter(row => !parents.has(key(row)));
  }).map(row => [key(row), row])).values()];
  return children.length ? `\n\n还将连同 ${children.length} 个子会话一起彻底删除（包括仍在列表和回收站中的子会话）：\n${children.map(row => '• ' + (row.title || row.sid)).join('\n')}` : '';
}

function trashRow(it) {
  const badge = SOURCES[it.source] ? icon(it.source) : '';
  const where = it.restorable
    ? `<div class="trash-origin" title="${esc(it.origin)}">${it.deferred ? '父会话可恢复；子会话彻底删除后自动清理' : trashTreeSize(it) ? '恢复整棵树到各自原路径' : '恢复到 ' + esc(shortCwd(it.origin, 200))}</div>`
    : `<div class="trash-origin warn">${esc(it.reason || '无法恢复')}</div>`;
  return `<div class="trash-item" data-id="${esc(it.id)}">
    <div class="trash-main">
      <div class="trash-title">${badge}<span>${esc(it.title)}</span></div>
      <div class="trash-meta">
        <span>${esc(fmtTime(it.deleted_at))} 删除</span>
        <span>${fmtSize(it.size)}</span>
        ${it.deferred ? '<span>待删除 · 保留子会话依赖的历史</span>' : trashTreeSize(it) ? `<span>会话树 · ${trashTreeSize(it)} 个会话</span>` : ''}
        <span class="trash-cwd" title="${esc(it.cwd)}">${esc(nodeDirectory(it, 34))}</span>
      </div>
      ${where}
    </div>
    <div class="trash-acts">
      <button type="button" class="btn" data-act="restore"${it.restorable ? '' : ' disabled'}>${trashTreeSize(it) ? '恢复整棵树' : '恢复'}</button>
      <button type="button" class="btn danger" data-act="purge">彻底删除</button>
    </div>
  </div>`;
}

function setTrashNote(text, isError = false) {
  const box = $('#trash-note');
  box.textContent = text || '';
  box.classList.toggle('err', !!text && isError);
}

async function trashPost(path, body, btn) {
  trashBusy = true;
  if (btn) btn.disabled = true;
  try {
    return await postJson(path, body, {fallback: s => `请求失败: ${s}`});
  } catch (e) {
    setTrashNote(e.status ? e.message : '请求失败: ' + e.message, true);
    return null;
  } finally {
    trashBusy = false;
    if (btn) btn.disabled = false;
  }
}

$('#trash-list').onclick = async e => {
  const btn = e.target.closest('button[data-act]');
  if (!btn || trashBusy) return;
  const id = btn.closest('.trash-item')?.dataset.id;
  const item = trashItems.find(x => x.id === id);
  if (!item) return;
  if (btn.dataset.act === 'restore') {
    const d = await trashPost('api/trash/restore', { id: item.id }, btn);
    if (!d) return;
    if (await loadTrash({ keepNote: true })) {
      setTrashNote(trashTreeSize(item) ? `已恢复「${item.title}」整棵会话树，共 ${trashTreeSize(item)} 个会话。` : `已恢复「${item.title}」到 ${d.path}`);
    }
    cancelSearch(true);
    await loadSessions(true);       // 恢复的会话立即回到左侧列表
    return;
  }
  const subject = trashTreeSize(item) ? `会话树「${item.title}」（${trashTreeSize(item)} 个会话）` : `「${item.title}」`;
  if (!await appConfirm(`彻底删除${subject}?\n\n文件将从磁盘移除, 不可恢复。${trashCascadeWarning([item])}`, {ok:'彻底删除', danger:true})) return;
  const d = await trashPost('api/trash/purge', { id: item.id, uids: trashCascadeUids([item]) }, btn);
  if (!d) return;
  if (await loadTrash({ keepNote: true })) {
    const failed = (d.errors || []).length;
    setTrashNote(failed ? `彻底删除失败：${d.errors.join('；')}` : `已彻底删除「${item.title}」, 释放 ${fmtSize(d.freed || 0)}`, !!failed);
  }
  await loadSessions(true);
};

async function purgeAllTrash() {
  if (!trashItems.length || trashBusy) return;
  if (!await appConfirm(`清空回收站?\n\n将从磁盘彻底删除 ${trashItems.length} 个${trashItems.some(trashTreeSize) ? '回收站条目（包含完整会话树）' : '会话'}, 不可恢复。${trashCascadeWarning(trashItems)}`, {ok:'清空回收站', danger:true})) return;
  const d = await trashPost('api/trash/purge' + (HUB_MODE ? '?nodes=' + trashScope.join(',') : ''),
    { all: true, uids: trashCascadeUids(trashItems) }, $('#trash-purge-all'));
  if (!d) return;
  const failed = (d.errors || []).length;
  if (await loadTrash({ keepNote: true })) {
    setTrashNote(`已彻底删除 ${d.removed || 0} 个会话, 释放 ${fmtSize(d.freed || 0)}`
      + (failed ? `; ${failed} 个失败: ${d.errors[0]}` : ''), !!failed);
  }
  await loadSessions(true);
}

$('#trash').onclick = openTrash;
$('#trash-reload').onclick = () => loadTrash();
$('#trash-purge-all').onclick = purgeAllTrash;
$('#trash-close').onclick = $('#trash-done').onclick = () => $('#trash-dialog').close();
$('#trash-dialog').addEventListener('click', e => {
  if (e.target === $('#trash-dialog')) $('#trash-dialog').close();
});

// 终端后端是每台机器的服务端设置，不进 localStorage：换个浏览器看到的必须是同一份。
// 机器的名称和配色都保存在中央服务端；接入和移除机器仍是服务器操作。
const MACHINE_COLORS = [
  ['', '默认'], ['blue', '蓝'], ['violet', '紫'], ['amber', '琥珀'], ['teal', '青'],
  ['rose', '玫红'], ['lime', '青柠'], ['cyan', '天蓝'], ['fuchsia', '品红'],
];

function machineTargets() {
  if (typeof T === 'undefined' || !T.listLoaded) return [];
  if (!HUB_MODE) {
    return T.enabled
      ? [{id: '', name: '本机', color: '', online: true, local: true, enabled: true}] : [];
  }
  // 按注册表顺序列全部机器，停用的原位留着（只剩勾选框能把它接回来），不往后挪
  const machines = Nodes.machines.length ? Nodes.machines : Nodes.list;
  return machines.map(node => {
    const on = node.enabled !== false;
    const cap = on ? Nodes.capabilities[node.id] || {} : {};
    return {id: node.id, name: node.name, color: node.color || '',
            online: on ? node.online : null, local: false, enabled: on,
            terminal: !!cap.enabled};
  });
}

function setMachineNote(text, isError = false) {
  const note = $('#machine-note');
  note.textContent = text || '';
  note.hidden = !text;
  note.dataset.state = isError ? 'error' : 'ok';
}

function renderMachineSettings() {
  renderClientMatrix();
  const rows = $('#machine-rows');
  const targets = machineTargets();
  const active = document.activeElement;
  // 正在输入机器名时不要重绘，否则光标和未提交的文字都会没；拖动中也不能换 DOM
  if (active && rows.contains(active) && active.tagName === 'INPUT' && active.type === 'text') return;
  if (machineDrag) return;
  if (machineOrderTimer) return;      // 键盘排序尚未提交：别用服务端的旧顺序盖掉它
  closeMachinePalette();
  const focusedGrip = active?.dataset?.machineGrip;
  rows.textContent = '';
  if (!targets.length) {
    const empty = document.createElement('p');
    empty.className = 'setting-note';
    empty.textContent = '暂无可用机器。';
    rows.append(empty);
    return;
  }
  for (const target of targets) {
    rows.append(machineRow(target));
  }
  if (focusedGrip) $(`[data-machine-grip="${focusedGrip}"]`)?.focus();   // 方向键挪完焦点留在原行
}

// 机器的配色就是名字左边那个色块：点开直接挑，右边不再重复一栏下拉。
let machinePalette = null;

function closeMachinePalette() {
  if (!machinePalette) return;
  machinePalette.palette.hidden = true;
  machinePalette.button.setAttribute('aria-expanded', 'false');
  machinePalette = null;
}

function machineColor(target) {
  const wrap = document.createElement('div');
  wrap.className = 'machine-color';
  if (target.local) {                  // 本机没有注册表，也就没有可改的配色
    const swatch = document.createElement('span');
    swatch.className = 'machine-swatch';
    swatch.dataset.nodeColor = target.color;
    wrap.append(swatch);
    return wrap;
  }

  const label = (MACHINE_COLORS.find(([value]) => value === target.color) || ['', '默认'])[1];
  const button = document.createElement('button');
  button.type = 'button';
  button.className = 'machine-swatch';
  button.dataset.nodeColor = target.color;
  button.dataset.machineColor = target.id;
  button.setAttribute('aria-haspopup', 'true');
  button.setAttribute('aria-expanded', 'false');
  button.setAttribute('aria-label', `${target.name} 的配色：${label}`);

  const palette = document.createElement('div');
  palette.className = 'machine-palette';
  palette.setAttribute('role', 'listbox');
  palette.setAttribute('aria-label', `${target.name} 的配色`);
  palette.hidden = true;
  for (const [value, name] of MACHINE_COLORS) {
    const option = document.createElement('button');
    option.type = 'button';
    option.className = 'machine-swatch';
    option.dataset.nodeColor = value;
    option.setAttribute('role', 'option');
    option.setAttribute('aria-selected', String(value === target.color));
    option.setAttribute('aria-label', name);
    option.title = name;
    option.onclick = async () => {
      closeMachinePalette();
      await saveMachine(target, {color: value}, button);
      $(`[data-machine-color="${target.id}"]`)?.focus();
    };
    palette.append(option);
  }

  button.onclick = () => {
    const wasOpen = !palette.hidden;
    closeMachinePalette();
    if (wasOpen) return;
    palette.hidden = false;
    button.setAttribute('aria-expanded', 'true');
    machinePalette = {wrap, button, palette};
    palette.querySelector('[aria-selected="true"]')?.focus();
  };
  wrap.append(button, palette);
  return wrap;
}

document.addEventListener('pointerdown', event => {
  if (machinePalette && !machinePalette.wrap.contains(event.target)) closeMachinePalette();
});

$('#settings-dialog').addEventListener('keydown', event => {
  if (event.key !== 'Escape' || !machinePalette) return;
  const button = machinePalette.button;   // Esc 先收调色板，别顺手把设置框也关了
  closeMachinePalette();
  button.focus();
  event.preventDefault();
  event.stopPropagation();
});

function machineRow(target) {
  const row = document.createElement('div');
  row.className = 'machine-row' + (target.enabled === false ? ' machine-off' : '');
  row.dataset.machine = target.id;

  const head = document.createElement('div');
  head.className = 'machine-head';
  if (!target.local) {
    // 顺序由用户拖出来（键盘用方向键），机器筛选和新建会话下拉都按这个顺序
    const grip = document.createElement('button');
    grip.type = 'button';
    grip.className = 'machine-grip';
    grip.dataset.machineGrip = target.id;
    grip.title = '拖动调整顺序；也可按 ↑ ↓';
    grip.setAttribute('aria-label', `调整 ${target.name} 的顺序：拖动，或按上下方向键`);
    grip.innerHTML = '<span aria-hidden="true">⋮⋮</span>';
    grip.onpointerdown = event => startMachineDrag(event, row, grip);
    grip.onkeydown = event => {
      const step = {ArrowUp: -1, ArrowDown: 1}[event.key];
      if (!step) return;
      event.preventDefault();
      moveMachineRow(row, step);
    };
    head.append(grip);
    // 双系统的两台机器一台开着另一台必然关着：没勾选的不显示、不检查，就当不存在
    const toggle = document.createElement('input');
    toggle.type = 'checkbox';
    toggle.className = 'machine-enabled';
    toggle.checked = target.enabled !== false;
    toggle.title = toggle.checked ? '取消勾选后这台机器不显示、不检查' : '勾选后重新接入这台机器';
    toggle.setAttribute('aria-label', `启用 ${target.name}`);
    toggle.onchange = () => void saveMachine(target, {enabled: toggle.checked}, toggle);
    head.append(toggle);
  }
  head.append(machineColor(target));

  if (target.local) {
    const label = document.createElement('b');
    label.textContent = target.name;
    head.append(label);
  } else {
    const name = document.createElement('input');
    name.type = 'text';
    name.value = target.name;
    name.maxLength = 80;
    name.setAttribute('aria-label', `${target.name} 的名称`);
    name.onchange = () => void saveMachine(target, {name: name.value}, name);
    name.onkeydown = event => {
      if (event.key !== 'Enter' || event.isComposing || event.keyCode === 229) return;
      event.preventDefault();
      name.blur();
    };
    head.append(name);
  }
  row.append(head);
  return row;
}

// ---- AI 客户端矩阵：每台机器 × 每种客户端的版本、是否最新与手动更新 ----
// 每台机器自己回答 api/clients（中央经 api/nodes/<id>/ 直连那台机器），连同它查到
// 的最新版本号。更新在那台机器上后台跑 CLI 自带的 update，不经过任何会话；页面
// 每 2 秒轮询到它结束。
const machineClients = new Map();        // 机器 id → 版本查询结果与正在提交的更新
const machineClientPolls = new Map();    // 机器 id → 轮询定时器
const CLIENT_POLL_MS = 2000;

function machineApi(target, path) {
  return target.local ? path : `api/nodes/${target.id}/${path}`;
}

function clientName(client) {
  return SOURCES[client.source]?.name || client.source;
}

function clientUpdateSummary(target, client) {
  const update = client.update || {};
  const name = `${target.name}：${clientName(client)}`;
  if (update.ok) {
    const version = update.after;
    if (!version) return `${name} 更新命令已完成，未读到当前版本。`;
    if (update.before && update.before !== version) return `${name} 已更新 ${update.before} → ${version}。`;
    if (client.latest && compareVersions(version, client.latest) >= 0) {
      return `${name} 已是最新版本 ${version}。`;
    }
    return `${name} 更新命令已完成，当前${update.before ? '仍' : '版本'}为 ${version}。`;
  }
  const last = String(update.output || '').trim().split('\n').pop() || '';
  const code = update.code == null ? '' : `（退出码 ${update.code}）`;
  return `${name} 更新失败${code}${last ? `：${last}` : '。'}`;
}

function scheduleMachineClients(target) {
  clearTimeout(machineClientPolls.get(target.id));
  machineClientPolls.delete(target.id);
  // 更新在跑、或那台机器还在查最新版本（走外网，可能慢）时继续轮询
  if (!(machineClients.get(target.id)?.clients || [])
    .some(client => client.update?.running || client.latest_state === 'pending')) return;
  machineClientPolls.set(target.id, setTimeout(() => void loadMachineClients(target), CLIENT_POLL_MS));
}

function machineClientEntry(target) {
  const entry = machineClients.get(target.id) || {clients: null, error: '', seq: 0, submitting: new Set()};
  machineClients.set(target.id, entry);
  return entry;
}

async function loadMachineClients(target) {
  const entry = machineClientEntry(target);
  // 更新开始后才发出的答复才算数：早先那次读取若晚到，会把本地刚标上的
  // "更新中"当成已结束，报出上一次更新的结果
  const seq = ++entry.seq;
  entry.loading = true;
  if (!entry.clients) renderClientMatrix();
  try {
    const response = await fetch(appUrl(machineApi(target, 'api/clients')), {cache: 'no-store'});
    const data = await response.json().catch(() => ({}));
    if (seq !== entry.seq) return;
    if (response.status === 404 && !data.code) throw new Error('这台机器的 SessionDock 版本不支持查看客户端');
    if (!response.ok || data.error) throw new Error(data.error || `请求失败（HTTP ${response.status}）`);
    const before = new Map((entry.clients || []).map(client => [client.id, client]));
    entry.clients = Array.isArray(data.clients) ? data.clients : [];
    entry.error = '';
    // 本页看着跑完的更新才报结果；打开设置时早已结束的只留在悬停提示里
    for (const client of entry.clients) {
      if (!entry.submitting.has(client.id) && before.get(client.id)?.update?.running
          && client.update && !client.update.running) {
        setMachineNote(clientUpdateSummary(target, client), !client.update.ok);
      }
    }
  } catch (error) {
    if (seq !== entry.seq) return;
    entry.error = error.message || String(error);
  } finally {
    if (seq === entry.seq) entry.loading = false;
  }
  renderClientMatrix();
  scheduleMachineClients(target);
}

// 版本号按数字段比较；核心相同时带预发布后缀的更旧。无法比较时当作相同。
function compareVersions(a, b) {
  const parts = v => String(v).split('-')[0].split('.').map(n => parseInt(n, 10));
  const [x, y] = [parts(a), parts(b)];
  for (let i = 0; i < Math.max(x.length, y.length); i++) {
    const d = (x[i] || 0) - (y[i] || 0);
    if (Number.isNaN(d)) return 0;
    if (d) return Math.sign(d);
  }
  return String(a).includes('-') === String(b).includes('-') ? 0 : String(a).includes('-') ? -1 : 1;
}

// 列只含至少一台机器装了的客户端；行是启用的机器，机器列表的顺序
function renderClientMatrix() {
  const box = $('#client-matrix');
  if (!box) return;
  const machines = machineTargets().filter(target => target.enabled !== false);
  const installed = entry => (entry?.clients || []).filter(client => client.installed);
  const sources = Object.keys(SESSIONDOCK_CLIS).filter(source =>
    machines.some(target => installed(machineClients.get(target.id)).some(client => client.source === source)));
  box.textContent = '';
  if (!machines.length) return;
  // 同一个软件的参照版本：各机器查到的最新版本与各机器已装版本中最大的。一台
  // 机器没查到（外网慢或失败）时借用别的机器的结果；别的机器装得更新也说明能升级。
  const reference = {};
  const published = new Set();   // 至少一台机器查到了最新版本的软件
  for (const target of machines) {
    for (const client of installed(machineClients.get(target.id))) {
      if (client.latest) published.add(client.source);
      for (const version of [client.latest, client.version]) {
        if (version && (!reference[client.source] || compareVersions(version, reference[client.source]) > 0)) {
          reference[client.source] = version;
        }
      }
    }
  }
  const table = document.createElement('table');
  table.className = 'client-matrix';
  const head = table.createTHead().insertRow();
  for (const label of ['机器', ...sources.map(source => SOURCES[source]?.name || source)]) {
    const th = document.createElement('th');
    th.scope = 'col';
    th.textContent = label;
    head.append(th);
  }
  const body = table.createTBody();
  for (const target of machines) {
    const row = body.insertRow();
    row.dataset.machine = target.id;
    const name = document.createElement('th');
    name.scope = 'row';
    const swatch = document.createElement('span');
    swatch.className = 'machine-swatch';
    swatch.dataset.nodeColor = target.color;
    name.append(swatch, document.createTextNode(target.name));
    row.append(name);
    const entry = machineClients.get(target.id);
    // 连不上这台机器就是离线；"失败"只留给更新命令本身（退出码非 0）
    const unreachable = target.online === false || (entry?.error && !entry.clients);
    const status = unreachable ? '离线' : !entry || (entry.loading && !entry.clients) ? '…' : '';
    if (status) {
      const cell = row.insertCell();
      cell.colSpan = Math.max(1, sources.length);
      cell.className = 'client-status';
      cell.textContent = status;
      if (entry?.error) cell.title = entry.error;
      continue;
    }
    for (const source of sources) {
      const client = installed(entry).find(item => item.source === source);
      const cell = row.insertCell();
      cell.dataset.clientSource = source;
      if (client) fillClientCell(cell, target, client, reference[source], published.has(source),
        entry.submitting.has(client.id));
      else {
        cell.className = 'client-missing';
        cell.textContent = '无';
      }
    }
  }
  box.append(table);
}

// 格子只有版本号和一个 ↑：有新版时 ↑ 高亮；最新版本号、更新结果都在悬停提示里
// 能不能升级看参照版本；自己的最新版本还没查到但别的机器已给出参照时照样能判断。
// 只有这台机器和别的机器都没给出更高版本、自己又没查到时才是 unknown（↑ 变淡）。
function fillClientCell(cell, target, client, reference, published, submitting) {
  const running = submitting || !!client.update?.running;
  const outdated = client.version && reference && compareVersions(client.version, reference) < 0;
  cell.dataset.state = running ? 'running' : outdated ? 'outdated'
    : client.version && published ? 'current' : 'unknown';
  const version = document.createElement('code');
  version.className = 'client-version';
  version.textContent = client.version || '?';
  const button = document.createElement('button');
  button.type = 'button';
  button.className = 'client-update';
  button.textContent = running ? '…' : '↑';
  button.disabled = running;
  button.setAttribute('aria-label', `更新 ${target.name} 上的 ${clientName(client)}`);
  button.onclick = () => void updateMachineClient(target, client);
  const lookup = client.latest_state === 'pending' ? '正在查询最新版本'
    : client.latest_state === 'failed' ? '最新版本查询失败' : '';
  const tips = [client.detail || '',
    outdated ? `可更新到 ${reference}` : cell.dataset.state === 'current' ? `已是最新（${reference}）`
      : '未查到最新版本',
    lookup];
  if (client.update && !running) {
    tips.push(clientUpdateSummary(target, client));
    if (client.update.output) tips.push(client.update.output);
  }
  cell.title = tips.filter(Boolean).join('\n\n');
  const wrap = document.createElement('span');
  wrap.className = 'client-cell';
  wrap.append(version, button);
  cell.append(wrap);
}

async function updateMachineClient(target, client) {
  const entry = machineClientEntry(target);
  if (entry.submitting.has(client.id) || client.update?.running) return;
  // 版本轮询会替换整张表和 client 对象，提交状态单独按客户端记录。
  entry.submitting.add(client.id);
  setMachineNote(`${target.name}：正在更新 ${clientName(client)}…`);
  renderClientMatrix();
  try {
    const response = await fetch(appUrl(machineApi(target, 'api/clients/update')), {
      method: 'POST', headers: {'Content-Type': 'application/json'},
      body: JSON.stringify({id: client.id}),
    });
    const data = await response.json().catch(() => ({}));
    const alreadyRunning = response.status === 409 && data.code === 'client_update_running';
    if (!alreadyRunning && (!response.ok || data.error)) {
      throw new Error(data.error || `请求失败（HTTP ${response.status}）`);
    }
    // 回执之后只采信新的读取，并在当前快照上记下进行中，以便捕捉快速结束的更新。
    const current = entry.clients?.find(item => item.id === client.id);
    if (current) current.update = {...current.update, running: true};
    entry.seq++;
    entry.loading = false;
  } catch (error) {
    setMachineNote(`${target.name}：${clientName(client)} 更新失败：${error.message || error}`, true);
  } finally {
    entry.submitting.delete(client.id);
    renderClientMatrix();
    scheduleMachineClients(target);
  }
}

// 两类请求的路径不同：展示属性是中央自己的接口，终端后端要转发给那台机器。
async function machineSettingsRequest(url, body) {
  const traceId = requestId(), started = performance.now();
  try {
    const data = await postJson(url, body, {
      checkError: true, fallback: s => `请求失败（HTTP ${s}）`,
      headers: {'X-SessionDock-Page': AUDIT_PAGE_ID, 'X-SessionDock-Trace': traceId},
    });
    browserAuditEvent('settings.saved', {url, status: 200, duration_ms: performance.now() - started}, {traceId});
    return data;
  } catch (error) {
    browserAuditEvent('settings.save_failed', {url, status: error.status ?? null, duration_ms: performance.now() - started},
      {traceId, severity: 'error'});
    throw error;
  }
}

async function machinePost(url, body, control) {
  control.disabled = true;
  setMachineNote('正在保存…');
  try {
    return await machineSettingsRequest(url, body);
  } finally {
    control.disabled = false;
  }
}

// ---- 机器顺序：指针拖动 + 方向键 ----
let machineDrag = null;
let machineOrderTimer = 0;
let machineOrderVersion = 0;   // 每次用户排序 +1；旧保存的重画不覆盖更新的顺序

function startMachineDrag(event, row, grip) {
  if (event.button !== 0 || machineDrag) return;
  event.preventDefault();
  const rows = $('#machine-rows');
  const before = [...rows.children].map(r => r.dataset.machine);
  machineDrag = {row, grip, before};
  row.classList.add('dragging');
  // 监听放在 document 上：行一被 insertBefore 挪动，浏览器就会释放指针捕获，
  // 捕获在把手上的话第一次换位之后就收不到 pointermove 了
  const move = e => {
    if (e.pointerId !== event.pointerId) return;
    // 拿指针所在的那一行当目标：在它上半就插到它前面，下半就插到它后面
    const y = e.clientY;
    for (const other of rows.children) {
      if (other === row) continue;
      const r = other.getBoundingClientRect();
      if (y < r.top || y > r.bottom) continue;
      const after = y > r.top + r.height / 2;
      const want = after ? other.nextSibling : other;
      if (want !== row && want !== row.nextSibling) rows.insertBefore(row, want);
      break;
    }
  };
  const finish = e => {
    if (e.pointerId !== event.pointerId) return;
    document.removeEventListener('pointermove', move);
    document.removeEventListener('pointerup', finish);
    document.removeEventListener('pointercancel', finish);
    row.classList.remove('dragging');
    const dragged = machineDrag;
    machineDrag = null;
    const after = [...rows.children].map(r => r.dataset.machine);
    if (after.join() !== dragged.before.join()) { machineOrderVersion++; void saveMachineOrder(after); }
  };
  document.addEventListener('pointermove', move);
  document.addEventListener('pointerup', finish);
  document.addEventListener('pointercancel', finish);
}

function moveMachineRow(row, step) {
  const rows = $('#machine-rows');
  const target = step < 0 ? row.previousElementSibling : row.nextElementSibling?.nextElementSibling;
  if (step < 0 && !row.previousElementSibling) return;
  if (step > 0 && !row.nextElementSibling) return;
  rows.insertBefore(row, target || null);
  row.querySelector('.machine-grip')?.focus();
  machineOrderVersion++;
  // 顺序在按键当下就定下来：防抖期间若有一次周期性的机器列表刷新重画了行，
  // 定时器再去读 DOM 会拿到服务端的旧顺序，把用户刚按出来的顺序提交丢。
  const ids = [...rows.children].map(r => r.dataset.machine);
  clearTimeout(machineOrderTimer);   // 连按几下只提交最后的顺序
  machineOrderTimer = setTimeout(() => {
    machineOrderTimer = 0;
    void saveMachineOrder(ids);
  }, 400);
}

async function saveMachineOrder(ids) {
  // 一次保存的"重载 + 重画"只在没有更新的用户排序时进行：拖动后的重载若晚于
  // 紧接着的键盘排序，重画会把新顺序盖回旧的，随后的防抖保存再把旧顺序提交上去。
  const version = machineOrderVersion;
  const current = () => version === machineOrderVersion;
  try {
    const data = await machineSettingsRequest('api/nodes/order', {ids});
    setMachineNote('顺序已保存。');
    if (!current()) return;             // 更新的排序正在保存，它会自己重载
    Nodes.machines = data.machines;
    await loadNodes();                  // 机器筛选和新建会话下拉跟着换顺序
    if (current()) renderMachineSettings();
  } catch (error) {
    setMachineNote(`顺序保存失败：${error.message || error}`, true);
    if (!current()) return;
    await loadNodes().catch(() => {});
    if (current()) renderMachineSettings();   // 回到服务端仍然认的顺序
  }
}

async function saveMachine(target, patch, control) {
  if (target.local) return;                 // 本机模式没有注册表，没有可改的机器身份
  const before = {name: target.name, color: target.color, enabled: target.enabled !== false};
  if ((patch.name ?? target.name) === target.name && (patch.color ?? target.color) === target.color
      && (patch.enabled ?? before.enabled) === before.enabled) return;
  try {
    const data = await machinePost(`api/nodes/${target.id}/display`, patch, control);
    Object.assign(target, {name: data.node.name, color: data.node.color, enabled: data.node.enabled});
    const node = Nodes.list.find(n => n.id === target.id);
    if (node) Object.assign(node, {name: data.node.name, color: data.node.color});
    if (data.node.enabled !== before.enabled) {
      // 机器出现或消失：机器筛选、会话列表、终端能力都要按新的机器集合重来
      setMachineNote(data.node.enabled ? `已重新接入 ${data.node.name}，正在检查…`
        : `已停用 ${data.node.name}：不显示、不检查，视同不存在。`);
      await loadNodes();
      renderMachineSettings();
      await Promise.allSettled([loadSessions(true), refreshLive(true),
        typeof loadTermList === 'function' ? loadTermList() : null]);
      renderMachineSettings();
      return;
    }
    setMachineNote(`已保存 ${data.node.name}。`);
    if (typeof renderNodes === 'function') renderNodes();
    renderMachineSettings();
  } catch (error) {
    if (control.type === 'checkbox') control.checked = before.enabled;
    else if (control.tagName === 'INPUT') control.value = before.name;
    else renderMachineSettings();       // 色块回到服务端仍然认的那个颜色
    setMachineNote(`保存失败：${error.message || error}`, true);
  }
}

// 控制台粘贴文件：默认关；开启后粘贴的文件存入会话目录并把路径填入终端（term.js）。
function consolePasteFilesEnabled() {
  return store.get('consolePasteFiles', false) === true;
}

function showSettingsTab(name) {
  if (!['appearance', 'features', 'machines'].includes(name)) name = 'appearance';
  for (const tab of document.querySelectorAll('.settings-tab')) {
    const on = tab.dataset.tab === name;
    tab.classList.toggle('on', on);
    tab.ariaSelected = String(on);
    tab.tabIndex = on ? 0 : -1;
  }
  $('#settings-appearance').hidden = name !== 'appearance';
  $('#settings-features').hidden = name !== 'features';
  $('#settings-machines').hidden = name !== 'machines';
  $('#settings-sub').textContent = name === 'machines'
    ? '机器设置保存在中央服务端，所有浏览器一致'
    : name === 'features' ? '功能偏好保存在此浏览器' : '界面偏好保存在浏览器';
  store.set('settingsTab', name);
  if (name === 'machines') {
    renderMachineSettings();
    for (const target of machineTargets()) {
      if (target.enabled !== false && target.online !== false
          && !machineClientPolls.has(target.id)) void loadMachineClients(target);
    }
  }
}

const settingsTabs = [...document.querySelectorAll('.settings-tab')];
for (const [index, tab] of settingsTabs.entries()) {
  tab.onclick = () => showSettingsTab(tab.dataset.tab);
  tab.onkeydown = event => {
    const last = settingsTabs.length - 1;
    const next = {ArrowLeft: index === 0 ? last : index - 1,
      ArrowRight: index === last ? 0 : index + 1, Home: 0, End: last}[event.key];
    if (next === undefined) return;
    event.preventDefault();
    for (const candidate of settingsTabs) candidate.tabIndex = candidate === settingsTabs[next] ? 0 : -1;
    settingsTabs[next].focus();
  };
}

$('.settings-tabs').addEventListener('focusout', event => {
  if (event.currentTarget.contains(event.relatedTarget)) return;
  for (const tab of settingsTabs) tab.tabIndex = tab.ariaSelected === 'true' ? 0 : -1;
});

for (const select of document.querySelectorAll('[data-agent-start-mode]')) {
  select.onchange = () => {
    store.set('agentStartMode.' + select.dataset.agentStartMode, select.value);
    refreshSessionRunControls();
  };
}

function openSettings() {
  for (const select of document.querySelectorAll('[data-agent-start-mode]'))
    select.value = agentStartMode(select.dataset.agentStartMode);
  applyInterfaceScale();
  $('#setting-font').value = store.get('font', 'ubuntu');
  $('#setting-theme').value = store.get('theme', 'system');
  $('#setting-list-path').value = timelineTintOnly ? 'tint' : 'full';
  $('#setting-cache').value = String(cacheLimitMb);
  $('#setting-sleep').value = String(SessionDockSleep.minutes);
  $('#setting-stop-concurrency').value = String(sessionStopConcurrency());
  $('#setting-cleanup-days').value = String(sessionCleanupDays());
  $('#setting-console-paste-files').checked = consolePasteFilesEnabled();
  setMachineNote('');
  showSettingsTab(store.get('settingsTab', 'appearance'));
  $('#settings-dialog').showModal();
}

$('#settings').onclick = openSettings;
$('#settings-dialog').addEventListener('click', e => {
  if (e.target === $('#settings-dialog')) $('#settings-dialog').close();
});
let scaleSliderActive = false;
$('#setting-scale').onpointerdown = e => {
  scaleSliderActive = true;
  showScaleIndicator(e.target.value, true);
};
$('#setting-scale').oninput = e => {
  applyInterfaceScale(e.target.value, true);
  showScaleIndicator(e.target.value, scaleSliderActive);
};
const finishScaleSlider = () => {
  if (!scaleSliderActive) return;
  scaleSliderActive = false;
  showScaleIndicator(interfaceScale());
};
window.addEventListener('pointerup', finishScaleSlider);
window.addEventListener('pointercancel', finishScaleSlider);
$('#setting-scale').onblur = finishScaleSlider;
$('#setting-scale-reset').onclick = () => {
  applyInterfaceScale(100, true);
  showScaleIndicator(100);
};
$('#setting-font').onchange = e => applyFont(e.target.value, true);
$('#setting-theme').onchange = e => applyTheme(e.target.value, true);
$('#setting-list-path').onchange = e => setTimelineTintOnly(e.target.value === 'tint');
$('#setting-cache').onchange = e => {
  cacheLimitMb = Math.max(0, +e.target.value || 0);
  CACHE_MAX_BYTES = cacheLimitMb ? cacheLimitMb * 1024 * 1024 : Infinity;
  store.set('cacheMb', cacheLimitMb);
  trimCache();
};
$('#setting-stop-concurrency').onchange = e => store.set('stopConcurrency', Number(e.target.value));
$('#setting-cleanup-days').onchange = e => {
  const days = Number(e.target.value);
  if (Number.isInteger(days) && days > 0) store.set('cleanupDays', days);
  e.target.value = String(sessionCleanupDays());
  paintCleanupCount();
};
$('#setting-console-paste-files').onchange = e => store.set('consolePasteFiles', e.target.checked === true);

document.addEventListener('keydown', e => {
  if (e.key !== 'Escape') return;
  if (globalThis.SessionDockGroups?.escapeMenu()) return;
  if (!$('#item-menu').hidden || !$('#pick-menu').hidden) return closeItemMenu();
  if (S.nestAttach) return setNestAttach('');
  if (S.picking) return setPicking(false);
  $('#q').blur();
});

// SessionDock 是前身服务的替代品而非开发版：没有常驻横幅。只有能力声明
// 本身无法解析（capabilities.js 失效关闭）时才提示检查服务配置。
const backendNotice = $('#backend-notice');
if (backendNotice && SessionDockCapabilities.config.configuration_error) {
  backendNotice.textContent = '能力配置无效，请检查服务配置。';
  backendNotice.hidden = false;
}
setSideWidth(store.get('width', SIDE_DEFAULT));
setSideCollapsed(store.get('sideCollapsed', false), false);
renderOpts();
renderPickBar();
renderView();
ensureConsolePlaceholder();
void refreshCleanupCount();
pollLive();   // 终端面板由 term.js 自己初始化 (它在本文件之后加载)
function uidOfDeepLink(spec, sessions = S.sessions, node = deepNode()) {
  if (!spec) return null;
  const cut = spec.indexOf(':');
  const source = cut > 0 ? spec.slice(0, cut) : null;
  const sid = cut > 0 ? spec.slice(cut + 1) : spec;
  const matches = sessions.filter(s => s.sid === sid && (!source || s.source === source) && (!node || s.node_id === node));
  const byUid = new Map(matches.map(row => [row.uid, row]));
  // Verified rollout generations share one native ID. Collapse only explicit
  // continuations within this identity and machine; independent copies remain ambiguous.
  const current = new Set(matches.map(row => {
    const seen = new Set();
    while (row.continued_in) {
      if (seen.has(row.uid)) return null;
      seen.add(row.uid);
      const next = byUid.get(row.continued_in);
      if (!next || next.source !== row.source || (next.node_id || '') !== (row.node_id || '')) break;
      row = next;
    }
    return row.uid;
  }));
  const specifiedNode = typeof nodeOf === 'function' ? nodeOf(spec) : '';
  const localAlias = specifiedNode ? spec.replace(`kiro:${specifiedNode}~`, 'kiro:') : spec;
  const aliases = source === 'kiro' ? sessions.filter(row => row.source === 'kiro'
    && (!node || row.node_id === node)
    && (!specifiedNode || row.node_id === specifiedNode)
    && (row.aliases || []).some(alias => alias === spec || alias === localAlias
      || (row.node_id && alias === `kiro:${row.node_id}~${sid}`))) : [];
  const aliasUids = new Map(aliases.map(row => [row.uid, row]));
  const hit = (matches.length === 1 ? matches[0]
    : current.size === 1 ? byUid.get(current.values().next().value) : null)
    || sessions.find(s => s.uid === spec && (!node || s.node_id === node))
    || (aliasUids.size === 1 ? aliasUids.values().next().value : null);
  return hit ? hit.uid : null;
}
function agentOfDeepLink(spec, sessions = S.sessions, node = deepNode()) {
  if (!spec) return null;
  const cut=spec.indexOf(':');
  const source=cut>0 ? spec.slice(0,cut) : null;
  const id=cut>0 ? spec.slice(cut+1) : spec;
  const matches=sessions.filter(s=>(!source || s.source===source) && (!node || s.node_id===node))
    .flatMap(s=>(s.agent_items || []).filter(a=>a.id===id).map(a=>({uid:s.uid,agent:a.id})));
  return matches.length===1 ? matches[0] : null;
}
function routeSession(spec, sessions = S.sessions, node = deepNode()) {
  const marker = spec.indexOf('/agent:');
  if (marker >= 0) {
    const uid = uidOfDeepLink(spec.slice(0, marker), sessions, node);
    const id = spec.slice(marker + 7);
    const item = sessions.find(s => s.uid === uid)?.agent_items?.find(a => a.id === id || a.id === 'agent-' + id);
    return uid && item ? {uid, agent: item.id} : null;
  }
  const uid = uidOfDeepLink(spec, sessions, node);
  return uid ? {uid, agent: null} : agentOfDeepLink(spec, sessions, node);
}
function hasSdkReceiptSource(spec) {
  const colon = spec?.indexOf(':') ?? -1;
  return colon > 0 && Object.hasOwn(SESSIONDOCK_CLIS, spec.slice(0, colon));
}
let deepLinkSequence = 0;
async function waitForTermList() {
  if (typeof T === 'undefined') await new Promise(resolve =>
    document.addEventListener('DOMContentLoaded', resolve, {once: true}));
  let request = T.listRequest || loadTermList();
  do {
    await request;
    request = T.listRequest;
  } while (request);
}
async function openExternalSession(spec, historyMode = 'replace', node = deepNode()) {
  if (!spec) return false;
  if (PROJECT_VIEW.cwd) showSessionLinkNotice('');
  const sequence = ++deepLinkSequence, href = location.href, selected = S.sel;
  if (spec.startsWith('tmux:')) {
    // Launch receipts precede native history and arrive on a separate request.
    // A link must win over the saved selection, including on a fresh browser.
    await waitForTermList();
    if (sequence !== deepLinkSequence || href !== location.href || selected !== S.sel) return true;
    const matches = T.pending.filter(row => (!node || row.node_id === node)
      && (pendingUid(row.name) === spec
        || (row.node_id && pendingUid(row.name) === spec.replace('tmux:', `tmux:${row.node_id}~`))));
    if (matches.length === 1) await openPendingSession(matches[0], {historyMode});
    else {
      showSessionLinkNotice(matches.length ? '此链接对应多个启动记录，请选择要打开的会话。'
        : '暂时无法找到此启动记录，请检查机器连接或会话是否已删除。');
    }
    return true;
  }
  const params = new URL(location.href).searchParams;
  const record = linkSid(params) === spec ? params.get('record') : null;
  const physicalMatch = rows => !record && rows.some(row => row.uid === spec
    && spec !== row.sid && spec !== `${row.source}:${row.sid}`);
  const localRoute = rows => {
    // A reused filename has the same legacy UID. The node also knows the
    // retired rollout edges that cannot be read from the current sidebar.
    if (physicalMatch(rows)) return null;
    let route = routeSession(spec, record ? rows.filter(r => r.path === record) : rows, node);
    if (!route || record || route.agent) return route;
    const current = followContinuedSession(route.uid, rows);
    let row = rows.find(r => r.uid === current);
    if (row) route = {uid:row.uid, agent:null};
    const seen = new Set();
    while (row?.rewind_sid) {
      if (seen.has(row.uid)) return null;
      seen.add(row.uid);
      row = rewindTarget(row, rows);
      if (!row) return null;
      route = {uid:row.uid, agent:null};
    }
    return route;
  };
  let route = localRoute(S.sessions), sidebarCatalog = null;
  if (!route && !record && !physicalMatch(S.sessions) && hasSdkReceiptSource(spec)) {
    await waitForTermList();
    if (sequence !== deepLinkSequence || href !== location.href || selected !== S.sel) return true;
    const pendingRoute = routeSession(spec, T.sdkSessions || [], node);
    const pending = SdkView.pending(pendingRoute?.uid || spec);
    if (pending) { await openSession(pending.uid, null, {historyMode}); return true; }
  }
  const routeRow = route && S.sessions.find(row => row.uid === route.uid);
  if (!routeRow || (S.childMode === 'hidden' && routeRow.nest_parent?.sid
      && !sidebarRowNode(route.uid, route.agent))) {
    try {
      // A missing target may be new or hidden by the compact list. Refresh
      // the full inventory only on a miss; a known row may need its ancestors.
      const scope = PROJECT_VIEW.scope(new URLSearchParams(routeRow ? {} : {force: '1'}));
      const {response, data} = await SessionDockNetwork.readList(appUrl('api/sessions' + (scope.size ? '?' + scope : '')),
        {signal: AbortSignal.timeout(15000)});
      if (!response.ok) throw new Error(`HTTP ${response.status}`);
      if (!Array.isArray(data.sessions)) throw new Error('会话列表格式错误');
      sidebarCatalog = PROJECT_VIEW.rows(data.sessions);
      route = localRoute(sidebarCatalog);
    } catch (error) { console.warn('链接会话列表读取失败', error); }
    // Let an earlier compact load finish before installing this link's branches.
    while (sessionLoadActive) await sessionLoadDone;
    if (sequence !== deepLinkSequence || href !== location.href || selected !== S.sel) return true;
  }
  if (route && !(sidebarCatalog || S.sessions).find(s => s.uid === route.uid)?.stale) {
    if (document.body.classList.contains('side-collapsed')) setSideCollapsed(false);
    await openSession(route.uid, route.agent, {exact:true, historyMode, sidebarCatalog}); return true;
  }
  if (!route && sidebarCatalog && !record) {
    const candidates = sidebarCatalog.filter(r => (!node || node === r.node_id)
      && (spec === r.sid || spec === `${r.source}:${r.sid}`));
    // Let the Hub reconcile duplicate records across nodes with its move receipts.
    // Cached rows from offline nodes cannot identify the current owner.
    const needsHub = HUB_MODE && SessionDockCapabilities.config.session_link_lineage && !PROJECT_VIEW.cwd
      && (candidates.some(r => r.stale) || new Set(candidates.map(r => r.node_id)).size > 1);
    if (candidates.length > 1 && !needsHub) {
      const leaves = candidates.filter(r => !r.continued_in && !r.rewind_sid && r.path && !r.stale);
      const notice = leaves.length ? '此链接对应多条记录，请选择要打开的记录。' : '暂时无法确认该会话的当前记录。';
      showSessionLinkNotice(notice, '', leaves.map(row => ({
        label:[row.node_name, row.title || row.sid].filter(Boolean).join(' · '),
        detail:row.path,
        open:() => openSession(row.uid, null, {exact:true, historyMode:'replace', sidebarCatalog}),
      })));
      return true;
    }
  }
  if (PROJECT_VIEW.cwd && !physicalMatch(sidebarCatalog || S.sessions)) {
    showSessionLinkNotice('找不到此会话，请从会话列表选择其他会话。');
    return true;
  }
  if (HUB_MODE && !SessionDockCapabilities.config.session_link_lineage) return false;
  let result;
  try {
    result = (await postJson('api/sessions/resolve', {links:[{sid:spec, node}], record}, {fallback:'链接解析暂时不可用'})).results[0];
  } catch { result = {status:'unavailable', alternatives:[]}; }
  if (sequence !== deepLinkSequence || href !== location.href || selected !== S.sel) return true;
  if (PROJECT_VIEW.cwd) {
    const allowed = new Set((sidebarCatalog || S.sessions).map(row => row.uid));
    if (result.session && !allowed.has(result.session.uid)) result = {status:'missing'};
    if (result.alternatives) result.alternatives = result.alternatives.filter(row => allowed.has(row.uid));
  }
  const alternatives = result.alternatives || [];
  const needsRecord = session => session.record_required
    || alternatives.some(other => other !== session && other.node === session.node);
  const open = async session => {
    if (document.body.classList.contains('side-collapsed')) setSideCollapsed(false);
    await openSession(session.uid, session.agent || null, {exact:true, historyMode, sidebarCatalog});
    const url = new URL(location.href); url.searchParams.delete('uid'); url.searchParams.set('sid',session.sid); if (session.node) url.searchParams.set('node',session.node);
    if (session.record && (record || needsRecord(session))) {
      url.searchParams.set('record',session.record);
    }
    history.replaceState(history.state,'',url);
    if (session.via?.length) showSessionLinkNotice(session.copied
      ? `原会话已不可用，当前打开其副本 · ${session.node_name}。`
      : `此会话已移动到 ${session.node_name}。`, session.uid);
  };
  if (result.status === 'found') { await open(result.session); return true; }
  const text = result.status === 'missing' ? '原会话及已记录的后继均不存在。'
    : result.status === 'ambiguous' ? '此链接对应多个会话，请选择要打开的记录。'
    : '原位置暂不可达，尚不能确认会话是否已删除。';
  showSessionLinkNotice(text, '', alternatives.map(session => ({
    label:[session.node_name || session.node, session.title || session.sid].filter(Boolean).join(' · '),
    detail:needsRecord(session) ? session.record || session.cwd : '',
    open:() => open(session),
  })));
  return true;
}
addEventListener('popstate', () => {
  const sid = linkSid(new URL(location.href).searchParams);
  if (!sid) {
    ++deepLinkSequence;
    if (PROJECT_VIEW.cwd) showSessionLinkNotice('');
    if (MOBILE.matches) showMobileList();
    else if (document.body.classList.contains('side-collapsed')) setSideCollapsed(false);
  } else void openExternalSession(sid, 'none');
});
// index.html 在首帧前就按上次停留的页面进了手机会话页；列表回来前先占位，
// 恢复不了（列表失败、会话已不在）时退回列表，不写 mobilePage，下次刷新照旧恢复。
if (document.body.classList.contains('mobile-detail') && !S.sel) {
  $('#detail').innerHTML = '<div class="spin">正在读取会话…</div>';
  if (PROJECT_VIEW.cwd) ensureConsolePlaceholder();
}
function leaveBootDetail() {
  if (S.sel || !document.body.classList.contains('mobile-detail')) return;
  document.body.classList.remove('mobile-detail');
  const message = PROJECT_VIEW.cwd ? '从会话列表选择一个会话' : '从左侧选择一个会话';
  $('#detail').replaceChildren(el('div', 'empty', message));
  if (PROJECT_VIEW.cwd) ensureConsolePlaceholder();
  layoutHeader();
}
loadSessions().then(async ok => {
  if (!ok) return leaveBootDetail();
  if (await openExternalSession(DEEP_SID)) return;
  const last = store.get('sel', null);       // 恢复上次看的会话
  const savedAgent = store.get('agent', null);
  const restoreDetail = !MOBILE.matches || store.get('mobilePage', 'list') === 'detail';
  if (restoreDetail && last && S.sessions.some(s => s.uid === last)) {
    openSession(last, savedAgent?.uid === last ? savedAgent.id : null, {historyMode:'replace'});
  } else if (restoreDetail && hasSdkReceiptSource(last)) {
    await waitForTermList();
    if (S.sel || store.get('sel', null) !== last) return;
    if (SdkView.pending(last)) await openSession(last, null, {historyMode:'replace'});
    else leaveBootDetail();
  } else if (restoreDetail && last?.startsWith('tmux:')) {
    // New launches have no native history yet. Their durable identity comes
    // from term/list, which can arrive after the native catalog on reload.
    // app.js can receive its catalog before the later deferred term.js runs.
    await waitForTermList();
    // A slow list must not undo navigation performed while it was loading.
    if (S.sel || store.get('sel', null) !== last
        || (MOBILE.matches && store.get('mobilePage', 'list') !== 'detail')) return;
    // Use the receipt even if its native binding just appeared: the normal
    // pending opener follows that binding and migrates the saved draft.
    const pending = T.pending.find(row => pendingUid(row.name) === last)
      || pendingTmuxSessions().find(row => row.uid === last);
    if (pending) await openPendingSession(pending, {historyMode:'replace'});
    else leaveBootDetail();
  } else leaveBootDetail();
});


/** Migration selects native histories; display parents may remain on other nodes. */
function transferUnavailableReason(uid) {
  if (sessionTransferFrozen(uid)) return transferFrozenReason;
  return !uid || uid.startsWith('tmux:') ? '此会话尚无可迁移的原生记录。' : '';
}
function paintTransferAvailability(button, uid) {
  if (!button) return;
  const row = button?.closest('#item-menu')
    ? sidebarSessions().find(session => session.uid === uid) : null;
  const unavailable = button?.closest('#item-menu') && (!row || row.pending
    || SessionDockCapabilities.config.session_clone_local_codex !== true);
  const transferReason = transferUnavailableReason(uid);
  const reason = unavailable ? '此会话当前不支持迁移会话树。' : transferReason;
  button.hidden = !uid || uid.startsWith('tmux:');
  setControlUnavailable(button, reason);
}
function setupTransferTarget(dialog, machines, sourceId, selectedId) {
  const button = dialog.querySelector('#transfer-target');
  const menu = dialog.querySelector('.transfer-target-menu');
  const options = dialog.querySelector('#transfer-target-options');
  const close = () => { if (menu.matches(':popover-open')) menu.hidePopover(); };
  const sync = () => {
    for (const option of options.children) {
      const selected = option.value === button.value;
      option.setAttribute('aria-selected', String(selected));
      option.lastElementChild.textContent = selected ? '✓' : '';
      if (selected) button.firstElementChild.textContent = option.firstElementChild.textContent;
    }
  };
  const choices = [...machines.values()];
  if (!machines.has(selectedId)) choices.push({id:selectedId, name:'目标机器不可用', online:false});
  for (const node of choices) {
    const option = document.createElement('button');
    const unavailable = node.online === false || node.enabled === false;
    option.type = 'button'; option.className = 'new-model-option'; option.tabIndex = -1;
    option.value = node.id; option.dataset.value = node.id; option.setAttribute('role', 'option');
    option.disabled = unavailable && node.id !== sourceId;
    const name = document.createElement('span'); name.textContent = node.name + (unavailable ? ' · 不可用' : '');
    const check = document.createElement('small'); check.setAttribute('aria-hidden', 'true');
    option.append(name, check); options.append(option);
    option.onclick = () => {
      button.value = node.id; sync(); close(); button.focus();
      button.dispatchEvent(new Event('change'));
    };
  }
  button.value = selectedId; sync();
  const open = () => {
    if (button.disabled) return;
    menu.showPopover();
    const box = button.getBoundingClientRect(), zoom = menu.currentCSSZoom || 1;
    const edge = 8, gap = 4, below = innerHeight - box.bottom - gap - edge, above = box.top - gap - edge;
    const up = below < 160 && above > below;
    const width = Math.min(Math.max(box.width, 180), innerWidth - edge * 2);
    menu.style.width = `${width / zoom}px`;
    menu.style.left = `${Math.max(edge, Math.min(box.left, innerWidth - edge - width)) / zoom}px`;
    menu.style.maxHeight = `${Math.max(0, up ? above : below) / zoom}px`;
    menu.style.top = `${(up ? box.top - gap - menu.getBoundingClientRect().height : box.bottom + gap) / zoom}px`;
    const enabled = [...options.children].filter(option => !option.disabled);
    (enabled.find(option => option.value === button.value) || enabled[0])?.focus();
  };
  button.onclick = event => {
    event.preventDefault();
    menu.matches(':popover-open') ? close() : open();
  };
  button.onkeydown = event => {
    if (['ArrowDown', 'ArrowUp'].includes(event.key)) {event.preventDefault(); open();}
  };
  menu.onkeydown = event => {
    if (event.key === 'Escape') {
      event.preventDefault(); event.stopPropagation(); close(); button.focus();
    } else if (event.key === 'Tab') {
      close(); button.focus();
    } else if (['ArrowDown', 'ArrowUp', 'Home', 'End'].includes(event.key)) {
      event.preventDefault();
      const enabled = [...options.children].filter(option => !option.disabled);
      const index = enabled.indexOf(document.activeElement);
      const next = event.key === 'Home' ? 0 : event.key === 'End' ? enabled.length - 1
        : (index + (event.key === 'ArrowDown' ? 1 : -1) + enabled.length) % enabled.length;
      enabled[next]?.focus();
    }
  };
  let listeners;
  menu.addEventListener('beforetoggle', event => {
    const opened = event.newState === 'open';
    button.setAttribute('aria-expanded', String(opened));
    listeners?.abort();
    if (opened) {
      listeners = new AbortController();
      window.addEventListener('resize', close, {signal:listeners.signal});
      dialog.querySelector('.transfer-body').addEventListener('scroll', close, {signal:listeners.signal});
    }
  });
  return close;
}
function renderSessionGroupMembers(dialog, data, uid) {
  const $d = selector => dialog.querySelector(selector);
  const status = $d(".clone-status");
    const members = new Map();
    for (const member of data.sessions) {
      const key = `${member.source}:${member.sid}`;
      if (!members.has(key)) members.set(key, {...member, files:0, bytes:0, selected:false, relations:new Set()});
      const row = members.get(key);
      row.files += member.file_count ?? 1; row.bytes += member.bytes ?? 0;
      row.selected ||= member.uid === uid;
      if (member.uid === uid) {row.title = member.title; row.cwd = member.cwd;}
      for (const relation of member.relations || []) row.relations.add(relation);
    }
    const body = $d('.clone-members tbody'); body.replaceChildren();
    const ordered = [...members.values()].sort((a,b) => Number(b.selected)-Number(a.selected) || Number(a.agent)-Number(b.agent));
    for (const member of ordered) {
      const tr = document.createElement('tr'); if (member.selected) tr.className = 'transfer-selected';
      const title = document.createElement('td');
      const name = document.createElement('div'); name.className = 'transfer-session-name'; name.textContent = member.title || member.sid; name.title = name.textContent;
      title.append(name);
      const detail = document.createElement('div'); detail.className = 'transfer-session-detail'; detail.textContent = member.cwd || member.sid; detail.title = `${member.sid}${member.cwd ? '\n'+member.cwd : ''}`; title.append(detail);
      const source = document.createElement('td'); source.textContent = SOURCES[member.source]?.name || {codex:'Codex',claude:'Claude',grok:'Grok',kiro:'Kiro'}[member.source] || member.source;
      const relation = document.createElement('td');
      const badge = document.createElement('span'); badge.className = 'transfer-badge';
      badge.textContent = member.selected ? '所选会话' : member.agent ? '子代理' : member.relations.has('fork') ? '分支关联' : '关联历史';
      relation.append(badge);
      const files = document.createElement('td'); files.className = 'transfer-number'; files.textContent = String(member.files);
      const bytes = document.createElement('td'); bytes.className = 'transfer-number'; bytes.textContent = fmtSize(member.bytes);
      tr.append(title,source,relation,files,bytes); body.append(tr);
    }
    status.textContent = `整组 ${data.session_count} 个会话 · ${data.file_count} 份历史 · ${fmtSize(data.bytes)}`;
}

function migrationMembers(rows) {
  const visible = new Set(sidebarSessions().map(row => row.uid));
  const groups = new Map();
  for (const member of rows) {
    const key = `${nodeOf(member.uid)}:${member.source}:${member.sid || member.uid}`;
    const group = groups.get(key) || {member, aliases:new Set(), required:new Set(), cwds:new Set(), parents:[], selectable:true};
    if (member.uid === S.sel || (visible.has(member.uid) && !visible.has(group.member.uid))) group.member = member;
    for (const uid of member.member_uids || [member.uid]) group.aliases.add(uid);
    for (const uid of member.required_uids || [member.uid]) group.required.add(uid);
    if (member.cwd?.startsWith('/')) group.cwds.add(member.cwd);
    if (member.parent_uid) group.parents.push(member.parent_uid);
    group.selectable &&= member.selectable !== false;
    groups.set(key, group);
  }
  const owners = new Map([...groups.values()].flatMap(group => [...group.aliases].map(uid => [uid, group.member.uid])));
  return [...groups.values()].map(group => ({...group.member,
    selectable:group.selectable, member_uids:[...group.aliases], required_uids:[...group.required], cwds:[...group.cwds],
    parent_uid:group.parents.map(uid => owners.get(uid) || uid).find(uid => uid !== group.member.uid) || null,
  }));
}
async function cloneSessionGroup(uid, resumed = null) {
  const reason = resumed ? '' : transferUnavailableReason(uid);
  if (reason) {
    const control = $('#item-menu:not([hidden]) [data-act="clone"]') || $('#a-clone-group');
    paintTransferAvailability(control, uid); return;
  }
  closeSessionActions();
  document.querySelector('#clone-group-dialog')?.remove();
  const sourceId = nodeOf(uid);
  const machines = new Map();
  for (const node of [...Nodes.machines, ...Nodes.list]) machines.set(node.id, {...machines.get(node.id), ...node});
  const sourceName = machines.get(sourceId)?.name || (HUB_MODE ? '来源机器' : '当前机器');
  if (!machines.has(sourceId)) machines.set(sourceId, {id:sourceId, name:sourceName});
  const dialog = document.createElement('dialog');
  dialog.className = 'app-dialog transfer-dialog'; dialog.id = 'clone-group-dialog';
  dialog.setAttribute('aria-labelledby', 'transfer-title');
  dialog.innerHTML = `
    <div class="transfer-head">
      <div><h2 id="transfer-title">迁移会话树</h2></div>
      <button class="transfer-close" type="button" aria-label="关闭">×</button>
    </div>
    <div class="transfer-body">
      <div class="transfer-controls">
        <label class="transfer-field"><span>源机器</span><input id="transfer-source" type="text" disabled></label>
        <div class="transfer-field"><span id="transfer-target-label">目标机器</span><button id="transfer-target" class="new-pick" type="button" popovertarget="transfer-target-menu" aria-haspopup="listbox" aria-expanded="false" aria-controls="transfer-target-options" aria-labelledby="transfer-target-label transfer-target-value"><span id="transfer-target-value"></span><i aria-hidden="true">▾</i></button></div>
      </div>
      <p class="transfer-notice" role="status" hidden></p>
      <p class="transfer-environment" role="status" hidden></p>
      <div class="transfer-progress" hidden>
        <p id="transfer-progress-label" class="transfer-progress-label" role="status" aria-live="polite"></p>
        <p class="transfer-progress-detail"></p>
        <div class="search-progress-track transfer-progress-track" role="progressbar" aria-labelledby="transfer-progress-label" aria-valuemin="0" aria-valuemax="100"><i></i></div>
      </div>
      <div class="transfer-section-head"><h3>选择要迁移的会话</h3><span class="clone-status" role="status">正在读取清单…</span></div>
      <div class="transfer-table-scroll" tabindex="0" role="region" aria-label="整组会话清单">
        <table class="clone-members transfer-tree"><thead><tr><th scope="col"><label class="transfer-check"><input type="checkbox" id="transfer-select-all" checked aria-label="全选可迁移会话"><span>会话</span></label></th><th scope="col">来源</th><th scope="col">状态</th></tr></thead>
          <tbody><tr><td colspan="3" class="transfer-empty">正在检查关联会话和历史依赖…</td></tr></tbody></table>
      </div>
      <p class="transfer-selection-note">原生 ID 保持不变；迁移后保留跨机器的会话归属关系。原生历史依赖会联动选择。</p>
      <p class="transfer-error" role="alert" hidden></p>
    </div>
    <div class="transfer-footer"><button type="button" class="btn clone-cancel">取消</button><button type="button" class="btn transfer-abort" hidden>撤回本次移动</button><button type="button" class="btn primary clone-confirm" disabled>迁移所选会话</button></div>
    <div id="transfer-target-menu" class="new-model-menu transfer-target-menu" popover="auto"><div id="transfer-target-options" class="new-model-options" role="listbox" aria-labelledby="transfer-target-label"></div></div>`;
  const $d = selector => dialog.querySelector(selector);
  const target = $d('#transfer-target');
  const confirm = $d('.clone-confirm'), status = $d('.clone-status');
  const notice = $d('.transfer-notice'), error = $d('.transfer-error');
  const closeTarget = setupTransferTarget(dialog, machines, sourceId, resumed?.request.target_node || sourceId);
  $d('#transfer-source').value = sourceName;
  let plan = resumed?.plan || null, busy = false, planning = false, uncertain = !!resumed;
  let backgroundAccepted = resumed?.background === true;
  let operationStarted = !!resumed, progressTimer = null, progressLoading = false, aborting = false, executionSequence = 0;
  let executionOptions = resumed?.request.mode
    ? {mode:resumed.request.mode, new_ids:resumed.request.new_ids} : {};
  let overallProgress = 0;
  let environmentSequence = 0;
  let directorySequence = 0, checkingDirectories = false, directoryNotice = '';
  const environmentClients = new Map();
  const directoryIssues = new Map();
  const selectedUids = new Set(resumed?.plan?.sessions?.map(member => member.uid) || []);
  let tree = resumed ? {sessions:migrationMembers(plan.sessions.map(member => ({...member, selectable:true, required_uids:[member.uid]})))} : null;
  let selectionVersion = 0, plannedVersion = -1;
  if (resumed) plan.target_node = resumed.request.target_node;
  const mode = () => resumed?.plan.mode || 'move';
  const crossMachine = () => target.value !== sourceId;
  const selectable = member => member?.selectable && !directoryIssues.has(member.uid);
  const blockedReason = () => {
    const destination = machines.get(target.value);
    if (!destination || destination.online === false || destination.enabled === false) return '目标机器当前不可用。';
    if (machines.get(sourceId)?.online === false) return '源机器已离线。';
    if (resumed) return '';
    if (crossMachine()) {
      if (SessionDockCapabilities.config[mode() === 'move' ? 'session_move_remote' : 'session_clone_remote'] !== true) return '跨机器传输尚未接入。';
      return '';
    }
    if (mode() === 'move') return '移动需要选择另一台机器。';
    return '';
  };
  const renderSelection = () => {
    const reason = blockedReason();
    notice.textContent = [reason, checkingDirectories ? '正在核验目标工作目录…' : directoryNotice, operationStarted && (backgroundAccepted
      ? '关闭窗口后迁移仍会继续。可通过「迁移任务」查看进度和结果。'
      : '提交后，可通过「迁移任务」查看进度和结果。')].filter(Boolean).join(' ');
    notice.hidden = !notice.textContent;
    confirm.textContent = aborting ? '正在撤回…' : backgroundAccepted ? '后台迁移中' : busy && operationStarted ? '正在提交…' : uncertain ? '重试提交同一次迁移' : '迁移所选会话';
    confirm.disabled = backgroundAccepted || busy || planning || checkingDirectories || aborting || !plan || !!reason || !selectedUids.size || plannedVersion !== selectionVersion || plan?.target_node !== target.value;
    // Keep the chosen operation fixed while its publication result is uncertain.
    target.disabled = busy || aborting || uncertain;
    if (target.disabled) closeTarget();
    for (const input of dialog.querySelectorAll('.transfer-tree input')) input.disabled = busy || aborting || uncertain || checkingDirectories || input.dataset.unavailable === 'true';
    $d('.transfer-abort').hidden = !uncertain && !(busy && operationStarted);
    $d('.transfer-abort').textContent = '撤回本次迁移';
    $d('.clone-cancel').disabled = aborting;
    $d('.clone-cancel').textContent = operationStarted ? '关闭' : '取消';
    $d('.transfer-close').disabled = aborting;
    $d('.transfer-abort').disabled = aborting;
    dialog.setAttribute('aria-busy', String(busy));
  };
  target.onchange = () => { if (tree && !busy && !uncertain) void refreshDestination(); };
  const close = (refresh = true) => {
    clearInterval(progressTimer); closeTarget(); dialog.close(); dialog.remove(); refreshTransferTasks();
    if (refresh) resumeTransferSidebar();
  };
  const cancelAndClose = () => operationStarted ? close() : cancelTransfer(true);
  $d('.transfer-close').onclick = cancelAndClose; $d('.clone-cancel').onclick = cancelAndClose;
  dialog.addEventListener('cancel', e => {e.preventDefault(); cancelAndClose();});
  document.body.appendChild(dialog); renderSelection(); dialog.showModal(); target.focus();
  const request = (path, body, signal) => postJson(path, body, {signal, fallback:'操作失败'});
  const finishTransfer = async result => {
    if (!dialog.isConnected || !operationStarted || result.phase !== 'complete' || !result.target_uid) return;
    // Either the execution response or a durable progress receipt can finish
    // the dialog. Fence the other response before awaiting list/navigation work.
    paintProgress(result);
    ++executionSequence; operationStarted = false; uncertain = false; busy = false;
    transferNavigationPending = true;
    close(false);
    // Read the known target first. A single signature-based list refresh then
    // reconciles all changes accumulated while the modal was open.
    try { await openSession(result.target_uid, null, {exact:true}); }
    finally { transferNavigationPending = false; resumeTransferSidebar(); }
  };
  async function discardPreview(previous) {
    if (previous) await request('api/session/clone/cancel', {uid, operation_id:previous.operation_id});
  }
  async function cancelTransfer(closing = false) {
    if (aborting) return;
    if (!plan) { if (closing) close(); return; }
    ++executionSequence; aborting = true; busy = true; error.hidden = true; renderSelection();
    paintProgress({phase:'aborting'});
    try {
      const result = operationStarted && HUB_MODE
        ? await request('api/session/transfer/cancel', {uid, operation_id:plan.operation_id, target_node:target.value})
        : await request('api/session/clone/cancel', {uid, operation_id:plan.operation_id});
      if (result.phase === 'complete' && result.target_uid) {await finishTransfer(result); return;}
      uncertain = false; operationStarted = false; backgroundAccepted = false; plan = null; busy = false; overallProgress = 0;
      $d('.transfer-progress').hidden = true; refreshTransferTasks();
      if (closing || result.phase === 'complete') {close();}
      else await refreshPlan();
    } catch (failure) {
      uncertain = operationStarted;
      if (dialog.isConnected) {error.textContent = failure.message; error.hidden = false;}
    } finally {aborting = false; busy = false; if (dialog.isConnected) renderSelection();}
  }
  $d('.transfer-abort').onclick = () => cancelTransfer();
  const renderMembers = data => {
    if (!tree) return renderSessionGroupMembers(dialog, data, uid);
    const body = $d('.clone-members tbody'); body.replaceChildren();
    const members = new Map(tree.sessions.map(member => [member.uid, member]));
    const physical = new Map(tree.sessions.flatMap(member => member.member_uids.map(uid => [uid, member])));
    const children = new Map();
    for (const member of members.values()) {
      const parent = members.has(member.parent_uid) ? member.parent_uid : '';
      if (!children.has(parent)) children.set(parent, []);
      children.get(parent).push(member);
    }
    const seen = new Set();
    const append = (member, depth) => {
      if (seen.has(member.uid)) return;
      seen.add(member.uid);
      const row = document.createElement('tr'); row.dataset.uid = member.uid;
      const title = document.createElement('td');
      const label = document.createElement('label'); label.className = 'transfer-check';
      label.style.paddingInlineStart = `${depth * 18}px`;
      const available = selectable(member);
      const issue = directoryIssues.get(member.uid);
      const input = document.createElement('input'); input.type = 'checkbox'; input.checked = available && member.member_uids.every(uid => selectedUids.has(uid));
      input.dataset.uid = member.uid; input.dataset.unavailable = String(!available);
      const shortId = (member.sid || '').slice(-8);
      input.setAttribute('aria-label', `${member.title || member.sid}${shortId ? ' · '+shortId : ''}`);
      input.onchange = () => {
        const ids = member.required_uids || [member.uid];
        for (const id of ids) if (selectable(physical.get(id))) input.checked ? selectedUids.add(id) : selectedUids.delete(id);
        ++selectionVersion; renderMembers(plan); void refreshPlan();
      };
      const text = document.createElement('span'); text.className = 'transfer-tree-title';
      const name = document.createElement('span'); name.className = 'transfer-session-name'; name.textContent = member.title || member.sid;
      name.title = member.title || member.sid;
      const detail = document.createElement('span'); detail.className = 'transfer-session-detail';
      detail.textContent = [shortId, member.cwd].filter(Boolean).join(' · '); detail.title = [member.sid, member.cwd].filter(Boolean).join('\n');
      text.append(name, detail); label.append(input, text); title.append(label);
      const source = document.createElement('td'); source.textContent = SOURCES[member.source]?.name || member.source;
      if (nodeOf(member.uid) !== sourceId) {
        const machine = document.createElement('div'); machine.className = 'transfer-session-detail';
        machine.textContent = member.node_name || machines.get(nodeOf(member.uid))?.name || '其他机器';
        source.append(machine);
      }
      const linked = new Set(member.required_uids.map(uid => physical.get(uid)?.uid).filter(Boolean)).size > 1;
      const state = document.createElement('td'); state.textContent = member.disabled_reason || issue?.reason || (linked ? '原生依赖联动' : input.checked ? '将迁移' : '留在原机器');
      if (issue) state.title = issue.paths.join('\n');
      if (!available) row.classList.add('transfer-unavailable');
      row.append(title, source, state); body.append(row);
      for (const child of children.get(member.uid) || []) append(child, depth + 1);
    };
    for (const member of children.get('') || []) append(member, 0);
    for (const member of members.values()) append(member, 0);
    const available = tree.sessions.filter(selectable);
    const count = available.length;
    const selectedCount = available.filter(member => member.member_uids.some(uid => selectedUids.has(uid))).length;
    const all = $d('#transfer-select-all'); all.checked = count > 0 && selectedCount === count;
    all.indeterminate = selectedCount > 0 && selectedCount < count;
    all.dataset.unavailable = String(!count);
    all.onchange = () => {
      for (const member of available) {
        for (const uid of member.member_uids) all.checked ? selectedUids.add(uid) : selectedUids.delete(uid);
      }
      ++selectionVersion; renderMembers(plan); void refreshPlan();
    };
    status.textContent = `已选 ${selectedCount} / ${tree.sessions.length} 个会话${data?.file_count != null && plannedVersion === selectionVersion ? ` · ${data.file_count} 份历史 · ${fmtSize(data.bytes)}` : ''}`;
    renderSelection();
  };
  async function loadTree() {
    const next = await request('api/session/transfer/tree', {uid});
    if (next.selection !== true) throw new Error('源机器尚不支持选择迁移会话，请更新节点');
    tree = {sessions:migrationMembers(next.sessions)};
    // Eligibility and inseparable native dependencies come from the source.
    selectedUids.clear();
    for (const member of tree.sessions) if (member.selectable) for (const uid of member.member_uids) selectedUids.add(uid);
  }
  async function refreshDestination() {
    if (!dialog.isConnected) return;
    const sequence = ++directorySequence, destination = target.value;
    const candidates = tree.sessions.filter(member => member.selectable);
    // The directory endpoint trims input. A trailing slash preserves a
    // directory name that ends in whitespace and retains exact spelling.
    const paths = new Map(candidates.flatMap(member => member.cwds)
      .map(cwd => [cwd, cwd.endsWith('/') ? cwd : cwd + '/']));
    directoryIssues.clear();
    directoryNotice = '';
    error.hidden = true;
    checkingDirectories = !blockedReason() && crossMachine() && paths.size > 0;
    ++selectionVersion;
    renderMembers(null);
    refreshEnvironment();
    if (checkingDirectories) {
      let existing;
      try {
        const data = await request('api/term/check-dirs', {_node:destination, paths:[...new Set(paths.values())]}, AbortSignal.timeout(10000));
        if (Array.isArray(data.directories)) existing = new Set(data.directories);
      } catch {}
      if (!dialog.isConnected || sequence !== directorySequence) return;
      if (existing) {
        const missing = new Map();
        for (const member of candidates) {
          const absent = member.cwds.filter(cwd => !existing.has(paths.get(cwd)));
          if (absent.length) for (const uid of member.member_uids) missing.set(uid, absent);
        }
        for (const member of candidates) {
          const own = missing.get(member.uid);
          const dependency = member.required_uids.find(uid => missing.has(uid));
          if (own || dependency) directoryIssues.set(member.uid, {
            reason:own ? '目标机器缺少工作目录' : '原生依赖缺少目标工作目录',
            paths:own || missing.get(dependency),
          });
        }
      } else {
        directoryNotice = '暂时无法核验目标工作目录，执行时会再次检查。';
      }
      checkingDirectories = false;
      renderMembers(null);
    }
    return refreshPlan();
  }
  async function refreshEnvironment() {
    const sequence = ++environmentSequence;
    const note = $d('.transfer-environment');
    if (!plan || plan.target_node !== target.value || plannedVersion !== selectionVersion) {note.hidden = true; renderSelection(); return;}
    const destinationId = target.value, currentPlan = plan;
    const clients = id => {
      if (!environmentClients.has(id)) environmentClients.set(id, (async () => {
        try {
          const path = HUB_MODE ? `api/nodes/${id}/api/clients` : 'api/clients';
          const response = await fetch(appUrl(path), {cache:'no-store', signal:AbortSignal.timeout(20000)});
          const data = await response.json();
          if (!response.ok || !Array.isArray(data.clients)) throw new Error('clients unavailable');
          return data.clients;
        } catch {return null;}
      })());
      return environmentClients.get(id);
    };
    note.hidden = false; note.textContent = '正在核对目标 CLI，尚未核验；可先迁移历史。'; note.title = '';
    renderSelection();
    const [sourceClients, targetClients] = await Promise.all([clients(sourceId), clients(destinationId)]);
    if (!dialog.isConnected || sequence !== environmentSequence) return;
    const messages = [], cross = destinationId !== sourceId;
    if (!targetClients) messages.push('未核验目标 CLI');
    if (cross && !sourceClients) messages.push('未核验源 CLI 版本');
    for (const provider of new Set(currentPlan.sessions.map(member => member.source))) {
      const name = SOURCES[provider]?.name || provider;
      const installed = (targetClients || []).filter(client => client.source === provider && client.installed);
      if (targetClients && !installed.length) {messages.push(`目标未配置可用的 ${name} CLI`); continue;}
      if (!cross || !targetClients || !sourceClients) continue;
      const versions = rows => rows.map(client => client.version).filter(version => typeof version === 'string' && /^\d+(?:\.\d+)+/.test(version));
      const targetVersions = versions(installed);
      const sourceVersions = versions(sourceClients.filter(client => client.source === provider && client.installed));
      if (!targetVersions.length || !sourceVersions.length) messages.push(`未核验 ${name} 版本差异`);
      else if (targetVersions.some(to => sourceVersions.some(from => compareVersions(to, from) < 0))) messages.push(`目标 ${name} 存在较旧版本`);
    }
    const tools = Array.isArray(currentPlan.dynamic_tools) ? currentPlan.dynamic_tools : [];
    if (!Array.isArray(currentPlan.dynamic_tools)) messages.push('未核验动态工具依赖');
    if (tools.length) messages.push(`${tools.length} 个动态工具执行器未核验`);
    note.textContent = messages.join('；'); note.title = tools.join('、'); note.hidden = !messages.length;
    renderSelection();
  }
  async function refreshPlan(executing = false) {
    if (!dialog.isConnected || !tree || (!executing && busy) || planning || checkingDirectories || uncertain || blockedReason()) return;
    const version = selectionVersion, destination = target.value;
    const chosen = tree.sessions.filter(selectable).flatMap(member => member.member_uids.filter(uid => selectedUids.has(uid)));
    if (!chosen.length) {
      const previous = plan;
      planning = true; renderSelection();
      try {await discardPreview(previous); plan = null;}
      catch (failure) {error.textContent = failure.message; error.hidden = false;}
      finally {planning = false; renderSelection(); if (version !== selectionVersion || destination !== target.value) void refreshPlan();}
      return false;
    }
    if (plan && plannedVersion === version && plan.target_node === target.value) return true;
    const previous = plan;
    planning = true; plan = null; error.hidden = true; renderSelection();
    status.textContent = '正在读取清单…';
    paintProgress({phase:'planning'});
    try {
      const next = await request('api/session/clone/plan', {uid, new_ids:false, mode:'move', selected_uids:chosen, target_node:destination,
        ...(previous ? {previous_operation_id:previous.operation_id} : {})});
      if (next.new_ids !== false) throw new Error('源机器版本尚不支持保留 UID，请更新节点');
      if (next.mode !== 'move') throw new Error('源机器版本尚不支持移动，请更新节点');
      if (previous && previous.operation_id !== next.operation_id) await discardPreview(previous);
      if (!dialog.isConnected || version !== selectionVersion || destination !== target.value) {
        await discardPreview(next); return false;
      }
      plan = next; plan.target_node = destination; plannedVersion = version;
      if (dialog.isConnected) {renderMembers(plan); refreshEnvironment();}
      return true;
    } catch (failure) {
      plan = previous;
      if (dialog.isConnected && version === selectionVersion && destination === target.value) {
        status.textContent = '清单读取失败';
        error.textContent = failure.message; error.hidden = false;
      }
      return false;
    } finally {
      planning = false;
      if (dialog.isConnected) {$d('.transfer-progress').hidden = true; renderSelection();
        if (version !== selectionVersion || destination !== target.value) void refreshPlan();}
    }
  }
  const paintProgress = data => {
    const progress = $d('.transfer-progress');
    const label = transferPhaseLabel(data), track = progress.querySelector('.transfer-progress-track');
    const work = Array.isArray(data.work) ? data.work : [];
    const completed = data.phase === 'complete' && !!(data.target_uid || data.result?.target_uid);
    overallProgress = completed ? 100 : Math.max(overallProgress,
      transferOverallProgress(data, {cross:crossMachine(), moving:mode() === 'move', executing:operationStarted}));
    const percent = Math.floor(overallProgress * 10) / 10;
    const summary = `${completed ? '总进度' : '预计总进度'} ${percent}% · ${label}`;
    const route = data.transport;
    const transportDetail = route ? [route.method === 'scp' ? `SCP 直传${route.network ? ' · '+route.network : ''}` : 'Hub 中转', route.fallback].filter(Boolean).join(' · ') : '';
    const detail = [transportDetail, work.map(step => {
      if (!step.unit) return step.label;
      const amount = count => step.unit === 'bytes' ? fmtSize(count) : String(count);
      const count = step.total == null ? amount(step.done) : `${amount(step.done)} / ${amount(step.total)}`;
      return `${step.label} · ${count}${step.unit === 'bytes' ? '' : ' '+step.unit}`;
    }).join(' → ')].filter(Boolean).join(' · ');
    progress.hidden = false; progress.dataset.phase = data.phase;
    progress.querySelector('.transfer-progress-label').textContent = summary;
    progress.querySelector('.transfer-progress-detail').textContent = detail;
    progress.querySelector('.transfer-progress-detail').title = detail;
    track.setAttribute('aria-valuetext', detail ? `${summary} · ${detail}` : summary);
    track.classList.toggle('paused', ['failed','rollback_required','cleanup_pending','aborted'].includes(data.phase));
    track.setAttribute('aria-valuenow', String(percent));
    track.querySelector('i').style.width = `${percent}%`;
  };
  let lastProgressPoll = 0;
  const pollProgress = async () => {
    if (!dialog.isConnected) {clearInterval(progressTimer); return;}
    if ((!plan && !planning) || progressLoading) return;
    if (!operationStarted && !planning && Date.now() - lastProgressPoll < 1000) return;
    lastProgressPoll = Date.now();
    const id = planning ? '' : plan.operation_id;
    progressLoading = true;
    try {
      const data = await request(operationStarted && !planning && HUB_MODE ? 'api/session/transfer/progress' : 'api/session/clone/progress', {uid, operation_id:id, target_node:target.value}, AbortSignal.timeout(10000));
      if (planning && !id && dialog.isConnected) paintProgress(data);
      if (operationStarted && !planning && dialog.isConnected && plan?.operation_id === id) {
        backgroundAccepted = data.background === true;
        if (data.error) {error.textContent = data.error; error.hidden = false;}
        else if (backgroundAccepted) error.hidden = true;
        renderSelection();
        paintProgress(data);
        if (!aborting && data.phase === 'complete') await finishTransfer(data.result || data);
        else if (!aborting && data.phase === 'aborted') {
          ++executionSequence; busy = false; uncertain = false; operationStarted = false; backgroundAccepted = false; plan = null; overallProgress = 0;
          // Progress may finish rollback before the execution response arrives.
          // Keep its durable failure reason when replacing the stale preview.
          if (await refreshPlan() && dialog.isConnected) {
            error.textContent = `${data.error ? data.error + '。' : ''}本次操作已撤回，未完成迁移。请核对更新后的清单再确认。`;
            error.hidden = false;
          }
        }
      }
    } catch {
      if (operationStarted && dialog.isConnected && plan?.operation_id === id && !aborting)
        paintProgress({phase:'reconnecting'});
    }
    finally {progressLoading = false;}
  };
  progressTimer = setInterval(pollProgress, 250);
  if (resumed) {
    plannedVersion = selectionVersion; renderMembers(plan); paintProgress(resumed); renderSelection();
    refreshEnvironment();
    if (resumed.error) {error.textContent = resumed.error; error.hidden = false;}
  } else {
    try {await loadTree(); await refreshDestination();}
    catch (failure) {error.textContent = failure.message; error.hidden = false;}
  }

  confirm.onclick = async () => {
    if (busy || planning || aborting || !plan || blockedReason()) return;
    busy = true; error.hidden = true; renderSelection();
    const prepared = uncertain || await refreshPlan(true);
    if (!prepared || !plan || !dialog.isConnected) {busy = false; if (dialog.isConnected) renderSelection(); return;}
    const execution = ++executionSequence;
    if (!uncertain) executionOptions = plan.confirm_mode && (!HUB_MODE || SessionDockCapabilities.config.transfer_confirm_mode)
      ? {mode:mode(), new_ids:plan.new_ids} : {};
    operationStarted = true; error.hidden = true; renderSelection();
    paintProgress({phase:'planned'});
    try {
      const result = await request(crossMachine() ? 'api/session/transfer/start' : 'api/session/clone', {
        uid, operation_id:plan.operation_id, ...(crossMachine() ? {target_node:target.value} : {}),
        ...executionOptions,
      });
      if (execution !== executionSequence) return;
      if (result.background === true) {
        backgroundAccepted = true; uncertain = true;
        paintProgress(result); void pollProgress();
        return;
      }
      if (result.phase !== 'complete' || !result.target_uid) throw new Error('迁移未完成，请重试检查结果');
      await finishTransfer(result);
    } catch (failure) {
      if (execution !== executionSequence) return;
      let aborted = failure.code === 'move_cancelled';
      if (!aborted && plan && HUB_MODE) {
        try {
          const progress = await request('api/session/transfer/progress', {uid, operation_id:plan.operation_id, target_node:target.value}, AbortSignal.timeout(10000));
          if (execution !== executionSequence) return;
          if (progress.phase === 'complete') {await finishTransfer(progress.result || progress); return;}
          aborted = progress.phase === 'aborted';
        } catch {}
      }
      uncertain = !aborted;
      if (!uncertain) {operationStarted = false; plan = null; busy = false; overallProgress = 0; $d('.transfer-progress').hidden = true; await refreshPlan();}
      if (dialog.isConnected) {error.textContent = failure.message; error.hidden = false;}
    } finally {if (execution === executionSequence) {busy = false; if (dialog.isConnected) renderSelection();} refreshTransferTasks();}
  };
}


// Work units differ (files, rows, bytes), so this is a stage-weighted estimate,
// not elapsed time or a claim that all remaining work is measurable in bytes.
// The dialog keeps its high-water mark across file changes, retries and reconnects.
function transferOverallProgress(data, {cross, moving, executing}) {
  let phase = data.phase;
  const work = Array.isArray(data.work) ? data.work : [];
  if (!cross && executing && phase === 'planned') phase = 'preparing';
  const ranges = cross
    ? {planning:[0,5], planned:[5,8], preparing:[8,35], checking:[35,43], transferring:[43,70],
       rechecking:[70,76], publishing:[76,88], verifying:[88,90], switching:[90,92],
       retiring:[92,98], releasing:[moving ? 98 : 90,99]}
    : {planning:[0,5], planned:[5,8], preparing:[8,65], publishing:[65,90], verifying:[90,99]};
  const range = ranges[phase];
  // Failure, cancellation and connection loss preserve the last known amount.
  // Only a verified completion receipt can set 100 in paintProgress.
  if (!range) return 0;
  const ratios = work.map(step => Number(step.total) > 0
    ? Math.max(0, Math.min(1, (Number(step.done) || 0) / Number(step.total))) : 0);
  const root = work[0];
  let fraction = ratios[0] || 0;
  if (root && root.unit !== 'bytes' && Number(root.total) > 0 && work.length > 1) {
    let child = ratios[1];
    if (root.label === '复制相关历史') {
      const parts = {'读取历史文件':[0,.15], '解析历史记录':[.15,.35], '改写当前历史':[.35,.8],
        '保存当前历史':[.8,1], '校验文件':[.95,1]};
      const span = parts[work[1].label] || [0,1];
      child = span[0] + (span[1] - span[0]) * child;
    }
    fraction = Math.min(1, fraction + child / Number(root.total));
  }
  // Give preparation, packing and publication their own parts of the overall
  // range; finishing the first file/read must not exhaust an entire phase.
  const parts = {
    planning:{'检查关联会话':[0,.35], '读取历史文件':[.35,.45], '解析历史记录':[.45,.65],
      '读取数据库记录':[.65,.8], '保存迁移记录':[.8,1]},
    preparing:{'复制相关历史':[.15,.65], '改写数据库记录':[.65,.8], '核对数据库记录':[.8,.85],
      '保存迁移记录':[.1,.15], '保存传输清单':[.9,.95], '接收迁移清单':[.95,1]},
    checking:{'编码迁移清单':[0,.1], '发送迁移清单':[.1,.7], '读取数据库记录':[.7,.85], '核对数据库记录':[.85,1]},
    transferring:{'打包历史文件':[.1,.4], '传输会话包':[.4,.9], 'SCP 接收会话包':[.4,.9], '接收历史文件':[.9,1]},
    publishing:{'发布历史文件':[.1,.55], '导入数据库记录':[.55,1]},
    retiring:{'清理源历史':[.1,.85], '清理源数据库记录':[.85,1]},
  }[phase];
  if (parts) {
    const span = parts[root?.label] || [0,.1];
    fraction = span[0] + (span[1] - span[0]) * fraction;
  }
  if (phase === 'transferring' && !work.length && Number(data.bytes_total) > 0)
    fraction = .4 + .5 * Math.max(0, Math.min(1, Number(data.bytes_sent) / Number(data.bytes_total) || 0));
  return Math.min(99, range[0] + (range[1] - range[0]) * fraction);
}

function transferPhaseLabel(task) {
  const labels = {planning:'正在读取会话清单…', reconnecting:'连接中断，正在重新确认操作结果…', planned:'准备迁移', preparing:'整理会话文件', checking:'检查目标目录与会话依赖', rechecking:'复核源会话', transferring:'传输历史', publishing:'发布历史', verifying:'验证历史与关系',
    failed:'迁移失败，可重试', rollback_required:'恢复待处理',
    switching:'交接执行归属', releasing:'确认完成', retiring:'清理源端',
    cleanup_pending:'源端清理待重试', aborting:'撤回待完成', aborted:'已撤回', complete:'已完成'};
  let label = task.phase === 'aborted' && task.error && task.code !== 'move_cancelled'
    ? '迁移失败' : labels[task.phase] || '等待继续';
  if (task.phase === 'transferring' && task.bytes_total > 0 && !task.work?.length)
    label += ` · ${Math.max(0, Math.min(100, Math.floor((Number(task.bytes_sent) || 0) / task.bytes_total * 100)))}% · ${fmtSize(task.bytes_sent)} / ${fmtSize(task.bytes_total)}`;
  return label;
}
let transferTasksLoading = false, transferTasksOpen = 0, transferTasksAt = 0;
const TRANSFER_TASK_SHORTCUT_MS = 60 * 60 * 1000;
let transferShortcutTimer;

function syncTransferTaskShortcut(activity) {
  clearTimeout(transferShortcutTimer);
  const remaining = activity + TRANSFER_TASK_SHORTCUT_MS - Date.now();
  const menuOnly = activity <= 0 || remaining <= 0;
  const button = $('#transfer-tasks');
  if (button.hasAttribute('data-menu-only') !== menuOnly) {
    button.toggleAttribute('data-menu-only', menuOnly);
    layoutHeader();
    layoutSessionHead();
  }
  if (!menuOnly) transferShortcutTimer = setTimeout(() => syncTransferTaskShortcut(activity),
    Math.min(remaining, TRANSFER_TASK_SHORTCUT_MS));
}
const transferControlReasons = new WeakMap();
function paintTransferFreezeControls() {
  const mark = (control, uid) => {
    if (!control) return;
    if (sessionTransferFrozen(uid)) {
      if (!transferControlReasons.has(control)) transferControlReasons.set(control, control.dataset.unavailableReason || '');
      setControlUnavailable(control, transferFrozenReason);
    } else if (transferControlReasons.has(control)) {
      setControlUnavailable(control, transferControlReasons.get(control)); transferControlReasons.delete(control);
    }
  };
  for (const control of document.querySelectorAll('[data-star-uid]')) mark(control, control.dataset.starUid);
  for (const control of document.querySelectorAll('#item-menu button[data-act]')) {
    if (!['copy-identity','pick'].includes(control.dataset.act)) mark(control, menuUid);
  }
  for (const control of document.querySelectorAll('#a-session-toggle, #a-session-freeze, #a-clone-group, #a-delete-tree, #a-session-action, .composer-run-action, [data-continue-session]')) mark(control, S.sel);
  for (const composer of document.querySelectorAll('#sdk-composer .composer-row, #sdk-composer .sdk-options, #composer .composer-row')) {
    composer.inert = sessionTransferFrozen(S.sel);
    if (composer.inert) composer.title = transferFrozenReason;
    else if (composer.title === transferFrozenReason) composer.removeAttribute('title');
  }
}
let transferFrozenLoading = false, transferFrozenPending = false, transferFrozenAt = 0;
async function refreshTransferFrozen(invalidated = false) {
  if (SessionDockNetwork.paused) return;
  if (transferFrozenLoading) {
    transferFrozenPending ||= invalidated;
    return;
  }
  transferFrozenLoading = true;
  try {
    const response = await fetch(appUrl('api/session/frozen'));
    if (!response.ok) return;
    const uids = new Set((await response.json()).uids || []);
    transferFrozenAt = Date.now();
    if (uids.size !== transferFrozenUids.size || [...uids].some(uid => !transferFrozenUids.has(uid))) {
      transferFrozenUids = uids;
      paintTransferFreezeControls();
    }
  } catch (error) { console.warn('迁移冻结状态读取失败', error); }
  finally {
    transferFrozenLoading = false;
    if (transferFrozenPending) {
      transferFrozenPending = false;
      void refreshTransferFrozen();
    }
  }
}
async function refreshTransferTasks(refreshFreeze = true) {
  if (refreshFreeze) void refreshTransferFrozen(true);
  if (!HUB_MODE || transferTasksLoading || SessionDockNetwork.paused) return;
  transferTasksLoading = true;
  try {
    const response = await fetch(appUrl('api/session/transfers'));
    if (!response.ok) throw new Error(`HTTP ${response.status}`);
    const {operations, recent = []} = await response.json();
    transferTasksOpen = operations.length; transferTasksAt = Date.now();
    const activity = [...operations, ...recent].reduce((latest, task) =>
      Math.max(latest, task.activity_ms || task.created_ms || 0), 0);
    syncTransferTaskShortcut(activity);
    const button = $('#transfer-tasks');
    const count = button.querySelector('.transfer-task-count');
    if (count.textContent !== String(operations.length)) {
      count.textContent = String(operations.length);
      count.hidden = operations.length === 0;
      layoutHeader();
    }
    const panel = $('#transfer-tasks-dialog');
    if (!panel) return;
    panel.querySelector('.transfer-tasks-status').hidden = true;
    const tbody = panel.querySelector('tbody');
    const name = id => [...Nodes.machines, ...Nodes.list].find(n => n.id === id)?.name || '离线机器';
    // Keep controls stable while the user is focusing or clicking a task.
    const signature = JSON.stringify([operations, recent]);
    if (panel._tasksSignature === signature) return;
    panel._tasksSignature = signature;
    tbody.replaceChildren();
    for (const task of [...operations, ...recent]) {
      const row = document.createElement('tr'); row.dataset.operation = task.request.operation_id;
      const session = document.createElement('td');
      const members = task.plan?.sessions;
      const title = task.title || (members?.find(m => m.uid === task.request.uid) || members?.[0])?.title || '会话组';
      const sessionName = el('div', 'transfer-session-name', title);
      sessionName.title = title;
      session.append(sessionName, el('div', 'transfer-session-detail',
        `${name(nodeOf(task.request.uid))} → ${name(task.request.target_node)}`));
      if (task.created_ms) session.append(el('div', 'transfer-session-detail', fmtTime(task.created_ms)));
      const phase = document.createElement('td');
      phase.textContent = transferPhaseLabel(task);
      if (task.error) phase.append(el('div', 'transfer-task-error', task.error));
      const action = document.createElement('td'), open = document.createElement('button');
      open.type = 'button'; open.className = 'btn';
      const terminal = task.phase === 'complete' || task.phase === 'aborted';
      const uid = task.phase === 'complete' ? task.target_uid : task.request.uid;
      open.textContent = terminal ? (task.phase === 'complete' ? '打开目标会话' : '打开源会话') : '查看进度';
      open.disabled = terminal && !uid;
      open.onclick = async () => {
        if (terminal) {
          panel.close(); panel.remove();
          if (!await openExternalSession(uid, 'push')) await openSession(uid, null, {exact:true});
          return;
        }
        open.disabled = true;
        try {
          const response = await fetch(appUrl('api/session/transfer/progress'), {method:'POST', headers:{'Content-Type':'application/json'}, body:JSON.stringify(task.request)});
          const data = await response.json();
          if (!panel.isConnected) return;
          if (response.ok && (data.phase === 'complete' || data.phase === 'aborted')) {
            await refreshTransferTasks();
            return;
          }
          if (!response.ok || !data.plan) throw new Error(data.error?.message || data.error || '清单暂不可用');
          panel.close(); panel.remove();
          await cloneSessionGroup(task.request.uid, data);
        } catch (failure) {
          const error = panel.querySelector('.transfer-error'); error.textContent = failure.message; error.hidden = false;
        } finally {open.disabled = false;}
      };
      action.append(open); row.append(session,phase,action); tbody.append(row);
    }
    if (!operations.length && !recent.length) {
      const row = document.createElement('tr'), cell = document.createElement('td');
      cell.colSpan = 3; cell.textContent = '暂无迁移任务'; row.append(cell); tbody.append(row);
    }
  } catch (error) {
    const status = $('#transfer-tasks-dialog .transfer-tasks-status');
    if (status) {status.textContent = '无法读取迁移任务，正在重试…'; status.hidden = false;}
    console.warn('迁移任务读取失败', error);
  }
  finally {transferTasksLoading = false;}
}
$('#transfer-tasks').onclick = () => {
  $('#transfer-tasks-dialog')?.remove();
  const panel = document.createElement('dialog'); panel.id = 'transfer-tasks-dialog'; panel.className = 'app-dialog transfer-dialog';
  panel.setAttribute('aria-labelledby','transfer-tasks-title');
  panel.innerHTML = `<div class="transfer-head"><div><h2 id="transfer-tasks-title">迁移任务</h2></div><button type="button" class="transfer-close" aria-label="关闭">×</button></div>
    <div class="transfer-body"><div class="transfer-table-scroll"><table class="transfer-tasks-table"><thead><tr><th scope="col">会话</th><th scope="col">状态</th><th scope="col">操作</th></tr></thead><tbody></tbody></table></div><p class="transfer-tasks-status" role="status">正在读取迁移任务…</p><p class="transfer-error" role="alert" hidden></p></div>`;
  const close = () => {panel.close(); panel.remove();};
  panel.querySelector('.transfer-close').onclick = close;
  panel.addEventListener('cancel', e => {e.preventDefault(); close();});
  document.body.append(panel); panel.showModal(); refreshTransferTasks();
};
// Unfinished operations advance on the Hub without a UI event, so follow them
// (and an open task panel) every 5 s. With none outstanding, list events and
// this page's own actions refresh the button; a slow read covers operations
// started elsewhere, and polling stays fast while the event channel is down.
const TRANSFER_TASKS_MS = 5000, TRANSFER_TASKS_IDLE_MS = 60000;
refreshTransferFrozen();
setInterval(() => {
  if (document.hidden) return;
  if (uiEventsReady && !transferFrozenUids.size && !transferTasksOpen
      && !$('#transfer-tasks-dialog') && Date.now() - transferFrozenAt < TRANSFER_TASKS_IDLE_MS) return;
  void refreshTransferFrozen();
}, TRANSFER_TASKS_MS);
addEventListener('sessiondock-ui-sessions', () => refreshTransferFrozen(true));
addEventListener('sessiondock-network-resumed', () => refreshTransferFrozen(true));
document.addEventListener('visibilitychange', () => { if (!document.hidden) void refreshTransferFrozen(true); });
if (HUB_MODE) {
  $('#transfer-tasks').hidden = false;
  layoutHeader();
  refreshTransferTasks(false);
  setInterval(() => {
    if (document.hidden || SessionDockNetwork.paused) return;
    if (!transferTasksOpen && uiEventsReady && !$('#transfer-tasks-dialog')
        && Date.now() - transferTasksAt < TRANSFER_TASKS_IDLE_MS) return;
    refreshTransferTasks(false);
  }, TRANSFER_TASKS_MS);
  addEventListener('sessiondock-ui-sessions', () => refreshTransferTasks(false));
  addEventListener('sessiondock-network-resumed', () => refreshTransferTasks(false));
}

function treeDeleteUnavailable(row) {
  if (sessionTransferFrozen(row?.uid)) return transferFrozenReason;
  if (SessionDockCapabilities.config.session_delete_tree !== true) return '此节点尚未启用删除会话树。';
  const allowedSources = Array.isArray(SessionDockCapabilities.config.session_delete_tree_sources)
    ? SessionDockCapabilities.config.session_delete_tree_sources
    : ['claude', 'codex', 'grok', 'droid'];
  if (!row || row.pending || !allowedSources.includes(row.source)) return '此会话来源尚不支持整棵树移入回收站。';
  if (sessionStoppable(row.uid)) return '会话正在运行，请先停止后再删除会话树。';
  return '';
}

function paintTreeDeleteAvailability(button, row) {
  setControlUnavailable(button, treeDeleteUnavailable(row));
}

async function deleteSessionTree(uid) {
  if ($('#delete-tree-dialog')) return;
  const row = sidebarSessions().find(m => m.uid === uid);
  const reason = treeDeleteUnavailable(row);
  if (reason) {await appAlert(reason); return;}
  const dialog = document.createElement('dialog');
  dialog.id = 'delete-tree-dialog'; dialog.className = 'app-dialog transfer-dialog';
  dialog.setAttribute('aria-labelledby', 'delete-tree-title');
  dialog.innerHTML = `<div class="transfer-head"><h2 id="delete-tree-title">删除会话树</h2><button class="transfer-close" type="button" aria-label="关闭">×</button></div>
    <div class="transfer-body">
      <p class="transfer-notice">删除整个关联组：包含关联祖先、兄弟分支、下级会话和子代理。确认后整组移入一个回收站条目，可整体恢复。</p>
      <div class="transfer-progress" hidden>
        <p id="delete-tree-progress-label" class="transfer-progress-label" role="status" aria-live="polite"></p>
        <p class="transfer-progress-detail"></p>
        <div class="search-progress-track transfer-progress-track" role="progressbar" aria-labelledby="delete-tree-progress-label" aria-valuemin="0" aria-valuemax="100"><i></i></div>
      </div>
      <div class="transfer-section-head"><h3>将删除的整组会话</h3><span class="clone-status" role="status">正在读取清单…</span></div>
      <div class="transfer-table-scroll" tabindex="0" role="region" aria-label="会话树清单">
        <table class="clone-members"><thead><tr><th scope="col">会话</th><th scope="col">来源</th><th scope="col">关联</th><th scope="col" class="transfer-number">历史文件</th><th scope="col" class="transfer-number">大小</th></tr></thead>
        <tbody><tr><td colspan="5" class="transfer-empty">正在检查关联会话和历史依赖…</td></tr></tbody></table>
      </div><p class="transfer-error" role="alert" hidden></p>
    </div><div class="transfer-footer"><button type="button" class="btn tree-close">取消</button><button type="button" class="btn danger tree-confirm" disabled>删除整棵树</button></div>`;
  const $d = selector => dialog.querySelector(selector);
  const confirm = $d('.tree-confirm'), error = $d('.transfer-error');
  const saved = store.get('treeDeleteRequest', null);
  let deleteRequestId = saved?.uid === uid ? saved.request_id : null;
  let plan = null, busy = !!deleteRequestId, finished = false, timer = null, polling = false, overall = 0;
  let lastProgressLog = -Infinity;
  const request = async (action, body) => {
    const traceId = requestId(), started = performance.now();
    let status = null;
    try {
      const response = await fetch(appUrl(`api/session/tree/${action}`), {method:'POST',
        headers:{'Content-Type':'application/json', 'X-SessionDock-Page':AUDIT_PAGE_ID, 'X-SessionDock-Trace':traceId},
        body:JSON.stringify({uid,...body}), signal:AbortSignal.timeout(20000)});
      status = response.status;
      const data = await response.json();
      if (!response.ok) throw Object.assign(new Error(data.error?.message || data.error || '操作失败'), {status, code:data.code});
      const duration_ms = performance.now() - started;
      if (action !== 'progress') browserAuditEvent('tree.request.completed',
        {action, status, phase:data.phase || '', duration_ms}, {uid, traceId, requestId:body.request_id});
      return data;
    } catch (failure) {
      const now = performance.now();
      if (action !== 'progress' || now - lastProgressLog >= 5000) {
        browserAuditEvent('tree.request.failed', {action, status,
          duration_ms:now - started, code:failure.code || failure.name},
          {uid, traceId, requestId:body.request_id, severity:'error'});
        if (action === 'progress') lastProgressLog = now;
      }
      throw failure;
    }
  };
  function close() {
    clearTimeout(timer); dialog.close(); dialog.remove(); resumeTransferSidebar();
  }
  $d('.transfer-close').onclick = close; $d('.tree-close').onclick = close;
  dialog.addEventListener('cancel', e => {e.preventDefault(); close();});
  document.body.appendChild(dialog); dialog.showModal();
  function paint(data) {
    $d('.transfer-progress').hidden = false;
    const tasks = data.work || [];
    let next = tasks.find(t => t.label === '删除会话树')?.done || 0;
    const files = tasks.find(t => t.label === '移入回收站');
    const bytes = tasks.findLast(t => t.unit === 'bytes' && t.total > 0);
    if (files?.total) next = Math.max(next, 25 + 70 * (files.done + (bytes ? bytes.done / bytes.total : 0)) / files.total);
    if (data.phase === 'complete') next = 100;
    overall = Math.max(overall, Math.min(next, data.phase === 'complete' ? 100 : 99));
    const bar = $d('[role="progressbar"]'); bar.setAttribute('aria-valuenow', String(Math.floor(overall))); bar.querySelector('i').style.width = `${overall}%`;
    $d('.transfer-progress-label').textContent = data.phase === 'complete' ? '整棵会话树已移入回收站' : data.phase === 'failed' ? '删除未完成' : `正在删除会话树 · ${Math.floor(overall)}%`;
    const detail = tasks.filter(t => t.label !== '删除会话树').map(t => `${t.label} ${t.unit === 'bytes' ? fmtSize(t.done) : t.done}${t.total != null ? ' / '+(t.unit === 'bytes' ? fmtSize(t.total) : t.total) : ''}${t.unit === 'bytes' ? '' : ' '+t.unit}`).join(' · ');
    $d('.transfer-progress-detail').textContent = detail;
    $d('.transfer-progress-detail').title = detail;
  }
  function complete(data) {
    if (finished) return;
    finished = true; busy = false; store.set('treeDeleteRequest', null);
    confirm.hidden = true; $d('.tree-close').textContent = '完成';
    const removed = new Set((data.deleted || []).map(m => m.uid));
    forgetDeletedReceipts(data.deleted || []);
    if (removed.has(S.sel)) {
      closeWatch(); S.sel = null; store.set('sel', null);
      $('#detail').innerHTML = '<div class="empty">整棵会话树已移入回收站<br><button type="button" class="btn" id="detail-open-trash">打开回收站</button></div>';
      $('#detail-open-trash').onclick = openTrash;
      ensureConsolePlaceholder(); auditDetailRendered('trashed'); showMobileList();
    }
    S.sessions = S.sessions.filter(m => !removed.has(m.uid));
    if (S.results) S.results = S.results.filter(m => !removed.has(m.uid));
    renderChips(); renderSide();
  }
  function acceptStatus(data) {
    paint(data);
    if (data.phase === 'complete') complete(data);
    if (data.phase === 'failed') {
      finished = true; busy = false; store.set('treeDeleteRequest', null);
      if (S.sel) watchSession(S.sel, S.agent);
      error.textContent = data.error || '删除未完成，请检查回收站后重新预览。'; error.hidden = false;
      confirm.hidden = true; $d('.tree-close').textContent = '关闭';
    }
  }
  async function poll() {
    if (!dialog.isConnected || !busy || polling) return;
    polling = true;
    try { const data = await request('progress', {request_id:deleteRequestId}); error.hidden = true; acceptStatus(data); }
    catch (failure) {
      if (failure.status === 404 && failure.code === 'not_found') acceptStatus({phase:'failed', error:'服务器尚无此删除记录，请关闭后重新预览。'});
      else {error.textContent = `暂时无法读取删除进度：${failure.message}。关闭窗口不会中断删除，重新打开可继续查看。`; error.hidden = false;}
    }
    finally {polling = false; if (dialog.isConnected && busy) timer = setTimeout(poll, 250);}
  }
  confirm.onclick = async () => {
    if (busy || !plan) return;
    busy = true; confirm.disabled = true; confirm.textContent = '正在删除…'; error.hidden = true;
    deleteRequestId = requestId(); store.set('treeDeleteRequest', {uid, request_id:deleteRequestId});
    if (plan.sessions.some(m => m.uid === S.sel)) closeWatch();
    paint({phase:'checking'}); $d('.tree-close').textContent = '关闭';
    try {acceptStatus(await request('delete', {request_id:deleteRequestId, uids:plan.sessions.map(m => m.uid)}));}
    catch (failure) {
      if (failure.status >= 400 && failure.status < 500) acceptStatus({phase:'failed', error:failure.message});
      else {error.textContent = `请求结果尚未确认：${failure.message}，正在查询同一次删除。`; error.hidden = false;}
    }
    if (busy) void poll();
  };
  if (deleteRequestId) {
    $d('.clone-status').textContent = '正在读取上次删除记录…'; confirm.hidden = true; $d('.tree-close').textContent = '关闭'; void poll();
  } else {
    try {
      plan = await request('plan', {});
      if (!dialog.isConnected) return;
      renderSessionGroupMembers(dialog, plan, uid); confirm.disabled = false;
    } catch (failure) { if (dialog.isConnected) {error.textContent = failure.message; error.hidden = false; $d('.clone-status').textContent = '清单读取失败';} }
  }
}
