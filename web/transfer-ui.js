'use strict';

/** Migration selects native histories; display parents may remain on other nodes. */
function transferUnsupported(nodeId) {
  // Older nodes omit this flag. Local Codex cloning is a different capability.
  return HUB_MODE && nodeCapabilities(nodeId).session_transfer === false;
}
function transferUnavailableReason(uid) {
  if (sessionTransferFrozen(uid)) return transferFrozenReason;
  if (!uid || uid.startsWith('tmux:')) return '此会话尚无可迁移的原生记录。';
  return transferUnsupported(nodeOf(uid)) ? '源机器不支持迁移会话树。' : '';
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
    const unavailable = node.online === false || node.enabled === false ? '不可用'
      : transferUnsupported(node.id) ? '不支持迁移' : '';
    option.type = 'button'; option.className = 'new-model-option'; option.tabIndex = -1;
    option.value = node.id; option.dataset.value = node.id; option.setAttribute('role', 'option');
    option.disabled = !!unavailable && node.id !== sourceId;
    const name = document.createElement('span'); name.textContent = node.name + (unavailable ? ' · ' + unavailable : '');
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
    const group = groups.get(key) || {member, aliases:new Set(), required:new Set(), cwds:new Set(), parents:[], selectable:true, disabled_reason:''};
    if (member.uid === S.sel || (visible.has(member.uid) && !visible.has(group.member.uid))) group.member = member;
    for (const uid of member.member_uids || [member.uid]) group.aliases.add(uid);
    for (const uid of member.required_uids || [member.uid]) group.required.add(uid);
    if (member.cwd?.startsWith('/')) group.cwds.add(member.cwd);
    if (member.parent_uid) group.parents.push(member.parent_uid);
    group.selectable &&= member.selectable !== false;
    if (!group.disabled_reason && member.disabled_reason) group.disabled_reason = member.disabled_reason;
    groups.set(key, group);
  }
  const owners = new Map([...groups.values()].flatMap(group => [...group.aliases].map(uid => [uid, group.member.uid])));
  return [...groups.values()].map(group => ({...group.member,
    selectable:group.selectable, disabled_reason:group.member.disabled_reason || group.disabled_reason,
    member_uids:[...group.aliases], required_uids:[...group.required], cwds:[...group.cwds],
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
    if (transferUnsupported(sourceId)) return '源机器不支持迁移会话树。';
    if (crossMachine()) {
      if (transferUnsupported(target.value)) return '目标机器不支持迁移会话树。';
      if (SessionDockCapabilities.config[mode() === 'move' ? 'session_move_remote' : 'session_clone_remote'] !== true) return '跨机器传输尚未接入。';
      return '';
    }
    if (mode() === 'move') return '移动需要选择另一台机器。';
    return '';
  };
  const skippedSourceNotice = () => {
    if (!tree || resumed || operationStarted || checkingDirectories) return '';
    let total = 0, running = 0, missingDir = 0, dependency = 0, other = 0;
    for (const member of tree.sessions) {
      if (nodeOf(member.uid) !== sourceId || selectable(member)) continue;
      const why = member.disabled_reason || '';
      if (why === '此来源尚不支持迁移' || why.startsWith('统一会话投影只读')) continue;
      total++;
      if (why === '会话正在运行，请先停止' || why.startsWith('Codex 原生线程尚未卸载')) running++;
      else if (!why && directoryIssues.has(member.uid)) missingDir++;
      else if (why === '原生历史依赖当前不可迁移') dependency++;
      else other++;
    }
    if (!total) return '';
    const parts = [];
    if (running) parts.push(`${running} 个正在运行`);
    if (missingDir) parts.push(`${missingDir} 个目标缺少工作目录`);
    if (dependency) parts.push(`${dependency} 个受原生依赖影响`);
    if (other && parts.length) parts.push(`${other} 个其他原因`);
    return `源机器有 ${total} 个会话暂不可迁移${parts.length ? `（${parts.join('，')}）` : ''}，本次不会迁移。`;
  };
  const renderSelection = () => {
    const reason = blockedReason();
    notice.textContent = [reason, checkingDirectories ? '正在核验目标工作目录…' : directoryNotice, skippedSourceNotice(), operationStarted && (backgroundAccepted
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
let transferFrozenUiTimer = 0, transferTasksUiTimer = 0;
async function refreshTransferFrozen(invalidated = false) {
  if (SessionDockNetwork.paused) return;
  if (!invalidated && transferFrozenAt && Date.now() - transferFrozenAt < 1000) return;
  if (transferFrozenLoading) {
    transferFrozenPending ||= invalidated;
    return;
  }
  clearTimeout(transferFrozenUiTimer); transferFrozenUiTimer = 0;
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
      void refreshTransferFrozen(true);
    }
  }
}
async function refreshTransferTasks(refreshFreeze = true) {
  if (refreshFreeze) void refreshTransferFrozen(true);
  if (!HUB_MODE || transferTasksLoading || SessionDockNetwork.paused) return;
  clearTimeout(transferTasksUiTimer); transferTasksUiTimer = 0;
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
addEventListener('sessiondock-ui-sessions', () => {
  clearTimeout(transferFrozenUiTimer);
  transferFrozenUiTimer = setTimeout(() => { transferFrozenUiTimer = 0; void refreshTransferFrozen(true); }, 200);
});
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
  addEventListener('sessiondock-ui-sessions', () => {
    clearTimeout(transferTasksUiTimer);
    transferTasksUiTimer = setTimeout(() => { transferTasksUiTimer = 0; void refreshTransferTasks(false); }, 200);
  });
  addEventListener('sessiondock-network-resumed', () => refreshTransferTasks(false));
}

function treeDeleteUnavailable(row) {
  if (sessionTransferFrozen(row?.uid)) return transferFrozenReason;
  const config = SessionDockCapabilities.config;
  const cap = HUB_MODE ? nodeCapabilities(row?.node_id || nodeOf(row?.uid)) : config;
  if (config.session_delete_tree !== true || cap.session_delete_tree === false) return '此节点尚未启用删除会话树。';
  const sources = cap.session_delete_tree_sources ?? config.session_delete_tree_sources;
  const allowedSources = Array.isArray(sources) ? sources : ['claude', 'codex', 'grok', 'droid'];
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

bootApp();
