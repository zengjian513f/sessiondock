'use strict';

// Sidebar grouping, nesting, selection, menus, and windowed rendering.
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
    + externalDeleteNote(recorded.map(uid => sessionsByUid.get(uid)))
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

// Single delegated bubble listener for sidebar rows, stars, nest carets and group headers.
$('#side').addEventListener('click', event => {
  const star = event.target.closest('.item-star');
  if (star) {
    const uid = star.closest('.item')?.dataset.uid;
    if (uid) toggleSessionStar(uid);
    return;
  }
  const caret = event.target.closest('.nest-caret');
  if (caret) {
    const uid = caret.closest('.item')?.dataset.uid;
    if (uid) toggleNestFold(uid);
    return;
  }
  const item = event.target.closest('.item');
  if (item) {
    if (item.classList.contains('agent')) {
      if (sidebarTextSelectionActive()) { event.preventDefault(); return; }
      if (S.nestAttach || S.picking) return;
      const row = item._nestRow;
      if (row) openSidebarSession(row.s, row.agent);
      return;
    }
    const session = item._nestRow?.s || indexedSessions().byUid.get(item.dataset.uid);
    if (session) handleSidebarRowClick(event, session);
    return;
  }
  const head = event.target.closest('.ghead');
  if (head) {
    if (sidebarTextSelectionActive()) { event.preventDefault(); return; }
    const key = head.closest('.group')?.dataset.key;
    if (key == null) return;
    const folds = sidebarGroupFolds();
    folds.has(key) ? folds.delete(key) : folds.add(key);
    if (!S.term) store.set('closed', [...S.closed]);
    renderSide();
  }
});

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
  it._nestRow = {s, agent: a, depth};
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
  const s = r.s, a = r.agent;
  let base = sessionSignatures.get(s.uid);
  if (base === undefined) {
    base = `${s.uid}\x1f${s.source || ''}\x1f${s.sid || ''}\x1f${s.title || ''}\x1f${s.starred ? 1 : 0}\x1f${s.cwd || ''}\x1f${s.node_name || ''}\x1f${s.node_id || ''}\x1f${s.group || ''}\x1f${s.pending ? 1 : 0}\x1f${s.tmuxName || ''}\x1f${s.stale ? 1 : 0}\x1f${s.state || ''}\x1f${s.hits || 0}\x1f${s.snippet || ''}\x1f${s.pending ? (pendingRowRunning(s) ? 1 : 0) : 0}`;
    sessionSignatures.set(s.uid, base);
  }
  const meta = a ? agentMeta(s.uid, a) : itemMeta(s);
  const snippet = sidebarRowSnippet(s, a);
  // An interrupt or an idle turn can change the badge without changing
  // the title, rounded size, unread count or displayed timestamps.
  const status = a ? `${a.id || ''}\x1f${a.title || ''}\x1f${a.active ? 1 : 0}\x1f${a.hits || 0}\x1f${a.snippet || ''}`
    : !s.pending && S.live.has(s.uid) ? sessionTurn(s.uid) : '';
  const selected = S.sel === s.uid && (a ? S.agent === a.id : !S.agent) ? 1 : 0;
  const pickState = S.picking ? (picked?.has(s.uid) ? 2 : 1) : 0;
  const signature = `${base}\x1e${status}\x1e${r.depth || 0}\x1f${r.kids || 0}\x1f${r.closed ? 1 : 0}\x1f${r.inactive || 0}\x1f${r.busy ? 1 : 0}\x1f${r.matchingChildren ? 1 : 0}\x1f${meta}\x1f${snippet}\x1f${S.view}\x1f${S.nestAttachUids.includes(s.uid) ? 1 : 0}\x1f${S.term}\x1f${S.opts.case ? 1 : 0}${S.opts.word ? 1 : 0}${S.opts.regex ? 1 : 0}${S.opts.mode || ''}\x1f${S.opts.regex ? regexResultRevision : 0}\x1f${selected}\x1f${S.starBusy.has(s.uid) ? 1 : 0}\x1f${S.live.has(s.uid) ? 1 : 0}\x1f${S.liveTmux.has(s.uid) ? 1 : 0}\x1f${pickState}`;
  const structure = `${a ? 1 : 0}\x1f${S.view}\x1f${S.term ? 1 : 0}\x1f${r.depth || 0}\x1f${r.kids || r.inactive ? 1 : 0}\x1f${s.pending ? 1 : 0}\x1f${snippet ? 1 : 0}\x1f${s.source || ''}`;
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
  it._nestRow = r;
  syncRowPickBox(it, s);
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

