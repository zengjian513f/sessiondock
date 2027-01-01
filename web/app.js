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
  liveExternalSdk: new Set(), // external ACP / ChatGPT Desktop, observation only
  observedNodes: new Set(), // a completed external scan, independent of coverage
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

const el = SessionDockDom.el;
// Use only for application markup whose interpolated values are escaped.
const htmlEl = (tag, cls, markup) => {
  const n = el(tag, cls);
  n.innerHTML = markup;
  return n;
};
const esc = SessionDockDom.esc;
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
const SHELL_ENV_VISIBLE_COOLDOWN_MS = 30000;
let shellEnvRun = 0;
let shellEnvShown = [];
let lastShellEnvCheckAt = 0;
function shellEnvTargets() {
  if (!HUB_MODE) return [{key: 'local', name: serverHostname || Nodes.list[0]?.name || '本机', prefix: ''}];
  // 正在重启的机器暂时离线也要继续问，直到它带着新的启动时间回来。
  return Nodes.list.filter(node => node.online !== false || shellEnvRestarting.has(node.id))
    .map(node => ({key: node.id, name: node.name || node.id, prefix: `api/nodes/${node.id}/`}));
}

async function checkShellEnv() {
  if (SessionDockNetwork.paused) return;
  lastShellEnvCheckAt = Date.now();
  const run = ++shellEnvRun;
  const targets = shellEnvTargets();
  let aggregate = null;
  if (HUB_MODE && targets.length) {
    try {
      const response = await fetch(appUrl('api/shell-env'), {cache: 'no-store'});
      if (response.ok) {
        const body = await response.json();
        if (body && typeof body.nodes === 'object' && body.nodes && !Array.isArray(body.nodes)) {
          aggregate = body.nodes;
        }
      }
    } catch { /* 回退逐节点查询 */ }
  }
  const found = await Promise.all(targets.map(async target => {
    let data = null;
    const restarting = shellEnvRestarting.get(target.key);
    if (aggregate && !restarting && Object.hasOwn(aggregate, target.key)) {
      data = aggregate[target.key];
    } else {
      try {
        const response = await fetch(appUrl(target.prefix + 'api/shell-env'), {cache: 'no-store'});
        if (response.ok) data = await response.json();   // 旧后端没有这个接口
      } catch { /* 机器重启或离线 */ }
    }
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
  if (!document.hidden && Date.now() - lastShellEnvCheckAt >= SHELL_ENV_VISIBLE_COOLDOWN_MS) checkShellEnv();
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
// Only drive and UNC paths treat backslashes as separators. Keep the original
// cwd for filesystem actions, and use one spelling per directory for colors.
function displayCwd(p) {
  if (isWindowsDrivePath(p) || /^(?:\\\\|\/\/)[^\\/]+[\\/][^\\/]+/.test(p)) {
    const path = p.replaceAll('/', '\\').replace(/^\\\\\?\\UNC\\/i, '\\\\')
      .replace(/^\\\\\?\\(?=[a-z]:\\)/i, '').replace(/\\+$/, '');
    return /^[a-z]:$/i.test(path) ? path + '\\' : path;
  }
  return (p || '(未知)').replace(/^\/home\/[^/]+/, '~');
}

function cwdSeparator(path) {
  return path.startsWith('\\\\') || isWindowsDrivePath(path) ? '\\' : '/';
}

function cwdParts(path) {
  if (path === '/' || /^[a-z]:\\$/i.test(path)) return [path];
  if (path.startsWith('\\\\')) {
    const parts = path.slice(2).split('\\');
    parts[0] = '\\\\' + parts[0];
    return parts;
  }
  return path.split(cwdSeparator(path));
}

/** 家目录缩成 ~; 过长的路径中间省略, 首尾都是有信息量的部分。
 *  不能用 CSS direction:rtl 来截左边 —— bidi 会把开头的 "/" 挪到末尾。 */
function shortCwd(p, max = 40) {
  p = displayCwd(p);
  if (p.length <= max) return p;
  const seg = cwdParts(p);
  return seg.length > 3 ? [seg[0], seg[1], '…', ...seg.slice(-2)].join(cwdSeparator(p)) : p;
}

const TIMELINE_PATH_CACHE_LIMIT = 8192;
const timelinePathCache = new Map();
function timelinePath(cwd) {
  const key = cwd || '';
  let hit = timelinePathCache.get(key);
  if (hit !== undefined) return hit;
  hit = displayCwd(key).replace(/\/+$/, '') || '/';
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
    const parts = cwdParts(path);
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
  const prevColors = timelineScreen.colors, prevDepths = timelineScreen.depths;
  const nextDepths = timelineTintDepths(rows.keys());
  const sameMap = (a, b) => a.size === b.size && [...a].every(([k, v]) => b.get(k) === v);
  const mapChanged = !sameMap(prevColors, colors) || !sameMap(prevDepths, nextDepths);
  timelineScreen = {colors, depths: nextDepths};
  if (mapChanged) {
    for (const element of elements) paintTimelinePath(element);
  } else {
    for (const element of elements) {
      const expected = colors.get(element.dataset.path) || '';
      if ((element.dataset.cwdColor || '') !== expected) paintTimelinePath(element);
    }
  }
  paintHeadDirectory();
}

let timelineColorSaveTimer = 0;
function flushTimelineColors() {
  if (!timelineColorSaveTimer) return;
  clearTimeout(timelineColorSaveTimer);
  timelineColorSaveTimer = 0;
  store.set('timelineDirectoryColors', [...timelineColorMemory]);
}

function rememberTimelineColors() {
  for (const path of timelineColorMemory.keys()) {
    if (timelineColorMemory.size <= TIMELINE_COLOR_MEMORY) break;
    timelineColorMemory.delete(path);
  }
  clearTimeout(timelineColorSaveTimer);
  timelineColorSaveTimer = setTimeout(flushTimelineColors, 300);
}
addEventListener('pagehide', flushTimelineColors);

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
    const parts = cwdParts(path), leaf = parts.at(-1);
    // Match abbreviations against slash-joined components on both platforms.
    const matchPath = parts.join('/');
    for (const part of new Set(parts)) frequency.set(part, (frequency.get(part) || 0) + 1);
    // Any matching abbreviation must contain every literal component. Index
    // those components so same-basename temporary directories do not require
    // an all-pairs regex scan (their distinguishing component is often unique).
    if (!peers.has(leaf)) peers.set(leaf, new Map());
    const components = peers.get(leaf);
    for (const part of new Set(parts)) {
      if (!components.has(part)) components.set(part, new Set());
      components.get(part).add(matchPath);
    }
  }
  const plans = new Map(paths.map(path => {
    const parts = cwdParts(path), matchPath = parts.join('/'), sep = cwdSeparator(path);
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
      if (pattern && [...candidates].some(other => other !== matchPath && pattern.test(other))) {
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
      labels.push({text: shown.map(part => part.text).join(sep), parts: shown});
    }
    return [path, {leaf, labels}];
  }));
  timelinePlanCache = {paths: pathSet, plans};
  return plans;
}

function timelineFullLabel(path) {
  const parts = cwdParts(path);
  return {text: path, parts: parts.map((text, to) => ({text, to}))};
}

function timelinePathMarkup(label, depth = 1) {
  const start = label.parts.at(-1).to + 1 - depth;
  const split = label.parts.findIndex(part => part.to >= start);
  const sep = cwdSeparator(label.text);
  const prefix = label.parts.slice(0, split).map(part => part.text + sep).join('');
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
    if (typeof SdkUI !== 'undefined' && typeof SdkUI.evictHistoryView === 'function') {
      SdkUI.evictHistoryView(key);
    }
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
  // Catalog refreshes merge into meta without fetching any text. Keep the
  // timestamp of the actual tail read, including across backward pages.
  if (partial?.preview && !Object.hasOwn(partial, 'tailUpdated'))
    partial = {...partial, tailUpdated:data.meta.updated};
  cachePut(key, {meta: data.meta, msgs: data.messages, presentation: data.presentation, version: data.version,
    end: data.end, anchor: data.anchor, activity: data.activity, bytes,
    prompt: data.prompt || null, cli: data.cli ?? null,
    total: data.message_total, partial});
}
const CODEX_PREVIEW_BYTES = 256 * 1024 * 1024;
function useCodexPreview(uid, agent) {
  if (agent || !uid?.startsWith('codex:')) return false;
  const cap = HUB_MODE ? Nodes.capabilities[nodeOf(uid)] : SessionDockCapabilities.config;
  const row = indexedSessions().byUid.get(uid);
  return cap?.codex_preview === true && row?.size >= CODEX_PREVIEW_BYTES;
}

async function fetchMessages(uid, opts = {}) {
  const stall = new AbortController();
  const deadline = browserRequestDeadline(() => stall.abort(
    new DOMException('会话读取超时，请检查连接后重试。', 'TimeoutError')), opts.fromPreview ? 125000 : SYNC_STALL_MS);
  const activity = () => {
    deadline.restart();
    opts.onActivity?.();
  };
  activity();
  try {
    const request = {...opts,
      signal: AbortSignal.any([stall.signal, opts.signal].filter(Boolean)), onActivity: activity, deadline};
    const result = await fetchMessageBody(uid, request);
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
  if (opts.fromPreview) p.set('from_preview', '1');
  if (opts.preview) {
    p.set('window', 'preview');
    p.set('preview_batch', '1');
    if (opts.before) p.set('start', opts.before);
  } else if (opts.windowed) p.set('window', '1');
  const traceId = requestId();
  if (!opts.preview && uid.startsWith('codex:')) p.set('tools', 'tail');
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
      if (e.partial?.preview) {
        const row = indexedSessions().byUid.get(uid);
        const box = SdkView.uid === uid && SdkView.pane ? SdkView.box : $('#msgs');
        if (row && !e.loadingPreview && (!box || atBottom(box))
            && (row.size !== e.end || row.updated !== e.partial.tailUpdated))
          await readCodexPreview(uid, e, ac.signal);
        return 0;
      }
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
  const e = cache.get(viewKey(uid, agent));
  // 从当前缓存游标建立 watch；建连期间不用立即发一条相同的增量请求。
  if (e && S.sel === uid && S.agent === agent) S.lastSync = Date.now();
  scheduleTickSync();
  // Reserve the HTTP/1 connection while a separate SDK stream is opening or
  // active. An SDK history-only pane still needs the native history watch.
  if (typeof SdkView !== 'undefined' && SdkView.pane
      && SdkView.uid === uid && SdkView.agent === agent
      && SdkView.es && SdkView.es.readyState !== EventSource.CLOSED) return;
  if (SessionDockNetwork.paused || document.hidden) return;
  if (migrationReadPaused(uid, agent)) { renderMigrationReadFailure(uid, agent); return; }
  if (!e || e.partial?.preview || !window.EventSource) return;
  const connectionId = requestId();
  const p = new URLSearchParams({ uid, start: e.end, head: e.version.head,
    anchor: e.anchor || '', page: AUDIT_PAGE_ID, connection: connectionId });
  if (agent) p.set('agent', agent);
  if (uid.startsWith('codex:')) p.set('tools', 'tail');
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
    scheduleTickSync();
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
  scheduleTickSync();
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
  const running = (status.children && !status.sdk ? '原生子代理仍在运行' : S.liveExternalSdk.has(uid) ? externalOwnerLabel(uid) : status.sdk ? '受管 SDK 会话运行中' : tmux ? '受管会话运行中' : '会话运行中')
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
    : S.liveExternalSdk.has(uid) ? externalOwnerLabel(uid)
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

/** 兜底轮询: SSE 连着的时候只是很慢地对一下账, 断了才回到自适应的快节奏。按需定时，无选中/隐藏时不空转。 */
let tickSyncTimer = 0;
function scheduleTickSync() {
  clearTimeout(tickSyncTimer);
  tickSyncTimer = 0;
  if (SessionDockNetwork.paused || !S.sel || document.hidden) return;
  const now = Date.now();
  const pushing = _es && _esUid === S.sel && _es.readyState === 1;
  const gap = pushing ? BACKUP_MS : (S.live.has(S.sel) ? S.syncGap : SYNC_MS);
  let delay = Math.max(TICK_MS, (S.lastSync || 0) + gap - now);
  if (typeof backgroundTasksNextDelay === 'function') {
    const bgDelay = backgroundTasksNextDelay(now);
    if (bgDelay !== null) delay = Math.min(delay, bgDelay);
  }
  tickSyncTimer = setTimeout(tickSync, Math.max(TICK_MS, delay));
}

function tickSync() {
  tickSyncTimer = 0;
  if (SessionDockNetwork.paused || !S.sel || document.hidden) return;
  if (migrationReadPaused(S.sel, S.agent)) { scheduleTickSync(); return; }
  refreshBackgroundTasks();
  const pushing = _es && _esUid === S.sel && _es.readyState === 1;
  const gap = pushing ? BACKUP_MS : (S.live.has(S.sel) ? S.syncGap : SYNC_MS);
  if (Date.now() - (S.lastSync || 0) < gap) { scheduleTickSync(); return; }
  S.lastSync = Date.now();
  const uid = S.sel;
  const agent = S.agent;
  syncSession(uid, agent).then(n => {
    if (uid !== S.sel || agent !== S.agent || pushing) return;
    S.syncGap = n ? FAST_MIN : Math.min(FAST_MAX, Math.round(S.syncGap * 1.5));
  }).finally(scheduleTickSync);
}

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
    if (!Array.isArray(d?.uids)) throw new Error('运行状态格式错误');
  } catch (error) {
    if (S.observedNodes.size) {
      S.observedNodes.clear();
      refreshComposerRunControls();
    }
    throw error;
  } finally { clearTimeout(timeout); }
  const observed = new Set(HUB_MODE ? d.observed_nodes || []
    : d.scan?.enabled && d.scan.stats && !d.scan.status ? [''] : []);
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
    || setChanged(observed, S.observedNodes)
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
  S.observedNodes = observed;
  S.liveWorking = nextWorking;
  S.liveStarted = nextStarted;
  lastLiveLoadedAt = performance.now();
  SdkView.syncRunning();
  trimCache();
  if (changed) {
    paintLive();
    scheduleTickSync();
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
  const side = $('#side');
  if (side) {
    for (const n of side.querySelectorAll('.item.agent')) paintAgentStatus(n);
    for (const n of side.querySelectorAll('.item[data-uid]')) {
      const pendingRunning = n.dataset.tmuxName && liveIndex.pendingRunningNames.has(n.dataset.tmuxName);
      n.classList.toggle('live', n.dataset.tmuxName ? !!pendingRunning : S.live.has(n.dataset.uid));
      n.classList.toggle('live-tmux', n.dataset.tmuxName ? !!pendingRunning : S.liveTmux.has(n.dataset.uid));
      paintItemStatus(n, liveIndex);
    }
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
  if (!(SessionDockCapabilities.config.ui_events && window.EventSource) || uiEventsRecovering) pollLive();
  if (S.sel && cache.get(viewKey(S.sel, S.agent))) {
    syncSession(S.sel, S.agent).then(() => watchSession(S.sel, S.agent));
  }
  scheduleTickSync();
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
      body: JSON.stringify({defer: true, views: batch.map(({uid, opts}) => ({
        uid: node ? uid.replace(`:${node}~`, ':') : uid, agent: opts.agent || '',
        start: opts.start || 0, head: opts.head || '', anchor: opts.anchor || '', resume: opts.resume,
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
        error.unreadResult = true;
        batch[i].reject(error);
      } else batch[i].resolve({data, bytes: 0});
    });
  } catch (error) {
    for (const item of batch) item.reject(error);
  } finally { clearTimeout(timer); }
}

async function syncSidebarView(row, base, latest) {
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
    const selected = () => S.sel === row.uid && S.agent === row.agent
      && (!MOBILE.matches || document.body.classList.contains('mobile-detail'));
    const opts = {agent: row.agent, start: base.end, head: base.head, anchor: base.anchor};
    let data, attempt = 0;
    // Keep ownership of this cursor through slow reads and backoff. Events
    // arriving meanwhile replace one pending cursor instead of starting retries.
    for (;;) {
      if (!sameCheckpoint() || selected()) return;
      try {
        ({data} = await fetchUnreadSummary(row.uid, opts));
      } catch (error) {
        if (attempt >= 3 || !transientReadFailure(error)) return;
        // A completed job that failed while the native file was changing
        // needs a fresh read. Replaying its receipt would repeat the error.
        if (error.unreadResult) delete opts.resume;
        await new Promise(resolve => setTimeout(resolve, retryDelay(attempt++)));
        continue;
      }
      if (!sameCheckpoint() || selected()) return;
      if (!data.pending) break;
      // A pending entry has no count or checkpoint yet. Only this entry needs
      // another request. Old nodes answer synchronously and skip this branch.
      opts.resume = data.resume;
      await new Promise(resolve => setTimeout(resolve, 500));
    }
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
  } finally {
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
  // Text previews concatenate byte ranges. Only full history can place
  // inferred commands relative to messages outside the loaded range.
  if (entry.partial?.preview) return false;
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
let bootStartedAt = 0, lastLiveLoadedAt = 0, uiEventsBootStream = null, uiEventsBootInitials = 0, uiEventsOpenedOnce = false, uiEventsSawError = false;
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

function queueUiChange(change, stream, disconnected, bootInitial = 0) {
  if (!uiEventPending) uiEventPending = {
    stream, disconnected, initial:false, live:false, term:false, sessions:false, awaitBoot:false, cursors:new Map(),
  };
  const pending = uiEventPending;
  pending.initial ||= !!change.initial;
  pending.observation = change.observation;
  // bootInitial === 1 is the immediate connect frame emitted before the server's
  // first observe() cycle (ui_events.rs:683): reuse the in-flight/fresh boot reads.
  // bootInitial === 2 is the server's post-subscribe reconciliation barrier
  // (ui_events.rs:636): reconcile sessions (?sig= -> 67B if unchanged), live & term
  // so files written right before page load are never missed, while still avoiding
  // duplicate boot fetches of groups/frozen/drafts unless reconnect or sessions changed.
  if (bootInitial === 1) {
    pending.awaitBoot = true;
    pending.live ||= !!change.live || (!livePollRequest && !lastLiveLoadedAt);
    pending.term ||= !!change.term || (typeof T !== 'undefined' && !T.listRequest && !T.listLoaded);
    pending.sessions ||= !!change.sessions || (!sessionLoadActive && !S.catalogReady);
  } else {
    for (const key of ['live', 'term', 'sessions']) pending[key] ||= !!(change.initial || change[key]);
  }
  for (const row of change.cursors || []) pending.cursors.set(viewKey(row.uid, row.agent), row);
  void applyUiChanges();
  // Side panels (groups, transfer tasks) refresh on list invalidations and
  // reconnect baselines instead of keeping their own fast timers.
  if ((!bootInitial && change.initial) || change.sessions) dispatchEvent(new CustomEvent('sessiondock-ui-sessions'));
  // A reconnect baseline also rereads: a draft change may have happened
  // while the stream was down.
  if ((change.drafts || (!bootInitial && change.initial)) && typeof followPushedDraft === 'function') followPushedDraft();
}
async function applyUiChanges() {
  if (uiEventApplying) return;
  uiEventApplying = true;
  try {
    while (uiEventPending && !document.hidden) {
      const change = uiEventPending; uiEventPending = null;
      if (change.awaitBoot) {
        await Promise.allSettled([
          !change.live && livePollRequest ? livePollRequest : null,
          !change.term && typeof T !== 'undefined' && T.listRequest ? T.listRequest : null,
          !change.sessions && sessionLoadActive && sessionLoadDone ? sessionLoadDone : null,
        ]);
      }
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
  uiEventsBootStream = null;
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
  if (!uiEventsOpenedOnce) {
    uiEventsOpenedOnce = true;
    uiEventsBootStream = stream;
  }
  const disconnected = reason => {
    if (uiEvents !== stream) return;
    uiEventsSawError = true;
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
      if (!change.retry) {
        let bootInitial = 0;
        if (change.initial && stream === uiEventsBootStream && !uiEventsSawError
            && !uiEventsRecovering && bootStartedAt > 0 && Date.now() - bootStartedAt < 4000) {
          bootInitial = ++uiEventsBootInitials;
        }
        queueUiChange(change, stream, disconnected, bootInitial);
      }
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
  scheduleTickSync();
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
  if (current.source === 'kiro' && SdkView.uid === current.uid && SdkView.active?.nativeActionPending) return false;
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
  const readHistory = () => historyReady ||= (async () => {
    // On a cold Hub deep link the row can arrive before the node advertises
    // preview support. Do not accidentally start a multi-GB parse in between.
    if (HUB_MODE && row?.source === 'codex' && !selectedAgent && row.size >= CODEX_PREVIEW_BYTES
        && !Nodes.capabilities[nodeOf(uid)]) await waitForTermList(nodeOf(uid));
    return fetchMessages(uid, {agent: selectedAgent, signal: ac.signal, windowed: true,
      preview: useCodexPreview(uid, selectedAgent)});
  })().then(result => {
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
  if (!checkpoint.partial?.preview)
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
  disposeSearchMarkObserver(box);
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
      if (root.childElementCount) root.querySelectorAll?.(richSelector).forEach(visit);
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
    const isSyntaxTokenTarget = target => target.localName === 'sd-syntax-slice'
      || (target.localName === 'code' && (target.dataset?.syntaxDone === '1' || target.classList?.contains('hljs')));
    syncTail();
    ConversationUI.refreshToolTails(box);
    observeRich(box);
    box._ro = ro;
    const mo = new MutationObserver(ms => measureBrowserWork('conversation.mutations', () => {
      let boxChildrenChanged = false, containerElementsChanged = false, layoutDirty = false;
      for (const m of ms) {
        if (isSyntaxTokenTarget(m.target)) continue;
        layoutDirty = true;
        queueScrollFade(m.target.closest?.(BUBBLE_SCROLL_PREVIEW));
        let addedEl = false, removedEl = false;
        for (const n of m.addedNodes) {
          if (n.nodeType === 1) {
            addedEl = true;
            if (n.localName !== 'mark' && box.contains(n)) observeRich(n);
          }
        }
        for (const n of m.removedNodes) {
          if (n.nodeType !== 1) continue;
          removedEl = true;
          if (n.localName === 'mark' || box.contains(n)) continue;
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
      if (layoutDirty) onLayout();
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

// Preview offsets belong to this display only. They are never sent to
// append, page or watch as a validated native checkpoint.
const PREVIEW_BATCH = 200;

// Older nodes return a single native range. Keep any excess
// from the oldest range with its original preview_end for file resolution.
async function previewBatch(uid, entry, signal, mode) {
  const prepend = mode !== 'refresh';
  const count = mode === 'initial' ? PREVIEW_BATCH - entry.msgs.length : PREVIEW_BATCH;
  const {data, bytes} = prepend
    ? {data: {meta:entry.meta, end:entry.end, partial:entry.partial,
        messages:entry.partial.pending || []}, bytes:entry.bytes}
    : await fetchMessages(uid, {signal, windowed:true, preview:true});
  let total = bytes;
  while (data.partial?.preview && data.partial.before && data.messages.length < count) {
    const before = data.partial.before;
    const page = await fetchMessages(uid, {signal, windowed:true, preview:true, before});
    if (!page.data.partial?.preview || page.data.end !== before || page.data.partial.before >= before)
      throw new Error('预览位置已变化，请重新打开');
    data.messages = page.data.messages.concat(data.messages);
    data.partial = page.data.partial;
    total += page.bytes;
  }
  if (data.partial?.preview) {
    const pending = data.messages.slice(0, -count);
    data.partial = {...data.partial, pending,
      tailUpdated:prepend ? entry.partial.tailUpdated : data.meta.updated};
    data.messages = data.messages.slice(-count);
    if (prepend) data.messages = data.messages.concat(entry.msgs);
  }
  return {data, bytes:total};
}

async function readCodexPreview(uid, entry, signal, mode = 'refresh', button = null) {
  const key = viewKey(uid, null);
  const selection = inflight;
  const full = mode === 'full';
  if (cache.get(key) !== entry) return;
  if (entry.loadingPreview) {
    if (!full || entry.loadingPreview.mode === 'full') return;
    entry.loadingPreview.controller.abort();
  }
  const controller = new AbortController();
  entry.loadingPreview = {mode, controller};
  signal = AbortSignal.any([signal, controller.signal].filter(Boolean));
  if (button) {
    button.disabled = true;
    button.textContent = full ? '正在读取完整历史…' : '正在读取更早的对话…';
  }
  try {
    const before = mode === 'earlier';
    const {data, bytes} = full
      ? await fetchMessages(uid, {signal, windowed:true, fromPreview:true})
      : await previewBatch(uid, entry, signal, mode);
    if (signal.aborted || S.sel !== uid || S.agent || selection !== inflight || cache.get(key) !== entry) return;
    const top = before && button.closest('.history-gap')?.getBoundingClientRect().top;
    const sdkGeneration = before ? sdkHistoryPageGeneration(uid, null, button) : null;
    cacheMessages(key, data, bytes);
    if (!data.partial?.preview)
      S.cursors.set(key, {end:data.end, head:data.version.head, anchor:data.anchor});
    await renderSession(data.meta, data.messages, data.activity);
    if (SdkView.uid === uid && !SdkView.agent) SdkView.useHistory(cache.get(key), true);
    if (before && Number.isFinite(top)) {
      const request = {uid, agent:null, key, entry:cache.get(key), sdkGeneration, viewRequest:selection};
      restoreHistoryPageScroll(top, 0, request.entry, request);
    }
  } catch (error) {
    if (mode === 'initial') return; // Keep the first range and let the reader retry.
    if (!button) throw error;
    if (!signal?.aborted && button.isConnected) {
      button.disabled = false;
      button.textContent = full ? '完整历史读取失败，点击重试' : '预览读取失败，点击重试';
      button.title = error.message;
    }
  } finally {
    if (entry.loadingPreview?.controller === controller) entry.loadingPreview = null;
    if (cache.get(key) === entry && S.sel === uid && !S.agent && !entry.loadingPreview) {
      for (const next of document.querySelectorAll('.history-gap-backward:disabled')) {
        next.disabled = false;
        next.textContent = PREVIEW_LABEL;
      }
    }
  }
}

const PREVIEW_LABEL = `↑ 预览更早的对话（最多 ${PREVIEW_BATCH} 条）`;

function historyGapNode(info) {
  const gap = el('div', 'history-gap');
  const partial = cache.get(viewKey(info.uid, info.agent))?.partial;
  if (partial?.preview) {
    const entry = cache.get(viewKey(info.uid, info.agent));
    const note = el('span', 'history-preview-note', entry.msgs.length ? '大文件 · 对话文字预览' : '本段没有可预览的对话文字');
    gap.append(note);
    for (const full of [true, false]) {
      if (!full && !partial.before && !partial.pending?.length) continue;
      const button = el('button', 'history-gap-button history-gap-' + (full ? 'load' : 'backward'),
        full ? '读取完整历史' : entry.loadingPreview ? '正在补齐对话…' : PREVIEW_LABEL);
      button.disabled = !full && !!entry.loadingPreview;
      button.type = 'button';
      button.onclick = () => readCodexPreview(info.uid, entry, inflight?.signal, full ? 'full' : 'earlier', button);
      gap.append(button);
    }
    return gap;
  }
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
  if (uid.startsWith('codex:')) query.set('tools', 'tail');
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
  if (!historyPagesEnabled() || !entry?.partial || entry.partial.preview) return;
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
  // Older nodes need client-side backfill after their first range.
  if (entry?.partial?.preview && entry.partial.before && entry.msgs.length < PREVIEW_BATCH
      && !entry.partial.pending && !entry.loadingPreview)
    void readCodexPreview(uid, entry, inflight?.signal, 'initial');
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
  if (S.liveExternalSdk.has(row.uid)) return externalOwnerReason(row.uid);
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
  if (S.liveExternalSdk.has(row.uid)) return externalOwnerReason(row.uid);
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
function externalOwnerLabel(uid) {
  return sessionSourceOf(uid) === 'codex' ? 'ChatGPT Desktop 已打开' : '外部 ACP 会话运行中';
}
function externalOwnerReason(uid) {
  return sessionSourceOf(uid) === 'codex' ? 'ChatGPT Desktop 已打开此会话，请在原窗口中操作。'
    : '外部 ACP 会话仅可查看，请在原程序中操作。';
}
function composerExternalCli(uid, agent = null) {
  const live = sessionLiveStatus(uid);
  return !agent && !S.liveExternalSdk.has(uid) && live.live && !live.tmux && !live.sdk && !(typeof takenOver === 'function' && takenOver(uid));
}
function needsExternalCheck(row) {
  if (!row?.uid || row.agent_id || row.pending || row.source === 'shell') return false;
  // Missing capability fields on older nodes retain their existing behavior.
  const cap = HUB_MODE ? Nodes.capabilities[nodeOf(row.uid)] : SessionDockCapabilities.config;
  return (cap?.live === false || cap?.live_partial === true)
    && !S.liveExternalSdk.has(row.uid) && !SdkView.pending(row.uid)
    && !sessionModeActive(row, 'cli') && !sessionModeActive(row, 'sdk');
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
  // A successful partial scan describes what was seen. It still cannot
  // authorize a launch or deletion without the original confirmation.
  const unverified = !discovering && idle && needsExternalCheck(row);
  const observed = unverified && S.observedNodes.has(HUB_MODE ? nodeOf(uid) : '')
    && (HUB_MODE ? Nodes.capabilities[nodeOf(uid)] : SessionDockCapabilities.config)?.live === true;
  const unknown = unverified && !observed;
  const status = !discovering && idle && !agent && S.lastKnownLive.has(uid)
    ? {text: '状态待确认', kind: 'warning'}
    : !agent && externalAcp && sessionSourceOf(uid) === 'codex' ? {text: externalOwnerLabel(uid), kind: 'neutral'}
    : observed && !view?.openFailed ? {text: '未检测到外部 CLI', kind: 'idle'}
    : unknown && !view?.openFailed ? {text: '外部状态未知', kind: 'warning'}
    : !discovering && !observingAgent && !externalAcp
    && (external || idle && !busy && !view?.openFailed)
    ? external ? {text: '正在外部CLI运行', kind: 'neutral'} : {text: '未运行', kind: 'idle'}
    : null;
  return {row, historyOnly, observingAgent, external, externalAcp, unverified, busy, idle, discovering, status};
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
  notice.classList.toggle('external-cli-status', !state.observingAgent && (external || externalAcp || state.unverified));
  const action = external ? '接管' : mode === 'sdk' && codexAgentLoaded(uid, agent) ? '连接' : '启动';
  button.textContent = action;
  button.setAttribute('aria-label', action);
  button.setAttribute('aria-busy', String(busy));
  const reason = S.liveExternalSdk.has(uid) ? externalOwnerReason(uid)
    : external && mode === 'sdk' && !sessionStopCapable() ? '此节点不支持停止外部 CLI。'
    : sessionStartUnavailable(row, mode);
  button.disabled = busy || !!reason;
  button.title = reason || (state.unverified ? '无法核实外部 CLI 状态，请先确认原窗口里的会话已退出。'
    : `${action}${mode === 'sdk' ? ' SDK' : ' CLI'}会话`);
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
        if (result.stage === 'uncertain' || result.stopped === false) throw new Error('停止结果不确定，请核对外部 CLI 后重试。');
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
    if (needsExternalCheck(row)) {
      if (!await appConfirm(`继续启动 ${mode.toUpperCase()} 模式吗？\n\n此会话可能仍在外部 CLI 中运行，当前节点无法核实。请先确认原窗口里的会话已退出，避免重复启动。`)) return;
      // The confirmation only covers an unobserved launch, never a newly discovered takeover.
      if ((!fromMenu && (S.sel !== row.uid || S.agent)) || !needsExternalCheck(row)) return;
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
const externalDeleteNote = rows => rows.some(row => needsExternalCheck(row))
  ? '部分会话无法确认外部运行状态。请先确认对应的外部 CLI 已退出，再删除记录。\n\n' : '';
const kiroDeleteNote = () => 'Kiro 会话会通过原生接口永久删除，不进回收站，无法恢复。';

async function del(m) {
  if (SdkView.pending(m.uid)) return deleteSessions([m.uid]);
  const opencode = m.source === 'opencode';
  const agy = m.source === 'agy';
  const kiro = m.source === 'kiro';
  if (!await appConfirm(`删除会话「${m.title}」?\n\n${externalDeleteNote([m])}${opencode ? opencodeDeleteNote() : agy ? agyDeleteNote() : kiro ? kiroDeleteNote() : (m.fork_parent || forkChildren(m).length) ? '父会话将标记待删除并隐藏，可从回收站恢复。子会话仍可使用；最后一个子会话彻底删除后，父会话也会彻底删除。' : trashLocationNote()}`)) return;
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

let searchController = null;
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
  new MutationObserver(() => scheduleLayoutSessionHead()).observe(document.getElementById(id),
    {attributes: true, attributeFilter: ['hidden', 'class', 'disabled']});
}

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
function initAppUi() {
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
  searchController = SessionDockSearch.create({
    state: S, select: $, capabilities: SessionDockCapabilities, store,
    hub: HUB_MODE, sources: SOURCES, nodes: Nodes, appUrl, esc,
    resetRegexSearch, reTerm, renderSide, showSessionCount, sidebarMatchCount, refreshSearchHighlights, cancelSearchResultJump,
    renderNodes, selectedNodeIds, applyNodeState, selectSessionScope, visible,
    audit: browserAuditEvent, requestId,
    requestHeaders: trace => ({'X-SessionDock-Trace': trace, 'X-SessionDock-Page': AUDIT_PAGE_ID}),
  });
  syncPageReload();
  setSideWidth(store.get('width', SIDE_DEFAULT));
  setSideCollapsed(store.get('sideCollapsed', false), false);
  renderOpts();
  renderPickBar();
  renderView();
  ensureConsolePlaceholder();
}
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
async function waitForTermList(readyNode = '') {
  if (typeof T === 'undefined') await new Promise(resolve =>
    document.addEventListener('DOMContentLoaded', resolve, {once: true}));
  if (readyNode) return loadTermList(false, readyNode);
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

function bootApp() {
  bootStartedAt = Date.now();
  void refreshCleanupCount();
  pollLive();   // 终端面板由 term.js 自己初始化 (它在本文件之后加载)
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
}
