'use strict';

// SDK and the transitional conversation view edit the same server-owned draft.
// Reuse its CAS saves, private staging, resumable uploads and attachment cards.
const CodexSdkCompose = {
  states: new WeakMap(),

  mount(view) {
    const state = {uid: view.uid, input: view.input, pane: view.pane, sending: false};
    this.states.set(view, state);
    state.input.disabled = true;
    state.ready = new Promise(resolve => {
      const start = () => {
        if (this.states.get(view) !== state) { resolve(); return; }
        if (SdkView.historyOnlyReason(view.uid, view.agent)) {
          state.input.placeholder = '只读子会话';
          resolve(); return;
        }
        if (view.agent || typeof composerDraft !== 'function' || !conversationSendEnabled()
            || (HUB_MODE && Nodes.capabilities[nodeOf(state.uid)]?.conversation_send !== true)) {
          state.input.disabled = !!view.externalObserved;
          resolve(); return;
        }
        state.draft = composerDraft(state.uid);
        this.controls(view, state);
        state.follow = () => {
          if (document.hidden || SessionDockNetwork.paused || globalThis.SessionDockSleep?.sleeping) return;
          void this.follow(view);
        };
        state.scheduleFollow = () => {
          clearTimeout(state.timer);
          if (this.states.get(view) !== state) return;
          const delay = typeof uiEventsReady !== 'undefined' && uiEventsReady ? 30000 : 5000;
          state.timer = setTimeout(() => {
            if (this.states.get(view) !== state) return;
            if (!document.hidden && !SessionDockNetwork.paused && !globalThis.SessionDockSleep?.sleeping) {
              void this.follow(view).finally(() => state.scheduleFollow());
            } else {
              state.scheduleFollow();
            }
          }, delay);
        };
        window.addEventListener('focus', state.follow);
        window.addEventListener('online', state.follow);
        document.addEventListener('visibilitychange', state.follow);
        state.scheduleFollow();
        hydrateComposerDraft(state.uid).then(() => {
          if (this.states.get(view) === state) this.paint(view, state);
          resolve();
        });
      };
      // app.js can restore an SDK page before the later deferred term.js has
      // initialized the shared draft store. Never touch its lexical state early.
      if (typeof composerDraft !== 'function' && document.readyState !== 'complete')
        document.addEventListener('DOMContentLoaded', start, {once: true});
      else start();
    });
  },

  close(view) {
    const state = this.states.get(view);
    if (!state) return;
    state.initialSendReady?.(false);
    clearTimeout(state.timer);
    window.removeEventListener('focus', state.follow);
    window.removeEventListener('online', state.follow);
    document.removeEventListener('visibilitychange', state.follow);
    state.unbind?.abort();
    this.states.delete(view);
  },

  async sendInitial(view, uid) {
    const state = this.states.get(view);
    if (state?.uid !== uid) return;
    await state?.ready;
    if (!state || this.states.get(view) !== state) return;
    // Creating/opening an SDK instance does not await its first event snapshot.
    // Keep the saved continuation until the ordinary SEND controls are ready.
    const ready = await new Promise(resolve => {
      state.initialSendReady = (active = true) => {
        if (!active || view.openFailed || view.stopped || view.readOnly) {
          delete state.initialSendReady;
          resolve(false);
        } else if (view.connected && !state.input.disabled
            && !state.pane.querySelector('#sdk-send').disabled) {
          delete state.initialSendReady;
          resolve(true);
        }
      };
      state.initialSendReady();
    });
    if (ready && this.states.get(view) === state) await view.send();
  },

  controls(view, state) {
    const composer = state.pane.querySelector('#sdk-composer');
    state.cards = document.createElement('div');
    state.cards.id = 'sdk-compose-items';
    state.cards.setAttribute('aria-live', 'polite');
    composer.querySelector('.composer-row').before(state.cards);
    const picker = document.createElement('div');
    picker.className = 'attach-picker';
    picker.innerHTML = `<button class="btn" id="sdk-add" type="button" title="添加附件或引用" aria-label="添加附件或引用" aria-expanded="false">
      <svg class="ui-icon" aria-hidden="true"><use href="#i-plus"/></svg></button>
      <div class="attach-menu hidden" id="sdk-attach-menu" role="menu">
        <button type="button" data-attach="image" role="menuitem"><span>▧</span>图片</button>
        <button type="button" data-attach="file" role="menuitem"><span>⌑</span>文件</button>
        <button type="button" data-attach="quote" role="menuitem"><span>❝</span>引用文字</button>
      </div><input id="sdk-file" type="file" multiple hidden>`;
    composer.querySelector('.composer-row').prepend(picker);
    state.add = picker.querySelector('#sdk-add');
    state.unbind = new AbortController();
    bindTermAttachPicker({
      button: state.add, menu: picker.querySelector('#sdk-attach-menu'), fileInput: picker.querySelector('#sdk-file'),
      outsideRoot: document, pickerSelector: '#sdk-composer .attach-picker',
      pasteTarget: state.input, dropZone: composer, addFiles: files => this.add(view, state, files),
      signal: state.unbind.signal,
      onAction: type => {
        if (type !== 'quote') return false;
        state.draft.quotes.push({id: crypto.randomUUID(), text: ''});
        this.save(view, state);
        state.cards.querySelector('.draft-quote:last-of-type textarea')?.focus();
        return true;
      },
    });
  },

  observeSave(view, state, saving, full = false) {
    const upgrade = Boolean(full || state.draft?.attachments?.some(
      item => item.uploaded?.upload_id && item.status === 'failed'));
    if (state.observedSave?.promise === saving) {
      if (upgrade) state.observedSave.full = true;
      return saving;
    }
    const entry = {promise: saving, full: upgrade};
    state.observedSave = entry;
    saving.then(() => {
      if (state.observedSave === entry) state.observedSave = null;
      if (this.states.get(view) !== state) return;
      if (entry.full) this.paint(view, state);
      else if (state.cards && state.draft) renderSavedComposerInputs(state.cards, state.draft);
    });
    return saving;
  },

  input(view) {
    const state = this.states.get(view);
    if (!state?.draft) return;
    state.draft.text = state.input.value;
    this.observeSave(view, state, persistComposerDraft(state.uid), false);
  },

  save(view, state) {
    const saving = persistComposerDraft(state.uid);
    this.paint(view, state);
    return this.observeSave(view, state, saving, true);
  },

  add(view, state, files) {
    if (state.draft.loading || this.states.get(view) !== state) return;
    const before = new Set(state.draft.attachments);
    addDraftFiles(state.draft, files);
    this.save(view, state);
    for (const attachment of state.draft.attachments) {
      if (!before.has(attachment)) stageComposerAttachment(attachment, state.uid,
        {render: () => this.paint(view, state)});
    }
  },

  insert(view, state, number) {
    const input = state.input;
    input.setRangeText(`[附件${number}]`, input.selectionStart, input.selectionEnd, 'end');
    input.focus(); this.input(view); view.fitInput();
  },

  remove(view, state, id) {
    const attachment = state.draft.attachments.find(item => item.id === id);
    if (!attachment) return;
    attachment.cancelUpload?.();
    if (attachment.preview) URL.revokeObjectURL(attachment.preview);
    state.draft.attachments = state.draft.attachments.filter(item => item.id !== id);
    discardStagedAttachment(attachment, this.save(view, state));
  },

  paint(view, state = this.states.get(view)) {
    if (!state?.draft || this.states.get(view) !== state) return;
    const draft = state.draft;
    const focused = document.activeElement;
    const focusedQuote = focused?.closest?.('.draft-quote')?.dataset.quoteId;
    const selection = focusedQuote ? [focused.selectionStart, focused.selectionEnd] : null;
    if (state.input.value !== draft.text) { PathCompletion.close(view.input); state.input.value = draft.text; view.fitInput(); }
    state.input.disabled = !!draft.loading || !!view.externalObserved;
    state.add.disabled = !!draft.loading || !!view.externalObserved;
    renderAttachmentCards(state.cards, draft.attachments, {
      uid: state.uid, render: () => this.paint(view, state),
      onInsert: number => this.insert(view, state, number),
      onRemove: id => this.remove(view, state, id),
      onRetry: attachment => stageComposerAttachment(attachment, state.uid,
        {render: () => this.paint(view, state)}),
    });
    for (const quote of draft.quotes) {
      const card = el('div', 'draft-card draft-quote');
      card.dataset.quoteId = quote.id;
      const mark = el('span', '', '❝'), input = document.createElement('textarea');
      input.value = quote.text; input.placeholder = '粘贴或输入要引用的文字';
      input.setAttribute('aria-label', '引用文字');
      // Save without rebuilding the focused textarea on every keystroke.
      input.oninput = () => { quote.text = input.value; persistComposerDraft(state.uid); };
      const remove = el('button', 'draft-remove', '×');
      remove.type = 'button'; remove.title = remove.ariaLabel = '移除引用';
      remove.onclick = () => {
        draft.quotes = draft.quotes.filter(item => item.id !== quote.id);
        this.save(view, state);
      };
      card.append(mark, input, remove); state.cards.append(card);
      if (quote.id === focusedQuote) {
        input.focus({preventScroll: true}); input.setSelectionRange(...selection);
      }
    }
    renderSavedComposerInputs(state.cards, draft);
  },

  async follow(view, pushed = false) {
    const state = this.states.get(view);
    if (!state?.draft || state.sending || document.hidden
        || SessionDockNetwork.paused || globalThis.SessionDockSleep?.sleeping) return;
    const wasHydrating = Boolean(state.draft.loading || state.draft.loadFailed);
    await hydrateComposerDraft(state.uid, true);
    if (this.states.get(view) !== state) return;
    const settled = wasHydrating && !state.draft.loading && !state.draft.loadFailed;
    // The shared follow routine retains local File objects and refuses to
    // replace local edits while their CAS save is still pending.
    const changed = await followServerDraft(state.uid, pushed ? Infinity : null);
    if (this.states.get(view) !== state) return;
    if ((changed || settled) && !state.cards.contains(document.activeElement)) this.paint(view, state);
  },

  async collect(view) {
    const state = this.states.get(view);
    await state?.ready;
    if (!state || this.states.get(view) !== state) throw new Error('会话已切换，输入仍保留在原会话草稿中');
    const uid = state.uid, draft = state.draft;
    if (!draft) return state.input.value.trim() ? {uid, text: state.input.value, attachments: [], quotes: [], state} : null;
    if (draft.loading || draft.loadFailed) throw new Error(draft.storageError || '草稿尚未读取完成');
    const text = state.input.value, files = [...draft.attachments];
    const quotes = draft.quotes.map(item => ({id: item.id, text: item.text})).filter(item => item.text.trim());
    if (!text.trim() && !files.length && !quotes.length) return null;
    state.sending = true;
    try {
      const attachments = [];
      for (const attachment of files) {
        if (attachment.staging) await attachment.staging;
        if (attachment.uploadCancelled) throw new Error('附件上传已取消；输入已保留。');
        const uploaded = await uploadComposerAttachment(attachment, uid, null,
          {render: () => this.paint(view, state)});
        attachments.push({upload_id: uploaded.upload_id, number: attachment.number});
      }
      if (!await persistComposerDraft(uid)) throw new Error(draft.storageError || '草稿尚未保存');
      return {uid, text, attachments, quotes, draft_revision: draft.revision, files, draft, state};
    } catch (error) { state.sending = false; throw error; }
  },

  async recall(view, text, cancel) {
    const state = this.states.get(view);
    await state?.ready;
    if (!state || this.states.get(view) !== state) return;
    if (state.draft?.loading || state.draft?.loadFailed)
      throw new Error(state.draft.storageError || '草稿尚未读取完成');
    await cancel();
    // The user may type or switch sessions while cancellation is in flight.
    // Restore into the original draft, without replacing subsequent edits.
    const draft = state.draft;
    const current = draft ? draft.text : state.input.value;
    const restored = current === text ? current : [current, text].filter(Boolean).join('\n\n');
    delete (draft || state).sdkSubmission;
    if (draft) {
      draft.text = restored;
      const saved = await persistComposerDraft(state.uid);
      if (this.states.get(view) === state) this.paint(view, state);
      if (!saved) throw new Error(draft.storageError || '撤回内容尚未保存，请保留当前页面');
    } else state.input.value = restored;
    if (this.states.get(view) === state) {
      view.fitInput(); state.input.focus();
      view.setNotice('已撤回到输入框，可编辑后重新发送');
    }
  },

  async sent(view, payload) {
    if (!payload) return;
    const state = this.states.get(view);
    if (payload.draft) await consumeComposerSubmission(payload.uid, payload.text, payload.files, payload.quotes);
    else if (state?.uid === payload.uid && state.input.value === payload.text) state.input.value = '';
    if (state === payload.state) state.sending = false;
    if (state?.uid === payload.uid) { this.paint(view, state); view.fitInput(); }
  },

  async accepted(view, payload, response, requestId) {
    if (response.raw?.state !== 'cancelled') return true;
    // A lost cancel reply can leave the draft pointing at a cancelled receipt.
    // Keep every draft field, but let the next explicit SEND use a fresh ID.
    const holder = payload.draft || payload.state;
    if (holder.sdkSubmission?.id === requestId) {
      delete holder.sdkSubmission;
      if (payload.draft && !await persistComposerDraft(payload.uid))
        throw new Error(payload.draft.storageError || '草稿尚未保存');
    }
    if (this.states.get(view) === payload.state)
      view.setFeedback('该消息已撤销，草稿已保留；请再次发送。', true);
    return false;
  },

  async submission(payload, model, effort, agent, operation) {
    const holder = payload.draft || payload.state;
    const key = JSON.stringify({uid: payload.uid, agent, text: payload.text,
      attachments: payload.attachments, quotes: payload.quotes, model, effort, ...(operation ? {operation} : {})});
    let previousKey = holder.sdkSubmission?.key;
    // Server-originated report drafts contain the node-local identity. A Hub
    // presentation prefix must not turn a retry into a second SDK submission.
    if (previousKey && nodeOf(payload.uid)) {
      try {
        const previous = JSON.parse(previousKey);
        if (previous.uid === payload.uid.replace(':' + nodeOf(payload.uid) + '~', ':')) {
          previous.uid = payload.uid;
          previousKey = JSON.stringify(previous);
        }
      } catch {}
    }
    if (previousKey !== key) holder.sdkSubmission = {key, id: crypto.randomUUID()};
    if (payload.draft && !await persistComposerDraft(payload.uid))
      throw new Error(payload.draft.storageError || '草稿尚未保存');
    return holder.sdkSubmission.id;
  },

  failed(view) {
    const state = this.states.get(view);
    if (state) state.sending = false;
  },
};
