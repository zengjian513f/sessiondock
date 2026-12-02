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
addEventListener('resize', () => { layoutTermPane(); fitTerm(); });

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
    T.codex_sdk = (data.codex_sdk ?? SessionDockCapabilities.config.codex_sdk) === true;
    T.native_sdks = data.native_sdks || SessionDockCapabilities.config.native_sdks || {};
    T.bug_report = data.bug_report === true;
    T.bug_report_worker = data.bug_report_worker === true;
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
      const row = (saved.record_id ? T.pending : T.list).find(row => row.name === name);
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

async function post(url, body, {timeoutMs = 0} = {}) {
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
    return data;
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
    throw error;
  } finally {
    deadline?.clear();
  }
}

// ---------------------------------------------------------------- 缺陷报告
let bugReportToastTimer = 0;

function bugReportWorkerEnabled() {
  return HUB_MODE ? Nodes.capabilities[bugReportNode()]?.bug_report_worker === true
    : SessionDockCapabilities.config.bug_report_worker === true;
}
function syncBugReportAvailability() {
  for (const button of document.querySelectorAll('[data-report-bug]')) button.hidden = !bugReportsEnabled();
  if (typeof layoutHeader === 'function') layoutHeader();
}
syncBugReportAvailability();

// 报告与新建会话共用客户端选项，两个表单各自保留选择。
for (const input of document.querySelectorAll('#new-session-form input[name="new-source"]:not([value="shell"])')) {
  const label = input.closest('label').cloneNode(true);
  label.querySelector('input').name = 'bug-report-source';
  $('#bug-report-source').append(label);
}

function bugReportSource() {
  return $('#bug-report-source input:checked')?.value || 'codex';
}

// 与新建会话一样，AI CLI 都可以做处理会话；记住上次的选择，处理机器上
// 缺少的命令置灰（中央站下按所选机器的能力表，单机按本机）。
function syncBugReportSources() {
  const worker = bugReportWorkerEnabled();
  $('#bug-report-source').hidden = !worker;
  $('#bug-report-form .new-choice').hidden = !worker;
  $('#bug-report-go').textContent = worker ? '发送'
    : ($('#bug-report-type input:checked')?.value === 'feature' ? '保存需求' : '保存诊断');
  const remembered = store.get('bugReportSource', 'codex');
  let checked = null;
  for (const input of $('#bug-report-source').querySelectorAll('input')) {
    const missing = input.value === 'codebuddy' && agentStartMode(input.value) === 'sdk'
      ? 'CodeBuddy SDK 不支持报告会话改名，请在设置中选择 CLI。'
      : agentStartUnavailable(input.value, bugReportNode());
    input.disabled = !!missing;
    input.title = missing || '';
    input.closest('label').title = missing || SOURCES[input.value].name;
    if (input.value === remembered && !missing) checked = input;
  }
  const fallback = checked || [...$('#bug-report-source').querySelectorAll('input')]
    .find(input => !input.disabled);
  if (fallback) fallback.checked = true;
}

// 处理会话的机器下拉与新建会话一样列出全部机器。报告只有一份：还有没发出
// 的草稿时回到草稿所在的机器；否则默认选问题所在的机器（当前会话的机器），
// 其次上次的选择，再次唯一筛选中的机器。
function prepareBugReportNode() {
  if (!HUB_MODE) return;
  const select = $('#bug-report-node');
  const origin = bugReportOriginNode();
  const selected = selectedNodeIds();
  const drafted = store.get('bugReportDraftNode', '');
  const preferred = [drafted, origin, store.get('bugReportNode', ''),
    selected.length === 1 ? selected[0] : ''].filter(Boolean);
  select.replaceChildren();
  for (const n of Nodes.list) {
    const option = document.createElement('option');
    option.value = n.id;
    const reason = reportNodeReason(n);
    option.textContent = reason ? `${n.name}（${reason}）` : n.name;
    option.disabled = !!reason;
    select.appendChild(option);
  }
  const usable = id => [...select.options].some(o => o.value === id && !o.disabled);
  select.value = preferred.find(usable) || [...select.options].find(o => !o.disabled)?.value || '';
  $('#bug-report-node-label').hidden = false;
  const draftNode = Nodes.list.find(n => n.id === drafted);
  if (draftNode && select.value !== drafted) {
    $('#bug-report-error').textContent =
      `${draftNode.name} ${reportNodeReason(draftNode)}，上面没发出的报告草稿要等它恢复后才能打开`;
  }
}

// 记下正写着未发送内容的那份报告草稿在哪台机器上；清空或发出后忘掉。
function noteBugReportDraftNode() {
  const node = nodeOf(BUG_REPORT_DRAFT_UID), draft = composerDrafts.get(BUG_REPORT_DRAFT_UID);
  if (!node || !draft || draft.loading) return;
  if (draft.text.trim() || draft.quotes.length || draft.attachments.length) {
    store.set('bugReportDraftNode', node);
  } else if (store.get('bugReportDraftNode', '') === node) {
    store.set('bugReportDraftNode', '');
  }
}

function bugReportNodeName(id = bugReportNode()) {
  return HUB_MODE ? Nodes.list.find(n => n.id === id)?.name || '' : '';
}

function showBugReportToast(report, worker, reportType = 'bug') {
  const toast = $('#bug-report-toast');
  clearTimeout(bugReportToastTimer);
  toast.replaceChildren();
  const text = document.createElement('span');
  const label = SOURCES[worker?.source]?.name || '处理';
  const where = worker?.node_name ? `到 ${worker.node_name}` : '';
  text.textContent = worker ? `${report} 已保存${where}，${label} 处理会话正在启动` : `${report} ${reportType === 'feature' ? '需求' : '诊断'}已保存`;
  const dismiss = () => {
    clearTimeout(bugReportToastTimer);
    toast.classList.add('hidden');
  };
  const open = document.createElement('button');
  open.type = 'button';
  open.className = 'btn primary';
  open.textContent = '打开';
  open.onclick = async () => {
    dismiss();
    await loadTermList();
    if (worker.mode === 'sdk') {
      if (worker.session) T.sdkSessions = [...T.sdkSessions.filter(row => row.uid !== worker.uid), worker.session];
      await refreshLive(true);
      await openSession(worker.uid);
      SessionContentView.open('sdk', worker.uid, null);
      return;
    }
    const pending = (T.pending || []).find(item => item.name === worker.name) || worker;
    await openPendingSession(pending);
  };
  const ignore = document.createElement('button');
  ignore.type = 'button';
  ignore.className = 'btn';
  ignore.textContent = '忽略';
  ignore.title = worker ? '关闭通知，处理会话继续运行' : '关闭通知';
  ignore.onclick = dismiss;
  const head = document.createElement('div');
  head.className = 'app-float-head';
  const title = document.createElement('strong');
  title.textContent = '报告已提交';
  head.appendChild(title);
  const actions = document.createElement('div');
  actions.className = 'app-float-actions';
  actions.append(ignore);
  if (worker) actions.append(open);
  toast.append(head, text, actions);
  toast.classList.remove('hidden');
  bugReportToastTimer = setTimeout(dismiss, 20000);
}

// 报告框的附件复用对话输入框那一套：同样的选择菜单、粘贴/拖放、[附件N]
// 引用，以及同一个上传接口。处理会话的 cwd 固定为仓库根目录，因此上传
// 先流式暂存到服务端私有目录，点击发送后才发布到仓库 sessiondock_attachments/。
// newComposerDraft 定义在下方的对话输入框段落，只能在运行时按需创建。
let BUG_REPORT_DRAFT_UID = '';
function bindBugReportDraft() {
  const node=bugReportNode();
  const key='reportDraftId.' + node;
  let id=store.get(key,'');
  if (!id) {id=crypto.randomUUID(); store.set(key,id);}
  BUG_REPORT_DRAFT_UID='report:' + (HUB_MODE ? node + '~' : '') + id;
}
let bugReportSending = false;
const bugReportDraftObject = () => composerDraft(BUG_REPORT_DRAFT_UID);

/** 下拉选的是跑处理会话的机器，不是另一份报告：正在写的描述、引用和附件
 *  跟着这次选择走，切换机器不清空输入框。服务端存储仍按机器分（附件的字节
 *  暂存在处理机器上），所以这里把内容搬到新机器的草稿上，再把原机器那份清
 *  空；目标机器上已有的服务端草稿由 hydrate 的早期编辑合并规则接上，两边
 *  都不丢。本页仍握着 File 的附件在新机器上重新暂存，原机器的暂存字节随
 *  清空后的草稿释放；重开页面后只剩服务端引用的卡片没有字节可重传，留在
 *  原机器的草稿里并在对话框上说明。返回要显示的提示文案。 */
function carryBugReportDraft(fromUid, toUid) {
  if (!fromUid || !toUid || fromUid === toUid || bugReportSending) return '';
  const from = composerDrafts.get(composerDraftOwner(fromUid));
  if (!from || from.handedOffSession) return '';
  const moving = from.attachments.filter(item => item.file instanceof Blob);
  const stranded = from.attachments.length - moving.length;
  if (!from.text && !from.quotes.length && !moving.length) return '';
  const to = composerDraft(toUid);
  if (!to) return '';
  const node = bugReportNode();
  to.text = to.text ? to.text + '\n' + from.text : from.text;
  to.quotes = [...to.quotes, ...from.quotes];
  to.attachments = [...to.attachments, ...moving];
  to.nextAttachmentNumber = Math.max(to.nextAttachmentNumber || 1, from.nextAttachmentNumber || 1);
  ensureComposerAttachmentNumbers(to);
  for (const field of ['sdkSubmission','requestId','requestText','report_prompt','report_text','continuation_title']) {
    delete to[field]; delete from[field];
  }
  from.attachments = from.attachments.filter(item => !moving.includes(item));
  from.text = ''; from.quotes = [];
  if (!from.attachments.length) from.nextAttachmentNumber = 1;
  const saved = persistComposerDraft(fromUid);
  for (const item of moving) {
    // 原机器上的暂存字节随清空后的草稿释放；新机器要的是一份新的上传。
    const previous = item.uploaded;
    if (item.cancelUpload) item.cancelUpload();
    item.uploaded = null; item.status = ''; item.error = '';
    discardStagedAttachment({uploaded: previous}, saved);
    const restage = () => {
      if (!to.attachments.includes(item)) return;
      // 被取消前已经落地的上传仍会写回 uploaded，再清一次才会重新暂存。
      if (item.uploaded) discardStagedAttachment(item, saved);
      item.uploaded = null; item.status = ''; item.error = '';
      stageComposerAttachment(item, toUid, {node, render: renderBugReportItems});
    };
    (item.staging || Promise.resolve()).then(restage, restage);
  }
  persistComposerDraft(toUid);
  if (!stranded) return '';
  const where = bugReportNodeName(nodeOf(fromUid)) || '原机器';
  return `${stranded} 个附件的文件只暂存在${where}，已留在那台机器的草稿里；`
    + '要随这份报告一起提交，请重新选择文件。';
}

function renderBugReportItems() {
  renderAttachmentCards($('#bug-report-items'), bugReportDraftObject().attachments, {
    uid: BUG_REPORT_DRAFT_UID, render: renderBugReportItems,
    disabled: bugReportSending,
    onInsert: number => insertComposerReference(number, $('#bug-report-description')),
    onRetry: attachment => stageComposerAttachment(attachment, BUG_REPORT_DRAFT_UID,
      {node: bugReportNode(), render: renderBugReportItems}),
    onRemove: id => {
      if (bugReportSending) return;
      const removed = removeDraftAttachment(bugReportDraftObject(), id);
      discardStagedAttachment(removed, persistComposerDraft(BUG_REPORT_DRAFT_UID));
      renderBugReportItems();
    },
  });
  renderSavedComposerInputs($('#bug-report-items'), bugReportDraftObject(), BUG_REPORT_DRAFT_UID);
  $('#bug-report-description').disabled = bugReportSending || !!bugReportDraftObject().loading;
  $('#bug-report-add').disabled = bugReportSending || !!bugReportDraftObject().loading;
  // 发送中换机器会把正在提交的内容搬走；锁住下拉直到这一次提交结束。
  $('#bug-report-node').disabled = bugReportSending;
}

function addBugReportFiles(files) {
  const draft = bugReportDraftObject();
  const before = new Set(draft.attachments);
  addDraftFiles(draft, files);
  persistComposerDraft(BUG_REPORT_DRAFT_UID);
  for (const attachment of draft.attachments) {
    if (!before.has(attachment)) {
      stageComposerAttachment(attachment, BUG_REPORT_DRAFT_UID, {node: bugReportNode(), render: renderBugReportItems});
    }
  }
  renderBugReportItems();
}

// 处理会话（以及报告、附件）落在下拉里选中的机器上。
function bugReportNode() {
  return HUB_MODE ? $('#bug-report-node').value || '' : '';
}

// 问题所在的机器：当前会话的机器；没有会话时取唯一筛选中的机器；筛选着
// 多台机器又没选会话时说不清是哪台，按处理机器本身算。
function bugReportOriginNode() {
  if (!HUB_MODE) return '';
  const fromSession = nodeOf(S.sel);
  if (fromSession) return fromSession;
  const candidates = selectedNodeIds();
  return candidates.length === 1 ? candidates[0] : '';
}

// 报告里注明的问题机器；单机模式由服务端填主机名。
function bugReportOrigin(workerNode) {
  const uid = S.sel || '';
  if (!HUB_MODE) return {uid};
  const nodeId = bugReportOriginNode() || workerNode;
  return {node_id: nodeId, node_name: bugReportNodeName(nodeId), uid};
}

function reportNodeReason(node) {
  return nodePickerReason(node, Nodes.capabilities[node.id]?.bug_report === true, '未启用报告');
}

function bugReportNodeError(node) {
  if (!HUB_MODE) return '';
  if (!node) return '没有可用的机器：请先在顶部选择一台在线机器或打开一个会话';
  const info = Nodes.list.find(n => n.id === node);
  if (!info) return '所选机器已移除';
  const reason = reportNodeReason(info);
  return reason ? `${info.name} ${reason}，无法在该机器上保存报告；请换一台机器` : '';
}

// 处理机器不是问题机器时，先向问题机器要一份服务端上下文（会话行、发送账本、
// 终端画面、审计窗口），随报告交给处理机器；问题机器离线或抓取失败时不阻断
// 报告，只把原因写进诊断包。
async function captureBugReportContext(originNode, uid, terminalName) {
  try {
    const d = await post('api/bug-report/capture', {
      _node: originNode, uid, terminal_name: terminalName, page_id: TERM_PAGE_ID,
    });
    if (d.error) return {error: d.error};
    return d;
  } catch (failure) {
    return {error: `抓取失败：${failure.message || failure}`};
  }
}

function closeBugReportAttachMenu() {
  $('#bug-report-attach-menu').classList.add('hidden');
  $('#bug-report-form .report-composer').style.removeProperty('padding-top');
  $('#bug-report-add').classList.remove('on');
  $('#bug-report-add').setAttribute('aria-expanded', 'false');
}

async function openBugReportDialog() {
  if (!bugReportsEnabled()) return;
  const dialog = $('#bug-report-dialog');
  // Resolve a partial inventory before choosing the draft's processing node.
  // A failed read can recover while the session remains usable.
  if (HUB_MODE && Nodes.errors.get('term')?.some(error =>
      Nodes.list.some(n => n.id === error.node_id && n.online !== false))) {
    await (T.listRequest || loadTermList());
    if (dialog.open) return;
    if (!Nodes.list.some(n => !reportNodeReason(n))) {
      await appAlert(Nodes.list.map(n => `${n.name}：${reportNodeReason(n)}`).join('\n'));
      return;
    }
  }
  $('#bug-report-type input[value=bug]').checked = true;
  $('#bug-report-error').textContent = '';
  $('#bug-report-go').disabled = typeof staleBuildShown !== 'undefined' && staleBuildShown;
  $('#bug-report-go').textContent = '发送';
  setSendButtonBusy($('#bug-report-go'), '');
  prepareBugReportNode();
  bindBugReportDraft();
  renderBugReportItems();
  $('#bug-report-description').value = bugReportDraftObject().text;
  hydrateComposerDraft(BUG_REPORT_DRAFT_UID).then(async () => {
    const handedOff=bugReportDraftObject().handedOffSession;
    if (handedOff) {
      showBugReportToast(handedOff.report_id,handedOff);
      store.set('reportDraftId.'+bugReportNode(),crypto.randomUUID());bindBugReportDraft();
      await hydrateComposerDraft(BUG_REPORT_DRAFT_UID);
    }
    if (!bugReportSending) {
      $('#bug-report-description').value = bugReportDraftObject().text;
      renderBugReportItems();
      autoGrow($('#bug-report-description'));
    }
  });
  syncBugReportSources();
  modelCatalogs.clear(); // 每次打开都读一遍：CLI 升级或换配置后列表会变
  if (bugReportWorkerEnabled()) BugReportModels.refresh();
  dialog.showModal();
  closeBugReportAttachMenu();
  autoGrow($('#bug-report-description'));
  setTimeout(() => $('#bug-report-description').focus(), 0);
}

// 详情标题栏是动态生成的，使用委托让列表页、普通会话和尚未落盘的
// 新会话共用同一个入口；手机进入详情后列表顶栏会被完整隐藏。
document.addEventListener('click', event => {
  if (!event.target.closest('[data-report-bug]')) return;
  openBugReportDialog();
});
$('#bug-report-node').onchange = () => {
  const previous = BUG_REPORT_DRAFT_UID;
  store.set('bugReportNode', bugReportNode());
  bindBugReportDraft();
  const notice = carryBugReportDraft(previous, BUG_REPORT_DRAFT_UID);
  $('#bug-report-description').value=bugReportDraftObject().text;
  renderBugReportItems();
  hydrateComposerDraft(BUG_REPORT_DRAFT_UID);
  syncBugReportSources();
  if (bugReportWorkerEnabled()) BugReportModels.refresh();
  $('#bug-report-error').textContent = notice;
  autoGrow($('#bug-report-description'));
};
$('#bug-report-type').addEventListener('change', syncBugReportSources);
$('#bug-report-source').addEventListener('change', () => {
  store.set('bugReportSource', bugReportSource());
  if (bugReportWorkerEnabled()) BugReportModels.refresh();
});
$('#bug-report-dialog .modal-close').onclick = () => $('#bug-report-dialog').close();
$('#bug-report-description').addEventListener('input', event => {
  bugReportDraftObject().text = event.target.value;
  persistComposerDraft(BUG_REPORT_DRAFT_UID, {waitForPause: true});
  autoGrow(event.target);
});
// 与 composer 一致：Enter 提交、Shift+Enter 换行；手机上 Enter 始终换行，只用按钮提交。
$('#bug-report-description').addEventListener('keydown', e => {
  if (e.key === 'Enter' && !e.shiftKey && !e.isComposing && !MOBILE.matches) {
    e.preventDefault();
    $('#bug-report-form').requestSubmit();
  }
});
window.addEventListener('resize', () => {
  if ($('#bug-report-dialog').open) autoGrow($('#bug-report-description'));
});
let bugReportBackdropPressed = false;
function bugReportBackdropHit(event) {
  const dialog = $('#bug-report-dialog');
  const rect = dialog.getBoundingClientRect();
  return event.target === dialog && (event.clientX < rect.left || event.clientX >= rect.right
    || event.clientY < rect.top || event.clientY >= rect.bottom);
}
$('#bug-report-dialog').addEventListener('pointerdown', event => {
  bugReportBackdropPressed = event.button === 0 && bugReportBackdropHit(event);
});
$('#bug-report-dialog').addEventListener('pointercancel', () => { bugReportBackdropPressed = false; });
$('#bug-report-dialog').addEventListener('close', () => { bugReportBackdropPressed = false; });
$('#bug-report-dialog').addEventListener('click', event => {
  // A selection dragged from the form to the backdrop also targets the dialog.
  // Dismiss only when the gesture both starts and ends on the actual backdrop.
  const dismiss = bugReportBackdropPressed && bugReportBackdropHit(event);
  bugReportBackdropPressed = false;
  if (dismiss) $('#bug-report-dialog').close();
});
$('#bug-report-add').onclick = event => {
  event.stopPropagation();
  const menu = $('#bug-report-attach-menu');
  const open = menu.classList.toggle('hidden');
  $('#bug-report-add').classList.toggle('on', !open);
  $('#bug-report-add').setAttribute('aria-expanded', String(!open));
  const row = $('#bug-report-form .report-composer');
  if (open) row.style.removeProperty('padding-top');
  else {
    row.style.paddingTop = `${menu.offsetHeight + 7}px`;
    $('#bug-report-add').scrollIntoView({block: 'nearest'});
  }
};
$('#bug-report-attach-menu').onclick = event => {
  const button = event.target.closest('button[data-attach]');
  if (!button) return;
  closeBugReportAttachMenu();
  chooseAttachmentFiles(button.dataset.attach, $('#bug-report-file'), addBugReportFiles);
};
$('#bug-report-file').onchange = event => {
  addBugReportFiles([...event.target.files]);
  event.target.value = '';
};
$('#bug-report-dialog').addEventListener('click', event => {
  if (!event.target.closest('#bug-report-dialog .attach-picker')) closeBugReportAttachMenu();
});
// 截图通常来自系统剪贴板；粘贴落在描述框或对话框内任意位置都接收。
$('#bug-report-form').addEventListener('paste', event => pasteAttachmentFiles(event, addBugReportFiles));
bindFileDrop($('#bug-report-form'), addBugReportFiles);

function setSendButtonBusy(button, label) {
  if (!button) return;
  button.setAttribute('aria-busy', label ? 'true' : 'false');
  if (label) button.setAttribute('aria-label', label);
  else button.removeAttribute('aria-label');
}

function completeBugReportSubmission(data,node) {
  const oldUid=BUG_REPORT_DRAFT_UID,draft=composerDrafts.get(oldUid);
  if (draft) {
    for (const item of draft.attachments) if (item.preview) URL.revokeObjectURL(item.preview);
    composerSaveQueues.delete(draft);composerPendingSaves.delete(draft);composerSaving.delete(draft);
  }
  composerDrafts.delete(oldUid);composerHydrations.delete(oldUid);
  if (store.get('bugReportDraftNode', '') === node) store.set('bugReportDraftNode', '');
  store.set('reportDraftId.'+node,crypto.randomUUID());bindBugReportDraft();
  $('#bug-report-description').value='';
  showBugReportToast(data.report_id,data.worker,data.report_type);$('#bug-report-dialog').close();
  void loadTermList();
}

$('#bug-report-form').onsubmit = async event => {
  event.preventDefault();
  if (bugReportSending) return;
  const report_type = $('#bug-report-type input:checked').value;
  const reportText = $('#bug-report-description').value;
  const description = reportText.trim();
  const error = $('#bug-report-error');
  if (!description) {
    error.textContent = '请先描述遇到的问题';
    $('#bug-report-description').focus();
    return;
  }
  const button = $('#bug-report-go');
  const attachments = [...bugReportDraftObject().attachments];
  const node = bugReportNode();
  const nodeError = bugReportNodeError(node);
  if (nodeError) {
    error.textContent = nodeError;
    return;
  }
  const origin = bugReportOrigin(node);
  const remote = HUB_MODE && !!origin.node_id && origin.node_id !== node;
  const source = bugReportSource();
  const choice = {...(bugReportWorkerEnabled() ? BugReportModels.choice() : {}), mode: agentStartMode(source)};
  if (typeof staleBuildShown !== 'undefined' && staleBuildShown) {
    error.textContent = '页面已更新，请重新加载后再提交';
    return;
  }
  bugReportSending = true;
  button.disabled = true;
  setSendButtonBusy(button, '发送中');
  $('#bug-report-add').disabled = true;
  error.textContent = '';
  renderBugReportItems();
  const snapshot = report_type === 'feature' ? null : browserStateSnapshot('bug-report');
  browserAuditEvent('bug_report.requested', {
    ...(snapshot?.data || {}), report_type, attachments: attachments.length,
    worker_node: node, origin_node: origin.node_id || '', remote,
  });
  try {
    bugReportDraftObject().text = reportText;
    await hydrateComposerDraft(BUG_REPORT_DRAFT_UID);
    const pending=bugReportDraftObject();
    const priorPayload=JSON.stringify({description,report_type,source,...choice,
      attachments:attachments.map(a=>({upload_id:a.uploaded?.upload_id,number:a.number})),origin});
    if (pending.requestId && pending.requestText===priorPayload) {
      const previous=await priorComposerSubmission(BUG_REPORT_DRAFT_UID,pending.requestId,true);
      if (previous?.report_id) {completeBugReportSubmission(previous,node);return;}
    }
    if (!await persistComposerDraft(BUG_REPORT_DRAFT_UID)) throw new Error(bugReportDraftObject().storageError || '报告草稿保存失败');
    // 与对话发送一致：同一批附件共用一个编号目录，失败的附件保留在卡片上重试。
    const uploaded = [];
    let attachmentId = null;
    for (let i = 0; i < attachments.length; i++) {
      setSendButtonBusy(button, `上传 ${i + 1}/${attachments.length}`);
      if (attachments[i].staging) {
        await attachments[i].staging;
        if (attachments[i].uploadCancelled) throw new Error('附件上传已取消；输入已保留。');
      }
      const result = await uploadComposerAttachment(
        attachments[i], BUG_REPORT_DRAFT_UID, attachmentId, { node, render: renderBugReportItems });
      attachmentId ||= result.attachment_id;
      uploaded.push({upload_id:result.upload_id,number:attachments[i].number});
    }
    const terminalName = takenOver(S.sel) || (T.uid === S.sel ? T.name : '') || '';
    let captured = null;
    if (remote && report_type !== 'feature') {
      setSendButtonBusy(button, '抓取中');
      captured = await captureBugReportContext(origin.node_id, S.sel || '', terminalName);
    }
    setSendButtonBusy(button, '提交中');
    store.set('bugReportSource', source);
    const reportDraft=bugReportDraftObject();
    const requestText=JSON.stringify({description,report_type,source,...choice,attachments:uploaded,origin});
    if (reportDraft.requestText!==requestText || !reportDraft.requestId) {
      reportDraft.requestText=requestText;reportDraft.requestId=crypto.randomUUID();
    }
    if (!await persistComposerDraft(BUG_REPORT_DRAFT_UID)) throw new Error(reportDraft.storageError || '报告草稿保存失败');
    // 远端抓取时会话与终端引用不再随请求下发：中央站要求 uid 与 _node 指向
    // 同一台机器，问题会话的引用改由 origin.uid 与 captured 携带。
    const d = await post('api/bug-report', {
      ...(HUB_MODE ? {_node: node} : {}),
      draft_uid:BUG_REPORT_DRAFT_UID,draft_revision:reportDraft.revision,request_id:reportDraft.requestId,
      description, report_type, uid: remote ? '' : (S.sel || ''), page_id: TERM_PAGE_ID, source, ...choice,
      ...(report_type === 'feature' ? {} : {terminal_name: remote ? '' : terminalName, snapshot}),
      attachments: uploaded,
      origin, ...(captured ? {captured} : {}),
      cols: Math.max(80, T.term?.cols || 120), rows: Math.max(24, T.term?.rows || 36),
    });
    if (d.error) {
      error.textContent = d.error;
      return;
    }
    completeBugReportSubmission(d,node);
  } catch (failure) {
    error.textContent = `提交失败：${failure.message || failure}`;
  } finally {
    bugReportSending = false;
    button.disabled = false;
    setSendButtonBusy(button, '');
    $('#bug-report-add').disabled = false;
    renderBugReportItems();
  }
};

// ---------------------------------------------------------------- 新建会话
function suggestedSessionDir(cwd) {
  const path = String(cwd || '').replace(/\/+$/, '') || '/';
  // CLI/SDK 经常在这些易失根目录里生成一次性测试会话。它们仍属于会话
  // 历史，但不该因一次自动任务污染“最近使用”的新建目录建议。
  return path.startsWith('/') && !['/tmp', '/var/tmp', '/dev/shm'].some(
    root => path === root || path.startsWith(root + '/'));
}

function commonSessionDirs(includeOtherNodes = false) {
  const dirs = new Map();
  for (const s of S.sessions) {
    if (s.nest_parent?.sid || s.agent_id) continue;
    if (HUB_MODE && !includeOtherNodes && s.node_id !== newNodeId()) continue;
    const cwd = String(s.cwd || '');
    if (!suggestedSessionDir(cwd)) continue;
    const row = dirs.get(cwd) || { cwd, count: 0, updated: '' };
    row.count++;
    if ((s.updated || '') > row.updated) row.updated = s.updated || '';
    dirs.set(cwd, row);
  }
  const keys = includeOtherNodes && HUB_MODE
    ? [...new Set([newDirsKey(), ...Nodes.machines.map(node => 'newDirs.' + node.id)])]
    : [newDirsKey()];
  for (const key of keys) {
    for (const [i, cwd] of store.get(key, []).entries()) {
      if (!cwd?.startsWith('/')) continue;
      const row = dirs.get(cwd) || { cwd, count: 0, updated: '' };
      row.recent = Math.max(row.recent || 0, 20 - i);
      dirs.set(cwd, row);
    }
  }
  const home = newNodeCapabilities().home;
  if (home && !dirs.has(home)) dirs.set(home, { cwd: home, count: 0, updated: '' });
  return [...dirs.values()].sort((a, b) =>
    (b.recent || 0) - (a.recent || 0) || b.count - a.count
    || b.updated.localeCompare(a.updated) || a.cwd.localeCompare(b.cwd));
}

function currentSessionCwd() {
  return S.sessions.find(row => row.uid === S.sel)?.cwd
    || T.pending.find(row => pendingUid(row.name) === S.sel)?.cwd || '';
}

// 当前会话目录与其他机器的候选须先确认存在；沿用普通最近/常用排序。
// 每次打开或切换机器重新检查，过期响应不能覆盖新的目录列表。
let commonCwdRun = 0;
async function loadSharedCwdOptions() {
  const run = ++commonCwdRun, node = newNodeId();
  const canCheck = newNodeCapabilities().enabled
    && SessionDockCapabilities.allows('terminal_complete_dir');
  const selectedKey = cwdPathKey(currentSessionCwd());
  const known = new Set(cwdCompletion.common.map(row => cwdPathKey(row.cwd))
    .filter(key => key !== selectedKey));
  const candidates = canCheck ? commonSessionDirs(true) : cwdCompletion.common;
  const pending = canCheck ? candidates.filter(row => !known.has(cwdPathKey(row.cwd))) : [];
  const current = () => run === commonCwdRun && node === newNodeId()
    && $('#new-session-dialog').open;
  // 一次检查整批路径，不能把每个历史目录都变成一次跨机器补全请求。
  // 即使没有待检查路径，也等打开弹窗的同步步骤完成后再检查 current()。
  const existing = await (pending.length
    ? newNodeExistingDirs(pending.map(row => row.cwd), node) : []);
  for (const path of existing) {
    known.add(cwdPathKey(path));
  }
  if (!current()) return;
  cwdCompletion.common = canCheck
    ? candidates.filter(row => known.has(cwdPathKey(row.cwd))) : candidates;
  cwdCompletion.commonLoading = false;
  if (!$('#new-cwd-picker').hidden) {
    // 打开时即使继承了目录，也保持推荐列表；只有用户输入才切到匹配。
    if (cwdCompletion.mode === 'common') renderCommonCwdOptions();
    else scheduleCwdCompletions();
  }
}

const CWD_COMPLETION_DELAY = 120;
const cwdCompletion = {
  timer: null, abort: null, sequence: 0,
  rows: [], completions: [], forValue: '', active: -1, mode: 'common', common: [], commonLoading: false,
};

function canCompleteCwd(value) {
  const path = String(value || '').trim();
  return path.startsWith('/') || path === '~' || path.startsWith('~/');
}

function cancelCwdCompletionRequest() {
  if (cwdCompletion.timer) clearTimeout(cwdCompletion.timer);
  cwdCompletion.timer = null;
  cwdCompletion.abort?.abort();
  cwdCompletion.abort = null;
  cwdCompletion.sequence++;
}

function closeCwdPicker() {
  const input = $('#new-cwd'), picker = $('#new-cwd-picker');
  cancelCwdCompletionRequest();
  cwdCompletion.rows = [];
  cwdCompletion.completions = [];
  cwdCompletion.forValue = '';
  cwdCompletion.active = -1;
  $('#new-cwd-options').replaceChildren();
  picker.hidden = true;
  input.setAttribute('aria-expanded', 'false');
  input.removeAttribute('aria-activedescendant');
}

function cwdOption(path, meta = '', kind = 'recent') {
  return { path: String(path || ''), meta: String(meta || ''), kind };
}

function cwdPathKey(path) {
  const value = String(path || '');
  return value === '/' ? value : value.replace(/\/+$/, '');
}

function matchingRecentCwdOptions(value = '') {
  const query = String(value || '').trim().toLocaleLowerCase();
  return cwdCompletion.common
    .filter(row => !query || String(row.cwd || '').toLocaleLowerCase().includes(query))
    .map(row => cwdOption(row.cwd, row.count ? `${row.count} 个会话` : '', 'recent'));
}

function renderCwdOptions(value, recentRows, completionRows = [], completionNote = '') {
  const input = $('#new-cwd'), picker = $('#new-cwd-picker');
  const box = $('#new-cwd-options');
  const rawRecent = recentRows.map(row => typeof row === 'string'
    ? cwdOption(row, '', 'recent') : row);
  const rawCompletions = completionRows.map(row => typeof row === 'string'
    ? cwdOption(row, '', 'completion') : row);
  const completionFirst = String(value || '').startsWith('/');
  const seen = new Set();
  const unique = rows => rows.filter(row => {
    const key = cwdPathKey(row.path);
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });
  const completions = completionFirst ? unique(rawCompletions) : [];
  // 本机候选与跨机检查结果一起呈现，避免先显示一版再插入、重排。
  const recent = unique(cwdCompletion.commonLoading ? [] : rawRecent);
  if (!completionFirst) completions.push(...unique(rawCompletions));
  const options = completionFirst
    ? [...completions, ...recent] : [...recent, ...completions];
  cwdCompletion.mode = value ? 'matching' : 'common';
  cwdCompletion.rows = options.map(row => row.path);
  // recent 与建议中的同一路径只画一次，但它仍是文件系统补全候选；
  // Tab 计算公共前缀时不能因为视觉去重而把它漏掉。
  cwdCompletion.completions = rawCompletions.map(row => row.path);
  cwdCompletion.forValue = value;
  cwdCompletion.active = -1;
  box.replaceChildren();
  box.setAttribute('aria-busy', String(cwdCompletion.commonLoading));
  $('#new-cwd-options-title').textContent = value ? '匹配目录' : '最近使用';
  picker.hidden = false;

  const section = label => {
    const heading = document.createElement('div');
    heading.className = 'new-cwd-section';
    heading.setAttribute('role', 'presentation');
    heading.textContent = label;
    box.appendChild(heading);
  };
  const note = message => {
    const messageNode = document.createElement('div');
    messageNode.className = 'new-cwd-empty';
    messageNode.textContent = message;
    box.appendChild(messageNode);
  };
  const addOption = ({path, meta, kind}, index) => {
    const option = document.createElement('button');
    option.type = 'button';
    option.id = `new-cwd-option-${index}`;
    option.className = 'new-cwd-option';
    option.dataset.cwdKind = kind;
    option.dataset.cwdOption = String(index);
    option.setAttribute('role', 'option');
    option.setAttribute('aria-selected', 'false');
    option.title = path;
    const label = document.createElement('span');
    label.className = 'new-cwd-option-path';
    label.textContent = path;
    option.appendChild(label);
    if (meta) {
      const detail = document.createElement('span');
      detail.className = 'new-cwd-option-meta';
      detail.textContent = meta;
      option.appendChild(detail);
    }
    box.appendChild(option);
  };

  if (!value) {
    recent.forEach(addOption);
    if (!recent.length) note(cwdCompletion.commonLoading ? '正在读取目录…' : '还没有使用过的目录');
  } else {
    let offset = 0;
    const addGroup = (label, rows, empty = '') => {
      if (!rows.length && !empty) return;
      section(label);
      rows.forEach((row, index) => addOption(row, offset + index));
      offset += rows.length;
      if (!rows.length && empty) note(empty);
    };
    if (completionFirst) {
      addGroup('补全建议', completions, completionNote);
      addGroup('最近匹配', recent, cwdCompletion.commonLoading ? '正在读取目录…' : '');
    } else {
      addGroup('最近匹配', recent, cwdCompletion.commonLoading ? '正在读取目录…' : '');
      addGroup('补全建议', completions, completionNote);
    }
    if (!recent.length && !completions.length && !completionNote && !cwdCompletion.commonLoading) note('没有匹配的目录');
  }
  input.setAttribute('aria-expanded', 'true');
  input.removeAttribute('aria-activedescendant');
  $('#new-cwd-completion-status').textContent = options.length
    ? (value ? `${recent.length} 个最近匹配，${completions.length} 个补全建议`
             : `${recent.length} 个最近目录`)
    : (cwdCompletion.commonLoading ? '正在读取目录…' : completionNote || '没有匹配的目录');
}

function renderCommonCwdOptions() {
  renderCwdOptions('', matchingRecentCwdOptions());
}

function setCwdCompletionActive(step) {
  const rows = cwdCompletion.rows;
  if (!rows.length) return;
  const old = cwdCompletion.active;
  const next = old < 0
    ? (step > 0 ? 0 : rows.length - 1)
    : (old + step + rows.length) % rows.length;
  cwdCompletion.active = next;
  const options = [...$('#new-cwd-options').querySelectorAll('[data-cwd-option]')];
  options.forEach((option, index) => {
    const active = index === next;
    option.classList.toggle('active', active);
    option.setAttribute('aria-selected', String(active));
  });
  const option = options[next];
  $('#new-cwd').setAttribute('aria-activedescendant', option.id);
  option.scrollIntoView({ block: 'nearest' });
}

function setCwdValue(value, refresh = true) {
  const input = $('#new-cwd');
  newCwdCheck++;
  input.value = value;
  $('#new-session-error').textContent = '';
  input.focus();
  input.setSelectionRange(value.length, value.length);
  if (refresh) scheduleCwdCompletions();
}

function longestCommonPrefix(values) {
  if (!values.length) return '';
  let prefix = values[0];
  for (const value of values.slice(1)) {
    let i = 0;
    while (i < prefix.length && i < value.length && prefix[i] === value[i]) i++;
    prefix = prefix.slice(0, i);
    if (!prefix) break;
  }
  return prefix;
}

function applyCwdTabCompletion() {
  const input = $('#new-cwd');
  if (!cwdCompletion.rows.length) return;
  if (cwdCompletion.active >= 0) {
    setCwdValue(cwdCompletion.rows[cwdCompletion.active]);
    return;
  }
  const rows = cwdCompletion.completions;
  if (!rows.length) return;
  if (rows.length === 1) {
    setCwdValue(rows[0]);
    return;
  }
  const value = input.value.trim();
  const prefix = longestCommonPrefix(rows);
  if (prefix.length > value.length) {
    setCwdValue(prefix, false);
    cwdCompletion.forValue = prefix;
    $('#new-cwd-completion-status').textContent =
      `已补全公共前缀，仍有 ${rows.length} 个补全建议`;
  }
}

async function loadCwdCompletions(complete = false) {
  cancelCwdCompletionRequest();
  const input = $('#new-cwd');
  const value = input.value.trim();
  const recent = matchingRecentCwdOptions(value);
  if (!SessionDockCapabilities.allows('terminal_complete_dir')) {
    renderCwdOptions(value, recent, [], '请填写已配置白名单中的现有工作目录；不会自动创建目录。');
    return;
  }
  if (!canCompleteCwd(value)) {
    renderCwdOptions(value, recent);
    return;
  }
  const controller = new AbortController();
  const sequence = ++cwdCompletion.sequence;
  cwdCompletion.abort = controller;
  try {
    const params = new URLSearchParams({ path: value });
    const response = await fetch(appUrl(`api/term/complete-dir?${params}`),
      { signal: controller.signal, cache: 'no-store' });
    const data = await response.json();
    if (sequence !== cwdCompletion.sequence || input.value.trim() !== value) return;
    const rows = response.ok && Array.isArray(data.directories)
      ? data.directories.filter(path => typeof path === 'string' && canCompleteCwd(path)).slice(0, 24)
      : [];
    renderCwdOptions(value, recent, rows, response.ok
      ? (rows.length ? '' : '没有补全建议')
      : (data.error || '目录补全暂不可用'));
    if (complete) applyCwdTabCompletion();
  } catch (error) {
    if (error.name !== 'AbortError' && sequence === cwdCompletion.sequence) {
      renderCwdOptions(value, recent, [], '目录补全暂不可用');
    }
  } finally {
    if (cwdCompletion.abort === controller) cwdCompletion.abort = null;
  }
}

function scheduleCwdCompletions() {
  cancelCwdCompletionRequest();
  const value = $('#new-cwd').value.trim();
  if (!value) {
    renderCommonCwdOptions();
    return;
  }
  const recent = matchingRecentCwdOptions(value);
  if (!canCompleteCwd(value)) {
    renderCwdOptions(value, recent);
    return;
  }
  renderCwdOptions(value, recent, [], '正在查找目录…');
  cwdCompletion.timer = setTimeout(() => loadCwdCompletions(false), CWD_COMPLETION_DELAY);
}

// ---- 模型与推理强度选择器：每台机器、每个来源的 CLI 自己的列表 ----
// 新建会话和报告问题各用一个实例（元素 id 前缀不同）。两个控件始终在原位，
// 读取中/不可用时只是禁用并换文字，不改布局。
const MODEL_SEARCH_MIN = 10;
const modelCatalogs = new Map();

function agyEffortLabel(value, fallback = value) {
  return value === 'xhigh' ? 'Extra' : fallback;
}

// Agy's catalog lists concrete model/effort combinations. Group them for the
// two controls, but keep each native ID for the launch request.
function agyModelCatalog(catalog) {
  const order = ['none', 'minimal', 'low', 'medium', 'high', 'xhigh', 'max', 'ultra', 'auto'];
  const groups = new Map(), levels = new Set(catalog.efforts || []);
  for (const model of catalog.models) {
    const match = model.id.match(/^(.*)-(none|minimal|low|medium|high|xhigh|max|ultra|auto)(?:-thinking)?$/);
    const id = match?.[1] || model.id;
    const name = match ? (model.name === model.id ? id : (model.name || id)
      .replace(/\s*\((?:none|minimal|low|medium|high|xhigh|max|ultra|auto)(?:\s+thinking)?\)\s*$/i, '')) : model.name;
    if (!groups.has(id)) groups.set(id, {...model, id, name, variants: null, base: null});
    const group = groups.get(id);
    if (match) {
      group.variants ||= {};
      group.variants[match[2]] = model.id;
      levels.add(match[2]);
    } else {
      group.base = model;
      group.name = model.name;
    }
  }
  const efforts = order.filter(level => levels.has(level));
  const models = [...groups.values()].map(group => {
    if (!group.variants) return group.base;
    if (group.base) group.variants[''] = group.base.id;
    return {...group, efforts: [...(group.base ? [''] : []),
      ...efforts.filter(level => Object.hasOwn(group.variants, level))]};
  });
  return {...catalog, models, efforts};
}

function nativeSdkModelCatalog(raw, source) {
  const options=raw?.configOptions || [];
  const choices=Array.isArray(raw) ? raw : raw?.data || raw?.models?.availableModels || raw?.models
    || options.find(option=>option.id==='model')?.options || [];
  const models=(Array.isArray(choices)?choices:[]).map(model=>typeof model==='string'?{id:model,name:model}:{
    ...model,id:model.id || model.modelId || model.value || model.model,
    name:model.displayName || model.name || model.id || model.value,
    efforts:model.efforts || model.supportedEffortLevels || model.variants
      || model._meta?.reasoningEfforts?.map(option=>typeof option==='string'?option:option.value || option.id)
      || options.find(option=>option.id==='reasoning_effort')?.options?.map(option=>option.value),
  }).filter(model=>model.id && !model.hidden);
  const catalog={models,efforts:[...new Set(models.flatMap(model=>model.efforts || []))]};
  return source==='agy'?agyModelCatalog(catalog):catalog;
}

function fetchModelCatalog(node, source, options = {}) {
  const refresh = options?.refresh === true;
  const key = (HUB_MODE ? node + '|' : '') + source + '|' + agentStartMode(source);
  if (refresh) modelCatalogs.delete(key);
  if (!modelCatalogs.has(key)) {
    modelCatalogs.set(key, (async () => {
      try {
        const params = new URLSearchParams({source, ...(HUB_MODE ? {node} : {}), ...(refresh ? {refresh: '1'} : {})});
        const sdk = agentStartMode(source) === 'sdk' && source === 'codex' && SessionDockCapabilities.config.codex_sdk === true
          && (!HUB_MODE || Nodes.capabilities[node]?.codex_sdk === true);
        const native = agentStartMode(source) === 'sdk' && nativeSdkAvailable(source, node);
        const response = native
          ? await fetch(appUrl('api/native-sdk/models'),{method:'POST',headers:{'Content-Type':'application/json'},
            body:JSON.stringify({source,...(HUB_MODE?{_node:node}:{}),...(refresh?{refresh:true}:{})}),cache:'no-store'})
          : await fetch(appUrl(`${sdk ? 'api/codex-sdk/models' : 'api/term/models'}?${params}`), {cache: 'no-store'});
        const data = response.ok ? await response.json() : null;
        if(native)return data ? nativeSdkModelCatalog(data.raw || data,source) : null;
        if (sdk && Array.isArray(data?.raw?.data)) {
          const models = data.raw.data.filter(row => !row.hidden).map(row => ({id: row.model,
            name: row.displayName || row.model, default_effort: row.defaultReasoningEffort,
            service_tiers: row.serviceTiers,
            efforts: (row.supportedReasoningEfforts || []).map(value => value.reasoningEffort)}));
          return {models, default_model: data.raw.data.find(row => row.isDefault)?.model,
            efforts: [...new Set(models.flatMap(row => row.efforts))]};
        }
        return Array.isArray(data?.models) ? (source === 'agy' ? agyModelCatalog(data) : data) : null;
      } catch { return null; }
    })().then(catalog => {
      if (!catalog) modelCatalogs.delete(key); // 下次打开再试
      return catalog;
    }));
  }
  return modelCatalogs.get(key);
}

/** 模型按机器和来源记住；强度跨机器和弹窗共享，服务档位按弹窗、机器和模型记住。 */
function createModelPicker(prefix, {source, node, storeKey}) {
  const el = name => document.getElementById(`${prefix}-${name}`);
  const button = el('model'), label = el('model-label'), menu = el('model-menu');
  const search = el('model-search'), box = el('model-options'), select = el('effort');
  const refreshBtn = el('model-refresh');
  const tierSelect = el('service-tier');
  const picker = {catalog: null, key: '', model: '', effort: '', rows: [], active: -1, seq: 0};
  const tierKey = () => `${storeKey}Tier.${picker.key}|${picker.model}`;
  const info = id => picker.catalog?.models.find(model => model.id === id
    || model.variants && Object.values(model.variants).includes(id)) || null;
  const controls = (text, title, enabled) => {
    label.textContent = text;
    label.classList.toggle('default', !enabled);
    button.title = title;
    button.disabled = !enabled;
  };
  const setRefreshState = ({busy = false, disabled = busy, title = '刷新模型列表'} = {}) => {
    if (!refreshBtn) return;
    refreshBtn.disabled = disabled;
    if (busy) refreshBtn.setAttribute('aria-busy', 'true');
    else refreshBtn.removeAttribute('aria-busy');
    refreshBtn.title = title;
    refreshBtn.setAttribute('aria-label', title);
  };
  picker.apply = (model, effort, persist = false) => {
    const catalog = picker.catalog, chosen = info(model);
    const shown = chosen || info(catalog?.default_model);
    picker.model = shown?.id || '';
    const availableEfforts = shown?.efforts || catalog?.efforts || [];
    // Variant groups only allow combinations actually listed by Agy. Plain
    // models retain CLI-default/explicit flag behavior (no support metadata).
    const agy = source() === 'agy';
    const variants = shown?.variants;
    const efforts = agy && !variants && availableEfforts.length ? ['', ...availableEfforts] : availableEfforts;
    const priorEffort = variants && model !== shown.id
      ? Object.entries(variants).find(([, id]) => id === model)?.[0] : undefined;
    effort = priorEffort ?? effort;
    const effortKey = `modelEffort.${source()}|${picker.model}`;
    const remembered = store.get(effortKey, '');
    picker.effort = efforts.includes(effort) ? effort : efforts.includes(remembered) ? remembered
      : efforts.includes('high') ? 'high'
      : efforts.includes(shown?.default_effort) ? shown.default_effort : efforts[0] || '';
    const droidCliDefault = source() === 'droid' && agentStartMode(source()) === 'cli';
    const name = shown ? shown.name || shown.id : catalog?.models.length ? '选择模型' : droidCliDefault ? 'CLI 默认模型' : '模型不可用';
    controls(name, shown && shown.name !== shown.id ? `${shown.name}（${shown.id}）` : '模型：' + name,
      !!catalog?.models.length);
    const options = variants ? [...(Object.hasOwn(variants, '') ? [''] : []), ...catalog.efforts] : efforts;
    select.replaceChildren(...options.map(value => {
      const option = new Option((agy ? agyEffortLabel(value) : value) || 'CLI 默认', value);
      option.disabled = !efforts.includes(value);
      if (option.disabled) option.title = '该模型不提供此强度';
      return option;
    }));
    if (droidCliDefault && !options.length) select.add(new Option('CLI 默认强度', ''));
    select.value = picker.effort;
    select.disabled = !efforts.length;
    select.parentElement.title = efforts.length ? '推理强度' : '该 CLI 不支持选择推理强度';
    const tiers = source() === 'codex' && Array.isArray(shown?.service_tiers) ? shown.service_tiers : [];
    const tierOptions = CodexSdkControls.tierOptions(tiers);
    tierSelect.parentElement.hidden = tierOptions.length < 2;
    tierSelect.replaceChildren(new Option('配置默认', ''), ...tierOptions);
    const savedTier = store.get(tierKey(), '');
    tierSelect.value = !tierSelect.parentElement.hidden && tierOptions.some(option => option.value === savedTier)
      ? savedTier : '';
    if (persist) store.set(`${storeKey}.${picker.key}`, {model: picker.model});
    if (persist && (effort || source() === 'agy') && picker.model && efforts.includes(effort)) store.set(effortKey, effort);
  };
  picker.refresh = async (options = {}) => {
    const force = options?.force === true;
    const current = source(), where = node(), seq = ++picker.seq;
    picker.close();
    const nextKey = (HUB_MODE ? where + '|' : '') + current;
    if (!current || current === 'shell') {
      picker.key = nextKey;
      picker.catalog = null;
      picker.model = picker.effort = '';
      picker.apply('', '');
      controls('模型不可用', '终端会话不选择模型', false);
      setRefreshState({busy: false, disabled: true, title: '终端会话不选择模型'});
      return;
    }
    const prevCatalog = force && picker.key === nextKey ? picker.catalog : null;
    const prevModel = force && picker.key === nextKey ? picker.model : '';
    const prevEffort = force && picker.key === nextKey ? picker.effort : '';
    picker.key = nextKey;
    picker.catalog = null;
    picker.model = picker.effort = '';
    picker.apply('', '');
    controls(force ? '刷新模型…' : '读取模型…',
      force ? '正在重新探测并更新该 CLI 的模型列表' : '正在读取该 CLI 的模型列表', false);
    setRefreshState({busy: force, disabled: true, title: force ? '正在刷新模型列表…' : '正在读取模型列表…'});
    const catalog = await fetchModelCatalog(where, current, {refresh: force});
    if (seq !== picker.seq) return;
    if (!catalog?.models?.length && prevCatalog) {
      picker.catalog = prevCatalog;
      picker.apply(prevModel, prevEffort);
      setRefreshState({busy: false, disabled: false, title: '刷新失败，已保留原模型列表；点击重试'});
      return;
    }
    setRefreshState({busy: false, disabled: false, title: '刷新模型列表'});
    picker.catalog = catalog;
    const saved = store.get(`${storeKey}.${picker.key}`, {}) || {};
    picker.apply(prevModel || saved.model || '', prevEffort || undefined);
    if (!catalog) controls('模型不可用', '该机器没有返回模型列表，将使用 CLI 默认模型', false);
  };
  /** 请求体里的具体选择；目录不可用时才由 CLI 自行决定。 */
  picker.choice = () => {
    const variants = info(picker.model)?.variants;
    if (variants) return {model: variants[picker.effort]};
    return {...(picker.model ? {model: picker.model} : {}),
      ...(picker.effort ? {effort: picker.effort} : {}),
      ...(tierSelect.value ? {service_tier: tierSelect.value} : {})};
  };
  picker.close = (focus = false) => {
    if (menu.hidden) return;
    if (menu.matches(':popover-open')) menu.hidePopover();
    menu.hidden = true;
    button.setAttribute('aria-expanded', 'false');
    if (focus) button.focus();
  };
  const setActive = (index, scroll = true) => {
    const options = [...box.querySelectorAll('[data-model-option]')];
    picker.active = options.length ? (index + options.length) % options.length : -1;
    options.forEach((option, i) => option.classList.toggle('active', i === picker.active));
    const active = options[picker.active];
    for (const target of [search, box]) {
      if (active) target.setAttribute('aria-activedescendant', active.id);
      else target.removeAttribute('aria-activedescendant');
    }
    if (active && scroll) active.scrollIntoView({block: 'nearest'});
  };
  const render = () => {
    const query = search.value.trim().toLocaleLowerCase();
    const all = picker.catalog.models;
    picker.rows = query ? all.filter(model => model.id
      && `${model.id} ${model.name || ''}`.toLocaleLowerCase().includes(query)) : all;
    box.replaceChildren();
    picker.rows.forEach((model, index) => {
      const option = document.createElement('button');
      option.type = 'button';
      option.id = `${prefix}-model-option-${index}`;
      option.className = 'new-model-option';
      option.dataset.modelOption = String(index);
      option.setAttribute('role', 'option');
      option.setAttribute('aria-selected', String(model.id === picker.model));
      option.tabIndex = -1;
      option.title = model.id;
      const name = document.createElement('span');
      name.textContent = model.name || model.id;
      option.appendChild(name);
      if (model.id && model.name && model.name !== model.id) {
        const id = document.createElement('small');
        id.textContent = model.id;
        option.appendChild(id);
      }
      box.appendChild(option);
    });
    if (!picker.rows.length) {
      const empty = document.createElement('div');
      empty.className = 'new-model-empty';
      empty.textContent = '没有匹配的模型';
      box.appendChild(empty);
    }
    const selected = picker.rows.findIndex(model => model.id === picker.model);
    setActive(query ? 0 : Math.max(0, selected), !query);
  };
  const open = () => {
    if (!picker.catalog?.models.length) return;
    search.hidden = picker.catalog.models.length <= MODEL_SEARCH_MIN;
    search.value = '';
    menu.hidden = false;
    menu.showPopover();
    button.setAttribute('aria-expanded', 'true');
    render();
    place();
    (search.hidden ? box : search).focus();
  };
  // 浮层与模型+强度这一组等宽，下方放不下时翻到上方。getBoundingClientRect 是缩放后的
  // 像素，写回 style 前除以界面缩放。
  const place = () => {
    const zoom = menu.currentCSSZoom || 1, gap = 4, edge = 8;
    const group = button.closest('.new-choice').getBoundingClientRect();
    const pick = button.getBoundingClientRect();
    const below = innerHeight - pick.bottom - gap - edge, above = pick.top - gap - edge;
    const up = below < 160 && above > below;
    menu.style.left = `${group.left / zoom}px`;
    menu.style.width = `${group.width / zoom}px`;
    menu.style.maxHeight = `${Math.max(0, up ? above : below) / zoom}px`;
    const top = up ? pick.top - gap - menu.getBoundingClientRect().height : pick.bottom + gap;
    menu.style.top = `${top / zoom}px`;
  };
  addEventListener('resize', () => { if (!menu.hidden) place(); });
  addEventListener('scroll', e => { if (!menu.hidden && !menu.contains(e.target)) place(); }, true);
  const choose = index => {
    const model = picker.rows[index];
    if (!model) return;
    picker.apply(model.id, undefined, true);
    picker.close(true);
  };
  button.onclick = () => (menu.hidden ? open() : picker.close());
  button.onkeydown = e => {
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') { e.preventDefault(); open(); }
  };
  search.oninput = render;
  menu.onkeydown = e => {
    if (e.isComposing) return;
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      setActive(picker.active + (e.key === 'ArrowDown' ? 1 : -1));
    } else if (e.key === 'Enter') {
      e.preventDefault();
      choose(picker.active);
    } else if (e.key === 'Escape') {
      // 只收起下拉，不关闭整个对话框。
      e.preventDefault();
      e.stopPropagation();
      picker.close(true);
    } else if (e.key === 'Tab') {
      picker.close();
    }
  };
  box.onclick = e => {
    const option = e.target.closest('[data-model-option]');
    if (option) choose(Number(option.dataset.modelOption));
  };
  select.onchange = e => picker.apply(picker.model, e.currentTarget.value, true);
  tierSelect.onchange = () => store.set(tierKey(), tierSelect.value);
  if (refreshBtn) refreshBtn.onclick = () => picker.refresh({force: true});
  const dialog = button.closest('dialog');
  dialog.addEventListener('pointerdown', e => {
    if (!button.parentElement.contains(e.target)) picker.close();
  });
  dialog.addEventListener('close', () => picker.close());
  return picker;
}

const NewModels = createModelPicker('new', {
  source: () => $('#new-session-dialog input[name="new-source"]:checked')?.value || '',
  node: () => newNodeId(), storeKey: 'newModel'});
const BugReportModels = createModelPicker('bug-report', {
  source: () => bugReportSource(), node: () => bugReportNode(), storeKey: 'bugReportModel'});

let newContinueOrigin = null;
function continueSessionEnabled() {
  return T.enabled && SessionDockCapabilities.allows('terminal_create') && conversationSendEnabled();
}

function nextContinuationTitle(title) {
  const text = String(title || '').trim();
  const suffix = /\s*(?:\((\d+)\)|（(\d+)）|\[(\d+)\]|［(\d+)］|【(\d+)】)\s*$/.exec(text);
  const base = suffix ? text.slice(0, suffix.index).trimEnd() : text;
  const number = suffix ? BigInt(suffix.slice(1).find(value => value !== undefined)) + 1n : 2n;
  return `${base} (${number < 2n ? 2n : number})`;
}

function openNewSessionDialog(origin = null) {
  // The ordinary button's click event is not a continuation source.
  newContinueOrigin = origin?.uid ? {...origin} : null;
  const dialog = $('#new-session-dialog');
  $('#new-session-title').textContent = newContinueOrigin ? '接续会话' : '新建会话';
  $('#continue-session-composer').hidden = !newContinueOrigin;
  $('#continue-session-reference').hidden = !newContinueOrigin;
  $('#continue-session-reference').textContent = newContinueOrigin
    ? `原会话：${newContinueOrigin.title || ''} · ${newContinueOrigin.sid}` : '';
  $('#continue-session-options').hidden = !newContinueOrigin;
  document.querySelectorAll('#continue-session-options input').forEach(input => { input.checked = true; });
  $('#continue-session-description').value = '';
  $('#new-session-form input[value="shell"]').closest('label').hidden = !!newContinueOrigin;
  closeCwdPicker();
  newCreateAttempt = null;
  modelCatalogs.clear(); // 每次打开都读一遍：CLI 升级或换配置后列表会变
  prepareNewNode();
  $('#new-cwd').value = PROJECT_VIEW.cwd || currentSessionCwd();
  if (newContinueOrigin) {
    const input = $(`#new-session-form input[value="${CSS.escape(newContinueOrigin.source)}"]`);
    if (input) input.checked = true;
  }
  refreshNewNodeFields();
  NewModels.refresh();
  dialog.showModal();
  if (PROJECT_VIEW.cwd && !newContinueOrigin) {
    $('#new-session-form input[name="new-source"]:checked:not(:disabled)')?.focus();
    return;
  }
  if (newContinueOrigin) closeCwdPicker();
  else renderCommonCwdOptions();
  setTimeout(() => {
    const input = newContinueOrigin ? $('#continue-session-description') : $('#new-cwd');
    autoGrow($('#continue-session-description'));
    input.focus();
    if (!newContinueOrigin) input.select();
  }, 0);
}

document.addEventListener('click', event => {
  if (!event.target.closest('[data-continue-session]') || !continueSessionEnabled()) return;
  const info = cache.get(viewKey(S.sel, S.agent))?.meta || S.sessions.find(row => row.uid === S.sel);
  if (info?.sid) openNewSessionDialog(info);
});

$('#continue-session-description').addEventListener('input', event => autoGrow(event.target));
$('#continue-session-description').addEventListener('keydown', event => {
  if (event.key === 'Enter' && !event.shiftKey && !event.isComposing && !MOBILE.matches) {
    event.preventDefault();
    $('#new-session-form').requestSubmit();
  }
});

function selectPendingSidebarRow(uid, added) {
  const row = added ? null : document.querySelector(`#side .item[data-uid="${CSS.escape(uid)}"]`);
  if (!row) {
    renderSide();
    return;
  }
  document.querySelectorAll('#side .item.sel').forEach(item => item.classList.remove('sel'));
  row.classList.add('sel');
}

function showNewSessionStage(info, {historyMode = 'push'} = {}) {
  if (!T.pendingModes.has(info.name)) T.pendingModes.set(info.name, T.mode);
  // 临时会话也必须完整切换视图；列表或字体慢时不能继续显示/操作旧终端。
  inflight?.abort();
  closeWatch();
  closeTermPane(true);
  progressDone();
  // create 返回后 term/list 可能还没拉完；先把服务端刚确认的新 tmux 放进本地
  // pending，详情页的终端切换、输入框和附件可以立即使用。
  const added = !T.pending.some(x => x.name === info.name);
  if (added) T.pending.push({ ...info, started: pendingStartedAt(info) });
  cancelSearch(true);
  S.sel = pendingUid(info.name);
  rememberComposerSession(composerDraft(S.sel), info);
  S.agent = null;
  store.set('sel', S.sel);
  store.set('agent', null);
  updateSessionUrl(S.sel, null, historyMode);
  // Clicking an existing pending row must reach term/claim immediately. A full
  // sidebar rebuild can take seconds for large histories and blocks attach.
  selectPendingSidebarRow(S.sel, added);
  showSessionCount(sidebarSessions().length);
  const src = SOURCES[info.source];
  const pendingTitle = info.title || `新建 ${src.name} 会话`;
  disposeMessageObservers($('#msgs'));
  $('#detail').innerHTML = `<div class="dhead" data-uid="${esc(S.sel)}"><div class="dtitle">
    <button class="mobile-back" title="返回会话列表" aria-label="返回会话列表">←</button>
    <h2>${sessionHeaderIcon(info.source)}<span>${esc(pendingTitle)}</span></h2>
    <div class="dhead-actions" aria-label="会话操作">
      ${consoleButtonMarkup()}
      ${sessionActionsMarkup(`
      <button class="session-menu-action" id="a-session-toggle" type="button"></button>
      <button class="session-menu-action" data-report-bug ${bugReportsEnabled() ? '' : 'hidden'} title="报告当前会话问题"
        aria-label="报告当前会话问题">${uiIcon('bug')}</button>
      <button class="session-menu-action danger" id="a-session-action" data-menu-only></button>
      `, `
    <div class="dmeta"><span id="mcount-total">0 条消息</span>
      ${info.node_name ? `<span class="meta-node node-badge" data-node-color="${nodeColor(info.node_name)}">${esc(info.node_name)}</span>` : ''}
      <span class="meta-secondary meta-cwd">${headDirectoryMarkup({...info, uid: S.sel})}</span>
      <span class="meta-source">${esc(src.name)}</span></div>`)}
    </div></div>
  </div><div id="msgs" class="msgs"><div class="empty new-session-wait">${esc(pendingStageMessage(info))}</div></div>`;
  paintHeadDirectory();
  stickBottom($('#msgs'), true);
  watchBottom($('#msgs'));
  PROJECT_VIEW.bindListButton($('#detail .mobile-back'), showMobileList);
  bindConsoleButton($('#a-term'), S.sel);
  renderPendingSessionAction(info);
  bindSessionActions($('#detail .dhead'));
  if (typeof auditDetailRendered === 'function') auditDetailRendered('new-session', {name: info.name});
  PROJECT_VIEW.setListOpen(false);
  showMobileDetail();
  T.uid = S.sel;
  renderComposer();
  renderTakeoverBtn();
}

// Bug-report worker rows (`kind: "bug-report"`) carry the manifest status so
// an injection failure is visible instead of a silently idle CLI.
const WORKER_STATUS_TEXT = {
  starting: '处理会话正在启动', injecting: '正在注入缺陷报告提示词', submitted: '已发送',
  submitted_unconfirmed: '提示词已粘贴，但未能确认提交', failed: '未发送，输入已保留',
};
function workerStatusMessage(info) {
  if (info?.kind !== 'bug-report' || !info.worker_status) return '';
  const text = WORKER_STATUS_TEXT[info.worker_status] || info.worker_status;
  return info.worker_error ? `${text}：${info.worker_error}` : text;
}

/** 启动型行（SSH 与代理的 receipt）唯一的状态来源。头部按钮、侧栏副标题、
 *  右键菜单和等待页文案都从这里取值，不各自拿 state/running 推断。
 *  本页刚观察到的宿主退出（T.ended，按实例）先于服务端落账生效，列表轮询
 *  回来一份仍写着 running 的旧行也不会把按钮翻回"停止"。 */
function pendingPhase(row) {
  if (!row) return 'gone';
  const ended = typeof T !== 'undefined' && T.ended?.get?.(`tmux:${row.name}`);
  if (ended && (!row.instance_id || ended.instanceId === row.instance_id)) return 'exited';
  if (row.state === 'exited') return 'exited';
  if (row.state === 'failed') return 'failed';
  if (terminalListUncertain(pendingUid(row.name))) return 'uncertain';
  if (row.state === 'cancel_requested') return 'stopping';
  if (row.state === 'uncertain') return 'uncertain';
  if (row.state === 'prepared' || row.state === 'starting') return 'starting';
  if (row.running === false || row.stale) return 'stopping';
  return 'running';
}

/** Sidebar meta text of a receipt-backed pending row (other rows keep "等待首条消息"). */
function pendingStateLabel(s) {
  if (!s.record_id) return '等待首条消息';
  if (s.kind === 'bug-report' && s.worker_status && s.worker_status !== 'starting'
      && pendingPhase(s) === 'running')
    return WORKER_STATUS_TEXT[s.worker_status] || s.worker_status;
  switch (pendingPhase(s)) {
    case 'exited': return '已结束';
    case 'failed': return '启动失败';
    case 'stopping': return '正在停止';
    case 'uncertain': return '运行状态不确定';
    case 'starting': return '正在启动';
    default: return s.source === 'shell' ? '交互式终端'
      : sessiondockCli(s.source)?.nativeHistory === false ? '在控制台查看回复' : '等待首条消息';
  }
}

// 等待页只说用户看得懂的事：启动、结束、停止、还没找到记录。关联方法、
// 证据和 uid 不出现在这里；后台每 1.5 s 自动重试关联，页面无需重试按钮。
const PENDING_RECORD_GRACE_MS = 60_000;
const pendingFirstInput = new Map();

function pendingStageMessage(info) {
  const worker = workerStatusMessage(info);
  if (worker) return worker;
  switch (pendingPhase(info)) {
    case 'starting': return '正在启动…';
    case 'exited': return info.source === 'shell' && !info.final_screen?.id ? '会话已结束，没有留下最后画面。' : '会话已结束。';
    case 'failed': return '启动失败。';
    case 'stopping': return '正在停止…';
    case 'uncertain': return '暂时无法确认会话状态。';
    default: break;
  }
  if (info.binding?.state === 'confirmed') return '正在打开会话…';
  if (info.source !== 'shell' && sessiondockCli(info.source)?.nativeHistory !== false
      && !info.declared_sid && pendingRecordMissing(info))
    return '会话在运行，但还没找到它的记录，终端可以继续用。';
  return '';
}

// "还没找到记录"只在用户真的从本页发过消息一分钟后才说；首个回车是唯一依据。
function pendingRecordMissing(info) {
  const at = pendingFirstInput.get(info.name);
  return at !== undefined && Date.now() - at >= PENDING_RECORD_GRACE_MS;
}

function notePendingInput(name) {
  if (pendingFirstInput.has(name) || !T.pending.some(row => row.name === name)) return;
  pendingFirstInput.set(name, Date.now());
  setTimeout(() => refreshPendingStage(name), PENDING_RECORD_GRACE_MS + 50);
}

function pendingSessionRow(name) {
  return (typeof pendingTmuxSessions === 'function' ? pendingTmuxSessions() : [])
    .find(row => row.name === name)
    || T.pending.find(row => row.name === name)
    || null;
}

/** SSH 会话和代理会话同一套结构：运行中是"停止"（先 Ctrl-D，再宿主停止；行保留、
 *  结束后留有最终画面），结束后是"删除"（discard，最终画面一并删）。其它待定行沿用"删除"（先停再丢弃）。 */
function pendingShellRunning(row) {
  return row?.source === 'shell' && pendingPhase(row) === 'running';
}

function pendingTitle(info) {
  return info?.title || `新建 ${SOURCES[info?.source]?.name || ''} 会话`;
}

function renderPendingSessionAction(info, button = $('#a-session-action')) {
  if (!button || S.sel !== pendingUid(info.name)) return;
  const current = pendingSessionRow(info.name) || { ...info, running: false, stale: true, state: 'exited' };
  paintSessionRunControl(button.closest('.dhead')?.querySelector('#a-session-toggle'),
    {...current, uid:pendingUid(info.name), pending:true});
  paintSessionDeleteAction({...current, uid:pendingUid(info.name), pending:true}, button);
}

function refreshPendingStage(name) {
  if (S.sel !== pendingUid(name)) return;
  const current = pendingSessionRow(name);
  if (!current) {
    renderPendingSessionAction({ name, source: 'shell' });
    return;
  }
  const wait = $('.new-session-wait');
  if (wait) wait.textContent = pendingStageMessage(current);
  renderPendingSessionAction(current);
  if (composerUid === pendingUid(name) && current.source !== 'shell'
      && ['exited', 'failed'].includes(current.state)
      && !$('#compose-items [data-conversation-restart]')) renderComposerItems();
}

/** 本页观察到宿主退出后，页面立刻进入结束态（头部"删除"、副标题"已结束"），
 *  并强制刷一次列表让服务端落账跟上；不等下一轮轮询。 */
function notePendingEnded(name) {
  const row = T.pending.find(row => row.name === name);
  if (row) { row.running = false; row.stale = true; }
  refreshPendingStage(name);
  if (row && typeof renderSide === 'function') renderSide();
  paintLive();
  void loadTermList(false, '', true);
}

/** 选中的启动型行在两次列表之间从服务端消失（另一个页面删了它）：详情页不能
 *  留着旧头部。 */
function pendingSelectionGone(name) {
  const info = T.pending.find(row => row.name === name) || { name };
  discardAbandonedNewSession(info);
  const detail = $('#detail');
  if (detail && !S.sel) detail.innerHTML = '<div class="empty">该会话已被删除。</div>';
}

async function stopPendingSession(info, button) {
  if (!await appConfirm(`停止会话「${pendingTitle(info)}」?\n\n停止后才可以删除会话记录。`)) return;
  if (button) button.disabled = true;
  try {
    const result = await post('api/term/kill', {record_id: info.record_id, instance_id: info.instance_id,
      ...(HUB_MODE ? {_node: info.node_id} : {})});
    if (result.error) throw new Error(result.error);
    const current = T.pending.find(row => row.record_id === info.record_id);
    if (current) Object.assign(current, result);
    paintLive();
    if (S.sel === pendingUid(info.name)) {
      const wait = $('.new-session-wait');
      if (wait) wait.textContent = '正在停止…';
    }
    await loadTermList();
  } catch (error) { await appAlert(error.message || '停止失败，请重试。'); }
  finally { if (button) button.disabled = false; }
}

async function deletePendingSession(info, button) {
  if (info.source === 'shell'
      && !await appConfirm(`删除会话「${pendingTitle(info)}」?\n\n会话记录和它的最终画面会一并删除，无法恢复。`)) return;
  if (button) button.disabled = true;
  try {
    await discardPendingSession(info);
    await loadTermList();
    if (typeof loadSessions === 'function') await loadSessions(true);
  } catch (error) { await appAlert(error.message || '删除失败，请重试。'); }
  finally { if (button) button.disabled = false; }
}

async function discardPendingSession(info) {
  // A finished receipt (exited/failed/cancelled) is dropped from the pending
  // view through `term/discard`; a running one must be stopped first.
  const current = T.pending.find(row => row.record_id === info.record_id) || info;
  if (current.running && !current.stale) {
    const result = await post('api/term/kill', {record_id: current.record_id, instance_id: current.instance_id,
      ...(HUB_MODE ? {_node: current.node_id} : {})});
    if (result.error) throw new Error(result.error);
    Object.assign(current, result);
  }
  const dropped = await post('api/term/discard', {record_id: current.record_id, instance_id: current.instance_id,
    ...(HUB_MODE ? {_node: current.node_id} : {})});
  if (dropped.error) throw new Error(dropped.error);
  discardAbandonedNewSession(info);
}

/** SSH/shell receipts have no conversation archive; the PTY is the session. */
function sessionIsPtyOnly(uid = S.sel) {
  if (!uid) return false;
  const row = [...(T.pending || []), ...(T.list || [])]
    .find(item => item.uid === uid || pendingUid(item.name) === uid);
  if (row) return row.source === 'shell';
  return typeof sessionTermMeta === 'function' && sessionTermMeta(uid)?.source === 'shell';
}

/** A CLI whose conversation SessionDock cannot read yet (OpenCode) shows its
 *  replies only in the PTY: the console leads the page like SSH, while the
 *  composer keeps the CLI's own send path and input checks. */
function sessionTerminalFirst(uid = S.sel) {
  if (sessionIsPtyOnly(uid)) return true;
  if (!uid) return false;
  const row = [...(T.pending || []), ...(T.list || [])]
    .find(item => item.uid === uid || pendingUid(item.name) === uid);
  const source = row?.source || (typeof sessionTermMeta === 'function' && sessionTermMeta(uid)?.source)
    || String(uid).split(':')[0];
  return sessiondockCli(source)?.nativeHistory === false;
}

async function openPendingSession(info, {historyMode = 'push'} = {}) {
  const pending = { ...info, name: info.tmuxName || info.name };
  showNewSessionStage(pending, {historyMode});
  // Agent 会话留在对话页，直到用户打开控制台。SSH 运行中默认 PTY 在
  // 输入框上方；结束后有最终画面则全幅只读显示。记住的布局优先。
  const running = pending.running && !pending.stale;
  const retained = T.views?.get(pending.name)?.keepOutput || T.views?.get(pending.name)?.ended;
  const remembered = T.openViews.has(pending.name) && running;
  const finalScreen = pending.source === 'shell' && pending.final_screen && !running;
  const noChat = !sessionHasChatView(pending.source);
  // 已结束但留有最终画面的 SSH 会话：控制台面板里只读显示它。
  if ((pending.source === 'shell' || sessiondockCli(pending.source)?.nativeHistory === false || noChat)
      && (running || retained || pending.final_screen))
    await openTermPane(pending.name, true, noChat ? 'full' : (remembered ? null : (finalScreen ? 'full' : 'collapsed')), true);
  else if (remembered)
    await openTermPane(pending.name, true, null, true);
  resolveNewSession(pending);
}

function discardAbandonedNewSession(info) {
  const uid = pendingUid(info.name);
  pendingFirstInput.delete(info.name);
  T.pending = (T.pending || []).filter(x => x.name !== info.name);
  T.list = (T.list || []).filter(x => x.name !== info.name);
  const sid = info.declared_sid;
  if (sid && Array.isArray(S.sessions)) {
    S.sessions = S.sessions.filter(session => String(session.sid) !== String(sid));
  }
  T.openViews.delete(info.name);
  store.set('termviews', [...T.openViews]);
  disposeTermView(info.name);

  const draft = composerDrafts.get(uid);
  for (const attachment of draft?.attachments || []) {
    if (attachment.preview) URL.revokeObjectURL(attachment.preview);
  }
  composerDrafts.delete(uid);
  deleteComposerDraftStorage(uid);
  if (composerUid === uid) composerUid = null;
  syncComposerUnloadProtection();

  if (S.sel === uid) {
    const previousMode = T.pendingModes.get(info.name);
    if (['normal', 'collapsed', 'full'].includes(previousMode)) T.mode = previousMode;
    S.sel = null;
    T.uid = null;
    store.set('sel', null);
    $('#composer').classList.add('hidden');
    $('#detail').innerHTML = '<div class="empty">从左侧选择一个会话</div>';
    ensureConsolePlaceholder();
    if (typeof auditDetailRendered === 'function') auditDetailRendered('discarded', {name: info.name});
    showMobileList();
  }
  T.pendingModes.delete(info.name);
  renderSide();
  showSessionCount(sidebarSessions().length);
  paintLive();
}

async function resolveNewSession(info) {
  // Periodic term/list is authoritative for this launch-only view. Never run
  // filename-based resolution or automatic draft/receipt cleanup.
  const current = T.pending.find(row => row.record_id === info.record_id);
  const pendingId = pendingUid(info.name);
  // A launch that declared its full SID on the command line is associated
  // by the runtime catalog (same host name + instance nonce, immutable
  // metadata), never by cwd/time/filename; follow it to the real session
  // while keeping this page's existing pending terminal view.
  // A pending Codex/Grok launch whose binding the server confirmed
  // (process evidence, or `POST /api/term/bind`) is followed the same way.
  const associated = current && (current.declared_sid || current.binding?.state === 'confirmed');
  const terminalLinked = associated && (T.list || []).find(row => row.name === current.name
    && row.instance_id === current.instance_id && row.uid);
  // ptyhost removes its routing record immediately after exit. A durable
  // binding still names the exact native row, so follow that history even
  // when there is no terminal left to reopen.
  const nativeLinked = current?.binding?.state === 'confirmed'
    && S.sessions.find(row => row.uid === current.binding.uid
      && row.source === current.binding.source
      && String(row.sid) === String(current.binding.sid));
  const linked = terminalLinked || nativeLinked;
  if (linked && S.sel === pendingId && !S.agent) {
    migrateComposerDraft(pendingId, linked.uid);
    // The pending view holds a launch-kind lease and socket; the native
    // console claims a native lease on the same host, so release ours first.
    // Reopen it on the native session when it was open (or remembered open
    // — a mobile layout change parks the pane without forgetting it).
    const reopen = (!$('#termpane').classList.contains('hidden') && T.name === current.name)
      || T.openViews.has(current.name);
    const existing = T.views.get(current.name);
    if (existing && existing.bindingUid === pendingId) {
      rememberTermOpen(current.name, false);
      disposeTermView(current.name);
    }
    // Following a CLI's first native record keeps the user's current surface.
    // Runtime discovery must not turn its composer into a fullscreen terminal.
    const hasChat = sessionHasChatView(linked.uid);
    SdkView.selectMode(linked.uid, null, reopen ? 'terminal' : (hasChat ? 'chat' : defaultSessionView(linked.uid)));
    T.uid = linked.uid;
    await openSession(linked.uid, null, {follow: true, historyMode: 'replace'});
    if (S.sel === linked.uid && !S.agent && reopen && terminalLinked) await openTermPane(current.name);
    T.pendingModes.delete(info.name);
    paintLive();
    return;
  }
  if (current && S.sel === pendingId && typeof refreshPendingStage === 'function')
    refreshPendingStage(info.name);
}

let newCreateAttempt = null;
function newSessionRequestId(source, cwd) {
  const key = JSON.stringify([newNodeId(), source, agentStartMode(source), cwd, NewModels.choice()]);
  if (newCreateAttempt?.key !== key) newCreateAttempt = {key,
    rows: termRows(),
    id: requestId()};
  return newCreateAttempt.id;
}

async function createNewSession(e) {
  e.preventDefault();
  if (newSessionCreating) return;
  if (newContinueOrigin && typeof staleBuildShown !== 'undefined' && staleBuildShown) {
    $('#new-session-error').textContent = '页面已更新，请重新加载后再提交';
    return;
  }
  const origin = newContinueOrigin;
  const description = $('#continue-session-description').value;
  const continuationRequirements = Array.from(document.querySelectorAll('#continue-session-options input:checked'),
    input => `${input.value}。`).join('\n');
  const source = $('#new-session-dialog input[name="new-source"]:checked')?.value;
  const cwd = PROJECT_VIEW.cwd || $('#new-cwd').value.trim();
  const go = origin ? $('#continue-session-go') : $('#new-session-go'), error = $('#new-session-error');
  error.textContent = '';
  if (!source) { error.textContent = '没有可用的会话类型'; return; }
  if (!cwd) { error.textContent = '请选择启动目录'; return; }
  const unavailable = agentStartUnavailable(source, newNodeId());
  if (unavailable) { error.textContent = unavailable; return; }
  newSessionCreating = true;
  go.disabled = true;
  go.textContent = '创建中…';
  const dirsKey = newDirsKey();
  try {
    const requestId = newSessionRequestId(source, cwd);
    const request = { source, cwd, cols: 120, rows: newCreateAttempt.rows,
      request_id: requestId, ...(origin ? {continuation_uid:origin.uid} : {}), ...(HUB_MODE ? {_node: newNodeId()} : {}),
      ...NewModels.choice() };
    const sdk = agentStartMode(source) === 'sdk';
    const endpoint = sdk ? (source === 'codex' ? 'api/codex-sdk/create' : 'api/native-sdk/create') : 'api/term/create';
    let d = await post(endpoint, request);
    if (d.needs_create) {
      if (PROJECT_VIEW.cwd) throw new Error('所选机器上无法启动此项目。');
      const target = String(d.cwd || cwd);
      if (!await appConfirm(`启动目录不存在：\n${target}\n\n是否创建该目录并继续？`)) {
        $('#new-cwd').focus();
        return;
      }
      go.textContent = '创建目录中…';
      d = await post(endpoint, { ...request, cwd: target, create_cwd: true });
    }
    if (d.error) { error.textContent = PROJECT_VIEW.error(d.error); return; }
    if (!PROJECT_VIEW.cwd) {
      const recent = [d.cwd, ...store.get(dirsKey, []).filter(x => x !== d.cwd)].slice(0, 8);
      store.set(dirsKey, recent);
    }
    if (sdk && d.session) T.sdkSessions = [...T.sdkSessions.filter(row => row.uid !== d.uid), d.session];
    if (origin) {
      const uid = sdk ? d.uid : pendingUid(d.name);
      const draft = composerDraft(uid);
      await hydrateComposerDraft(uid, true);
      if (draft.loadFailed) throw new Error(draft.storageError || '接续消息读取失败');
      // A retried create may return the same instance: preserve an existing
      // draft rather than replacing it or issuing another first SEND.
      if (!draft.text && !draft.requestId) {
        draft.continuation_title = nextContinuationTitle(origin.title);
        draft.text = `${draft.continuation_title}\n\n接续以下会话：\n会话标识：${origin.uid}\n会话 ID：${origin.sid}`
          + (origin.agent_id ? `\n子代理：${origin.agent_id}` : '')
          + (origin.node_name ? `\n机器：${origin.node_name}` : '')
          + (origin.cwd ? `\n目录：${origin.cwd}` : '')
          + (continuationRequirements ? `\n\n${continuationRequirements}` : '')
          + `\n\n${description.trim() || '请接续该会话继续处理。'}`;
      }
      if (!await persistComposerDraft(uid)) throw new Error(draft.storageError || '接续消息保存失败');
    }
    if (sdk) {
      $('#new-session-dialog').close();
      SdkView.selectMode(d.uid, null, 'sdk');
      ConsoleUI.busy.add(d.uid);
      try {
        await openSession(d.uid);
        await SdkView.startSession(d.uid);
        if (origin) {
          await CodexSdkCompose.sendInitial(SdkView.active, d.uid);
        }
      } finally {
        ConsoleUI.busy.delete(d.uid);
        refreshSessionRunControls();
      }
      void loadSessions(true, true);
      return;
    }
    $('#new-session-dialog').close();
    await openPendingSession(d);
    if (origin && composerDraftOwner(S.sel) === composerDraftOwner(pendingUid(d.name)))
      await submitComposer({initial: true});
    // The backend instance is ready; list refresh must not block the conversation.
    void loadTermList();
  } catch (err) {
    error.textContent = PROJECT_VIEW.error(err.message || '创建失败');
  } finally {
    newSessionCreating = false;
    go.disabled = false;
    go.textContent = origin ? '发送' : '创建';
  }
}

let newSessionCreating = false;

$('#new-session').onclick = openNewSessionDialog;
$('#new-session-form').onsubmit = createNewSession;
$('#new-session-dialog .modal-close').onclick = () => $('#new-session-dialog').close();
$('#new-session-dialog .modal-cancel').onclick = () => $('#new-session-dialog').close();
$('#new-cwd-clear').onclick = () => setCwdValue('');
$('#new-cwd').oninput = () => {
  newCwdCheck++;
  $('#new-session-error').textContent = '';
  scheduleCwdCompletions();
};
$('#new-cwd').onkeydown = e => {
  if (e.isComposing) return;
  if (e.key === 'Tab' && !e.shiftKey && canCompleteCwd(e.currentTarget.value)) {
    e.preventDefault();
    if (cwdCompletion.mode === 'matching' && cwdCompletion.completions.length
        && cwdCompletion.forValue === e.currentTarget.value.trim()) {
      applyCwdTabCompletion();
    } else {
      loadCwdCompletions(true);
    }
  } else if (e.key === 'ArrowDown' && cwdCompletion.rows.length) {
    e.preventDefault();
    setCwdCompletionActive(1);
  } else if (e.key === 'ArrowUp' && cwdCompletion.rows.length) {
    e.preventDefault();
    setCwdCompletionActive(-1);
  } else if (e.key === 'Enter' && cwdCompletion.active >= 0) {
    e.preventDefault();
    setCwdValue(cwdCompletion.rows[cwdCompletion.active]);
  }
};
$('#new-cwd-options').onclick = e => {
  const option = e.target.closest('[data-cwd-option]');
  if (!option) return;
  e.preventDefault();
  const path = cwdCompletion.rows[Number(option.dataset.cwdOption)];
  if (path) setCwdValue(path);
};
$('#new-session-dialog').addEventListener('close', closeCwdPicker);
$('#new-session-form .new-source').addEventListener('change', () => NewModels.refresh());
$('#new-node').addEventListener('change', () => NewModels.refresh());
let newSessionBackdropPressed = false;
function newSessionBackdropHit(event) {
  const dialog = $('#new-session-dialog');
  const rect = dialog.getBoundingClientRect();
  return event.target === dialog && (event.clientX < rect.left || event.clientX >= rect.right
    || event.clientY < rect.top || event.clientY >= rect.bottom);
}
$('#new-session-dialog').addEventListener('pointerdown', event => {
  newSessionBackdropPressed = event.button === 0 && newSessionBackdropHit(event);
});
$('#new-session-dialog').addEventListener('pointercancel', () => { newSessionBackdropPressed = false; });
$('#new-session-dialog').addEventListener('close', () => { newSessionBackdropPressed = false; });
$('#new-session-dialog').addEventListener('click', event => {
  // Like the report dialog, require both ends of the gesture on the backdrop.
  // Selecting input text and releasing outside also targets the dialog.
  const dismiss = newSessionBackdropPressed && newSessionBackdropHit(event);
  newSessionBackdropPressed = false;
  if (dismiss) $('#new-session-dialog').close();
});

const termRows = () => Math.max(10, Math.floor(T.height / (termFontSize() * 1.31)));

/** 详情页头部那个按钮的文案随状态变。 */
function renderTakeoverBtn() {
  if (typeof refreshSessionRunControls === 'function') refreshSessionRunControls();
  const b = $('#a-term');
  if (!b) return;
  const name = takenOver(S.sel);
  const paneOpen = !!name && !$('#termpane').classList.contains('hidden');
  const contentView = SessionContentView.sync();
  const sdk = $('#a-sdk');
  if (sdk) sdk.hidden = !SdkView.available(S.sel, S.agent);
  const hasChat = sessionHasChatView(S.sel);
  const terminalVisible = !contentView && paneOpen && (T.mode === 'full' || !hasChat || (MOBILE.matches && !sessionTerminalFirst(S.sel)));
  const terminalSelected = terminalVisible || (!hasChat && !contentView);
  b.innerHTML = uiIcon('terminal');
  b.title = b.ariaLabel = '终端';
  b.setAttribute('aria-expanded', String(terminalVisible));
  b.setAttribute('aria-pressed', String(terminalSelected));
  b.classList.toggle('on', terminalSelected);
  const chat = $('#a-chat');
  if (chat) {
    chat.hidden = !hasChat;
    chat.style.display = hasChat ? '' : 'none';
    const chatActive = hasChat && !contentView && !terminalVisible;
    chat.setAttribute('aria-pressed', String(chatActive));
    chat.classList.toggle('on', chatActive);
  }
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
  if (view.sideThreadScanQueued) return;
  view.sideThreadScanQueued = true;
  queueMicrotask(() => {
    view.sideThreadScanQueued = false;
    if (!T.views.has(view.name)) return;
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
  if (!termPaneRenderable(view)) return;
  const host = view.host, term = view.term, buffer = term.buffer?.active;
  let offset = 0;
  if (!view.finalScreen && visualKeyboardOpen() && buffer) {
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
  host.style.setProperty('--terminal-viewport-offset', `${-offset}px`);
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
  layoutTermPane();
  renderTakeoverBtn();
  try { await terminalFontReady; } catch { /* 字体失败时继续用 Consola/monospace */ }
  if (!terminalSupported(name, !auto)) {
    if (openEpoch === termOpenEpoch) {
      pane.classList.add('hidden');
      $('#right').classList.remove('term-full');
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
  if (typeof sessionTerminalFirst === 'function' && sessionTerminalFirst()) {
    T.mode = T.mode === 'full' ? 'collapsed' : 'full';
    store.set('termmode', T.mode);
    rememberTermLayout(name);
    layoutTermPane();
    renderTakeoverBtn();
    if (T.mode === 'full') return openTermPane(name);
    fitTerm(true, true);
    return;
  }
  if (!MOBILE.matches) {
    // 分屏状态点按钮也进入纯终端；下一次再切到纯对话。
    T.mode = T.mode === 'full' ? 'collapsed' : 'full';
    store.set('termmode', T.mode);
    rememberTermLayout(name);
    layoutTermPane();
    renderTakeoverBtn();
    if (T.mode === 'full') return openTermPane(name);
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
  renderTakeoverBtn();
}

function layoutTermPane() {
  const pane = $('#termpane');
  const right = $('#right');
  const desktop = !MOBILE.matches;
  const paneOpen = !pane.classList.contains('hidden');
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
  }
}

// ---------------------------------------------------------------- 输入框
// 已接管的会话在消息流底部给个输入框, 不必展开整个终端就能说话。
const COMPOSER_MAX_FILES = 12;
const COMPOSER_MAX_FILE_BYTES = 512 * 1024 * 1024;
const ATTACH_ACCEPT = { image: 'image/*', video: 'video/*', audio: 'audio/*', file: '' };

async function chooseAttachmentFiles(type, input, addFiles) {
  input.accept = ATTACH_ACCEPT[type] ?? '';
  input.dataset.kind = type;
  input.removeAttribute('capture');
  if (type === 'file' && /Android/i.test(navigator.userAgent)) {
    // Chromium's Android chooser treats octet-stream as all openable files,
    // without the camera/recorder intents added for an empty accept or */*.
    input.accept = 'application/octet-stream';
    if (typeof window.showOpenFilePicker === 'function') {
      let handles;
      try {
        handles = await window.showOpenFilePicker({multiple: true, excludeAcceptAllOption: false});
      } catch (error) {
        if (error.name === 'AbortError') return;
        if (error.name !== 'NotSupportedError' && error.name !== 'SecurityError') {
          await appAlert('选择文件失败：' + (error.message || String(error)));
          return;
        }
      }
      if (handles) {
        try {
          const files = await Promise.all(handles.map(handle => handle.getFile()));
          if (files.length) addFiles(files);
        } catch (error) {
          await appAlert('读取所选文件失败：' + (error.message || String(error)));
        }
        return;
      }
    }
  }
  input.click();
}

const composerDrafts = new Map();
const composerDraftAliases = new Map();
const composerInputHistoryCache = new Map();
const composerHistoryPicker = {
  open: false, uid: null, items: [], index: -1, seq: 0,
};
let composerUid = null;
let composerDraftSeq = 0;
let lastMessageSelection = '';
let lastMessageSelectionUid = null;

// Input content is owned by the server. Only unsent File objects live in RAM.
const conversationSendEnabled = () => SessionDockCapabilities.config.conversation_send === true;
// Only a successful node observation can rule out draft reads.
const nodeConversationDraftEnabled = node => !HUB_MODE
  || observedNodeCapabilities.get(node)?.conversation_send !== false;
const conversationDraftEnabled = uid => conversationSendEnabled() && nodeConversationDraftEnabled(nodeOf(uid));
const newComposerDraft = () => ({text:'', attachments:[], quotes:[], nextAttachmentNumber:1,
  revision:0, editVersion:0, savedVersion:0});
const composerHydrations = new Map();
let composerDraftWrites = Promise.resolve();
const composerSaveQueues = new Map();
function composerDraftOwner(uid) {
  const seen = new Set();
  while (composerDraftAliases.has(uid) && !seen.has(uid)) {
    seen.add(uid); uid = composerDraftAliases.get(uid);
  }
  return uid;
}
function restoreComposerDraftRecord(record, uid) {
  const draft = Object.assign(newComposerDraft(), record || {});
  delete draft.saved;
  // Optional/nullable fields in old server records must retain editor defaults.
  draft.text ??= '';
  draft.attachments ??= [];
  draft.quotes ??= [];
  for (const attachment of draft.attachments) {
    attachment.status = ''; attachment.preview = '';
    // The server resolved this draft through the requested session identity.
    // Report handoff/restart can leave an older UID in its stored metadata.
    if (uid && attachment.uploaded?.upload_id) {
      attachment.uploaded = {...attachment.uploaded, uid, node:nodeOf(uid) || ''};
    }
  }
  return ensureComposerAttachmentNumbers(draft);
}
function composerDraft(uid = composerUid, create = true) {
  uid = composerDraftOwner(uid);
  if (!uid) return null;
  if (!composerDrafts.has(uid) && create) composerDrafts.set(uid, newComposerDraft());
  if (create) hydrateComposerDraft(uid);
  return composerDrafts.get(uid) || null;
}
function composerDraftRecord(draft, uid) {
  return {text:draft.text, quotes:draft.quotes.map(item => ({...item})),
    attachments:draft.attachments.map(item => ({id:item.id, number:item.number, kind:item.kind,
      uploaded:item.uploaded, file:{name:item.file.name, size:item.file.size,
        type:item.file.type, lastModified:item.file.lastModified}})),
    nextAttachmentNumber:draft.nextAttachmentNumber, requestId:draft.requestId,
    ...(draft.sdkSubmission ? {sdkSubmission:draft.sdkSubmission} : {}),
    ...(draft.continuation_title ? {continuation_title:draft.continuation_title} : {}),
    requestText:draft.requestText, session:{...draft.session, uid},
    ...(draft.report_prompt ? {report_prompt:draft.report_prompt,report_text:draft.report_text} : {})};
}
async function priorComposerSubmission(uid,id,report=false) {
  const query=new URLSearchParams({uid,[report?'report_request_id':'request_id']:id});
  const response=await fetch(appUrl('api/session/conversation?'+query),{
    cache:'no-store', signal:AbortSignal.timeout(12000)});
  const data=await response.json();
  if (response.status===404) return null;
  if (!response.ok || data.error) throw new Error(data.error || `HTTP ${response.status}`);
  return data;
}
function acceptComposerServerRevision(draft,row) {
  if (!row || row.revision<=draft.revision) return;
  const value=row.value;
  const empty=!value?.text && !value?.attachments?.length && !value?.quotes?.length;
  const same=value?.text===draft.text
    && JSON.stringify((value?.attachments || []).map(a=>a.id))===JSON.stringify(draft.attachments.map(a=>a.id))
    && JSON.stringify(value?.quotes || [])===JSON.stringify(draft.quotes);
  if (empty || same) draft.revision=row.revision;
}
// The server owns delivery, deduplication and the per-session CLI state
// object (docs/cli-state.md). Queued sends are read from that object, which
// arrives in view packets (`cli`) and CHECK responses; nothing is guessed here.
function applyCliState(uid, cli, {status = true} = {}) {
  const draft = composerDrafts.get(composerDraftOwner(uid));
  if (!draft || !cli || typeof cli !== 'object') return;
  if (Number.isFinite(cli.observed_at) && Number.isFinite(draft.cli?.observed_at)
      && cli.observed_at < draft.cli.observed_at) return;
  const priorBusy = draft.cli?.instance?.busy;
  draft.cli = cli;
  if (status && cli.input && takenOver(uid)) {
    updateComposerInputStatus(uid, {ok: cli.input.state === 'ready', input: cli.input});
  }
  if (composerDraftOwner(composerUid) === composerDraftOwner(uid)) renderQueuedSends(composerUid);
  if (priorBusy !== cli.instance?.busy && composerDraftOwner(composerUid) === composerDraftOwner(uid))
    renderComposerInputStatus();
  paintTurn(uid);
}
/** Queued sends live in one `#queued-sends` block after the activity row so
 *  turn sealing, tool grouping and time dividers never treat them as history.
 *  app.js removes the block before appending records; the tail render
 *  restores it. Interrupted or lost rows can be closed. */
function queuedSendDiagnostics() {
  const uid = S.sel;
  const cli = uid && !S.agent ? composerDrafts.get(composerDraftOwner(uid))?.cli : null;
  return {
    observed_at: cli?.observed_at ?? null,
    instance: cli?.instance ?? null,
    input: cli?.input ? {state: cli.input.state, code: cli.input.code} : null,
    queued: (cli?.queued || []).map(item => ({request_id: item.request_id,
      state: item.state, sent_at: item.sent_at, cli_queued_at: item.cli_queued_at ?? null})),
    rendered: [...document.querySelectorAll('#queued-sends .queued-send')].map(node => ({
      request_id: node.dataset.requestId, state: node.dataset.state,
      cli_queued: node.dataset.cliQueued === '1',
      dismissible: !!node.querySelector('.queued-send-dismiss'),
      visible: !!node.getClientRects().length,
    })),
  };
}
function renderQueuedSends(uid = composerUid) {
  // A new session waits on its stage page until the first native record;
  // its queued text goes under the stage text instead of a message list.
  const box = $('#msgs'), stage = box ? null : $('#detail .new-session-wait');
  $('#queued-sends')?.remove();
  scheduleBrowserSnapshot('queued-sends');
  if (!box && !stage) return;
  const draft = uid && uid === S.sel && !S.agent ? composerDrafts.get(composerDraftOwner(uid)) : null;
  // Esc right after Enter makes Claude put the prompt back into its editor
  // while its user record stays in history (BUG-20260928-235840-93d732).
  box?.querySelectorAll('.returned-to-cli').forEach(node => node.remove());
  if (box && draft?.cli?.input?.code === 'cli_input_returned') {
    const users = box.querySelectorAll('.msg[data-role="user"]:not(.queued-send)');
    users[users.length - 1]?.appendChild(
      el('small', 'queued-send-state returned-to-cli', '已被 Esc 退回终端输入框，CLI 未处理'));
  }
  const rows = Array.isArray(draft?.cli?.queued) ? draft.cli.queued : [];
  if (!rows.length) return;
  const block = el('div', 'queued-sends');
  block.id = 'queued-sends';
  block.setAttribute('role', 'status');
  block.setAttribute('aria-live', 'polite');
  for (const item of rows) {
    const lost = item.state === 'lost';
    const interrupted = item.state === 'interrupted';
    const returned = item.state === 'returned';
    const rejected = item.state === 'rejected';
    const text = String(item.text || '');
    // The CLI's own enqueue record means it holds the text until its current step ends.
    const inCli = !lost && !interrupted && !returned && !rejected && item.cli_queued_at != null;
    const state = lost ? '未送达，请到终端查看'
      : interrupted ? 'CLI 已中断，未确认处理，请到终端查看'
      : returned ? '已从 CLI 队列退回编辑区，未确认处理，请到终端查看'
      : rejected ? 'CLI 已拒绝命令：' + String(item.error || '未知命令')
      : inCli ? '已进入 CLI 队列，当前步骤结束后处理' : '已发送，等待 CLI 处理';
    const {card: n, actions} = ConversationUI.queuedMessage(text, state, {uid, className: lost ? 'lost' : ''});
    n.dataset.requestId = item.request_id;
    n.dataset.state = item.state || 'queued';
    if (inCli) n.dataset.cliQueued = '1';
    if (lost || interrupted || returned || rejected || /^\s*\/\S+/.test(text)) {
      const close = el('button', 'queued-send-dismiss', '关闭');
      close.type = 'button';
      close.title = '仅关闭此发送提示，不取消或重发 CLI 输入';
      close.onclick = () => dismissQueuedSend(uid, item.request_id);
      actions.appendChild(close);
    }
    block.appendChild(n);
  }
  if (box) box.appendChild(block);
  else stage.insertAdjacentElement('afterend', block);
}
async function dismissQueuedSend(uid, requestId) {
  try {
    await post('api/session/conversation/queued/dismiss', {uid, request_id: requestId});
  } catch { /* The next CLI-state packet shows whether it is still queued. */ }
  const draft = composerDrafts.get(composerDraftOwner(uid));
  if (Array.isArray(draft?.cli?.queued)) {
    draft.cli.queued = draft.cli.queued.filter(item => item.request_id !== requestId);
  }
  renderQueuedSends(uid);
}
async function consumeComposerSubmission(uid,text,attachments,quotes) {
  const owner=composerDraftOwner(uid),draft=composerDrafts.get(owner);
  if (!draft) return;
  delete draft.sendNotice;
  delete draft.sdkSubmission;delete draft.requestId;delete draft.requestText;delete draft.report_prompt;delete draft.report_text;delete draft.continuation_title;
  if (draft.text===text) draft.text='';
  const files=new Set(attachments.map(a=>a.id)),quoted=new Map(quotes.map(q=>[q.id,q.text]));
  for (const item of draft.attachments.filter(a=>files.has(a.id))) {
    if (item.preview) URL.revokeObjectURL(item.preview);
  }
  draft.attachments=draft.attachments.filter(a=>!files.has(a.id));
  draft.quotes=draft.quotes.filter(q=>quoted.get(q.id)!==q.text);
  if (!draft.text && !draft.attachments.length && !draft.quotes.length) draft.nextAttachmentNumber=1;
  // SEND already durably consumed this revision. Save any remaining/new edits
  // in the background; network latency here must not delay the successful UI.
  persistComposerDraft(owner);refreshComposerDraft(owner);
}
async function readServerComposerDraft(uid) {
  const url = 'api/session/conversation?' + new URLSearchParams({uid});
  const traceId = crypto.randomUUID();
  const fields = {uid, traceId};
  const started = performance.now(), timeoutMs = 12000;
  let phase = 'headers', status = null, headersMs = null;
  const controller = new AbortController();
  const deadline = browserRequestDeadline(() => controller.abort(), timeoutMs);
  deadline.restart();
  const timing = {};
  browserAuditEvent?.('http.request.started', {url, method:'GET'}, fields);
  try {
    const response = await browserTimedFetch(url, {cache:'no-store', signal:controller.signal,
      headers:{'X-SessionDock-Trace':traceId, 'X-SessionDock-Page':TERM_PAGE_ID,
        'X-SessionDock-Build':BUILD_ID}}, timing);
    status = response.status;
    headersMs = Math.round(performance.now() - started);
    phase = 'body';
    browserAuditEvent?.('http.response.headers', {url, status, headers_ms:headersMs}, fields);
    const data = await response.json();
    phase = 'response';
    if (!response.ok || data.error) throw new Error(data.error || `HTTP ${response.status}`);
    // Record transport metadata only: draft text and attachments stay private.
    browserAuditEvent?.('http.response.received', {url, status, ok:true,
      headers_ms:headersMs, duration_ms:Math.round(performance.now() - started)}, fields);
    return data.draft;
  } catch (error) {
    if (controller.signal.aborted) {
      error = new Error('草稿读取超时，连接恢复后会自动重试');
      error.name = 'TimeoutError';
    }
    browserAuditEvent?.('http.request.failed', {url, error:String(error), phase, status,
      headers_ms:headersMs, timeout_ms:timeoutMs, online:navigator.onLine,
      visibility:document.visibilityState, duration_ms:Math.round(performance.now() - started)},
    {...fields, severity:'warning'});
    auditBrowserTransportFailure('draft_read', phase, error, timing, deadline, fields);
    throw error;
  } finally { deadline.clear(); }
}
// Read old browser copies once; never write new input into browser storage.
// Migration copies legacy File bytes to the server before removing verified originals.
let legacyComposerDatabase;
async function oldComposerDatabase() {
  if (legacyComposerDatabase !== undefined) return legacyComposerDatabase;
  legacyComposerDatabase = null;
  if (!globalThis.indexedDB?.databases) return null;
  const databases = await indexedDB.databases();
  if (!databases.some(db => db.name === STORAGE_PREFIX + 'composer-drafts')) return null;
  legacyComposerDatabase = await new Promise((resolve, reject) => {
    const request = indexedDB.open(STORAGE_PREFIX + 'composer-drafts');
    request.onsuccess = () => resolve(request.result);
    request.onerror = () => reject(request.error);
  });
  return legacyComposerDatabase;
}
async function importLegacyComposer(uid) {
  let record = store.get('composerDraft.' + uid, null);
  const db = await oldComposerDatabase();
  if (db) {
    const indexed = await new Promise((resolve, reject) => {
      const request = db.transaction('drafts').objectStore('drafts').get(uid);
      request.onsuccess = () => resolve(request.result);
      request.onerror = () => reject(request.error);
    });
    if (indexed && (!record || (+indexed.revision || 0) > (+record.revision || 0))) record = indexed;
  }
  const oldQueue=store.get('queuedMessages',[]).find(([key])=>key===uid)?.[1];
  if (oldQueue?.length) {
    const imported=await post('api/session/conversation/import',{uid,value:{legacy_queue:oldQueue}});
    if (imported.error) throw new Error(imported.error);
    const remaining=store.get('queuedMessages',[]).filter(([key])=>key!==uid);
    if (remaining.length) store.set('queuedMessages',remaining);
    else localStorage.removeItem(STORAGE_PREFIX+'queuedMessages');
  }
  if (!record || record.removed) return null;
  const converted=structuredClone(record);
  const attachments=[...(converted.attachments || []),
    ...(converted.saved || []).flatMap(item=>item.attachments || [])];
  if (db) for (const item of attachments) {
    if (item.uploaded?.upload_id) continue;
    const file=await new Promise((resolve,reject) => {
      const request=db.transaction('files').objectStore('files').get(uid+'\0'+item.id);
      request.onsuccess=()=>resolve(request.result);request.onerror=()=>reject(request.error);
    });
    if (!(file instanceof Blob)) continue;
    const url=new URL(appUrl('api/session/conversation/attachment'));
    url.searchParams.set('uid',uid);url.searchParams.set('id','legacy-'+item.id);
    url.searchParams.set('name',item.file.name);
    const response=await fetch(url,{method:'POST',headers:{'Content-Type':item.file.type || 'application/octet-stream'},body:file});
    const uploaded=await response.json();
    if (!response.ok || uploaded.error) throw new Error(uploaded.error || `HTTP ${response.status}`);
    item.uploaded={...uploaded,uid};
  }
  const result=await post('api/session/conversation/import',{uid,value:converted});
  if (result.error) throw new Error(result.error);
  // Delete browser originals only after every existing File has a durable
  // server reference. Unknown/missing bytes keep their original recovery store.
  if (attachments.every(item=>item.uploaded?.upload_id)) {
    if (db) await new Promise((resolve,reject) => {
      const transaction=db.transaction(['drafts','files'],'readwrite');
      transaction.objectStore('drafts').delete(uid);
      const prefix=uid+'\0';
      const request=transaction.objectStore('files').openKeyCursor(IDBKeyRange.bound(prefix,prefix+'\uffff'));
      request.onsuccess=()=>{const cursor=request.result;if (cursor){transaction.objectStore('files').delete(cursor.key);cursor.continue();}};
      transaction.oncomplete=resolve;transaction.onabort=transaction.onerror=()=>reject(transaction.error);
    });
    localStorage.removeItem(STORAGE_PREFIX+'composerDraft.'+uid);
    const remaining=store.get('composerDraftUids',[]).filter(key=>key!==uid);
    if (remaining.length) store.set('composerDraftUids',remaining);
    else localStorage.removeItem(STORAGE_PREFIX+'composerDraftUids');
  }
  return {record:converted,db};
}
function hydrateComposerDraft(uid, retry = false) {
  uid = composerDraftOwner(uid);
  if (composerHydrations.has(uid)) {
    if (!retry || !composerDrafts.get(uid)?.loadFailed || composerDrafts.get(uid)?.loading)
      return composerHydrations.get(uid);
    composerHydrations.delete(uid);
  }
  if (!conversationDraftEnabled(uid)) return Promise.resolve();
  const task = (async () => {
    const draft = composerDrafts.get(uid);
    if (!draft) return;
    draft.loading = true;
    try {
      const legacy = await importLegacyComposer(uid);
      const row = await readServerComposerDraft(uid);
      // A page that has never saved adopts the server revision even when
      // typing began before this read returned; keeping revision 0 would get
      // every later save refused. A page that has saved keeps its CAS
      // baseline, and the save path rebases on a conflict.
      if (!draft.savedVersion) draft.revision = row.revision;
      if (uid.startsWith('report:') && row.value?.session?.kind==='bug-report'
          && row.value.session.uid && !row.value.session.uid.startsWith('report:')) {
        draft.handedOffSession=row.value.session;return;
      }
      if (!draft.editVersion && row.value && !row.value.removed) {
        for (const field of ['sdkSubmission','requestId','requestText','report_prompt','report_text','continuation_title']) delete draft[field];
        Object.assign(draft, restoreComposerDraftRecord(row.value, uid), {revision:row.revision});
        if (legacy?.db) await Promise.all(draft.attachments.map(async item => {
          if (item.uploaded?.upload_id) return;
          const file = await new Promise((resolve, reject) => {
            const request = legacy.db.transaction('files').objectStore('files').get(uid + '\0' + item.id);
            request.onsuccess = () => resolve(request.result);
            request.onerror = () => reject(request.error);
          });
          if (file) {
            item.file = new File([file], item.file.name, {type:item.file.type,
              lastModified:item.file.lastModified});
            if (item.kind === 'image') item.preview = URL.createObjectURL(item.file);
          }
        }));
      } else if (draft.editVersion && !draft.savedVersion && row.value && !row.value.removed) {
        mergeEarlyComposerEdit(draft, restoreComposerDraftRecord(row.value, uid), uid);
      }
      draft.storageError = '';
      draft.loadFailed = false;
    } catch (error) {
      draft.storageError = '服务端草稿读取失败，当前输入保留：' + (error.message || error);
      draft.loadFailed = true;
    } finally {
      draft.loading = false;
      refreshComposerDraft(composerDraftOwner(uid)); syncComposerUnloadProtection();
    }
  })();
  composerHydrations.set(uid, task);
  return task;
}
/** Keystrokes landed before the first server read returned. The server text,
 *  attachments and quotes come first, the early input follows, and the merge
 *  replaces the queued save so the server never loses either side. */
function mergeEarlyComposerEdit(draft, server, uid) {
  if (server.text && !draft.text.startsWith(server.text)) {
    draft.text = server.text + (draft.text ? '\n' + draft.text : '');
  }
  draft.attachments = [...server.attachments,
    ...draft.attachments.filter(a => !server.attachments.some(b => b.id === a.id))];
  draft.quotes = [...server.quotes, ...draft.quotes.filter(q => !server.quotes.some(s => s.id === q.id))];
  draft.nextAttachmentNumber = Math.max(draft.nextAttachmentNumber || 1, server.nextAttachmentNumber || 1);
  if (!draft.session && server.session) draft.session = server.session;
  ensureComposerAttachmentNumbers(draft);
  queueComposerSave(draft, uid);
}
/** Replace the editor with a newer server row. Attachment objects this page
 *  already holds stay the same objects, so their File bytes, previews and
 *  in-flight uploads survive; only their server-side fields are refreshed. */
function adoptServerDraft(draft, row, uid) {
  const next = restoreComposerDraftRecord(row.value, uid);
  next.attachments = next.attachments.map(a => {
    const local = draft.attachments.find(b => a.id === b.id);
    if (!local) return a;
    local.number = a.number;
    if (a.kind) local.kind = a.kind;
    if (a.uploaded?.upload_id && (!local.uploaded?.upload_id
        || local.uploaded.upload_id === a.uploaded.upload_id)) local.uploaded = a.uploaded;
    return local;
  });
  for (const a of draft.attachments) if (a.preview && !next.attachments.some(b => a.id === b.id)) URL.revokeObjectURL(a.preview);
  for (const field of ['sdkSubmission','requestId','requestText','report_prompt','report_text','continuation_title']) delete draft[field];
  Object.assign(draft, next, {revision: row.revision, editVersion: draft.editVersion,
    savedVersion: draft.editVersion, storageError: ''});
  return draft;
}
let composerFollowBusy = false, composerFollowedAt = 0, composerFollowPushed = false;
/** An idle page follows a newer server draft: the device that is typing wins
 *  and the others catch up. Nothing is adopted over unsaved local edits.
 *  A browser SDK submission retains its draft until the sender observes its
 *  receipt. Report workers submit in the background and settle on the server.
 *  `revision` is the server revision a poll reported; null forces a read,
 *  throttled to once a second. */
async function followServerDraft(uid, revision = null) {
  if (SessionDockNetwork.paused) return false;
  const owner = composerDraftOwner(uid), draft = composerDrafts.get(owner);
  const awaitingSdkReply = () => draft.sdkSubmission && !String(draft.sdkSubmission.id).startsWith('report-send:');
  if (!draft || !conversationDraftEnabled(uid) || draft.loading || draft.loadFailed || draft.handedOffSession
      || awaitingSdkReply() || composerSending || composerFollowBusy || composerSaving.has(draft) || composerPendingSaves.has(draft)
      || draft.editVersion !== draft.savedVersion) return false;
  if (revision !== null && revision <= draft.revision) return false;
  if (revision === null && performance.now() - composerFollowedAt < 1000) return false;
  composerFollowBusy = true;
  const version = draft.editVersion;
  try {
    const row = await readServerComposerDraft(uid);
    composerFollowedAt = performance.now();
    if (!row || row.revision <= draft.revision || draft.editVersion !== version
        || awaitingSdkReply() || composerSaving.has(draft) || composerSending) return false;
    adoptServerDraft(draft, row, uid);
    refreshComposerDraft(owner); syncComposerUnloadProtection();
    return true;
  } catch {
    return false; // The next poll, focus or switch reads again.
  } finally {
    composerFollowBusy = false;
    if (composerFollowPushed) { composerFollowPushed = false; void followPushedDraft(); }
  }
}
/** A draft changed on the server (UI event): read it now instead of at the
 *  next input CHECK. A read already in flight may predate that write. */
function followPushedDraft() {
  if (SdkView.pane) void CodexSdkCompose.follow(SdkView.active);
  if (!composerUid) return;
  if (composerFollowBusy) { composerFollowPushed = true; return; }
  void followServerDraft(composerUid, Infinity);
}
function refreshComposerDraft(uid) {
  if (composerUid === uid) {
    const ta = $('#cinput'),text=composerDrafts.get(uid)?.text || ''; if (ta.value!==text) { PathCompletion.close(ta); ta.value=text; }
    renderComposerItems(); autoGrow(ta);
  }
  if (uid === BUG_REPORT_DRAFT_UID) {
    const ta = $('#bug-report-description'),text=composerDrafts.get(uid)?.text || ''; if (ta.value!==text) ta.value=text;
    renderBugReportItems(); autoGrow(ta); noteBugReportDraftNode();
  }
}
const composerPendingSaves=new Map();
const composerSaving=new Set();
function queueComposerSave(draft, uid, waitForPause = false) {
  const pending = {uid, version:++draft.editVersion, value:composerDraftRecord(draft,uid)};
  let pause = composerPendingSaves.get(draft)?.pause;
  if (pause) clearTimeout(pause.timer);
  if (waitForPause) {
    // Each saved revision can wake the session behind the report dialog.
    // Keep one save pending while typing, even if the server is fast.
    if (!pause) {
      pause = {};
      pause.wait = new Promise(resolve => { pause.release = resolve; });
    }
    pending.pause = pause;
    pause.timer = setTimeout(() => { delete pending.pause; pause.release(); }, 650);
  } else {
    pause?.release();
  }
  composerPendingSaves.set(draft, pending);
  syncComposerUnloadProtection();
}
function persistComposerDraft(uid = composerUid, {waitForPause = false} = {}) {
  uid = composerDraftOwner(uid);
  const draft = composerDrafts.get(uid);
  if (!draft) return Promise.resolve(false);
  if (uid === BUG_REPORT_DRAFT_UID) noteBugReportDraftNode();
  // Draft storage remains available across deployments; only SEND is build-gated.
  queueComposerSave(draft, uid, waitForPause);
  if (composerSaving.has(draft)) return composerSaveQueues.get(draft);
  composerSaving.add(draft);
  const task=(async () => {
    await new Promise(resolve=>setTimeout(resolve,150));
    try {
      await hydrateComposerDraft(uid, true);
      if (draft.loadFailed) return false; // Keep the read error; never wrap it again.
      if (!conversationSendEnabled()) throw new Error('草稿保存未启用');
      while (composerPendingSaves.has(draft)) {
        const pending = composerPendingSaves.get(draft);
        if (pending.pause) {
          await pending.pause.wait;
          if (composerPendingSaves.get(draft) !== pending) continue;
        }
        composerPendingSaves.delete(draft);
        let data=await post('api/session/conversation',{uid:pending.uid,revision:draft.revision,value:pending.value}, {timeoutMs:12000});
        for (let attempt=0;data.code==='draft_revision' && attempt<2;attempt++) {
          // Another page saved first. This page is the one still editing, so
          // its input wins: rebase onto the server revision and save again.
          // A verified rollout rebind can carry this editor to a different
          // draft, whose revision may be lower (including zero).
          const row=await readServerComposerDraft(pending.uid);
          draft.revision=row.revision;
          data=await post('api/session/conversation',{uid:pending.uid,revision:draft.revision,value:pending.value}, {timeoutMs:12000});
        }
        if (data.reload) throw new Error(data.error || '页面已更新，请重新加载后再提交');
        if (data.error) throw new Error(data.error);
        draft.revision=data.draft.revision;draft.savedVersion=pending.version;draft.storageError='';
      }
      for (const attachment of draft.attachments) {
        if (attachment.uploaded?.upload_id && attachment.status === 'failed') {
          attachment.status = 'ready'; attachment.error = ''; delete attachment.uploadRetryAt;
        }
      }
      return true;
    } catch (error) {
      draft.storageError='服务端草稿保存失败，当前输入保留：'+(error.message || error);
      return false;
    } finally {
      composerSaving.delete(draft);syncComposerUnloadProtection();
      const owner = composerDraftOwner(uid);
      if (owner === BUG_REPORT_DRAFT_UID) {
        renderSavedComposerInputs($('#bug-report-items'), draft);
      } else if (composerDraftOwner(composerUid) === owner) {
        renderSavedComposerInputs($('#compose-items'), draft);
      }
    }
  })();
  composerSaveQueues.set(draft,task);
  composerDraftWrites=Promise.all([...composerSaveQueues.values()]);
  return task;
}
// Retry storage, never SEND: keep unsaved text/Files in memory until the
// transport recovers, including a report dialog whose first read failed.
let composerRecoveryBusy = false;
async function recoverComposerDrafts() {
  if (globalThis.SessionDockSleep?.sleeping || SessionDockNetwork.reason === 'login') return;
  if (composerRecoveryBusy || document.hidden || !navigator.onLine || composerSending) return;
  composerRecoveryBusy = true;
  try {
    for (const [uid, draft] of composerDrafts) {
      for (const attachment of draft.attachments) {
        if (attachment.status === 'failed' && attachment.uploadRetryAt <= Date.now()
            && attachment.file instanceof Blob && !attachment.staging) {
          const options = uid === BUG_REPORT_DRAFT_UID ? {node:bugReportNode(), render:renderBugReportItems} : {};
          void stageComposerAttachment(attachment, uid, options);
        }
      }
      if (!conversationDraftEnabled(uid) || !draft.storageError || draft.loading || composerSaving.has(draft)
          || draft.handedOffSession) continue;
      if (draft.loadFailed) await hydrateComposerDraft(uid, true);
      if (!draft.loadFailed && draft.editVersion > draft.savedVersion) await persistComposerDraft(uid);
    }
  } finally { composerRecoveryBusy = false; }
}
setInterval(recoverComposerDrafts, 3000);
addEventListener('online', recoverComposerDrafts);

const composerUnloadWarning = event => {event.preventDefault(); event.returnValue = '';};
let composerUnloadProtected = false;
function syncComposerUnloadProtection() {
  const pending = [...composerDrafts.values()].some(draft => draft.editVersion > draft.savedVersion
    || draft.attachments.some(item => !item.uploaded?.upload_id && item.file instanceof Blob));
  if (pending === composerUnloadProtected) return;
  composerUnloadProtected = pending;
  if (pending) window.addEventListener('beforeunload', composerUnloadWarning);
  else window.removeEventListener('beforeunload', composerUnloadWarning);
}
function renderSavedComposerInputs(box, draft) {
  const prior = box.querySelector(':scope > .draft-send-error');
  if (draft.sendNotice) {
    const notice = prior || el('div', 'draft-save-error draft-send-error');
    notice.setAttribute('role', 'status'); notice.textContent = draft.sendNotice;
    if (!prior) box.append(notice);
  } else prior?.remove();
  const existing = box.querySelector(':scope > .draft-save-error[role="alert"]');
  if (!draft.storageError) { existing?.remove(); return; }
  if (existing) { existing.textContent = draft.storageError; return; }
  const error = el('div', 'draft-save-error', draft.storageError);
  error.setAttribute('role','alert'); box.append(error);
}

// Discovery is once per node, not once per all-node batch. An unavailable
// peer must not make every successful peer re-read its drafts on each poll.
const composerServerRecoveries = new Map();
function recoverServerComposerDrafts() {
  if (!conversationSendEnabled() || document.hidden) return Promise.resolve();
  const nodes = HUB_MODE ? Nodes.list : [{id: '', online: true}];
  const tasks = [];
  for (const node of nodes) {
    if (!nodeConversationDraftEnabled(node.id)) continue;
    let state = composerServerRecoveries.get(node.id);
    if (!state) {
      state = {done: false, request: null, failures: 0, retryAt: 0, online: node.online};
      composerServerRecoveries.set(node.id, state);
    }
    if (state.online === false && node.online === true) state.retryAt = 0;
    state.online = node.online;
    if (state.request) { tasks.push(state.request); continue; }
    if (state.done || node.online === false || Date.now() < state.retryAt) continue;
    state.request = recoverServerComposerNode(node.id, state).finally(() => { state.request = null; });
    tasks.push(state.request);
  }
  return Promise.all(tasks);
}
async function recoverServerComposerNode(node, state) {
  const controller = new AbortController();
  const timer = setTimeout(() => controller.abort(), 12000);
  try {
    const url = appUrl('api/session/conversation/drafts' + (node ? '?node=' + node : ''));
    const response = await fetch(url, {cache: 'no-store', signal: controller.signal});
    const data = await response.json();
    if (!response.ok || data.error) throw new Error(data.error || `HTTP ${response.status}`);
    let changed = false;
    for (const row of data.drafts || []) {
      if (!row.uid || row.uid.startsWith('report:') || composerDrafts.has(row.uid)) continue;
      const draft = restoreComposerDraftRecord(row.draft.value, row.uid); draft.revision = row.draft.revision;
      composerDrafts.set(row.uid, draft);
      changed = true;
    }
    state.done = true;
    state.failures = 0;
    // Apply successful peers immediately, without waiting for an offline peer.
    if (changed && S.sig && typeof renderSide === 'function') renderSide();
  } catch {
    state.retryAt = Date.now() + Math.min(300000, 30000 * 2 ** Math.min(state.failures++, 4));
  } finally { clearTimeout(timer); }
}

function deleteComposerDraftStorage(uid) {
  localStorage.removeItem(STORAGE_PREFIX + 'composerDraft.' + uid);
  const remaining = store.get('composerDraftUids', []).filter(key => key !== uid);
  if (remaining.length) store.set('composerDraftUids', remaining);
  else localStorage.removeItem(STORAGE_PREFIX + 'composerDraftUids');
}

/** Epoch seconds a pending row started: the receipt's `started`, else the
 *  row's own `created`, else `fallback`. A re-render must never invent a new
 *  one, or the row keeps changing its sidebar position. */
function pendingStartedAt(info, fallback = Date.now() / 1000) {
  const started = Number(info?.started);
  if (Number.isFinite(started) && started > 0) return started;
  const created = Date.parse(info?.created || '');
  return Number.isFinite(created) ? created / 1000 : fallback;
}

function rememberComposerSession(draft, info) {
  const previous = draft.session && draft.session.name === info.name ? Number(draft.session.started) : 0;
  draft.session = Object.fromEntries(['uid', 'name', 'source', 'cwd', 'node_id', 'node_name',
    'record_id', 'launch_id', 'instance_id', 'title', 'kind', 'report_id']
    .filter(key => info[key] != null).map(key => [key, info[key]]));
  // Once term/list drops the exited instance, the draft-retained sidebar row is
  // sorted by this stamp; keep the first one recorded for the same instance.
  const started = previous > 0 ? previous : pendingStartedAt(info, 0);
  if (started > 0) draft.session.started = started;
}

function syncComposerDraftBindings() {
  for (const [uid, draft] of [...composerDrafts]) {
    if (!uid.startsWith('tmux:') || !draft.session?.instance_id) continue;
    const row = (T.list || []).find(row => row.name === draft.session.name
      && row.instance_id === draft.session.instance_id && row.uid);
    if (row) migrateComposerDraft(uid, row.uid);
  }
}

function composerHistoryStamp(entry) {
  return `${entry?.end || 0}:${entry?.version?.head || ''}:${entry?.anchor || ''}`;
}

function nativeComposerHistory(messages) {
  return (messages || []).filter(message =>
    ['user', 'command'].includes(message?.role)
    && message.counted !== false && String(message.text || '').trim()
  ).map((message, index) => ({
    id: `native-${index}`, text: String(message.text), ts: message.ts || null,
  }));
}

async function composerHistoryItems(uid) {
  const entry = cache.get(viewKey(uid));
  let items;
  if (entry && !entry.partial) {
    items = nativeComposerHistory(entry.msgs);
  } else {
    const stamp = composerHistoryStamp(entry);
    const cached = composerInputHistoryCache.get(uid);
    if (cached?.stamp === stamp) {
      items = cached.items.map(item => ({ ...item }));
    } else {
      const query = new URLSearchParams({uid});
      const response = await fetch(appUrl(`api/session/input-history?${query}`));
      const data = await response.json();
      if (!response.ok || data.error) throw new Error(data.error || `HTTP ${response.status}`);
      items = (data.history || []).map((item, index) => ({
        id: `native-${index}`, text: String(item.text || ''), ts: item.ts || null,
      })).filter(item => item.text.trim());
      const resultStamp = `${data.end || 0}:${data.version?.head || ''}:${data.anchor || ''}`;
      composerInputHistoryCache.set(uid, {
        stamp: resultStamp, items: items.map(item => ({ ...item })),
      });
    }
  }
  return items.map(item => ({ ...item }));
}

function closeComposerHistory() {
  const box = $('#input-history');
  composerHistoryPicker.open = false;
  composerHistoryPicker.uid = null;
  composerHistoryPicker.seq++;
  box.classList.add('hidden');
  box.replaceChildren();
  if ($('#cinput').getAttribute('aria-controls') === box.id) $('#cinput').removeAttribute('aria-controls');
  $('#cinput').removeAttribute('aria-activedescendant');
}

function setComposerHistoryIndex(index) {
  const picker = composerHistoryPicker;
  if (!picker.open || !picker.items.length) return;
  picker.index = Math.max(0, Math.min(index, picker.items.length - 1));
  const box = $('#input-history');
  box.querySelectorAll('.input-history-item.selected').forEach(node => {
    node.classList.remove('selected');
    node.setAttribute('aria-selected', 'false');
  });
  const selected = box.querySelector(`[data-history-index="${picker.index}"]`);
  selected?.classList.add('selected');
  selected?.setAttribute('aria-selected', 'true');
  box.querySelector('.input-history-position').textContent =
    `${picker.index + 1} / ${picker.items.length}`;
  if (selected?.id) $('#cinput').setAttribute('aria-activedescendant', selected.id);
  selected?.scrollIntoView({block: 'nearest'});
}

function renderComposerHistory(state = 'ready') {
  const picker = composerHistoryPicker;
  const box = $('#input-history');
  box.replaceChildren();
  box.classList.remove('hidden');
  $('#cinput').setAttribute('aria-controls', box.id);
  const head = el('div', 'input-history-head');
  head.appendChild(el('span', '', '输入历史'));
  const position = el('span', 'input-history-position',
    state === 'loading' ? '加载中…'
      : `${Math.max(0, picker.index + 1)} / ${picker.items.length}`
        + (state === 'refreshing' ? ' · 加载全部…' : ''));
  head.appendChild(position);
  box.appendChild(head);
  if (state === 'loading' || !picker.items.length) {
    box.appendChild(el('div', 'input-history-empty',
      state === 'loading' ? '正在加载输入历史…' : '暂无输入历史'));
    return;
  }
  const list = el('div', 'input-history-list');
  picker.items.forEach((item, index) => {
    const button = el('button', 'input-history-item');
    button.type = 'button';
    button.id = `input-history-option-${index}`;
    button.dataset.historyIndex = index;
    button.setAttribute('role', 'option');
    button.setAttribute('aria-selected', 'false');
    const text = el('span', 'input-history-text');
    text.textContent = item.text.slice(0, 600);
    const meta = document.createElement('small');
    meta.textContent = item.ts ? fmtTime(item.ts) : `${index + 1}`;
    button.append(text, meta);
    button.onmouseenter = () => setComposerHistoryIndex(index);
    button.onmousedown = event => event.preventDefault();
    button.onclick = () => {
      setComposerHistoryIndex(index);
      acceptComposerHistory();
    };
    list.appendChild(button);
  });
  box.appendChild(list);
  setComposerHistoryIndex(picker.index);
}

async function openComposerHistory() {
  const ta = $('#cinput');
  const uid = composerUid;
  if (!uid || composerSending || ta.value !== '') return;
  closeAttachMenu();
  const seq = ++composerHistoryPicker.seq;
  Object.assign(composerHistoryPicker, {
    open: true, uid, items: [], index: -1,
  });
  const entry = cache.get(viewKey(uid));
  const seed = nativeComposerHistory(entry?.msgs);
  if (seed.length) {
    composerHistoryPicker.items = seed;
    composerHistoryPicker.index = seed.length - 1;
    renderComposerHistory(entry?.partial ? 'refreshing' : 'ready');
  } else {
    renderComposerHistory('loading');
  }
  try {
    const items = await composerHistoryItems(uid);
    if (!composerHistoryPicker.open || composerHistoryPicker.uid !== uid
        || composerHistoryPicker.seq !== seq || composerUid !== uid || ta.value !== '') return;
    const selected = composerHistoryPicker.items[composerHistoryPicker.index];
    composerHistoryPicker.items = items;
    const preserved = selected ? items.findLastIndex(item =>
      item.text === selected.text && item.ts === selected.ts) : -1;
    composerHistoryPicker.index = preserved >= 0 ? preserved : items.length - 1;
    renderComposerHistory();
  } catch (error) {
    if (!composerHistoryPicker.open || composerHistoryPicker.seq !== seq) return;
    composerHistoryPicker.items = [];
    composerHistoryPicker.index = -1;
    renderComposerHistory();
    $('#input-history .input-history-empty').textContent =
      `读取失败：${error.message || error}`;
  }
}

function acceptComposerHistory() {
  const picker = composerHistoryPicker;
  const item = picker.items[picker.index];
  if (!picker.open || !item) return false;
  const ta = $('#cinput');
  closeComposerHistory();
  ta.value = item.text;
  ta.dispatchEvent(new Event('input', {bubbles: true}));
  ta.focus();
  ta.setSelectionRange(ta.value.length, ta.value.length);
  return true;
}

function ensureComposerAttachmentNumbers(draft) {
  draft.attachments ||= [];
  const used = new Set();
  let next = Number.isInteger(draft.nextAttachmentNumber) && draft.nextAttachmentNumber > 0
    ? draft.nextAttachmentNumber : 1;
  for (const attachment of draft.attachments) {
    if (!Number.isInteger(attachment.number) || attachment.number < 1 || used.has(attachment.number)) {
      while (used.has(next)) next++;
      attachment.number = next++;
    }
    used.add(attachment.number);
    next = Math.max(next, attachment.number + 1);
  }
  draft.nextAttachmentNumber = next;
  return draft;
}

function migrateComposerDraft(fromUid, toUid) {
  if (!fromUid || !toUid || fromUid === toUid) return;
  const draft = composerDrafts.get(fromUid);
  if (!draft) return;
  // This is only called after the terminal instance is explicitly bound.
  // Never concatenate an already edited destination with another draft.
  const target = composerDrafts.get(toUid);
  if (target?.editVersion && (target.text || target.attachments.length || target.quotes.length)) return;
  composerDrafts.set(toUid, draft);
  for (const [key, value] of screenMenuTextDrafts) {
    if (!key.startsWith(`${fromUid}\0`)) continue;
    screenMenuTextDrafts.set(`${toUid}\0${key.slice(fromUid.length + 1)}`, value);
    screenMenuTextDrafts.delete(key);
  }
  composerDraftAliases.set(fromUid, toUid);
  composerDrafts.delete(fromUid);
  if (composerHydrations.has(fromUid)) composerHydrations.set(toUid, composerHydrations.get(fromUid));
  for (const attachment of draft.attachments) {
    if (attachment.uploaded?.uid === fromUid) attachment.uploaded.uid = toUid;
  }
  if (composerUid === fromUid) composerUid = toUid;
}

function switchComposerDraft(uid) {
  const ta = $('#cinput');
  if (composerUid === uid) return;
  resetComposerPendingNotice();
  closeComposerHistory();
  PathCompletion.close($('#cinput'));
  composerUid = uid;
  const draft = composerDraft(uid, !!uid);
  if (draft) {draft.inputStatus = null; draft.inputPrompt = null; draft.inputAnswer = null;
    draft.inputProbe = (draft.inputProbe || 0) + 1;}
  ta.value = draft?.text || '';
  renderComposerItems();
  autoGrow(ta);
  if (uid) {
    followServerDraft(uid); // Already hydrated: pick up edits saved elsewhere.
    pollComposerInput();
  }
}

/** Persisted agents already drop the composer once the pane leaves the list.
 *  Unpersisted launches keep a `tmux:` uid after exit, so hide it explicitly. */
function sessionComposerEnded(uid = S.sel) {
  if (!uid) return false;
  if (typeof T !== 'undefined' && T.ended?.has(uid)) return true;
  const name = String(uid).startsWith('tmux:')
    ? String(uid).slice(5)
    : (typeof takenOver === 'function' ? takenOver(uid) : null);
  const view = name && typeof T !== 'undefined' ? T.views?.get(name) : null;
  if (view?.ended || view?.retired) return true;
  const rows = typeof T === 'undefined' ? [] : [
    ...(typeof pendingTmuxSessions === 'function' ? pendingTmuxSessions() : []),
    ...(T.pending || []),
  ];
  const row = rows.find(item => item.uid === uid
    || (typeof pendingUid === 'function' && pendingUid(item.name) === uid));
  return !!row && ['exited', 'failed', 'stopping'].includes(pendingPhase(row));
}

function renderComposer() {
  // Embedded views own the visible editor. Refreshing the covered CLI editor
  // hydrates drafts and forces layout of the newly inserted SDK history.
  if (SessionContentView.kind) {
    $('#composer').classList.add('hidden');
    $('#conversation-status')?.classList.add('hidden');
    return;
  }
  const shell = typeof sessionIsPtyOnly === 'function' && sessionIsPtyOnly(S.sel);
  const hasChat = sessionHasChatView(S.sel);
  const enabled=(conversationSendEnabled() || shell) && (hasChat || shell);
  const name = enabled && sessionTerminalEnabled(S.sel) ? takenOver(S.sel) : null;
  const pending = enabled && String(S.sel || '').startsWith('tmux:');
  const receipt = pending && (T.pending || []).find(row => pendingUid(row.name) === S.sel);
  const restartable = conversationSendEnabled() && !shell && hasChat
    && ['exited', 'failed'].includes(receipt?.state)
    && receipt?.binding?.state !== 'confirmed';
  // Keep the conversation editor visible. Subagents share S.sel with their
  // parent, so their disabled editor must not load the parent's draft.
  const show = !!S.sel && (hasChat || shell) && (!shell || !S.agent
    && (restartable || (!sessionComposerEnded(S.sel) && !!(name || pending))));
  const box = $('#composer');
  box.classList.toggle('hidden', !show);
  $('#conversation-status')?.classList.toggle('hidden', !show && !S.agent);
  const first = typeof sessionTerminalFirst === 'function' && sessionTerminalFirst(S.sel);
  $('#right')?.classList.toggle('shell-session', !!shell);
  $('#right')?.classList.toggle('terminal-first', !!first);
  switchComposerDraft(show && !S.agent ? S.sel : null);
  if (show) { syncComposerMode(); renderComposerInputStatus(); }
  if (first && typeof layoutTermPane === 'function') layoutTermPane();
}

function autoGrow(ta) {
  const resize = () => ConversationUI.resizeInput(ta, {minHeight: 36, maxHeight: 180});
  if (ta.id !== 'cinput') { resize(); return; }
  // Closing one embedded pane can expose the CLI editor only until the next
  // pane opens in the same task. Measure once, after the final view is known.
  if (ta._growFrame != null) return;
  ta._growFrame = requestAnimationFrame(() => {
    ta._growFrame = null;
    if (ta.isConnected && !SessionContentView.kind && !ta.closest('.hidden')) resize();
  });
}

function syncComposerMode() {
  const ta = $('#cinput');
  ta.placeholder = MOBILE.matches
    ? '输入内容'
    : '输入内容，Enter 发送，Shift+Enter 换行';
  $('#bug-report-description').placeholder = MOBILE.matches
    ? '描述遇到的问题'
    : '描述遇到的问题，Enter 发送，Shift+Enter 换行';
  autoGrow(ta);
}

async function sendToSession(text, keys, uid = S.sel, media = [], options = {}) {
  const name = takenOver(uid);
  if (!name) return false;
  if ((text || options.requestId) && !keys && conversationSendEnabled()) {
    try {
      const draft = composerDraft(uid);
      const data = await post('api/session/conversation/send', {
        uid, name, text, request_id:options.requestId || crypto.randomUUID(),
        draft_revision:options.draftRevision, attachments:options.attachments || [],
        quotes:options.quotes || [], lease:termSendLease(name).lease || null,
      }, {timeoutMs:20000});
      if (data.error) {updateComposerInputStatus(uid, data); throw new Error(data.error);}
      acceptComposerServerRevision(draft,data.draft);
      S.live.add(uid); S.liveTmux.add(uid); S.lastSync = 0; S.syncGap = FAST_MIN;
      paintLive();
      return true;
    } catch (error) {
      if (options.requestId && ['TimeoutError', 'TypeError'].includes(error.name)) {
        // Only query the stable receipt. A timed-out POST may already have
        // pasted into the CLI, so transport recovery must never SEND again.
        try {
          const prior = await priorComposerSubmission(uid, options.requestId);
          if (prior?.state === 'sent') {
            acceptComposerServerRevision(composerDraft(uid), prior.draft);
            return true;
          }
        } catch { /* Keep the submission ID for the next background check. */ }
        const draft = composerDraft(uid);
        draft.sendNotice = '发送结果尚未确认，输入已保留；恢复连接后会核对结果，不会自动重复发送。';
        refreshComposerDraft(composerDraftOwner(uid));
        return false;
      }
      await appAlert('发送失败，输入保留：' + (error.message || error));
      return false;
    }
  }
  // Without the conversation service (a node lacking its prerequisites, or
  // a PTY-only shell) text is a bracketed paste, then Enter once the CLI took it.
  let d;
  try {
    const rawText = !!text;
    const body = termInputBody(name, keys ? { name, keys, uid }
      : rawText ? { name, paste: text, uid } : { name, text });
    if (!body) {
      await appAlert('发送失败: 此后端未启用该会话的可靠发送；控制台键盘和快捷键仍可直接输入。');
      return false;
    }
    d = await post('api/term/send', body);
    if (rawText && !d.error) {
      // The CLI may briefly show a paste-burst marker. Sending Enter in
      // the same tick can be swallowed while that marker is active.
      await new Promise(resolve => setTimeout(resolve, 600));
      d = await post('api/term/send', termInputBody(name, { name, keys: ['Enter'], uid }));
    }
  } catch (e) {
    await appAlert('发送失败: ' + (e.message || e));
    return false;
  }
  if (d.error) {
    await appAlert('发送失败: ' + d.error);
    return false;
  }
  S.live.add(uid);            // 发完立刻按最快节奏拉新消息
  S.liveTmux.add(uid);
  paintLive();
  S.syncGap = FAST_MIN;
  S.lastSync = 0;
  return true;
}

function composerFileKind(file) {
  const prefix = String(file.type || '').split('/', 1)[0];
  return ['image', 'video', 'audio'].includes(prefix) ? prefix : 'file';
}

function composerKindIcon(kind) {
  return { image: '▧', video: '▶', audio: '♪', file: '⌑' }[kind] || '⌑';
}

function closeAttachMenu() {
  $('#attach-menu').classList.add('hidden');
  $('#cadd').classList.remove('on');
  $('#cadd').setAttribute('aria-expanded', 'false');
}

// 附件卡片同时服务对话输入框和缺陷报告框：两者的草稿结构、编号与上传流程一致。
function renderAttachmentCards(box, attachments,
  { onInsert, onRemove, onRetry = null, disabled = false, uid = null, render = () => {} }) {
  box.replaceChildren();
  for (const attachment of attachments) {
    const card = el('div', `draft-card ${attachment.status || ''}`);
    card.dataset.draftId = attachment.id;
    card.title = `点击插入 [附件${attachment.number}]`;
    card.onclick = e => {
      if (!e.target.closest('.draft-remove')) onInsert(attachment.number);
    };
    const thumb = el('span', 'draft-thumb');
    if (attachment.kind === 'image') loadStagedComposerPreview(attachment, uid, render);
    if (attachment.kind === 'image' && attachment.preview) {
      const image = document.createElement('img');
      image.src = attachment.preview;
      image.alt = '';
      thumb.appendChild(image);
    } else {
      thumb.textContent = composerKindIcon(attachment.kind);
    }
    const info = el('span', 'draft-info');
    const name = document.createElement('b');
    name.textContent = attachment.uploaded?.name || attachment.file?.name || 'attachment';
    const meta = document.createElement('small');
    const ref = `[附件${attachment.number}]`;
    const kindName = attachment.kind === 'file' ? '文件'
      : ({ image: '图片', video: '视频', audio: '音频' }[attachment.kind]);
    const summary = `${ref} · ${kindName} · ${fmtSize(attachment.file?.size ?? attachment.uploaded?.size ?? 0)}`;
    meta.textContent = attachment.status === 'uploading' ? `${summary} · ${attachment.progress || 0}%`
      : attachment.status === 'queued' ? `${summary} · 等待上传`
        : attachment.status === 'failed' ? `${summary} · ${attachment.error || '上传失败'}`
          : summary;
    info.append(name, meta);
    if (attachment.status === 'failed' && onRetry && attachment.file instanceof Blob) {
      const retry = el('button', 'draft-retry', '重试');
      retry.type = 'button'; retry.title = '继续上传';
      retry.disabled = disabled;
      retry.onclick = e => { e.stopPropagation(); onRetry(attachment); };
      info.appendChild(retry);
    }
    const remove = el('button', 'draft-remove', '×');
    remove.type = 'button';
    remove.title = remove.ariaLabel = attachment.cancelUpload ? '取消上传' : '移除附件';
    remove.disabled = disabled && !attachment.cancelUpload;
    remove.onclick = e => {
      e.stopPropagation();
      if (attachment.cancelUpload) attachment.cancelUpload();
      else onRemove(attachment.id);
    };
    card.append(thumb, info, remove);
    box.appendChild(card);
  }
}

// Normalize both structured CHECK responses and older nodes during a rollout.
// Only an explicit successful response can grant readiness.
function composerInputStatus(data) {
  const fallback = {state:'unknown', code:'input_check_pending', message:'正在检查 CLI 输入状态'};
  if (!data || typeof data !== 'object') return fallback;
  if (Object.prototype.hasOwnProperty.call(data, 'input')) {
    const input = data.input;
    if (!input || !['ready','starting','blocked','unknown'].includes(input.state)
        || typeof input.code !== 'string' || typeof input.message !== 'string') return fallback;
    if (input.state !== 'ready') return {state:input.state, code:input.code, message:input.message};
    if (data.ok === true && !data.error) return {state:input.state, code:input.code, message:input.message};
    return {state:'unknown', code:data.code || 'input_check_failed', message:data.error || '未确认 CLI 可输入，请切换终端检查'};
  }
  if (data.ok === true && !data.error) return {state:'ready', code:'', message:''};
  const code = typeof data.code === 'string' ? data.code : 'input_check_failed';
  const state = ['cli_starting','cli_catching_up','cli_pasting'].includes(code) ? 'starting'
    : code === 'cli_question' ? 'blocked' : 'unknown';
  return {state, code, message:typeof data.error === 'string' ? data.error : '未确认 CLI 可输入，请切换终端检查'};
}

function composerInputAllowsSend(status) {
  return status?.state === 'ready';
}

function composerUsesInputStatus(uid = composerUid) {
  return conversationSendEnabled()
    && !(typeof sessionIsPtyOnly === 'function' && sessionIsPtyOnly(uid));
}

function updateComposerInputStatus(uid, data) {
  const owner = composerDraftOwner(uid), draft = composerDrafts.get(owner);
  if (!draft) return;
  draft.inputProbe = (draft.inputProbe || 0) + 1;
  const status = composerInputStatus(data);
  // Watch packets carry only cli.input, whereas CHECK explicitly carries
  // prompt (including null). A partial status must not erase a live card or
  // cancel its pending answer before the clicked control's own fresh CHECK.
  const prompt = status.code === 'cli_question'
    ? Object.hasOwn(data || {}, 'prompt')
      ? ['folder_trust','screen_menu'].includes(data?.prompt?.kind) ? data.prompt : null
      : draft.inputPrompt || null
    : null;
  const changed = JSON.stringify(draft.inputStatus) !== JSON.stringify(status)
    || JSON.stringify(draft.inputPrompt) !== JSON.stringify(prompt);
  draft.inputStatus = status;
  draft.inputPrompt = prompt;
  if (draft.inputAnswer && (typeof draft.inputAnswer === 'string'
      ? draft.inputAnswer !== prompt?.id
      : draft.inputAnswer.id !== prompt?.id
        || (draft.inputAnswer.sent && draft.inputAnswer.revision !== screenMenuRevision(prompt))))
    draft.inputAnswer = null;
  if (changed && composerDraftOwner(composerUid) === owner) { renderComposerInputStatus(); composerChecksFast(); }
  paintTurn(uid);
}

async function probeComposerInput(uid) {
  const draft = composerDrafts.get(composerDraftOwner(uid)), name = takenOver(uid);
  if (!draft || !name) return {error:'会话尚未就绪，请切换终端检查'};
  const probe = (draft.inputProbe || 0) + 1;
  draft.inputProbe = probe;
  let data;
  try {
    data = await post('api/session/conversation/check', {uid, name,
      lease:termSendLease(name).lease || null}, {timeoutMs:5000});
  } catch (error) {
    data = {error:error.name === 'TimeoutError'
      ? 'CLI 输入状态检查超时，正在重试；可切换终端检查'
      : error.message || String(error)};
  }
  // An older poll cannot overwrite a newer SEND check, a switched view, or
  // the state of a replacement terminal using the same logical draft.
  if (draft.inputProbe === probe && takenOver(uid) === name) {
    updateComposerInputStatus(uid, data);
    if (data && typeof data === 'object' && data.cli) applyCliState(uid, data.cli, {status:false});
  }
  return data;
}

function syncComposerSendState() {
  if (!composerSending) setSendButtonBusy($('#csend'), ''); // Preserve upload/SEND progress labels.
  renderQueuedSends(composerUid);
  const draft = composerDrafts.get(composerDraftOwner(composerUid));
  const blocked = composerUsesInputStatus()
    ? !composerInputAllowsSend(draft?.inputStatus) : !!activeCliQuestion(composerUid);
  $('#csend').disabled = (typeof staleBuildShown !== 'undefined' && staleBuildShown)
    || !composerUid || !takenOver(composerUid) || !conversationSendEnabled() && !sessionIsPtyOnly(composerUid)
    || composerSending || !!draft?.loading || sessionComposerEnded(composerUid) || blocked;
  $('#cesc').disabled = !composerUid || !takenOver(composerUid) || sessionComposerEnded(composerUid);
  if (!composerUid || !conversationSendEnabled() && !sessionIsPtyOnly(composerUid)) {
    $('#cinput').disabled = true;
    $('#cadd').disabled = true;
  }
}

function composerInputNotice(status) {
  if (!status) return '';
  const messages = {
    input_check_pending: '正在检查终端输入状态',
    cli_starting: '终端画面尚未就绪，正在重新检查；输入已保留',
    cli_catching_up: '终端画面正在同步，正在重新检查；输入已保留',
    cli_pasting: '检测到终端正在粘贴，正在重新检查；输入已保留',
    cli_question: '检测到终端选择界面，请切换到 PTY（终端）处理；输入已保留',
    cli_not_ready: '暂未识别到终端消息编辑区，请切换到 PTY（终端）查看；输入已保留',
  };
  // 终端优先的页面里终端已在上方，不再让用户"切换"过去。
  const above = {
    cli_question: '终端正在等待选择，请在上方终端处理；输入已保留',
    cli_not_ready: '暂未识别到终端消息编辑区，请先在上方终端关闭菜单或对话框；输入已保留',
    cli_input_pending: '终端输入框里已有未发送的文字，请在上方终端发送或清空；输入已保留',
    cli_input_returned: '上一条消息已被 Esc 退回终端输入框，请在上方终端按回车重发或清空；输入已保留',
  };
  if (typeof sessionTerminalFirst === 'function' && sessionTerminalFirst(composerUid)
      && above[status.code])
    return above[status.code];
  return messages[status.code] || status.message;
}

let composerPendingNotice = null;
function resetComposerPendingNotice() {
  clearTimeout(composerPendingNotice?.timer);
  composerPendingNotice = null;
}

function renderComposerInputStatus() {
  // Late CHECK/draft replies still update their model, but must not render
  // hidden questions or scroll the covered ordinary conversation.
  if (SessionContentView.kind) return;
  const node = $('#composer-input-status');
  const draft = composerDrafts.get(composerDraftOwner(composerUid));
  const receipt = (T.pending || []).find(row => pendingUid(row.name) === composerUid);
  const live = sessionLiveStatus(composerUid);
  const lifecycle = composerUid && !takenOver(composerUid) && !receipt
    ? live.sdk ? {state:'blocked', message:'会话正在 SDK 中运行，请切换到 SDK 发送；草稿可继续编辑'}
      : live.tmux ? {state:'blocked', message:'会话终端正在运行，请打开终端连接；草稿可继续编辑'} : null
    : sessionComposerEnded(composerUid) ? null
    : receipt && pendingPhase(receipt) === 'starting' && !takenOver(composerUid)
      ? {state:'starting', message:'会话正在启动；输入已保留'} : null;
  let status = lifecycle || (takenOver(composerUid) && draft && composerUsesInputStatus()
    && !composerInputAllowsSend(draft.inputStatus)
    ? draft.inputStatus || composerInputStatus(null) : null);
  // Brief initial checks should not flash a notice. This only delays presentation;
  // SEND still requires an explicit ready status throughout the wait.
  if (status?.code === 'input_check_pending') {
    if (!composerPendingNotice || composerPendingNotice.uid !== composerUid) {
      resetComposerPendingNotice();
      const pending = composerPendingNotice = {uid: composerUid, shown: false};
      pending.timer = setTimeout(() => {
        if (composerPendingNotice !== pending || composerUid !== pending.uid) return;
        pending.shown = true;
        renderComposerInputStatus();
      }, 500);
    }
    if (!composerPendingNotice.shown) status = null;
  } else {
    resetComposerPendingNotice();
  }
  const blocking = status && (status.state === 'blocked'
    || (status.state === 'unknown' && status.code !== 'input_check_pending'));
  node.classList.toggle('blocked', !!blocking);
  const attention = status ? sessionInputAttention(composerUid) : '';
  node.classList.toggle('input-attention', !!attention);
  node.classList.toggle('input-question', attention === 'question');
  node.classList.toggle('hidden', !status);
  const notice = status?.code === 'cli_question' && draft?.inputPrompt
    ? '等待用户回答，请在题卡中选择；输入已保留' : composerInputNotice(status);
  node.title = notice;
  node.replaceChildren();
  if (status) {
    node.append(el('span', 'composer-input-status-copy', notice));

  }
  renderConversationQuestion(composerUid);
  syncComposerSendState();
}


async function answerComposerQuestion(uid, id, index) {
  if (composerDraft(uid, false)?.inputPrompt?.kind === 'screen_menu')
    return answerComposerScreenMenu(uid, id, 'option', index);
  const draft = composerDraft(uid, false), name = takenOver(uid);
  if (!draft || draft.inputPrompt?.id !== id || draft.inputAnswer) return false;
  const binding = termInputBody(name, {name, keys:[], uid});
  if (!binding) return false;
  draft.inputAnswer = id;
  renderConversationQuestion(composerUid);
  // Recheck the same live menu before writing, including pre-rollout launches.
  const current = await probeComposerInput(uid);
  if (current?.prompt?.id !== id || composerUid !== uid || takenOver(uid) !== name) {
    if (draft.inputAnswer === id) draft.inputAnswer = null;
    if (composerUid === uid) renderConversationQuestion(composerUid);
    return false;
  }
  const keys = sessiondockCli(current.prompt.source)?.questionAnswerKeys(current.prompt, index);
  let ok = false;
  try { ok = !!keys?.length && await writeComposerMenuInput(name, uid, binding, {keys}); }
  catch (error) { await appAlert('回答未完成，请检查终端后继续：' + (error.message || error)); }
  if (!ok) { draft.inputAnswer = null; if (composerUid === uid) renderConversationQuestion(composerUid); }
  else pollComposerInput();
  return !!ok;
}

function screenMenuRevision(prompt) {
  return prompt?.revision || JSON.stringify([prompt?.questions, prompt?.text, prompt?.actions]);
}

async function writeComposerMenuInput(name, uid, binding, payload) {
  if (takenOver(uid) !== name || composerUid !== uid) return false;
  const response = await post('api/term/send', {...binding, ...payload});
  if (response.error) throw new Error(response.error);
  S.live.add(uid); S.liveTmux.add(uid); S.lastSync = 0; S.syncGap = FAST_MIN;
  paintLive();
  return true;
}

async function answerComposerScreenMenu(uid, id, kind, value) {
  const draft = composerDraft(uid, false), shown = draft?.inputPrompt, name = takenOver(uid);
  if (!name || shown?.id !== id || draft.inputAnswer || composerUid !== uid) return false;
  const binding = termInputBody(name, {name, keys:[], uid});
  if (!binding) return false;
  delete binding.keys;
  const pending = {id, revision:screenMenuRevision(shown), sent:false};
  draft.inputAnswer = pending;
  renderConversationQuestion(composerUid);
  let ok = false;
  let refreshOnly = false;
  try {
    const current = await probeComposerInput(uid), prompt = current?.prompt;
    if (prompt?.id !== id || composerUid !== uid || takenOver(uid) !== name
        || draft.inputAnswer !== pending) return false;
    let keys;
    if (kind === 'option') {
      const prior = shown.questions?.[0]?.options?.[value];
      const option = prompt.questions?.[0]?.options?.[value];
      if (!option || option.label !== prior?.label
          || (option.toggle && option.selected !== prior.selected)) return false;
      keys = option.keys;
    } else if (kind === 'action') {
      const item = prompt.actions?.[value];
      if (item?.label !== shown.actions?.[value]?.label) return false;
      keys = item?.keys;
      const navigation = new Set(['Up','Down','Left','Right','Home','End','Tab','BTab',
        'PageUp','PageDown','ctrl-n','ctrl-p','C-n','C-p']);
      refreshOnly = !!keys?.length && keys.every(key => navigation.has(key));
    } else if (kind === 'cancel') keys = prompt.cancel_keys;
    else if (kind === 'text') {
      if (!prompt.text || prompt.text.label !== shown.text?.label) return false;
      refreshOnly = !prompt.text.after_keys?.length;
      // Pin every write to the same instance. Native field text is separate
      // from the message draft, and a partial write is never retried.
      const write = payload => writeComposerMenuInput(name, uid, binding, payload);
      if (prompt.text.before_keys?.length && !await write({keys:prompt.text.before_keys})) return false;
      const payload = prompt.text.mode === 'data' ? {data:String(value)} : {paste:String(value)};
      if (String(value) && !await write(payload)) return false;
      if (String(value) && prompt.text.mode !== 'data') await new Promise(resolve => setTimeout(resolve, 600));
      if (prompt.text.after_keys?.length && !await write({keys:prompt.text.after_keys})) return false;
      ok = true;
    }
    if (kind !== 'text') ok = !!keys?.length && await writeComposerMenuInput(name, uid, binding, {keys});
    if (ok) {
      pending.sent = true;
      pending.revision = screenMenuRevision(prompt);
      S.lastSync = 0;
      if (refreshOnly) {
        // Navigation at a boundary may legitimately leave the screen unchanged.
        // Reobserve once, then allow the next explicit operation; never resend.
        await new Promise(resolve => setTimeout(resolve, 200));
        await probeComposerInput(uid);
        if (draft.inputAnswer === pending) {
          draft.inputAnswer = null;
          if (composerUid === uid) renderConversationQuestion(composerUid);
        }
      } else pollComposerInput();
    }
    return !!ok;
  } catch (error) {
    await appAlert('回答未完成，请检查终端后继续：' + (error.message || error));
    return false;
  } finally {
    if (!ok && draft.inputAnswer === pending) {
      draft.inputAnswer = null;
      if (composerUid === uid) renderConversationQuestion(composerUid);
    }
  }
}

async function reconcileComposerSubmission(uid) {
  const draft=composerDrafts.get(composerDraftOwner(uid));
  if (!draft?.requestId || draft.loading || draft.loadFailed || composerSending
      || composerSaving.has(draft) || draft.editVersion!==draft.savedVersion) return;
  const version=draft.editVersion,id=draft.requestId;
  const result=await priorComposerSubmission(uid,id);
  if (result?.state!=='sent' || !result.draft || result.draft.revision<draft.revision
      || draft.editVersion!==version || composerSaving.has(draft) || composerSending) return;
  // A later attachment may be saved as metadata while its bytes still live in
  // this page. A receipt refresh must preserve that File and its preview.
  adoptServerDraft(draft,result.draft,uid);
  delete draft.sendNotice;
  refreshComposerDraft(composerDraftOwner(uid));syncComposerUnloadProtection();
}
let composerInputProbeBusy=false, composerDraftSyncBusy=false;
async function pollComposerInput() {
  if (SessionDockNetwork.paused) return;
  const uid=composerUid;
  if (!uid || !conversationSendEnabled() || document.hidden || composerSending || composerInputProbeBusy
      || !$('#composer').getClientRects().length || !takenOver(uid)) return;
  composerInputProbeBusy=true;
  composerCheckOutput=false;
  let data;
  try { data = await probeComposerInput(uid); }
  catch { /* SEND independently checks the current input surface. */ }
  finally { composerInputProbeBusy=false; }
  noteComposerCheck(uid, data);
  // Draft/history reads must not hold up the live input-status checks.
  if (composerDraftSyncBusy) return;
  composerDraftSyncBusy=true;
  try {
    if (Number.isInteger(data?.draft_revision)) await followServerDraft(uid,data.draft_revision);
    await reconcileComposerSubmission(uid);
  } catch { /* A missing/in-progress receipt keeps the editor intact. */ }
  finally { composerDraftSyncBusy=false; }
}
// A ready (or menu/not-ready) screen that stays the same is rechecked less
// often, up to 6 s; terminal output, typing, focus, a watch-pushed status
// change or any changed CHECK result returns to 1.5 s at once. Transitional
// and failed checks always stay fast so recovery remains prompt.
const COMPOSER_CHECK_MS = 1500, COMPOSER_CHECK_IDLE_MS = 6000;
let composerCheckDelay = COMPOSER_CHECK_MS, composerCheckDue = 0, composerCheckTimer = 0;
let composerCheckBasis = '', composerCheckOutput = false, composerCheckPoll = null;
function armComposerChecks() {
  clearTimeout(composerCheckTimer);
  composerCheckDue = performance.now() + composerCheckDelay;
  composerCheckTimer = setTimeout(() => { armComposerChecks(); composerCheckPoll?.(); }, composerCheckDelay);
}
function composerChecksFast() {
  composerCheckDelay = COMPOSER_CHECK_MS;
  if (composerCheckPoll && composerCheckDue - performance.now() > COMPOSER_CHECK_MS) armComposerChecks();
}
function noteComposerTermOutput(view) {
  if (!composerUid || takenOver(composerUid) !== view.name) return;
  composerCheckOutput = true;
  composerChecksFast();
}
function noteComposerCheck(uid, data) {
  const draft = composerDrafts.get(composerDraftOwner(uid)), status = draft?.inputStatus;
  const basis = JSON.stringify([uid, status, draft?.inputPrompt, data?.draft_revision ?? null]);
  const stable = !!status && (['ready','blocked'].includes(status.state) || status.code === 'cli_not_ready');
  composerCheckDelay = stable && basis === composerCheckBasis && !composerCheckOutput
    ? Math.min(COMPOSER_CHECK_IDLE_MS, composerCheckDelay * 2) : COMPOSER_CHECK_MS;
  composerCheckBasis = basis;
}
function scheduleComposerInputChecks(poll) {
  composerCheckPoll = poll;
  armComposerChecks();
  for (const type of ['input', 'focus', 'keydown']) $('#cinput').addEventListener(type, composerChecksFast);
  addEventListener('focus', composerChecksFast);
  document.addEventListener('visibilitychange', () => { if (!document.hidden) composerChecksFast(); });
  // Parent layout can hide the composer without changing its own classes.
  // Resume immediately on terminal/split toggles that reveal the input.
  let wasVisible = false;
  const visibility = new ResizeObserver(() => {
    const visible = !!$('#composer').getClientRects().length;
    const resumed = visible && !wasVisible;
    wasVisible = visible;
    if (resumed) poll();
  });
  visibility.observe($('#composer'));
}
scheduleComposerInputChecks(pollComposerInput);

function renderComposerItems() {
  const box = $('#compose-items');
  const draft = composerDraft();
  if (!draft) {
    box.replaceChildren();
    renderComposerInputStatus();
    return;
  }
  renderAttachmentCards(box, draft.attachments, {
    uid: composerUid, render: renderComposerItems,
    disabled: composerSending,
    onRetry: attachment => stageComposerAttachment(attachment, composerUid),
    onInsert: insertComposerReference,
    onRemove: removeComposerAttachment,
  });
  for (const quote of draft.quotes) {
    const card = el('div', 'draft-card draft-quote');
    card.dataset.draftId = quote.id;
    const mark = el('span', '', '❝');
    const text = document.createElement('textarea');
    text.value = quote.text;
    text.maxLength = 16000;
    text.placeholder = '粘贴或输入要引用的文字';
    text.setAttribute('aria-label', '引用文字');
    text.oninput = () => { quote.text = text.value; persistComposerDraft(); };
    const remove = el('button', 'draft-remove', '×');
    remove.type = 'button';
    remove.title = remove.ariaLabel = '移除引用';
    remove.disabled = composerSending;
    remove.onclick = () => removeComposerQuote(quote.id);
    card.append(mark, text, remove);
    box.appendChild(card);
  }
  if (composerUid?.startsWith('tmux:') && !takenOver(composerUid)
      && ['exited','failed'].includes((T.pending || []).find(r=>pendingUid(r.name)===composerUid)?.state)
      && !sessionIsPtyOnly(composerUid)) {
    const restart=el('button','btn','重新启动');restart.type='button';
    restart.dataset.conversationRestart='';
    restart.onclick=async () => {
      restart.disabled=true;
      try {
        draft.restartId ||= crypto.randomUUID();
        const uid=composerUid;
        if (!await persistComposerDraft(uid)) throw new Error(draft.storageError || '草稿尚未保存');
        const data=await post('api/session/conversation/restart',{uid,request_id:draft.restartId});
        if (data.error) throw new Error(data.error);
        const next=pendingUid(data.name);
        // The server has already bound both instances to the same logical draft.
        migrateComposerDraft(uid,next);composerHydrations.delete(next);
        // Re-enter the editor for the replacement instance; the old CLI's
        // readiness and in-flight probes cannot authorize a send here.
        composerUid=null;
        await loadTermList();await openPendingSession(data);
      } catch (error){draft.storageError=error.message || String(error);renderComposerItems();}
    };
    box.append(restart);
  }
  renderSavedComposerInputs(box, draft, composerUid);
  $('#cinput').disabled = !!draft.loading;
  $('#cadd').disabled = (typeof staleBuildShown !== 'undefined' && staleBuildShown)
    || composerSending || !!draft.loading;
  renderComposerInputStatus();
}

function addComposerFiles(files) {
  const draft = composerDraft();
  if (!draft) return;
  const before = new Set(draft.attachments);
  addDraftFiles(draft, files);
  persistComposerDraft();
  for (const attachment of draft.attachments) {
    if (!before.has(attachment)) stageComposerAttachment(attachment, composerUid);
  }
  renderComposerItems();
}

function addDraftFiles(draft, files) {
  for (const file of files) {
    if (draft.attachments.length >= COMPOSER_MAX_FILES) {
      appAlert(`一次最多添加 ${COMPOSER_MAX_FILES} 个附件`);
      break;
    }
    if (!file.size || file.size > COMPOSER_MAX_FILE_BYTES) {
      appAlert(`「${file.name || '附件'}」为空或超过 512 MB`);
      continue;
    }
    const kind = composerFileKind(file);
    draft.attachments.push({
      id: `attachment-${globalThis.crypto?.randomUUID?.() || ++composerDraftSeq}`, number: draft.nextAttachmentNumber++, file, kind,
      preview: kind === 'image' ? URL.createObjectURL(file) : '',
      status: '', uploaded: null, error: '',
    });
  }
}

/** Console file paste (`sessiondock.consolePasteFiles`, off by default): a
 *  pasted image or file is written into the session cwd's
 *  `sessiondock_attachments/<batch>/` through the raw attachment route, then
 *  its relative path is typed into the PTY as a bracketed paste, the way a
 *  file dragged onto a local terminal lands as its path. The CLI's own
 *  clipboard read cannot see a browser clipboard (its process runs on the
 *  node), so this is the only way a console paste can deliver bytes. Text
 *  pastes never enter here. */
function consolePasteFiles(view, name, e) {
  const files = clipboardAttachmentFiles(e.clipboardData);
  if (!files.length) return;
  if (!consolePasteFilesEnabled()) {
    showTermInputNotice('已忽略粘贴的文件；在 设置 › 功能 开启「控制台粘贴文件」后会存入会话目录', view, 4000);
    return;
  }
  e.preventDefault();
  e.stopPropagation();
  if (T.name !== name || view.finalScreen || view.ended || view.revoked) return;
  whenPasteConfirmed(files, () => {
    const uid = view.bindingUid || T.uid || '';
    if (!uid) { appAlert('粘贴文件失败：这个终端还没有会话目录'); return; }
    // One paste after another keeps its order, and each paste is one batch.
    const previous = consolePasteJobs.get(name) || Promise.resolve();
    const job = previous.then(() => publishConsolePaste(view, name, uid, files));
    consolePasteJobs.set(name, job.catch(() => {}));
  });
}
const consolePasteJobs = new Map();

function consoleAttachmentPath(document) {
  const relative = String(document.relative_path || '').replace(/^\.[\\/]/, '');
  const windows = document.path_style === 'windows';
  if (!relative) return String(document.path || '');
  if (windows) {
    const path = '.\\' + relative.replace(/\//g, '\\');
    return /\s/.test(path) ? `"${path}"` : path;
  }
  return ('./' + relative).replace(/\s/g, ch => '\\' + ch);
}

async function publishConsolePaste(view, name, uid, files) {
  const paths = [];
  let attachmentId = null;
  const progress = files.length === 1 ? `正在保存 ${files[0].name || '附件'}…` : `正在保存 ${files.length} 个文件…`;
  showTermInputNotice(progress, view);
  try {
    for (const file of files) {
      if (!file.size) throw new Error(`「${file.name || '附件'}」为空`);
      if (file.size > COMPOSER_MAX_FILE_BYTES) throw new Error(`「${file.name || '附件'}」超过 512 MB`);
      const url = new URL(appUrl('api/session/attachment'));
      url.searchParams.set('uid', uid);
      url.searchParams.set('name', file.name || 'attachment');
      if (attachmentId) url.searchParams.set('id', attachmentId);
      const response = await fetch(url, {
        method: 'POST', body: file,
        headers: {'Content-Type': file.type || 'application/octet-stream', 'X-SessionDock-Page': TERM_PAGE_ID},
      });
      let data = {};
      try { data = await response.json(); } catch { /* the status carries the failure */ }
      if (!response.ok || data.error) throw new Error(data.error || `HTTP ${response.status}`);
      attachmentId ||= data.attachment_id;
      paths.push(consoleAttachmentPath(data));
    }
  } catch (error) {
    showTermInputNotice('', view);
    await appAlert('粘贴文件失败：' + (error.message || error));
    return;
  } finally {
    if (view.inputNotice === progress) showTermInputNotice('', view);
  }
  if (T.name !== name || view.ended || view.revoked) return;
  const text = paths.join(' ') + ' ';
  browserAuditEvent?.('terminal.paste_files', {name, count: paths.length, attachment_id: attachmentId},
    {uid, connectionId: view.auditConnectionId || ''});
  try {
    const d = await post('api/term/send', termInputBody(name, {name, paste: text, uid}) || {name, paste: text});
    if (d.error) throw new Error(d.error);
  } catch (error) {
    await appAlert(`文件已保存到 ${paths.join(' ')}，但没有写进终端：` + (error.message || error));
  }
}

function clipboardAttachmentFiles(data) {
  const files = [];
  const mirrored = new Map();
  const keyOf = file => `${file.name}\0${file.type}\0${file.size}`;
  // Chromium 通常把文件放在 files；部分浏览器/桌面剪贴板只在 items
  // 暴露非图片文件（CSV 尤其常见）。files 作为主清单；items 中每个同名、
  // 同类型、同大小的项只抵消一个镜像。不能比较 lastModified：同一张图片的
  // 两个 Chromium File 对象会相差 1ms；按计数抵消又能保留真正的同名文件。
  for (const file of [...(data?.files || [])]) {
    if (!(file instanceof File)) continue;
    files.push(file);
    const key = keyOf(file);
    mirrored.set(key, (mirrored.get(key) || 0) + 1);
  }
  for (const item of [...(data?.items || [])]) {
    if (item.kind !== 'file') continue;
    const file = item.getAsFile?.();
    if (!(file instanceof File)) continue;
    const key = keyOf(file);
    const copies = mirrored.get(key) || 0;
    if (copies) {
      if (copies === 1) mirrored.delete(key);
      else mirrored.set(key, copies - 1);
    } else {
      files.push(file);
    }
  }
  return files;
}

function clipboardDirectoryNames(data) {
  const names = [];
  for (const item of [...(data?.items || [])]) {
    if (item.kind !== 'file') continue;
    const getEntry = item.getAsEntry || item.webkitGetAsEntry;
    let entry = null;
    try { entry = getEntry?.call(item); } catch { /* 浏览器不允许读取该项 */ }
    if (entry?.isDirectory) names.push(entry.name || '文件夹');
  }
  return names;
}

function clipboardCsvFile(data, callback) {
  const csvTypes = new Set([
    'text/csv', 'text/comma-separated-values', 'application/csv',
    'application/vnd.ms-excel',
  ]);
  const item = [...(data?.items || [])].find(x =>
    x.kind === 'string' && csvTypes.has(String(x.type || '').toLowerCase()));
  if (!item) return false;
  const mime = String(item.type || 'text/csv').toLowerCase();
  const accept = text => {
    if (typeof text === 'string' && text.length) {
      callback(new File([text], 'clipboard.csv', { type: mime, lastModified: Date.now() }));
    }
  };
  // getData 是同步的，但有些 DataTransfer 实现只支持 getAsString。
  const immediate = data.getData?.(item.type);
  if (immediate) accept(immediate);
  else item.getAsString?.(accept);
  return true;
}

function insertComposerReference(number, ta = $('#cinput')) {
  if (!ta) return;
  const token = `[附件${number}]`;
  ta.focus();
  const start = Number.isInteger(ta.selectionStart) ? ta.selectionStart : ta.value.length;
  const end = Number.isInteger(ta.selectionEnd) ? ta.selectionEnd : start;
  ta.setRangeText(token, start, end, 'end');
  ta.dispatchEvent(new Event('input', { bubbles: true }));
}

function removeDraftAttachment(draft, id) {
  const at = draft.attachments.findIndex(x => x.id === id);
  if (at < 0) return null;
  const [removed] = draft.attachments.splice(at, 1);
  if (removed.preview) URL.revokeObjectURL(removed.preview);
  if (removed.cancelUpload) removed.cancelUpload();
  return removed;
}

function removeComposerAttachment(id, draft = composerDraft()) {
  if (!draft || composerSending) return;
  const removed = removeDraftAttachment(draft, id);
  discardStagedAttachment(removed, persistComposerDraft());
  renderComposerItems();
}

function addComposerQuote(text = '') {
  const draft = composerDraft();
  if (!draft) return;
  if (draft.quotes.length >= 4) return appAlert('一次最多添加 4 段引用');
  draft.quotes.push({ id: `quote-${globalThis.crypto?.randomUUID?.() || ++composerDraftSeq}`, text: String(text).trim().slice(0, 16000) });
  persistComposerDraft();
  renderComposerItems();
  boxFocusLastQuote();
}

function boxFocusLastQuote() {
  requestAnimationFrame(() => {
    const nodes = document.querySelectorAll('#compose-items .draft-quote textarea');
    nodes[nodes.length - 1]?.focus();
  });
}

function removeComposerQuote(id, draft = composerDraft()) {
  if (!draft || composerSending) return;
  const at = draft.quotes.findIndex(x => x.id === id);
  if (at >= 0) draft.quotes.splice(at, 1);
  persistComposerDraft();
  renderComposerItems();
}

async function uploadComposerAttachment(attachment, uid, attachmentId = null,
  {node = '', render = renderComposerItems} = {}) {
  if (attachment.uploaded?.upload_id && composerDraftOwner(attachment.uploaded.uid) === composerDraftOwner(uid)
      && (!node || attachment.uploaded.node === node || nodeOf(attachment.uploaded.uid) === node)) return attachment.uploaded;
  if (!(attachment.file instanceof Blob)) throw new Error('请重新选择未上传的附件：' + attachment.file.name);
  if (attachment.file.size > COMPOSER_MAX_FILE_BYTES) throw new Error('单个附件不能超过 512 MiB');
  attachment.status = 'uploading'; attachment.error = ''; attachment.progress = 0;
  attachment.stagingUid = uid; attachment.uploadCancelled = false; render();
  const url = new URL(appUrl('api/session/conversation/attachment'));
  url.searchParams.set('uid', uid); url.searchParams.set('id', attachment.id);
  url.searchParams.set('name', attachment.file.name || 'attachment');
  if (node) url.searchParams.set('node', node);
  try {
    const readStatus = async () => {
      const statusUrl = new URL(url); statusUrl.pathname += '/status';
      const response = await fetch(statusUrl, {cache:'no-store', signal:AbortSignal.timeout(12000)});
      // Mixed-version fleets retain the old full-upload path.
      if ([404, 405, 501].includes(response.status)) return null;
      const value = await response.json();
      if (!response.ok || value.error) throw Object.assign(new Error(value.error || `HTTP ${response.status}`),
        {retryUpload:response.status >= 500 || [408,429].includes(response.status)});
      return value.resumable ? value : null;
    };
    let cancelled = false, currentXhr = null;
    attachment.cancelUpload = () => { cancelled = true; attachment.uploadCancelled = true; currentXhr?.abort(); };
    const sendUpload = (blob, offset, resumable) => new Promise((resolve, reject) => {
      if (cancelled) { reject(new Error('上传已取消')); return; }
      const xhr = currentXhr = new XMLHttpRequest();
      const destination = new URL(url);
      if (resumable) { destination.searchParams.set('offset', offset); destination.searchParams.set('total', attachment.file.size); }
      let timer, stalled = false;
      const activity = () => {
        clearTimeout(timer);
        timer = setTimeout(() => { stalled = true; xhr.abort(); }, COMPOSER_UPLOAD_STALL_MS);
      };
      xhr.open('POST', destination);
      xhr.setRequestHeader('Content-Type', attachment.file.type || 'application/octet-stream');
      xhr.upload.onprogress = event => {
        activity();
        if (event.lengthComputable) attachment.progress = Math.floor((offset + event.loaded) / attachment.file.size * 100);
        render();
      };
      xhr.onprogress = activity;
      xhr.onloadend = () => { clearTimeout(timer); if (currentXhr === xhr) currentXhr = null; };
      xhr.onload = () => {
        let data;
        const failure = message => Object.assign(new Error(message), {
          retryUpload: [408, 409, 429, 502, 503, 504].includes(xhr.status),
        });
        try {data = JSON.parse(xhr.responseText);} catch {return reject(failure(`HTTP ${xhr.status}`));}
        if (xhr.status < 200 || xhr.status >= 300 || data.error) reject(failure(data.error || `HTTP ${xhr.status}`));
        else resolve(data);
      };
      xhr.onerror = () => reject(Object.assign(new Error('上传连接中断'), {retryUpload:true}));
      xhr.onabort = () => reject(Object.assign(new Error(stalled ? '上传暂时没有进展，恢复连接后继续上传' : '上传已取消'),
        {retryUpload:stalled}));
      activity(); xhr.send(blob);
    });
    let data = await readStatus();
    const resumable = !!data;
    let failures = 0;
    while (!data?.upload_id) {
      if (cancelled) throw new Error('上传已取消');
      const offset = resumable ? data.offset : 0;
      if (!Number.isSafeInteger(offset) || offset < 0 || offset >= attachment.file.size
          || (data?.total !== undefined && data.total !== attachment.file.size)) throw new Error('附件续传进度与本地文件不一致');
      attachment.progress = Math.floor(offset / attachment.file.size * 100); render();
      try {
        data = await sendUpload(resumable ? attachment.file.slice(offset, offset + COMPOSER_UPLOAD_CHUNK_BYTES)
          : attachment.file, offset, resumable);
        if (resumable && !data.upload_id && (!Number.isSafeInteger(data.offset) || data.offset <= offset)) {
          throw new Error('服务端未确认附件上传进度');
        }
        failures = 0;
      } catch (error) {
        if (cancelled || !error.retryUpload || failures++ >= 1) throw error;
        await new Promise(resolve => setTimeout(resolve, 750));
        if (cancelled) throw new Error('上传已取消');
        // A lost chunk acknowledgement may already be durable. Query first;
        // only the unacknowledged suffix is sent again, using the same id.
        if (resumable) data = await readStatus();
      }
    }
    attachment.uploadFailures = 0; delete attachment.uploadRetryAt;
    // The request has finished. Keeping its abort handler while the draft is
    // being saved makes the ready card's remove button abort a completed XHR.
    delete attachment.cancelUpload;
    attachment.uploaded = {...data, uid, node}; attachment.status = 'ready'; render();
    // Uploaded references become durable before any publication or SEND.
    if (!await persistComposerDraft(uid)) throw new Error('附件已上传，草稿引用保存失败');
    return attachment.uploaded;
  } catch (error) {
    attachment.status = 'failed'; attachment.error = error.message || String(error);
    if (!attachment.uploadCancelled && (error.retryUpload || ['TypeError','TimeoutError'].includes(error.name))) {
      attachment.uploadRetryAt = Date.now() + Math.min(30000, 3000 * 2 ** Math.min(attachment.uploadFailures || 0, 4));
      attachment.uploadFailures = (attachment.uploadFailures || 0) + 1;
    } else delete attachment.uploadRetryAt;
    render(); throw error;
  } finally {delete attachment.cancelUpload; render();}
}

let COMPOSER_UPLOAD_STALL_MS = 30000;
const COMPOSER_UPLOAD_CHUNK_BYTES = 2 * 1024 * 1024;
const COMPOSER_UPLOAD_LANES = 2;
const composerUploadLanes = new Map();
/** Stage a new attachment's bytes right away, so a refresh or another device
 *  can still send it; publication into the session cwd waits for SEND. At most
 *  two uploads run per draft. A failed card keeps the File and offers a retry;
 *  SEND retries it too. */
function stageComposerAttachment(attachment, uid, options = {}) {
  const draft = composerDrafts.get(composerDraftOwner(uid));
  if (!draft || !conversationSendEnabled()) return Promise.resolve(null);
  if (attachment.staging) return attachment.staging;
  if (attachment.uploaded?.upload_id || !(attachment.file instanceof Blob)) return Promise.resolve(attachment.uploaded);
  const lane = composerUploadLanes.get(draft) || composerUploadLanes.set(draft, {queue: [], active: 0}).get(draft);
  const render = options.render || renderComposerItems;
  attachment.status = 'queued'; attachment.error = ''; render();
  attachment.staging = new Promise(resolve => lane.queue.push(async () => {
    try {
      if (!draft.attachments.includes(attachment)) { attachment.status = ''; resolve(null); return; }
      resolve(await uploadComposerAttachment(attachment, uid, null, options));
    } catch {
      resolve(null); // The failed card keeps the File; retry or SEND uploads again.
    } finally {
      delete attachment.staging;
    }
  }));
  pumpComposerUploads(lane);
  return attachment.staging;
}
function pumpComposerUploads(lane) {
  while (lane.active < COMPOSER_UPLOAD_LANES && lane.queue.length) {
    lane.active++;
    lane.queue.shift()().finally(() => { lane.active--; pumpComposerUploads(lane); });
  }
}
/** A draft read back from the server carries attachment metadata only: an
 *  image card has no local File for its thumbnail. Fetch the staged bytes once
 *  per card and keep the object URL on the attachment, so later renders reuse
 *  it and the existing removal paths revoke it. A card whose bytes are gone
 *  (published, or collected) keeps the kind icon instead of a broken image. */
const COMPOSER_PREVIEW_MAX_BYTES = 32 * 1024 * 1024;
function loadStagedComposerPreview(attachment, uid, render = () => {}) {
  if (!uid || attachment.kind !== 'image' || attachment.preview || attachment.previewLoading
    || Date.now() < (attachment.previewRetryAt || 0)) return;
  const id = attachment.uploaded?.upload_id;
  const size = attachment.file?.size ?? attachment.uploaded?.size ?? 0;
  if (!id || attachment.file instanceof Blob || size > COMPOSER_PREVIEW_MAX_BYTES) return;
  const url = new URL(appUrl('api/session/conversation/attachment'));
  url.searchParams.set('uid', uid); url.searchParams.set('id', id);
  attachment.previewLoading = true;
  (async () => {
    try {
      const response = await fetch(url, {cache:'no-store'});
      // Bytes that are gone stay gone; a transient failure may be retried.
      if (response.status === 404) attachment.previewRetryAt = Infinity;
      if (!response.ok) throw new Error(`HTTP ${response.status}`);
      const blob = await response.blob();
      const live = composerDrafts.get(composerDraftOwner(uid))?.attachments.includes(attachment);
      // The card may be gone by now: never leak the object URL of a dropped one.
      if (live && !attachment.preview) attachment.preview = URL.createObjectURL(blob);
    } catch {
      attachment.previewRetryAt ||= Date.now() + 60000;
    } finally {
      delete attachment.previewLoading;
      render();
    }
  })();
}
/** Staged bytes of a removed attachment are released once the draft without
 *  it is saved; the server refuses while a draft or submission still names
 *  them, and the 24 h sweep covers a failed call. */
function discardStagedAttachment(attachment, saved = Promise.resolve(true)) {
  const id = attachment?.uploaded?.upload_id || attachment?.id, uid = attachment?.uploaded?.uid || attachment?.stagingUid;
  if (!id || !uid || !conversationSendEnabled()) return;
  Promise.resolve(saved)
    .then(ok => ok && post('api/session/conversation/attachment/discard', {uid, id}))
    .catch(() => {});
}

let composerSending = false;
async function submitComposer({initial = false} = {}) {
  if (typeof staleBuildShown !== 'undefined' && staleBuildShown) return;
  if (!conversationSendEnabled()
      && !(typeof sessionIsPtyOnly === 'function' && sessionIsPtyOnly(composerUid || S.sel))) {
    await appAlert('此服务尚未启用会话发送，请更新服务后重试'); return;
  }
  const ta = $('#cinput'), button = $('#csend'), add = $('#cadd');
  const uid = composerUid;
  let draft = composerDraft(uid);
  if (!draft || !takenOver(uid)) {
    await appAlert('会话尚未就绪，输入已保留；可切换到终端检查启动状态'); return;
  }
  const text = ta.value, attachments = [...draft.attachments];
  const quotes = draft.quotes.map(x => ({id:x.id, text:x.text})).filter(x => x.text.trim());
  if (composerSending || (!text.trim() && !attachments.length && !quotes.length)) return;
  // Enter obeys the same readiness gate as the Send button. The reason stays
  // beside the editor and polling clears it when the CLI becomes ready.
  // An explicitly submitted first message uses SEND's own fresh startup
  // checks; the new page may not have completed its first browser CHECK yet.
  if (!initial && composerUsesInputStatus(uid) && !composerInputAllowsSend(draft.inputStatus)) {
    renderComposerInputStatus();
    return;
  }
  if (!conversationSendEnabled() || (typeof sessionIsPtyOnly === 'function' && sessionIsPtyOnly(uid))) {
    closeComposerHistory(); composerSending = true;
    button.disabled = true;
    try {
      const sent = await sendToSession(text, null, uid);
      if (sent) {
        ta.value = '';
        draft.text = '';
        // The typed text was saved while typing; clear the server copy too, or
        // the exited console would come back as a "retained draft" row.
        persistComposerDraft(uid);
      }
    } catch (error) {
      await appAlert('发送失败，输入保留：' + (error.message || error));
    } finally {
      composerSending = false; button.disabled = false; autoGrow(ta);
    }
    return;
  }
  closeComposerHistory(); composerSending = true;
  let sendFailed = false;
  button.disabled = true; add.disabled = true;
  setSendButtonBusy(button, '发送中');
  renderComposerItems();
  try {
    draft.text = text;
    const priorPayload=JSON.stringify({text,attachments:attachments.map(a=>({upload_id:a.uploaded?.upload_id,number:a.number})),quotes});
    if (draft.requestId && (draft.requestText===priorPayload || (draft.report_prompt && draft.report_text===text))) {
      const previous=await priorComposerSubmission(uid,draft.requestId);
      if (previous?.state==='sent') {
        acceptComposerServerRevision(draft,previous.draft);
        await consumeComposerSubmission(uid,text,attachments,quotes);return;
      }
    }
    // Persist the payload and its stable submission ID together below.
    // SEND performs fresh readiness checks before publishing, pasting and Enter;
    // an extra browser CHECK only adds another serial network/identity lookup.
    const uploaded = [];
    for (let i = 0; i < attachments.length; i++) {
      setSendButtonBusy(button, `上传 ${i + 1}/${attachments.length}`);
      if (attachments[i].staging) {
        await attachments[i].staging; // Staged on add; only a failure uploads here.
        if (attachments[i].uploadCancelled) throw new Error('附件上传已取消；输入已保留。');
      }
      uploaded.push({...await uploadComposerAttachment(attachments[i], uid), number:attachments[i].number});
    }
    const requestText = JSON.stringify({text, attachments:uploaded.map(a => ({upload_id:a.upload_id,number:a.number})), quotes});
    if (!(draft.report_prompt && draft.report_text===text && draft.requestId)
        && (draft.requestText !== requestText || !draft.requestId)) {
      draft.requestText = requestText; draft.requestId = crypto.randomUUID();
    }
    if (!await persistComposerDraft(uid)) throw new Error(draft.storageError || '提交标识尚未保存');
    const submittedRevision = draft.revision;
    setSendButtonBusy(button, '发送中');
    const sent = await sendToSession(text, null, uid, [], {requestId:draft.requestId,
      draftRevision:submittedRevision, attachments:uploaded, quotes});
    if (sent) await consumeComposerSubmission(uid,text,attachments,quotes);
    else sendFailed = true;
  } catch (error) {
    sendFailed = true;
    await appAlert('发送失败，输入保留：' + (error.message || error));
  } finally {
    composerSending = false; setSendButtonBusy(button, ''); add.disabled = false;
    renderComposerItems(); autoGrow(ta);
    // A disabled Send button (including keyboard/touch activation) can leave
    // focus on <body> after the error dialog closes. Resume the retained draft
    // only if the user has not focused another control meanwhile.
    if (sendFailed && composerUid === uid && !ta.disabled
        && (document.activeElement === button || document.activeElement === document.body)) {
      ta.focus({preventScroll:true});
    }
  }
}

$('#cinput').addEventListener('input', e => {
  const draft = composerDraft();
  if (draft) { draft.text = e.target.value; persistComposerDraft(); }
  if (composerHistoryPicker.open && e.target.value !== '') closeComposerHistory();
  autoGrow(e.target);
});
$('#cinput').addEventListener('keydown', e => {
  if (e.key === 'Tab') e.preventDefault();
  if (!composerHistoryPicker.open && PathCompletion.key(e.currentTarget, e, () => composerUid)) return;
  if (e.isComposing) return;
  if (composerHistoryPicker.open) {
    if (e.key === 'ArrowUp') {
      e.preventDefault();
      setComposerHistoryIndex(composerHistoryPicker.index - 1);
      return;
    }
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      setComposerHistoryIndex(composerHistoryPicker.index + 1);
      return;
    }
    if (e.key === 'Enter') {
      e.preventDefault();
      acceptComposerHistory();
      return;
    }
    if (e.key === 'Escape') {
      e.preventDefault();
      closeComposerHistory();
      return;
    }
    if (!['Shift', 'Control', 'Alt', 'Meta'].includes(e.key)) closeComposerHistory();
  } else if (e.key === 'ArrowUp' && e.currentTarget.value === '') {
    e.preventDefault();
    openComposerHistory();
    return;
  }
  // 手机软键盘没有方便的 Shift+Enter：Enter 始终换行，只允许按钮发送。
  ConversationUI.submitOnEnter(e, submitComposer);
});
MOBILE.addEventListener('change', () => {
  syncComposerMode();
  renderTakeoverBtn();
});
syncComposerMode();
// A mouse click submits the current draft; it must not move focus from the
// editor to a button that is disabled while SEND is in flight.
$('#csend').addEventListener('mousedown', event => {
  if (document.activeElement === $('#cinput')) event.preventDefault();
});
$('#csend').onclick = () => {
  submitComposer();
};
let composerEscAt = -Infinity;

async function revealNativeTerminal(uid = S.sel) {
  const name = takenOver(uid);
  if (!name || S.sel !== uid) return false;
  T.uid = uid;
  await openTermPane(name, true, MOBILE.matches ? null : 'full');
  return true;
}

function activeCliQuestion(uid) {
  const entry = cache.get(viewKey(uid));
  if (entry?.prompt?.questions?.length) return entry.prompt;
  const question = typeof pendingHistoryQuestion === 'function'
    ? pendingHistoryQuestion(entry) : null;
  return question ? {id: question.call_id, questions: question.questions} : null;
}

async function answerCliQuestion(uid, optionIndex) {
  const prompt = activeCliQuestion(uid);
  const rows = prompt?.questions;
  if (rows?.length !== 1 || rows[0].multiple || !rows[0].options?.[optionIndex]) return false;
  // 不同 CLI 的菜单定位语义不同（Claude 用方向键，Codex 用数字直选），
  // 具体按键必须由各自实现决定，不能在公共交互层猜测当前光标位置。
  const keys = sessiondockCli(uid)?.questionAnswerKeys(prompt, optionIndex);
  if (!keys?.length) return false;
  return sendToSession(null, keys, uid);
}

async function answerCliQuestionForm(uid, optionIndexes) {
  const prompt = activeCliQuestion(uid);
  const cli = sessiondockCli(uid);
  if (!cli?.canAnswerQuestionForm(prompt)) return false;
  const groups = cli.questionFormAnswerKeyGroups(prompt, optionIndexes);
  if (!groups?.length) return false;
  for (let i = 0; i < groups.length; i++) {
    if (!await sendToSession(null, groups[i], uid)) return false;
    // Enter 会让 Claude 卸载当前题并渲染下一题或 Review。分开发送并留出
    // 一个短事件循环间隔，避免后一题按键被旧题的输入处理器吞掉。
    if (i < groups.length - 1) {
      await new Promise(resolve => setTimeout(resolve, 50));
    }
  }
  return true;
}

async function cancelCliQuestion(uid) {
  composerEscAt = -Infinity;
  const keys = sessiondockCli(uid)?.questionCancelKeys(activeCliQuestion(uid));
  return keys?.length ? sendToSession(null, keys, uid) : false;
}

async function sendComposerEscape(now = performance.now()) {
  const uid = S.sel;
  const entry = cache.get(viewKey(uid));
  const visibleActivity = $('#activity')?.dataset.state;
  // activity 缓存可能来自上一个已结束的 Claude 进程；renderActivity 会把它
  // 隐藏。Esc 必须服从用户眼前的交互态，不能被这条旧 working 永久挡住回滚。
  const busy = !!entry?.prompt
    || !!pendingHistoryQuestion(entry)
    || ['working', 'waiting'].includes(visibleActivity);
  const draft = composerDraft(uid, false);
  const empty = !String($('#cinput')?.value || '').trim()
    && !(draft?.attachments?.length) && !(draft?.quotes?.some(q => q.text?.trim()));
  const escape = sessiondockCli(uid)?.repeatedEscape(now, composerEscAt, { busy, empty })
    || { rewind: false, nextAt: -Infinity };
  const rewind = escape.rewind;
  composerEscAt = escape.nextAt;
  const name = takenOver(uid);
  const sent = await sendToSession(null, ['Escape'], uid);
  if (!rewind || !sent || !name || S.sel !== uid) return sent;

  // 回滚点、恢复代码/对话的选项都由原生 CLI 自己维护。第二次 Esc 后直接
  // 揭示原生 TUI；确认回滚后服务端从编辑区与画面同步时间线（docs/cli-state.md）。
  await revealNativeTerminal(uid);
  return sent;
}
$('#cesc').onclick = () => sendComposerEscape();

$('#cadd').onclick = e => {
  e.stopPropagation();
  closeComposerHistory();
  const menu = $('#attach-menu');
  const open = menu.classList.toggle('hidden');
  $('#cadd').classList.toggle('on', !open);
  $('#cadd').setAttribute('aria-expanded', String(!open));
};
$('#attach-menu').onclick = e => {
  const button = e.target.closest('button[data-attach]');
  if (!button) return;
  const type = button.dataset.attach;
  closeAttachMenu();
  if (type === 'quote') {
    addComposerQuote(lastMessageSelectionUid === composerUid ? lastMessageSelection : '');
    lastMessageSelection = '';
    lastMessageSelectionUid = null;
    return;
  }
  chooseAttachmentFiles(type, $('#cfile'), addComposerFiles);
};
$('#cfile').onchange = e => {
  addComposerFiles([...e.target.files]);
  e.target.value = '';
};
document.addEventListener('click', e => {
  if (!e.target.closest('.attach-picker')) closeAttachMenu();
  if (!e.target.closest('.composer-input-wrap')) closeComposerHistory();
});
document.addEventListener('selectionchange', () => {
  const selection = getSelection();
  if (!selection || selection.isCollapsed || !selection.anchorNode || !selection.focusNode) return;
  const messages = $('#msgs');
  if (messages?.contains(selection.anchorNode) && messages.contains(selection.focusNode)) {
    lastMessageSelection = selection.toString().trim().slice(0, 16000);
    lastMessageSelectionUid = S.sel;
  }
});
const PASTE_CONFIRM_FILES = 5;
const PASTE_CONFIRM_BYTES = 50 * 1024 * 1024;
/** A paste of many or large files (a folder's worth of screenshots, a video)
 *  is often a slip; every paste surface asks once before staging them. */
function confirmPastedFiles(files) {
  const bytes = files.reduce((sum, file) => sum + (file.size || 0), 0);
  if (files.length <= PASTE_CONFIRM_FILES && bytes <= PASTE_CONFIRM_BYTES) return true;
  const size = bytes >= 1024 * 1024
    ? `${(bytes / 1048576).toFixed(bytes >= 100 * 1048576 ? 0 : 1)} MB`
    : `${Math.ceil(bytes / 1024)} KB`;
  return appConfirm(`粘贴了 ${files.length} 个文件，共 ${size}。继续？`);
}
/** 小批粘贴立即继续（同步，保持原有顺序）；大批先在页面中央确认。 */
function whenPasteConfirmed(files, go, then = () => {}) {
  const ok = confirmPastedFiles(files);
  if (ok === true) { go(); then(); }
  else ok.then(yes => { if (yes) go(); then(); });
}

function pasteAttachmentFiles(e, addFiles) {
  const directories = clipboardDirectoryNames(e.clipboardData);
  const files = clipboardAttachmentFiles(e.clipboardData);
  if (directories.length) {
    e.preventDefault();
    const warn = () => appAlert(`暂不支持直接粘贴文件夹：${directories.join('、')}。请先压缩后再粘贴。`);
    if (files.length) whenPasteConfirmed(files, () => addFiles(files), warn);
    else warn();
    return;
  }
  if (!files.length) {
    // 表格软件偶尔只提供 text/csv 剪贴板项而不提供 File。此时保留其
    // 二进制附件语义；普通 text/plain 粘贴仍完全交给浏览器。
    if (!clipboardCsvFile(e.clipboardData, file => addFiles([file]))) return;
    e.preventDefault();
    return;
  }
  // 带附件的剪贴板常同时携带 text/plain；交给浏览器会把那份文字再粘贴一次。
  e.preventDefault();
  whenPasteConfirmed(files, () => addFiles(files));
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

$('#cinput').addEventListener('paste', e => pasteAttachmentFiles(e, addComposerFiles));
bindFileDrop($('#composer'), addComposerFiles);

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

loadTermList();
if (SessionDockCapabilities.allows('terminal') && !SessionDockCapabilities.allows('live'))
  setTimeout(pollTermList, 3000);
