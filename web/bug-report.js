'use strict';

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
    const missing = agentStartUnavailable(input.value, bugReportNode());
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
  const label = SOURCES[worker?.source]?.name || '处理';
  const where = worker?.node_name ? `到 ${worker.node_name}` : '';
  const body = worker ? `${report} 已保存${where}，${label} 处理会话正在启动` : `${report} ${reportType === 'feature' ? '需求' : '诊断'}已保存`;
  const dismiss = () => {
    clearTimeout(bugReportToastTimer);
    toast.classList.add('hidden');
  };
  const open = worker ? el('button', 'btn primary', '打开') : null;
  if (open) {
    open.type = 'button';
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
  }
  const ignore = el('button', 'btn', '忽略');
  ignore.type = 'button';
  ignore.title = worker ? '关闭通知，处理会话继续运行' : '关闭通知';
  ignore.onclick = dismiss;
  fillAppFloat(toast, {title: '报告已提交', body, actions: [ignore, open]});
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

const closeBugReportAttachMenu = bindTermAttachPicker({
  button: $('#bug-report-add'), menu: $('#bug-report-attach-menu'), fileInput: $('#bug-report-file'),
  outsideRoot: $('#bug-report-dialog'), pickerSelector: '#bug-report-dialog .attach-picker',
  pasteTarget: $('#bug-report-form'), dropZone: $('#bug-report-form'), addFiles: addBugReportFiles,
  onClose: () => $('#bug-report-form .report-composer').style.removeProperty('padding-top'),
  onToggle: open => {
    const row = $('#bug-report-form .report-composer');
    if (!open) row.style.removeProperty('padding-top');
    else { row.style.paddingTop = `${$('#bug-report-attach-menu').offsetHeight + 7}px`; $('#bug-report-add').scrollIntoView({block: 'nearest'}); }
  },
});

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
  void ConversationUI.ensureVoiceInput();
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
  ConversationUI.submitOnEnter(e, () => $('#bug-report-form').requestSubmit());
});
window.addEventListener('resize', () => {
  if ($('#bug-report-dialog').open) autoGrow($('#bug-report-description'));
});
bindDialogBackdropClose($('#bug-report-dialog'));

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
