'use strict';

// 接管会话: 在服务端把它用 tmux resume 起来, 然后把终端嵌在会话详情底部。
// SSH 例外：PTY 在输入框上方。
// 会话跑在 tmux 里, 所以关掉页面/重启 sessiondock 都不会打断它。
// Hub 的节点侧连接/响应上限是 10 秒；再留出反向代理与浏览器调度余量。
// WebSocket 没有标准的建立超时，必须由页面回收永久 CONNECTING 的尝试。
const TERM_CONNECT_TIMEOUT_MS = 15_000;
const TERM_HEARTBEAT_INTERVAL_MS = 3_000;
const TERM_HEARTBEAT_TIMEOUT_MS = 10_000;
// Claim includes browser/proxy transit plus the Hub's 5 s connect / 10 s read
// waits. A 5 s page deadline can cancel before the node even sees the request.
const TERM_CLAIM_TIMEOUT_MS = 20_000;
const TERM_LAYOUT_POLICY_VERSION = 2;
// 每次页面加载独立生成；不写 local/sessionStorage，复制标签页也不会复制归属。
const TERM_PAGE_ID = window.__sessiondockPageId || crypto.randomUUID?.()
  || [...crypto.getRandomValues(new Uint8Array(16))]
    .map(value => value.toString(16).padStart(2, '0')).join('');

const T = {
  term: null,      // 当前视图的网格终端
  ws: null,
  name: null,      // 当前挂着的 tmux 会话名
  uid: null,       // 对应的 SessionDock 会话
  views: new Map(), // 已打开过且仍存活的 tmux → 终端视图/WebSocket；切会话只隐藏
  ended: new Map(), // Explicit host exit, pinned to UID/instance.
  enabled: false,
  listLoaded: false,
  listRequest: null,   // 进行中的 api/term/list 请求；首屏的 live 轮询复用它而不是再发一次
  listLoadedAt: 0,     // 上次列表成功返回的时刻（performance.now）；live 轮询据此跳过刚拉过的重复请求
  listError: '',
  unavailable_reason: '',
  height: store.get('termh', 320),
  mode: store.get('termmode', 'full'), // normal(手动分屏) | collapsed(对话：PTY+输入) | full(纯终端)
  shiftSelect: false,                       // 手机 Shift：拖动选字，或修饰下一次快捷键
  altArmed: false,                          // 手机 Alt：只修饰下一次输入
  ctrlArmed: false,                         // 手机 Ctrl / 桌面右 Ctrl：只修饰下一次输入
  sources: {},
  home: '',
  pending: [],
  sdkSessions: [],
  pendingModes: new Map(), // 临时会话名 → 打开前的终端布局；退出未落盘时恢复
  openViews: new Map(store.get('termviews', [])), // tmux 名 → {mode, height}
};
// 旧版把 normal 当默认布局，无法区分“系统默认分屏”和“用户手动分屏”。
// 升级时只迁移一次；此后 normal 只会由拖动分界线产生并照常按会话保存。
if (+store.get('termLayoutPolicyVersion', 0) < TERM_LAYOUT_POLICY_VERSION) {
  if (T.mode === 'normal') T.mode = 'full';
  T.openViews = new Map([...T.openViews].map(([name, layout]) => [
    name, layout?.mode === 'normal' ? { ...layout, mode: 'full' } : layout,
  ]));
  store.set('termmode', T.mode);
  store.set('termviews', [...T.openViews]);
  store.set('termLayoutPolicyVersion', TERM_LAYOUT_POLICY_VERSION);
}
const TERM_FONT_SAMPLE = 'MW0il中文，。！？（）【】';
let resolvedTermFont = '';
let resolvedTermFontKey = '';
let termFontResolveEpoch = 0;

function termTheme() {
  const css = getComputedStyle(document.querySelector('#xterm') || document.documentElement);
  const read = name => css.getPropertyValue(name).trim();
  return {
    background: read('--terminal-bg'), foreground: read('--terminal-fg'),
    cursor: read('--terminal-cursor'), selectionBackground: read('--terminal-selection'),
    black: read('--terminal-black'), red: read('--terminal-red'),
    green: read('--terminal-green'), yellow: read('--terminal-yellow'),
    blue: read('--terminal-blue'), magenta: read('--terminal-magenta'),
    cyan: read('--terminal-cyan'), white: read('--terminal-white'),
    brightBlack: read('--terminal-bright-black'), brightRed: read('--terminal-bright-red'),
    brightGreen: read('--terminal-bright-green'), brightYellow: read('--terminal-bright-yellow'),
    brightBlue: read('--terminal-bright-blue'), brightMagenta: read('--terminal-bright-magenta'),
    brightCyan: read('--terminal-bright-cyan'), brightWhite: read('--terminal-bright-white'),
  };
}

function configuredTermFont() {
  return getComputedStyle(document.documentElement).getPropertyValue('--terminal-font').trim();
}

function termFont() {
  return resolvedTermFont || configuredTermFont();
}

function termFontSize() {
  const value = parseFloat(getComputedStyle(document.documentElement)
    .getPropertyValue('--terminal-font-size'));
  return Number.isFinite(value) ? value : 14.04;
}

function terminalFontGridRatio(family, size) {
  const context = document.createElement('canvas').getContext('2d');
  if (!context) return 0;
  context.font = `400 ${size}px ${family}`;
  const latin = context.measureText('0').width;
  const cjk = context.measureText('中').width;
  return latin > 0 ? cjk / latin : 0;
}

/** Resolve one font face whose CJK glyph is exactly two Latin cells wide.
 * Ubuntu keeps its original glyph size: the grid reserves two cells for CJK.
 * Other mixed stacks still prefer a locally available exact 1:2 font. */
async function prepareTerminalFont() {
  const configured = configuredTermFont();
  const size = termFontSize();
  const key = `${size}\n${configured}`;
  if (resolvedTermFont && resolvedTermFontKey === key) return resolvedTermFont;
  // 设置项刚切换时先停止返回旧字体；异步探测期间至少立即使用新选择。
  if (resolvedTermFontKey !== key) {
    resolvedTermFont = '';
    resolvedTermFontKey = '';
  }
  const epoch = ++termFontResolveEpoch;
  let resolved = configured;
  try {
    await document.fonts?.load(`${size}px ${configured}`, TERM_FONT_SAMPLE);
    const configuredRatio = terminalFontGridRatio(configured, size);
    const keepUbuntuGlyphs = configured.includes('"SessionDock Ubuntu Sans Mono"');
    if (!keepUbuntuGlyphs && Math.abs(configuredRatio - 2) > .025) {
      const grid = '"SessionDock CJK Mono Grid"';
      const faces = await document.fonts?.load(`${size}px ${grid}`, TERM_FONT_SAMPLE);
      const ratio = faces?.length ? terminalFontGridRatio(grid, size) : 0;
      if (Math.abs(ratio - 2) <= .025) resolved = `${grid}, ${configured}`;
    }
  } catch { /* 本机没有 Noto/Sarasa 时保留原字体回退 */ }
  if (epoch === termFontResolveEpoch) {
    resolvedTermFont = resolved;
    resolvedTermFontKey = key;
  }
  return resolved;
}

async function refreshTerminalPreferences(redraw = false) {
  terminalFontReady = prepareTerminalFont();
  try { await terminalFontReady; } catch {}
  const views = T.views ? T.views.values() : (T.term ? [{ term: T.term }] : []);
  const liveNames = new Set([...(T.list || []), ...(T.pending || [])]
    .map(item => item.name));
  const redrawNames = [];
  for (const view of views) {
    view.term.options.fontFamily = termFont();
    view.term.options.theme = termTheme();
    // 已退出的临时会话可能在下一次列表轮询前仍留有一个终端视图。
    // 配色切换只重连目前确实存在的 tmux，不能拿陈旧视图去 claim 404。
    const currentConnected = T.name === view.name && view.ws?.readyState === WebSocket.OPEN;
    if (redraw && view.name && (liveNames.has(view.name) || currentConnected)) {
      redrawNames.push(view.name);
    }
  }
  for (const name of redrawNames) void attachTerm(name, true);
  setTimeout(() => { fitTerm(); }, 0);
}

// 网格先测量网页字体再排格子，避免按回退字体计算出错误的字符宽度。
let terminalFontReady = prepareTerminalFont();
let termResizeFrame = 0;
addEventListener('resize', () => {
  if (!termResizeFrame) {
    termResizeFrame = requestAnimationFrame(() => {
      termResizeFrame = 0;
      layoutTermPane();
    });
  }
  fitTerm();
});

let termListRequestSeq = 0;
function terminalListUncertain(uid) {
  return !T.listLoaded || !!T.listError
    || (HUB_MODE && !!Nodes.errors.get('term')?.some(error => error.node_id === nodeOf(uid)));
}

function mergeUnavailableTermRows(rows, previous, errors) {
  if (!HUB_MODE) return rows;
  const failed = new Set((errors || []).map(error => error.node_id));
  const retained = (previous || []).filter(row => failed.has(row.node_id || nodeOf(pendingUid(row.name))));
  const names = new Set(retained.map(row => row.name));
  // A partial hub response cannot revoke a newer create receipt or open view.
  // Keep its identity, but mark the observation stale until that node answers.
  return [...rows.filter(row => !names.has(row.name)), ...retained.map(row => ({...row, stale:true}))];
}

let termListBootstrap = null;
let termListBootstrapReady = null, termListBootstrapNode = '';
let termListStarted = false, termListQueued = null;
function loadTermList(force = false, readyNode = '', invalidated = false, observation) {
  if (SessionDockNetwork.paused) return Promise.resolve();
  if (T.listRequest) {
    if (!force && !invalidated) return readyNode && readyNode === termListBootstrapNode
      ? termListBootstrapReady : T.listRequest;
    if (termListQueued) {
      termListQueued.force ||= force;
      if (invalidated) termListQueued.observation = observation;
      return termListQueued.request;
    }
    const queued = {force, observation};
    const follow = () => {
      if (termListQueued === queued) termListQueued = null;
      return loadTermList(queued.force, '', false, queued.observation);
    };
    queued.request = T.listRequest.then(follow, follow);
    termListQueued = queued;
    return queued.request;
  }
  // A linked/reloaded conversation needs its own machine's observation, not
  // the slowest member of the fleet. Complete the inventory afterwards.
  const node = !termListStarted && HUB_MODE
    ? (deepNode() || nodeOf(DEEP_SID || S.sel || store.get('sel', ''))) : '';
  termListStarted = true;
  const first = /^[a-f0-9]{32}$/.test(node) ? node : '';
  const ready = first ? fetchTermList(first, force, observation) : null;
  const request = (ready
    ? ready.then(() => fetchTermList('', force, observation))
    : fetchTermList('', force, observation)).finally(() => {
      if (T.listRequest === request) T.listRequest = null;
      if (termListBootstrap === request) {
        termListBootstrap = termListBootstrapReady = null;
        termListBootstrapNode = '';
      }
    });
  if (first) {
    termListBootstrap = request;
    termListBootstrapReady = ready;
    termListBootstrapNode = first;
  }
  T.listRequest = request;
  return readyNode && readyNode === first ? ready : request;
}
async function fetchTermList(node = '', force = false, observation) {
  const requestSeq = ++termListRequestSeq;
  const openEpoch = termOpenEpoch;
  const fingerprint = () => [
    ...(T.sdkSessions || []).map(row => `sdk\t${row.uid}`),
    ...(T.list || []).map(x =>
      `${x.name}\t${x.cwd}\t${x.uid}\t${x.instance_id}\t${x.current_uid || ''}\t${x.frozen}`),
    ...(T.pending || []).map(x =>
      `pending\t${x.name}\t${x.cwd}\t${x.record_id}\t${x.instance_id}\t${x.state}\t${pendingPhase(x)}`),
  ].join('\n');
  const before = fingerprint();
  let loaded = false;
  let data = null;
  let failure = '';
  let transient = false;   // 网络错误 / 5xx / 429 只影响这一轮，不清空控制台状态
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 12000);
  try {
    const query = PROJECT_VIEW.scope(new URLSearchParams());
    if (node) query.set('nodes', node);
    if (force) query.set('force', '1');
    const result = await SessionDockNetwork.readList(appUrl('api/term/list' + (query.size ? '?' + query : '')),
      {signal:controller.signal, headers:observationHeaders(observation)});
    const {response} = result;
    transient = response.status === 429 || response.status >= 500;
    data = result.data ?? await response.json();
    if (!response.ok || data.error) throw new Error(
      `终端列表请求失败（HTTP ${response.status}）：${data.error || response.statusText}`);
    loaded = true;
    transient = false;
  } catch (error) {
    if (SessionDockNetwork.paused) return;
    failure = error.message || String(error);
    if (error?.name === 'TypeError' || controller.signal.aborted) transient = true;
  } finally { clearTimeout(timer); }
  // 只允许最后发出的请求改状态；否则慢响应会覆盖更新的 tmux 列表。
  if (requestSeq !== termListRequestSeq) return;
  // 请求在终端打开/切换之前发出时，它的“没有该视图”结论已经过期。丢弃
  // 整份结果并立刻重取，不能先销毁刚打开的常驻终端视图再补回来。
  if (openEpoch !== termOpenEpoch) {
    await fetchTermList(node, force);
    return;
  }
  T.listLoaded = true;
  T.listError = loaded ? '' : `无法读取控制台状态：${failure}`;
  if (loaded) {
    T.listLoadedAt = performance.now();
    applyNodeState(data, 'term');
    T.enabled = !!data.enabled;
    T.unavailable_reason = data.unavailable_reason || '';
    T.list = mergeUnavailableTermRows(PROJECT_VIEW.rows(data.sessions || []), T.list, data.errors);
    T.sources = data.sources || {};
    T.sdkSessions = PROJECT_VIEW.rows(data.sdk_sessions || []);
    T.resume_sources = data.resume_sources || {};
    T.cli_chat_sources = data.cli_chat_sources;
    T.codex_sdk = (data.codex_sdk ?? SessionDockCapabilities.config.codex_sdk) === true;
    T.native_sdks = data.native_sdks || SessionDockCapabilities.config.native_sdks || {};
    syncBugReportAvailability();
    T.home = data.home || '';
    const hadSelected = String(S.sel || '').startsWith('tmux:')
      && (T.pending || []).some(row => pendingUid(row.name) === S.sel);
    T.pending = mergeUnavailableTermRows(PROJECT_VIEW.rows(data.pending || []), T.pending, data.errors);
    if (hadSelected && !T.pending.some(row => pendingUid(row.name) === S.sel)
        && !(typeof pendingTmuxSessions === 'function' && pendingTmuxSessions().some(row => row.uid === S.sel)))
      pendingSelectionGone(String(S.sel).slice(5));
    if (typeof recoverServerComposerDrafts === 'function') void recoverServerComposerDrafts();
    if (typeof syncComposerDraftBindings === 'function') syncComposerDraftBindings();
    for (const [uid, ended] of T.ended) {
      const replacement = T.list.find(row => row.uid === uid && row.instance_id !== ended.instanceId);
      if (replacement) {
        T.ended.delete(uid);
        if (ConsoleUI.errors.get(uid) === ended.reason) ConsoleUI.errors.delete(uid);
      }
    }
  } else if (transient) {
    // 瞬时失败：保留上一轮的 enabled/sources/list/pending，“+”与接管按钮不消失；
    // 下一轮轮询自然恢复。只有明确的 4xx 才把状态清空。
  } else {
    T.enabled = false;
    T.list = [];
    T.sources = {};
    T.resume_sources = {};
    T.pending = [];
  }
  // 设置面板开着时，后端清单要跟着刷新，否则显示的是上一轮的状态。
  if (typeof renderMachineSettings === 'function'
      && document.querySelector('#settings-dialog')?.open
      && !document.querySelector('#settings-machines')?.hidden) renderMachineSettings();
  if (loaded) {
    const valid = new Set([...T.list, ...T.pending].map(x => x.name));
    const kept = new Map([...T.openViews].filter(([name, saved]) => {
      if (node && nodeOf(pendingUid(name)) !== node) return true;
      if (!valid.has(name)) return false;
      const row = [...T.list, ...(saved.record_id ? T.pending : [])].find(row => row.name === name);
      return !!row && saved.uid === (row.uid || (row.record_id && pendingUid(row.name)))
        && saved.instance_id === row.instance_id && (!row.record_id || saved.record_id === row.record_id);
    }));
    if (kept.size !== T.openViews.size) {
      T.openViews = kept;
      store.set('termviews', [...kept]);
    }
    for (const name of T.views.keys()) {
      if (node && nodeOf(pendingUid(name)) !== node) continue;
      const current = [...T.list, ...T.pending].find(row => row.name === name);
      const replaced = current
        && T.views.get(name)?.instanceId
        && T.views.get(name).instanceId !== current.instance_id;
      const view = T.views.get(name);
      const keepFinalOutput = (view?.ended || view?.retired)
        && ((T.name === name && !$('#termpane').classList.contains('hidden'))
          || (view?.keepOutput && termBindingServes(view.bindingUid, S.sel)));
      if (replaced || (!valid.has(name) && !keepFinalOutput)) disposeTermView(name);
    }
    // tmux 结束后，对应的消息缓存才重新回到普通 LRU 容量池。
    if (typeof trimCache === 'function') trimCache();
    // Codex 回退会创建新分支 UUID，但原生进程与 tmux pane 都不变。
    // term/list 已经把 pane 映射到当前叶子；若本页还选中旧叶子，
    // 必须连同草稿和终端归属一起跟进，不能继续向已消失的 uid 请求接管。
    await rebindSelectedTermSession();
    const view = currentTermViewObject();
    if (view && !view.finalScreen && (view.ended || view.keepOutput)
        && !$('#termpane')?.classList.contains('hidden'))
      startShellFinalScreen(view, view.bindingUid || T.uid);
  }
  const create = $('#new-session');
  const createEnabled = T.enabled && SessionDockCapabilities.allows('terminal_create')
    || SessionDockCapabilities.config.codex_sdk === true;
  if (create && create.classList.contains('hidden') === createEnabled) {
    create.classList.toggle('hidden', !createEnabled);
    // 新建按钮出现/消失改变顶栏右侧占宽，放不放得下要重新量
    if (typeof layoutHeader === 'function') layoutHeader();
  }
  renderTakeoverBtn();
  if (!SessionContentView.kind && cache.has(viewKey(S.sel, S.agent)) && SdkView.defaultFor(S.sel, S.agent))
    SessionContentView.open('sdk', S.sel, S.agent);
  for (const button of document.querySelectorAll('[data-continue-session]')) {
    button.hidden = !continueSessionEnabled();
  }
  const after = fingerprint();
  if (after !== before && S.sig && typeof renderSide === 'function') {
    const side = $('#side'), top = side?.scrollTop || 0;
    renderChips();
    if (!S.results) showSessionCount(sidebarSessions().length);
    renderSide();
    if (side) side.scrollTop = top;
    paintLive();
  }
  // 刷新页面后仍从持久化 meta 恢复关联轮询；Set 防止重复启动。
  for (const pending of pendingTmuxSessions()) if (!pending.stale) resolveNewSession(pending);
  // Declared launches leave the sidebar once their native record exists;
  // the selected pending page still has to follow that association.
  for (const row of T.pending)
    if (row.declared_sid || row.binding?.state === 'confirmed') resolveNewSession(row);
  restoreTermPane(S.sel, S.agent);
  if (String(S.sel || '').startsWith('tmux:')) refreshPendingStage(String(S.sel).slice(5));
}

function sessionTermMeta(uid) {
  return indexedSessions().byUid.get(uid)
    || (typeof cache !== 'undefined' ? cache.get(viewKey(uid))?.meta : null)
    || null;
}

/** pane 与 view 绑定的是接管/启动时核验的 uid，Codex 回退后不变；
 *  同一进程改写新分支后，分支叶子沿 forked_from_id 追溯到被绑定的祖先仍算同一
 *  控制台。 */
function termBindingServes(boundUid, uid) {
  if (!boundUid || !uid) return false;
  const current = (T.list || []).filter(row => row.uid === boundUid && row.current_uid);
  if (current.length === 1) return followContinuedSession(current[0].current_uid) === uid;
  if (followContinuedSession(boundUid) === uid) return true;
  if (boundUid === uid) return true;
  if (typeof forkAncestors !== 'function') return false;
  const session = sessionTermMeta(uid);
  return !!session && forkAncestors(session).some(({row}) => row?.uid === boundUid);
}

/** 返回会话所在的稳定 tmux pane 以及 pane 当前对应的 uid。
 *
 * 默认只接受 pane 的精确 uid 归属。Codex 回退后，同一个稳定 pane 会改绑到
 * 新叶子；只有负责跟进回退或用户明确切换终端的调用方才允许追随这个替代 uid。
 * pane 行始终写接管时绑定的 uid，叶子由列表的 fork 图推出。
 */
function linkedTermSession(uid, { followReplacement = false } = {}) {
  const panes = [...(T.list || []), ...(T.pending || [])];
  const current = panes.filter(pane => pane.instance_id
    && (pane.current_uid || followContinuedSession(pane.uid) !== pane.uid)
    && followContinuedSession(pane.current_uid || pane.uid) === uid);
  if (current.length === 1) return {name: current[0].name, uid};
  if (current.length > 1) return null;
  const session = sessionTermMeta(uid);
  // Codex rewind can rotate the rollout while keeping the native thread ID.
  // These generations have no forked_from_id; the host's guard UID stays put.
  const sameThread = next => session?.source === 'codex' && session.sid
    && next?.source === session.source && next.sid === session.sid
    && nodeOf(next.uid) === nodeOf(uid);
  const moved = panes.filter(pane => pane.instance_id
    && pane.current_uid && pane.current_uid !== uid
    && (pane.uid === uid || (session?.source === 'codex' && sameThread(sessionTermMeta(pane.current_uid)))));
  // Only the same thread or a proven fork carries a draft; /new is unrelated.
  if (moved.length) {
    const next = moved.length === 1 ? sessionTermMeta(moved[0].current_uid) : null;
    return followReplacement && next && (sameThread(next)
      || (typeof forkAncestors === 'function'
        && forkAncestors(next).some(({row}) => row?.uid === uid)))
      ? {name: moved[0].name, uid: moved[0].current_uid} : null;
  }
  const exactFor = target => panes.filter(pane => pane.instance_id && (pane.uid === target
    || (pane.record_id && pane.launch_id && !pane.stale && pendingUid(pane.name) === target)));
  const leafOf = target => {
    target = followContinuedSession(target);
    // Explicit SDK forks leave the parent's console on its own thread.
    return typeof forkLeafUid === 'function' && sessionTermMeta(target)?.fork_parent_visible !== true
      ? forkLeafUid(target) : target;
  };
  const exact = exactFor(uid);
  if (exact.length === 1) {
    const leaf = leafOf(uid);
    return leaf === uid || followReplacement ? {name: exact[0].name, uid: leaf} : null;
  }
  if (exact.length || typeof forkAncestors !== 'function') return null;
  // 回退分支没有自己的 pane：最近一个仍有 pane 的祖先就是它的控制台，前提是
  // 这条分支正是那个 pane 当前写入的叶子。
  for (const {row} of session ? forkAncestors(session) : []) {
    if (!row) break;
    const inherited = exactFor(row.uid);
    if (!inherited.length) continue;
    if (inherited.length !== 1) return null;
    const leaf = leafOf(row.uid);
    // An independent fork cannot borrow its visible parent's console. Only
    // that console's current leaf may inherit it, even on an explicit click.
    return leaf === uid ? {name: inherited[0].name, uid: leaf} : null;
  }
  return null;
}

/** 某个会话是否已经被接管 (存在对应的 tmux 会话)。 */
function takenOver(uid) {
  return linkedTermSession(uid)?.name || null;
}

/** `conversation_send`: the reliable-send routes act under this page's
 *  own instance lease when the console is open here, so sending from the
 *  composer never conflicts with our own console. Without a lease the server
 *  claims for itself and reports any other page's lease as an ownership
 *  error. Undeclared capabilities send nothing extra. */
function termSendLease(name) {
  if (SessionDockCapabilities.config.conversation_send!==true) return {};
  const lease = T.views.get(name)?.inputLease;
  if (!lease?.token || !lease?.instance_id) return {};
  const out = { page: TERM_PAGE_ID, token: lease.token, instance_id: lease.instance_id };
  if (lease.launch_id) out.launch_id = lease.launch_id;
  return { lease: out };
}

/** The pane's pinned identity for a page that holds no console lease here:
 *  the native `uid`+`instance_id` or the launch triple, exactly what attach
 *  would claim. The server then writes under its ordinary-claimant rule
 *  (refused while any page or server send holds the lease) instead of the
 *  unauthenticated `send-keys`. */
function termRowBinding(name, uid) {
  const pending = String(uid || '').startsWith('tmux:');
  const row = (pending ? (T.pending || []) : (T.list || [])).find(row => row.name === name);
  if (!row?.instance_id) return null;
  if (row.record_id && row.launch_id && !row.stale) {
    return { record_id: row.record_id, launch_id: row.launch_id, instance_id: row.instance_id };
  }
  return row.uid ? { uid: row.uid, instance_id: row.instance_id } : null;
}

/** `terminal_input` capability: raw HTTP text/keys under this page's exact terminal
 *  lease, or with an empty token plus the pane's pinned identity when the
 *  console is not open on this page (the composer's Esc and question cards,
 *  Grok text). Only the legacy HTTP shapes change (named keys, a bracketed
 *  `paste`, and raw text with `enter:false`); a Claude/Codex text submit is
 *  the reliable-send composer (see `termSendLease`), so a bare `text` returns
 *  null. Undeclared capabilities keep the body. */
function termInputBody(name, body) {
  if (!SessionDockCapabilities.allows('terminal_input')) return body;
  const lease = T.views.get(name)?.inputLease;
  const identity = lease || termRowBinding(name, body.uid);
  const out = { name, page: TERM_PAGE_ID, token: lease?.token || '' };
  for (const key of ['uid', 'instance_id', 'record_id', 'launch_id']) {
    if (identity?.[key]) out[key] = identity[key];
  }
  if (Array.isArray(body.keys)) out.keys = body.keys;
  else if (typeof body.paste === 'string') out.paste = body.paste;
  else if (body.enter === false && typeof body.text === 'string') out.data = body.text;
  else return null;
  return out;
}

function adoptLinkedTermSession(fromUid, linked, reason) {
  const toUid = linked?.uid;
  if (!toUid || toUid === fromUid || String(toUid).startsWith('tmux:')) return fromUid;
  browserAuditEvent?.('terminal.session_rebound', {
    name: linked.name, from_uid: fromUid, to_uid: toUid, reason,
  }, { uid: toUid });
  migrateComposerDraft(fromUid, toUid);
  T.uid = toUid;
  return toUid;
}

/** tmux 列表已指向新分支时，原子跟进当前详情与输入状态。 */
async function rebindSelectedTermSession() {
  const fromUid = T.uid;
  if (!fromUid || S.sel !== fromUid || S.agent
      || String(fromUid).startsWith('tmux:')) return false;
  const linked = linkedTermSession(fromUid, { followReplacement: true });
  if (!linked?.uid || linked.uid === fromUid) return false;
  const toUid = adoptLinkedTermSession(fromUid, linked, 'term-list');
  await openSession(toUid);
  return true;
}

/** 顶栏切换前先跟进 pane 的当前分支，然后再执行原本的对话/终端切换。 */
async function toggleLinkedTermSession(uid, terminalOnly = false) {
  const linked = linkedTermSession(uid, { followReplacement: true });
  if (!linked) return false;
  const toUid = adoptLinkedTermSession(uid, linked, 'user-toggle');
  if (toUid !== uid && S.sel === uid && !S.agent) {
    await openSession(toUid);
    // 读取新分支期间用户可能已经切到别处，不再抢回终端。
    if (S.sel !== toUid || S.agent) return true;
  } else {
    T.uid = toUid;
  }
  if (terminalOnly) await openTermPane(linked.name, true, 'full');
  else await toggleTermPane(linked.name);
  return true;
}

// ---------------------------------------------------------------- 接管
async function takeover(uid, btn, keepConversation = false, confirmed = false) {
  const setBtn = (t, dis) => {
    if (btn) { btn.title = btn.ariaLabel = t; btn.setAttribute('aria-busy', String(dis)); }
  };
  setBtn('接管中…', true);
  try {
    // Takeover is an idempotent, server-resolved `resume` receipt; the
    // request ID keeps a retried click from starting a second CLI.
    const request_id = requestId();
    let d = await post('api/term/takeover', { uid, cols: 120, rows: termRows(), request_id, ...(confirmed ? {force:true} : {}) });
    if (d.needs_confirm) {
      const n = (d.pids || []).length;
      const ok = await appConfirm(
        `这个会话正在外部 CLI 中运行（${n} 个进程），无法直接接入。\n\n`
        + `接管会先停止外部运行，再由 SessionDock 以 CLI 模式重新启动此会话。\n`
        + `未保存的输入会丢失，已完成的对话不受影响。\n\n继续吗？`);
      if (!ok) return;
      setBtn('结束旧实例…', true);
      d = await post('api/term/takeover', { uid, force: true, cols: 120, rows: termRows() });
    }
    if (d.error) {
      ConsoleUI.errors.set(uid, d.error);
      return appAlert('打开控制台失败：' + d.error);
    }
    if (S.sel !== uid || S.agent) return;
    // Starting from the session menu bypasses the terminal button's view
    // switch. Select the terminal before discovery can restore the SDK pane.
    if (!keepConversation) {
      SdkView.selectMode(uid, null, 'terminal');
      SessionContentView.close();
    }
    await loadTermList();
    // The receipt is ready, but the fresh instance reaches the console
    // list only once its guarded observation matches the session row; wait
    // for that (bounded) instead of attaching against a stale list.
    for (let attempt = 0; attempt < 12
         && !(T.list || []).some(row => row.name === d.name && row.instance_id === d.instance_id); attempt++) {
      await new Promise(resolve => setTimeout(resolve, 500));
      await loadTermList();
    }
    if (S.sel !== uid || S.agent) return;
    T.uid = uid;
    S.live.add(uid);
    S.liveTmux.add(uid);
    paintLive();
    ConsoleUI.errors.delete(uid);
    if (!keepConversation) await openTermPane(d.name);
  } finally {
    setBtn('接管会话', false);
    renderTakeoverBtn();
    renderComposer();
  }
}

async function post(url, body, {timeoutMs = 0, includeStatus = false} = {}) {
  const traceId = String(body?.request_id || requestId());
  const payload = { ...body, _build: BUILD_ID, _trace_id: traceId,
    _page_id: TERM_PAGE_ID };
  browserAuditEvent?.('http.request.started', {url, method: 'POST'}, {
    uid: body?.uid || '', traceId, requestId: body?.request_id || '',
  });
  const started = performance.now();
  let phase = 'headers', headersMs = null, status = null;
  const controller = timeoutMs ? new AbortController() : null;
  const deadline = controller ? browserRequestDeadline(() => controller.abort(), timeoutMs) : null;
  deadline?.restart();
  const timing = url === 'api/session/conversation' ? {} : null;
  try {
    const r = await browserTimedFetch(url, {
      method: 'POST', headers: {
        'Content-Type': 'application/json', 'X-SessionDock-Trace': traceId,
        'X-SessionDock-Page': TERM_PAGE_ID, 'X-SessionDock-Build': BUILD_ID,
      },
      body: JSON.stringify(payload),
      ...(controller ? {signal: controller.signal} : {}),
    }, timing);
    headersMs = Math.round((performance.now() - started) * 1000) / 1000;
    status = r.status;
    phase = 'body';
    browserAuditEvent?.('http.response.headers', {url, status, headers_ms: headersMs},
      {uid: body?.uid || '', traceId, requestId: body?.request_id || ''});
    const text = await r.text();
    const bodyMs = Math.round((performance.now() - started - headersMs) * 1000) / 1000;
    phase = 'parse';
    let data;
    try {
      data = JSON.parse(text);
    } catch {
      throw new Error(r.status >= 500
        ? `SessionDock 请求失败（HTTP ${r.status}），请稍后重试`
        : 'SessionDock 返回了无法解析的响应，请重新加载');
    }
    browserAuditEvent?.('http.response.received', {
      url, status: r.status, ok: r.ok, headers_ms: headersMs,
      body_ms: bodyMs,
      duration_ms: Math.round((performance.now() - started) * 1000) / 1000,
    }, {uid: body?.uid || '', traceId, requestId: body?.request_id || '',
      severity: r.ok ? 'info' : 'warning'});
    if (data?.reload) markStaleBuild(data.build);
    return includeStatus ? {data, status} : data;
  } catch (error) {
    if (controller?.signal.aborted) {
      error = new Error('请求超时，服务端可能已执行；请重新核对状态。');
      error.name = 'TimeoutError';
    }
    browserAuditEvent?.('http.request.failed', {
      url, error: String(error?.stack || error), phase, status, headers_ms: headersMs,
      timeout_ms: timeoutMs, online: navigator.onLine, visibility: document.visibilityState,
      duration_ms: Math.round((performance.now() - started) * 1000) / 1000,
    }, {uid: body?.uid || '', traceId, requestId: body?.request_id || '',
      severity: 'error'});
    if (timing) {
      auditBrowserTransportFailure('draft_save', phase, error, timing, deadline,
        {uid: body?.uid || '', traceId, requestId: body?.request_id || ''});
    }
    if (includeStatus) return {data:{error:error.message}, status};
    throw error;
  } finally {
    deadline?.clear();
  }
}

function bindDialogBackdropClose(dialog) {
  let pressed = false;
  const hit = event => {
    const rect = dialog.getBoundingClientRect();
    return event.target === dialog && (event.clientX < rect.left || event.clientX >= rect.right
      || event.clientY < rect.top || event.clientY >= rect.bottom);
  };
  dialog.addEventListener('pointerdown', event => { pressed = event.button === 0 && hit(event); });
  dialog.addEventListener('pointercancel', () => { pressed = false; });
  dialog.addEventListener('close', () => { pressed = false; });
  dialog.addEventListener('click', event => {
    // A selection dragged from the form to the backdrop also targets the dialog.
    // Dismiss only when the gesture both starts and ends on the actual backdrop.
    const dismiss = pressed && hit(event);
    pressed = false;
    if (dismiss) dialog.close();
  });
}

function bindTermAttachPicker({button, menu, fileInput, outsideRoot, pickerSelector, pasteTarget, dropZone, addFiles, beforeOpen, onToggle, onClose, onAction, signal}) {
  const listenerOpts = signal ? {signal} : undefined;
  const close = () => {
    menu.classList.add('hidden'); onClose?.();
    button.classList.remove('on'); button.setAttribute('aria-expanded', 'false');
  };
  button.onclick = event => {
    event.stopPropagation(); beforeOpen?.();
    const open = !menu.classList.toggle('hidden');
    button.classList.toggle('on', open); button.setAttribute('aria-expanded', String(open));
    onToggle?.(open);
  };
  menu.onclick = event => {
    const item = event.target.closest('button[data-attach]');
    if (!item) return;
    close();
    if (!onAction?.(item.dataset.attach)) chooseAttachmentFiles(item.dataset.attach, fileInput, addFiles);
  };
  fileInput.onchange = event => { addFiles([...event.target.files]); event.target.value = ''; };
  outsideRoot.addEventListener('click', event => { if (!event.target.closest(pickerSelector)) close(); }, listenerOpts);
  pasteTarget.addEventListener('paste', event => pasteAttachmentFiles(event, addFiles), listenerOpts);
  bindFileDrop(dropZone, addFiles);
  return close;
}

function bindFileDrop(zone, addFiles) {
  zone.addEventListener('dragenter', e => {
    if (e.dataTransfer?.types?.includes('Files')) zone.classList.add('dragover');
  });
  zone.addEventListener('dragover', e => {
    if (!e.dataTransfer?.types?.includes('Files')) return;
    e.preventDefault();
    e.dataTransfer.dropEffect = 'copy';
  });
  zone.addEventListener('dragleave', e => {
    if (!zone.contains(e.relatedTarget)) zone.classList.remove('dragover');
  });
  zone.addEventListener('drop', e => {
    zone.classList.remove('dragover');
    const files = [...(e.dataTransfer?.files || [])];
    if (!files.length) return;
    e.preventDefault();
    addFiles(files);
  });
}

const termRows = () => Math.max(10, Math.floor(T.height / (termFontSize() * 1.31)));

/** 详情页头部那个按钮的文案随状态变。 */
function renderTakeoverBtn() {
  if (typeof refreshSessionRunControls === 'function') refreshSessionRunControls();
  const b = $('#a-term');
  if (!b) return;
  SessionContentView.sync();
  paintConsoleAvailability(b, S.sel, S.agent);
  renderComposer();
  renderTermOutputNotice(currentTermViewObject());
  if (typeof auditConsoleButton === 'function') auditConsoleButton('takeover-btn');
}

/** 终端面板每次开合/换模式都记一笔 terminal.pane：谁触发的、之前之后什么状态。 */
function auditTermPane(action, extra = {}) {
  if (typeof browserAuditEvent !== 'function') return;
  const pane = $('#termpane');
  browserAuditEvent('terminal.pane', {
    action, name: T.name, uid: T.uid, mode: T.mode, mobile: MOBILE.matches,
    visible: !!pane && !pane.classList.contains('hidden'),
    views: [...T.views.keys()], open_views: [...T.openViews.keys()], ...extra,
  }, {uid: T.uid || S.sel || ''});
}

// ---------------------------------------------------------------- 终端面板
function currentTermViewObject() {
  return T.name ? T.views.get(T.name) || null : null;
}

function syncTermAliases(view = null) {
  T.term = view?.term || null;
  T.ws = view?.ws || null;
}

let termOpenEpoch = 0;

function activateTermView(view) {
  for (const cached of T.views.values()) cached.host.hidden = cached !== view;
  view.host.hidden = false;
  T.name = view.name;
  syncTermAliases(view);
  setScrollPos(view.scrollPos);
  renderFinalScreenMode(view);
  renderTermOutputNotice(view);
}

/** 只有显式打开终端的动作才能请求焦点；异步连接期间若用户已经点到别处，
 *  请求自动作废。这样 tmux 列表/会话正文的后台刷新不会打断搜索或编辑。 */
function requestTermFocus(view, source = document.activeElement) {
  view.focusRequest = source || document.body;
}

function focusTermIfRequested(view) {
  const source = view?.focusRequest;
  if (!source) return false;
  view.focusRequest = null;
  const active = document.activeElement;
  const inside = active && view.host.contains(active);
  const neutral = !active || active === document.body || active === document.documentElement;
  const editing = !inside && active?.matches?.(
    'input, textarea, select, [contenteditable="true"], [contenteditable="plaintext-only"]');
  if (editing || (!inside && !neutral && active !== source)) return false;
  view.term.focus();
  return true;
}

function legacyCopyText(text, term) {
  const input = document.createElement('textarea');
  input.value = text;
  input.setAttribute('readonly', '');
  Object.assign(input.style, {
    position: 'fixed', left: '-10000px', top: '0', opacity: '0',
  });
  document.body.appendChild(input);
  input.select();
  let copied = false;
  try { copied = document.execCommand('copy'); } finally {
    input.remove();
    term.focus();
  }
  return copied;
}

function copyTermSelection(term) {
  const text = term.getSelection();
  if (!text) return false;
  try {
    const copying = navigator.clipboard?.writeText(text);
    if (copying) copying.catch(() => legacyCopyText(text, term));
    else legacyCopyText(text, term);
  } catch {
    legacyCopyText(text, term);
  }
  return true;
}

function decodeOsc52Clipboard(payload) {
  const separator = payload.indexOf(';');
  if (separator < 0) return null;
  const selection = payload.slice(0, separator);
  const encoded = payload.slice(separator + 1);
  // Reading the workstation clipboard back into a remote process would leak
  // local data. OSC 52 set/clear is supported; the `?` query is intentionally
  // consumed without a reply.
  if (encoded === '?') return {selection, query: true};
  if (!/^[A-Za-z0-9+/]*={0,2}$/.test(encoded) || encoded.length % 4 === 1) return null;
  try {
    const binary = atob(encoded);
    const bytes = Uint8Array.from(binary, char => char.charCodeAt(0));
    return {selection, text: new TextDecoder().decode(bytes), bytes: bytes.length};
  } catch {
    return null;
  }
}

function handleOsc52Clipboard(view, payload) {
  const decoded = decodeOsc52Clipboard(payload);
  const audit = (status, method = '') => browserAuditEvent('terminal.clipboard', {
    name: view.name, operation: decoded?.query ? 'query' : 'write', status, method,
    selection: String(decoded?.selection || '').slice(0, 16), bytes: decoded?.bytes || 0,
  }, {uid: T.uid || '', connectionId: view.auditConnectionId || '',
    severity: status === 'failed' || status === 'malformed' ? 'warning' : 'info'});
  if (!decoded) {
    audit('malformed');
    return true;
  }
  if (decoded.query) {
    audit('ignored');
    return true;
  }
  const fallback = () => {
    if (legacyCopyText(decoded.text, view.term)) audit('copied', 'execCommand');
    else audit('failed');
  };
  try {
    const writing = navigator.clipboard?.writeText(decoded.text);
    if (writing) Promise.resolve(writing).then(
      () => audit('copied', 'clipboard'), fallback,
    );
    else fallback();
  } catch {
    fallback();
  }
  return true;
}

function rememberTermSelection(view) {
  const position = view.term.getSelectionPosition();
  if (!position || !view.term.getSelection()) return;
  view.selectionSnapshot = {
    start: { ...position.start }, end: { ...position.end },
  };
}

function restoreTermSelection(view) {
  if (!view.selectionLocked || !view.selectionSnapshot || view.term.hasSelection()
      || view.restoringSelection) return;
  view.restoringSelection = true;
  queueMicrotask(() => {
    try {
      if (!view.selectionLocked || view.term.hasSelection()) return;
      const { start, end } = view.selectionSnapshot;
      const length = (end.y - start.y) * view.term.cols - start.x + end.x;
      if (length > 0) view.term.select(start.x, start.y, length);
    } catch {
      // scrollback 已被裁掉时旧坐标可能失效，此时正常放弃锁定。
      view.selectionLocked = false;
      view.selectionSnapshot = null;
    } finally {
      view.restoringSelection = false;
    }
  });
}

function ensureTerm(name) {
  let view = T.views.get(name);
  if (view) return view;
  const host = el('div', 'xterm-view');
  host.hidden = true;
  $('#xterm').appendChild(host);
  const term = new GridTerm({
    fontFamily: termFont(), fontSize: termFontSize(), theme: termTheme(),
    cursorBlink: true, scrollback: 100000,
    onDiagnostic: (event, data) => {
      if (!view?.auditConnectionId) return;
      browserAuditEvent?.(`terminal.${event}`, {
        name, ...data, visible: termPaneRenderable(view),
        visibility: document.visibilityState,
        elapsed_ms: Math.round(performance.now() - view.auditConnectStarted),
      }, {uid: view.bindingUid || T.uid || '', connectionId: view.auditConnectionId});
    },
  });
  // 按 #xterm 容器尺寸提议行列。
  const fit = {proposeDimensions: () => {
    const box = $('#xterm'), css = getComputedStyle(box);
    return term.proposeDimensions(box.clientWidth - parseFloat(css.paddingLeft) - parseFloat(css.paddingRight),
      box.clientHeight - parseFloat(css.paddingTop) - parseFloat(css.paddingBottom));
  }};
  view = {
    name, host, term, fit, ws: null, connectTimer: null, reconnectTimer: null,
    reconnectDelay: 500, scrollPos: 0,
    fitFrame: null,
    lastResizeKey: '', lastResizeWs: null,
    activationEpoch: 0,
    attachPromise: null, revoked: false,
    focusRequest: null, resumeFocus: false,
    selectionLocked: false, selectionSnapshot: null, restoringSelection: false,
    codexSideThread: false, sideThreadScanQueued: false,
    _viewportOffsetPx: null,
  };
  T.views.set(name, view);
  term.open(host);
  installTermMenu(view);
  term.onScroll(() => {
    positionTermViewport(view);
    void loadOlderTermHistory(view);
  });
  // Edge 在任何聚焦的可编辑元素插入点旁挂一个 Copilot“撰写”浮动按钮（一个蓝点），
  // 它会贴着终端隐藏的 IME textarea 跟随光标。Edge 124+ 认这个属性，
  // 同时关掉文本预测；其它浏览器忽略。
  term.textarea?.setAttribute('writingsuggestions', 'false');
  // Files pasted into the console are captured before the renderer's own
  // paste handler; text keeps the renderer's bracketed-paste path.
  host.addEventListener('paste', e => consolePasteFiles(view, name, e), true);
  // Claude Code uses OSC 52 after mouse selection. The host model decodes it
  // to text; the page applies its own clipboard policy before Ctrl+V pastes it.
  term.onClipboard(text => {
    const bytes = new TextEncoder().encode(text);
    let binary = '';
    for (let i = 0; i < bytes.length; i += 0x8000) {
      binary += String.fromCharCode.apply(null, bytes.subarray(i, i + 0x8000));
    }
    handleOsc52Clipboard(view, 'c;' + btoa(binary));
  });
  host.addEventListener('mousedown', e => {
    if (e.button !== 0) return;
    if (e.shiftKey || term.modes.mouseTrackingMode === 'none') {
      // Complete the local selection before copying, including releases
      // outside the terminal. Remote CLI mouse gestures never enter here.
      window.addEventListener('mouseup', () => {
        view.selectionLocked = false;
        view.selectionSnapshot = null;
        copyTermSelection(term);
        term.clearSelection();
      }, {once: true});
    }
    view.selectionLocked = e.shiftKey;
    if (e.shiftKey) view.selectionSnapshot = null;
  }, true);
  term.onSelectionChange(() => {
    if (term.hasSelection()) rememberTermSelection(view);
    else restoreTermSelection(view);       // Claude 重绘清选区时，恢复刚才的框选
  });
  term.attachCustomKeyEventHandler(e => {
    if (e.code === 'ControlRight') {
      if (e.type === 'keydown' && !e.repeat) setTermCtrl(true);
      return false;                        // 右 Ctrl 只锁定下一键，不交给终端
    }
    const paste = (e.ctrlKey || e.metaKey) && !e.altKey && e.key.toLowerCase() === 'v';
    if (paste) {
      if (e.type === 'keydown') {
        view.selectionLocked = false;
        view.selectionSnapshot = null;
      }
      return false;                       // 交给浏览器派发 paste，终端再做 bracketed paste
    }
    if (e.type === 'keydown' && !['Control', 'Shift', 'Alt', 'Meta'].includes(e.key)) {
      view.selectionLocked = false;
      view.selectionSnapshot = null;
    }
    return true;
  });
  term.onData(d => {
    if (T.name !== name || view.finalScreen) return;   // 最终画面只读
    d = applyTermAlt(applyTermCtrl(d));
    if (!d) return;
    if (view.ws?.readyState !== 1) return;
    browserAuditEvent('terminal.input', {name, bytes: new TextEncoder().encode(d).length,
      transport: (view.scrollPos || _wheelRequests.size || _resumeInput) ? 'http' : 'websocket'},
      {uid: T.uid || '', connectionId: view.auditConnectionId || ''});
    if (view.scrollPos || _wheelRequests.size || _resumeInput) {
      // 等所有已经发出的滚轮请求落地，再由一个服务端请求原子执行
      // 「退出 copy-mode → 写入字符」。直接向 attach 发 q 不可靠，而把
      // cancel 和字符分走 HTTP/WS 两条通道又会乱序。
      abortWheel();
      setScrollPos(0);
      const before = _resumeInput || Promise.allSettled([..._wheelRequests]);
      const body = termInputBody(name, { name, text: d, enter: false });
      const job = before.then(() => post('api/term/send', body));
      _resumeInput = job;
      job.then(
        () => { if (_resumeInput === job) _resumeInput = null; },
        () => { if (_resumeInput === job) _resumeInput = null; },
      );
      return;
    }
    sendTermFrame(view.ws, new TextEncoder().encode(d), 'input');
    if (/[\r\n]/.test(d)) notePendingInput(name);
  });
  // ptyhost 没有服务端 copy-mode；滚轮交给网格的历史或应用鼠标处理。
  // 改造前遗留在默认 tmux server 的会话仍走旧兼容路径。
  term.attachCustomWheelEventHandler(e => {
    if (T.name !== name) return true;
    // 最终画面和已退出的画面没有宿主 copy-mode；滚轮留给网格的历史。
    if (view.finalScreen || view.ended || view.revoked) return true;
    const server = T.list?.find(x => x.name === name)?.server;
    if (server === 'ptyhost' || server === 'sessiondock') return true;
    wheelBy(e.deltaY);
    return false;
  });
  return view;
}

// reset 快照只带最近 2000 行历史；宿主（--history）留着更多。滚到离本地最旧
// 一行 40 行以内时，在本页租约下按 500 行一页往前取，插到最前面且画面不跳。
// 只在活的连接上取：最终画面、已结束、被接管或连接/租约已换时都不发请求。
const TERM_HISTORY_PAGE_ROWS = 500;
const TERM_HISTORY_MARGIN = 40;

function termHistoryLive(view, ws, lease) {
  return T.views.get(view.name) === view && view.ws === ws && ws?.readyState === 1
    && view.inputLease === lease && !!lease?.token
    && !view.finalScreen && !view.ended && !view.revoked && !view.retired
    && !SessionDockNetwork.paused;
}

function termHistoryParams(view, lease, req) {
  const params = new URLSearchParams({
    name: view.name, page: TERM_PAGE_ID, token: lease.token,
    from: String(req.from), to: String(req.to),
  });
  for (const key of ['uid', 'instance_id', 'record_id', 'launch_id']) {
    if (lease[key]) params.set(key, lease[key]);
  }
  return params;
}

// 宿主 resize 时会在历史和屏幕之间搬行（变矮推进历史、变高拉回、宽度变化整体
// 重排），这些行不在 diff.scrolled 里。宿主的 reset:false 快照之后取一次它历史
// 末尾的几百行，与本地末尾对齐并替换（GridModel.acceptHistoryTail）。
async function syncTermHistoryTail(view) {
  if (!view || view.historyTailLoading) return;
  const ws = view.ws, lease = view.inputLease, term = view.term;
  if (typeof term?.historyTailRequest !== 'function') return;
  if (!termHistoryLive(view, ws, lease)) {
    // 最终画面和已结束的连接不取宿主历史；本地按 history_total 的补齐已经做过。
    term.dropHistoryTail();
    return;
  }
  const req = term.historyTailRequest();
  if (!req) return;
  view.historyTailLoading = true;
  try {
    let response, data;
    try {
      response = await fetch(appUrl('api/term/grid/history?' + termHistoryParams(view, lease, req)),
        {cache: 'no-store'});
      data = await response.json().catch(() => null);
    } catch {
      response = null;
    }
    if (!termHistoryLive(view, ws, lease) || view.term !== term) return;
    if (!response?.ok || !data) {
      // 失败不重试：本地已按 history_total 补齐高度变化，下次 resize 再对齐。
      if (term.model?.tailSync && req.epoch === term.model.tailEpoch) term.dropHistoryTail();
      browserAuditEvent?.('terminal.history_tail_failed', {
        name: view.name, status: response?.status || 0, error: data?.error || '',
      }, {uid: view.bindingUid || T.uid || '', connectionId: view.auditConnectionId || '',
        severity: 'info'});
      return;
    }
    term.applyHistoryTail(req, data);
  } finally {
    view.historyTailLoading = false;
    // 等待期间又有一次 resize：按最新的快照再对齐一次。
    if (view.term === term && term.model?.tailSync) setTimeout(() => void syncTermHistoryTail(view), 0);
  }
}

async function loadOlderTermHistory(view) {
  if (!view || view.historyLoading) return;
  const ws = view.ws, lease = view.inputLease, term = view.term;
  if (!termHistoryLive(view, ws, lease) || typeof term.historyPageRequest !== 'function') return;
  if (term.buffer.active.viewportY > TERM_HISTORY_MARGIN) return;
  view.historyLoading = true;
  let applied = false;
  try {
    // retry：宿主行号估计刚被校正（丢行、重排），按新范围再取，最多几次。
    for (let attempt = 0; attempt < 4; attempt++) {
      const req = term.historyPageRequest(TERM_HISTORY_PAGE_ROWS);
      if (!req) return;
      const params = termHistoryParams(view, lease, req);
      let response, data;
      try {
        response = await fetch(appUrl('api/term/grid/history?' + params), {cache: 'no-store'});
        data = await response.json().catch(() => null);
      } catch {
        response = null;
      }
      if (!termHistoryLive(view, ws, lease) || view.term !== term) return;
      if (!response?.ok || !data) {
        // 租约过期（409）、宿主不可用或网络失败：本次连接不再分页，也不打扰
        // 用户；重连得到新的快照后重新开始。
        term.stopHistoryPaging();
        browserAuditEvent?.('terminal.history_page_failed', {
          name: view.name, status: response?.status || 0, error: data?.error || '',
        }, {uid: view.bindingUid || T.uid || '', connectionId: view.auditConnectionId || '',
          severity: 'info'});
        return;
      }
      const status = term.applyHistoryPage(req, data);
      if (status === 'applied') applied = true;
      if (status !== 'retry') return;
    }
  } finally {
    view.historyLoading = false;
    // 一页没能把视口推离顶端（剩余很少或刚好在边上）时，接着判断下一页。
    if (applied && view.term === term) setTimeout(() => void loadOlderTermHistory(view), 0);
  }
}

// 网格视图收到的是宿主模型产生的 JSON 行，没有转义序列，也不需要攒同步帧。
function writeTermOutput(view, chunk) {
  if (!chunk) return;
  writeParsedTermOutput(view, chunk);
  if (view.term?.model?.tailSync && !view.historyTailLoading) void syncTermHistoryTail(view);
}

/** Codex 的 side thread 目前可能只存在于正在运行的 TUI，绑定 main thread 的
 * 原生记录不会随它增长。只检查宿主已解析的实时屏幕底部，不能从原始包或
 * scrollback 搜索：重绘包会带旧内容，用户向上滚动也不代表 CLI 已切线程。 */
function terminalViewportHasCodexSideThread(term) {
  const buffer = term?.buffer?.active;
  const rows = Math.max(0, Number(term?.rows) || 0);
  if (!buffer || !rows) return false;
  const end = Math.min(Number(buffer.length) || 0, (Number(buffer.baseY) || 0) + rows);
  const start = Math.max(0, end - Math.min(rows, 12));
  let text = '';
  for (let row = start; row < end; row++) {
    text += `${buffer.getLine(row)?.translateToString(true) || ''}\n`;
  }
  return text.includes('Side from main thread');
}

function codexSideThreadVisible(uid = S.sel) {
  return [...T.views.values()].some(view => termBindingServes(view.bindingUid, uid)
    && view.codexSideThread && !view.ended && !view.retired);
}

function setCodexSideThreadState(view, active) {
  active = !!active;
  if (view.codexSideThread === active) return;
  view.codexSideThread = active;
  const uid = S.sel || '';
  if (uid && termBindingServes(view.bindingUid, uid) && !S.agent
      && typeof renderConversationTail === 'function') {
    renderConversationTail(cache.get(viewKey(uid))?.activity || null, uid);
  }
}

function scheduleCodexSideThreadScan(view) {
  if (view.bindingUid && !String(view.bindingUid).startsWith('codex:')) {
    if (view.codexSideThread) setCodexSideThreadState(view, false);
    return;
  }
  if (view.sideThreadScanQueued) return;
  view.sideThreadScanQueued = true;
  queueMicrotask(() => {
    view.sideThreadScanQueued = false;
    if (!T.views.has(view.name)) return;
    if (view.bindingUid && !String(view.bindingUid).startsWith('codex:')) {
      if (view.codexSideThread) setCodexSideThreadState(view, false);
      return;
    }
    setCodexSideThreadState(view, terminalViewportHasCodexSideThread(view.term));
  });
}

function writeParsedTermOutput(view, chunk) {
  noteComposerTermOutput(view);
  view.term.write(chunk, () => {
    if (view.outputLayoutFrame) return;
    view.outputLayoutFrame = requestAnimationFrame(() => {
      view.outputLayoutFrame = null;
      if (T.views.get(view.name) !== view) return;
      scheduleCodexSideThreadScan(view);
      positionTermViewport(view);
    });
  });
}

// Keep the PTY size stable under a soft keyboard, but do not bottom-align its
// blank tail. Short menus fit from the top; tall screens follow their content
// and cursor. Use parsed cells, not CLI-specific text rules.
function positionTermViewport(view) {
  if (!view) return;
  const keyboardOpen = !view.finalScreen && typeof visualKeyboardOpen === 'function' && visualKeyboardOpen();
  if (!keyboardOpen && view._viewportOffsetPx === 0) return;
  if (!termPaneRenderable(view)) return;
  const host = view.host, term = view.term, buffer = term.buffer?.active;
  let offset = 0;
  if (keyboardOpen && buffer) {
    const screen = host.querySelector('canvas');
    const zoom = parseFloat(getComputedStyle(document.documentElement).zoom) || 1;
    const height = (screen?.getBoundingClientRect().height || 0) / zoom;
    const cellHeight = height / term.rows;
    const top = buffer.viewportY;
    const cursor = buffer.baseY + buffer.cursorY - top;
    let last = -1;
    for (let row = term.rows - 1; row >= 0; row--) {
      if (buffer.getLine(top + row)?.translateToString(true).trim()) { last = row; break; }
    }
    const cursorInView = cursor >= 0 && cursor < term.rows;
    if (cursorInView) last = Math.max(last, cursor);
    offset = Math.max(0, (last + 1) * cellHeight - host.clientHeight);
    // A status footer must not push an editor/menu cursor above the pane.
    if (cursorInView) offset = Math.min(offset, cursor * cellHeight);
    offset = Math.min(offset, Math.max(0, height - host.clientHeight));
  }
  const applied = offset ? -offset : 0;
  if (view._viewportOffsetPx !== applied) {
    view._viewportOffsetPx = applied;
    host.style.setProperty('--terminal-viewport-offset', `${applied}px`);
  }
}

function termPaneRenderable(view = currentTermViewObject()) {
  if (!view || view !== currentTermViewObject()) return false;
  const pane = $('#termpane');
  if (pane.classList.contains('hidden')) return false;
  if (!MOBILE.matches && T.mode === 'collapsed' && !(typeof sessionTerminalFirst === 'function' && sessionTerminalFirst()))
    return false;
  if (pane.classList.contains('term-collapsed')) return false;
  // 手机从桌面布局切回会话列表时，#right 会由祖先的 display:none 隐藏，
  // 但 #termpane 本身没有 hidden 类。这种容器量出的是无意义的最小行列；
  // 先确认当前 host 真正参与布局，不能让这组伪尺寸污染 PTY。
  const host = view.host;
  if (!host || host.hidden || !host.isConnected) return false;
  const rect = host.getBoundingClientRect();
  return rect.width > 0 && rect.height > 0;
}

function repaintTermView(view) {
  try { view.term.refresh(0, Math.max(0, view.term.rows - 1)); } catch { /* disposed */ }
}

function performTermFit(view, forceSync = false) {
  if (!termPaneRenderable(view)) return;
  positionTermViewport(view);
  // 最终画面按宿主退出时的尺寸呈现，不随面板大小重排；面板较窄时缩小字号。
  if (view.finalScreen) {
    const size = view.finalScreenSize;
    if (size && (view.term.cols !== size.cols || view.term.rows !== size.rows)) view.term.resize(size.cols, size.rows);
    if (size) {
      const box = $('#xterm'), css = getComputedStyle(box);
      const width = box.clientWidth - parseFloat(css.paddingLeft) - parseFloat(css.paddingRight);
      view.term.options.fontSize = termFontSize();
      const recordedWidth = view.term.renderer.cellWidth * size.cols;
      if (recordedWidth > width && width > 0) {
        view.term.options.fontSize = termFontSize() * width / recordedWidth;
        // Grid cells round to device pixels, which can round the width up.
        while (view.term.renderer.cellWidth * size.cols > width && view.term.options.fontSize > 1)
          view.term.options.fontSize = Math.max(1, view.term.options.fontSize - .25);
      }
      view.term.renderer.fit(size.cols * view.term.renderer.cellWidth,
        size.rows * view.term.renderer.cellHeight);
      repaintTermView(view);
    }
    if (forceSync) repaintTermView(view);
    return;
  }
  // 软键盘会把量到的行数砍掉一截。把这个尺寸发给 PTY 会让 CLI
  // 重排并丢掉编辑区，会话模式 CHECK/SEND 随即 409 cli_not_ready。网页已经
  // 按 visual viewport 让位，这里按键盘收起时的布局取行列，只把画面钉在提示符；
  // 键盘开着时的界面缩放仍是真实布局变化，行列照常跟随。
  const keyboard = typeof visualKeyboardOpen === 'function' && visualKeyboardOpen();
  let dimensions;
  try {
    dimensions = keyboard ? measureKeyboardClosedLayout(() => view.fit.proposeDimensions())
      : view.fit.proposeDimensions();
  } catch { return; }
  if (keyboard) {
    try { view.term.scrollToBottom(); } catch { /* disposed */ }
  }
  if (!dimensions || !Number.isFinite(dimensions.cols) || !Number.isFinite(dimensions.rows)) {
    if (keyboard) positionTermViewport(view);
    return;
  }
  const resized = view.term.cols !== dimensions.cols || view.term.rows !== dimensions.rows;
  if (resized) {
    view.term.resize(dimensions.cols, dimensions.rows);
  }
  const ws = view.ws;
  const key = `${view.term.cols}x${view.term.rows}`;
  // 同一个 socket 的相同尺寸不再反复通知 tmux，避免 TUI 收到无效 SIGWINCH。
  if (ws?.readyState === 1 && (forceSync
      || view.lastResizeWs !== ws || view.lastResizeKey !== key)) {
    sendTermFrame(ws, JSON.stringify({ t: 'resize', cols: view.term.cols, rows: view.term.rows }), 'resize');
    view.lastResizeWs = ws;
    view.lastResizeKey = key;
  }
  // display:none 下缓存的画布可能失去内容；若行列数碰巧没变，resize 不会重画。
  // 重新激活时必须显式画回整个 viewport。
  if (resized || forceSync) repaintTermView(view);
  if (keyboard) positionTermViewport(view);
}

// Grid canvases repaint in place at any zoom, including mid-pinch.
function refreshTerminalScale() {
  fitTerm();
  const view = currentTermViewObject();
  if (termPaneRenderable(view)) repaintTermView(view);
}

function fitTerm(immediate = false, forceSync = false) {
  const view = currentTermViewObject();
  if (!termPaneRenderable(view)) return;
  if (view.fitFrame) clearTimeout(view.fitFrame);
  view.fitFrame = null;
  if (immediate) {
    performTermFit(view, forceSync);
    return;
  }
  // Wait for a brief pause in boundary dragging before reflowing scrollback.
  // 软键盘只改网页可视高度，performTermFit 会拒绝随之 SIGWINCH。
  view.fitFrame = setTimeout(() => {
    view.fitFrame = null;
    performTermFit(view, forceSync);
  }, 100);
}

function settleActivatedTermView(view) {
  const epoch = ++view.activationEpoch;
  const verify = () => {
    if (view.activationEpoch !== epoch || !termPaneRenderable(view)) return;
    performTermFit(view);
    repaintTermView(view);
  };
  // 先等浏览器提交“hidden → visible”和详情页布局，再复核一次；字体或滚动条
  // 稍晚稳定的浏览器再由短定时器兜底。两次都受 activationEpoch 约束。
  requestAnimationFrame(() => requestAnimationFrame(verify));
  setTimeout(verify, 120);
}

function currentTermView(name = T.name) {
  const row = (String(T.uid || '').startsWith('tmux:') ? (T.pending || []) : T.list).find(row => row.name === name);
  return { mode: T.mode, height: T.height,
    ...(row ? {uid: row.uid || (row.record_id && pendingUid(row.name)), instance_id: row.instance_id,
      ...(row.record_id ? {record_id: row.record_id, launch_id: row.launch_id} : {})} : {}) };
}

function rememberTermLayout(name = T.name) {
  if (!name || !T.openViews.has(name)) return;
  T.openViews.set(name, currentTermView(name));
  store.set('termviews', [...T.openViews]);
}

function rememberTermOpen(name, open) {
  if (!name) return;
  const changed = open ? !T.openViews.has(name) : T.openViews.has(name);
  if (!changed) return;
  if (open) T.openViews.set(name, currentTermView(name));
  else T.openViews.delete(name);
  store.set('termviews', [...T.openViews]);
}

function restoreTermPane(uid, agent = null) {
  if (SessionContentView.kind || SdkView.defaultFor(uid, agent)) return;
  if (T.ended.has(uid)) return;
  if (!uid || agent || S.sel !== uid || !sessionTerminalEnabled(uid) || !$('#a-term')) return;
  const name = takenOver(uid);
  const preferred = SdkView.preferredMode(uid, agent);
  if (preferred === 'loading' || preferred === 'chat') return;
  if (!name || (!T.openViews.has(name) && preferred !== 'terminal')) return;
  T.uid = uid;
  const prompt = cache.get(viewKey(uid))?.prompt || null;
  // 刷新页面时可能先恢复了一个仍在等待回答的原生题目，再恢复终端布局。
  // 先登记并呈现题目，不能让旧的纯终端偏好随后把题卡重新盖住。
  const promptId = String(prompt?.id || '');
  const waitingPrompt = !!promptId && prompt?.questions?.length
    && (prompt.state || 'waiting') === 'waiting';
  if (waitingPrompt && $('#termpane').classList.contains('hidden')) {
    revealedTermPrompts.set(uid, promptId);
    if (MOBILE.matches) {
      renderTakeoverBtn();
      return;
    }
    const savedMode = T.openViews.get(name)?.mode;
    if (savedMode !== 'normal') {
      openTermPane(name, false, 'collapsed', true);
      return;
    }
  }
  if (revealConversationForPrompt(uid, prompt)) return;
  // loadTermList 和会话 reset 都会走这里。已打开时无需反复 fit/聚焦；首次
  // 自动恢复也只恢复视图，不应抢走用户正在使用的搜索框或输入框。
  if (!$('#termpane').classList.contains('hidden') && T.name === name
      && (preferred !== 'terminal' || T.mode === 'full')) {
    renderTakeoverBtn();
    return;
  }
  auditTermPane('restore', {target: name});
  openTermPane(name, false, preferred === 'terminal' ? 'full' : null, true);
}

/** Only hosts with the server-side screen model serve a live console. A running
 *  host that predates it says `grid:false`; its session opens after a restart.
 *  An exited row has no host at all and goes on to its final screen or explains itself. */
function terminalSupported(name, notify = false) {
  const row = (T.list || []).find(x => x.name === name) || (T.pending || []).find(x => x.name === name);
  if (row?.grid !== false || row.running === false) return true;
  const uid = T.views.get(name)?.bindingUid || row.uid || T.uid || S.sel;
  const message = '此会话的终端宿主不支持网格显示，重新启动会话后即可打开控制台。';
  ConsoleUI.errors.set(uid, message);
  renderTakeoverBtn();
  if (notify) void appAlert(message);
  return false;
}

async function openTermPane(name, autoFocus = true, requestedMode = null, auto = false, directClaim = false) {
  // An explicit switch to the terminal acknowledges the question already on
  // the conversation page. A later list refresh must not reveal it again and
  // undo that choice; a newly arriving question ID can still reveal itself.
  if (!auto && T.uid === S.sel && !S.agent) {
    const prompt = cache.get(viewKey(T.uid))?.prompt;
    if (prompt?.id && prompt.questions?.length && (prompt.state || 'waiting') === 'waiting') {
      revealedTermPrompts.set(T.uid, String(prompt.id));
    }
  }
  // 同一宿主上另一类控制台（如已关联前的等待页）还连着时，先放开它；
  // 原生控制台随后按自己的租约重新连接，和跨页面抢占走同一条路。
  const existing = T.views.get(name);
  if (existing?.bindingUid
      && !termBindingServes(existing.bindingUid, T.uid)) {
    rememberTermOpen(name, false);
    disposeTermView(name);
  }
  const openEpoch = ++termOpenEpoch;
  auditTermPane('open', {target: name, requested_mode: requestedMode, auto_focus: autoFocus, auto});
  const focusSource = autoFocus ? document.activeElement : null;
  const saved = T.openViews.get(name);
  if (['normal', 'collapsed', 'full'].includes(requestedMode)) {
    T.mode = requestedMode;
  } else if (saved) {
    if (['normal', 'collapsed', 'full'].includes(saved.mode)) T.mode = saved.mode;
    if (Number.isFinite(saved.height) && saved.height > 0) T.height = saved.height;
  } else if (!MOBILE.matches) {
    // 新接管或从未保存过布局的会话默认只显示终端；分屏只能由拖动产生。
    T.mode = 'full';
  }
  if (!sessionHasChatView(T.uid || S.sel)) T.mode = 'full';
  rememberTermOpen(name, true);
  rememberTermLayout(name);
  if (!auto) SdkView.selectMode(T.uid, null, T.mode === 'collapsed' && sessionHasChatView(T.uid) ? 'chat' : 'terminal');
  const pane = $('#termpane');
  pane.classList.remove('hidden');
  syncRightTermClasses();
  layoutTermPane();
  renderTakeoverBtn();
  try { await terminalFontReady; } catch { /* 字体失败时继续用 Consola/monospace */ }
  if (!terminalSupported(name, !auto)) {
    if (openEpoch === termOpenEpoch) {
      pane.classList.add('hidden');
      $('#right').classList.remove('term-full');
      syncRightTermClasses();
      renderTakeoverBtn();
    }
    return false;
  }
  if (openEpoch !== termOpenEpoch || pane.classList.contains('hidden')) return false;
  const view = ensureTerm(name);
  if (autoFocus) requestTermFocus(view, focusSource);
  activateTermView(view);
  // 桌面 Agent「纯对话」吸附态高度为 0。此时保留终端视图和已有连接，但不要
  // 新连或 fit；否则内部最小尺寸会把真实 tmux pane 压成 10×6。
  if (termPaneRenderable(view)) {
    // 缓存 view 即使行列数相同也可能丢了 renderer surface；强制同步并重绘。
    fitTerm(true, true);                 // 连接前先确定尺寸，避免 80×24 → 实际尺寸的首屏跳变
    settleActivatedTermView(view);
    if (view.ws?.readyState !== 1) await attachTerm(name, auto, directClaim);
    else focusTermIfRequested(view);
  }
  return true;
}

/** 顶栏按钮只切纯对话/纯终端；normal 分屏只能由用户拖动分界线产生。 */
function toggleTermPane(name) {
  const pane = $('#termpane');
  auditTermPane('toggle', {target: name});
  if (pane.classList.contains('hidden') || !sessionHasChatView(T.uid || S.sel)) {
    return openTermPane(name, true, MOBILE.matches && sessionHasChatView(T.uid || S.sel) ? null : 'full');
  }
  const terminalFirst = typeof sessionTerminalFirst === 'function' && sessionTerminalFirst();
  if (terminalFirst || !MOBILE.matches) {
    // 分屏状态点按钮也进入纯终端；下一次再切到纯对话。
    T.mode = T.mode === 'full' ? 'collapsed' : 'full';
    store.set('termmode', T.mode);
    rememberTermLayout(name);
    layoutTermPane();
    renderTakeoverBtn();
    if (T.mode === 'full') return openTermPane(name);
    if (terminalFirst) fitTerm(true, true);
    return;
  }
  closeTermPane();
}

// 同一个题目只自动呈现一次。用户看过以后仍可以主动切回原生终端；后台的
// 0.4 秒审批轮询和 tmux 列表刷新不能再把界面强行切回来。
const revealedTermPrompts = new Map();

/** 纯终端会遮住对话题卡。当前会话第一次收到待回答题目时切到对话；手动
 *  split 本来就能同时看到题卡，不改变它。prompt 结束后允许同一命令再次提问。 */
function revealConversationForPrompt(uid, prompt) {
  const id = String(prompt?.id || '');
  const waiting = !!id && prompt?.questions?.length
    && (prompt.state || 'waiting') === 'waiting';
  if (!waiting) {
    revealedTermPrompts.delete(uid);
    return false;
  }
  if (S.sel !== uid || S.agent) return false;
  if (!sessionHasChatView(uid)) return false;
  if (typeof sessionIsPtyOnly === 'function' && sessionIsPtyOnly(uid)) return false;
  const pane = $('#termpane');
  if (!pane || pane.classList.contains('hidden')) return false;
  if (revealedTermPrompts.get(uid) === id) return false;
  revealedTermPrompts.set(uid, id);
  auditTermPane('prompt-reveal', {prompt: id});
  if (MOBILE.matches) {
    closeTermPane(true);
    return true;
  }
  if (T.mode !== 'full') return false;
  T.mode = 'collapsed';
  store.set('termmode', T.mode);
  rememberTermLayout(T.name || takenOver(uid));
  layoutTermPane();
  renderTakeoverBtn();
  return true;
}

function closeTermPane(preserveView = false) {
  auditTermPane('close', {preserve_view: preserveView});
  termOpenEpoch++;                       // 令仍在等待字体/连接的旧 openTermPane 作废
  if (preserveView) rememberTermLayout();
  else rememberTermOpen(T.name, false);
  deactivateTermView();
  const pane = $('#termpane');
  pane.classList.add('hidden');
  pane.classList.remove('term-collapsed');
  $('#right').classList.remove('term-full');
  syncRightTermClasses();
  renderTakeoverBtn();
}

function syncRightTermClasses() {
  const pane = $('#termpane'), right = $('#right');
  if (!pane || !right) return;
  const open = !pane.classList.contains('hidden');
  right.classList.toggle('has-term-open', open);
  right.classList.toggle('has-term-final', open && pane.classList.contains('final-screen'));
}

function layoutTermPane() {
  const pane = $('#termpane');
  const right = $('#right');
  const desktop = !MOBILE.matches;
  const paneOpen = !pane.classList.contains('hidden');
  syncRightTermClasses();
  const shell = typeof sessionTerminalFirst === 'function' && sessionTerminalFirst();
  right.classList.toggle('shell-session', typeof sessionIsPtyOnly === 'function' && sessionIsPtyOnly());
  right.classList.toggle('terminal-first', shell);
  right.classList.toggle('term-full', paneOpen && T.mode === 'full' && (desktop || shell));
  if (shell && paneOpen && T.mode !== 'full') {
    pane.classList.remove('term-collapsed');
    pane.style.removeProperty('--mobile-terminal-top');
    const detailHeight = $('#detail')?.offsetHeight || 0;
    const composerHeight = $('#composer')?.offsetHeight || 0;
    pane.style.height = Math.max(0, right.clientHeight - detailHeight - composerHeight) + 'px';
    return;
  }
  pane.classList.toggle('term-collapsed', desktop && paneOpen && T.mode === 'collapsed');
  if (MOBILE.matches) {
    pane.style.removeProperty('height');
    const rightTop = right.getBoundingClientRect().top;
    const headBottom = $('#detail > .dhead')?.getBoundingClientRect().bottom ?? rightTop;
    // Round toward the header: rounding down overlaps its opaque background;
    // rounding up exposes a strip of message text below it at fractional zoom.
    pane.style.setProperty('--mobile-terminal-top', `${Math.max(0, Math.floor(headBottom - rightTop))}px`);
  } else {
    pane.style.removeProperty('--mobile-terminal-top');
    if (T.mode === 'collapsed') pane.style.height = '0px';
    else if (T.mode === 'full') {
      pane.style.height = Math.max(0, right.clientHeight - $('#detail').offsetHeight) + 'px';
    }
    else {
      const detailHeadHeight = $('#detail > .dhead')?.offsetHeight || 0;
      const composerHeight = $('#composer')?.offsetHeight || 0;
      const maxHeight = Math.max(0, right.clientHeight - detailHeadHeight - composerHeight);
      pane.style.height = Math.min(T.height, maxHeight) + 'px';
    }
  }
}

// `auto`：由布局恢复（选中会话、刷新、题卡）自动打开的 pty。进入对话页不该被
// 抢占问题打断：别处持有时静默放弃、留在对话页；只有用户主动打开 pty 才问。
async function claimTermOwnership(name, uid = T.uid, binding = {}, auto = false, direct = false) {
  const claim = async force => {
    try {
      return await post('api/term/claim', {name, page: TERM_PAGE_ID,
        ...(force ? {force: true} : {}), ...binding}, {timeoutMs: TERM_CLAIM_TIMEOUT_MS});
    } catch (error) {
      if (auto || error.name !== 'TimeoutError') throw error;
      return {timeout: true, error: '控制台控制权请求超时；服务端可能已取得控制权。请重新打开控制台核对状态。'};
    }
  };
  let result = await claim(direct);
  if (result.conflict && !direct) {
    if (auto) {
      auditTermPane('restore-held', {target: name, by: result.owner?.label || ''});
      return null;
    }
    const holder = describeTermTaker(result.owner?.label,
      result.same_address === false ? result.owner?.ip : '');
    if (!await appConfirm(`该终端正由${holder}控制。\n\n是否抢占终端？`)) return null;
    result = await claim(true);
  }
  if (result.error || !result.token) {
    ConsoleUI.errors.set(uid, result.error || '无法取得终端控制权');
    renderTakeoverBtn();
    if (!auto) await appAlert('打开终端失败：' + (result.error || '无法取得终端控制权'));
    return null;
  }
  ConsoleUI.errors.delete(uid);
  return result.token;
}

// 抢占方的描述：浏览器拿不到主机名/用户名，服务端能给的只有 User-Agent 推出的
// 设备标签（"iPhone · Safari"）和地址；经 hub 访问时同一用户各页面地址相同，
// 所以服务端只在地址与本页不同时才给出地址。两样都没有就只说"另一页面"。
function describeTermTaker(label = '', ip = '') {
  const where = ip ? `（${ip}）` : '';
  return label ? ` ${label}${where} ` : `另一页面${where}`;
}

function handleTermRevoked(view, ip = '', by = '') {
  if (view.revoked) return;
  view.revoked = true;
  auditTermPane('revoked', {target: view.name, by: ip, label: by});
  cancelTermReconnect(view);
  if (T.name === view.name) closeTermPane();
  try { view.ws?.close(); } catch {}
  appAlert(`终端已被${describeTermTaker(by, ip)}抢占，本页面的终端已关闭。`);
}

function renderTermOutputNotice(view) {
  const notice = $('#term-output-notice');
  if (!notice) return;
  const uid = view && (T.name === view.name ? T.uid : view.bindingUid);
  const error = uid && (ConsoleUI.errors.get(uid) || ConsoleUI.errors.get(view.bindingUid));
  const status = view?.outputNotice || (view?.finalScreen ? view.finalScreenError : error) || '';
  const text = [status, view?.inputNotice].filter(Boolean).join('\n');
  notice.textContent = text;
  notice.hidden = !text;
  $('#termpane')?.classList.toggle('output-incomplete', !!view?.outputNotice);
}

function showTermInputNotice(message, view = currentTermViewObject(), duration = 0) {
  if (!view) return;
  clearTimeout(view.inputNoticeTimer);
  view.inputNotice = message;
  if (currentTermViewObject() === view) renderTermOutputNotice(view);
  if (message && duration) view.inputNoticeTimer = setTimeout(() => {
    view.inputNotice = '';
    if (currentTermViewObject() === view) renderTermOutputNotice(view);
  }, duration);
}

function recordHostExit(view, uid, event) {
  const incomplete = event.code === 1011 && event.reason.startsWith('host output incomplete');
  if (!incomplete && !(event.code === 1000 && event.reason === 'host exited')) return false;
  const pendingRow = (T.pending || []).find(item => item.name === view.name);
  const shell = pendingRow?.source === 'shell'
    || (typeof sessionTerminalFirst === 'function' && sessionTerminalFirst(uid));
  const reason = incomplete
    ? `终端输出不完整：${event.reason}。已保留收到的尾部输出，不会自动重新连接。`
    : shell ? '终端进程已退出，已保留收到的输出。' : 'CLI 已退出，终端已关闭。';
  const keepPane = shell && T.name === view.name;
  view.ended = true;
  view.revoked = true; // An explicitly exited instance must never be auto-claimed.
  cancelTermReconnect(view);
  if (!keepPane) rememberTermOpen(view.name, false);
  T.ended.set(uid, {instanceId: view.instanceId, reason});
  if (T.ended.size > 256) T.ended.delete(T.ended.keys().next().value);
  ConsoleUI.errors.set(uid, reason);
  if (String(uid).startsWith('tmux:')) notePendingEnded(view.name);
  if (incomplete) {
    // GridTerm accepts grid JSON, not terminal text. Keep its host screen
    // intact and show the diagnostic beside it within the same console pane.
    view.outputNotice = reason;
    if (T.name === view.name) renderTermOutputNotice(view);
  } else {
    // AI sessions close the pane and return to the conversation. SSH/shell
    // keeps the console and switches it to the final screen the host left,
    // which also carries the history above the live tail.
    view.keepOutput = shell;
    if (!shell) disposeTermView(view.name);
    else if (keepPane) {
      T.mode = 'full';
      if (typeof rememberTermLayout === 'function') rememberTermLayout(view.name);
      if (typeof layoutTermPane === 'function') layoutTermPane();
      if (!startShellFinalScreen(view, uid) && typeof loadTermList === 'function') {
        void Promise.resolve(loadTermList()).then(() => {
          if (T.views.get(view.name) === view && !view.finalScreen) startShellFinalScreen(view, uid);
        });
      }
    }
  }
  renderTakeoverBtn();
  return true;
}

/** 已退出的 SSH 会话：控制台面板里只读显示它留下的最终画面，不 claim、不发输入。 */
function startShellFinalScreen(view, uid) {
  if (!view) return false;
  if (view.finalScreen) return true;
  const row = (T.pending || []).find(item => item.name === view.name);
  if (!row?.final_screen?.id) return false;
  if (T.name === view.name) T.mode = 'full';
  showFinalScreen(view, row, uid);
  if (T.name === view.name) {
    if (typeof rememberTermLayout === 'function') rememberTermLayout(view.name);
    if (typeof layoutTermPane === 'function') layoutTermPane();
    renderFinalScreenMode(view);
  }
  return true;
}

function sessionFinalScreenShown(uid) {
  if (!uid || typeof T === 'undefined') return false;
  const name = String(uid).startsWith('tmux:')
    ? String(uid).slice(5)
    : (typeof takenOver === 'function' ? takenOver(uid) : '');
  const view = name ? T.views?.get(name) : null;
  if (view?.finalScreen) return true;
  const row = (T.pending || []).find(item =>
    item.name === name
    || (typeof pendingUid === 'function' && pendingUid(item.name) === uid));
  return !!(row?.final_screen?.id && typeof pendingPhase === 'function'
    && (pendingPhase(row) === 'exited' || pendingPhase(row) === 'failed'));
}

function renderFinalScreenMode(view = currentTermViewObject()) {
  $('#termpane')?.classList.toggle('final-screen', !!view?.finalScreen);
  syncRightTermClasses();
  const status = $('#term-final-status');
  if (status && view?.finalScreen) status.textContent = view.finalScreenStatus || '会话已结束 · 最后画面（只读）';
}

function showFinalScreen(view, row, uid) {
  view.finalScreen = true;
  view.revoked = true;               // 绝不能自动 claim 一个已退出的实例
  view.keepOutput = true;
  cancelTermReconnect(view);
  dropTermSocket(view);
  const url = (HUB_MODE && row.node_id)
    ? new URL(`api/nodes/${encodeURIComponent(row.node_id)}/api/term/final`, APP_BASE)
    : new URL(appUrl('api/term/final'));
  url.search = new URLSearchParams({id: row.final_screen.id});
  // 读取失败时保留本页已有的终端内容，只提示原因。
  void fetch(url.href, {cache: 'no-store'}).then(async response => {
    const data = await response.json().catch(() => null);
    if (!response.ok || !data?.snapshot) throw new Error(data?.error || `HTTP ${response.status}`);
    if (T.views.get(view.name) !== view) return;
    view.finalScreenSize = {cols: data.cols, rows: data.rows};
    view.term.reset();
    view.term.resize(data.cols, data.rows);
    writeTermOutput(view, JSON.stringify(data.snapshot) + '\n');
    if (T.name === view.name) fitTerm(true);
    const code = data.exit?.code;
    view.finalScreenError = '';
    view.finalScreenStatus = `会话已结束（退出码 ${code ?? '未知'}）· 最后画面（只读）`;
    ConsoleUI.errors.set(uid, view.finalScreenStatus);
    if (T.name === view.name) renderFinalScreenMode(view);
    renderTakeoverBtn();
  }).catch(error => {
    if (T.views.get(view.name) !== view) return;
    view.finalScreenError = '最终画面读取失败：' + (error.message || error);
    ConsoleUI.errors.set(uid, view.finalScreenError);
    renderTakeoverBtn();
  });
  return true;
}

async function attachTerm(name, auto = false, directClaim = false) {
  if (SessionDockNetwork.paused) return;
  if (!terminalSupported(name, !auto)) return false;
  const view = ensureTerm(name);
  if (view.attachPromise) return view.attachPromise;
  const job = attachOwnedTerm(view, true, auto, directClaim).catch(error => {
    if (!auto) throw error;
    if (T.views.get(name) !== view || view.revoked || view.retired || view.ended) return false;
    ConsoleUI.errors.set(T.name === name ? T.uid : view.bindingUid,
      '控制台连接暂时失败，正在自动重试：' + (error.message || error));
    renderTakeoverBtn();
    scheduleTermReconnect(view);
    return false;
  }).finally(() => {
    if (view.attachPromise === job) view.attachPromise = null;
  });
  view.attachPromise = job;
  return job;
}

async function attachOwnedTerm(view, allowRefresh = true, auto = false, directClaim = false) {
  if (SessionDockNetwork.paused) return false;
  if (view.retired) return false;
  if (view.finalScreen) return true;
  const name = view.name;
  const wantedUid = view.bindingUid || T.uid;
  const row = (String(wantedUid || '').startsWith('tmux:') ? (T.pending || []) : (T.list || []))
    .find(row => row.name === name);
  const uid = row?.uid || T.uid;
  // 进程已退出但留有最终画面：不 claim，直接只读显示。本页刚观察到的宿主
  // 退出（view.ended / pendingPhase）也走这条路，不能被 ended 提前 return 挡住。
  // 只有启动型（pending）行才有 running 字段；原生会话行是活的，永远走 claim。
  if (row?.final_screen?.id
      && (view.ended || pendingPhase(row) === 'exited' || pendingPhase(row) === 'failed'))
    return showFinalScreen(view, row, uid);
  if (view.ended) return false;
  if (row?.record_id && pendingPhase(row) !== 'running' && pendingPhase(row) !== 'starting' && !row.final_screen?.id) {
    ConsoleUI.errors.set(uid, row.source === 'shell' ? '会话已结束，没有留下最后画面。' : '实例已退出。');
    renderTakeoverBtn();
    if (!auto) await appAlert('打开终端失败：' + ConsoleUI.errors.get(uid));
    return false;
  }
  const launch = row?.record_id && row?.launch_id && !row?.stale;
  if ((!row?.uid && !launch) || !row.instance_id
      || (view.instanceId && view.instanceId !== row.instance_id)) {
    // The pane list and the selected session are refreshed independently. A
    // report dialog (or an SSE update) can leave an already-open view carrying
    // the previous instance for one poll. Refresh the authoritative pane row
    // once before exposing the transient mismatch to the user.
    if (allowRefresh && typeof loadTermList === 'function' && !view.ended && !view.retired) {
      await loadTermList();
      if (T.views.get(name) === view) return attachOwnedTerm(view, false, auto, directClaim);
    }
    ConsoleUI.errors.set(uid, '终端实例关联已失效，请刷新控制台状态。');
    renderTakeoverBtn();
    if (!auto) await appAlert('打开终端失败：' + ConsoleUI.errors.get(uid));
    return false;
  }
  // Capture once: claim and attachment must never silently follow replacement.
  const binding = launch
    ? {record_id: row.record_id, launch_id: row.launch_id, instance_id: row.instance_id}
    : {uid: row.uid, instance_id: row.instance_id};
  view.instanceId = binding.instance_id; view.bindingUid = uid;
  const active = !$('#termpane').classList.contains('hidden') && T.name === name;
  if (active) activateTermView(view);
  cancelTermReconnect(view);
  dropTermSocket(view);
  // A fork/current thread can display its ancestor's bound host. Report the
  // attempt on the selected view; the wire binding remains the host's tuple.
  const token = await claimTermOwnership(name, active ? T.uid || uid : uid, binding, auto, directClaim);
  if (SessionDockNetwork.paused) return false;
  if (T.views.get(name) !== view) return false;
  if (!token) {
    view.revoked = true;
    view.focusRequest = null;
    if (T.name === name) closeTermPane();
    return false;
  }
  view.revoked = false;
  // Raw HTTP input reuses this exact page lease and binding tuple; the
  // server still decides, so a revoked/expired token simply gets refused.
  view.inputLease = { token, ...binding };
  setCodexSideThreadState(view, false);
  view.selectionLocked = false;
  view.selectionSnapshot = null;
  view.term.reset();
  setTimeout(() => { if (T.name === name) fitTerm(); }, 0);
  const wsUrl = new URL(appUrl('api/term/attach'));
  wsUrl.protocol = location.protocol === 'https:' ? 'wss:' : 'ws:';
  const cols = view.term.cols || 120, rows = view.term.rows || termRows();
  const connectionId = requestId();
  view.auditConnectionId = connectionId;
  view.auditConnectStarted = performance.now();
  browserAuditEvent('terminal.connecting', {name, cols, rows, renderer: 'grid'},
    {uid: uid || '', connectionId});
  wsUrl.search = new URLSearchParams({name, page: TERM_PAGE_ID, token,
                                      connection: connectionId, ...binding,
                                      heartbeat: '1',
                                      cols: String(cols), rows: String(rows),
                                      mode: 'grid'});
  const ws = new WebSocket(wsUrl);
  ws.binaryType = 'arraybuffer';
  ws._transportAudit = {name, uid: uid || '', connectionId, frames: 0, bytes: 0};
  view.ws = ws;
  if (T.name === name) T.ws = ws;
  const dec = new TextDecoder();
  let outputBytes = 0, outputChunks = 0, outputTimer = 0;
  const flushOutputAudit = () => {
    clearTimeout(outputTimer);
    outputTimer = 0;
    if (!outputChunks) return;
    browserAuditEvent('terminal.output_received', {
      name, bytes: outputBytes, chunks: outputChunks,
    }, {uid: T.uid || '', connectionId});
    outputBytes = 0;
    outputChunks = 0;
  };
  let settled = false, firstOutput = true;
  ws.onmessage = e => {
    if (view.ws !== ws) return;           // 已替换连接的尾包不能重画新终端
    if (typeof e.data === 'string') {
      let control;
      try { control = JSON.parse(e.data); } catch {}
      if (control?.t === 'heartbeat_ready') {
        startTermHeartbeat(view, ws, uid, connectionId);
        return;
      }
      if (control?.t === 'pong') {
        view.heartbeat?.ack(control.id);
        return;
      }
    }
    if (!settled) {
      // 握手成功不等于接上了会话：服务端在升级之后才 attach，失败时立即以
      // 1011 关闭。只有真正收到会话字节才算连上——此时才清错误、重置退避，
      // 否则坏掉的会话会让按钮每 0.5s 闪一次并无限快速重连。
      settled = true;
      view.reconnectDelay = 500;
      ConsoleUI.errors.delete(uid);
      renderTakeoverBtn();
    }
    if (typeof e.data === 'string') {
      try {
        const message = JSON.parse(e.data);
        if (message?.t === 'revoked') {
          handleTermRevoked(view, message.ip, message.by);
          return;
        }
      } catch { /* 普通终端字符串按原样渲染 */ }
    }
    const s = typeof e.data === 'string' ? e.data : dec.decode(e.data, { stream: true });
    outputBytes += typeof e.data === 'string'
      ? new TextEncoder().encode(e.data).length : e.data.byteLength;
    outputChunks++;
    if (firstOutput) {
      firstOutput = false;
      browserAuditEvent('terminal.first_output', {
        name, bytes: outputBytes, elapsed_ms: Math.round(performance.now() - view.auditConnectStarted),
      }, {uid: uid || '', connectionId});
    }
    if (!outputTimer) outputTimer = setTimeout(flushOutputAudit, 750);
    writeTermOutput(view, s);
  };
  ws.onopen = () => {
    if (view.ws !== ws) return;
    cancelTermConnectTimeout(view);
    browserAuditEvent('terminal.opened', {name, cols, rows}, {uid: T.uid || '', connectionId});
    if (T.name === name) {
      syncTermAliases(view);
      fitTerm(true, true);
      settleActivatedTermView(view);
      setScrollPos(0);
      focusTermIfRequested(view);
    }
  };
  ws.onclose = event => {
    auditTermTransport(ws, 'transport.closed', {code: event.code, clean: event.wasClean, replaced: view.ws !== ws});
    if (view.ws !== ws) return;           // 主动换 socket 后，旧 close 事件作废
    cancelTermConnectTimeout(view);
    cancelTermHeartbeat(view);
    ConsoleUI.errors.set(uid,
      `控制台连接已关闭（WebSocket ${event.code}）${event.reason ? '：' + event.reason : '，服务器未提供详细原因。'}`);
    renderTakeoverBtn();
    writeTermOutput(view, dec.decode());
    flushOutputAudit();
    browserAuditEvent('terminal.closed', {
      name, code: event.code, reason: event.reason, clean: event.wasClean,
    }, {uid: T.uid || '', connectionId,
      severity: event.code === 1000 ? 'info' : 'warning'});
    view.ws = null;
    view.inputLease = null;
    if (T.name === name) {
      T.ws = null;
    }
    if (event.code === 4001 && event.reason.startsWith('revoked:')) {
      handleTermRevoked(view, event.reason.slice('revoked:'.length));
      return;
    }
    if (event.code === 4002 && event.reason === 'launch retired') {
      view.revoked = true;
      view.retired = true;
      cancelTermReconnect(view);
      rememberTermOpen(name, false);
      const pending = T.pending.find(row => row.name === name && row.instance_id === view.instanceId);
      const reason = '此启动实例的输入授权已撤销，正在核对取消/退出状态；不会自动重新连接。';
      if (pending) { pending.stale = true; pending.running = false; pending.unavailable_reason = reason; }
      ConsoleUI.errors.set(uid, reason);
      if (pending) { refreshPendingStage(name); void loadTermList(); }
      // The host-performed stop (`session/stop` escalation, `term/kill`)
      // retires the lease before the exit is observed: AI sessions close the
      // pane like a host exit; SSH/shell keeps the retained PTY.
      view.keepOutput = (T.pending || []).some(row => row.name === name && row.source === 'shell')
        || (typeof sessionTerminalFirst === 'function' && sessionTerminalFirst(uid));
      if (T.name === name && !view.keepOutput) closeTermPane();
      const wait = document.querySelector('.new-session-wait');
      if (wait && pending && S.sel === pendingUid(name)) wait.textContent = reason;
      renderTakeoverBtn();
      void loadTermList();
      return;
    }
    if (recordHostExit(view, uid, event)) {
      void loadTermList(false, '', true);
      return;
    }
    if (view.revoked) return;
    if (event.code !== 1000 && !settled) {
      // 未收到任何会话字节就断开（例如宿主接不上、attach 失败）。原因写进终端本身，
      // pty 区域直接可见并说明正在重试；按钮不再变灰，也没有拦截用的确认框。
      const why = event.reason || `WebSocket ${event.code}`;
      try { view.term.write(`\r\n\x1b[33m⚠ 控制台连接已关闭：${why}\r\n  正在自动重试…\x1b[0m\r\n`); } catch {}
    }
    // 先刷新 tmux 列表再决定是否重连。若进程刚退出，旧 T.list 仍会短暂把它
    // 判为存活；先排一个重连定时器会向已消失的会话握手，产生 404/close race。
    Promise.resolve(pollLive(true)).finally(() => {
      if (T.views.get(name) === view && !view.ws) scheduleTermReconnect(view);
    });
  };
  ws.onerror = () => {
    if (view.ws !== ws) return;
    ConsoleUI.errors.set(uid, '控制台 WebSocket 连接失败；浏览器未提供更详细的错误，请检查网络或重新连接。');
    renderTakeoverBtn();
    browserAuditEvent('terminal.error', {name}, {uid: T.uid || '', connectionId, severity: 'error'});
  };
  armTermConnectTimeout(view, ws, uid, connectionId);
  return true;
}

// ---- 滚轮翻历史 ----
let _wheelAcc = 0, _wheelTimer = null, _wheelSeq = 0, _resumeInput = null;
const _wheelRequests = new Set();

function wheelBy(deltaY) {
  _wheelAcc += deltaY;
  if (_wheelTimer) return;
  _wheelTimer = setTimeout(async () => {
    _wheelTimer = null;
    const lines = Math.max(1, Math.min(30, Math.round(Math.abs(_wheelAcc) / 40)));
    const up = _wheelAcc < 0;
    _wheelAcc = 0;
    const seq = ++_wheelSeq;
    const req = post('api/term/scroll', { name: T.name, up, lines });
    _wheelRequests.add(req);
    let d;
    try { d = await req; }
    finally { _wheelRequests.delete(req); }
    if (seq !== _wheelSeq) return;       // 期间已经退出滚动了, 这个响应作废
    if (typeof d.pos === 'number') setScrollPos(d.pos);
  }, 40);
}

/** 退出滚动状态: 连带作废还没发出去和还在路上的滚动请求, 否则它们落地后
 *  会把 tmux 又推回 copy-mode。 */
function abortWheel() {
  _wheelSeq++;
  clearTimeout(_wheelTimer);
  _wheelTimer = null;
  _wheelAcc = 0;
}

function setScrollPos(n) {
  const view = currentTermViewObject();
  if (view) view.scrollPos = n;
}

function cancelTermReconnect(view = currentTermViewObject()) {
  if (!view) return;
  clearTimeout(view.reconnectTimer);
  view.reconnectTimer = null;
}

function cancelTermConnectTimeout(view = currentTermViewObject()) {
  if (!view) return;
  clearTimeout(view.connectTimer);
  view.connectTimer = null;
}

/** 浏览器对 WebSocket 握手没有超时；永久 CONNECTING 必须退出本次租约并重走
 *  现有的存活核对/重连链路，不能据此把独立的 ptyhost 进程判成已退出。 */
function armTermConnectTimeout(view, ws, uid, connectionId) {
  cancelTermConnectTimeout(view);
  view.connectTimer = setTimeout(() => {
    view.connectTimer = null;
    if (view.ws !== ws || ws.readyState !== 0) return;
    view.ws = null;                       // 先作废，随后 close 事件不能重复安排重连
    view.inputLease = null;
    if (T.name === view.name) T.ws = null;
    const reason = '控制台连接建立超时；已中止本次连接并自动重试。';
    ConsoleUI.errors.set(uid, reason);
    renderTakeoverBtn();
    try { view.term.write(`\r\n\x1b[33m⚠ ${reason}\x1b[0m\r\n`); } catch {}
    browserAuditEvent('terminal.connect_timeout', {
      name: view.name, timeout_ms: TERM_CONNECT_TIMEOUT_MS,
    }, {uid: uid || '', connectionId, severity: 'warning'});
    try { ws.close(); } catch {}
    Promise.resolve(pollLive(true)).finally(() => {
      if (T.views.get(view.name) === view && !view.ws) scheduleTermReconnect(view);
    });
  }, TERM_CONNECT_TIMEOUT_MS);
}

/** A successful send only queues bytes in the browser; correlate this receipt
 * with Hub raw-byte counters and node host-write counters, never CLI delivery. */
function auditTermTransport(ws, event, data = {}, severity = 'info') {
  const audit = ws?._transportAudit;
  if (!audit) return;
  browserAuditEvent('terminal.' + event, {
    name: audit.name, sent_frames: audit.frames, sent_bytes: audit.bytes,
    ready_state: ws.readyState, buffered_bytes: ws.bufferedAmount, ...data,
  }, {uid: audit.uid, connectionId: audit.connectionId, severity});
}

function sendTermFrame(ws, data, kind, extra = {}) {
  const bytes = typeof data === 'string' ? new TextEncoder().encode(data).length : data.byteLength;
  try { ws.send(data); }
  catch (error) {
    auditTermTransport(ws, 'frame.send_failed', {kind, bytes, error_name: error.name, ...extra}, 'error');
    throw error;
  }
  if (ws._transportAudit) {
    ws._transportAudit.frames++;
    ws._transportAudit.bytes += bytes;
  }
  auditTermTransport(ws, 'frame.sent', {kind, bytes, ...extra});
}

function dropTermSocket(view = currentTermViewObject()) {
  if (!view) return;
  cancelTermConnectTimeout(view);
  cancelTermHeartbeat(view);
  const ws = view.ws;
  auditTermTransport(ws, 'transport.dropped');
  view.ws = null;                        // 先失效引用，close 回调便不会误判成意外断线
  // HTTP keys must not reuse the lease released with this socket. A hidden
  // conversation may stay disconnected and use the verified instance path.
  view.inputLease = null;
  if (T.name === view.name) T.ws = null;
  if (ws) { try { ws.close(); } catch {} }
}

function cancelTermHeartbeat(view) {
  if (!view?.heartbeat) return;
  clearTimeout(view.heartbeat.timer);
  view.heartbeat = null;
}

/** OPEN only describes the local socket. Require a round trip through the node,
 * even when the CLI is quiet or output still arrives on a one-way connection.
 * Wait for the node's opt-in acknowledgement so old nodes never receive probes
 * as literal PTY input. Recovery replaces the transport, never replays keys. */
function startTermHeartbeat(view, ws, uid, connectionId) {
  if (view.heartbeat) return;
  let id = 0, pending = null, sentAt = 0;
  const heartbeat = view.heartbeat = {timer: null, ack(received) {
    if (view.ws !== ws || pending === null || received !== pending) {
      auditTermTransport(ws, 'heartbeat.pong', {id: received, expected_id: pending, matched: false});
      return;
    }
    auditTermTransport(ws, 'heartbeat.pong', {id: received, matched: true,
      round_trip_ms: Math.round(performance.now() - sentAt)});
    clearTimeout(heartbeat.timer);
    pending = null;
    heartbeat.timer = setTimeout(ping, TERM_HEARTBEAT_INTERVAL_MS);
  }};
  function ping() {
    if (view.ws !== ws || ws.readyState !== WebSocket.OPEN || document.hidden) return;
    pending = ++id;
    sentAt = performance.now();
    sendTermFrame(ws, JSON.stringify({t: 'ping', id: pending}), 'ping', {id: pending});
    heartbeat.timer = setTimeout(() => {
      if (view.ws !== ws || pending === null) return;
      browserAuditEvent('terminal.heartbeat_timeout', {
        name: view.name, timeout_ms: TERM_HEARTBEAT_TIMEOUT_MS, id: pending,
        sent_frames: ws._transportAudit?.frames, sent_bytes: ws._transportAudit?.bytes,
        elapsed_ms: Math.round(performance.now() - sentAt), buffered_bytes: ws.bufferedAmount,
      }, {uid: uid || '', connectionId, severity: 'warning'});
      dropTermSocket(view);
      ConsoleUI.errors.set(uid, '控制台连接无响应，正在重新连接；已输入的按键不会自动重发。');
      renderTakeoverBtn();
      scheduleTermReconnect(view);
    }, TERM_HEARTBEAT_TIMEOUT_MS);
  }
  ping();
}

/** 网络短断后自动恢复。tmux 才是会话本体，WebSocket 只是可随时重建的视图。 */
function scheduleTermReconnect(view = currentTermViewObject()) {
  if (SessionDockNetwork.paused) return;
  if (!view || view.revoked || view.retired || view.ended || document.hidden || !navigator.onLine || view.reconnectTimer) return;
  const stillAlive = [...(T.list || []), ...(T.pending || [])].some(x => x.name === view.name);
  if (!stillAlive) return;
  const delay = view.reconnectDelay;
  view.reconnectTimer = setTimeout(() => {
    view.reconnectTimer = null;
    if (T.views.get(view.name) !== view || view.revoked || view.retired || view.ended || document.hidden || !navigator.onLine) return;
    view.reconnectDelay = Math.min(8000, Math.round(view.reconnectDelay * 1.8));
    attachTerm(view.name, true);
  }, delay);
}

/** 手机锁屏会冻结一个看似仍 OPEN、实际已经失效的 socket；恢复时必须强制换新。 */
function reconnectTerm(view = currentTermViewObject()) {
  if (SessionDockNetwork.paused) return;
  if (!view || view.revoked || view.retired || view.ended || document.hidden || !navigator.onLine) return;
  if (view === currentTermViewObject() && !termPaneRenderable(view)) return;
  attachTerm(view.name, true);
  if (T.name === view.name) setTimeout(() => { layoutTermPane(); fitTerm(); }, 20);
}

function suspendTerm() {
  for (const view of T.views.values()) {
    cancelTermReconnect(view);
    dropTermSocket(view);
  }
}

function deactivateTermView() {
  const view = currentTermViewObject();
  if (view) view.host.hidden = true;
  T.name = null;
  syncTermAliases();
  setTermCtrl(false);
  setTermAlt(false);
  setTermShiftSelection(false);
  renderFinalScreenMode(null);
  renderTermOutputNotice(null);
}

function disposeTermView(name) {
  const view = T.views.get(name);
  if (!view) return;
  clearTimeout(view.fitFrame);
  clearTimeout(view.inputNoticeTimer);
  if (view.outputLayoutFrame) cancelAnimationFrame(view.outputLayoutFrame);
  const active = T.name === name;
  setCodexSideThreadState(view, false);
  cancelTermReconnect(view);
  dropTermSocket(view);
  try { view.term.dispose(); } catch { /* 已被浏览器清理 */ }
  view.host.remove();
  T.views.delete(name);
  if (active) {
    deactivateTermView();
    $('#termpane').classList.add('hidden');
    $('#termpane').classList.remove('term-collapsed');
    $('#right').classList.remove('term-full');
    syncRightTermClasses();
  }
}

function setTermShiftSelection(on) {
  T.shiftSelect = !!on;
  $('#termpane').classList.toggle('term-shift-select', T.shiftSelect);
  const button = $('[data-term-modifier="shift"]');
  button.classList.toggle('on', T.shiftSelect);
  button.setAttribute('aria-pressed', String(T.shiftSelect));
}

function setTermAlt(on) {
  T.altArmed = !!on;
  const b = $('[data-term-modifier="alt"]');
  if (b) {
    b.classList.toggle('on', T.altArmed);
    b.setAttribute('aria-pressed', String(T.altArmed));
  }
}

/** Match physical Alt: CSI modifier for navigation, ESC prefix for a character.
 * Ignore paste, mouse, focus and terminal replies; they are not the next key. */
function applyTermAlt(data) {
  if (!T.altArmed) return data;
  const cursor = /^\x1b(?:\[|O)([ABCDHF])$/.exec(data);
  const modified = /^\x1b\[(\d+);(\d+)([ABCDHF~])$/.exec(data);
  const page = /^\x1b\[(\d+)~$/.exec(data);
  let result;
  if (cursor) result = `\x1b[1;3${cursor[1]}`;
  else if (modified) result = `\x1b[${modified[1]};${1 + ((Number(modified[2]) - 1) | 2)}${modified[3]}`;
  else if (page && ['2', '3', '5', '6'].includes(page[1])) result = `\x1b[${page[1]};3~`;
  else if (data.length === 1) result = '\x1b' + data;
  else return data;
  setTermAlt(false);
  return result;
}

function setTermCtrl(on) {
  T.ctrlArmed = !!on;
  $('#termpane').classList.toggle('ctrl-locked', T.ctrlArmed);
  const b = $('[data-term-modifier="ctrl"]');
  if (b) {
    b.classList.toggle('on', T.ctrlArmed);
    b.setAttribute('aria-pressed', String(T.ctrlArmed));
  }
}

/** 把 Ctrl 修饰的单个 ASCII 键转换为终端控制字节。多字符粘贴和中文不改写。 */
function applyTermCtrl(data) {
  if (!T.ctrlArmed) return data;
  // focus-events、鼠标和粘贴都会产生多字节数据，它们不是用户要修饰的“下一键”。
  if (data.length !== 1) return data;
  setTermCtrl(false);
  const code = data.charCodeAt(0);
  if ((code >= 64 && code <= 95) || (code >= 97 && code <= 122)) {
    return String.fromCharCode(code & 31);
  }
  const aliases = { ' ': 0, '2': 0, '3': 27, '4': 28, '5': 29, '6': 30, '7': 31, '8': 127, '?': 127 };
  return Object.hasOwn(aliases, data) ? String.fromCharCode(aliases[data]) : data;
}

$('.term-keys').onclick = e => {
  const modifier = e.target.closest('[data-term-modifier]');
  if (modifier) {
    if (modifier.dataset.termModifier === 'shift') {
      setTermShiftSelection(!T.shiftSelect);
      return; // Selecting output must not focus the CLI or raise its keyboard.
    }
    if (modifier.dataset.termModifier === 'alt') setTermAlt(!T.altArmed);
    else setTermCtrl(!T.ctrlArmed);
    T.term?.focus();
    return;
  }
  const b = e.target.closest('[data-term-key]');
  if (!b) return;
  let key = T.ctrlArmed ? `C-${b.dataset.termKey}` : b.dataset.termKey;
  if (T.altArmed || T.shiftSelect) {
    const navigation = {Up:'A', Down:'B', Right:'C', Left:'D'};
    const final = navigation[b.dataset.termKey];
    const m = 1 + (T.shiftSelect ? 1 : 0) + (T.altArmed ? 2 : 0) + (T.ctrlArmed ? 4 : 0);
    if (final) key = `\x1b[1;${m}${final}`;
    else if (['PPage', 'NPage'].includes(b.dataset.termKey)) {
      key = `\x1b[${b.dataset.termKey === 'PPage' ? 5 : 6};${m}~`;
    } else if (T.shiftSelect && b.dataset.termKey === 'Tab') key = '\x1b[Z';
    else if (T.altArmed) key = `M-${key}`;
  }
  setTermShiftSelection(false);
  setTermAlt(false);
  setTermCtrl(false);
  sendToSession(null, [key]);
  T.term?.focus();
};

// ---- 高度拖动 ----
let tdrag = false;
let tdragPointer = null;
let tdragTopSnap = 48;
$('#tgrip').addEventListener('pointerdown', e => {
  tdrag = true;
  tdragPointer = e.pointerId;
  const composer = $('#composer');
  tdragTopSnap = Math.max(48, composer.offsetHeight || 0);
  e.currentTarget.setPointerCapture?.(e.pointerId);
  document.body.classList.add('dragging-v');
  e.preventDefault();
});
document.addEventListener('pointermove', e => {
  if (!tdrag || e.pointerId !== tdragPointer) return;
  const right = $('#right');
  const top = right.getBoundingClientRect().top;
  const y = Math.max(0, Math.min(right.clientHeight, e.clientY - top));
  const h = right.clientHeight - y;
  if (h <= 32) {
    T.mode = 'collapsed';
  } else if (y <= tdragTopSnap) {
    T.mode = 'full';
  } else {
    T.mode = 'normal';
    T.height = Math.round(h);
  }
  layoutTermPane();
});
function finishTermDrag(e) {
  if (!tdrag || e.pointerId !== tdragPointer) return;
  tdrag = false;
  tdragPointer = null;
  document.body.classList.remove('dragging-v');
  store.set('termh', T.height);
  store.set('termmode', T.mode);
  rememberTermLayout();
  renderTakeoverBtn();
  fitTerm();
  SdkView.selectMode(T.uid, null, T.mode === 'collapsed' ? 'chat' : 'terminal');
}
document.addEventListener('pointerup', finishTermDrag);
document.addEventListener('pointercancel', finishTermDrag);

// 移动浏览器锁屏后常保留一个 readyState=OPEN 的僵尸 WebSocket。进入后台时主动
// 放弃这条传输，回到前台/pageshow/网络恢复时重新 attach；tmux 进程不会受影响。
let termWasBackgrounded = false;
function backgroundTerm() {
  termWasBackgrounded = true;
  for (const view of T.views.values()) {
    view.resumeFocus = !!document.activeElement && view.host.contains(document.activeElement);
  }
  suspendTerm();
}
function foregroundTerm(force = false) {
  if (SessionDockNetwork.paused) return;
  if (document.hidden || (!force && !termWasBackgrounded)) return;
  termWasBackgrounded = false;
  for (const view of T.views.values()) {
    if (view.resumeFocus) requestTermFocus(view, document.body);
    view.resumeFocus = false;
    if (!view.finalScreen) reconnectTerm(view);
  }
}
document.addEventListener('visibilitychange', () => {
  if (document.hidden) backgroundTerm();
  else { foregroundTerm(); pollComposerInput(); if (composerUid) followServerDraft(composerUid); }
});
addEventListener('focus', () => { pollComposerInput(); if (composerUid) followServerDraft(composerUid); });
addEventListener('pagehide', backgroundTerm);
addEventListener('pageshow', e => foregroundTerm(e.persisted));
addEventListener('online', () => foregroundTerm(true));
addEventListener('sessiondock-network-paused', backgroundTerm);
addEventListener('sessiondock-network-resumed', () => {
  foregroundTerm(true);
  void loadTermList();
  void recoverComposerDrafts();
  void pollComposerInput();
  if (composerUid) void followServerDraft(composerUid);
});

// Native/global process discovery and managed terminal transport are independent
// server capabilities. The live poll normally refreshes this list; do not
// lose discovery of new/replacement hosts just because the server keeps live:false.
async function pollTermList() {
  if (!SessionDockCapabilities.allows('terminal') || SessionDockCapabilities.allows('live')) return;
  try {
    if (!document.hidden) await loadTermList();
  } catch { /* Keep the next observation available after a render/network error. */ }
  finally { setTimeout(pollTermList, 3000); }
}


function bootTerm() {
  if (!T.listRequest && !(T.listLoaded && T.listLoadedAt && performance.now() - T.listLoadedAt < 2000)) {
    loadTermList();
  }
  if (SessionDockCapabilities.allows('terminal') && !SessionDockCapabilities.allows('live'))
    setTimeout(pollTermList, 3000);
}
