'use strict';

// Tool cards, diff rendering, message bubbles, syntax highlighting, and background tasks.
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
  // Text previews omit tools and turn boundaries. Show commentary directly.
  if (messages[0]?.preview_end != null) return messages.map(m => ({m}));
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
function toolTextFrame(pre, withActions = false) {
  let cls = 'tool-text-frame';
  if (pre.classList.contains('err')) cls += ' err';
  if (pre.classList.contains('tool-args')) cls += ' has-args';
  if (pre.classList.contains('tool-out')) cls += ' has-out';
  if (withActions) cls += ' has-actions';
  const frame = el('div', cls);
  frame.appendChild(pre);
  return frame;
}

function eventDetailFrame(body) {
  const frame = el('div', 'event-detail-frame');
  frame.appendChild(body);
  return frame;
}

function historyToolLoader(message) {
  if (!message.tool_detail) return null;
  const uid = S.sel, query = new URLSearchParams({...message.tool_detail, agent: S.agent || ''});
  return async () => {
    const response = await fetch(appUrl(`api/messages/${encodeURIComponent(uid)}?${query}`), {cache: 'no-store'});
    if (!response.ok) throw new Error('工具记录已变化');
    const detail = await response.json();
    if (['id', 'call_id', 'turn_id', 'ts'].some(key => detail[key] !== (message[key] ?? null)))
      throw new Error('工具记录已变化');
    return detail;
  };
}

function addClippedPre(entry, cls, text, codePath = '', streaming = false, result = null) {
  const pre = el('pre', cls);
  if (codePath) pre.dataset.codePath = codePath;
  if (streaming) { initToolStream(pre); appendToolStream(pre, text); }
  else setToolOutput(pre, text);
  entry.appendChild(toolTextFrame(pre, true));
  const actions = el('div', 'tool-out-actions');
  actions.appendChild(toolWrapButton(pre));
  entry.appendChild(actions);
  const history = result && historyToolLoader(result);
  const load = result?.loadOutput || (history && (async () => (await history()).text));
  if (load || text.length > OUT_CHARS || outputStats(text).lines > OUT_LINES)
    addToolExpansion(pre, actions, load, result?.diffOnly);
  return pre;
}

function addToolExpansion(pre, actions, load = null, diffOnly = false) {
  const expandLabel = diffOnly ? '查看差异' : '展开全文';
  pre.classList.add('collapsed-output');
  queuePreviewTail(pre);
  const more = el('button', 'more', expandLabel);
  let expanded = false;
  const preview = load ? pre.textContent : '';
  more.onclick = async () => {
    if (load && !expanded) {
      more.disabled = true;
      more.textContent = '载入中…';
      try {
        const full = await load();
        if (!pre.isConnected) return;
        setToolOutput(pre, full);
        pre.scrollTop = 0;
      } catch {
        more.textContent = '载入失败，点击重试';
        return;
      } finally { more.disabled = false; }
    } else if (load) setToolOutput(pre, preview);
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
                    m.text, toolOutputPath(m), false, m);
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
  const argsFrame = toolTextFrame(args, true);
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
  if (m.error) entry.classList.add('has-status-err');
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
  if (r.diffOnly) status.push('文件列表');
  else if (r.loadOutput || r.tool_detail) status.push('尾部预览');
  else status.push(stats.lines > 1 ? `${stats.lines.toLocaleString()} 行`
    : `${stats.chars.toLocaleString()} 字符`);
  return status.join(' · ');
}

function appendToolResult(entry, r, m) {
  if (!entry || !r || entry.dataset.result === '1') return;
  entry._toolComplete = ConversationUI.toolComplete({...m, result: r});
  if (r.counted !== false) entry.dataset.result = '1'; // 吸收的结果单独补入计数
  if (!appendAgyOutputPreview(entry, r)) {
    entry.appendChild(el('div', 'tool-status' + (r.error ? ' err' : ''), toolResultLabel(r, entry._toolComplete, outputStats(r.text || ''))));
    if (r.error) entry.classList.add('has-status-err');
    if (r.tool_detail || r.loadOutput || String(r.text || '').trim()) {
      const pre = addClippedPre(entry, 'tool-out' + (r.error ? ' err' : ''), r.text, toolOutputPath(m), m.streamOutput, r);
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
  pre.classList.add('has-diff');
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
  const loadChanges = historyToolLoader(m);
  let detail;
  for (let [index, change] of m.changes.entries()) {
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
    if (loadChanges) {
      const toolbar = card.querySelector('.file-change-toolbar');
      toolbar.hidden = diffBody.hidden = true;
      const show = el('button', 'more file-diff-load', '查看差异');
      show.type = 'button';
      show.onclick = async () => {
        show.disabled = true;
        show.textContent = '载入中…';
        try {
          detail ||= loadChanges();
          const full = (await detail).changes[index];
          if (full.path !== change.path || !card.isConnected) throw new Error();
          change = full;
          toolbar.hidden = diffBody.hidden = false;
          paintInlineFileDiff(card, change, 'unified');
          queuePreviewTail(diffBody);
          show.remove();
        } catch {
          detail = null;
          show.disabled = false;
          show.textContent = '载入失败，点击重试';
        }
      };
      card.appendChild(show);
    } else {
      paintInlineFileDiff(card, change, 'unified');
      queuePreviewTail(diffBody);
    }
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

function paintMessageBatches(node, paintBatch) {
  const generation = renderSeq;
  const paint = () => {
    if (!node.isConnected) {
      // SDK history can retain this exact DOM tree across navigation.
      const pending = node.closest('.sdk-history')?._pendingMessageBatches;
      if (pending || generation !== renderSeq) {
        pending?.add(paint);
        return;
      }
    }
    if (paintBatch()) setTimeout(paint, 0);
  };
  paint();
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
    const plan = turn.plan || planMessages(items);
    let offset = 0;
    paintMessageBatches(n, () => {
      const started = performance.now(), fragment = document.createDocumentFragment();
      while (offset < plan.length && performance.now() - started < 8) {
        buildPlan(fragment, [plan[offset++]], null, buildGroup);
      }
      body.appendChild(fragment);
      if (S.term && !body.hidden && n.isConnected) { markMatches(body); updateMatchNav(); }
      return offset < plan.length;
    });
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
      const action = n.querySelector(':scope > .disclosure');
      const pending = n._toolItems;
      let offset = 0;
      paintMessageBatches(n, () => {
        const started = performance.now();
        const fragment = document.createDocumentFragment();
        while (offset < pending.length && performance.now() - started < 8) {
          const item = pending[offset++];
          fragment.appendChild(item === n._activeItem && n._activeEntry ? n._activeEntry : toolEntry(item));
        }
        n.insertBefore(fragment, action);
        if (offset < pending.length) return true;
        n._toolsBuilding = false;
        n._renderedToolItems = pending;
        n._refreshToolTail?.();
        if (n._pendingToolItems) {
          const latest = n._pendingToolItems;
          n._pendingToolItems = null;
          syncGroupNode(n, latest);
        }
        return false;
      });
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
  if (bubble.querySelector(':scope > .mb')) bubble.classList.add('has-mb');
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
  const linkContext = {uid: S.sel, agent: S.agent, previewEnd: m.preview_end, attachments: m.role === 'user',
    cwd: labdeskBase ? labdeskSessionCwd() : ''};
  const mdCache = {prefix: '', html: ''};
  const stableBoundary = document.createComment('');
  let plainTextNode = null;
  let hasMermaid = false;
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
    const mayHaveFormula = /\$|\\[([]/.test(nextHtml);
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
    if (hasMermaid || nextHtml.includes('<sd-mermaid')) {
      hasMermaid = Boolean(body.querySelector('sd-mermaid'));
      n.classList.toggle('has-mermaid', hasMermaid);
    }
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
    const sameJson = (a, b) => a === b || (a == null && b == null) || JSON.stringify(a) === JSON.stringify(b);
    if (next.text === m.text && sameJson(next.media, m.media)
        && sameJson(next.media_more, m.media_more)
        && sameJson(next.native_files, m.native_files)) {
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
  const linkContext = {uid: S.sel, agent: S.agent, previewEnd: m.preview_end, attachments: false, cwd: labdeskBase ? labdeskSessionCwd() : ''};
  const setOpen = (open, mark = true) => {
    expanded = Boolean(open);
    toggle.setAttribute('aria-expanded', String(expanded));
    n.classList.toggle('open', expanded);
    caret.textContent = expanded ? '▾' : '▸';
    body.hidden = !expanded;
    if (expanded && !painted) {
      const html = md(displayBody, true, m.media, linkContext);
      body.innerHTML = html;
      n.classList.toggle('has-mermaid', html.includes('<sd-mermaid'));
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
    if (expanded) {
      const html = md(nextBody, true, next.media, linkContext);
      body.innerHTML = html;
      n.classList.toggle('has-mermaid', html.includes('<sd-mermaid'));
    } else { body.textContent = nextBody; n.classList.remove('has-mermaid'); painted = false; }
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

function backgroundTasksShouldPoll(uid, agent) {
  if (!uid) return false;
  const row = $('#conversation-status');
  const source = uid.split(':')[0];
  const chat = row && !SessionContentView.kind && !row.classList.contains('hidden');
  const readOnlySdk = SessionContentView.kind === 'sdk' && SdkView.readOnly
    && SdkView.uid === uid && SdkView.agent === agent;
  if ((!chat && !readOnlySdk) || !['codex', 'grok', 'droid'].includes(source)) return false;
  if (S.live.has(uid) || S.liveTmux.has(uid) || S.liveSdk.has(uid) || S.liveExternalSdk.has(uid)) return true;
  const entry = cache.get(viewKey(uid, agent));
  if (recordedBackgroundCommands(entry?.meta)?.length || entry?.meta?.background_timers?.length) return true;
  const cur = observedBackgroundTasks?.uid === uid && observedBackgroundTasks.agent === agent ? observedBackgroundTasks : null;
  if (cur?.data?.background_commands?.length || cur?.data?.background_timers?.length) return true;
  return !cur?.checkedOnce;
}

function backgroundTasksNextDelay(now) {
  if (!backgroundTasksShouldPoll(S.sel, S.agent)) return null;
  const cur = observedBackgroundTasks?.uid === S.sel && observedBackgroundTasks.agent === S.agent
    ? observedBackgroundTasks : null;
  if (cur?.active) return null;
  return Math.max(TICK_MS, (cur?.next || 0) - now);
}

function refreshBackgroundTasks() {
  const {sel: uid, agent} = S;
  const row = $('#conversation-status');
  if (!backgroundTasksShouldPoll(uid, agent)) return;
  if (observedBackgroundTasks?.uid !== uid || observedBackgroundTasks.agent !== agent) {
    observedBackgroundTasks?.active?.abort();
    observedBackgroundTasks = {uid, agent, next: 0, checkedOnce: false};
  }
  const current = observedBackgroundTasks;
  if (current.active || current.next > Date.now()) return;
  const read = new AbortController();
  current.active = read;
  readBackgroundTaskData('background_tasks', {uid, agent: agent || ''}, read.signal).then(data => {
    if (current !== observedBackgroundTasks || uid !== S.sel || agent !== S.agent) return;
    current.checkedOnce = true;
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
    scheduleTickSync();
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

function syncConversationStatusClass() {
  const detail = $('#detail');
  if (!detail) return;
  const status = detail.querySelector(':scope > #conversation-status');
  detail.classList.toggle('has-conversation-status', Boolean(status && !status.classList.contains('hidden')));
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
  syncConversationStatusClass();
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


initAppUi();
