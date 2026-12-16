'use strict';

// Browser telemetry, long-frame attribution, and DOM state audit.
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
  // Resource Timing can be queued a few milliseconds after fetch rejects on abort,
  // and Chromium may stamp responseEnd when the aborted stream finishes tearing down.
  const emit = attempt => {
    if (requestTimingObserver) rememberRequestTimings(requestTimingObserver.takeRecords());
    const cutoff = performance.now() + 1;
    const matches = recentRequestTimings.filter(entry => entry.name === timing.url
      && entry.startTime >= timing.started - 1 && entry.startTime <= timing.dispatched + 1
      && entry.responseEnd <= cutoff);
    if (!matches.length && attempt < 2) {
      setTimeout(() => emit(attempt + 1), 25);
      return;
    }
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
  };
  setTimeout(() => emit(0), 0);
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
  if (!SessionDockCapabilities.allows('audit')) return;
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
  if (!SessionDockCapabilities.allows('audit')) return;
  clearTimeout(consoleButtonTimer);
  consoleButtonTimer = setTimeout(() => auditConsoleButton(reason), 150);
}
if (SessionDockCapabilities.allows('audit')) {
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
  setInterval(() => {
    if (!document.hidden && !globalThis.SessionDockSleep?.sleeping && S.sel) auditConsoleButton('periodic');
  }, 5000);
  document.addEventListener('visibilitychange', () => {
    if (!document.hidden && !globalThis.SessionDockSleep?.sleeping) scheduleConsoleButtonAudit('visible');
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
