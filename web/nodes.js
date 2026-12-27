'use strict';

const HUB_MODE = document.querySelector('meta[name="sessiondock-mode"]')?.content === 'hub';
const STANDARD_STORAGE_PREFIX = SessionDockCapabilities.namespace
  || (HUB_MODE ? `sessiondock.hub.${location.pathname}.` : 'sessiondock.');
const STORAGE_PREFIX = PROJECT_VIEW.cwd
  ? STANDARD_STORAGE_PREFIX + `project.${encodeURIComponent(PROJECT_VIEW.cwd)}.` : STANDARD_STORAGE_PREFIX;
// list 只有启用的机器，别处都按它；machines 是设置页用的完整名单（含停用的），
// 顺序就是注册表顺序，只由用户在设置页拖动决定，不随启用状态变
const Nodes = {list: [], machines: [], off: new Set(), capabilities: {}, errors: new Map()};
// Read-only features can use the last successful observation during a failed probe.
// Launch controls use the current observation in Nodes.capabilities.
const observedNodeCapabilities = new Map();
try { Nodes.off = new Set(JSON.parse(SessionDockCapabilities.stored('nodesOff', STORAGE_PREFIX)) || []); } catch {}

function nodeOf(uid) {
  return HUB_MODE ? String(uid || '').match(/^[^:]+:([a-f0-9]{32})~/)?.[1] || '' : '';
}
function nodeSelected(row) { return !HUB_MODE || !Nodes.off.has(row.node_id); }
function selectedNodeIds() { return Nodes.list.filter(n => !Nodes.off.has(n.id)).map(n => n.id); }
function nodeDirectory(row, length = 999) {
  return (row.node_name ? row.node_name + ' ' : '') + shortCwd(row.cwd || '(未知)', length);
}
let nodesByNameList = null, nodesByNameLen = 0, nodesByNameMap = new Map();
// 机器配色由中央的注册表按机器配置，前端只负责显示。
function nodeColor(name) {
  const list = Nodes.list;
  if (nodesByNameList !== list || nodesByNameLen !== list.length) {
    nodesByNameList = list;
    nodesByNameLen = list.length;
    nodesByNameMap = new Map(list.map(n => [n.name, n]));
  }
  let node = nodesByNameMap.get(name);
  if (node && node.name !== name) {
    nodesByNameMap = new Map(list.map(n => [n.name, n]));
    node = nodesByNameMap.get(name);
  }
  return node?.color || '';
}
function nodeBadge(name) {
  return `<span class="node-badge" data-node-color="${esc(nodeColor(name))}">${esc(name)}</span>`;
}
function nodeDirectoryMarkup(row, length = 999) {
  return (row.node_name ? nodeBadge(row.node_name) + ' ' : '') + esc(shortCwd(row.cwd || '(未知)', length));
}
function newNodeId() { return HUB_MODE ? document.querySelector('#new-node')?.value || '' : ''; }
function newDirsKey() { return HUB_MODE ? 'newDirs.' + newNodeId() : 'newDirs'; }
function newNodeCapabilities() { return HUB_MODE ? Nodes.capabilities[newNodeId()] || {} : T; }
// A launch preference is independent of the view currently displaying history.
function agentStartMode(source) {
  return store.get('agentStartMode.' + source, 'sdk') === 'cli' || source === 'shell' ? 'cli' : 'sdk';
}
// 节点当前的 SDK 能力：Hub 用所属节点的周期探测结果，单机用 term/list。
// 启动时一次性的 SessionDockCapabilities.config 只作加载前的回退：之后安装或修复 CLI
// 并不会改写它，用它判断会让已可用的 SDK 一直显示为不可用。
function nodeCapabilities(node = '') {
  return HUB_MODE ? Nodes.capabilities[node] || {}
    : (typeof T !== 'undefined' && T.listLoaded && !T.listError ? T : SessionDockCapabilities.config);
}
function nativeSdkAvailable(source, node = '') {
  return nodeCapabilities(node).native_sdks?.[source] === true;
}
function agentSdkAvailable(source, node = '') {
  const cap = nodeCapabilities(node);
  return source === 'codex' ? cap.codex_sdk === true : cap.native_sdks?.[source] === true;
}
function hubSdkViewAvailable(source, node) {
  const cap = observedNodeCapabilities.get(node) || Nodes.capabilities[node] || {};
  return source === 'codex' ? cap.codex_sdk === true : cap.native_sdks?.[source] === true;
}
function agentStartUnavailable(source, node = '') {
  if (agentStartMode(source) === 'sdk')
    return agentSdkAvailable(source, node) ? '' : `${SOURCES[source]?.name || source} SDK 不可用，请在设置中选择 CLI 或配置 SDK。`;
  const cap = HUB_MODE ? Nodes.capabilities[node] || {} : T;
  return cap.sources?.[source] ? '' : `本机找不到 ${source} 命令`;
}
function newSdkEnabled(source) {
  return agentStartMode(source) === 'sdk' && agentSdkAvailable(source, newNodeId());
}
function anyNewSdkEnabled() {
  return ['codex','claude','grok','opencode','agy','kiro','codebuddy','droid','omp'].some(newSdkEnabled);
}
function sessionHasRunningSdk(uid) {
  if (!uid) return false;
  if (typeof S !== 'undefined' && S.liveSdk?.has(uid)) return true;
  return typeof T !== 'undefined' && Array.isArray(T.sdkSessions)
    && T.sdkSessions.some(row => row.uid === uid && row.running === true);
}
function findTermForSession(uid) {
  if (!uid || typeof T === 'undefined') return null;
  const name = typeof takenOver === 'function' ? takenOver(uid) : null;
  return (name && (T.list || []).find(row => row.name === name && row.running !== false && !row.stale))
    || (T.list || []).find(row => row.uid === uid && row.running !== false && !row.stale)
    || null;
}
function nativeSdkAvailableFor(sourceOrUid, agent = null) {
  const value = String(sourceOrUid || '');
  if (value.includes(':')) {
    return typeof NativeSdkView !== 'undefined' && NativeSdkView.available(value, agent);
  }
  const source = typeof sessionSourceOf === 'function' ? sessionSourceOf(sourceOrUid) : value;
  return agentSdkAvailable(source, newNodeId());
}
Object.assign(globalThis, {
  sessionHasRunningSdk, findTermForSession, nativeSdkAvailableFor,
});
function sessionTerminalEnabled(uid) {
  return typeof T !== 'undefined' && (HUB_MODE ? !!Nodes.capabilities[nodeOf(uid)]?.enabled : T.enabled);
}

const ConsoleUI = {errors: new Map(), busy: new Set()};

function consoleUnavailableReason(uid, agent = null, lastError = true, allowModeSwitch = false) {
  if (!uid) return '请先选择一个会话，再打开控制台。';
  if (S.liveExternalSdk.has(uid)) return '外部 ACP 会话仅可查看，请在原程序中操作。';
  if (agent) return '子代理没有独立控制台，请切换到主会话后打开控制台。';
  if (typeof T === 'undefined' || typeof takeover !== 'function')
    return '控制台组件尚未加载完成或加载失败，请稍后重试；持续失败时请刷新页面。';
  if (ConsoleUI.busy.has(uid)) return '正在打开控制台，请等待当前连接请求完成。';
  if (T.listError) return T.listError;
  if (!T.listLoaded) return '正在读取控制台状态，请稍后重试。';
  const sourceOfUid = typeof sessionSourceOf === 'function' ? sessionSourceOf(uid) : String(uid).split(':')[0];
  if (!allowModeSwitch && ['claude', 'grok', 'agy', 'kiro', 'codebuddy', 'droid', 'omp'].includes(sourceOfUid) && (S.liveSdk.has(uid) || sessionHasRunningSdk(uid)))
    return sourceOfUid === 'kiro'
      ? 'SDK 会话运行中，请先停止 SDK 会话再切换到 CLI 终端'
      : '此会话正在 SDK 模式运行，请先停止会话，再启动 CLI。';
  const nid = nodeOf(uid), node = Nodes.list.find(n => n.id === nid);
  const cap = HUB_MODE ? Nodes.capabilities[nid] : T;
  if (HUB_MODE) {
    if (!node) return '会话所属机器尚未加载或已被移除，无法连接控制台。';
    const error = Nodes.errors.get('term')?.find(e => e.node_id === nid);
    if (error) return `${node.name} 终端列表请求失败：${error.error || '服务器未返回原因'}。`;
    if (!cap) return `${node.name} 的控制台状态尚未返回，请稍后重试。`;
  }
  if (typeof sessionFinalScreenShown === 'function' && sessionFinalScreenShown(uid))
    return '';
  if (T.ended?.has(uid)) {
    // An exited instance leaves the button as "接管会话"
    // whenever the source has a resume-capable CLI profile (the click starts
    // a fresh `--resume`); only an unresumable source keeps the gray
    // explanation. The exited console is never reclaimed automatically.
    // A shell session's final screen is the console itself, so it must not go gray.
    const source = sessionTermMeta(uid)?.source || String(uid).split(':')[0];
    const resumable = !String(uid).startsWith('tmux:') && cap?.enabled
      && SessionDockCapabilities.allows('terminal_takeover') && !!cap?.resume_sources?.[source]
      && !linkedTermSession(uid, {followReplacement: true});
    if (!resumable) return T.ended.get(uid).reason;
  }
  const pending = T.pending?.find(row => row.record_id && pendingUid(row.name) === uid);
  if (pending?.stale) {
    const phase = typeof pendingPhase === 'function' ? pendingPhase(pending) : '';
    if (phase !== 'exited' && phase !== 'failed')
      return pending.unavailable_reason || '创建实例尚未就绪，不能连接控制台。';
  }
  if (!cap?.enabled) return `${node ? node.name + '：' : ''}${cap?.unavailable_reason || '服务报告控制台不可用，但未返回具体原因。'}`;
  const linked = linkedTermSession(uid, {followReplacement: true});
  const source = sessionTermMeta(uid)?.source || String(uid).split(':')[0];
  if (!linked && !cap.sources?.[source])
    return `${node ? node.name + '：' : ''}未配置可用的 ${SOURCES[source]?.name || source} 启动命令。请检查该机器的 CLI 安装和启动器配置，再重启服务。`;
  // An unlinked session can only be resumed through an explicitly
  // configured resume-capable CLI profile; otherwise no name-based guessing.
  if (!linked
      && !(SessionDockCapabilities.allows('terminal_takeover')
        && cap?.resume_sources?.[sessionTermMeta(uid)?.source || String(uid).split(':')[0]]))
    return '该会话没有通过完整 UID 和实例校验的运行中终端；不能按名称猜测关联。';
  return lastError ? ConsoleUI.errors.get(uid) || '' : '';
}

function paintConsoleAvailability(button, uid, agent = null) {
  const reason = consoleUnavailableReason(uid, agent, false);
  button.classList.toggle('console-unavailable', !!reason);
  button.dataset.unavailable = String(!!reason);
  button.disabled = false;
  setControlUnavailable(button, reason);
}

// Auxiliary views share the conversation's content area without disposing its state.
// Layout metadata only: no DOM text, native paths or credentials.
function contentElementState(element) {
  if (!element) return null;
  const style = element.ownerDocument.defaultView.getComputedStyle(element);
  const rect = element.getBoundingClientRect();
  const visible = element.checkVisibility ? element.checkVisibility({checkOpacity: true, checkVisibilityCSS: true})
    : style.visibility === 'visible' && style.opacity !== '0';
  return {visible: visible && rect.width > 0 && rect.height > 0,
    display: style.display, overflow_x: style.overflowX, overflow_y: style.overflowY,
    client_width: element.clientWidth, client_height: element.clientHeight,
    scroll_width: element.scrollWidth, scroll_height: element.scrollHeight,
    scroll_left: Math.round(element.scrollLeft), scroll_top: Math.round(element.scrollTop)};
}

function sessionContentLoad(doc, state) {
  if (SessionContentView.pane?.querySelector('iframe')?.contentDocument !== doc) return;
  SessionContentView.receipt('loaded', {state});
}

const SessionContentView = {
  kind: '', uid: '', agent: null, pane: null,
  scrollElement() {
    return this.kind === 'info' ? this.pane?.querySelector('iframe')?.contentDocument?.scrollingElement
      : this.pane?.querySelector('.sr-embedded');
  },
  snapshot() {
    const doc = this.pane?.querySelector('iframe')?.contentDocument;
    return {kind: this.kind, pane: contentElementState(this.pane),
      scroll: contentElementState(this.scrollElement()),
      ...(doc ? {html: contentElementState(doc.documentElement), body: contentElementState(doc.body)} : {})};
  },
  receipt(event, extra = {}) {
    if (!SessionDockCapabilities.allows('audit')) return;
    try {
      browserAuditEvent(`content_view.${event}`, {...this.snapshot(), ...extra});
      scheduleBrowserSnapshot(`content-${event}`);
    } catch { /* diagnostics must not interrupt view changes or content loading */ }
  },
  flushWheel() {
    clearTimeout(this.wheelTimer); this.wheelTimer = 0;
    const pending = this.wheelPending; this.wheelPending = null;
    if (!pending) return;
    const after = contentElementState(this.scrollElement());
    const moved = pending.moved || !!after && (after.scroll_top !== pending.before?.scroll_top || after.scroll_left !== pending.before?.scroll_left);
    this.receipt('scroll', {...pending, after, moved, duration_ms: Math.round(performance.now() - pending.started)});
  },
  watchWheel(target) {
    this.wheelController?.abort();
    this.wheelController = new AbortController();
    target.addEventListener('scroll', () => {
      const pending = this.wheelPending, element = this.scrollElement();
      if (pending && element && (Math.round(element.scrollTop) !== pending.before?.scroll_top
          || Math.round(element.scrollLeft) !== pending.before?.scroll_left)) pending.moved = true;
    }, {passive: true, capture: true, signal: this.wheelController.signal});
    target.addEventListener('wheel', event => {
      if (!SessionDockCapabilities.allows('audit')) return;
      if (!this.wheelPending) {
        this.wheelPending = {before: contentElementState(this.scrollElement()), attempts: 0,
          delta_x: 0, delta_y: 0, started: performance.now()};
        // One fixed window, never one receipt per frame or a success polling loop.
        this.wheelTimer = setTimeout(() => this.flushWheel(), 1000);
      }
      this.wheelPending.attempts++;
      this.wheelPending.delta_x += Math.round(event.deltaX);
      this.wheelPending.delta_y += Math.round(event.deltaY);
      this.wheelPending.delta_mode = event.deltaMode;
    }, {passive: true, capture: true, signal: this.wheelController.signal});
  },
  close() {
    if (!this.kind) return;
    this.flushWheel();
    this.receipt('changed', {action: 'close'});
    this.wheelController?.abort();
    this.kind = '';
    this.themeObserver?.disconnect();
    SessionDockResources.closeEmbedded();
    SdkView.close();
    this.pane?.remove();
    this.pane = null;
    $('#right').classList.remove('session-content-view', 'has-codex-sdk');
    if (typeof renderTakeoverBtn === 'function') renderTakeoverBtn();
    // SDK history is rendered only in its visible pane. If this close exposes
    // the ordinary conversation, build it now from the current cache. Opening
    // another embedded view or selecting another session needs no hidden tree.
    queueMicrotask(() => {
      const box = $('#msgs');
      if (this.kind || !box || this.uid !== S.sel || this.agent !== S.agent
          || SdkView.defaultFor(S.sel, S.agent)) return;
      const entry = cache.get(viewKey(S.sel, S.agent));
      if (!entry) return;
      if (box._sdkDeferred) void renderSession(entry.meta, entry.msgs, entry.activity);
      else if (box._sdkPendingMessages) {
        const pending = box._sdkPendingMessages;
        delete box._sdkPendingMessages;
        paintConversationDiff(box, entry, pending);
      }
    });
  },
  paintButtons(group, uid, agent) {
    if (!group) return;
    const content = this.uid === uid && this.agent === agent ? this.kind : '';
    const hasChat = sessionHasChatView(uid);
    const terminalVisible = !content && typeof T !== 'undefined' && !$('#termpane').classList.contains('hidden')
      && !!takenOver(uid) && (T.mode === 'full' || !hasChat || (MOBILE.matches && !sessionTerminalFirst(uid)));
    const active = content || (terminalVisible || !hasChat ? 'term' : 'chat');
    group.querySelector('#a-sdk').hidden = !SdkView.available(uid, agent);
    const chat = group.querySelector('#a-chat');
    chat.hidden = !hasChat;
    chat.style.display = hasChat ? '' : 'none';
    group.querySelector('#a-term').setAttribute('aria-expanded', String(terminalVisible));
    for (const button of group.querySelectorAll('button')) {
      const selected = button.id === 'a-' + active;
      button.classList.toggle('on', selected);
      button.setAttribute('aria-pressed', String(selected));
    }
  },
  sync() {
    if (this.kind && (this.uid !== S.sel || this.agent !== S.agent)) this.close();
    this.paintButtons($('#detail .session-views'), S.sel, S.agent);
    refreshSessionRunControls();
    updateMatchNav();
    return this.kind;
  },
  open(kind, uid, agent, options = {}) {
    if (this.kind === kind && this.uid === uid && this.agent === agent) {
      if (kind === 'sdk') SdkView.retryOpen();
      return;
    }
    this.close();
    this.kind = kind; this.uid = uid; this.agent = agent;
    this.pane = document.createElement('section');
    this.pane.id = 'session-content-view';
    this.pane.setAttribute('aria-label', {info: '会话信息', sdk: 'SDK'}[kind] || '会话资源');
    $('#right').append(this.pane);
    $('#right').classList.add('session-content-view');
    if (kind === 'info') {
      const frame = document.createElement('iframe');
      frame.title = '会话信息';
      const row = S.sessions.find(s => s.uid === uid) || cache.get(viewKey(uid, agent))?.meta;
      const params = new URLSearchParams({embedded:'1'});
      if (row?.sid && row.source) {
        params.set('sid', `${row.source}:${row.sid}`);
        if (row.node_id) params.set('node',row.node_id);
        const record = rowSessionUrl(row, uid, null, false).searchParams.get('record');
        if (record) params.set('record',record);
      }
      // The embedded detail is already bound to this exact sidebar selection.
      frame.sessionDockInfoTarget = {query:params.toString(), uid};
      frame.src = appUrl(`session-info.html?${params}`);
      const syncTheme = () => {
        if (frame.contentDocument?.documentElement)
          frame.contentDocument.documentElement.dataset.theme = document.documentElement.dataset.theme;
      };
      frame.onload = () => {
        syncTheme();
        if (frame.contentDocument) this.watchWheel(frame.contentDocument);
        this.receipt('loaded', {state: 'document'});
      };
      const observer = new MutationObserver(syncTheme);
      observer.observe(document.documentElement, {attributes: true, attributeFilter: ['data-theme']});
      this.themeObserver?.disconnect(); this.themeObserver = observer;
      this.pane.append(frame);
    } else if (kind === 'sdk') {
      SdkView.open(uid, this.pane, agent, options);
      $('#right').classList.toggle(
        'has-codex-sdk',
        this.pane.classList.contains('sdk-pane') && !this.pane.classList.contains('native-sdk-pane')
      );
    } else {
      this.watchWheel(this.pane);
      SessionDockResources.open(S.sessions.find(row => row.uid === uid) || {uid}, this.pane);
    }
    if (typeof renderTakeoverBtn === 'function') renderTakeoverBtn();
    this.receipt('changed', {action: 'open'});
  },
};

// Lazy-load session-resources only when the user opens a resource view while
// keeping setLoader/open/closeEmbedded synchronously callable beforehand.
if (!window.SessionDockResources) {
  window.SessionDockResources = (() => {
    let pendingLoader = null, loading = null, activeOpenToken = 0;
    const ensureLoaded = () => loading ||= Promise.all([
      SessionDockAssets.style('session-resources.css'),
      SessionDockAssets.script('session-resources.js'),
    ]).then(() => {
      const real = window.SessionDockResources;
      if (pendingLoader && real && real !== stub) real.setLoader(pendingLoader);
      return real;
    }, error => { loading = null; throw error; });
    const stub = {
      setLoader(fn) { pendingLoader = fn; },
      closeEmbedded() { activeOpenToken++; },
      open(session, host = null) {
        const token = ++activeOpenToken;
        if (host) host.innerHTML = '<div class="spin">正在加载资源视图…</div>';
        void ensureLoaded().then(real => {
          if (token !== activeOpenToken || !real || real === stub) return;
          if (host && (!host.isConnected || SessionContentView.pane !== host || SessionContentView.kind !== 'resources')) return;
          if (host) host.replaceChildren();
          real.open(session, host);
        }).catch(error => {
          if (token !== activeOpenToken) return;
          if (host && host.isConnected && SessionContentView.pane === host) {
            host.innerHTML = `<div class="empty">加载资源视图失败：${typeof esc === 'function' ? esc(error.message || error) : String(error.message || error)}</div>`;
          }
        });
      },
    };
    return stub;
  })();
}

function consoleButtonMarkup() {
  return `<div class="seg session-views" role="group" aria-label="会话视图">
    <button id="a-sdk" type="button" title="SDK" aria-label="SDK" aria-pressed="false" hidden>${uiIcon('sdk')}</button>
    <button id="a-chat" type="button" title="对话" aria-label="对话">${uiIcon('chat')}</button>
    <button id="a-term" type="button" title="终端" aria-label="终端" aria-pressed="false">${uiIcon('terminal')}</button>
    <button id="a-info" type="button" title="信息" aria-label="信息">${uiIcon('info')}</button>
    <button id="a-resources" type="button" title="资源" aria-label="资源" data-session-resources>${uiIcon('resource-cpu')}</button>
  </div>`;
}

function bindConsoleButton(button, uid, agent = null) {
  if (!button) return;
  const group = button.closest('.session-views');
  if (group) {
    // A history refresh binds the new header before inserting it into the page.
    SessionContentView.paintButtons(group, uid, agent);
    const chat = group.querySelector('#a-chat');
    if (chat) {
      chat.onclick = () => {
        if (!sessionHasChatView(uid) || S.sel !== uid || S.agent !== agent) return;
        SdkView.selectMode(uid, agent, 'chat');
        SessionContentView.close();
        if (MOBILE.matches && !sessionTerminalFirst(uid)) closeTermPane();
        else {
          T.mode = 'collapsed';
          store.set('termmode', T.mode);
          rememberTermLayout();
          layoutTermPane();
          renderTakeoverBtn();
        }
      };
    }
    const info = group.querySelector('#a-info');
    const infoReason = String(uid).startsWith('tmux:') || SdkView.pending(uid) ? '会话尚未落盘，暂时没有会话信息。'
      : agent ? '请切换到主会话查看会话信息。'
      : SessionDockCapabilities.config.session_relations !== true ? '此服务尚未提供会话信息。' : '';
    setControlUnavailable(info, infoReason);
    info.onclick = () => { if (!infoReason) SessionContentView.open('info', uid, agent); };
    group.querySelector('#a-resources').onclick = () => {
      SessionContentView.open('resources', uid, agent);
    };
    const sdk = group.querySelector('#a-sdk');
    if (sdk) {
      // 各来源按节点原生协议能力开放 SDK 视图。
      sdk.onclick = () => { if (SdkView.available(uid, agent)) SessionContentView.open('sdk', uid, agent); };
    }
  }
  button.onclick = async () => {
    const reason = consoleUnavailableReason(uid, agent, false);
    if (reason) { paintConsoleAvailability(button, uid, agent); return; }
    SdkView.selectMode(uid, agent, 'terminal');
    SessionContentView.close();
    // 上次连接失败不再拦一道确认框：点击直接重新接入并显示 pty，失败时明确提示原因。
    ConsoleUI.busy.add(uid);
    ConsoleUI.errors.delete(uid);
    paintConsoleAvailability(button, uid, agent);
    try {
      if (linkedTermSession(uid, {followReplacement: true})) await toggleLinkedTermSession(uid, !!group);
      else await takeover(uid, button);
    } catch (error) {
      const message = error.message || String(error);
      ConsoleUI.errors.set(uid, message);
      await appAlert('打开控制台失败：\n' + message);
    } finally {
      ConsoleUI.busy.delete(uid);
      if (typeof renderTakeoverBtn === 'function') renderTakeoverBtn();
    }
  };
  paintConsoleAvailability(button, uid, agent);
}

function applyNodeState(data, context = 'nodes') {
  if (!HUB_MODE || !data) return;
  if (Array.isArray(data.nodes)) Nodes.list = data.nodes;
  if (Array.isArray(data.machines)) Nodes.machines = data.machines;
  if (data.capabilities) {
    const failed = new Set((data.errors || []).map(error => error.node_id));
    for (const [node, cap] of Object.entries(data.capabilities)) {
      if (!failed.has(node)) observedNodeCapabilities.set(node, cap);
    }
    Nodes.capabilities = data.capabilities;
  }
  if (Array.isArray(data.errors)) Nodes.errors.set(context, data.errors);
  renderNodes();
}

function nodeClock(ts) {
  return new Date(ts * 1000).toLocaleString('zh-CN',
    {hour12: false, month: 'numeric', day: 'numeric', hour: '2-digit', minute: '2-digit'});
}
function nodeAgo(ts) {
  const s = Math.max(0, Math.round(Date.now() / 1000 - ts));
  if (s < 60) return `${s} 秒`;
  if (s < 3600) return `${Math.floor(s / 60)} 分钟`;
  if (s < 86400) return `${Math.floor(s / 3600)} 小时 ${Math.floor(s % 3600 / 60)} 分`;
  return `${Math.floor(s / 86400)} 天 ${Math.floor(s % 86400 / 3600)} 小时`;
}
function nodeOfflineReason(node) {
  if (node?.online !== false) return '';
  const fallback = [...Nodes.errors.values()].flat().find(e => e.node_id === node.id)?.error;
  const path = {'/api/live': '运行状态', '/api/sessions': '会话列表', '/api/term/list': '终端列表'}[node.failed_path];
  const lines = [`${node.name} 离线：${node.error || fallback || '中央站未能连接该机器，暂未收到具体错误原因。'}`];
  if (path) lines.push(`失败请求：${path}。`);
  if (node.offline_since) lines.push(`已离线 ${nodeAgo(node.offline_since)}（自 ${nodeClock(node.offline_since)}）。`);
  if (node.checked_at) lines.push(`上次检测：${nodeAgo(node.checked_at)}前；中央每 10 秒自动重试，机器恢复后会自动回到列表。`);
  if (node.last_seen) lines.push(`当前显示的是 ${nodeClock(node.last_seen)} 同步的离线缓存会话。`);
  return lines.join('\n');
}

function nodeRequestFailures(node) {
  if (!node) return [];
  const labels = {search: '全文搜索', sessions: '会话列表', live: '运行状态', term: '终端列表'};
  return ['live', 'term', 'sessions', 'search']
    .filter(context => (Nodes.errors.get(context) || []).some(row => row.node_id === node.id))
    .map(context => labels[context]);
}

function nodeChipReason(node) {
  const offline = nodeOfflineReason(node);
  if (offline) return offline;
  const failed = nodeRequestFailures(node);
  if (!failed.length) return '';
  return `${node.name} ${failed.join('、')}失败或超时。相关结果可能不完整或未更新。`;
}

// 顶栏压缩时机器 chip 只显示缩写：首字母；与其它机器首字母相同就用前两个字母。
function nodeAbbrs(nodes) {
  const lead = (name, n) => Array.from(String(name || '').trim()).slice(0, n).join('').toLowerCase();
  const shown = text => text.charAt(0).toUpperCase() + text.slice(1);
  return new Map(nodes.map(node => {
    const clash = nodes.some(other => other !== node && lead(other.name, 1) === lead(node.name, 1));
    return [node.id, shown(lead(node.name, clash ? 2 : 1))];
  }));
}

function applyNodeFilterChange() {
  store.set('nodesOff', [...Nodes.off]);
  renderNodes(); renderChips(); renderSide();
  showSessionCount(sidebarSessions().filter(nodeSelected).length);
  if (S.results !== null) void runSearch();
}

function renderNodes() {
  nodesByNameList = null;
  if (!HUB_MODE) return;
  const host = document.querySelector('#node-chips');
  if (!host) return;
  const scroll = host.scrollLeft;
  const toolbarScroll = host.parentElement.scrollLeft;
  const picker = document.querySelector('#node-picker');
  if (picker) picker.hidden = false;
  else host.hidden = false;
  const existing = new Map([...host.children].map(b => [b.dataset.node, b]));
  let position = 0;
  const button = (id, text, on, click, title = '') => {
    const b = existing.get(id) || document.createElement('button');
    b.type = 'button'; b.classList.toggle('on', on);
    b.title = title;
    b.setAttribute('aria-pressed', String(on)); b.onclick = click;
    if (host.children[position] !== b) host.insertBefore(b, host.children[position] || null);
    position++;
    return b;
  };
  const abbrs = nodeAbbrs(Nodes.list);
  const counts = new Map();
  for (const row of sidebarSessions()) if (sessionInScope(row)) counts.set(row.node_id, (counts.get(row.node_id) || 0) + 1);
  for (const n of Nodes.list) {
    const count = S.catalogReady ? counts.get(n.id) || 0 : '–';
    const reason = nodeChipReason(n);
    const item = button(n.id, `${n.name} ${count}`,
      !Nodes.off.has(n.id), e => {
        if (n.online === false) return;
        rememberMultipleFilters('nodesOff', Nodes.list.map(node => node.id), Nodes.off);
        Nodes.off.has(n.id) ? Nodes.off.delete(n.id) : Nodes.off.add(n.id);
        applyNodeFilterChange();
      }, reason || filterShortcutHint);
    const abbr = abbrs.get(n.id);
    if (item.dataset.label !== n.name || item.dataset.abbr !== abbr || item.dataset.count !== String(count)) {
      const name = document.createElement('span');
      name.className = 'node-name'; name.textContent = n.name;
      const short = document.createElement('span');
      short.className = 'node-abbr'; short.textContent = abbr;
      const countLabel = document.createElement('b');
      countLabel.className = 'node-count'; countLabel.textContent = count;
      item.replaceChildren(name, short, countLabel);
      item.dataset.label = n.name; item.dataset.abbr = abbr; item.dataset.count = count;
    }
    item.dataset.node = n.id;
    item.dataset.nodeColor = n.color || '';
    item.classList.toggle('node-offline', n.online === false);
    setControlUnavailable(item, n.online === false ? nodeOfflineReason(n) : '');
    item.classList.toggle('node-issue', n.online !== false && !!reason);
    item.ariaLabel = `${n.name} ${count}` + (reason ? `，${reason}` : '');
    item.ondblclick = () => {
      if (n.online === false) return;
      Nodes.off = new Set(Nodes.list.filter(x => x.id !== n.id).map(x => x.id));
      applyNodeFilterChange();
    };
  }
  for (const [id, item] of existing) if (!Nodes.list.some(n => n.id === id)) item.remove();
  host.scrollLeft = scroll;
  host.parentElement.scrollLeft = toolbarScroll;
  const notice = document.querySelector('#node-notice');
  if (notice && (!notice.hidden || notice.textContent)) {
    notice.textContent = '';
    notice.hidden = true;
  }
}

async function loadNodes() {
  if (!HUB_MODE) return;
  const r = await fetch(appUrl('api/nodes'));
  if (!r.ok) throw new Error('无法读取机器列表');
  applyNodeState(await r.json());
}

function nodePickerReason(node, available, unavailable) {
  if (node.online === false) return '离线';
  if (Nodes.errors.get('term')?.some(error => error.node_id === node.id)) return '能力读取失败';
  if (!Nodes.capabilities[node.id]) return '尚未读取能力';
  return available ? '' : unavailable;
}

function prepareNewNode() {
  if (!HUB_MODE) return;
  const select = document.querySelector('#new-node');
  const previous = select.value;
  const selected = selectedNodeIds();
  const preferred = nodeOf(S.sel) || (selected.length === 1 ? selected[0]
    : previous || store.get('newNode', ''));
  select.replaceChildren();
  for (const n of Nodes.list) {
    const available = Nodes.capabilities[n.id]?.enabled
      || (Nodes.capabilities[n.id]?.codex_sdk === true || Object.values(Nodes.capabilities[n.id]?.native_sdks || {}).some(Boolean));
    const option = document.createElement('option');
    option.value = n.id;
    const reason = nodePickerReason(n, available, '无法启动会话');
    option.textContent = reason ? `${n.name}（${reason}）` : n.name;
    option.disabled = !!reason;
    select.appendChild(option);
  }
  if ([...select.options].some(o => o.value === preferred && !o.disabled)) select.value = preferred;
  else select.value = [...select.options].find(o => !o.disabled)?.value || '';
  document.querySelector('#new-node-label').hidden = false;
}

// 切换机器时按目录存在性保留输入；检查期间的新输入和机器切换使旧结果失效。
let newCwdCheck = 0;
async function newNodeExistingDirs(paths, node = newNodeId()) {
  try {
    const response = await fetch(appUrl('api/term/check-dirs'), {
      method: 'POST', headers: {'Content-Type': 'application/json'}, cache: 'no-store',
      body: JSON.stringify({paths, ...(HUB_MODE ? {_node: node} : {})}),
    });
    const data = await response.json();
    return response.ok && Array.isArray(data.directories) ? data.directories : [];
  } catch { return []; }
}

async function newNodeHasDir(path, node = newNodeId()) {
  // 盘符根目录和 UNC 共享本身不一定有可列举的父目录，按原路径精确检查。
  if (windowsSessionDir(path) || path.startsWith('~\\')) {
    return (await newNodeExistingDirs([path], node)).includes(path);
  }
  const value = path.length > 1 ? path.replace(/\/+$/, '') : path;
  if (value === '/' || value === '~') return true;
  if (!canCompleteCwd(value)) return false;
  try {
    const params = new URLSearchParams({ path: value, limit: '50' });
    if (HUB_MODE) params.set('node', node);
    const response = await fetch(appUrl(`api/term/complete-dir?${params}`), { cache: 'no-store' });
    const data = await response.json();
    return response.ok && Array.isArray(data.directories) && data.directories.includes(value + '/');
  } catch { return false; }
}

function refreshNewNodeFields() {
  const check = ++newCwdCheck, node = newNodeId();
  closeCwdPicker();
  const cap = newNodeCapabilities();
  cwdCompletion.common = commonSessionDirs();
  cwdCompletion.commonLoading = true;
  for (const input of document.querySelectorAll('input[name="new-source"]')) {
    const isShellContinue = input.value === 'shell' && !!newContinueOrigin;
    const unavailable = isShellContinue ? 'SSH 会话不支持接续' : agentStartUnavailable(input.value, node);
    input.disabled = !!unavailable;
    const name = SOURCES[input.value]?.name || (input.value === 'shell' ? 'SSH' : input.value);
    const reason = isShellContinue ? unavailable
      : !unavailable ? ''
      : !cap.sources?.[input.value] ? '此机器未安装或未配置该客户端'
      : unavailable;
    input.closest('label').title = !reason ? name : (reason.startsWith(name) ? reason : `${name}：${reason}`);
  }
  const checked = document.querySelector('input[name="new-source"]:checked');
  if (!checked || checked.disabled) document.querySelector('input[name="new-source"]:not(:disabled)')?.click();
  document.querySelector('#new-session-error').textContent = '';
  document.querySelector('#new-session-go').disabled = !cap.enabled && !anyNewSdkEnabled();
  if (PROJECT_VIEW.cwd) return;
  const input = document.querySelector('#new-cwd');
  const value = input.value;
  void newNodeHasDir(value.trim(), node).then(exists => {
    if (exists || check !== newCwdCheck || node !== newNodeId()
        || !document.querySelector('#new-session-dialog').open || input.value !== value) return;
    input.value = '';
    renderCommonCwdOptions();
  });
  renderCommonCwdOptions();
  void loadSharedCwdOptions();
}

document.addEventListener('DOMContentLoaded', () => {
  if (!HUB_MODE) return;
  document.querySelector('#new-node').onchange = () => {
    store.set('newNode', newNodeId());
    refreshNewNodeFields();
  };
  void loadNodes().catch(() => {});
});
