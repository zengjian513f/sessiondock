'use strict';

// Native providers share the SDK surface, draft/upload store and history
// renderer. Protocol translation and process ownership stay on the node.
const NATIVE_SDK_SOURCES = Object.freeze({
  claude: {source: 'claude', title: 'Claude', emptyTitle: '新建 Claude 会话', busyCode: 'native_sdk_session_busy'},
  grok: {source: 'grok', title: 'Grok', emptyTitle: '新建 Grok 会话', busyCode: 'native_sdk_session_busy'},
  opencode: {source: 'opencode', title: 'OpenCode', emptyTitle: '新建 OpenCode 会话', busyCode: 'native_sdk_session_busy'},
  agy: {source: 'agy', title: 'Agy', emptyTitle: '新建 Agy 会话', busyCode: 'native_sdk_session_busy'},
  kiro: {source: 'kiro', title: 'Kiro', emptyTitle: '新建 Kiro 会话', busyCode: 'kiro_sdk_session_busy'},
  codebuddy: {source: 'codebuddy', title: 'CodeBuddy', emptyTitle: '新建 CodeBuddy 会话', busyCode: 'native_sdk_session_busy'},
  droid: {source: 'droid', title: 'Droid', emptyTitle: '新建 Droid 会话', busyCode: 'native_sdk_session_busy'},
});
const NATIVE_SDK_STREAM_STALL_MS = 30000;

// Copy JSON containers without copying immutable strings. UI-local queue or
// setting updates must not mutate the wire baseline used by the next delta.
function nativeSdkSnapshotCopy(value) {
  if (Array.isArray(value)) return value.map(nativeSdkSnapshotCopy);
  if (value && typeof value === 'object') return Object.fromEntries(
    Object.entries(value).map(([key, child]) => [key, nativeSdkSnapshotCopy(child)]));
  return value;
}

// Shallowly isolate top-level snapshot containers mutated by UI state while
// preserving === object identity for unchanged raw.items[i] entries across deltas.
function nativeSdkIsolateRaw(raw) {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return raw || {};
  return {
    ...raw,
    ...(Array.isArray(raw.items) ? {items: raw.items.slice()} : {}),
    ...(Array.isArray(raw.input_queue) ? {input_queue: raw.input_queue.slice()} : {}),
    ...(raw.capabilities && typeof raw.capabilities === 'object' ? {capabilities: {...raw.capabilities}} : {}),
  };
}

// Full transcripts contain tool results and metadata absent from headless
// replay. Retain the persisted prefix, including its pagination gap, and join
// only newer native steps. A user turn ID alone cannot locate that boundary.
function nativeSdkAgyHistoryJoin(view, raw = view.raw) {
  if (!view.uid?.startsWith('agy:')) return null;
  const messages = view.historyData?.messages || [];
  for (let i = messages.length - 1; i >= 0; i--) {
    const message = messages[i];
    if (Number.isInteger(message.native_step_index)
        && ['DONE', 'ERROR'].includes(message.native_step_status))
      return nativeSdkAgyJoinNotices(view, raw, message.native_step_index, i + 1);
  }
  return null;
}

function nativeSdkAgyStep(item) {
  if (Number.isInteger(item.native?.step_index)) return item.native.step_index;
  const match = /:step:(\d+)(?::thinking)?$/.exec(item.native_id || item.id || '');
  return match ? Number(match[1]) : null;
}

function nativeSdkAgySkippedQuestion(view) {
  if (!view.connected || view.readOnly || view.running || !view.capabilities.send
      || view.raw.input_queue?.length) return null;
  const user = view.raw.items?.findLast(item => item.role === 'user');
  const messages = view.historyData?.messages || [];
  const start = messages.findLastIndex(item => item.role === 'user');
  // Only offer a follow-up for the latest turn observed by this SDK runtime.
  if (!user || start < 0 || messages[start].native_step_index !== nativeSdkAgyStep(user)) return null;
  const tail = messages.slice(start + 1);
  const call = tail.findLast(item => item.role === 'tool' && item.name === 'ask_question');
  if (!call?.call_id) return null;
  const result = tail.findLast(item => item.role === 'tool_result' && item.call_id === call.call_id);
  if (result?.native_type !== 'GENERIC' || result.native_step_status !== 'DONE' || result.error
      || typeof result.text !== 'string') return null;
  let questions;
  try {
    questions = JSON.parse(call.text).args?.questions;
  } catch (_) {
    return null;
  }
  if (!Array.isArray(questions) || !questions.length || !questions.every(q =>
    typeof q?.question === 'string' && q.question.trim() && Array.isArray(q.options)
    && q.options.every(option => typeof option === 'string' && option.trim()))) return null;
  // Both native formats are complete tool results: older versions write empty
  // answers and newer ones write "User Skipped" for every question.
  const lines = result.text.replace(/^(?:Created At: [^\r\n]+\r?\nCompleted At: [^\r\n]+\r?\n)+/, '')
    .trimEnd().split(/\r?\n/);
  if (lines.length !== questions.length || !lines.every((line, index) => {
    const prefix = `A${index + 1}:`;
    return [prefix, `${prefix} User Skipped`].includes(line.trimEnd());
  })) return null;
  return {id: `agy-question:${call.call_id}`, questions};
}

function nativeSdkAgyJoinNotices(view, raw, step, cut) {
  const messages = view.historyData.messages, notices = new Map();
  const calls = new Map();
  const head = view.historyData.partial?.head;
  const planned = new Set(), recorded = new Set();
  for (let i = head || 0; i < cut; i++) {
    const message = messages[i];
    if (!message.call_id) continue;
    if (message.role === 'tool') planned.add(message.call_id);
    else if (message.role === 'tool_result') recorded.add(message.call_id);
  }
  let anchor = null, addedHead = 0;
  for (const item of raw?.items || []) {
    if (item.role === 'tool' && planned.has(item.call_id) && !recorded.has(item.call_id))
      calls.set(item.call_id, item);
    const index = nativeSdkAgyStep(item);
    if (index !== null) {
      anchor = Math.max(anchor ?? index, index);
    } else if (item.role === 'user') {
      anchor = null;
    } else if (item.role === 'system' && item.native_type !== 'checkpoint'
        && anchor !== null && anchor <= step) {
      // Bridge notices have no native step of their own. Keep their position
      // after the preceding replay step when that step moves into history.
      // Timestamps are display metadata, not a substitute for stream order.
      let at = messages.findIndex(message => Number.isInteger(message.native_step_index)
        && message.native_step_index > anchor);
      if (at < 0 || at > cut) at = cut;
      notices.set(item, {at, message: SdkUI.messageTime(view, nativeSdkMessage(item, 'agy'))});
      if (head && (at < head || (at === head && anchor <= messages[head - 1]?.native_step_index))) addedHead++;
    }
  }
  return {step, cut, notices, calls,
    partial: head ? {...view.historyData.partial, head: head + addedHead} : view.historyData.partial};
}

function nativeSdkSnapshotDelta(before, change) {
  if (change === null) return before;
  switch (change.kind) {
    case 'value': return change.value;
    case 'object': {
      if (!before || typeof before !== 'object' || Array.isArray(before)) break;
      const fields = new Map(Object.entries(before));
      for (const key of change.remove) fields.delete(key);
      for (const [key, patch] of change.fields) fields.set(key, nativeSdkSnapshotDelta(fields.get(key), patch));
      return Object.fromEntries(fields);
    }
    case 'array': {
      if (!Array.isArray(before)) break;
      const values = before.slice();
      for (const [index, patch] of change.fields) {
        if (!Number.isInteger(index) || index < 0 || index >= values.length) throw Error('SDK delta index');
        values[index] = nativeSdkSnapshotDelta(values[index], patch);
      }
      return values;
    }
    case 'splice':
      if (Array.isArray(before) && Number.isInteger(change.start) && Number.isInteger(change.delete)
          && change.start >= 0 && change.delete >= 0 && change.start + change.delete <= before.length) {
        return before.slice(0, change.start).concat(change.values, before.slice(change.start + change.delete));
      }
      break;
    case 'text':
      if (typeof before === 'string' && Number.isInteger(change.start) && Number.isInteger(change.delete)
          && change.start >= 0 && change.delete >= 0 && change.start + change.delete <= before.length) {
        return before.slice(0, change.start) + change.text + before.slice(change.start + change.delete);
      }
      break;
  }
  throw Error('SDK delta baseline');
}

// The wire array belongs to the subscription. Publish only changed item
// references to the independently owned UI array at the next paint.
function nativeSdkItemDelta(raw, change) {
  if (change?.kind !== 'object' || change.remove.length || change.fields.length !== 1
      || change.fields[0][0] !== 'items' || change.fields[0][1].kind !== 'array'
      || !Array.isArray(raw?.items)) return null;
  const items = raw.items, changes = new Map();
  for (const [index, patch] of change.fields[0][1].fields) {
    if (!Number.isInteger(index) || index < 0 || index >= items.length) throw Error('SDK delta index');
    changes.set(index, nativeSdkSnapshotDelta(changes.has(index) ? changes.get(index) : items[index], patch));
  }
  for (const [index, item] of changes) items[index] = item;
  return changes;
}

function nativeSdkTurnMeta(item) {
  return `${item.role || ''}\0${item.turn_id ?? ''}\0${item.phase || ''}\0${item.interrupted ? 1 : 0}\0${item.silent ? 1 : 0}\0${item.event_kind || ''}\0${item.subtask_outcome ? 1 : 0}`;
}

function nativeSdkTurnProgress(raw, source) {
  const {progress, items} = raw;
  if (!progress || !Array.isArray(items)) return null;
  const start = items.findLastIndex(item =>
    (item.role === 'user' || (source === 'grok' && item.tool_name === 'shell'))
    && (progress.request_id ? item.request_id === progress.request_id
      : !item.steered && item.delivery !== 'steer' && item.delivery_state !== 'queued'
        && item.status !== 'queued' && !String(item.id).startsWith('steer:')));
  if (start < 0) return null;
  const prompt = items[start];
  const body = items.slice(start + 1).filter(item => !item.parent_tool_use_id
    && (!progress.request_id || !item.request_id || item.request_id === progress.request_id));
  const isThought = item => item.role === 'thinking' && item.id !== 'plan-1';
  const isReply = item => item.role === 'assistant' && item.phase !== 'commentary'
    && item.native_type !== 'error_message';
  const isTool = item => item.role === 'tool' && (['running', 'in_progress', 'inProgress', 'ACTIVE'].includes(item.status)
    || (!item.status && !item.result && (['tool_call', 'tool_use'].includes(item.native_type)
      || (item.native_block?.type === 'tool_use' && !item.sdk_streaming))));
  const tools = body.filter(isTool).map(item => item.name || item.tool_name || '工具');
  const tail = (progress.stream_item && body.find(item => item.id === progress.stream_item))
    || body.findLast(item => isThought(item) || isReply(item) || ['tool', 'tool_result'].includes(item.role));
  const streaming = tail && (tail.sdk_streaming === true || tail.id === progress.stream_item
    || (source === 'grok' && Array.isArray(tail.native_content))
    || (source === 'agy' && tail.status === 'ACTIVE'));
  const count = item => {
    const text = item.text ?? item.content;
    return typeof text === 'string' && !/^\s*$/.test(text) ? SdkUI.characterCount(text) : 0;
  };
  const label = streaming && isReply(tail) && count(tail) ? '生成回复'
    : tools.length ? '执行工具' : streaming && isThought(tail) ? '思考中' : '处理中';
  let replies = 0, summaries = 0;
  const finishedTools = source === 'agy' ? [] : null;
  for (const item of body) {
    if (isReply(item)) replies += count(item);
    if (isThought(item)) summaries += count(item);
    if (finishedTools && item.role === 'tool' && item.status === 'DONE')
      finishedTools.push(item.name || item.tool_name || '工具');
  }
  // Agy may display the bridge's queued user echo before it is dispatched.
  // OpenCode's user record can likewise predate consumption by its inbox.
  const firstOutput = body.find(item => source === 'agy'
    ? (item.ts || item.received_at) && (isThought(item) || isReply(item) || item.role === 'tool')
    : isThought(item) || isReply(item) || isTool(item));
  const begin = source === 'agy' ? prompt.ts || firstOutput?.ts || firstOutput?.received_at
    : source === 'opencode' ? firstOutput?.ts : prompt.ts || prompt.received_at;
  return {label, tools, finishedTools, replies, summaries, started: Date.parse(begin), summaryName: '思考记录',
    note: raw.runtime_error ? `运行实例：${raw.runtime_error}` : ''};
}

function agyAgentStepProgress(entry, note) {
  const messages = entry?.msgs;
  const last = messages?.findLastIndex(item => Number.isInteger(item.native_step_index)) ?? -1;
  if (last < 0) return null;
  const step = messages[last];
  if (step.native_type !== 'PLANNER_RESPONSE'
      || !['ACTIVE', 'RUNNING'].includes(step.native_step_status)) return null;
  let first = last;
  while (first > 0 && messages[first - 1].native_step_index === step.native_step_index) first--;
  const tools = [];
  let replies = 0, summaries = 0;
  for (const item of messages.slice(first, last + 1)) {
    if (item.role === 'tool') tools.push(item.name || '工具');
    if (item.role === 'assistant') replies += SdkUI.characterCount(item.text || '');
    if (item.role === 'thinking') summaries += SdkUI.characterCount(item.text || '');
  }
  const label = replies ? '生成回复' : tools.length ? '执行工具' : summaries ? '思考中' : '处理中';
  return {label, tools, replies, summaries, started: Date.parse(step.ts),
    scope: '当前步骤', summaryName: '思考记录', showCounts: true, note};
}

function agentHistoryProgress(entry, reason, wholeTask) {
  const messages = entry?.msgs || [];
  const relevant = item => ['thinking', 'assistant', 'assistant·subagent', 'tool', 'tool_result'].includes(item.role)
    && !item.error;
  const input = messages.findLastIndex(item => item.role === 'user' || item.role === 'user·subagent');
  const turn = input >= 0 ? messages.slice(input + 1) : messages;
  const tail = turn.findLast(relevant);
  if (!tail) return null;
  const body = input >= 0 || wholeTask ? turn : tail.turn_id ? turn.filter(item => item.turn_id === tail.turn_id) : [tail];
  const results = new Set(body.filter(item => item.role === 'tool_result' && item.call_id).map(item => item.call_id));
  const runningTools = body.filter(item => item.role === 'tool' && (
    ['running', 'in_progress', 'inProgress'].includes(item.status)
    || item === tail && !item.status && item.call_id && !item.result && !results.has(item.call_id)
  ));
  const name = item => item.name || item.tool_name || '工具';
  const finishedTools = body.filter(item => item.role === 'tool' && (
    item.result || results.has(item.call_id) || ['completed', 'failed'].includes(item.status)
  )).map(name);
  let replies = 0, summaries = 0;
  for (const item of body) {
    if (item.error || typeof item.text !== 'string') continue;
    if (item.role === 'thinking') summaries += SdkUI.characterCount(item.text);
    if (['assistant', 'assistant·subagent'].includes(item.role) && item.phase !== 'commentary')
      replies += SdkUI.characterCount(item.text);
  }
  const tools = runningTools.map(name);
  const reply = ['assistant', 'assistant·subagent'].includes(tail.role) && tail.phase !== 'final' && replies;
  const label = tools.length ? '执行工具' : tail.role === 'thinking' ? '思考中' : reply ? '生成回复' : '处理中';
  const lastRecord = tail.role === 'tool' || tail.role === 'tool_result' ? name(tail)
    : tail.role === 'thinking' ? '思考记录' : '回复';
  const start = messages[input] || body[0];
  return {label, tools, finishedTools, replies, summaries, summaryName: '思考记录',
    started: Date.parse(start.ts || start.timestamp || start.received_at),
    scope: input >= 0 ? '从已载入的输入起' : wholeTask ? '从子任务首条可见记录起' : '当前记录',
    note: reason, lastRecord};
}

function paintAgentHistoryStatus(notice, uid, agent, item, reason) {
  clearTimeout(notice._agentStatusTimer);
  const entry = cache.get(viewKey(uid, agent));
  const source = sessionSourceOf(uid);
  const sdk = agentSdkActive(uid, agent);
  const outcome = entry?.meta?.subagent_status;
  const terminal = ['completed', 'failed', 'interrupted', 'cancelled', 'canceled'].includes(outcome);
  const running = !terminal && (agentRunning(uid, item) || sdk && !!item?.active);
  const history = source === 'agy' ? null : agentHistoryProgress(entry, reason, source === 'kiro');
  const progress = running && outcome !== 'pending'
    ? source === 'agy' ? agyAgentStepProgress(entry, reason) : history : null;
  const recordedTimers = source === 'agy' ? entry?.meta?.background_timers || [] : [];
  const commands = source === 'agy' ? entry?.meta?.background_commands || entry?.meta?.background_logs || [] : [];
  const timers = running ? NativeSdkControls.pendingTimers(recordedTimers) : [];
  const background = running && (timers.length ? '后台等待' : commands.length ? '后台运行'
    : recordedTimers.length ? '等待回执' : '');
  const failure = entry?.msgs?.findLast(message => message.subtask_outcome && message.event_status === 'failed');
  const activity = entry?.activity;
  const failed = outcome ? outcome === 'failed' : !!failure || activity?.state === 'failed';
  const interrupted = outcome ? ['interrupted', 'cancelled', 'canceled'].includes(outcome) : activity?.state === 'aborted';
  const label = progress?.label || (running ? outcome === 'pending' ? '等待执行' : background ? '前台待确认' : '处理中'
    : sdk ? 'SDK 已运行' : failed ? '执行失败' : interrupted ? '已中断'
    : outcome === 'completed' ? '已完成' : item && source !== 'codebuddy' ? '未运行' : '只读子会话');
  const lines = [label];
  if (label === '前台待确认') lines.push('已看到后台任务，尚无前台执行状态。');
  if (failed && !running) lines.push(failure?.text || activity?.error || '原生子代理已返回失败。');
  if (interrupted && !running && activity?.reason) lines.push(activity.reason);
  if (!progress && history) {
    lines.push(`最近记录 · ${history.lastRecord}`);
    if (history.summaries) lines.push(`可见思考记录 ${history.summaries.toLocaleString('zh-CN')} 字符`);
    if (history.replies) lines.push(`可见回复 ${history.replies.toLocaleString('zh-CN')} 字符`);
  }
  if (reason) lines.push(reason);
  const text = lines.join('\n');
  notice.querySelector('[role=status]').textContent = label;
  notice.dataset.state = label === '前台待确认' ? 'neutral' : label === '等待执行' ? 'waiting'
    : running ? 'working' : interrupted ? 'warning' : 'idle';
  notice.classList.toggle('blocked', label === '执行失败');
  notice.hidden = false;
  const menu = notice.parentElement.querySelector('.sdk-status-menu:not(.sdk-background-status-menu)');
  if (!progress && menu.textContent !== text) menu.textContent = text;
  if (progress) SdkUI.methods.paintProgressDetail(notice, menu, progress);
  else {
    notice.title = text;
    const metric = notice.querySelector('.sdk-turn-metric');
    metric.hidden = true;
    metric.textContent = '';
  }
  ConversationUI.updateStatusDisclosure(notice, menu);
  const backgroundText = background === '等待回执'
    ? '定时已到，尚未收到触发或结束回执，无法确认任务仍在运行。'
    : [label === '前台待确认' ? '已看到后台任务。' : '', reason].filter(Boolean).join('\n');
  SdkUI.paintBackgroundStatus(notice, background, backgroundText || '此子会话有后台任务。');
  if (SdkView.active?.notice === notice) SdkView.active.layoutToolbar();
  const delay = Number.isFinite(progress?.started) ? 1000 : timers[0]?.due - Date.now();
  if (Number.isFinite(delay)) notice._agentStatusTimer = setTimeout(() => {
    if (notice.isConnected && notice.getClientRects().length && S.sel === uid && S.agent === agent)
      paintAgentHistoryStatus(notice, uid, agent, item, reason);
  }, Math.min(Math.max(1, delay), 0x7fffffff));
}

const NativeSdkView = {
  ...SdkUI.methods,
  sources: NATIVE_SDK_SOURCES,
  create(source) {
    const spec = NATIVE_SDK_SOURCES[source] || {
      source,
      title: (typeof SOURCES !== 'undefined' && SOURCES[source]?.name) || source,
      emptyTitle: `新建 ${(typeof SOURCES !== 'undefined' && SOURCES[source]?.name) || source} 会话`,
      busyCode: source === 'kiro' ? 'kiro_sdk_session_busy' : 'native_sdk_session_busy',
    };
    const cli = typeof SESSIONDOCK_CLIS !== 'undefined' ? SESSIONDOCK_CLIS[source] : null;
    return cli ? Object.assign(cli, spec) : spec;
  },
  uid: '', agent: null, pane: null, generation: 0, connected: false,
  available(uid, agent) {
    const source = String(uid || '').split(':')[0];
    return !(agent && ['claude', 'kiro', 'codebuddy'].includes(source))
      && (HUB_MODE ? hubSdkViewAvailable(source, nodeOf(uid)) : nativeSdkAvailable(source));
  },
  layoutToolbar() { NativeSdkControls.layout(this); },

  open(uid, pane, agent = null, {historyReady = null, readOnly = false, observing = false} = {}) {
    this.close();
    this.uid = uid; this.agent = agent; this.pane = pane;
    this.historyReady = historyReady;
    this.readOnly = readOnly;
    this.pendingAtOpen = !agent && !!this.pending(uid);
    this.items = []; this.requests = new Map(); this.nodes = new Map();
    this.liveTurns = new Map(); this.itemCache = new WeakMap();
    this.renderedItemIds = null; this.renderedTailComplete = null; this.renderedCompactTurns = null; this.historyMessageTimeRefreshed = null;
    this.liveIndexByRawIndex = null; this.rawItemsLength = 0;
    this.lastSnapshotAt = 0; this.clearPendingSnapshot();
    this.nativeAgents = null; this.loadingUsage = false; this.raw = {}; this.usageData = {}; this.usageError = null;
    this.models = []; this.capabilities = {}; this.running = false; this.seq = -1;
    this.stopRequest = null;
    this.historyActionReason = '';
    this.historyRevertReason = '';
    this.initialLastTurn = undefined;
    this.historyRenderedData = null; this.historyCut = null; this.historyTailComplete = null;
    this.historyNotices = null;
    this.agyHistoryTools = []; this.historyRenderedTools = [];
    this.agyReplayTailComplete = null;
    this.agyAnswer = null;
    this.nativeModel = this.nativeEffort = null;
    this.usageHistoryModel = undefined;
    const generation = ++this.generation;
    const source = String(uid).split(':')[0];
    const name = SOURCES[source]?.name || NATIVE_SDK_SOURCES[source]?.title || 'Agent';
    pane.classList.add('native-sdk-pane');
    SdkUI.mount(this, {name, readOnly, historyReady,
      settings: (view, values) => NativeSdkControls.settings(view, values)});
    if (agent && readOnly) this.setFeedback('当前子会话只读，请切回主会话发送。');
    NativeSdkControls.mount(this);
    this.mountToolbar(generation);
    CodexSdkCompose.mount(this);
    void this.refreshHistory(generation);
    if (!this.observeExternal()) void this.start(generation, false,
      source === 'agy' && observing);
  },

  observeExternal() {
    if (!this.pane) return false;
    const external = S.liveExternalSdk.has(this.uid);
    if (external) {
      this.externalObserved = true;
      this.readOnly = true;
      this.input.disabled = true;
      this.input.onclick = null;
      this.input.placeholder = '外部会话仅可查看，请在原程序中发送消息';
      this.pane.querySelector('#sdk-send').disabled = true;
      CodexSdkCompose.paint(this);
      this.setNotice('外部只读：ACP 会话由原程序控制，历史自动更新。', 'neutral');
    } else if (this.externalObserved) {
      this.externalObserved = false;
      this.input.placeholder = '通过 Kiro SDK 发送';
      CodexSdkCompose.paint(this);
      this.setNotice('未运行', 'idle');
    }
    return external;
  },

  close() {
    this.sdkCursor = null;
    this.wireSnapshot = null;
    this.externalObserved = false;
    this.setConnected(false);
    CodexSdkCompose.close(this);
    if (this.input) PathCompletion.close(this.input);
    NativeSdkControls.close(this);
    SdkUI.closeToolbar(this);
    this.generation++;
    this.es?.close(); this.es = null;
    this.openRead?.abort(); this.openRead = null;
    this.clearPendingSnapshot();
    this.cancelSnapshotBuild();
    clearTimeout(this.reconnectTimer); clearTimeout(this.historyTimer);
    clearTimeout(this.streamWatchdog);
    this.clearInputReceipt();
    disposeMessageObservers(this.box);
    this.uid = ''; this.agent = null;
    this.pane = this.box = this.history = this.live = this.notice = this.input = null;
    this.historyReady = this.historyData = this.historyEntry = null;
    this.renderedItemIds = null; this.renderedTailComplete = null; this.renderedCompactTurns = null; this.historyMessageTimeRefreshed = null;
    this.liveIndexByRawIndex = null; this.rawItemsLength = 0;
    this.historyFailed = this.openFailed = false;
  },

  cancelSnapshotBuild() {
    clearTimeout(this.snapshotBuild?.timer);
    this.snapshotBuild = null;
  },

  clearPendingSnapshot() {
    clearTimeout(this.snapshotTimer);
    this.snapshotTimer = 0;
    this.pendingSnapshot = null;
  },

  flushPendingSnapshot() {
    if (!this.pendingSnapshot) {
      clearTimeout(this.snapshotTimer);
      this.snapshotTimer = 0;
      return;
    }
    clearTimeout(this.snapshotTimer);
    this.snapshotTimer = 0;
    const pending = this.pendingSnapshot;
    this.pendingSnapshot = null;
    if (!this.current(pending.generation)) return;
    this.seq = pending.seq ?? this.seq;
    const base = pending.raw || this.snapshotBuild?.latest || this.snapshotBuild?.raw || this.raw;
    measureBrowserWork('native.snapshot', () => {
      if (!pending.raw && pending.itemChanges && this.applySnapshotItemChanges(pending.itemChanges)) return;
      if (!pending.itemChanges) { this.applySnapshot(base || {}); return; }
      const items = base.items.slice();
      for (const [index, item] of pending.itemChanges) items[index] = item;
      this.applySnapshot({...base, items});
    }, {source: this.uid.split(':')[0], items: base?.items?.length || 0});
    // Time the gap from the end of the paint. An expensive paint must still
    // yield, even if an entire frame elapsed before the next SSE event.
    this.lastSnapshotAt = performance.now();
  },

  async start(generation, reconnecting = false, observing = false) {
    if (this.readOnly || !this.current(generation) || this.openRead || this.es) return;
    const read = new AbortController(); this.openRead = read;
    this.setNotice('载入中', 'connecting');
    try {
      // Runtime ownership was already confirmed. Re-entering that
      // Agy view only subscribes; explicit Start still performs /open checks.
      const data = observing && this.uid.startsWith('agy:') ? {}
        : await this.request('api/native-sdk/open', {uid:this.uid}, read.signal);
      if (!this.current(generation)) return;
      if (String(this.uid).startsWith('kiro:') && typeof findTermForSession === 'function'
          && findTermForSession(this.uid) && !S.liveSdk.has(this.uid) && !data?.capabilities && !data?.raw?.capabilities) {
        const busyError = new Error('CLI 终端会话正在运行，请先停止 CLI 终端会话后再启动 SDK 模式。');
        busyError.code = 'kiro_sdk_session_busy';
        throw busyError;
      }
      this.capabilities = data.capabilities || data.raw?.capabilities || {};
      this.openFailed = false;
      if (this.historyData) this.paintHistory();
      NativeSdkControls.paint(this);
      void this.loadModels(generation);
      if (this.capabilities.agents) void this.request('api/native-sdk/agents',{uid:this.uid}).then(response => {if(this.current(generation)){this.nativeAgents=response.agents || response.raw?.agents || response.raw?.data || response.raw;NativeSdkControls.paintSettings(this);}}).catch(()=>{});
      void NativeSdkControls.loadUsage(this, /^(agy|kiro|droid):/.test(this.uid) ? 'auto' : true);
      this.connectEvents(generation);
    } catch (error) {
      if (this.current(generation)) {
        this.openFailed = true;
        const kiroBusy = error.code === 'kiro_sdk_session_busy'
          || (String(this.uid).startsWith('kiro:')
            && (error.code === 'native_sdk_session_busy'
              || (typeof findTermForSession === 'function' && !!findTermForSession(this.uid))));
        if (kiroBusy) {
          this.readOnly = true;
          this.syncComposer?.();
          this.setNotice(error.message || 'CLI 终端会话正在运行，请先停止 CLI 终端会话后再启动 SDK 模式。', 'blocked');
        } else {
          this.setNotice(`无法打开 SDK 模式：${error.message}`, 'blocked');
          if (reconnecting || error.code === 'native_sdk_session_busy') this.reconnect();
        }
        this.paintHistory();
      }
    } finally { if (this.openRead === read) this.openRead = null; }
  },

  connectEvents(generation) {
    if (this.es || this.readOnly) return;
    const query = new URLSearchParams({uid:this.uid,agent:this.agent || ''});
    query.set('snapshot_delta', '1');
    query.set('resume', '1');
    if (this.sdkCursor) query.set('cursor', this.sdkCursor);
    identifySdkStream(query, this.uid);
    const es = new EventSource(appUrl(`api/native-sdk/events?${query}`));
    let {raw: snapshotRaw, version: snapshotVersion} = this.wireSnapshot || {};
    this.es = es;
    es.addEventListener('resumed', () => {
      if (!this.current(generation) || this.es !== es) return;
      this.setConnected(true);
      this.paintStatus();
    });
    const activity = () => {
      if (!this.current(generation) || this.es !== es) return;
      clearTimeout(this.streamWatchdog);
      this.streamWatchdog = setTimeout(() => {
        browserAuditEvent('sdk.stream.reconnect', {reason:'heartbeat_timeout'}, {uid:this.uid});
        this.reconnect(true);
      }, NATIVE_SDK_STREAM_STALL_MS);
    };
    activity();
    es.addEventListener('heartbeat', activity);
    es.addEventListener('sdk', event => {
      if (!this.current(generation) || this.es !== es) return;
      let packet;
      try { packet = JSON.parse(event.data); } catch { return; }
      activity();
      if (packet.method === 'bridge/stopped') {
        this.flushPendingSnapshot();
        SdkView.stopped(this.uid, this.agent);
        return;
      }
      if (packet.method === 'bridge/reset') { this.sdkCursor = null; this.reconnect(true); return; }
      if (packet.type === 'input_queue') {
        this.sdkCursor = event.lastEventId || null;
        this.observeInputReceipt(packet.raw);
        this.flushPendingSnapshot();
        const stick = this.nearBottom();
        this.raw.input_queue = packet.raw?.input_queue || [];
        if (this.snapshotBuild) {
          this.snapshotBuild.raw.input_queue = this.raw.input_queue;
          if (this.snapshotBuild.latest) this.snapshotBuild.latest.input_queue = this.raw.input_queue;
        }
        NativeSdkControls.paintQueue(this);
        this.paintStatus();
        if (stick) this.scrollBottom();
        return;
      }
      if (packet.type === 'snapshot_delta') {
        try {
          if (snapshotRaw === undefined || packet.snapshot_base !== snapshotVersion) throw Error('SDK delta version');
          packet.itemChanges = nativeSdkItemDelta(snapshotRaw, packet.raw);
          if (!packet.itemChanges) snapshotRaw = nativeSdkSnapshotDelta(snapshotRaw, packet.raw);
          snapshotVersion = packet.snapshot_version;
          packet.raw = packet.itemChanges ? null : nativeSdkIsolateRaw(snapshotRaw);
          packet.type = 'snapshot';
        } catch {
          this.sdkCursor = null;
          this.reconnect(true);
          return;
        }
      } else if (packet.type === 'snapshot') {
        // Old nodes ignore the opt-in query and keep sending full snapshots.
        snapshotRaw = packet.snapshot_version === undefined ? undefined : packet.raw;
        snapshotVersion = packet.snapshot_version;
        if (snapshotRaw !== undefined) packet.raw = nativeSdkIsolateRaw(snapshotRaw);
      }
      if (packet.type === 'snapshot' || packet.method === 'snapshot') {
        this.wireSnapshot = {raw:snapshotRaw, version:snapshotVersion};
        this.sdkCursor = event.lastEventId || null;
        const nextRaw = packet.raw || null;
        if (packet.itemChanges) {
          if (this.pendingInputReceipt) this.observeInputReceipt(snapshotRaw);
          const pending = this.pendingSnapshot ||= {generation, raw: null, itemChanges: new Map()};
          pending.itemChanges ||= new Map();
          for (const [index, item] of packet.itemChanges) pending.itemChanges.set(index, item);
          pending.seq = packet.seq;
        } else {
          this.observeInputReceipt(nextRaw);
          this.pendingSnapshot = {generation, seq: packet.seq, raw: nextRaw || {}};
        }
        const now = performance.now();
        if (!(nextRaw || snapshotRaw)?.running || (!this.snapshotTimer && now - (this.lastSnapshotAt || 0) >= 16)) {
          this.flushPendingSnapshot();
        } else if (!this.snapshotTimer) {
          const delay = Math.max(1, Math.ceil(16 - (now - (this.lastSnapshotAt || 0))));
          this.snapshotTimer = setTimeout(() => this.flushPendingSnapshot(), delay);
        }
      }
    });
    es.onerror = () => {
      if (!this.current(generation) || this.es !== es) return;
      if (this.snapshotBuild) {
        this.sdkCursor = null;
        this.clearPendingSnapshot();
      }
      this.cancelSnapshotBuild();
      this.reconnecting ||= this.connected;
      this.setConnected(false); this.setNotice(this.reconnecting ? '重连中' : '载入中', 'connecting');
      if (this.sdkCursor || query.has('cursor') || es.readyState === EventSource.CLOSED) this.reconnect(true);
    };
  },

  retryOpen() { if (this.openFailed) { this.clearPendingSnapshot(); this.es?.close(); this.es = null; void this.start(this.generation); } },
  reconnect(observe = false) {
    this.flushPendingSnapshot();
    if (this.snapshotBuild) this.sdkCursor = null;
    this.clearPendingSnapshot();
    this.cancelSnapshotBuild();
    clearTimeout(this.streamWatchdog);
    this.clearInputReceipt();
    this.es?.close(); this.es = null; this.seq = -1;
    clearTimeout(this.reconnectTimer);
    const generation = this.generation;
    if (observe) {
      this.reconnecting ||= this.connected;
      this.setConnected(false);
      this.setNotice(this.reconnecting ? '重连中' : '载入中', 'connecting');
    }
    this.reconnectTimer = setTimeout(() => {
      if (!this.current(generation)) return;
      if (observe) this.connectEvents(generation);
      else void this.start(generation, true);
    }, 1000);
  },

  clearInputReceipt() {
    clearTimeout(this.inputReceiptTimer);
    this.pendingInputReceipt = null;
  },

  observeInputReceipt(raw) {
    const requestId = this.pendingInputReceipt;
    if (requestId && (raw?.input_queue?.some(row => row.request_id === requestId && row.state !== 'preparing')
        || raw?.items?.some(item => item.role === 'user' && item.request_id === requestId))) this.clearInputReceipt();
  },

  followInputReceipt(receipt, requestId) {
    if (this.pendingInputReceipt !== requestId) return;
    if (receipt.state !== 'queued' || !receipt.queue_id) { this.clearInputReceipt(); return; }
    // The HTTP receipt confirms durable admission. Recover a missing queue
    // or live message from a fresh subscription without replaying the input.
    this.inputReceiptTimer = setTimeout(() => {
      browserAuditEvent('sdk.stream.reconnect', {reason:'missing_input'}, {uid:this.uid,requestId});
      this.reconnect(true);
    }, 1000);
  },

  async loadModels(generation) {
    if (this.capabilities.models === false) return;
    try {
      const response = await this.request('api/native-sdk/models', {uid:this.uid});
      if (!this.current(generation)) return;
      this.models = nativeSdkModelCatalog(response.raw || response, '').models;
      this.paintPickers();
      if (this.raw?.pending_launch) this.paintStatus();
    } catch { /* A failed catalog does not prevent sending with native settings. */ }
  },

  modelChoices() {
    return this.uid.startsWith('agy:') ? agyModelCatalog({models:this.models.map(row => ({
      ...row, name:row.displayName || row.name || row.id,
    }))}).models : this.models;
  },

  paintPickers() {
    if (!this.pane) return;
    const agy = this.uid.startsWith('agy:');
    const models = this.modelChoices();
    const model = this.pane.querySelector('#sdk-model');
    model.replaceChildren();
    for (const row of models) {
      const id = typeof row === 'string' ? row : row.id || row.model || row.modelId;
      if (id && ![...model.options].some(option=>option.value===id)) model.add(new Option((agy ? row.name : row.displayName || row.name) || id, id));
    }
    const modelName=sdkSettingValue(this,'model',this.nativeModel || '');
    // Agy's native settings notices name the model rather than its catalog ID.
    const namedModel=this.uid.startsWith('agy:') ? this.models.find(row=>(row.displayName || row.name)===modelName) : null;
    const modelId=namedModel?.id || modelName;
    const selected = models.find(row => row.id === modelId || agy && row.variants && Object.values(row.variants).includes(modelId));
    const variants = agy ? selected?.variants : null;
    ConversationUI.selectValue(model,selected?.id || modelId,'选择模型');
    if (this.raw?.model_observed && modelName === this.nativeModel && model.selectedOptions[0]) {
      model.selectedOptions[0].textContent += '（上次使用）';
    }
    model.title = model.selectedOptions[0]?.textContent || '模型';
    model.closest('label').hidden = !this.models.length && !modelName;
    const kiroEffortUnavailable = this.uid.startsWith('kiro:') &&
      (this.raw?.capabilities?.effort !== true || selected?.hasEffort === false);
    const efforts = kiroEffortUnavailable ? [] : selected?.supportedReasoningEfforts || selected?.efforts || [];
    const effort = this.pane.querySelector('#sdk-effort');
    const effortLabel = id => agy ? agyEffortLabel(id, UsageUI.effort(id)) : UsageUI.effort(id);
    effort.replaceChildren();
    for (const row of efforts) { const id = typeof row === 'string' ? row : row.reasoningEffort || row.id; if (id != null && ![...effort.options].some(option=>option.value===id)) effort.add(new Option(id ? effortLabel(id) : 'CLI 默认', id)); }
    // A native config may remove this control while accepting a settings
    // request. Observe that normalization so its receipt can release the draft.
    if (kiroEffortUnavailable && this.raw?.capabilities?.effort === false) {
      const pending = this.settingChoices.get('effort');
      if (pending) pending.observed = true;
    }
    let chosen=sdkSettingValue(this,'effort',kiroEffortUnavailable ? '' : this.nativeEffort || '');
    if (kiroEffortUnavailable) chosen='';
    if (variants) chosen = Object.entries(variants).find(([,id])=>id===modelId)?.[0] || '';
    if(chosen && ![...effort.options].some(option=>option.value===chosen)){
      if(modelName!==this.nativeModel && !this.settingChoices.has('effort'))chosen='';
      else effort.add(new Option(effortLabel(chosen),chosen));
    }
    if (variants && Object.hasOwn(variants, '')) effort.value = chosen;
    else ConversationUI.selectValue(effort,chosen,'选择强度');
    effort.title = `推理强度：${effort.selectedOptions[0]?.textContent || '未返回'}`;
    effort.closest('label').hidden = !efforts.length && !chosen;
    NativeSdkControls.paintUsage(this);
  },

  modelSettings(values) {
    if (!this.uid.startsWith('agy:') || !('model' in values || 'effort' in values)) return values;
    const models = this.modelChoices();
    const current = this.models.find(row => (row.displayName || row.name) === this.nativeModel)?.id || this.nativeModel;
    const id = values.model ?? current;
    const selected = models.find(row => row.id === id || row.variants && Object.values(row.variants).includes(id));
    if (!selected?.variants) return values;
    const variant = Object.entries(selected.variants).find(([,native])=>native===id)?.[0];
    const previous = Object.entries(selected.variants).find(([,native])=>native===current)?.[0];
    const level = values.effort ?? variant ?? previous ?? (selected.efforts.includes('high') ? 'high' : selected.efforts[0]);
    if (!Object.hasOwn(selected.variants, level)) throw new Error('该模型不提供此强度');
    // The native ID already encodes effort. Clear any previous independent flag.
    return {...values, model:selected.variants[level], effort:''};
  },

  snapshotItems(raw, join, historyTools) {
    const rawItems = Array.isArray(raw.items) ? raw.items : [];
    if (this.uid.startsWith('kiro:'))
      return rawItems.filter(item => !(item?.role === 'system' && (item.kind === 'compact' || item.type === 'compact')));
    if (!this.uid.startsWith('agy:')) return rawItems;
    const live = rawItems.filter(item => {
      if (item?.role === 'system' && item.native_type === 'checkpoint') return false;
      if (join?.notices.has(item)) return false;
      if (item.role === 'tool' && join?.calls.get(item.call_id) === item) return false;
      const step = nativeSdkAgyStep(item);
      return !join || step === null || step > join.step;
    });
    // A rolling transcript boundary can bisect one consecutive run of tools.
    // Plan that run together before handing the remaining items to the live
    // renderer. On catch-up the original step filter still prefers the record.
    if (join && join.cut > (this.historyData.partial?.head || 0)
        && isGroupableTool(this.historyData.messages[join.cut - 1])
        && ![...join.notices.values()].some(notice => notice.at === join.cut)) {
      for (const item of live) {
        if (!isGroupableTool(item) || nativeSdkAgyStep(item) === null) break;
        historyTools.push(item);
      }
    }
    return historyTools.length ? live.slice(historyTools.length) : live;
  },

  mapSnapshotItem(rawItem, source) {
    if (!rawItem || typeof rawItem !== 'object') return SdkUI.messageTime(this, nativeSdkMessage(rawItem, source));
    this.itemCache ||= new WeakMap();
    let entry = this.itemCache.get(rawItem);
    if (!entry || entry.source !== source) {
      entry = {source, base: nativeSdkMessage(rawItem, source)};
      this.itemCache.set(rawItem, entry);
    }
    if (!entry.mapped || entry.history !== this.historyData || entry.uid !== this.uid || entry.agent !== this.agent) {
      entry.mapped = SdkUI.messageTime(this, entry.base);
      entry.history = this.historyData; entry.uid = this.uid; entry.agent = this.agent;
    }
    return entry.mapped;
  },

  turnTailComplete(raw = this.raw) {
    return !raw?.running && !raw?.requests?.length;
  },

  snapshotPresentation(raw) {
    const source = this.uid.split(':')[0], history = this.historyData;
    const join = nativeSdkAgyHistoryJoin(this, raw);
    const historyTools = [];
    const rawItems = this.snapshotItems(raw, join, historyTools);
    const messages = rawItems.map(item => this.mapSnapshotItem(item, source));
    const tailComplete = this.turnTailComplete(raw);
    const options = {tailComplete, openTail: !tailComplete};
    const hidden = new Set(), presentation = raw.presentation;
    let plan = null, choices = null;
    // A history join can cut a server turn. Only defer nodes when the exact
    // displayed slice can use the server plan; the legacy fallback stays eager.
    if (presentation?.version === 1 && Array.isArray(presentation.ids)) {
      const byId = new Map(messages.map(item => [String(item.id), item]));
      rememberPresentation(presentation.ids.map(id => byId.get(String(id))), presentation);
      plan = backendPlan(messages, options);
      if (plan && S.compactTurns && !S.term) {
        choices = SdkUI.processChoiceKeys(this, plan);
        for (const [turn, keys] of choices) {
          const previous = this.liveTurns.get(SdkUI.liveTurnKey(turn));
          const open = SdkUI.processChoice(this, keys) ?? (previous
            && (previous._sdkMaterialized || !previous.classList.contains('folded')));
          if (open) continue;
          for (const item of turn.items)
            if (['assistant', 'thinking', 'tool', 'tool_result'].includes(item.role)) hidden.add(String(item.id));
        }
      }
    }
    return {history, join, rawItems, messages, historyTools, tailComplete, hidden,
      turns: () => {
        plan ??= planTurnsLocal(messages.map(message => {
          if (message.turn_id) return message;
          this.turnIdItems ||= new WeakMap();
          let wrapped = this.turnIdItems.get(message);
          if (!wrapped) {
            wrapped = {...message, turn_id: String(message.id)};
            this.turnIdItems.set(message, wrapped);
          }
          return wrapped;
        }), options);
        choices ??= SdkUI.processChoiceKeys(this, plan);
        return {plan, choices};
      },
      compactTurns: S.compactTurns, term: S.term};
  },

  applySnapshot(raw) {
    // Full snapshots supersede each other, but finish an in-flight build before
    // applying its successor. Restarting on every delta would starve rendering.
    if (this.snapshotBuild) {
      if (raw !== this.raw) this.snapshotBuild.latest = raw;
      return;
    }
    const display = this.snapshotPresentation(raw);
    const source = this.uid.split(':')[0];
    const missing = display.rawItems.filter((item, index) => !display.hidden.has(String(item?.id))
      && !this.nodes.has(String(item?.id))
      && !(source === 'droid' && isGroupableTool(display.messages[index])));
    if (missing.length < 80) { this.applySnapshotNow(raw, null, display); return; }
    const job = {generation: this.generation, raw, latest: null, nodes: new Map(), index: 0, timer: 0};
    this.snapshotBuild = job;
    const prepare = () => {
      if (this.snapshotBuild !== job || !this.current(job.generation)) return;
      measureBrowserWork('native.prepare', () => {
        const start = performance.now();
        do {
          const rawItem = missing[job.index++];
          const item = this.mapSnapshotItem(rawItem, source);
          job.nodes.set(rawItem, {node: msgNode(item), ts: item.ts});
        } while (job.index < missing.length && performance.now() - start < 8);
      }, {source});
      if (job.index < missing.length) { job.timer = setTimeout(prepare, 0); return; }
      this.snapshotBuild = null;
      measureBrowserWork('native.commit', () => this.applySnapshotNow(job.raw, job.nodes, display), {source});
      this.lastSnapshotAt = performance.now();
      if (job.latest) {
        if (this.pendingSnapshot) this.pendingSnapshot.raw ||= job.latest;
        else {
          this.pendingSnapshot = {generation:job.generation, raw:job.latest};
          this.snapshotTimer = setTimeout(() => this.flushPendingSnapshot(), 16);
        }
      }
    };
    job.timer = setTimeout(prepare, 0);
  },

  applySnapshotItemChanges(changes) {
    const source = this.uid.split(':')[0];
    if (this.snapshotBuild || !this.connected || !this.running
        || this.renderedCompactTurns !== S.compactTurns || this.historyRenderedData !== this.historyData
        || !this.liveIndexByRawIndex || this.rawItemsLength !== this.raw.items?.length) return false;
    const updates = [];
    for (const [index, raw] of changes) {
      const liveIndex = this.liveIndexByRawIndex.get(index);
      if (liveIndex === undefined) return false;
      const previous = this.items[liveIndex], id = String(raw?.id);
      const node = this.nodes.get(id);
      if (String(previous?.id) !== id || !node?._updateMessage || !this.live.contains(node)
          || !['assistant', 'thinking'].includes(previous.role)
          || node._sdkRawItem !== this.raw.items[index]
          || (source === 'agy' && nativeSdkAgyStep(raw) !== nativeSdkAgyStep(node._sdkRawItem))) return false;
      const item = this.mapSnapshotItem(raw, source);
      if (node._sdkTurnMeta !== nativeSdkTurnMeta(item)) return false;
      updates.push({index, liveIndex, raw, item, node});
    }
    const stick = this.nearBottom();
    let searchMarked = false;
    for (const {index, liveIndex, raw, item, node} of updates) {
      this.raw.items[index] = raw;
      this.items[liveIndex] = item;
      node._updateMessage(item);
      node._sdkMessage = item;
      node._sdkRawItem = raw;
      node._sdkItemTs = item.ts;
      node._sdkItemShape = null;
      if (S.term) { markMatches(node); searchMarked = true; }
    }
    if (searchMarked) updateMatchNav();
    if (this.notice?.dataset.turnProgress && !this.stopRequest && !this.requests.size
        && !this.raw?.retry && !this.raw?.cancel_requested && !this.raw?.cancel_pending
        && !this.raw?.cancel_error && !this.raw?.error) {
      const progress = nativeSdkTurnProgress(this.raw, source);
      if (progress) this.setTurnProgress(progress);
      else this.paintStatus();
    } else {
      this.paintStatus();
    }
    if (stick) this.scrollBottom();
    return true;
  },

  applySnapshotNow(raw, prepared, display) {
    if (display.history !== this.historyData || display.compactTurns !== S.compactTurns
        || display.term !== S.term) display = this.snapshotPresentation(raw);
    const stick = this.nearBottom();
    const completed = this.running && !raw.running;
    const observedModelChanged = this.raw?.model_observed !== raw.model_observed;
    const effortCapabilityChanged = this.uid.startsWith('kiro:') && this.raw?.capabilities?.effort !== raw.capabilities?.effort;
    const kiroConfigChanged = this.uid.startsWith('kiro:') && JSON.stringify(this.raw?.configOptions) !== JSON.stringify(raw.configOptions);
    if (this.uid.startsWith('droid:')) {
      const before = Object.keys(this.raw?.activity || {}).filter(key => key.startsWith('child:')).join('|');
      const after = Object.keys(raw.activity || {}).filter(key => key.startsWith('child:')).join('|');
      if (after && before !== after) void loadSessions(true, true);
    }
    const oldRequest = this.raw?.progress?.request_id;
    const newRequest = raw.progress?.request_id;
    if (this.uid.startsWith('agy:') ? this.stopRequest !== 'requesting'
      : (!raw.running && !raw.retry?.delay_seconds) || (oldRequest && newRequest && oldRequest !== newRequest))
      this.stopRequest = null;
    this.raw = raw;
    if (this.initialLastTurn === undefined) this.initialLastTurn = raw.last_turn?.id || null;
    this.updateBackgroundTasks(raw);
    this.running = !!raw.running;
    const model = typeof raw.model === 'string' ? raw.model : raw.model?.providerID && raw.model?.id
      ? `${raw.model.providerID}/${raw.model.id}` : raw.model?.id || raw.model?.modelID || null;
    const effort = raw.effort || null;
    if (model !== this.nativeModel || effort !== this.nativeEffort || observedModelChanged || effortCapabilityChanged) {
      this.nativeModel = model; this.nativeEffort = effort; this.paintPickers();
    }
    // A snapshot confirms the SDK is open; turn errors (including cancel)
    // describe its last operation, not a failure to open the instance.
    this.openFailed = false;
    this.capabilities = {...this.capabilities, ...raw.capabilities};
    if (kiroConfigChanged) void this.loadModels(this.generation);
    const source = String(this.uid).split(':')[0];
    const {rawItems: filteredRaw, messages: mappedItems, historyTools, tailComplete, hidden} = display;
    this.agyHistoryTools = historyTools.map(item => this.mapSnapshotItem(item, source));
    this.items = mappedItems;
    const rawItems = Array.isArray(raw.items) ? raw.items : [];
    const liveIndexByRawIndex = new Map();
    let liveIdx = 0;
    for (let rawIdx = 0; rawIdx < rawItems.length && liveIdx < filteredRaw.length; rawIdx++) {
      if (rawItems[rawIdx] === filteredRaw[liveIdx]) liveIndexByRawIndex.set(rawIdx, liveIdx++);
    }
    this.rawItemsLength = rawItems.length;
    this.liveIndexByRawIndex = liveIdx === filteredRaw.length ? liveIndexByRawIndex : null;
    this.setConnected(true);
    if (source === 'agy') {
      this.agyJoinedHistory = this.historyData;
      // An idle replay can confirm an old receipt without finishing a turn
      // on screen. Keep the already displayed history tail expanded.
      this.agyReplayTailComplete ??= this.historyTailComplete !== false;
      if (completed) this.agyReplayTailComplete = true;
    }
    this.paintHistory(display.join);
    const requests = new Map((raw.requests || []).map(request => [request.key, request]));
    let canPatchInPlace = Array.isArray(this.renderedItemIds)
      && this.renderedItemIds.length === mappedItems.length
      && this.nodes.size === mappedItems.length
      && this.renderedTailComplete === tailComplete
      && this.renderedCompactTurns === S.compactTurns;
    if (canPatchInPlace) {
      for (let i = 0; i < mappedItems.length; i++) {
        const item = mappedItems[i], rawItem = filteredRaw[i], id = String(item.id);
        if (this.renderedItemIds[i] !== id) { canPatchInPlace = false; break; }
        const old = this.nodes.get(id);
        if (!old || !old.isConnected || (old._sdkMaterialize && !hidden.has(id))) {
          canPatchInPlace = false; break;
        }
        if (rawItem && typeof rawItem === 'object' && old._sdkRawItem === rawItem && old._sdkItemTs === item.ts) continue;
        if (!old._updateMessage || old.dataset.role !== item.role
            || old.parentElement !== this.live || old._sdkTurnMeta !== nativeSdkTurnMeta(item)
            || (i === 0 && !item.turn_id && this.liveTurns.size > 0)) {
          canPatchInPlace = false;
          break;
        }
      }
    }
    if (canPatchInPlace) {
      let updatedAny = false;
      for (let i = 0; i < mappedItems.length; i++) {
        const item = mappedItems[i], rawItem = filteredRaw[i];
        const old = this.nodes.get(String(item.id));
        if (rawItem && typeof rawItem === 'object' && old._sdkRawItem === rawItem && old._sdkItemTs === item.ts) continue;
        old._updateMessage(item);
        old._sdkMessage = item;
        old._sdkRawItem = rawItem;
        old._sdkItemTs = item.ts;
        old._sdkItemShape = null;
        if (source === 'agy' && item.role === 'user') NativeSdkControls.decorate(this, old, item);
        markMatches(old);
        updatedAny = true;
      }
      SdkUI.syncAssistantBubbles(this);
      if (updatedAny) updateMatchNav();
    } else {
      const ids = new Set();
      for (let i = 0; i < mappedItems.length; i++) {
        const item = mappedItems[i], rawItem = filteredRaw[i];
        const id = String(item.id); ids.add(id);
        const old = this.nodes.get(id);
        const reusable = old && (!old._sdkMaterialize || hidden.has(id));
        if (reusable && rawItem && typeof rawItem === 'object' && old._sdkRawItem === rawItem && old._sdkItemTs === item.ts) {
          old._sdkMessage = item;
          if (old._sdkToolMessage) old._sdkToolMessage = item;
          continue;
        }
        if (old?._updateMessage && old.dataset.role === item.role) {
          old._updateMessage(item);
          old._sdkMessage = item;
          old._sdkRawItem = rawItem;
          old._sdkItemTs = item.ts;
          old._sdkTurnMeta = nativeSdkTurnMeta(item);
          old._sdkItemShape = null;
          if (source === 'agy' && item.role === 'user') NativeSdkControls.decorate(this, old, item);
          continue;
        }
        // Every snapshot replays the whole item list. Rebuilding an unchanged
        // tool would drop its async syntax colours until the worker repaints,
        // so the live tail flickered between colour and plain text.
        if (reusable && !old._sdkMaterialize) {
          const shape = JSON.stringify(item);
          const oldShape = old._sdkItemShape ??= JSON.stringify(old._sdkToolMessage);
          if (oldShape === shape) {
            old._sdkMessage = item;
            old._sdkToolMessage = item;
            old._sdkRawItem = rawItem;
            old._sdkItemTs = item.ts;
            old._sdkTurnMeta = nativeSdkTurnMeta(item);
            continue;
          }
        }
        const toolState = item.role === 'tool' ? old?._sdkSavedToolState || ConversationUI.toolState(old) : null;
        const ready = prepared?.get(rawItem);
        const create = () => {
          const node = ready && ready.ts === item.ts ? ready.node : msgNode(item);
          node.dataset.sdkItem = id;
          node._sdkMessage = item;
          node._sdkToolMessage = item; node._sdkItemShape = null;
          node._sdkRawItem = rawItem; node._sdkItemTs = item.ts; node._sdkTurnMeta = nativeSdkTurnMeta(item);
          if (item.role === 'tool' && ['pending','in_progress'].includes(item.status)) {
            // Keep partial stdout rendered, but never label a partial rawOutput as
            // completed just because it already contains a default exit_code:0.
            const status = node.querySelector('.tool-status') || el('div','tool-status');
            status.textContent = item.status === 'pending' ? '等待执行…' : '运行中…';
            if (!status.parentElement) node.querySelector('.tool-entry')?.append(status);
          }
          NativeSdkControls.decorate(this,node,item);
          return node;
        };
        const createVisible = () => {
          if (source !== 'droid' || !isGroupableTool(item)) {
            const node = create();
            ConversationUI.restoreToolState(node, toolState);
            return node;
          }
          const stub = el('div', 'msg sdk-tool-placeholder');
          stub.dataset.sdkItem = id;
          stub.dataset.role = item.role;
          stub._sdkMessage = stub._sdkToolMessage = item;
          stub._sdkRawItem = rawItem; stub._sdkItemTs = item.ts;
          stub._sdkSavedToolState = toolState;
          stub._sdkMaterializeTool = () => {
            if (this.nodes.get(id) !== stub) return null;
            const rendered = create();
            rendered._sdkReleaseToolBody = () => {
              if (this.nodes.get(id) !== rendered) return;
              // Preserve disclosures even when a newer tool takes over the live tail.
              stub._sdkSavedToolState = ConversationUI.toolState(rendered);
              rendered.replaceWith(stub);
              this.nodes.set(id, stub);
            };
            ConversationUI.restoreToolState(rendered, stub._sdkSavedToolState);
            stub.replaceWith(rendered);
            this.nodes.set(id, rendered);
            return rendered;
          };
          return stub;
        };
        let node;
        if (hidden.has(id)) {
          node = el('div', 'msg');
          node.dataset.sdkItem = id;
          node.dataset.role = item.role;
          node._sdkRawItem = rawItem; node._sdkItemTs = item.ts;
          node._sdkMessage = item;
          node._sdkMaterialize = () => {
            if (this.nodes.get(id) !== node) return;
            const rendered = createVisible();
            node.replaceWith(rendered);
            this.nodes.set(id, rendered);
          };
        } else node = createVisible();
        if (old) old.replaceWith(node);
        this.nodes.set(id, node);
      }
      for (const [id,node] of this.nodes) if (!ids.has(id)) { node.remove(); this.nodes.delete(id); }
      SdkUI.foldLiveTurns(this, this.items, display.turns());
      SdkUI.syncAssistantBubbles(this);
      this.renderedItemIds = mappedItems.map(item => String(item.id));
      this.renderedTailComplete = tailComplete;
      this.renderedCompactTurns = S.compactTurns;
    }
    for (const [key] of this.requests) if (!requests.has(key)) this.live.querySelector(`[data-sdk-request="${CSS.escape(key)}"]`)?.remove();
    for (const [key,request] of requests) if (!this.requests.has(key)) this.live.append(this.requestCard(request));
    this.requests = requests;
    this.paintStatus();
    NativeSdkControls.paint(this);
    if (completed) { this.scheduleHistory(); void NativeSdkControls.loadUsage(this, false); }
    if (prepared) {
      paintSyntax(this.live); renderFormulae(this.live);
      schedulePreviewTails();
    }
    if (stick) this.scrollBottom();
  },

  paintAgyBackgroundStatus(waiting, stopped) {
    const agents = this.historyData?.taskAgents || [];
    if (!waiting && !stopped && !agents.length) {
      SdkUI.paintBackgroundStatus(this.notice);
      return;
    }
    const raw = this.raw;
    const history = raw.revert_foreground ? '现在可以回退，分支需等待结束回执。' : '收到回执后可操作对话历史。';
    const receipt = stopped ? 'Agy 已停止当前前台任务。'
      : !waiting ? '子代理有后台任务。'
      : raw.foreground_cancelled
      ? `Agy 已停止当前前台任务，仍在等待回合结束回执。子代理和后台任务可以继续运行。${history}`
      : `Agy 前台已空闲，仍在等待回合结束回执。${history}`;
    const endBackground = '如需结束后台任务，请使用标题栏的「停止 SDK 模式」。';
    const text = [receipt, waiting && endBackground, raw.runtime_error].filter(Boolean).join('\n');
    const detail = agents.length ? NativeSdkControls.timerDetails([], text, null, agents, this.uid) : null;
    const label = stopped ? '已停止' : !waiting ? '后台运行' : detail ? '后台等待' : '等待回执';
    SdkUI.paintBackgroundStatus(this.notice, label, text, detail);
  },

  paintStatus() {
    const raw=this.raw || {},pending=(raw.input_queue || []).find(item=>item.operation!=='steer');
    const agy = this.uid.startsWith('agy:');
    if (agy) {
      this.paintAgyQuestion();
      const notice = this.pane.querySelector('[data-agy-next-launch]');
      const label = id => {
        const model = this.models.find(row => row.id === id);
        return model?.displayName || model?.name || id;
      };
      const active = label(raw.pending_launch?.active_model);
      const next = label(raw.model);
      const inPlace = raw.pending_launch?.waits_for_result === false;
      const text = !raw.pending_launch || this.stopped ? '' : active && next && active !== next
        ? inPlace && raw.foreground_idle === true
          ? `当前会话使用 ${active}。下一条消息使用 ${next}。`
          : `当前回合使用 ${active}。下一回合将使用 ${next}。`
        : '新设置将在下一回合生效。';
      notice.hidden = !text;
      const waiting = text && raw.foreground_idle === true && !inPlace;
      const explanation = waiting ? text + ' 后台任务仍在等待回合结束；沿用当前设置可继续发送。' : text;
      const status = notice.querySelector('[role="status"]');
      if (status.textContent !== explanation) status.textContent = explanation;
      const restore = notice.querySelector('[data-agy-restore-settings]');
      restore.hidden = !waiting || this.capabilities.restore_active_settings !== true;
      restore.disabled = !this.connected || !!restore._pending || !!this.settingChoices.size;
      restore.title = '取消待生效的设置切换，排队消息继续使用当前模型、强度和模式；保留后台任务和草稿';
      restore.onclick = async () => {
        if (restore.disabled) return;
        const generation = this.generation;
        this.setFeedback('');
        restore._pending = restore.disabled = true;
        try {
          await this.request('api/native-sdk/settings', {uid: this.uid,
            restore_active_settings: true, request_id: crypto.randomUUID()});
        } catch (error) {
          if (this.current(generation)) this.setFeedback(`设置失败：${error.message}`, true);
        } finally {
          restore._pending = false;
          if (this.current(generation)) this.paintStatus();
        }
      };
    }
    const readyLabel = this.uid.startsWith('droid:') && raw.background_commands?.length ? '前台就绪' : '就绪';
    const stop = this.pane.querySelector('#sdk-stop');
    const foregroundIdle = agy && raw.foreground_idle === true;
    const awaitingResult = this.running && foregroundIdle;
    stop.hidden = (!this.running && !raw.retry?.delay_seconds) || foregroundIdle || this.capabilities.interrupt === false;
    stop.disabled = !this.connected || !!this.stopRequest || raw.cancel_pending === true || raw.cancel_requested === true;
    NativeSdkControls.paintHistoryAvailability(this);
    if (this.reconnecting) { this.setNotice('重连中', 'connecting'); return; }
    paintSelectedAgentStatus(this.uid, this.agent);
    const send=this.pane.querySelector('#sdk-send');SdkUI.setSendButtonMode(send,this.running?'queue':'send');
    sdkSyncSettings(this);
    send.title=this.running?'当前任务结束后发送；尚未投递的排队消息可撤销':'开始新回合';
    if(SdkUI.canSteer(this))send.title+='；Ctrl+Enter 引导当前任务';
    SdkUI.paintSend(this);
    const retryReason=raw.retry?.error?.message || raw.retry?.message || raw.retry?.reason;
    const scheduledRetry=raw.retry?.delay_seconds;
    const retryText=scheduledRetry ? `正在重试：${scheduledRetry} 秒后自动重试${raw.retry.retry_at ? `（${new Date(raw.retry.retry_at).toLocaleTimeString()}）` : ''}；可停止重试。${retryReason || ''}` : null;
    const paused=!this.running && !this.requests.size && ['failed','unknown'].includes(pending?.state);
    const compacting = raw.status === 'compacting' || raw.status === 'compacting_conversation'
      || raw.compact?.state === 'compacting';
    const uncertain = raw.error_kind === 'uncertain';
    const observed = observedConversationActivity(this.historyData?.activity, this.uid, this.agent);
    // Claude's history activity closes on turn_duration, which can arrive
    // after its assistant end_turn. The native final phase is already proof
    // of completion; a later user/tool item prevents borrowing that proof.
    const tail=this.historyData?.messages?.findLast(item=>['user','assistant','thinking','tool','tool_result'].includes(item.role));
    const historyCompleted=this.uid.startsWith('claude:') && tail?.role==='assistant'
      && tail.phase==='final' && !tail.interrupted;
    const previous = raw.last_turn?.status || (raw.error_kind === 'interrupted' ? 'interrupted'
      : SdkUI.recordedTurnOutcome(this, observed.activity, {idle: this.turnTailComplete(), completed: historyCompleted}));
    const ended = this.turnTailComplete() && !pending;
    const stopped = agy && ended && raw.last_turn?.status === 'interrupted';
    const foregroundReady = awaitingResult || stopped;
    const awaitingSettings = awaitingResult && !!raw.pending_launch && raw.pending_launch.waits_for_result !== false;
    if (agy && !this.agent) this.paintAgyBackgroundStatus(awaitingResult, stopped);
    const incomplete = ended && ['interrupted','incomplete','unknown'].includes(previous);
    const failed = ended && previous === 'failed';
    const historicalError = ended && !uncertain && (previous === 'interrupted'
      || (failed && this.initialLastTurn && this.initialLastTurn === raw.last_turn?.id));
    const error = historicalError ? null : raw.error || (awaitingResult ? raw.runtime_error : null);
    const warning = uncertain || raw.error_kind === 'interrupted' || incomplete;
    const grokAgents = this.uid.startsWith('grok:') && Array.isArray(raw.native_tasks)
      ? raw.native_tasks.filter(key => typeof key === 'string' && key.startsWith('subagent_id:'))
        .map(key => key.slice('subagent_id:'.length)).filter(Boolean).sort() : [];
    if (this.uid.startsWith('grok:') && !this.agent) {
      const agents = grokAgents.map(id => `子代理运行中 · ${id}`);
      if (Array.isArray(raw.native_tasks) && raw.native_tasks.includes('unknown-subagent_id'))
        agents.push('子代理运行中，原生通知未提供任务 ID。');
      SdkUI.paintBackgroundStatus(this.notice, agents.length ? '子代理运行中' : '', agents.join('\n'));
    }
    const requestingStop = !foregroundIdle && this.stopRequest === 'requesting';
    const stopping = !agy && this.stopRequest === 'accepted';
    const cancelError = agy && this.running && raw.cancel_error;
    const awaitingInput = agy && this.running && (raw.cancel_pending === true || this.stopRequest === 'pending');
    const awaitingCancel = agy && this.running && (raw.cancel_requested === true || this.stopRequest === 'accepted');
    const kind = requestingStop || stopping ? 'waiting' : scheduledRetry ? 'retrying' : error ? (warning ? 'warning' : 'blocked') : cancelError ? 'blocked' : this.requests.size ? 'waiting' : compacting ? 'maintenance'
      : raw.retry ? 'retrying' : awaitingInput || awaitingCancel ? 'waiting'
      : awaitingSettings ? 'waiting' : foregroundReady ? 'ready' : this.running ? 'working' : paused ? 'warning' : pending ? 'waiting' : 'ready';
    if (kind === 'working' && this.running && this.connected && !raw.cancel_requested) {
      const progress = nativeSdkTurnProgress(raw, this.uid.split(':', 1)[0]);
      if (progress) {
        this.setTurnProgress(progress);
        return;
      }
    }
    const outcome = previous === 'interrupted' ? '已中断' : previous === 'unknown' ? '结果待核对' : '未完成：上一回合未正常结束';
    let text = requestingStop ? '正在请求停止' : stopping ? '正在停止\n等待原生确认当前回合结束。若久无响应，可在标题栏停止 SDK 模式。' : scheduledRetry ? retryText : error ? `${warning ? (uncertain ? '结果待核对' : outcome) : '错误'}：${typeof error === 'string' ? error : error.message || JSON.stringify(error)}`
      : cancelError ? `中断失败：${cancelError}`
      : this.requests.size ? ([...this.requests.values()].some(request=>request.type==='approval')?'待批准':'待回答')
      : compacting ? '压缩中' : raw.retry ? `正在重试${raw.retry.attempt ? `（${raw.retry.attempt}）` : ''}${retryReason?`：${retryReason}`:''}`
      : awaitingInput ? '等待接收输入\nAgy 接收本轮输入后，SessionDock 会发送停止请求。'
      : awaitingCancel ? '停止已受理\n等待 Agy 确认前台空闲。子代理和后台任务会继续运行。'
      : awaitingSettings ? '等待设置生效\n当前没有可停止的前台任务；后台任务仍在等待回合结束回执。可沿用当前设置继续发送。'
      : foregroundReady ? '就绪' : this.running ? (raw.cancel_requested ? '正在停止：已发送中断，等待原生结束当前回合；长时间无响应可停止SDK模式' : '处理中') : paused ? '队列暂停，请处理失败或待核对记录' : pending ? '等待发送'
      : failed ? `${readyLabel}\n上一回合失败：${raw.last_turn?.error || observed.activity?.error || raw.error || '原生执行失败'}`
      : incomplete ? `${readyLabel}\n上一回合：${outcome}` : readyLabel;
    if (!foregroundReady && raw.runtime_error) text += `\n运行实例：${raw.runtime_error}`;
    this.setNotice(text, kind);
  },

  paintHistory(joined = undefined) {
    if (!this.history || !this.historyData) return;
    if (this.usageHistoryModel !== this.historyData.model) {
      this.usageHistoryModel = this.historyData.model;
      NativeSdkControls.paintUsage(this);
    }
    // History may advance without another SDK event (including delayed native
    // transcript writes). Reconcile both containers in the same paint.
    if (this.uid.startsWith('agy:') && this.connected && this.raw
        && this.agyJoinedHistory !== this.historyData) {
      this.agyJoinedHistory = this.historyData;
      this.applySnapshot(this.raw);
      return;
    }
    if (this.historyMessageTimeRefreshed !== this.historyData) {
      SdkUI.refreshMessageTimes(this);
      this.historyMessageTimeRefreshed = this.historyData;
    }
    const fullMessages = this.historyData.messages || [];
    let messages = fullMessages;
    let cut = messages.length;
    // During reconnect the last accepted snapshot still owns the Agy join
    // and its disclosure state.
    const hasSnapshot = this.connected || this.agyReplayTailComplete !== null;
    const join = hasSnapshot && (joined === undefined ? nativeSdkAgyHistoryJoin(this) : joined);
    const first = this.items?.find(item => item.role === 'user');
    if (join) {
      cut = join.cut; messages = messages.slice(0, cut);
      const slots = new Map();
      for (const {at, message} of join.notices.values()) {
        if (!slots.has(at)) slots.set(at, []);
        slots.get(at).push(message);
      }
      if (slots.size) messages = messages.flatMap((message, index) => [...(slots.get(index) || []), message])
        .concat(slots.get(cut) || []);
    } else if (first) {
      const identity = NativeSdkControls.messageIdentity(this, first);
      const at = messages.findIndex(message => message.role === 'user' && identity
        && NativeSdkControls.messageIdentity(this, message) === identity);
      if (at >= 0) { cut = at; messages = messages.slice(0, at); }
    }
    const observed = observedConversationActivity(this.historyData?.activity, this.uid, this.agent).activity;
    const childLive = !!(this.agent && S.liveSdk.has(`${this.uid}:${this.agent}`));
    const livePending = SdkView.discovering || this.externalObserved
      || (!this.readOnly && !this.openFailed)
      || (observed ? ['working', 'waiting'].includes(observed.state)
        : S.live.has(this.uid) || S.liveSdk.has(this.uid) || S.liveExternalSdk.has(this.uid) || childLive);
    // The Agy join can trim a running transcript step without ending the turn.
    const tailComplete = (!join && cut < fullMessages.length)
      || (hasSnapshot ? this.turnTailComplete()
        && !(join && this.agyReplayTailComplete === false) : !livePending);
    const actions=JSON.stringify([this.capabilities.fork,this.capabilities.fork_before,this.capabilities.fork_at_message,this.capabilities.revert,this.capabilities.rewind]);
    const notices = JSON.stringify(join ? [...join.notices.values()] : []);
    const joinedCalls = join ? [...join.calls.values()].map(item => this.mapSnapshotItem(item, 'agy')) : [];
    const tools = join ? [...joinedCalls, ...this.agyHistoryTools.filter(tool => nativeSdkAgyStep(tool) > join.step)] : [];
    if (this.historyRenderedData === this.historyData && this.historyCut === cut
        && this.historyNotices === notices
        && this.historyRenderedTools.length === tools.length
        && this.historyRenderedTools.every((tool, index) => tool === tools[index])
        && this.historyActions===actions && this.historyTailComplete === tailComplete) return;
    this.historyNotices = notices;
    this.historyActions=actions;
    this.historyRenderedData = this.historyData; this.historyCut = cut;
    this.historyRenderedTools = tools;
    this.historyTailComplete = tailComplete;
    if (joinedCalls.length) {
      const liveCalls = new Map(joinedCalls.map(tool => [tool.call_id, tool]));
      messages = messages.map(message => {
        const tool = message.role === 'tool' && liveCalls.get(message.call_id);
        return tool ? {...message, status: tool.status, result: tool.result,
          tool_ts: tool.ts, tool_received_at: tool.received_at} : message;
      });
    }
    if (tools.length > joinedCalls.length) messages = messages.concat(tools.slice(joinedCalls.length));
    SdkUI.paintHistory(this, messages, {tailComplete, actions, keepToolGroups: !!join,
      partial: join ? join.partial : this.historyData.partial,
      decorate:(node, message) => NativeSdkControls.decorate(this,node,message)});
  },

  applyHistoryFoldPreference() {
    if (this.agyReplayTailComplete !== false || this.running || this.raw.requests?.length) return;
    this.agyReplayTailComplete = true;
    this.paintHistory();
  },

  paintAgyQuestion() {
    const current = this.live.querySelector('[data-agy-question]');
    const question = nativeSdkAgySkippedQuestion(this);
    if (current && current.dataset.agyQuestion === question?.id) return;
    current?.remove();
    if (!question || this.agyAnswer === question.id) return;

    const card = el('div', 'msg sdk-request');
    card.dataset.agyQuestion = question.id;
    card.dataset.role = 'question';
    const form = el('form', 'mb');
    card.append(form);
    form.append(el('p', 'sdk-request-title', '回答 Agy 的问题'),
      el('p', 'sdk-control-note', 'Agy 未收到这些答案。提交后会发送一条新消息。'));
    const fields = question.questions.map(q => ({...q, multiple: q.is_multi_select === true}));
    const readers = SdkUI.appendQuestionFields(form, fields, {
      namePrefix: question.id,
      formatAnswer: (_, _index, {picked, typed, multiple}) =>
        multiple ? [...picked, ...(typed ? [typed] : [])] : typed ? [typed] : picked,
    });
    const actions = el('div', 'sdk-request-actions');
    const send = el('button', 'btn', '发送回答');
    send.type = 'submit';
    actions.append(send);
    form.append(actions);
    const updateSend = () => { send.disabled = readers.some(read => !read().length); };
    form.oninput = updateSend;
    updateSend();
    form.onsubmit = async event => {
      event.preventDefault();
      if (send.disabled || nativeSdkAgySkippedQuestion(this)?.id !== question.id) return;
      const generation = this.generation;
      const text = fields.map((field, index) =>
        [field.question, ...readers[index]().map(answer => `• ${answer}`)].join('\n')).join('\n\n');
      const controls = form.querySelectorAll('button,input');
      controls.forEach(control => { control.disabled = true; });
      try {
        const response = await this.request('api/native-sdk/turn', {uid: this.uid, request_id: question.id, text});
        if ((response.accepted ?? response.raw?.accepted) === false)
          throw new Error(response.error || response.raw?.error || '请查看队列记录');
        if (this.current(generation)) {
          this.agyAnswer = question.id;
          card.remove();
        }
      } catch (error) {
        if (this.current(generation)) {
          controls.forEach(control => { control.disabled = false; });
          updateSend();
          this.setFeedback(`发送回答失败：${error.message}`, true);
        }
      }
    };
    this.live.append(card);
  },

  requestCard(request) {
    if (request.type === 'elicitation') return NativeSdkControls.elicitation(this,request);
    const card = el('div', 'msg sdk-request'); card.dataset.sdkRequest = request.key;
    card.dataset.role = 'question';
    const body = el('div', 'mb'); card.append(body);
    body.append(el('p', 'sdk-request-title', request.title || (request.type === 'approval' ? '需要批准' : '需要回答')));
    if (request.description) body.append(el('pre', '', request.description));
    if (request.type === 'user_dialog') body.append(el('p','sdk-control-note',`模型：${request.payload?.originalModel || '当前模型'} → ${request.payload?.fallbackModel || '备用模型'}`));
    if (request.input || request.resources) body.append(el('pre','',JSON.stringify(request.input || request.resources,null,2)));
    const actions = el('div', 'sdk-request-actions');
    const add = (label, value) => {
      const button = el('button', 'btn', label); button.type = 'button';
      button.onclick = () => this.answer(request, typeof value === 'function' ? value() : value, card);
      actions.append(button);
    };
    const fields = request.questions || request.fields;
    if (request.type === 'question' && fields?.length) {
      const readers = SdkUI.appendQuestionFields(body, fields, {
        namePrefix: `native-${request.key}`,
        formatAnswer: (field, index, {picked, typed, multiple}) => {
          let value = multiple ? (typed ? [...picked, typed] : picked) : typed || picked[0] || '';
          if (request.questions && Array.isArray(value) && !this.uid.startsWith('grok:')) value = value.join(', ');
          if (field.type === 'number' || field.type === 'integer') value = value === '' ? '' : Number(value);
          if (field.type === 'boolean') value = value === 'true';
          return [field.key || field.question || String(index), value];
        },
      });
      add('提交', () => {
        const answers = Object.fromEntries(readers.map(read => read()));
        return request.questions ? {answers} : {answer:answers};
      });
      if (request.questions) add('拒绝', {behavior:'deny'});
      body.append(actions); return card;
    }
    if (request.type === 'approval' && this.uid.startsWith('kiro:') && !(request.options || []).length) {
      body.append(el('p', 'sdk-control-note', 'Kiro 未提供可选的审批项，无法批准此请求。'));
      add('取消', 'cancelled');
      body.append(actions); return card;
    }
    for (const option of request.options || []) add(option.label || option.name || String(option.value), option.value ?? option.id ?? option.label);
    if (request.type === 'question' || !(request.options || []).length) {
      const input = document.createElement('textarea'); input.className = 'sdk-json'; input.setAttribute('aria-label','回答'); body.append(input);
      add('提交', () => input.value);
    }
    body.append(actions); return card;
  },

  async answer(request, result, card) {
    if (request.type === 'user_dialog' && typeof result === 'string') result={behavior:'completed',result};
    const generation = this.generation;
    card.querySelectorAll('button,input,textarea').forEach(control => { control.disabled = true; });
    try {
      await this.request('api/native-sdk/respond', {uid:this.uid,key:request.key,result});
      card.classList.add('sdk-answered');
    }
    catch (error) {
      if (this.current(generation)) {
        card.querySelectorAll('button,input,textarea').forEach(control => { control.disabled = false; });
        this.setFeedback(`回答失败：${error.message}`, true);
      }
    }
  },

  async send(operation = 'turn') {
    if (!this.input || !this.pane) return;
    const source=this.uid.split(':')[0], composerSteer=['kiro','droid','agy'].includes(source);
    if (operation === 'steer' && composerSteer && (!this.running || SdkUI.agySteerBlocked(this))) operation = 'turn';
    const steer = operation === 'steer';
    if (steer && (!composerSteer || !this.running || !this.capabilities.steer)) {
      this.setFeedback('当前没有可引导的运行中任务；请用 Enter 开始新回合。', true); return;
    }
    const generation = this.generation, button = this.pane.querySelector('#sdk-send');
    if (button.disabled) { this.setFeedback(SdkUI.sendUnavailable(this), false, true); return; }
    this.setFeedback('');
    button.disabled = true;
    button.setAttribute('aria-busy','true');
    let request_id;
    const auditUid=this.uid;
    try {
      if (!steer && await NativeSdkControls.command(this, this.input.value)) return;
      const payload = await CodexSdkCompose.collect(this);
      if (!payload || !this.current(generation)) return;
      if (steer && source==='kiro' && payload.attachments.length) throw new Error('Kiro 原生引导只支持文字；请移除附件或使用普通排队发送。');
      request_id = await CodexSdkCompose.submission(payload,null,null,this.agent,steer ? 'steer' : undefined);
      if (!this.current(generation)) return;
      if (!steer) {
        this.clearInputReceipt();
        this.pendingInputReceipt = request_id;
      }
      if(steer)browserAuditEvent('sdk.steer.requested',{source},{uid:payload.uid,requestId:request_id});
      const response = await this.request(`api/native-sdk/${operation}`,  {uid:payload.uid,text:payload.text,attachments:payload.attachments,quotes:payload.quotes,
        request_id,draft_revision:payload.draft_revision});
      if (!steer && this.current(generation)) this.followInputReceipt(response.raw || response, request_id);
      if (!await CodexSdkCompose.accepted(this,payload,{raw:response.raw || response},request_id)) return;
      if ((response.accepted ?? response.raw?.accepted) === false)
        throw new Error(response.error || response.raw?.error || '这次提交未进入发送队列，请查看队列记录');
      if(this.current(generation))this.paintPickers();
      await CodexSdkCompose.sent(this,payload);
      if(steer)browserAuditEvent('sdk.steer.finished',{source,outcome:response.state === 'queued' ? 'queued' : 'native_queued'},{uid:auditUid,requestId:request_id});
    } catch (error) {
      if(steer)browserAuditEvent('sdk.steer.finished',{source,outcome:'failed'},{uid:auditUid,requestId:request_id});
      if (this.current(generation)) {
        if (!steer && this.pendingInputReceipt === request_id) this.clearInputReceipt();
        this.setFeedback(`发送失败：${error.message}`, true);
      }
    }
    finally { if (this.current(generation)) CodexSdkCompose.failed(this); button.disabled = false;button.removeAttribute('aria-busy');if(this.current(generation))sdkSyncSettings(this); }
  },
  async interrupt() {
    const generation = this.generation;
    const agy = this.uid.startsWith('agy:');
    const raw = this.raw;
    const stop = this.pane.querySelector('#sdk-stop');
    if (stop.hidden || stop.disabled) return;
    this.setFeedback('');
    this.stopRequest = 'requesting';
    this.paintStatus();
    if (agy) NativeSdkControls.paintQueue(this);
    try {
      const receipt = await this.request('api/native-sdk/interrupt', {uid:this.uid});
      if (agy && this.current(generation)) {
        this.stopRequest = this.raw === raw ? (receipt.pending ? 'pending' : 'accepted') : null;
        this.paintStatus();
        NativeSdkControls.paintQueue(this);
      } else if (this.current(generation) && this.stopRequest === 'requesting') {
        this.stopRequest = 'accepted';
        this.paintStatus();
      }
    } catch (error) {
      if (!this.current(generation)) return;
      this.stopRequest = null;
      this.paintStatus();
      if (agy) {
        NativeSdkControls.paintQueue(this);
        if (error.code === 'agy_sdk_idle') {
          this.setFeedback('前台已空闲。');
          return;
        }
      }
      this.setFeedback(`中断失败：${error.message}`, true);
    }
  },
};

// Pull the readable payload out of a native tool result wrapper. Kiro's
// rawOutput wraps the useful text in `output`/`content`/`message` (plus an
// exit code for commands); showing the whole envelope as JSON is the reported
// "原 json" symptom. Return `{text, exitCode}`; keep unknown shapes as pretty
// JSON so nothing is lost.
function nativeToolResultText(result) {
  if (result == null) return null;
  if (typeof result === 'string') return {text: result};
  if (typeof result !== 'object') return {text: String(result)};
  const exit = [result.exitCode, result.exit_code, result.code]
    .find(value => Number.isInteger(value));
  const field = ['output', 'content', 'stdout', 'message', 'text']
    .find(key => typeof result[key] === 'string' && result[key] !== '');
  if (field) {
    const parts = [result[field]];
    // A failing command keeps its explanation in `message` alongside `output`.
    if (field === 'output' && typeof result.message === 'string' && result.message.trim())
      parts.push(result.message);
    return {text: parts.join('\n').replace(/\n+$/, ''), exitCode: exit};
  }
  return {text: JSON.stringify(result, null, 2), exitCode: exit};
}

// Build a readable command/result presentation for a native tool item, the way
// the Codex SDK view does per item type. Kiro reports a `kind` (execute/read/
// edit) plus a human tool name; use it to show a one-line summary instead of
// the raw argument JSON. Unknown tools keep the name header and JSON arguments.
// Scoped to Kiro: the other native sources already deliver their own readable
// summaries/results, and their browser suites pin that presentation.
function nativeToolPresentation(item, summarize) {
  const name = item.name || item.tool_name || 'tool';
  const input = item.input ?? item.tool_input ?? item.arguments ?? null;
  if (!summarize) {
    return {name, summary: typeof item.summary === 'string' ? item.summary : '',
      text: typeof input === 'string' ? input
        : input != null ? JSON.stringify(input, null, 2) : ''};
  }
  const field = key => (input && typeof input === 'object' && typeof input[key] === 'string')
    ? input[key] : '';
  const kind = String(item.kind || '').toLowerCase();
  const lname = name.toLowerCase();
  const presentation = {name, summary: typeof item.summary === 'string' ? item.summary : '',
    text: typeof input === 'string' ? input
      : input != null ? JSON.stringify(input, null, 2)
      : typeof item.text === 'string' ? item.text : ''};
  const path = field('path') || field('file_path') || field('filename');
  if (kind === 'execute' || /command|bash|shell|execute/.test(lname)) {
    const command = field('command') || field('cmd') || (typeof item.command === 'string' ? item.command : '') || presentation.text;
    presentation.summary = `$ ${command}`;
    presentation.text = command;
  } else if (kind === 'read' || /(^|[_\s])read/.test(lname)) {
    const range = (input && (input.offset != null || input.limit != null)
      && (Number.isInteger(input.offset) || Number.isInteger(input.limit)))
      ? `（${input.offset ? `第 ${input.offset} 行起` : '起始'}${input.limit ? `，${input.limit} 行` : ''}）` : '';
    presentation.summary = path ? `读取 ${path}${range}` : name;
    if (path) presentation.text = path;
  } else if (kind === 'edit' || /(replace|write|edit|create|str_replace|append)/.test(lname)) {
    const verb = /write|create/.test(lname) ? '写入' : '修改';
    presentation.summary = path ? `${verb} ${path}` : name;
    if (path) {
      // Prefer a readable before/after (or content) preview over the full
      // argument JSON; raw arguments remain available via the args toggle.
      const old = field('oldStr') || field('old_str');
      const next = field('newStr') || field('new_str');
      const body = field('text') || field('content');
      if (old || next) presentation.text = `- ${old}\n+ ${next}`;
      else if (body) presentation.text = body;
    }
  } else if (kind === 'search' || /(grep|search|find)/.test(lname)) {
    const query = field('query') || field('pattern') || field('q');
    presentation.summary = query ? `搜索 ${query}` : name;
  } else if (path) {
    presentation.summary = `${name} · ${path}`;
    presentation.text = path;
  }
  return presentation;
}

function agyToolPresentation(item) {
  const name = item.name || item.tool_name || 'tool';
  const input = item.input ?? item.tool_input ?? item.arguments ?? null;
  const text = typeof item.text === 'string' ? item.text
    : typeof input === 'string' ? input
    : input != null ? JSON.stringify(input, null, 2) : '';
  if (typeof item.summary === 'string' && item.summary) return {name, summary: item.summary, text};
  const clip = value => {
    const s = String(value || '').replace(/\s+/g, ' ').trim();
    return s.length > 200 ? `${s.slice(0, 199)}…` : s;
  };
  const obj = input && typeof input === 'object' && !Array.isArray(input) ? input : null;
  const str = (...keys) => {
    for (const key of keys) if (obj && typeof obj[key] === 'string' && obj[key].trim()) return obj[key];
    return '';
  };
  const toolSummary = () => str('toolSummary') ? clip(str('toolSummary')) : '';
  let summary = '';
  if (name === 'run_command') {
    const cmd = str('CommandLine', 'command', 'cmd');
    summary = cmd ? clip(`$ ${cmd.trim()}`) : toolSummary();
  } else if (name === 'read_file' || name === 'view_file') {
    const path = str('Path', 'AbsolutePath', 'file_path', 'path');
    if (path) {
      const start = Number.isInteger(obj?.StartLine) ? obj.StartLine : null;
      const end = Number.isInteger(obj?.EndLine) ? obj.EndLine : null;
      const span = start != null
        ? (end != null && end >= start ? ` ⌖${start}+${end - start + 1}` : ` ⌖${start}`)
        : '';
      summary = clip(`读 ${path}${span}`);
    } else summary = toolSummary();
  } else if (name === 'edit_file' || name === 'replace_file_content' || name === 'write_file' || name === 'write_to_file') {
    const verb = name === 'write_file' || name === 'write_to_file' ? '写入' : '修改';
    const path = str('Path', 'TargetFile', 'file_path', 'path');
    summary = path ? clip(`${verb} ${path}`) : toolSummary();
  } else if (name === 'search_web') {
    const query = str('query', 'q');
    summary = query ? clip(`搜索 ${query}`) : toolSummary();
  } else if (name === 'read_url_content') {
    const url = str('Url', 'url');
    summary = url ? clip(`抓 ${url}`) : toolSummary();
  } else {
    summary = toolSummary();
    if (!summary && obj) {
      const pairs = Object.entries(obj)
        .filter(([, v]) => (typeof v === 'string' && v.trim()) || typeof v === 'number' || typeof v === 'boolean')
        .slice(0, 4)
        .map(([k, v]) => `${k}=${v}`);
      if (pairs.length) summary = clip(pairs.join('  '));
    }
  }
  return {name, summary, text};
}

function agyToolResultText(result) {
  if (typeof result === 'string') {
    if (result.trim().startsWith('{')) {
      try {
        const parsed = JSON.parse(result);
        if (parsed?.type === 'TOOL_ERROR' && typeof parsed.message === 'string' && parsed.message) return parsed.message;
      } catch { /* keep raw string */ }
    }
    return result;
  }
  if (result && typeof result === 'object' && result.type === 'TOOL_ERROR' && typeof result.message === 'string' && result.message)
    return result.message;
  return JSON.stringify(result, null, 2);
}

function nativeSdkMessage(item, source) {
  const message = {...item,text:item.text ?? item.content ?? ''};
  if (typeof message.text !== 'string') message.text = JSON.stringify(message.text,null,2);
  const isAgy = source === 'agy' || item.source === 'agy';
  if (isAgy && item.role === 'tool') {
    if (item.status === 'ACTIVE') message.status = 'in_progress';
    else if (item.status === 'DONE') message.status = 'completed';
    else if (item.status === 'ERROR') message.status = 'failed';
  }
  if (item.role === 'tool') {
    // Kiro and Agy deliver raw argument/output envelopes; the other native
    // sources already carry a readable result object. Scope summary/envelope
    // normalization so other suites' presentation is untouched.
    const isKiro = source === 'kiro' || item.source === 'kiro';
    const presentation = isAgy ? agyToolPresentation(item) : nativeToolPresentation(item, isKiro);
    message.name = presentation.name;
    message.summary = presentation.summary;
    message.text = presentation.text;
    const result = item.result ?? item.tool_result;
    const failed = !!item.error || !!item.is_error || message.status === 'failed';
    if (result != null && typeof result === 'object' && result.role === 'tool_result') {
      message.result = result;
    } else if (result != null) {
      // Kiro/Agy: unwrap raw output/TOOL_ERROR envelopes to readable text.
      // Other sources keep the previous pretty-JSON of their result.
      const parsed = isKiro ? nativeToolResultText(result) : null;
      message.result = {role:'tool_result',
        text: parsed ? parsed.text : isAgy ? agyToolResultText(result)
          : (typeof result === 'string' ? result : JSON.stringify(result,null,2)),
        exit_code: parsed?.exitCode,
        error: failed};
    } else if (item.tool_content || message.status === 'failed') {
      const parsed = isKiro ? nativeToolResultText(item.tool_content) : null;
      message.result = {role:'tool_result',
        text: parsed ? parsed.text : (typeof item.content === 'string' ? item.content : JSON.stringify(item.tool_content)),
        error: failed};
    }
  }
  return message;
}

// Existing history/navigation code talks to the selected view through this
// facade. Codex-specific commands and protocol rendering keep their own view.
function savedSessionView(uid, agent) {
  const key = viewKey(uid, agent);
  const saved = store.get('sessionViews', {})?.[key];
  const hasChat = sessionHasChatView(uid);
  if (!hasChat) return ['sdk', 'terminal'].includes(saved) ? saved : null;
  return ['sdk', 'chat', 'terminal'].includes(saved) ? saved : null;
}
function rememberSessionView(uid, agent, mode) {
  const hasChat = sessionHasChatView(uid);
  const normalized = !hasChat && mode === 'chat' ? defaultSessionView(uid) : mode;
  const saved = store.get('sessionViews', {}) || {};
  saved[viewKey(uid, agent)] = normalized;
  store.set('sessionViews', saved);
}
function defaultSessionView(uid) {
  const source = typeof sessionSourceOf === 'function' ? sessionSourceOf(uid) : String(uid || '').split(':')[0];
  const hasChat = sessionHasChatView(uid);
  if (!hasChat) {
    if (typeof sessionHasRunningSdk === 'function' && sessionHasRunningSdk(uid)) return 'sdk';
    if (typeof findTermForSession === 'function' && findTermForSession(uid)) return 'terminal';
    const key = typeof viewKey === 'function' ? viewKey(uid, null) : String(uid || '');
    const explicit = (typeof SdkView !== 'undefined' && SdkView.views?.get(key)) || savedSessionView(uid, null);
    if (explicit === 'sdk' || explicit === 'terminal') return explicit;
    const sdkAvail = String(uid || '').includes(':') && typeof SdkView !== 'undefined'
      ? SdkView.available(uid, null)
      : (typeof nativeSdkAvailableFor === 'function' ? nativeSdkAvailableFor(source) : false);
    if (agentStartMode(source) === 'cli' || !sdkAvail) return 'terminal';
    return 'sdk';
  }
  return agentStartMode(source) === 'sdk' ? 'sdk' : 'chat';
}

const SdkView = new Proxy({
  active: CodexSdkView,
  awaitingRunning: false,
  discovering: false,
  selectController: null,
  backgroundLive: new Map(),
  backgroundTerms: null,
  refreshBackground(node) {
    if (!this.backgroundLive.has(node)) {
      const query = new URLSearchParams({force: '1'});
      if (node) query.set('nodes', node);
      const request = fetch(appUrl('api/live?' + query)).then(r => r.ok && r.json()).then(() => {
        if (typeof paintLive === 'function') paintLive();
      }).catch(() => {}).finally(() => this.backgroundLive.delete(node));
      this.backgroundLive.set(node, request);
    }
    // Rapid selections share the pending inventory refresh. Each selection
    // still reads its own authoritative runtime before enabling input.
    if (!this.backgroundTerms && typeof T !== 'undefined')
      this.backgroundTerms = loadTermList(true).finally(() => { this.backgroundTerms = null; });
    return this.backgroundTerms || Promise.resolve();
  },
  available(uid, agent) { return CodexSdkView.available(uid,agent) || NativeSdkView.available(uid,agent); },
  historyOnlyReason(uid, agent) {
    const source = sessionSourceOf(uid);
    return agent && ['agy', 'claude', 'kiro', 'codebuddy'].includes(source)
      ? `${SOURCES[source].name} 子代理由主会话管理。请切回主会话。` : '';
  },
  views: new Map(),
  selection: null,
  preferredMode(uid, agent) {
    return this.selection?.key === viewKey(uid, agent) ? this.selection.mode : null;
  },
  selectMode(uid, agent, mode) {
    const hasChat = sessionHasChatView(uid);
    const nextMode = !hasChat && mode === 'chat' ? defaultSessionView(uid) : mode;
    const key = viewKey(uid, agent);
    this.views.set(key, nextMode);
    rememberSessionView(uid, agent, nextMode);
    if (!agent) this.selection = {...(this.selection?.key === key ? this.selection : {}), key, mode: nextMode};
  },
  async selectFor(uid, agent) {
    this.selectController?.abort();
    this.selectController = null;
    const key = viewKey(uid, agent);
    if (agent || (!this.available(uid, agent) && (!HUB_MODE || Nodes.capabilities[nodeOf(uid)]))) {
      if (!sessionHasChatView(uid) && !agent) {
        const mode = 'terminal';
        this.selection = {key, mode, runningSdk: false};
        return mode;
      }
      this.selection = null;
      return;
    }
    const selection = this.selection = {key, mode: 'loading'};
    const controller = this.selectController = new AbortController();
    const timer = setTimeout(() => controller.abort(), 12000);
    try {
      // Choosing the view mode needs the run-status of THIS one session, not a
      // whole-fleet scan. Ask the per-session endpoint (O(1): in-memory SDK
      // status + the last cached live membership) instead of forcing a full
      // /api/live + /api/term/list, which cost ~1.5s on a large fleet for no
      // decision benefit. Terminal presence comes from the cached term list.
      // A background full refresh self-heals any staleness off the hot path.
      // A reload can restore a selection before the deferred term.js defines
      // T. Wait for it (poll too: DOMContentLoaded may already have fired)
      // before reading terminal state; warm switches never wait here.
      if (typeof T === 'undefined' && document.readyState !== 'complete')
        await new Promise(resolve => {
          const done = () => { clearInterval(poll); resolve(); };
          const poll = setInterval(() => { if (typeof T !== 'undefined' || document.readyState === 'complete') done(); }, 20);
          document.addEventListener('DOMContentLoaded', done, {once: true});
        });
      const query = new URLSearchParams({uid});
      if (HUB_MODE) query.set('nodes', nodeOf(uid));
      let state = null;
      try {
        const response = await fetch(appUrl('api/session/runtime?' + query), {signal: controller.signal});
        if (response.ok) state = await response.json();
      } catch { /* unknown run-status falls back to the saved/default view */ }
      // A reload or deep link may beat the first terminal list (and, on a Hub,
      // capability discovery). Wait for that one load before deciding; warm
      // switches skip it and read only the in-memory list.
      // A superseded list request resolves without loading; follow the newer
      // in-flight one (bounded) instead of deciding on an unloaded list.
      for (let tries = 0; tries < 4 && typeof T !== 'undefined'
          && (!T.listLoaded || (HUB_MODE && !Nodes.capabilities[nodeOf(uid)])); tries++) {
        await loadTermList(false, HUB_MODE ? nodeOf(uid) : '').catch(() => {});
        if (controller.signal.aborted) break;
      }
      // Self-heal staleness off the critical path: a background full-fleet
      // refresh converges a just-changed terminal/external owner shortly, and
      // updates the per-session cache the next GET reads, without delaying the
      // view. Never awaited.
      if (this.selection !== selection || S.sel !== uid || S.agent !== agent) return;
      // The background refresh may reveal a managed console that the cached
      // reads did not know yet; reopen once so ownership picks it up.
      void this.refreshBackground(HUB_MODE ? nodeOf(uid) : '').then(() => {
        // Opening the chosen view rebuilds the selection object; compare its
        // key and mode so a later explicit view change is left alone.
        if (S.sel !== uid || S.agent !== agent || this.selection?.key !== key
            || this.selection.mode !== selection.mode || !selection.withConsole) return;
        if (selection.withConsole !== selection.mode && typeof findTermForSession === 'function'
            && findTermForSession(uid) && typeof openSession === 'function')
          void openSession(uid, agent, {exact: true, historyMode: 'none'});
      }).catch(() => {});
      if (this.selection !== selection || S.sel !== uid || S.agent !== agent) return;
      const hasChat = sessionHasChatView(uid);
      const rawCandidate = this.views.get(key) || savedSessionView(uid, agent);
      const candidate = !hasChat && rawCandidate === 'chat' ? null : rawCandidate;
      if (!this.available(uid, agent)) {
        if (!hasChat && !agent) {
          this.selection = {key, mode: 'terminal', runningSdk: false};
          return 'terminal';
        }
        this.selection = null;
        return;
      }
      // Everything the mode decision needs is in the per-session GET: `sdk`
      // (fresh, authoritative), `tmux` (a running terminal instance owns it),
      // `external` (a non-SDK process owns it). No list fetch, no T.list read.
      // A failed GET means run-status is unknown -> saved/default view.
      const unknown = !state;
      const sdk = !unknown && state.sdk === true;
      // The cached live body can predate a just-started managed terminal; the
      // in-memory terminal list (no fetch) covers that until it refreshes.
  const termName = typeof T === 'undefined' || typeof takenOver !== 'function' ? null : takenOver(uid);
      const termRow = (termName && (T.list || []).find(row => row.name === termName && row.running !== false && !row.stale))
        || (typeof findTermForSession === 'function' ? findTermForSession(uid) : null);
      const console = !!termRow || (!unknown && state.known === true && state.tmux === true);
      // Offline and external-CLI sessions have no managed view to restore.
      // Use the current setting; choosing SDK remains read-only here.
      const unmanaged = !unknown && state.known === true && !sdk && !console;
      const configured = agentStartMode(sessionSourceOf(uid)) === 'sdk' ? 'sdk' : hasChat ? 'chat' : 'terminal';
      selection.runningSdk = !unknown && sdk === true;
      if (!hasChat) {
        selection.mode = sdk ? 'sdk'
          : console ? 'terminal'
          : unmanaged ? configured : candidate || defaultSessionView(uid);
      } else {
        // A previous view is only a candidate. Current server ownership decides
        // whether it can still accept input, including across clients/reloads.
        selection.mode = console ? (candidate === 'sdk' && sdk ? 'sdk' : candidate === 'chat' ? 'chat' : 'terminal')
          : sdk ? 'sdk' : unmanaged ? configured
          : unknown || (typeof terminalListUncertain !== 'function' || terminalListUncertain(uid)) ? 'chat' : candidate || defaultSessionView(uid);
      }
      // The mode a console discovered later would select; self-heal above
      // reopens only when it differs from the decision just made.
      if (!console) selection.withConsole = hasChat
        ? (candidate === 'sdk' && sdk ? 'sdk' : candidate === 'chat' ? 'chat' : 'terminal')
        : (sdk ? 'sdk' : 'terminal');
      return selection.mode;
    } finally {
      clearTimeout(timer);
      if (this.selectController === controller) this.selectController = null;
    }
  },
  defaultFor(uid, agent) {
    if (!this.available(uid,agent)) return false;
    return agent ? (this.views.get(viewKey(uid, agent)) || savedSessionView(uid, agent) || 'sdk') === 'sdk'
      : this.preferredMode(uid,agent) === 'sdk';
  },
  pending(uid) { return SdkUI.methods.pending(uid); },
  syncRunning() {
    const view = this.active;
    const external = view.observeExternal?.();
    if (view.pane && !view.connected) view.paintHistory?.();
    if (external) return;
    const childSdk = view.agent && view.agent === S.agent && this.runningFor(view.uid, view.agent);
    if (this.discovering || !this.awaitingRunning || !view.pane || !view.readOnly || (!childSdk && (view.agent || S.agent)) || view.uid !== S.sel
        || SessionContentView.kind !== 'sdk' || !(childSdk || S.liveSdk.has(view.uid))) return;
    // Discovery can arrive after history was opened read-only on reload.
    // Attach to the observed running instance without replacing history/drafts.
    view.readOnly = false;
    view.pane.querySelector('#sdk-composer').hidden = false;
    void view.start(view.generation, false, /^(codex|agy):/.test(view.uid));
  },
  retryOpen() {
    this.syncRunning();
    this.active.retryOpen();
  },
  runningFor(uid, agent) {
    return (agent && /^(codex|droid):/.test(uid) && S.liveSdk.has(`${uid}:${agent}`)) || !agent && ((String(uid).startsWith('kiro:') && S.liveSdk.has(uid))
      || (this.selection?.key === viewKey(uid,agent)
        ? this.selection.runningSdk ?? S.liveSdk.has(uid) : S.liveSdk.has(uid)));
  },
  finishDiscovery() {
    const view = this.active, uid = view.uid, agent = view.agent;
    if (!this.discovering || !view.pane || uid !== S.sel || agent !== S.agent
        || !this.defaultFor(uid, agent)) return false;
    // Promote the read-only preview in place. Rebuilding it loses focus and
    // repeats history, draft, quota and toolbar work on each warm switch.
    this.discovering = false;
    const running = this.runningFor(uid, agent);
    this.selectMode(uid, agent, 'sdk');
    view.readOnly = !running;
    if (!view.observeExternal?.()) {
      view.setNotice(running ? '载入中' : '未运行', running ? 'connecting' : 'idle');
      if (running) void view.start(view.generation, false, /^(codex|agy):/.test(uid));
    }
    refreshSessionRunControls();
    return true;
  },
  open(uid,pane,agent,options) {
    this.close();
    this.awaitingRunning = true;
    this.discovering = options?.discovering === true;
    if (!this.discovering) this.selectMode(uid, agent, 'sdk');
    this.active = String(uid).startsWith('codex:') ? CodexSdkView : NativeSdkView;
    const running = this.runningFor(uid, agent);
    this.active.open(uid,pane,agent,{...options, observing: !this.discovering && !options?.start && running,
      readOnly: this.discovering || (!options?.start && !running)});
    if (this.discovering) {
      this.active.input.onclick = null;
      this.active.setNotice('确认状态中', 'neutral');
    }
    closeWatch();
  },
  async startSession(uid, agent = null) {
    if (S.liveExternalSdk.has(uid) || this.historyOnlyReason(uid, agent)) return;
    // An explicit start during ownership discovery replaces the read-only
    // preview with the real view; otherwise discovery completion closes it.
    if (SessionContentView.kind !== 'sdk' || this.uid !== uid || this.agent !== agent || this.discovering)
      SessionContentView.open('sdk', uid, agent);
    if (this.active.readOnly) {
      this.active.readOnly = false;
      this.pane.querySelector('#sdk-composer').hidden = false;
    }
    await this.active.start(this.active.generation);
    await refreshLive(true);
    refreshSessionRunControls();
  },
  stopped(uid, selectedAgent = null) {
    const key = selectedAgent ? `${uid}:${selectedAgent}` : uid;
    S.liveSdk.delete(key); S.live.delete(key);
    if (this.selection?.key === viewKey(uid, selectedAgent)) this.selection.runningSdk = false;
    if (this.uid === uid && this.agent === selectedAgent && this.pane) {
      // This is an intentional stop, not initial discovery still in flight.
      this.awaitingRunning = false;
      const pane = this.pane, agent = this.agent;
      this.active.open(uid, pane, agent, {readOnly: true});
    }
    refreshSessionRunControls();
    paintLive();
  },
  close() {
    this.discovering = false;
    const uid = this.active.uid, agent = this.active.agent;
    SdkUI.retainHistory(this.active);
    CodexSdkView.close(); NativeSdkView.close();
    if (uid) queueMicrotask(() => {
      if (!this.active.pane && S.sel === uid && S.agent === agent) watchSession(uid, agent);
    });
  },
}, {
  get(target,key,receiver) {
    if (key in target) return Reflect.get(target,key,receiver);
    const value = target.active[key];
    return typeof value === 'function' ? value.bind(target.active) : value;
  },
  set(target,key,value) {
    if (key in target) target[key] = value;
    else target.active[key] = value;
    return true;
  },
});

const _sessionViewMode = new Proxy({}, {
  get(_target, prop) {
    if (typeof prop !== 'string') return undefined;
    const key = typeof viewKey === 'function' ? viewKey(prop, null) : prop;
    return SdkView.views.get(key) || savedSessionView(prop, null) || undefined;
  },
  set(_target, prop, value) {
    if (typeof prop === 'string') {
      if (value == null) SdkView.views.delete(typeof viewKey === 'function' ? viewKey(prop, null) : prop);
      else SdkView.selectMode(prop, null, value);
    }
    return true;
  },
  deleteProperty(_target, prop) {
    if (typeof prop === 'string') SdkView.views.delete(typeof viewKey === 'function' ? viewKey(prop, null) : prop);
    return true;
  },
});
Object.assign(globalThis, {
  NATIVE_SDK_SOURCES, NativeSdkView, SdkView, defaultSessionView, _sessionViewMode,
  KiroCli: NativeSdkView.create('kiro'),
  CodebuddyCli: NativeSdkView.create('codebuddy'),
  DroidCli: NativeSdkView.create('droid'),
});
