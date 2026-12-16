'use strict';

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
const COMPOSER_HISTORY_CACHE_MAX = 64;
const composerHydrations = new Map();
let composerDraftWrites = Promise.resolve();
const composerSaveQueues = new WeakMap();
const activeComposerSaves = new Set();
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
      refreshComposerDraft(composerDraftOwner(uid)); syncComposerUnloadProtection(); syncComposerRecoveryTimer();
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
  if (SdkView.pane) void CodexSdkCompose.follow(SdkView.active, true);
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
      let retriedGateway = false;
      while (composerPendingSaves.has(draft)) {
        const pending = composerPendingSaves.get(draft);
        if (pending.pause) {
          await pending.pause.wait;
          if (composerPendingSaves.get(draft) !== pending) continue;
        }
        composerPendingSaves.delete(draft);
        for (let conflicts = 0; ; ) {
          const {data, status} = await post('api/session/conversation',
            {uid:pending.uid, revision:draft.revision, value:pending.value},
            {timeoutMs:12000, includeStatus:true});
          if (data.reload) throw new Error(data.error || '页面已更新，请重新加载后再提交');
          if (!retriedGateway && (status === 502 || status === 504)) {
            // Retry the draft CAS, which is a no-op if the lost reply was for
            // this same saved value. A waiting Send can then proceed once.
            retriedGateway = true;
            if (!composerPendingSaves.has(draft)) continue;
            break;
          }
          if (data.code === 'draft_revision' && conflicts < 2) {
            // Use the current target's revision, even if a rollout rebind
            // moved the editor to a draft with a lower revision.
            const row = await readServerComposerDraft(pending.uid);
            draft.revision = row.revision;
            conflicts++;
            continue;
          }
          if (data.error) throw new Error(data.error);
          draft.revision=data.draft.revision;draft.savedVersion=pending.version;draft.storageError='';
          break;
        }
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
      composerSaving.delete(draft);syncComposerUnloadProtection();syncComposerRecoveryTimer();
      const owner = composerDraftOwner(uid);
      if (owner === BUG_REPORT_DRAFT_UID) {
        renderSavedComposerInputs($('#bug-report-items'), draft);
      } else if (composerDraftOwner(composerUid) === owner) {
        renderSavedComposerInputs($('#compose-items'), draft);
      }
    }
  })();
  composerSaveQueues.set(draft, task);
  activeComposerSaves.add(task);
  composerDraftWrites = Promise.all([...activeComposerSaves]);
  task.finally(() => {
    if (composerSaveQueues.get(draft) === task) composerSaveQueues.delete(draft);
    activeComposerSaves.delete(task);
  });
  return task;
}
// Retry storage, never SEND: keep unsaved text/Files in memory until the
// transport recovers, including a report dialog whose first read failed.
let composerRecoveryBusy = false;
let composerRecoveryTimer = 0;
function composerNeedsRecovery() {
  for (const [uid, draft] of composerDrafts) {
    if (draft.storageError && !draft.handedOffSession && conversationDraftEnabled(uid)) return true;
    for (const attachment of draft.attachments) {
      if (attachment.status === 'failed' && Number.isFinite(attachment.uploadRetryAt)
          && attachment.file instanceof Blob) return true;
    }
  }
  return false;
}
function syncComposerRecoveryTimer() {
  const needed = composerNeedsRecovery();
  if (needed && !composerRecoveryTimer) {
    composerRecoveryTimer = setInterval(recoverComposerDrafts, 3000);
  } else if (!needed && composerRecoveryTimer) {
    clearInterval(composerRecoveryTimer);
    composerRecoveryTimer = 0;
  }
}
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
  } finally {
    composerRecoveryBusy = false;
    syncComposerRecoveryTimer();
  }
}
addEventListener('online', () => { syncComposerRecoveryTimer(); void recoverComposerDrafts(); });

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
      composerInputHistoryCache.delete(uid);
      composerInputHistoryCache.set(uid, cached);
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
      composerInputHistoryCache.delete(uid);
      composerInputHistoryCache.set(uid, {
        stamp: resultStamp, items: items.map(item => ({ ...item })),
      });
      while (composerInputHistoryCache.size > COMPOSER_HISTORY_CACHE_MAX) {
        composerInputHistoryCache.delete(composerInputHistoryCache.keys().next().value);
      }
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
    composerUid = null;
    $('#composer').classList.add('hidden');
    $('#conversation-status')?.classList.add('hidden');
    if (typeof syncConversationStatusClass === 'function') syncConversationStatusClass();
    syncComposerCheckTimer();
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
  if (typeof syncConversationStatusClass === 'function') syncConversationStatusClass();
  const first = typeof sessionTerminalFirst === 'function' && sessionTerminalFirst(S.sel);
  $('#right')?.classList.toggle('shell-session', !!shell);
  $('#right')?.classList.toggle('terminal-first', !!first);
  switchComposerDraft(show && !S.agent ? S.sel : null);
  if (show) {
    void ConversationUI.ensureVoiceInput();
    syncComposerMode();
    renderComposerInputStatus();
  }
  syncComposerCheckTimer();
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
  syncComposerCheckTimer();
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
      || SessionContentView.kind || !takenOver(uid) || !$('#composer').getClientRects().length) return;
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
function composerCheckNeeded() {
  return Boolean(composerCheckPoll && composerUid && conversationSendEnabled()
    && !document.hidden && !SessionDockNetwork.paused && !SessionContentView.kind
    && takenOver(composerUid));
}
function syncComposerCheckTimer() {
  if (!composerCheckNeeded()) {
    clearTimeout(composerCheckTimer);
    composerCheckTimer = 0;
    composerCheckDue = 0;
    return;
  }
  if (!composerCheckTimer) armComposerChecks();
}
function armComposerChecks() {
  clearTimeout(composerCheckTimer);
  if (!composerCheckNeeded()) {
    composerCheckTimer = 0;
    composerCheckDue = 0;
    return;
  }
  composerCheckDue = performance.now() + composerCheckDelay;
  composerCheckTimer = setTimeout(() => {
    composerCheckTimer = 0;
    composerCheckPoll?.();
    armComposerChecks();
  }, composerCheckDelay);
}
function composerChecksFast() {
  composerCheckDelay = COMPOSER_CHECK_MS;
  if (!composerCheckNeeded()) { syncComposerCheckTimer(); return; }
  if (!composerCheckTimer || composerCheckDue - performance.now() > COMPOSER_CHECK_MS) armComposerChecks();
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
  syncComposerCheckTimer();
  for (const type of ['input', 'focus', 'keydown']) $('#cinput').addEventListener(type, composerChecksFast);
  addEventListener('focus', composerChecksFast);
  addEventListener('sessiondock-network-resumed', composerChecksFast);
  document.addEventListener('visibilitychange', () => {
    if (document.hidden) syncComposerCheckTimer();
    else composerChecksFast();
  });
  // Parent layout can hide the composer without changing its own classes.
  // Resume immediately on terminal/split toggles that reveal the input.
  let wasVisible = false;
  const visibility = new ResizeObserver(() => {
    const visible = !!$('#composer').getClientRects().length;
    const resumed = visible && !wasVisible;
    wasVisible = visible;
    syncComposerCheckTimer();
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
      } catch (error){draft.storageError=error.message || String(error);syncComposerRecoveryTimer();renderComposerItems();}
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
    const settled = job.catch(() => {}).finally(() => {
      if (consolePasteJobs.get(name) === settled) consolePasteJobs.delete(name);
    });
    consolePasteJobs.set(name, settled);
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
  } finally {delete attachment.cancelUpload; syncComposerRecoveryTimer(); render();}
}

let COMPOSER_UPLOAD_STALL_MS = 30000;
const COMPOSER_UPLOAD_CHUNK_BYTES = 2 * 1024 * 1024;
const COMPOSER_UPLOAD_LANES = 2;
const composerUploadLanes = new WeakMap();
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
  pumpComposerUploads(draft, lane);
  return attachment.staging;
}
function pumpComposerUploads(draft, lane) {
  while (lane.active < COMPOSER_UPLOAD_LANES && lane.queue.length) {
    lane.active++;
    lane.queue.shift()().finally(() => {
      lane.active--;
      pumpComposerUploads(draft, lane);
      if (lane.active === 0 && !lane.queue.length && composerUploadLanes.get(draft) === lane) {
        composerUploadLanes.delete(draft);
      }
    });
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

const closeAttachMenu = bindTermAttachPicker({
  button: $('#cadd'), menu: $('#attach-menu'), fileInput: $('#cfile'),
  outsideRoot: document, pickerSelector: '.attach-picker',
  pasteTarget: $('#cinput'), dropZone: $('#composer'), addFiles: addComposerFiles,
  beforeOpen: closeComposerHistory,
  onAction: type => {
    if (type !== 'quote') return false;
    addComposerQuote(lastMessageSelectionUid === composerUid ? lastMessageSelection : '');
    lastMessageSelection = ''; lastMessageSelectionUid = null;
    return true;
  },
});
document.addEventListener('click', e => {
  if (!e.target.closest('.composer-input-wrap')) closeComposerHistory();
});
let selectionChangeTimer = 0;
document.addEventListener('selectionchange', () => {
  clearTimeout(selectionChangeTimer);
  selectionChangeTimer = setTimeout(() => {
    selectionChangeTimer = 0;
    const selection = getSelection();
    if (!selection || selection.isCollapsed || !selection.anchorNode || !selection.focusNode) return;
    const messages = $('#msgs');
    if (messages?.contains(selection.anchorNode) && messages.contains(selection.focusNode)) {
      lastMessageSelection = selection.toString().trim().slice(0, 16000);
      lastMessageSelectionUid = S.sel;
    }
  }, 120);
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
