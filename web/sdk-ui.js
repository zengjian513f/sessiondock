'use strict';

// Source-neutral SDK view contract. Providers own snapshots, status semantics,
// settings and protocol actions; history uses the ordinary conversation cache.
const SdkUI = {
  historyViews: new Map(),
  processChoiceVersion: 0,
  characterCount: (() => {
    const cache = new Map();
    const STREAM_SLOTS = 8;
    const streams = Array.from({length: STREAM_SLOTS}, () => ({text: '', count: 0}));
    let streamCursor = 0;
    const countRange = (str, start) => {
      let count = 0;
      for (let i = start; i < str.length; i++) {
        const code = str.charCodeAt(i);
        if (code >= 0xD800 && code <= 0xDBFF && i + 1 < str.length) {
          const next = str.charCodeAt(i + 1);
          if (next >= 0xDC00 && next <= 0xDFFF) i++;
        }
        count++;
      }
      return count;
    };
    return function characterCount(text) {
      if (typeof text !== 'string') {
        let count = 0;
        for (const _ of text) count++;
        return count;
      }
      const cached = cache.get(text);
      if (cached !== undefined) return cached;
      let bestSlot = null, bestLen = 0;
      for (let i = 0; i < STREAM_SLOTS; i++) {
        const slot = streams[i], prevLen = slot.text.length;
        if (prevLen > bestLen && text.length > prevLen
            && (slot.text.charCodeAt(prevLen - 1) & 0xFC00) !== 0xD800
            && text.startsWith(slot.text)) {
          bestSlot = slot;
          bestLen = prevLen;
        }
      }
      const count = bestSlot ? bestSlot.count + countRange(text, bestLen) : countRange(text, 0);
      if (bestSlot) {
        bestSlot.text = text;
        bestSlot.count = count;
      } else {
        streams[streamCursor] = {text, count};
        streamCursor = (streamCursor + 1) & (STREAM_SLOTS - 1);
      }
      if (text.length <= 262144) {
        if (cache.size >= 64) cache.delete(cache.keys().next().value);
        cache.set(text, count);
      }
      return count;
    };
  })(),
  recordedTurnOutcome(view, activity, {idle, completed = false}) {
    if (activity?.state === 'aborted') return 'interrupted';
    if (activity?.state === 'failed') return 'failed';
    if (completed) return 'completed';
    if (idle && view.historyData?.activity?.state === 'working' && !S.liveWorking.has(view.uid)
        && cache.get(viewKey(view.uid, view.agent))?.cli?.instance?.busy !== true) return 'incomplete';
    return '';
  },
  evictHistoryView(key) {
    const retained = this.historyViews.get(key);
    if (!retained) return;
    this.historyViews.delete(key);
    if (typeof disposeMessageObservers === 'function') disposeMessageObservers(retained.node);
  },
  retainHistory(view) {
    if (!view.history?._sdkPlan) return;
    const key = viewKey(view.uid, view.agent), entry = cache.get(key);
    if (!entry) return;
    view.history._pendingMessageBatches = new Set();
    for (const record of view.operationRecords.values()) record.remove();
    this.historyViews.delete(key);
    const state = searchExpansionStates.get(view.box);
    const searchExpansion = state && {key: state.key,
      opened: new Set([...state.opened].filter(node => view.history.contains(node)))};
    const bytes = +entry.bytes || 0;
    this.historyViews.set(key, {entry, bytes, node: view.history, searchExpansion});
    // Keep only a few recently viewed DOM trees, respecting CACHE_MAX_BYTES so
    // detached DOM nodes do not pin evicted history entries in memory.
    const maxBytes = Number.isFinite(CACHE_MAX_BYTES)
      ? Math.min(CACHE_MAX_BYTES, 64 * 1024 * 1024) : 64 * 1024 * 1024;
    let totalBytes = 0;
    for (const item of this.historyViews.values()) totalBytes += item.bytes;
    while (this.historyViews.size > 4 || (this.historyViews.size > 1 && totalBytes > maxBytes)) {
      const oldestKey = this.historyViews.keys().next().value;
      const oldest = this.historyViews.get(oldestKey);
      this.evictHistoryView(oldestKey);
      totalBytes -= oldest?.bytes || 0;
    }
  },
  reconnectEvents(view) {
    if (!view.pane || view.readOnly || !view.es
        || view.uid !== S.sel || view.agent !== S.agent) return;
    clearTimeout(view.reconnectTimer);
    view.es.close();
    view.es = null;
    view.setConnected(false);
    view.setNotice('载入中', 'connecting');
    // Only replace the browser subscription; do not add an SDK open request,
    // clear live output, or replay an input whose outcome is unknown.
    view.connectEvents(view.generation);
  },
  titleRenameView(heading) {
    const view = SdkView.active;
    return heading?.dataset.uid === S.sel && SessionContentView.kind === 'sdk'
      && view.uid === S.sel && !view.agent && view.connected && !view.readOnly
      && (view === CodexSdkView || view.capabilities?.rename === true) ? view : null;
  },
  syncTitleRename(heading = document.querySelector('#detail > .dhead')) {
    let title = heading?.querySelector('#a-session-title');
    if (!title) return;
    const editable = !!this.titleRenameView(heading);
    if (editable !== (title.tagName === 'BUTTON')) {
      const next = document.createElement(editable ? 'button' : 'span');
      next.id = title.id;
      next.textContent = title.textContent;
      if (editable) {
        next.type = 'button';
        next.className = 'session-title-edit';
        next.setAttribute('aria-label', '重命名会话');
        next.title = '重命名会话';
        next.onclick = () => this.renameTitle(heading);
      }
      title.replaceWith(next);
      title = next;
    }
    if (editable) title.disabled = !!this.titleRenamePending;
  },
  async renameTitle(heading) {
    const view = this.titleRenameView(heading);
    if (!view || this.titleRenamePending) return;
    this.titleRenamePending = true;
    this.syncTitleRename(heading);
    try {
      if (view === CodexSdkView) await CodexSdkActions.command(view, '/rename', {preserveDraft: true});
      else await NativeSdkControls.rename(view, null, '');
    } finally {
      this.titleRenamePending = false;
      this.syncTitleRename();
    }
  },
  actionDialog: null,
  closeActionDialog() {
    this.actionDialog?.close();
    this.actionDialog?.remove();
    this.actionDialog = null;
  },
  form(title, note, ok) {
    this.actionDialog?.remove();
    const dialog = document.createElement('dialog');
    dialog.className = 'app-dialog';
    dialog.id = 'sdk-action-dialog';
    const form = document.createElement('form');
    form.className = 'report-form';
    form.innerHTML = '<div class="modal-head"><div><h2></h2></div><button type="button" class="modal-close" aria-label="关闭">×</button></div>'
      + '<p class="continue-session-reference"></p><div class="sdk-action-fields"></div>'
      + '<div class="app-popup-message" role="status"></div><div class="modal-actions">'
      + '<button type="button" class="btn" data-action="cancel">取消</button>'
      + '<button type="submit" class="btn primary" data-action="submit"></button></div>';
    form.querySelector('h2').textContent = title;
    form.querySelector('p').textContent = note;
    form.querySelector('[data-action="submit"]').textContent = ok;
    dialog.setAttribute('aria-label', title);
    dialog.append(form);
    document.body.append(dialog);
    this.actionDialog = dialog;
    dialog.showModal();
    let finish;
    const answer = new Promise(resolve => { finish = resolve; });
    dialog.addEventListener('close', () => { finish(null); dialog.remove(); if (this.actionDialog === dialog) this.actionDialog = null; });
    form.querySelector('.modal-close').onclick = form.querySelector('[data-action="cancel"]').onclick = () => dialog.close();
    return {dialog, form, fields: form.querySelector('.sdk-action-fields'), error: form.querySelector('[role="status"]'),
      answer, finish: value => { finish(value); dialog.close(); }};
  },
  async openFork(view, response) {
    const sourceUid = view.uid, sourceAgent = view.agent;
    if (response.session) T.sdkSessions = [...T.sdkSessions.filter(row => row.uid !== response.uid), response.session];
    SdkView.selectMode(response.uid, null, 'sdk');
    if (!response.session?.sdk_pending || sourceUid.startsWith('kiro:')) await loadSessions(true, true);
    if (!sourceAgent && S.sessions.some(row => row.uid === sourceUid && row.fork_parent))
      await setForkParentVisibility([sourceUid], true);
    await loadSessions(true, true);
    await openSession(response.uid);
  },
  async restoreInput(view, text) {
    const generation = view.generation;
    await CodexSdkCompose.states.get(view)?.ready;
    if (!view.current(generation)) return;
    const input = view.input;
    if (!input) return;
    if (input.value.trim() && input.value !== text) input.value += '\n\n' + text;
    else input.value = text;
    view.fitInput(); CodexSdkCompose.input(view); input.focus();
    if (CodexSdkCompose.states.get(view)?.draft) await persistComposerDraft(view.uid);
  },
  assistantForkTarget(view, node, busy) {
    const {nextUser, hasGap} = this.nextUserBubble(view, node);
    if (hasGap) {
      view.setFeedback('此回复后存在折叠的历史缺口；请先展开紧随其后的历史记录再创建分支。', true);
      return null;
    }
    if (!nextUser && busy) {
      view.setFeedback('当前回合尚未结束；请等待回复完成后再创建分支。', true);
      return null;
    }
    return {nextUser};
  },
  async renameSession(view, {argument, source, promptNote, initialTitle, unsupported = false, send, beforeRefresh, afterRefresh, rethrow = false}) {
    const uid = view.uid, generation = view.generation, requestId = crypto.randomUUID();
    const current = () => view.current(generation) && view.uid === uid;
    const audit = (phase, data = {}) => browserAuditEvent('sdk.rename.' + phase, {source, ...data}, {uid, requestId});
    audit('invoked', {dialog: !argument});
    if (unsupported) {
      view.setFeedback('当前原生机器接口尚未提供改名；输入已保留。', true);
      audit('finished', {outcome: 'unsupported'});
      return false;
    }
    try {
      let title = argument;
      if (!title) {
        const modal = this.form('重命名会话', promptNote, '保存');
        const field = document.createElement('input');
        field.className = 'new-model-search'; field.setAttribute('aria-label', '会话名称'); field.required = true;
        field.value = initialTitle || '';
        modal.fields.append(field);
        modal.form.onsubmit = event => { event.preventDefault(); if (field.value.trim()) modal.finish(field.value.trim()); };
        field.focus(); field.select();
        title = await modal.answer;
      }
      if (!title || !current()) { audit('finished', {outcome: title ? 'session_changed' : 'cancelled'}); return false; }
      audit('requested', {title_length: title.length});
      await send(title, requestId);
      audit('finished', {outcome: 'succeeded'});
      if (current()) {
        this.logOperation(view, '会话已重命名。');
        await beforeRefresh?.();
      }
      await loadTermList(true);
      await loadSessions(true, true);
      afterRefresh?.(current);
      return true;
    } catch (error) {
      audit('finished', {outcome: 'failed'});
      if (rethrow) throw error;
      if (current()) view.setFeedback(`改名失败：${error.message}`, true);
      return false;
    }
  },
  mount(view, {name, readOnly, historyReady, settings, refreshModels}) {
    view.backgroundTasks = null;
    const pane = view.pane;
    pane.setAttribute('aria-label', `${name} SDK`);
    pane.classList.add('sdk-pane');
    pane.innerHTML = `<div class="sdk-view">
      <div class="msgs sdk-msgs" aria-live="polite"><div class="sdk-history"></div><div class="sdk-live"></div><div class="sdk-queue"></div></div>
      <div id="sdk-composer">
        <div class="sdk-status-row">
          <button class="sdk-status" data-state="${readOnly ? 'idle' : 'connecting'}" type="button" disabled><span role="status" aria-live="polite">${readOnly ? '未运行' : '载入中'}</span><span class="sdk-turn-metric" aria-hidden="true" hidden></span></button>
          <div class="new-model-menu sdk-toolbar-menu sdk-status-menu" id="sdk-status-menu" popover="auto" role="dialog" aria-label="完整状态"></div>
          <div class="sdk-gauges" aria-label="用量"></div>
          <div class="sdk-options"><div class="sdk-pickers">
            <div class="new-effort sdk-model sdk-model-fit" title="模型" hidden>
              <span class="visually-hidden">模型</span><select id="sdk-model" aria-label="模型"></select>
              <button type="button" id="sdk-model-pick" class="new-pick sdk-model-pick" aria-label="模型" aria-haspopup="listbox" aria-expanded="false" aria-controls="sdk-model-menu" hidden><span></span><i aria-hidden="true">⌄</i></button>
              <div id="sdk-model-menu" class="new-model-menu model-options-menu" popover="auto">
                <input id="sdk-model-search" class="new-model-search" type="search" placeholder="搜索模型" aria-label="搜索模型" autocomplete="off" spellcheck="false" aria-controls="sdk-model-options">
                <div id="sdk-model-options" class="new-model-options" role="listbox" aria-label="模型" tabindex="-1"></div>
                ${refreshModels ? `<div class="sdk-model-menu-footer">
                  <span class="sdk-model-refresh-status" role="status"></span>
                  <button type="button" class="new-model-refresh sdk-model-refresh">
                    ${uiIcon('refresh')}<span>刷新模型列表</span>
                  </button>
                </div>` : ''}
              </div>
            </div>
            <label class="new-effort sdk-effort" title="推理强度" hidden><span class="visually-hidden">推理强度</span><select id="sdk-effort" aria-label="推理强度"></select></label>
            <button class="btn" id="sdk-more" type="button" title="更多设置与操作" aria-label="会话操作" aria-expanded="false" aria-controls="sdk-more-menu">⋯</button>
            <div class="new-model-menu sdk-toolbar-menu" id="sdk-more-menu" popover="auto" aria-label="会话操作"></div>
          </div></div>
        </div>
        <div class="sdk-input-feedback" role="status" hidden></div>
        ${view.uid.startsWith('agy:') ? '<div class="sdk-input-feedback" data-agy-next-launch hidden><span role="status"></span> <button class="btn" type="button" data-agy-restore-settings hidden>沿用当前设置</button></div>' : ''}
        <div class="composer-row">
          <div class="composer-input-wrap"><textarea id="sdk-input" rows="1" enterkeyhint="enter" aria-label="消息" placeholder="通过 ${esc(name)} SDK 发送"></textarea></div>
          <div class="cbtns"><button class="btn composer-icon-btn" id="sdk-stop" type="button" hidden title="中断当前回合">${uiIcon('stop')}<span class="visually-hidden">停止</span></button><button class="btn go composer-icon-btn" id="sdk-send" type="button" data-send-mode="send" title="发送消息">${uiIcon('send')}<span class="visually-hidden">发送</span></button></div>
        </div>
      </div></div>`;
    view.box = pane.querySelector('.sdk-msgs');
    view.reconnecting = false;
    view.stopRequest = null;
    view.operationRecords = new Map();
    // Same notion of an active turn as the send button (paintSend).
    view.box._followLive = () => !!(view.uid?.startsWith('codex:') ? view.turn : view.running);
    watchBottom(view.box);
    view.history = pane.querySelector('.sdk-history');
    const key = viewKey(view.uid, view.agent), retained = this.historyViews.get(key);
    this.historyViews.delete(key);
    if (retained && cache.get(key) === retained.entry) {
      view.history.replaceWith(retained.node);
      view.history = retained.node;
      const searchKey = searchHighlightKey();
      if (view.history._searchHighlightKey !== searchKey) clearSearchAnnotations(view.history);
      else {
        hasActiveSearchMarks ||= Boolean(view.history.querySelector('mark'));
        hasActiveSearchHashits ||= Boolean(view.history.querySelector('.hashit'));
      }
      if (retained.searchExpansion?.key === searchKey) searchExpansionStates.set(view.box, retained.searchExpansion);
      // Gap controls carry request/generation state. Recreate just that slot
      // so a cancelled page cannot leave the reentered view's button disabled.
      for (const entry of view.history._sdkPlan.entries) if (entry.plan.gap) entry.node.remove();
      for (const paint of view.history._pendingMessageBatches) setTimeout(paint, 0);
      delete view.history._pendingMessageBatches;
      // Optional decoration may have been interrupted while this view left.
      paintSyntax(view.history);
      renderFormulae(view.history);
    }
    if (historyReady && !view.history._sdkPlan) view.history.innerHTML = '<div class="spin">正在读取会话…</div>';
    view.processChoices = view.history._sdkProcessChoices ||= new Map();
    view.live = pane.querySelector('.sdk-live');
    this.paintOperationLog(view);
    view.toolGroupNodes = new Map();
    view.notice = pane.querySelector('.sdk-status');
    view.input = pane.querySelector('#sdk-input');
    pane.querySelector('#sdk-composer').hidden = false;
    view.input.disabled = true;
    pane.querySelector('#sdk-send').disabled = true;
    view.input.oninput = () => { view.fitInput(); CodexSdkCompose.input(view); };
    view.input.onfocus = () => {
      const reason = this.sendUnavailable(view);
      if (reason && !pane.querySelector('.sdk-input-feedback').textContent) view.setFeedback(reason, false, true);
    };
    view.input.onblur = event => PathCompletion.close(event.currentTarget);
    view.input.onkeydown = event => {
      if (PathCompletion.key(view.input, event, () => view.uid)) return;
      if (this.canSteer(view) && event.key === 'Enter' && event.ctrlKey && !event.shiftKey && !event.isComposing) {
        event.preventDefault(); void view.send('steer'); return;
      }
      ConversationUI.submitOnEnter(event, () => view.send());
    };
    pane.querySelector('#sdk-send').onclick = () => view.send();
    pane.querySelector('#sdk-stop').onclick = () => view.interrupt();
    // Match the conversation editor: clicking SEND must not leave focus on a
    // disabled button while the request is pending.
    pane.querySelector('#sdk-send').onmousedown = event => event.preventDefault();
    view.voiceInput?.destroy();
    view.voiceInput = ConversationUI.mountVoiceInput(view.input, pane.querySelector('.cbtns'), {
      beforeElement: pane.querySelector('#sdk-stop') || pane.querySelector('#sdk-send'),
      getUid: () => view.uid || '',
    });
    this.bindSteerSend(view);
    this.bindModelPicker(view, refreshModels);
    queueMicrotask(() => { if (typeof paintTransferFreezeControls === 'function') paintTransferFreezeControls(); });
    for (const kind of ['model', 'effort']) {
      pane.querySelector(`#sdk-${kind}`).onchange = async event => {
        const generation = view.generation, value = event.target.value;
        if (!value && !(kind === 'effort' && event.target.selectedOptions[0]?.disabled === false)) return;
        try { await settings(view, {[kind]: value}); }
        catch (error) { if (view.current(generation)) view.setFeedback(`设置失败：${error.message}`, true); }
      };
    }
  },

  agyEffortLabel(value, fallback = value) {
    return value === 'xhigh' ? 'Extra' : fallback;
  },

  agyModelCatalog(catalog) {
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
  },

  nativeSdkModelCatalog(raw, source) {
    const options = raw?.configOptions || [];
    const choices = Array.isArray(raw) ? raw : raw?.data || raw?.models?.availableModels || raw?.models
      || options.find(option => option.id === 'model')?.options || [];
    const models = (Array.isArray(choices) ? choices : []).map(model => typeof model === 'string' ? {id: model, name: model} : {
      ...model, id: model.id || model.modelId || model.value || model.model,
      name: model.displayName || model.name || model.id || model.value,
      efforts: model.efforts || model.supportedEffortLevels || model.variants
        || model._meta?.reasoningEfforts?.map(option => typeof option === 'string' ? option : option.value || option.id)
        || options.find(option => option.id === 'reasoning_effort')?.options?.map(option => option.value),
    }).filter(model => model.id && !model.hidden);
    const catalog = {models, efforts: [...new Set(models.flatMap(model => model.efforts || []))]};
    return source === 'agy' ? this.agyModelCatalog(catalog) : catalog;
  },

  codexModelCatalog(raw) {
    const rows = Array.isArray(raw?.data) ? raw.data : [];
    const models = rows.filter(row => !row.hidden).map(row => ({id: row.model,
      name: row.displayName || row.model, default_effort: row.defaultReasoningEffort,
      service_tiers: row.serviceTiers,
      efforts: (row.supportedReasoningEfforts || []).map(value => value.reasoningEffort)}));
    return {models, default_model: rows.find(row => row.isDefault)?.model,
      efforts: [...new Set(models.flatMap(row => row.efforts))]};
  },

  actionButton({action, label, title = label, icon, id, onClick}) {
    const button = el('button', 'new-model-option sdk-action');
    button.type = 'button';
    if (id) button.id = id;
    if (action) button.dataset.sdkAction = action;
    button.title = title;
    button.setAttribute('aria-label', label);
    button.innerHTML = uiIcon(icon);
    if (action) button.append(el('span', 'sdk-action-label', label));
    if (onClick) button.onclick = onClick;
    return button;
  },

  scheduleRetry(view, timerKey, delayKey, fn) {
    view[timerKey] = setTimeout(fn, view[delayKey]);
    view[delayKey] = Math.min(view[delayKey] * 2, 30000);
  },

  paintModelEffortPickers(view, {
    models, modelId, modelTitle, hideEmptyModel = false, afterModel, syncPicker = false,
    efforts, chosenEffort, switchingModel = false,
    effortLabel = id => UsageUI.effort(id), allowEmptyEffort = false, hideEmptyEffort = false,
  }) {
    const modelSelect = view.pane.querySelector('#sdk-model');
    const seenModels = new Set();
    const modelEntries = [];
    let modelBaseKey = '';
    for (const row of models) {
      const rawId = typeof row === 'string' ? row : row.id || row.model || row.modelId;
      if (!rawId) continue;
      const id = String(rawId);
      if (seenModels.has(id)) continue;
      seenModels.add(id);
      const rawText = typeof row === 'string' ? row : row.label || row.displayName || row.name || id;
      const text = rawText == null ? '' : String(rawText);
      modelEntries.push([id, text]);
      modelBaseKey += `${id}\u0001${text}\u0002`;
    }
    const chosenModelId = modelId ? String(modelId) : '';
    if (chosenModelId && !seenModels.has(chosenModelId)) {
      seenModels.add(chosenModelId);
      modelEntries.push([chosenModelId, chosenModelId]);
      modelBaseKey += `${chosenModelId}\u0001${chosenModelId}\u0002`;
    }
    const hasModelPlaceholder = !chosenModelId;
    const expectedModelLen = modelEntries.length + (hasModelPlaceholder ? 1 : 0);
    const modelFullKey = `${hasModelPlaceholder ? '0:' : '1:'}${modelBaseKey}`;
    if (modelSelect._modelOptionsKey !== modelFullKey || modelSelect.options.length !== expectedModelLen) {
      const frag = document.createDocumentFragment();
      const optionNodes = [];
      const basePickerModels = new Array(modelEntries.length);
      if (hasModelPlaceholder) {
        const placeholder = new Option('选择模型', '');
        placeholder.disabled = placeholder.hidden = true;
        placeholder._baseText = '选择模型';
        placeholder._pickerIndex = -1;
        optionNodes.push(placeholder);
        frag.appendChild(placeholder);
      }
      for (let i = 0; i < modelEntries.length; i++) {
        const [id, text] = modelEntries[i];
        const opt = new Option(text, id);
        opt._baseText = text;
        opt._pickerIndex = i;
        optionNodes.push(opt);
        basePickerModels[i] = {id, name: text};
        frag.appendChild(opt);
      }
      modelSelect.replaceChildren(frag);
      modelSelect._modelOptionsKey = modelFullKey;
      modelSelect._modelBaseKey = modelBaseKey;
      modelSelect._modelBaseLen = expectedModelLen;
      modelSelect._optionNodes = optionNodes;
      modelSelect._basePickerModels = basePickerModels;
      modelSelect._pickerModels = basePickerModels;
      modelSelect._dirtyOptions = null;
    } else if (modelSelect._dirtyOptions) {
      for (const opt of modelSelect._dirtyOptions) {
        if (opt._baseText !== undefined && opt.textContent !== opt._baseText) {
          opt.textContent = opt._baseText;
        }
      }
      modelSelect._dirtyOptions = null;
      modelSelect._pickerModels = modelSelect._basePickerModels;
    }
    if (modelSelect.value !== chosenModelId) modelSelect.value = chosenModelId;
    if (afterModel) {
      const beforeOpt = modelSelect.selectedOptions[0] || null;
      afterModel(modelSelect);
      const afterOpt = modelSelect.selectedOptions[0] || null;
      let dirty = null;
      for (const candidate of beforeOpt === afterOpt ? [beforeOpt] : [beforeOpt, afterOpt]) {
        if (candidate && candidate._baseText !== undefined && candidate.textContent !== candidate._baseText) {
          (dirty ||= []).push(candidate);
        }
      }
      if (dirty) {
        modelSelect._dirtyOptions = dirty;
        const nextPickerModels = modelSelect._basePickerModels.slice();
        for (const opt of dirty) {
          if (opt._pickerIndex >= 0) nextPickerModels[opt._pickerIndex] = {id: opt.value, name: opt.textContent};
        }
        modelSelect._pickerModels = nextPickerModels;
      }
    }
    modelSelect.title = modelTitle ? modelTitle(modelSelect) : (modelId || '模型');
    modelSelect.closest('.sdk-model').hidden = hideEmptyModel;
    if (syncPicker) view.syncModelPicker?.();

    const effortSelect = view.pane.querySelector('#sdk-effort');
    const seenEfforts = new Set();
    const effortEntries = [];
    for (const row of efforts) {
      const rawId = typeof row === 'string' ? row : row.reasoningEffort || row.id;
      if (rawId == null) continue;
      const id = String(rawId);
      if (!allowEmptyEffort && id === '') continue;
      if (seenEfforts.has(id)) continue;
      seenEfforts.add(id);
      const text = rawId ? String(effortLabel(rawId) ?? '') : 'CLI 默认';
      const desc = row?.description ? String(row.description) : '';
      effortEntries.push([id, text, desc]);
    }
    let chosen = chosenEffort;
    if (chosen && !seenEfforts.has(String(chosen))) {
      if (switchingModel && !view.settingChoices.has('effort')) chosen = '';
      else {
        const id = String(chosen);
        seenEfforts.add(id);
        effortEntries.push([id, String(effortLabel(chosen) ?? ''), '']);
      }
    }
    const hasEffortPlaceholder = !allowEmptyEffort && !chosen;
    let effortKey = `${allowEmptyEffort ? '1' : '0'}:${hasEffortPlaceholder ? '1' : '0'}:`;
    for (let i = 0; i < effortEntries.length; i++) {
      const [id, text, desc] = effortEntries[i];
      effortKey += `${id}\u0001${text}\u0001${desc}\u0002`;
    }
    const expectedEffortLen = effortEntries.length + (hasEffortPlaceholder ? 1 : 0);
    if (effortSelect._effortOptionsKey !== effortKey || effortSelect.options.length !== expectedEffortLen) {
      const frag = document.createDocumentFragment();
      if (hasEffortPlaceholder) {
        const placeholder = new Option('选择强度', '');
        placeholder.disabled = placeholder.hidden = true;
        frag.appendChild(placeholder);
      }
      for (let i = 0; i < effortEntries.length; i++) {
        const [id, text, desc] = effortEntries[i];
        const option = new Option(text, id);
        if (desc) option.title = desc;
        frag.appendChild(option);
      }
      effortSelect.replaceChildren(frag);
      effortSelect._effortOptionsKey = effortKey;
    }
    const targetEffort = allowEmptyEffort ? chosen : (chosen || '');
    if (effortSelect.value !== targetEffort) effortSelect.value = targetEffort;
    effortSelect.title = `推理强度：${effortSelect.selectedOptions[0]?.textContent || '未返回'}`;
    effortSelect.closest('label').hidden = hideEmptyEffort && !efforts.length && !chosen;
  },

  bindModelPicker(view, refreshCatalog) {
    const pane = view.pane;
    const select = pane.querySelector('#sdk-model');
    const button = pane.querySelector('#sdk-model-pick');
    const label = button.firstElementChild;
    const menu = pane.querySelector('#sdk-model-menu');
    const refreshButton = menu.querySelector('.sdk-model-refresh');
    const pickerModels = () => {
      if (select._pickerModels && select._modelBaseLen === select.options.length) return select._pickerModels;
      const opts = select.options, list = [];
      for (let i = 0; i < opts.length; i++) {
        const option = opts[i];
        if (option.value && !option.hidden && !option.disabled) {
          list.push({id: option.value, name: option.textContent});
        }
      }
      return list;
    };
    const place = () => ConversationUI.placePopover(menu, button, 360);
    const picker = ConversationUI.bindModelPicker(button, menu, {
      models: pickerModels,
      selected: () => select.value,
      favoriteScope: () => view.uid.split(':')[0],
      choose: id => {
        if (select.disabled || select.value === id) return;
        select.value = id;
        select.dispatchEvent(new Event('change', {bubbles: true}));
      },
      place,
      refreshCatalog,
      onClose: () => view.layoutToolbar(),
    });
    pane.querySelector('#sdk-more-menu').addEventListener('scroll', () => {
      if (picker.isOpen()) place();
    });
    view.syncModelPicker = () => {
      const count = select.options.length - (select.options[0]?.hidden ? 1 : 0);
      const canRefresh = Boolean(refreshButton) && view.capabilities?.models !== false;
      if (refreshButton) {
        refreshButton.disabled = !canRefresh;
        refreshButton.closest('.sdk-model-menu-footer').hidden = !canRefresh;
      }
      const usePopover = canRefresh || ConversationUI.modelSearchNeeded(count);
      if (button.hidden === usePopover) {
        const focused = document.activeElement === (usePopover ? select : button) || picker.isOpen();
        select.hidden = usePopover;
        button.hidden = !usePopover;
        if (!usePopover) picker.close();
        if (focused) (usePopover ? button : select).focus();
      }
      if (!usePopover) return;
      const text = select.selectedOptions[0]?.textContent || '选择模型';
      if (label.textContent !== text) label.textContent = text;
      button.title = select.title;
      button.setAttribute('aria-label', `模型：${text}`);
      button.disabled = select.disabled;
      if (select.hasAttribute('aria-busy')) button.setAttribute('aria-busy', 'true');
      else button.removeAttribute('aria-busy');
      if (button.disabled) picker.close();
      else picker.refresh();
    };
  },

  operationLogs: null,
  operationEntries(view) {
    if (!this.operationLogs) {
      try { this.operationLogs = new Map(JSON.parse(sessionStorage.getItem('sessiondock.sdkOperationLogs') || '[]')); }
      catch { this.operationLogs = new Map(); }
    }
    const entries = this.operationLogs.get(viewKey(view.uid, view.agent)) || [];
    // Older Codex tabs stored compaction without its native timeline position.
    return view === CodexSdkView ? entries.filter(entry => entry.text !== '压缩完成。') : entries;
  },
  operationInputs(view) {
    return [...view.box.querySelectorAll(
      ':is(.sdk-history, .sdk-live) > .msg[data-role="user"]'
    )].map(node => {
      const item = node._sdkMessage;
      const id = view === CodexSdkView ? item?.turn_id : NativeSdkControls.messageIdentity(view, item);
      const ts = item?.ts || item?.timestamp;
      return {node, id, key: id ? JSON.stringify([id, Date.parse(ts)]) : undefined,
        time: Date.parse(ts || item?.received_at)};
    });
  },
  operationBoundary(view, before) {
    const inputs = this.operationInputs(view);
    // A native rewind can return before the history mirror drops its old tail.
    const index = before == null ? inputs.length : inputs.findIndex(input => input.id === before);
    if (index > 0) return inputs[index - 1].key;
    if (index === 0 && view.historyData && !view.historyData.partial) return null;
  },
  logOperation(view, text, failed = false, {after} = {after: this.operationBoundary(view)}) {
    const entries = this.operationEntries(view);
    const key = viewKey(view.uid, view.agent);
    this.operationLogs.delete(key);
    this.operationLogs.set(key, [...entries.slice(-9), {text, failed, at: Date.now(), after}]);
    if (this.operationLogs.size > 30) this.operationLogs.delete(this.operationLogs.keys().next().value);
    try { sessionStorage.setItem('sessiondock.sdkOperationLogs', JSON.stringify([...this.operationLogs])); } catch {}
    this.paintOperationLog(view);
    stickBottom(view.box);
  },
  scheduleOperationLog(view) {
    const box = view.box;
    if (!view.operationRecords.size || box._operationLogQueued) return;
    box._operationLogQueued = true;
    queueMicrotask(() => {
      box._operationLogQueued = false;
      if (view.box === box && box.isConnected) this.paintOperationLog(view);
    });
  },
  paintOperationLog(view) {
    const entries = this.operationEntries(view);
    if (!entries.length) return;
    const inputs = this.operationInputs(view);
    const groups = new Map();
    for (const entry of entries) {
      // A receipt belongs before the next input, whether it is live or has
      // joined history. Older receipts only have the recorded operation time.
      const index = entry.after ? inputs.findLastIndex(input => input.key === entry.after) : -1;
      const next = entry.after === null ? inputs[0]
        : index >= 0 ? inputs[index + 1]
        : inputs.find(input => input.time > entry.at);
      const anchor = next?.node || view.box.querySelector('.sdk-queue');
      if (!groups.has(anchor)) groups.set(anchor, []);
      groups.get(anchor).push(entry);
    }
    const records = new Map();
    for (const [anchor, group] of groups) {
      const first = group[0], last = group.at(-1);
      let record = view.operationRecords.get(first);
      if (!record) {
        record = el('details', 'sdk-operation-records');
        record._sdkOperationRecord = true;
        record.innerHTML = '<summary class="sdk-operation-log"></summary><ol aria-label="操作记录"></ol>';
      }
      if (record._operations?.length !== group.length
          || !group.every((entry, index) => entry === record._operations[index])) {
        record.querySelector('summary').textContent = `操作记录 · ${last.text}`;
        record.querySelector('summary').classList.toggle('blocked', last.failed);
        record.querySelector('ol').replaceChildren(...group.map(({text, failed, at}) => {
          const item = el('li', failed ? 'blocked' : '');
          const time = el('time');
          const date = new Date(at);
          time.dateTime = date.toISOString();
          time.textContent = ConversationUI.messageTimeFormatter.format(date);
          item.append(time, document.createTextNode(text));
          return item;
        }));
        record._operations = group;
      }
      if (record.nextSibling !== anchor) anchor.before(record);
      records.set(first, record);
    }
    for (const [first, node] of view.operationRecords) if (!records.has(first)) node.remove();
    view.operationRecords = records;
  },
  skipOperationRecords(node) {
    while (node?._sdkOperationRecord) node = node.nextSibling;
    return node;
  },
  sendUnavailable(view) {
    if (SdkView.discovering) return '正在确认会话状态，确认后可以发送。';
    if (view.externalObserved || S.liveExternalSdk.has(view.uid)) return '此会话由外部程序控制，请回原程序发送。';
    if (view.readOnly && composerExternalCli(view.uid, view.agent)) return '此会话正在外部 CLI 运行，请回原终端发送。';
    if (view.agent && view.readOnly) return '当前子会话只读，请切回主会话发送。';
    if (view.readOnly || view.stopped || view.openFailed) return 'SDK 未运行，请先启动。';
    if (view.reconnecting) return '正在重连，草稿已保留。';
    if (!view.connected) return '正在载入 SDK，载入后可以发送。';
    if (view.settingChoices?.size) return '正在确认设置，确认后可以发送。';
    if (CodexSdkCompose.states.get(view)?.sending || view.pane.querySelector('#sdk-send').hasAttribute('aria-busy'))
      return '正在提交上一条消息，请稍候。';
    return '';
  },

  canSteer(view) {
    const source=view.uid.split(':')[0];
    return ['codex','kiro'].includes(source) || ['droid','agy','omp'].includes(source) && !!view.capabilities?.steer;
  },

  agySteerBlocked(view) {
    return view.uid.startsWith('agy:') && (view.raw?.foreground_idle === true
      || view.raw?.cancel_pending === true || view.raw?.cancel_requested === true
      || !!view.raw?.pending_launch || !!view.stopRequest);
  },

  agyCanSend(view) {
    const launch = view.uid.startsWith('agy:') && view.raw?.fifo_continuation;
    return !!launch?.defaults && !!launch.active && !view.raw.input_queue?.some(row => row.operation === 'turn')
      && ['model', 'effort', 'mode'].every(field =>
        !view.settingChoices?.has(field) && launch.defaults[field] === launch.active[field]);
  },

  setSendButtonMode(button, mode) {
    if (!button) return;
    const nextMode = mode === 'steer' ? 'steer' : mode === 'queue' ? 'queue' : 'send';
    const label = nextMode === 'steer' ? '引导' : nextMode === 'queue' ? '排队' : '发送';
    const iconHref = `#i-${nextMode}`;
    if (button.dataset.sendMode === nextMode && button.textContent === label && button.querySelector('use')?.getAttribute('href') === iconHref) {
      return;
    }
    button.dataset.sendMode = nextMode;
    const use = button.querySelector('use');
    const sr = button.querySelector('.visually-hidden');
    if (use && sr) {
      if (use.getAttribute('href') !== iconHref) use.setAttribute('href', iconHref);
      if (sr.textContent !== label) sr.textContent = label;
    } else {
      button.innerHTML = `${uiIcon(nextMode)}<span class="visually-hidden">${label}</span>`;
    }
  },

  paintSend(view) {
    const button = view.pane?.querySelector('#sdk-send');
    if (!button) return;
    const active = view.uid.startsWith('codex:') ? !!view.turn : view.running;
    const supported = this.canSteer(view);
    const canSteer = supported && active && !this.agySteerBlocked(view);
    const steer = canSteer && !!(view.steerSend?.ctrl || view.steerSend?.held);
    const queued = active && !this.agyCanSend(view);
    const mode = steer ? 'steer' : queued ? 'queue' : 'send';
    let title = queued ? '排队：等当前任务腾出发送位置；尚未投递的消息可撤销' : '发送消息';
    if (steer) title = '引导当前任务';
    else if (canSteer) title += '；按住 Ctrl 点击或手机长按可引导当前任务';
    // Keyboard events also arrive for ordinary typing. Replacing unchanged DOM
    // invalidates ancestor :has() rules and needlessly restyles long histories.
    this.setSendButtonMode(button, mode);
    if (button.disabled) title = this.sendUnavailable(view);
    if (button.title !== title) button.title = title;
  },

  bindSteerSend(view) {
    if (!['codex', 'kiro', 'droid', 'agy', 'omp'].includes(view.uid.split(':')[0])) return;
    const button = view.pane.querySelector('#sdk-send'), generation = view.generation;
    const controller = new AbortController(), {signal} = controller;
    const state = view.steerSend = {ctrl:false, held:false, controller};
    let timer, pointer, consumed = false;
    const current = () => view.current(generation) && view.steerSend === state;
    const cancel = (suppress = false) => {
      clearTimeout(timer); timer = null;
      if (suppress && pointer) consumed = true;
      pointer = null; state.held = false;
      if (current()) this.paintSend(view);
    };
    const reset = () => { state.ctrl = false; cancel(true); };
    signal.addEventListener('abort', reset, {once:true});
    button.classList.add('sdk-steer-send');
    for (const type of ['keydown', 'keyup']) document.addEventListener(type, event => {
      if (!current()) return;
      if (type === 'keydown' && !pointer) consumed = false;
      const ctrl = Boolean(event.ctrlKey);
      if (state.ctrl === ctrl) return;
      state.ctrl = ctrl; this.paintSend(view);
    }, {signal});
    window.addEventListener('blur', reset, {signal});
    document.addEventListener('visibilitychange', () => { if (document.hidden) reset(); }, {signal});
    button.addEventListener('pointerdown', event => {
      consumed = false; cancel();
      if (event.pointerType !== 'touch' || !event.isPrimary || button.disabled || !this.canSteer(view)) return;
      pointer = {id:event.pointerId, x:event.clientX, y:event.clientY};
      timer = setTimeout(() => {
        if (!pointer || !current() || button.disabled || !this.canSteer(view)) return;
        consumed = true; state.held = true; this.paintSend(view);
        void view.send('steer');
      }, 500);
    }, {signal});
    button.addEventListener('pointermove', event => {
      if (pointer && (Math.abs(event.clientX-pointer.x)>10 || Math.abs(event.clientY-pointer.y)>10)) cancel(true);
    }, {signal});
    button.addEventListener('pointerleave', () => cancel(true), {signal});
    button.addEventListener('pointercancel', () => cancel(true), {signal});
    window.addEventListener('pointerup', event => { if (pointer?.id === event.pointerId) cancel(); }, {signal});
    button.addEventListener('contextmenu', event => { if (pointer || consumed || event.pointerType === 'touch') event.preventDefault(); }, {signal});
    button.onclick = event => {
      if (consumed) { consumed = false; event.preventDefault(); return; }
      if (current()) void view.send(this.canSteer(view) && (event.ctrlKey || state.ctrl) ? 'steer' : 'turn');
    };
    this.paintSend(view);
  },

  closeToolbar(view) {
    cancelAnimationFrame(view.footerLayoutFrame);
    view.footerLayoutFrame = null; view.footerLayoutControls = null;
    view.voiceInput?.destroy(); view.voiceInput = null;
    view.steerSend?.controller.abort(); view.steerSend = null;
    view.toolbarObserver?.disconnect(); view.toolbarObserver = null;
    view.toolbarBindings?.abort(); view.toolbarBindings = null;
    view.toolbarWidth = null;
    view.closeToolbarMenus();
  },

  messageTime(view, message) {
    const uid = view.uid ?? null, agent = view.agent ?? null;
    const isCodex = String(uid || '').startsWith('codex:');
    if (view._messageTimeUid !== uid || view._messageTimeAgent !== agent || !view.messageTimes) {
      view._messageTimeUid = uid;
      view._messageTimeAgent = agent;
      view.messageTimes = new Map();
      view.messageTimeHistory = undefined;
    }
    const validTime = row => {
      const value = row.ts || row.timestamp;
      if (!value) return null;
      const ms = typeof value === 'string' ? Date.parse(value)
        : (typeof value === 'number' ? value : new Date(value).getTime());
      return Number.isFinite(ms) ? value : null;
    };
    const rememberWithTime = (row, time) => {
      const role = row.role;
      if (row.native_item_id) view.messageTimes.set(`${role}:${row.native_item_id}`, time);
      if (row.native_id) view.messageTimes.set(`${role}:${row.native_id}`, time);
      if (row.message_id) view.messageTimes.set(`${role}:${row.message_id}`, time);
      if (row.id) view.messageTimes.set(`${role}:${row.id}`, time);
      if (role === 'user' && !isCodex) {
        const identity = NativeSdkControls.messageIdentity(view, row);
        if (identity) view.messageTimes.set(`${role}:${identity}`, time);
      }
    };
    const lookupTime = row => {
      const role = row.role, map = view.messageTimes;
      let hit;
      if (row.native_item_id && (hit = map.get(`${role}:${row.native_item_id}`))) return hit;
      if (row.native_id && (hit = map.get(`${role}:${row.native_id}`))) return hit;
      if (row.message_id && (hit = map.get(`${role}:${row.message_id}`))) return hit;
      if (row.id && (hit = map.get(`${role}:${row.id}`))) return hit;
      if (role === 'user' && !isCodex) {
        const identity = NativeSdkControls.messageIdentity(view, row);
        if (identity && (hit = map.get(`${role}:${identity}`))) return hit;
      }
      return undefined;
    };
    const history = view.historyData?.messages || null;
    const turnId = view.turn?.id ?? null;
    const replayStart = view.messageTimeReplayStart ?? null;
    if (view.messageTimeHistory !== history
        || view._messageTimeTurnId !== turnId
        || view._messageTimeReplayStart !== replayStart) {
      view.messageTimeHistory = history;
      view._messageTimeTurnId = turnId;
      view._messageTimeReplayStart = replayStart;
      view.messageTextTimes = isCodex ? new Map() : null;
      if (history) {
        for (let index = 0; index < history.length; index++) {
          const row = history[index];
          const time = validTime(row);
          if (!time) continue;
          rememberWithTime(row, time);
          if (isCodex && row.text) {
            // The existing replay join also establishes a turn boundary for older
            // Codex records that omit both item and turn IDs. It does not authorize actions.
            const turn = row.turn_id || (replayStart != null && index >= replayStart ? turnId : null);
            if (turn) {
              let byRole = view.messageTextTimes.get(turn);
              if (!byRole) { byRole = new Map(); view.messageTextTimes.set(turn, byRole); }
              const roleKey = row.role ?? null;
              let byText = byRole.get(roleKey);
              if (!byText) { byText = new Map(); byRole.set(roleKey, byText); }
              byText.set(row.text, byText.has(row.text) ? null : time);
            }
          }
        }
      }
    }
    let time = validTime(message) || lookupTime(message);
    // Older Codex rollouts omit item IDs. Only reuse an unambiguous matching
    // message inside the same native turn; equal prose in other turns is unrelated.
    if (!time && isCodex && message.turn_id && message.text && view.messageTextTimes) {
      time = view.messageTextTimes.get(message.turn_id)?.get(message.role ?? null)?.get(message.text);
    }
    if (!time) return message;
    const result = {...message, ts: time};
    rememberWithTime(result, time);
    return result;
  },

  refreshMessageTimes(view) {
    for (const node of view.nodes?.values() || []) {
      if (node._messageData) node._updateMessageHeader?.(this.messageTime(view, node._messageData));
    }
  },

  decorateUserBubble(view, node, items) {
    if (!items.length || node.querySelector(':scope > .message-header .sdk-bubble-menu')) return;
    node.classList.add('sdk-user-actions');
    const menu = el('div', 'sdk-bubble-menu');
    menu.setAttribute('role', 'group');
    menu.setAttribute('aria-label', '消息操作');
    for (const [label, handler, tooltip, onUnavailable, method] of items) {
      const button = el('button', 'message-action');
      button.innerHTML = uiIcon(label.includes('回退') ? 'undo' : 'fork');
      button.type = 'button';
      button.title = tooltip || label;
      button.setAttribute('aria-label', label);
      if (onUnavailable) {
        button.dataset.sdkHistoryAction = tooltip || label;
        if (method) button.dataset.sdkHistoryMethod = method;
        this.paintHistoryAction(button, method === 'revert' ? view.historyRevertReason : view.historyActionReason);
      }
      button.onclick = async () => {
        const reason = method === 'revert' ? view.historyRevertReason : view.historyActionReason;
        if (onUnavailable && reason) {
          await onUnavailable(reason);
          return;
        }
        button.disabled = true;
        try { await handler(); } finally { button.disabled = false; }
      };
      menu.append(button);
    }
    node.querySelector(':scope > .message-header .message-actions')?.append(menu);
  },

  paintHistoryAction(button, reason) {
    button.title = reason || button.dataset.sdkHistoryAction;
    if (reason) button.setAttribute('aria-description', reason);
    else button.removeAttribute('aria-description');
  },

  nextUserBubble(view, node) {
    if (!view?.history || !view?.live || !node?.isConnected) return {nextUser: null, hasGap: false};
    if (node.parentElement !== view.history && node.parentElement !== view.live)
      return {nextUser: null, hasGap: false};
    const next = current => current.nextElementSibling
      || (current.parentElement === view.history ? view.live.firstElementChild : null);
    for (let candidate = next(node); candidate; candidate = next(candidate)) {
      if (candidate.classList?.contains('history-gap')) return {nextUser: null, hasGap: true};
      if (candidate.matches?.('.msg[data-role="user"]')) return {nextUser: candidate, hasGap: false};
    }
    return {nextUser: null, hasGap: false};
  },

  syncAssistantBubbles(view, full = false) {
    if (!view?.history || !view?.live) return;
    const codex = String(view.uid || '').startsWith('codex:');
    const supported = codex || Boolean(view.capabilities?.fork && !String(view.uid || '').startsWith('kiro:'));
    const context = `${view.uid}:${view.agent || ''}:${supported}:${view.capabilities?.fork_before}`;
    full ||= view.assistantActionContext !== context;
    view.assistantActionContext = context;
    const clear = node => {
      node.querySelector(':scope > .message-header .sdk-bubble-menu')?.remove();
      node.classList.remove('sdk-user-actions');
    };
    for (const folded of view.live.querySelectorAll('.turn-process .msg[data-role="assistant"].sdk-user-actions')) clear(folded);
    const tailComplete = !codex && !view.connected
      ? view.historyTailComplete !== false : view.turnTailComplete();
    const canForkBefore = (userNode, assistantNode) => {
      const msg = userNode?._sdkMessage;
      if (codex) return msg?.codex_turn_start === true && msg.turn_id !== assistantNode._sdkMessage?.turn_id;
      const id = NativeSdkControls.messageIdentity(view, msg);
      return Boolean(id) && (!String(view.uid || '').startsWith('droid:') || Boolean(view.capabilities?.fork_before));
    };
    let nextUser = null, blockedByGap = false, seenAssistantInTurn = false;
    const visit = node => {
      if (!supported) {
        if (node.matches('.msg[data-role="assistant"].sdk-user-actions')) clear(node);
        return;
      }
      if (node.classList?.contains('history-gap')) {
        nextUser = null; blockedByGap = true; seenAssistantInTurn = false;
      } else if (node.matches?.('.msg[data-role="user"]')) {
        nextUser = node; blockedByGap = false; seenAssistantInTurn = false;
      } else if (node.matches?.('.msg[data-role="assistant"]')) {
        const isTurnConclusion = !seenAssistantInTurn;
        seenAssistantInTurn = true;
        const eligible = isTurnConclusion && !blockedByGap && (nextUser ? canForkBefore(nextUser, node) : tailComplete);
        if (eligible) {
          if (codex) CodexSdkActions.decorateAssistant(view, node);
          else NativeSdkControls.decorateAssistant(view, node);
        } else if (node.classList.contains('sdk-user-actions')) {
          clear(node);
        }
      }
    };
    for (let node = view.live.lastElementChild; node; node = node.previousElementSibling) visit(node);
    for (let node = view.history.lastElementChild; node; node = node.previousElementSibling) {
      if (!full && node.matches('.history-gap, .msg[data-role="user"]')) break;
      visit(node);
    }
  },

  initToolGroups(view) {
    const identity = `${view.uid}:${view.agent || ''}`;
    if (view.toolGroupIdentity !== identity) {
      view.toolGroupIdentity = identity; view.toolGroupChoices = new Map();
      view.toolGroupNodes = new Map();
    }
  },

  ungroupTools(view) {
    this.initToolGroups(view);
    // A snapshot can reconcile history after already unpacking the live tools.
    // Keep the saved groups through that nested pass until grouping commits.
    view.toolGroupNodes ||= new Map();
    for (const group of view.live?.querySelectorAll('.sdk-tool-group') || []) {
      view.toolGroupNodes.set(group.dataset.toolGroupKey, group);
      view.toolGroupChoices.set(group.dataset.toolGroupKey, !!group._userOpened);
      group.replaceWith(...group.querySelectorAll(':scope > [data-sdk-item]'));
    }
  },

  appendLiveTool(view, node) {
    const groupable = item => item?._sdkToolMessage && isGroupableTool(item._sdkToolMessage);
    if (!groupable(node)) return;
    const previous = node.previousElementSibling;
    if (previous?._appendExternalTool && previous.classList.contains('sdk-tool-group')) {
      previous._appendExternalTool(node);
      return;
    }
    const run = [node];
    for (let item = previous; groupable(item); item = item.previousElementSibling) run.unshift(item);
    if (run.length < GROUP_MIN) return;
    this.initToolGroups(view);
    const key = run[0].dataset.sdkItem, anchor = node.nextSibling;
    const group = groupNode(run.map(item => item._sdkToolMessage), !!view.turn, run);
    group.classList.add('sdk-tool-group');
    group.dataset.toolGroupKey = key;
    view.live.insertBefore(group, anchor);
    view.toolGroupNodes.set(key, group);
    if (view.toolGroupChoices.get(key)) { group._userOpened = true; group._open(); }
  },

  groupTools(view) {
    const retained = new Map([...view.live.querySelectorAll('.sdk-tool-group')]
      .map(group => [group.dataset.toolGroupKey, group]));
    for (const parent of [view.live, ...view.live.querySelectorAll('.turn-process-body')]) {
      let run = [];
      const flush = () => {
        if (run.length >= GROUP_MIN) {
          const items = run.map(node => node._sdkToolMessage);
          const key = run[0].dataset.sdkItem;
          const anchor = run.at(-1).nextSibling;
          const running = view.running ?? (view.turn?.status === 'inProgress');
          const previous = view.toolGroupNodes?.get(key);
          const group = previous || groupNode(items, !!running, run);
          if (previous) group._syncExternalTools(items, run);
          group.classList.add('sdk-tool-group');
          group.dataset.toolGroupKey = key;
          parent.insertBefore(group, anchor);
          retained.set(key, group);
          if (!previous && view.toolGroupChoices?.get(key)) { group._userOpened = true; group._open(); }
        }
        run = [];
      };
      for (const node of [...parent.children]) {
        if (!node._sdkMaterialize && node._sdkToolMessage && isGroupableTool(node._sdkToolMessage)) run.push(node);
        else flush();
      }
      flush();
    }
    view.toolGroupNodes = retained;
    this.refreshLiveTools(view);
  },

  processKey(turn) {
    const first = turn.items[0];
    const step = first.native_step_index ?? first.native?.step_index;
    const identity = step != null ? ['step', step]
      : first.native_item_id ? ['item', first.native_item_id]
      : first.call_id ? ['call', first.call_id]
      : first.id || first.native_id ? ['id', first.id || first.native_id]
      : ['position', turn.key, first.ts, first.text];
    return JSON.stringify([first.role, identity]);
  },

  liveTurnKey(turn) {
    return JSON.stringify([turn.key, String(turn.items[0].id)]);
  },

  placeLiveTools(view, parent, nodes, previous, groups) {
    let before = this.skipOperationRecords(parent.firstChild);
    const place = node => {
      if (node === before) before = this.skipOperationRecords(before.nextSibling);
      else parent.insertBefore(node, before);
    };
    const groupable = node => !node._sdkMaterialize && node._sdkToolMessage
      && isGroupableTool(node._sdkToolMessage);
    for (let start = 0; start < nodes.length;) {
      if (!groupable(nodes[start])) {
        place(nodes[start++]);
        continue;
      }
      let end = start + 1;
      while (end < nodes.length && groupable(nodes[end])) end++;
      if (end - start < GROUP_MIN) {
        while (start < end) place(nodes[start++]);
        continue;
      }
      const run = nodes.slice(start, end), key = run[0].dataset.sdkItem;
      const items = run.map(node => node._sdkToolMessage);
      const earlier = previous.get(key);
      // Building or updating a group can move the current insertion anchor.
      if (run.includes(before)) {
        const members = new Set(run);
        while (members.has(before)) before = before.nextElementSibling;
      }
      const running = view.running ?? (view.turn?.status === 'inProgress');
      const group = earlier || groupNode(items, running, run);
      if (earlier) group._syncExternalTools(items, run);
      group.classList.add('sdk-tool-group');
      group.dataset.toolGroupKey = key;
      if (!earlier && view.toolGroupChoices.get(key)) { group._userOpened = true; group._open(); }
      place(group);
      groups.set(key, group);
      start = end;
    }
  },

  processChoiceKeys(view, plan) {
    const keys = new Map();
    let input = null, segment = 0;
    for (const item of plan) {
      if (item.gap) input = null;
      if (item.m?.role === 'user') {
        const identity = view === CodexSdkView ? item.m.turn_id
          : NativeSdkControls.messageIdentity(view, item.m);
        if (identity !== input) { input = identity; segment = 0; }
      }
      if (!item.turn) continue;
      const identities = [this.processKey(item.turn)];
      // Some native histories project only the user identity shared by the
      // replay. Separate process segments after that input, including continuations.
      if (input != null) identities.push(JSON.stringify(['input', input, segment++]));
      keys.set(item.turn, identities);
    }
    return keys;
  },

  processChoice(view, keys) {
    let latest;
    for (const key of keys) {
      const choice = view.processChoices.get(key);
      if (choice && (!latest || choice.version > latest.version)) latest = choice;
    }
    return latest?.open;
  },

  rememberProcessChoice(view, node, keys) {
    const choices = view.processChoices;
    node._onFoldChoice = open => {
      const choice = {open, version: ++this.processChoiceVersion};
      for (const key of keys) choices.set(key, choice);
    };
  },

  foldLiveTurns(view, messages, {plan, choices: choiceKeys}) {
    // Native snapshots can replay the whole session. Apply the same completed
    // turn boundaries as history, but retain the streaming message/tool nodes.
    this.initToolGroups(view);
    const previous = view.liveTurns, groups = new Map(), membership = new Map();
    const previousTools = view.toolGroupNodes, tools = new Map();
    const running = Boolean(view.running);
    const nodesFor = ids => ids.map(id => view.nodes.get(id)).filter(Boolean);
    for (const {turn, open} of plan) {
      if (!turn) continue;
      const items = turn.items;
      const ids = items.map(item => String(item.id));
      const key = this.liveTurnKey(turn), choices = choiceKeys.get(turn);
      const choice = this.processChoice(view, choices);
      const memberNodes = nodesFor(ids);
      let node = previous.get(key);
      const cached = node?._sdkTurnCache;
      const turnUnchanged = Boolean(cached)
        && cached.running === running
        && cached.choice === choice
        && cached.open === open
        && cached.hasConclusion === turn.hasConclusion
        && cached.inferred === turn.inferred
        && cached.interrupted === turn.interrupted
        && cached.items.length === items.length
        && cached.memberNodes.length === memberNodes.length
        && cached.items.every((item, i) => item === items[i])
        && cached.memberNodes.every((member, i) => member === memberNodes[i]
          && cached.memberMsgs[i] === member._sdkToolMessage
          && cached.memberDeferred[i] === Boolean(member._sdkMaterialize));
      if (turnUnchanged) {
        for (const [groupKey, group] of node._sdkToolGroups || []) tools.set(groupKey, group);
      } else {
        const summary = turnProcessSummary(items);
        const shape = JSON.stringify([ids, summary, turn.hasConclusion, turn.inferred, turn.interrupted]);
        if (!node || node._sdkTurnShape !== shape) {
          const expanded = choice ?? (node ? !node.classList.contains('folded') : open);
          // Adapters own message identities. Materialize deferred nodes on first
          // expansion without creating a second copy from the nested plan.
          node = turnProcessNode({...turn, summary, plan: [], materialize: () => {
            const generation = view.generation;
            let index = 0, changed = false;
            const paint = () => {
              if (view.generation !== generation || !node.isConnected) return;
              node._sdkMaterialized = true;
              const started = performance.now();
              while (index < ids.length && performance.now() - started < 8) {
                const deferred = view.nodes.get(ids[index++])?._sdkMaterialize;
                if (deferred) { deferred(); changed = true; }
              }
              if (index < ids.length) setTimeout(paint, 0);
              else if (changed) {
                const body = node.querySelector('.turn-process-body');
                const prior = new Map([...body.children].filter(child => child.dataset.toolGroupKey)
                  .map(child => [child.dataset.toolGroupKey, child]));
                const next = new Map();
                this.placeLiveTools(view, body, nodesFor(ids), prior, next);
                this.retainLiveTools(view, prior, next);
                for (const [groupKey, group] of next) view.toolGroupNodes.set(groupKey, group);
                node._sdkToolGroups = next;
                this.refreshLiveTools(view);
                this.syncAssistantBubbles(view);
              }
            };
            // The fold node is placed after construction, including initially-open turns.
            queueMicrotask(paint);
          }}, expanded);
          node._sdkTurnShape = shape;
          node._searchManuallyCollapsed = choice === false;
        }
        const turnTools = new Map();
        this.placeLiveTools(view, node.querySelector('.turn-process-body'), memberNodes, previousTools, turnTools);
        for (const [groupKey, group] of turnTools) tools.set(groupKey, group);
        node._sdkToolGroups = turnTools;
        const currentMembers = nodesFor(ids);
        node._sdkTurnCache = {
          running,
          choice,
          open,
          hasConclusion: turn.hasConclusion,
          inferred: turn.inferred,
          interrupted: turn.interrupted,
          items: items.slice(),
          memberNodes: currentMembers,
          memberMsgs: currentMembers.map(member => member._sdkToolMessage),
          memberDeferred: currentMembers.map(member => Boolean(member._sdkMaterialize)),
        };
      }
      this.rememberProcessChoice(view, node, choices);
      node._turnItems = items;
      groups.set(key, node);
      for (const id of ids) membership.set(id, node);
    }
    const ordered = [], seen = new Set();
    for (const message of messages) {
      const id = String(message.id), node = membership.get(id) || view.nodes.get(id);
      if (node && !seen.has(node)) { ordered.push(node); seen.add(node); }
    }
    this.placeLiveTools(view, view.live, ordered, previousTools, tools);
    for (const [key, node] of previous) if (groups.get(key) !== node) node.remove();
    view.liveTurns = groups;
    this.retainLiveTools(view, previousTools, tools);
    view.toolGroupNodes = tools;
    this.refreshLiveTools(view);
  },

  retainLiveTools(view, previous, next) {
    for (const [key, group] of previous) {
      if (next.has(key)) continue;
      view.toolGroupChoices.set(key, !!group._userOpened);
      group.remove();
      view.toolGroupNodes.delete(key);
    }
  },

  refreshLiveTools(view) {
    this.scheduleOperationLog(view);
    ConversationUI.refreshToolTails(view.box);
    markMatches(view.live);
    updateMatchNav();
  },

  paintHistory(view, messages, {tailComplete = true, decorate, actions = '', keepToolGroups = false,
    partial = view.historyData.partial, showCompaction = false} = {}) {
    const split = partial ? Math.min(partial.head, messages.length) : 0;
    const historyPlan = (rows, options) => {
      if (!showCompaction) return planTurns(rows.filter(message => message.event_kind !== 'compact'), options);
      const plan = [];
      let start = 0;
      for (const [index, message] of rows.entries()) {
        if (message.event_kind !== 'compact') continue;
        plan.push(...planTurns(rows.slice(start, index), {foldTail: true}), {m: message});
        start = index + 1;
      }
      return plan.concat(planTurns(rows.slice(start), options));
    };
    const plan = partial
      ? [...historyPlan(messages.slice(0, split), {tailComplete: false, foldTail: true}),
         {gap: {uid: view.uid, agent: view.agent, omitted: partial.omitted,
           preview: partial.preview ? partial : null}},
         ...historyPlan(messages.slice(split), {tailComplete, openTail: !tailComplete})]
      : historyPlan(messages, {tailComplete, openTail: !tailComplete});
    const choiceKeys = this.processChoiceKeys(view, plan);
    // History appends and native replay joins usually leave the older turns
    // untouched. Reuse their nodes, including text selections and disclosures.
    const equalContent = (a, b) => {
      if (a === b) return true;
      if (!a || !b || typeof a !== 'object' || typeof b !== 'object'
          || Array.isArray(a) !== Array.isArray(b)) return false;
      const keys = Object.keys(a);
      return keys.length === Object.keys(b).length
        && keys.every(key => Object.hasOwn(b, key) && equalContent(a[key], b[key]));
    };
    const WATCHED_FIELDS = ['interrupted', 'interrupt_reason', 'media', 'media_more',
      'native_files', 'status', 'result', 'error', 'text', 'ts', 'received_at'];
    const watchMessage = m => (!m || typeof m !== 'object') ? m : {
      ref: m,
      interrupted: m.interrupted,
      interrupt_reason: m.interrupt_reason,
      media: m.media,
      media_more: m.media_more,
      native_files: m.native_files,
      status: m.status,
      result: m.result,
      resultWatch: m.result && typeof m.result === 'object' ? watchMessage(m.result) : null,
      error: m.error,
      text: m.text,
      ts: m.ts,
      received_at: m.received_at,
    };
    const sameWatchedFields = (snap, m) => Object.is(snap.interrupted, m.interrupted)
      && Object.is(snap.interrupt_reason, m.interrupt_reason)
      && Object.is(snap.media, m.media)
      && Object.is(snap.media_more, m.media_more)
      && Object.is(snap.native_files, m.native_files)
      && Object.is(snap.status, m.status)
      && (snap.resultWatch
        ? Boolean(m.result) && typeof m.result === 'object' && equalWatched(snap.resultWatch, m.result)
        : Object.is(snap.result, m.result))
      && Object.is(snap.error, m.error)
      && Object.is(snap.text, m.text)
      && Object.is(snap.ts, m.ts)
      && Object.is(snap.received_at, m.received_at);
    const equalUnwatched = (a, b) => {
      const keysA = Object.keys(a), keysB = Object.keys(b);
      const countNonWatched = keys => keys.reduce(
        (n, k) => n + (WATCHED_FIELDS.includes(k) ? 0 : 1), 0);
      if (countNonWatched(keysA) !== countNonWatched(keysB)) return false;
      return keysA.every(k => WATCHED_FIELDS.includes(k) || (Object.hasOwn(b, k) && equalContent(a[k], b[k])));
    };
    const equalWatched = (snap, m) => {
      if (!snap || typeof snap !== 'object' || !('ref' in snap)) return equalContent(snap, m);
      if (snap.ref === m) return sameWatchedFields(snap, m);
      if (!m || typeof m !== 'object') return false;
      return sameWatchedFields(snap, snap.ref) ? equalContent(snap.ref, m)
        : sameWatchedFields(snap, m) && equalUnwatched(snap.ref, m);
    };
    const equalItems = (a, b) => a?.length === b?.length && a.every((item, i) => equalWatched(item, b[i]));
    // A joined tool run can move under a newly completed turn. Keep a group
    // the user opened, including the controls of its unchanged tool rows.
    const agyCall = row => row?.native_type === 'PLANNER_RESPONSE' && row.call_id;
    const retainedToolGroups = keepToolGroups
      ? [...view.history.querySelectorAll('.grp')].filter(group =>
        group._userOpened || agyCall(group._toolItems?.[0])) : [];
    const retainedGroupIndex = items => retainedToolGroups.findIndex(group => {
      const first = group._toolItems?.[0];
      return equalContent(first, items[0]) || (agyCall(first) && agyCall(first) === agyCall(items[0]));
    });
    const buildGroup = (items, open) => {
      const index = retainedGroupIndex(items);
      if (index < 0) return groupNode(items, open);
      const [previousGroup] = retainedToolGroups.splice(index, 1);
      const group = previousGroup._toolsBuilding ? groupNode(items, open) : previousGroup;
      if (group === previousGroup) syncGroupNode(group, items, equalContent);
      group._userOpened = previousGroup._userOpened;
      if (group._userOpened ?? open) group._open(); else group._fold();
      return group;
    };
    const key = p => p.m || p.g?.[0] || p.turn?.items[0] || 'gap';
    // A preview button captures its page and offset. Reusing it across
    // pages would leave a disabled button pointing at a retired entry.
    const sameGap = (a, b) => !!a && !!b && a.omitted === b.omitted && a.preview === b.preview;
    const unchanged = (a, b) => a.m ? Boolean(b.m) && equalWatched(a.m, b.m)
      : a.g ? !!b.g && equalItems(a.g, b.g) && a.open === b.open
      : a.turn ? !!b.turn && a.turn.key === b.turn.key && equalItems(a.turn.items, b.turn.items)
        && a.turn.hasConclusion === b.turn.hasConclusion && a.turn.inferred === b.turn.inferred
        && a.turn.interrupted === b.turn.interrupted
      : sameGap(a.gap, b.gap);
    const samePlanRefs = (saved, next) => saved.m ? Boolean(next.m) && saved.m?.ref === next.m
      : saved.g ? Boolean(next.g) && saved.g.length === next.g.length && saved.open === next.open
        && saved.g.every((s, i) => s?.ref === next.g[i])
      : saved.turn ? Boolean(next.turn) && saved.turn.items.length === next.turn.items.length
        && saved.turn.items.every((s, i) => s?.ref === next.turn.items[i])
      : sameGap(saved.gap, next.gap);
    const savePlan = p => p.m ? {...p, m: watchMessage(p.m)}
      : p.g ? {...p, g: p.g.map(watchMessage)}
      : p.turn ? {...p, turn: {...p.turn, items: p.turn.items.map(watchMessage)}}
      : p;
    const previous = view.history._sdkPlan;
    const old = new Map(previous?.actions === actions ? previous.entries.map(entry => [entry.key, entry]) : []);
    const entries = [], kept = new Set();
    let before = this.skipOperationRecords(view.history.firstChild);
    const hasHistoryNodes = [...view.history.childNodes].some(child => !child._sdkOperationRecord);
    const coldFragment = !previous?.entries?.length && !retainedToolGroups.length && !hasHistoryNodes
      ? document.createDocumentFragment() : null;
    for (const item of plan) {
      // A bounded reset can deserialize the same content into new objects.
      // Compare that slot's complete message data before reusing its UI.
      const prior = coldFragment ? null
        : (old.get(key(item)) || (previous?.actions === actions ? previous.entries[entries.length] : null));
      let node = prior?.node;
      const choices = choiceKeys.get(item.turn);
      const choice = choices ? this.processChoice(view, choices) : undefined;
      const reused = Boolean(node) && !kept.has(node) && node.parentNode === view.history
        && unchanged(prior.plan, item);
      if (!reused) {
        // An open turn can adopt the group currently at the insertion point.
        const anchor = !coldFragment && item.turn && retainedToolGroups.length && before
          ? view.history.insertBefore(document.createComment(''), before) : null;
        const keepOpen = item.turn && retainedToolGroups.length
          && item.turn.plan.some(part => part.g && retainedToolGroups[retainedGroupIndex(part.g)]?._userOpened);
        const open = choice ?? (keepOpen || item.open);
        [node] = buildPlan(coldFragment || view.history, [item.turn ? {...item, open} : item],
          coldFragment ? null : (anchor || before), keepToolGroups ? buildGroup : groupNode);
        anchor?.remove();
        if (item.m) node._sdkMessage = item.m;
        if (decorate) decorate(node, item.m);
        if (choice === false) node._searchManuallyCollapsed = true;
      } else {
        if (item.m) node._sdkMessage = item.m;
        if (node !== before) view.history.insertBefore(node, before);
      }
      if (choices) this.rememberProcessChoice(view, node, choices);
      if (!coldFragment) before = this.skipOperationRecords(node.nextSibling);
      // Activity annotates interruption fields in place; media continuation
      // replaces media fields. Watch mutable fields without breaking === identity.
      const saved = reused && samePlanRefs(prior.plan, item) ? prior.plan : savePlan(item);
      entries.push({key: key(item), plan: saved, node}); kept.add(node);
    }
    if (coldFragment) {
      view.history.insertBefore(coldFragment, before);
      scheduleSyntax();
      schedulePreviewTails();
    }
    for (const node of [...view.history.childNodes]) {
      if (!kept.has(node) && !node._sdkOperationRecord) node.remove();
    }
    view.history._sdkPlan = {entries, actions};
    this.scheduleOperationLog(view);
    this.syncAssistantBubbles(view, true);
    if (keepToolGroups) ConversationUI.refreshToolTails(view.box);
    markMatches(view.history);
    updateMatchNav();
    // History is only part of a snapshot: live tools may still be unpacked.
    // Measure/scroll after the complete history + live reconciliation.
    const box = view.box;
    queueMicrotask(() => { if (box.isConnected) stickBottom(box); });
  },

  methods: {
    current(generation) { return generation === this.generation && !!this.pane; },
    fitInput() {
      if (!this.input) return;
      const supportsShell = String(this.uid || '').startsWith('codex:') || this.capabilities?.shell === true;
      const shell = supportsShell && /^(?:!|\/shell(?:\s|$))/.test(this.input.value);
      if (this.input.classList.contains('shell-mode') !== shell) {
        this.input.classList.toggle('shell-mode', shell);
      }
      ConversationUI.resizeInput(this.input);
    },
    placeMenu(menu, button, width) { ConversationUI.placePopover(menu, button, width); },
    closeToolbarMenus() { ConversationUI.closePopovers(this.pane); },
    updateStatusDisclosure() {
      if (this.notice) ConversationUI.updateStatusDisclosure(this.notice, this.pane.querySelector('#sdk-status-menu'));
    },
    clearTurnProgress() {
      clearTimeout(this.turnProgressTimer);
      this.turnProgressTimer = 0;
      this.turnProgress = null;
      if (!this.notice) return;
      delete this.notice.dataset.turnProgress;
      const metric = this.notice.querySelector('.sdk-turn-metric');
      metric.hidden = true;
      if (metric.textContent) metric.textContent = '';
    },
    setTurnProgress(progress) {
      if (this.notice.dataset.turnProgress !== progress.label) {
        this.setNotice(progress.label, 'working');
        this.notice.dataset.turnProgress = progress.label;
      }
      this.turnProgress = progress;
      this.paintTurnProgress();
    },
    paintTurnProgress() {
      if (!this.connected || !this.turnProgress) return;
      const menu = this.pane.querySelector('#sdk-status-menu');
      this.paintProgressDetail(this.notice, menu, this.turnProgress);
      if (!this.turnProgressTimer && Number.isFinite(this.turnProgress.started)) {
        this.turnProgressTimer = setTimeout(() => {
          this.turnProgressTimer = 0;
          this.paintTurnProgress();
        }, 1000);
      }
    },
    paintProgressDetail(notice, menu, progress) {
      const {label, tools, finishedTools, replies, summaries, started, summaryName = '摘要',
        scope = '本轮', showCounts = !!finishedTools, note} = progress;
      const seconds = Math.floor((Date.now() - started) / 1000);
      const elapsed = seconds > 0 ? formatDuration(seconds * 1000) : seconds === 0 ? '0 秒' : '';
      const count = value => value.toLocaleString('zh-CN');
      const detail = [label];
      if (elapsed) detail.push(`${scope}已用时 ${elapsed}`);
      if (label === '思考中' || (showCounts && summaries)) detail.push(summaries ? `${scope}已收到 ${count(summaries)} 字符${summaryName}` : `暂无可见${summaryName}`);
      if (label === '生成回复' || (showCounts && replies)) detail.push(`${scope}已收到 ${count(replies)} 字符回复`);
      if (tools.length) detail.push(`正在运行 ${count(tools.length)} 项工具 · ${tools.join('、')}`);
      const finished = finishedTools?.length ? `已结束 ${count(finishedTools.length)} 项工具` : '';
      if (finished) detail.push(`${finished} · 最近一项 ${finishedTools.at(-1)}`);
      if (note) detail.push(note);
      const metric = label === '生成回复' ? `${count(replies)} 字符`
        : label === '执行工具' ? `${count(tools.length)} 项`
        : label === '思考中' ? elapsed : finishedTools ? finished || elapsed : '';
      const inline = metric ? ` · ${metric}` : '';
      const holder = notice.querySelector('.sdk-turn-metric');
      holder.hidden = !metric;
      if (holder.textContent !== inline) holder.textContent = inline;
      const text = detail.join('\n');
      if (notice.title !== text) notice.title = text;
      if (menu.textContent !== text) {
        menu.textContent = text;
        const trimmed = text.trim();
        if (!(!notice.hidden && Boolean(trimmed) && trimmed !== notice.textContent.trim()
            && !notice.disabled && notice.getAttribute('aria-controls') === menu.id
            && !menu.matches(':popover-open'))) {
          ConversationUI.updateStatusDisclosure(notice, menu);
        }
      }
    },
    setFeedback(text, failed = false, unavailable = false) {
      const feedback = this.pane?.querySelector('.sdk-input-feedback');
      if (!feedback) return;
      feedback.hidden = !text;
      if (feedback.textContent !== (text || '')) feedback.textContent = text || '';
      feedback.classList.toggle('blocked', failed);
      feedback.toggleAttribute('data-send-unavailable', unavailable);
    },
    setNotice(text, kind = '', sticky = false, detail = null) {
      if (!this.notice) return;
      if (!kind) { this.setFeedback(text); return; }
      this.clearTurnProgress();
      this.baseNotice = [text, kind, sticky, detail];
      if (this.readOnly && kind === 'connecting') { text = '未运行'; kind = 'idle'; }
      const state = composerRunState(this.uid, this.agent, 'sdk', this);
      if (state.status) {
        if (kind === 'blocked') text = [state.status.text, text].join('\n');
        else { text = state.status.text; detail = null; }
        kind = state.status.kind;
      }
      this.notice.className = 'sdk-status' + (kind ? ` ${kind}` : '');
      this.notice.dataset.state = kind || 'neutral';
      this.notice.dataset.sticky = sticky ? '1' : '';
      const details = this.pane.querySelector('#sdk-status-menu');
      if (!state.discovering && state.observingAgent && ['idle', 'connecting', 'ready', 'neutral'].includes(kind)) {
        paintComposerAgentStatus(this.notice, this.uid, this.agent, state);
      } else {
        clearTimeout(this.notice._agentStatusTimer);
        this.notice.querySelector('[role=status]').textContent = state.status?.text ?? ConversationUI.statusSummary(text, kind);
        this.notice.title = text;
        this.notice.hidden = !text;
        if (detail ? details._statusDetail?.key !== detail.key
            : !!details._statusDetail || details.textContent !== text) {
          details._statusDetail = detail;
          if (detail) {
            details.dataset.statusLayout = detail.layout;
            detail.render(details);
          } else {
            delete details.dataset.statusLayout;
            details.textContent = text;
          }
          if (details.matches(':popover-open')) this.placeMenu(details, this.notice);
        }
      }
      paintComposerRunControl(this.notice, this.uid, this.agent, 'sdk', state);
      this.updateStatusDisclosure();
      this.layoutToolbar();
      sdkSyncSettings(this);
    },
    clearCommandInput(text) {
      if (this.input?.value !== text) return;
      this.input.value = '';
      this.fitInput();
      if (typeof CodexSdkCompose !== 'undefined') CodexSdkCompose.input(this);
    },
    mountToolbar(generation) {
      this.toolbarBindings = new AbortController();
      for (const [trigger, id] of [['#sdk-more', '#sdk-more-menu'], ['.sdk-status', '#sdk-status-menu']]) {
        const button = this.pane.querySelector(trigger), menu = this.pane.querySelector(id);
        if (button && menu?.hasAttribute('popover')) ConversationUI.bindPopover(button, menu, this.pane);
      }
      window.addEventListener('resize', () => this.closeToolbarMenus(), {signal: this.toolbarBindings.signal});
      this.toolbarObserver = new ResizeObserver(() => {
        if (this.current(generation)) this.layoutToolbar(this.pane.querySelector('.sdk-status-row').clientWidth);
      });
      this.toolbarObserver.observe(this.pane.querySelector('.sdk-status-row'));
      this.toolbarObserver.observe(this.notice);
      this.setNotice(this.readOnly ? '未运行' : '载入中', this.readOnly ? 'idle' : 'connecting');
    },
    pending(uid) {
      return typeof T === 'undefined' || S.sessions.some(row => row.uid === uid) ? null
        : T.sdkSessions?.find(row => row.uid === uid) || null;
    },

    async request(path, body, signal) {
      const response = await fetch(appUrl(path), {
        method: 'POST', headers: {'Content-Type': 'application/json'}, body: JSON.stringify({agent: this.agent || '', ...body}),
        signal,
      });
      let data = null;
      try { data = await response.json(); } catch { /* 下面按 HTTP 状态说明 */ }
      if (!response.ok || !data?.ok) throw Object.assign(new Error(data?.error || `请求失败（HTTP ${response.status}）`), {code: data?.code, status: response.status});
      return data;
    },

    updateBackgroundTasks(raw) {
      const {background_commands, background_timers} = raw;
      if (this.backgroundTasks?.background_commands === background_commands
          && this.backgroundTasks?.background_timers === background_timers) return;
      this.backgroundTasks = {background_commands, background_timers};
      this.paintBackgroundTasks(this.historyEntry);
    },

    paintBackgroundTasks(entry) {
      const live = this.backgroundTasks;
      const recorded = entry?.meta;
      if (!this.notice || (!live && !recorded)) return;
      const liveCommands = live?.background_commands;
      const recordedCommands = recordedBackgroundCommands(recorded);
      let commands = liveCommands ?? recordedCommands;
      if (liveCommands?.length && recordedCommands?.length) {
        const references = new Map(recordedCommands.filter(task => task.ref).map(task => [task.task, task.ref]));
        commands = liveCommands.map(task => !TaskOutput.readable(task) && references.has(task.task)
          ? {...task, ref: references.get(task.task)}
          : task);
      }
      const meta = {
        uid: this.uid, agent_id: this.agent,
        background_commands: commands,
        background_logs: recorded?.background_logs,
        background_timers: live?.background_timers ?? recorded?.background_timers,
      };
      if (paintBackgroundCommands(this.notice.parentElement, {meta, msgs: entry?.msgs}))
        this.layoutToolbar();
    },

    async refreshHistory(generation, afterTurn = false) {
      if (this.pending(this.uid) && !afterTurn) return;
      try {
        if (this.historyReady) {
          const ready = this.historyReady;
          try { if (!await ready) return; }
          catch (error) {
            if (this.historyReady !== ready) return;
            throw error;
          }
          finally { if (this.historyReady === ready) this.historyReady = null; }
          if (!this.current(generation)) return;
        }
        if (afterTurn && this.pendingAtOpen) {
          await loadSessions(true, true);
          if (!this.current(generation)) return;
          // A native fork receipt can precede catalog publication. Its history
          // becomes readable when inventory replaces the pending receipt.
          if (this.pending(this.uid)) return;
          this.pendingAtOpen = false;
          await openSession(this.uid, this.agent, {follow:true, historyMode:'replace'});
        }
        // History is the same native head/tail window as the conversation view.
        // Catch up through its accepted live checkpoint; never fill the gap just
        // because an SDK view opened or a turn completed.
        const key = viewKey(this.uid, this.agent);
        if (afterTurn && cache.has(key)) await syncSession(this.uid, this.agent);
        if (!this.current(generation)) return;
        let cached = cacheGet(key);
        if (!cached) {
          const {data, bytes} = await fetchMessages(this.uid, {agent: this.agent, windowed: true, preview: useCodexPreview(this.uid, this.agent)});
          if (!this.current(generation)) return;
          cacheMessages(key, data, bytes);
          cached = cacheGet(key);
        }
        this.historyFailed = false;
        this.useHistory(cached, true);
      } catch (error) {
        if (this.current(generation)) {
          this.historyFailed = true;
          if (!this.historyData) this.history.innerHTML = `<div class="empty">读取历史失败：${esc(error.message || error)}</div>`;
          this.setNotice(`读取历史失败：${error.message || error}`, 'blocked');
        }
      }
    },

    useHistory(entry, force = false) {
      if (!this.pane || !entry) return;
      if (this.readOnly && this.baseNotice && this.agent)
        this.setNotice(...this.baseNotice);
      const data = this.historyData;
      this.paintBackgroundTasks(entry);
      const backgroundTimers = entry.meta?.background_timers;
      const taskAgents = entry.meta?.background_task_agents;
      const observed = observedConversationActivity(entry.activity, this.uid, this.agent).activity;
      if (!force && this.historyEntry === entry && data?.end === entry.end
          && data.model === entry.meta?.model
          && data.messages === entry.msgs && data.length === entry.msgs.length
          && data.partial === entry.partial
          && data.activity?.state === entry.activity?.state
          && data.activity?.turn_id === entry.activity?.turn_id
          && data.activity?.reason === entry.activity?.reason) {
        // A poll can deliver a fresh activity object without changing history.
        // Keep the text nodes (and an ongoing native drag selection) intact.
        const activityChanged = data.activity !== entry.activity;
        data.activity = entry.activity;
        const timersChanged = (data.backgroundTimers !== backgroundTimers
            && JSON.stringify(data.backgroundTimers) !== JSON.stringify(backgroundTimers))
          || (data.taskAgents !== taskAgents
            && JSON.stringify(data.taskAgents) !== JSON.stringify(taskAgents));
        data.backgroundTimers = backgroundTimers;
        data.taskAgents = taskAgents;
        // CLI-only updates can close a native turn whose ending was never
        // written. They must refresh status even when history is unchanged.
        const observedChanged = data.observedActivity?.state !== observed?.state
          || data.observedActivity?.reason !== observed?.reason;
        data.observedActivity = observed;
        if (observedChanged && !this.connected) this.paintHistory();
        if (this.connected && (activityChanged || observedChanged || timersChanged)) this.paintStatus();
        return;
      }
      this.historyEntry = entry;
      this.historyData = {messages: entry.msgs, partial: entry.partial, model: entry.meta?.model,
        activity: entry.activity, observedActivity: observed, backgroundTimers, taskAgents, end: entry.end, length: entry.msgs.length};
      measureBrowserWork('sdk.history', () => this.paintHistory(),
        {source: this.uid.split(':')[0], messages: entry.msgs.length});
      if(this.connected)this.paintStatus();
    },

    scheduleHistory() {
      clearTimeout(this.historyTimer);
      const generation = this.generation;
      this.historyTimer = setTimeout(() => this.refreshHistory(generation, true), 600);
    },

    setConnected(connected) {
      this.connected = connected;
      if (connected) this.reconnecting = false;
      if (!connected) this.clearTurnProgress();
      if (this.pane) {
        if (!connected) this.pane.querySelector('#sdk-stop').disabled = true;
        if (this === NativeSdkView) NativeSdkControls.paintHistoryAvailability(this);
        sdkSyncSettings(this);
      }
      if (!this.uid || this.agent) return;
      paintItemStatus(document.querySelector(`.item[data-uid="${CSS.escape(this.uid)}"]`));
      if (S.sel === this.uid) paintHeaderTurn();
    },

    nearBottom() {
      const box = this.box;
      return !box || messageScrollState(box).stick;
    },

    scrollBottom() {
      if (this.box) stickBottom(this.box, true);
    },

    openBase(uid, pane, agent, {historyReady = null, readOnly = false} = {}) {
      this.close();
      this.uid = uid; this.agent = agent; this.pane = pane;
      this.historyReady = historyReady; this.readOnly = readOnly;
      this.pendingAtOpen = !agent && !!this.pending(uid);
      return ++this.generation;
    },

    closeBase(closeControls) {
      this.sdkCursor = null;
      this.cancelSnapshotBuild();
      this.setConnected(false);
      if (this.input) PathCompletion.close(this.input);
      CodexSdkCompose.close(this);
      closeControls?.();
      SdkUI.closeToolbar(this);
      this.generation++;
      this.es?.close(); this.es = null;
      this.openRead?.abort(); this.openRead = null;
      clearTimeout(this.historyTimer); clearTimeout(this.reconnectTimer); clearTimeout(this.streamWatchdog);
      disposeMessageObservers(this.box);
      this.operationRecords?.clear();
      this.toolGroupNodes?.clear();
      this.toolGroupChoices?.clear();
      this.messageTimes?.clear?.();
      this.messageTextTimes?.clear?.();
      this.messageTimes = this.messageTextTimes = this.messageTimeHistory = null;
      this.processChoices = this.backgroundTasks = this.baseNotice = this.modelCatalogRequest = null;
      this.pane = this.box = this.history = this.live = this.notice = this.input = null;
      this.uid = ''; this.agent = null; this.historyData = this.historyEntry = this.historyReady = null;
      this.historyFailed = this.openFailed = false;
    },

    async runSend(submit) {
      const generation = this.generation, button = this.pane.querySelector('#sdk-send');
      if (button.disabled) { this.setFeedback(SdkUI.sendUnavailable(this), false, true); return; }
      this.setFeedback('');
      button.disabled = true; button.setAttribute('aria-busy', 'true');
      try { await submit(generation); }
      catch (error) { if (this.current(generation)) this.setFeedback(`发送失败：${error.message}`, true); }
      finally {
        if (this.current(generation)) CodexSdkCompose.failed(this);
        button.disabled = false; button.removeAttribute('aria-busy');
        if (this.current(generation)) sdkSyncSettings(this);
      }
    },

    cancelSnapshotBuild() {
      clearTimeout(this.snapshotBuild?.timer);
      clearTimeout(this.eventDrain?.timer);
      this.snapshotBuild = null;
      if (this.eventDrain !== undefined) this.eventDrain = null;
    },

    scheduleSnapshotPrepare(items, {workName, workMeta, jobExtra, buildItem, onCommit}) {
      const job = {generation: this.generation, index: 0, nodes: new Map(), timer: 0, ...jobExtra};
      this.snapshotBuild = job;
      const prepare = () => {
        if (this.snapshotBuild !== job || !this.current(job.generation)) return;
        measureBrowserWork(workName, () => {
          const start = performance.now();
          do { buildItem(items[job.index++], job.nodes); }
          while (job.index < items.length && performance.now() - start < 8);
        }, workMeta);
        if (job.index < items.length) { job.timer = setTimeout(prepare, 0); return; }
        this.snapshotBuild = null;
        onCommit(job);
      };
      job.timer = setTimeout(prepare, 0);
    },

    restoreHistoryWatch() {
      if (this.pane && this.uid === S.sel && this.agent === S.agent && !_es)
        watchSession(this.uid, this.agent);
    },

    openSdkEventStream(generation, endpoint, params, {onResumed, onStall, onPacket, onError}) {
      const uid = this.uid;
      const query = new URLSearchParams({uid, agent: this.agent || '', ...params, resume: '1'});
      if (this.sdkCursor) query.set('cursor', this.sdkCursor);
      identifySdkStream(query, uid);
      if (uid === S.sel && this.agent === S.agent) closeWatch();
      const es = new EventSource(appUrl(`${endpoint}?${query}`));
      this.es = es;
      const restoreHistory = () => {
        if (es.readyState === EventSource.CLOSED && this.current(generation)) this.restoreHistoryWatch();
      };
      const activity = () => {
        if (!this.current(generation) || this.es !== es) return;
        clearTimeout(this.streamWatchdog);
        this.streamWatchdog = setTimeout(() => {
          if (!this.current(generation) || this.es !== es) return;
          browserAuditEvent('sdk.stream.reconnect', {reason: 'heartbeat_timeout'}, {uid});
          onStall(es, query);
          restoreHistory();
        }, 30000);
      };
      es.addEventListener('resumed', () => {
        if (!this.current(generation) || this.es !== es) return;
        activity();
        onResumed?.();
        this.setConnected(true);
        this.paintStatus();
      });
      es.addEventListener('heartbeat', activity);
      es.addEventListener('sdk', event => {
        if (!this.current(generation) || this.es !== es) return;
        let packet;
        try { packet = JSON.parse(event.data); } catch { return; }
        activity();
        onPacket(packet, event, es);
        restoreHistory();
      });
      es.onerror = () => {
        if (!this.current(generation) || this.es !== es) return;
        onError(es, query);
        restoreHistory();
      };
      activity();
      return {es, query};
    },

    async answerRequest(endpoint, request, result, card) {
      const generation = this.generation;
      const controls = card.querySelectorAll('button, input, textarea');
      controls.forEach(control => { control.disabled = true; });
      try {
        await this.request(endpoint, {uid: this.uid, key: request.key, result});
        card.classList.add('sdk-answered');
      } catch (error) {
        if (this.current(generation)) {
          controls.forEach(control => { control.disabled = false; });
          this.setFeedback(`回答失败：${error.message}`, true);
        }
      }
    },

  },
  appendQuestionFields(body, questions, {namePrefix, codex = false, formatAnswer}) {
    return questions.map((field, index) => {
      const group = document.createElement('fieldset');
      group.className = 'sdk-question';
      const title = codex ? field.question : (field.question || field.title || field.key || '回答');
      const legend = document.createElement('legend');
      legend.textContent = [field.header, title].filter(Boolean).join(' · ');
      group.append(legend);
      const multiple = !codex && Boolean(field.multiSelect || field.multiple || field.type === 'array');
      const name = codex ? `${namePrefix}-${field.id}` : `${namePrefix}-${index}`;
      for (const option of field.options || []) {
        const label = document.createElement('label'), input = document.createElement('input');
        const value = codex ? option.label : (typeof option === 'string' ? option : option.value ?? option.label ?? option.id);
        input.type = multiple ? 'checkbox' : 'radio';
        input.name = name;
        input.value = String(value);
        label.append(input, ` ${codex ? option.label : (typeof option === 'string' ? option : option.label || option.title || String(value))}`);
        if (option.description) label.title = option.description;
        group.append(label);
      }
      let other = null;
      if (!codex || field.isOther || !(field.options || []).length) {
        other = document.createElement('input');
        other.type = codex && field.isSecret ? 'password' : 'text';
        other.placeholder = (field.options || []).length ? '其他答案' : '输入答案';
        if (!codex) other.setAttribute('aria-label', title);
        group.append(other);
      }
      body.append(group);
      return () => {
        const picked = [...group.querySelectorAll('input:checked')].map(input => input.value);
        const typed = other?.value.trim() || '';
        return formatAnswer(field, index, {picked, typed, multiple});
      };
    });
  },
  paintBackgroundStatus(notice, label, text, detail = null) {
    const row = notice.parentElement;
    let button = row.querySelector('.sdk-background-status');
    let menu = row.querySelector('.sdk-background-status-menu');
    if (!label) {
      if (button) button.hidden = true;
      if (menu?.matches(':popover-open')) menu.hidePopover();
      return;
    }
    if (!button) {
      button = el('button', 'btn sdk-background-status');
      button.type = 'button';
      menu = el('div', 'new-model-menu sdk-toolbar-menu sdk-status-menu sdk-background-status-menu');
      menu.id = `${row.id || 'sdk'}-background-status-menu`;
      menu.setAttribute('popover', 'auto');
      menu.setAttribute('role', 'dialog');
      menu.setAttribute('aria-label', '后台状态详情');
      button.setAttribute('aria-controls', menu.id);
      button.setAttribute('aria-haspopup', 'dialog');
      button.setAttribute('aria-expanded', 'false');
      notice.after(button, menu);
      ConversationUI.bindPopover(button, menu, row);
    }
    button.hidden = false;
    if (button.textContent !== label) button.textContent = label;
    button.title = text;
    if (detail ? menu._statusDetail?.key !== detail.key : menu._statusDetail || menu.textContent !== text) {
      menu._statusDetail = detail;
      if (detail) {
        menu.dataset.statusLayout = detail.layout;
        detail.render(menu);
      } else {
        delete menu.dataset.statusLayout;
        menu.textContent = text;
      }
      if (menu.matches(':popover-open')) ConversationUI.placePopover(menu, button);
    }
  },

  layoutFooter(view, controls) {
    view.footerLayoutControls = controls;
    if (view.footerLayoutFrame != null) return;
    const pane = view.pane;
    view.footerLayoutFrame = requestAnimationFrame(() => {
      view.footerLayoutFrame = null;
      const latest = view.footerLayoutControls;
      view.footerLayoutControls = null;
      if (view.pane === pane && pane?.isConnected) this.layoutFooterNow(view, latest);
    });
  },
  layoutFooterNow(view, controls) {
    const row = view.pane.querySelector('.sdk-status-row'), gauges = row.querySelector('.sdk-gauges');
    const pickers = row.querySelector('.sdk-pickers'), menu = view.pane.querySelector('#sdk-more-menu');
    const trigger = view.pane.querySelector('#sdk-more');
    const list = controls.filter(Boolean);
    const rowWidth = row.clientWidth;
    if (row.dataset.footerWidth && Number(row.dataset.footerWidth) !== rowWidth) view.closeToolbarMenus();
    // Reparenting overflow controls would dismiss their nested popover and lose the search.
    const openModelMenu = row.querySelector('#sdk-model-menu:popover-open');
    if (openModelMenu) {
      ConversationUI.placePopover(openModelMenu, row.querySelector('#sdk-model-pick'), 360);
      return;
    }
    const controlMeta = n => {
      const modelSelect = n.id === 'sdk-model' ? n : n.querySelector('#sdk-model');
      if (!modelSelect) return [n.hidden, n.textContent, n.querySelector('select')?.value];
      const pick = n.querySelector('#sdk-model-pick');
      const selectedText = modelSelect.selectedOptions[0]?.textContent || '';
      const visibleKey = modelSelect.hidden
        ? (pick?.firstElementChild?.textContent || '')
        : (modelSelect._modelBaseLen === modelSelect.options.length && modelSelect._modelBaseKey != null
          ? modelSelect._modelBaseKey : modelSelect.textContent);
      return [n.hidden, modelSelect.hidden, pick?.hidden, modelSelect.value, selectedText, visibleKey];
    };
    const controlsMetaKey = JSON.stringify([rowWidth, row.querySelector('.composer-run-action')?.hidden,
      [...menu.querySelectorAll('.sdk-control-note, .sdk-reset, .sdk-other-quotas')].map(n => [n.hidden, n.textContent]),
      list.map(controlMeta)]);
    const background = row.querySelector('.sdk-background-status:not([hidden])');
    const signature = JSON.stringify([view.notice.textContent, background?.textContent, gauges.textContent,
      row.querySelector(':scope > .sdk-credits')?.textContent,
      row.querySelector('.background-commands')?.textContent, controlsMetaKey]);
    const hadLayout = Boolean(row.dataset.footerLayout);
    if (row.dataset.footerLayout === signature) return;
    row.dataset.footerLayout = signature;
    if (gauges.tabIndex !== 0) gauges.tabIndex = 0;
    row.dataset.footerWidth = rowWidth;
    const actionsBox = view.pane.querySelector('#sdk-actions');
    const overflow = control => control.classList.contains('sdk-action') ? actionsBox : menu;
    const zoom = row.currentCSSZoom || 1;
    const fits = () => row.scrollWidth <= row.clientWidth + 1 && gauges.scrollWidth <= gauges.clientWidth + 1;
    const rowSlack = () => {
      const metricsKey = `${rowWidth}|${zoom}`;
      let metrics = row._footerMetrics;
      if (!metrics || metrics.key !== metricsKey) {
        const style = getComputedStyle(row);
        metrics = row._footerMetrics = {
          key: metricsKey,
          pad: (parseFloat(style.paddingLeft) || 0) + (parseFloat(style.paddingRight) || 0),
          gap: parseFloat(style.columnGap) || 0,
        };
      }
      let used = metrics.pad, count = 0;
      for (const child of row.children) {
        if (child.hidden || child.style.display === 'none') continue;
        const rect = child.getBoundingClientRect();
        if (!rect.width && !rect.height && getComputedStyle(child).display === 'none') continue;
        used += rect.width / zoom;
        count++;
      }
      if (count > 1) used += metrics.gap * (count - 1);
      return row.clientWidth - used;
    };
    const prev = row._footerState;
    if (hadLayout && prev && prev.controlsMetaKey === controlsMetaKey
        && prev.nodes.length === list.length && prev.nodes.every((n, i) => n === list[i])
        && list.every((n, i) => n.parentElement === (i < prev.keep ? pickers : overflow(n)))) {
      if (fits()) {
        const slack = (prev.keep === list.length && trigger.hidden) || prev.keep < list.length ? rowSlack() : 0;
        if (prev.keep === list.length) {
          if (!trigger.hidden || slack >= (prev.triggerReserve || 38)) return;
        } else if (slack + 2 < prev.nextOverflowWidth) {
          return;
        }
      }
    }
    // Start with status, usage and ⋯; optional controls never displace usage.
    const focusedModel = row.querySelector('#sdk-model-pick:focus');
    if (trigger.hidden) trigger.hidden = false;
    for (const control of list) {
      if (!control.matches('.new-effort')) continue;
      const select = control.querySelector('select');
      let label = control.querySelector(':scope > .visually-hidden, :scope > .sdk-picker-label');
      if (!label && select) {
        label = el('span', '', select.getAttribute('aria-label') || control.title);
        control.prepend(label);
      }
      if (label) {
        label.classList.add('visually-hidden');
        label.classList.remove('sdk-picker-label');
      }
    }
    const anchor = pickers.querySelector('.sdk-fixed-action') || trigger;
    let cursor = anchor;
    for (let i = list.length - 1; i >= 0; i--) {
      const control = list[i];
      if (control.parentElement !== pickers || control.nextElementSibling !== cursor) {
        pickers.insertBefore(control, cursor);
      }
      cursor = control;
    }
    let keep = list.length;
    const widths = new Array(list.length).fill(0);
    let pickersGap = 0;
    const rCw = row.clientWidth, rSw = row.scrollWidth, gCw = gauges.clientWidth, gSw = gauges.scrollWidth;
    const triggerReserve = Math.ceil(((trigger.getBoundingClientRect().width / zoom) || 24) + 14);
    if (rSw > rCw + 1 || gSw > gCw + 1) {
      pickersGap = parseFloat(getComputedStyle(pickers).columnGap) || 0;
      for (let i = 0; i < list.length; i++) {
        widths[i] = list[i].hidden ? 0 : list[i].getBoundingClientRect().width / zoom;
      }
      const excess = Math.max(0, rSw - rCw) + Math.max(0, gSw - gCw);
      let saved = 0;
      while (keep > 0 && saved < excess - 1) {
        keep--;
        if (widths[keep] > 0) saved += widths[keep] + pickersGap;
      }
      for (let i = keep; i < list.length; i++) overflow(list[i]).append(list[i]);
      while (keep > 0 && !fits()) {
        keep--;
        const control = list[keep], target = overflow(control);
        const nextSibling = list.slice(keep + 1).find(c => overflow(c) === target) || null;
        target.insertBefore(control, nextSibling);
      }
      while (keep < list.length) {
        const candidate = list[keep];
        if (!candidate.hidden && saved - (widths[keep] + pickersGap) < excess - 2) break;
        pickers.insertBefore(candidate, anchor);
        if (!fits()) {
          const target = overflow(candidate);
          const nextSibling = list.slice(keep + 1).find(c => overflow(c) === target) || null;
          target.insertBefore(candidate, nextSibling);
          break;
        }
        if (widths[keep] > 0) saved -= widths[keep] + pickersGap;
        keep++;
      }
    }
    const overflowPickers = list.filter(control => control.matches('.new-effort') && control.parentElement === menu);
    if (overflowPickers.length) menu.prepend(...overflowPickers);
    for (const control of list) {
      if (!control.matches('.new-effort')) continue;
      const inMenu = control.parentElement === menu;
      const label = control.querySelector(':scope > .visually-hidden, :scope > .sdk-picker-label');
      label?.classList.toggle('visually-hidden', !inMenu);
      label?.classList.toggle('sdk-picker-label', inMenu);
    }
    // Empty wrappers and hidden reset cards are not menu contents. The same
    // contents decide both disclosure visibility and boundaries between groups.
    const hasContent = node => !node.hidden && (node.matches('button, input, select, textarea')
      || [...node.childNodes].some(child => child.nodeType === Node.TEXT_NODE
        ? !!child.textContent.trim() : child.nodeType === Node.ELEMENT_NODE && hasContent(child)));
    const hasChildContent = parent => [...parent.childNodes].some(child =>
      child.nodeType === Node.TEXT_NODE ? !!child.textContent.trim()
        : child.nodeType === Node.ELEMENT_NODE && hasContent(child));
    for (const group of menu.querySelectorAll(':scope > #sdk-actions, :scope > #sdk-permissions')) {
      const nextHidden = !hasChildContent(group);
      if (group.hidden !== nextHidden) group.hidden = nextHidden;
    }
    const quotaSection=menu.querySelector(':scope > .sdk-other-quotas');
    if(quotaSection)quotaSection.classList.toggle('sdk-quota-separated',
      [...menu.children].slice(0,[...menu.children].indexOf(quotaSection)).some(hasContent));
    const nextTriggerHidden = !hasChildContent(menu);
    if (trigger.hidden !== nextTriggerHidden) trigger.hidden = nextTriggerHidden;
    if (trigger.hidden && menu.matches(':popover-open')) {
      menu.hidePopover();
      view.input?.focus();
    }
    if (focusedModel && document.activeElement !== focusedModel) {
      (focusedModel.getClientRects().length ? focusedModel : trigger).focus({preventScroll: true});
    }
    let nextOverflowWidth = Infinity;
    for (let i = keep; i < list.length; i++) {
      if (!list[i].hidden) { nextOverflowWidth = (widths[i] || 0) + pickersGap; break; }
    }
    row._footerState = {controlsMetaKey, nodes: list, keep, nextOverflowWidth, triggerReserve};
  },
};

function sdkSettingValue(view, key, current) {
  view.nativeSettingValues.set(key, current);
  const pending = view.settingChoices.get(key);
  if (!pending) return current;
  if (current === pending.value || (pending.original != null && pending.original !== '' && current !== pending.original)) pending.observed = true;
  if (pending.accepted && pending.observed) { view.settingChoices.delete(key); return current; }
  return pending.value;
}

async function sdkUpdateSettings(view, values, request, paint) {
  if (view.settingChoices.size) throw new Error('设置正在等待原生确认，请稍后再修改');
  const generation = view.generation, choices = view.settingChoices;
  const updates = Object.entries(values).map(([key, value]) => {
    const pending = {value, original: view.nativeSettingValues.get(key), accepted: false, observed: false};
    choices.set(key, pending); return [key, pending];
  });
  paint();
  try {
    await request();
    if (!view.current(generation)) return;
    for (const [, pending] of updates) pending.accepted = true;
  } catch (error) {
    for (const [key, pending] of updates) if (choices.get(key) === pending) choices.delete(key);
    throw error;
  } finally { if (view.current(generation)) paint(); }
}

function sdkSyncSettings(view) {
  SdkUI.syncTitleRename();
  if (!view.pane) return;
  const pending = view.settingChoices?.size > 0;
  const unavailable = view.readOnly || !view.connected;
  for (const select of view.pane.querySelectorAll('#sdk-model, #sdk-effort, #sdk-mode, #sdk-tier, #sdk-control-approval, #sdk-control-sandbox, select[id^="native-sdk-"]')) {
    select.disabled = unavailable || pending;
    if (pending) select.setAttribute('aria-busy', 'true'); else select.removeAttribute('aria-busy');
  }
  view.syncModelPicker?.();
  const button = view.pane.querySelector('#sdk-send');
  button.disabled = unavailable || pending || !!view.stopped || !!CodexSdkCompose.states.get(view)?.sending
    || button.hasAttribute('aria-busy');
  const reason = button.disabled ? SdkUI.sendUnavailable(view) : '';
  if (button.disabled) button.title = reason;
  else SdkUI.paintSend(view);
  const feedback = view.pane.querySelector('.sdk-input-feedback[data-send-unavailable]');
  if (feedback && feedback.textContent !== reason) view.setFeedback(reason, false, !!reason);
  CodexSdkCompose.states.get(view)?.initialSendReady?.();
}

Object.assign(SdkUI, {sdkSettingValue, sdkUpdateSettings, sdkSyncSettings});
