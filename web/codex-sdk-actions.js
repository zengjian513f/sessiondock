'use strict';

// Native conversation actions share the SDK composer and existing dialogs.
const CodexSdkActions = {
  dialog: null, pending: false,

  mount(view) {
    const holder = view.pane?.querySelector('#sdk-more-menu');
    if (!holder) return;
    const actions = document.createElement('div');
    actions.id = 'sdk-actions'; actions.setAttribute('role', 'group');
    actions.setAttribute('aria-label', '会话操作');
    for (const [action, text, tooltip] of [
      ['compact', '压缩上下文', '压缩上下文：压缩早期对话历史以释放上下文窗口空间（/compact）'],
      ['review', '代码审查', '代码审查：选择未提交改动、分支对比、指定提交或自定义要求发起审查（/review）'],
    ]) {
      const button = document.createElement('button');
      button.type = 'button'; button.className = 'new-model-option sdk-action';
      button.dataset.sdkAction = action; button.title = tooltip; button.setAttribute('aria-label', text);
      button.innerHTML = uiIcon({compact:'compact', review:'review'}[action]);
      const label = document.createElement('span'); label.className = 'sdk-action-label'; label.textContent = text;
      button.append(label);
      button.onclick = () => {
        view.closeToolbarMenus();
        void this.command(view, `/${action}`);
      };
      actions.append(button);
    }
    holder.append(actions);
    this.paint(view);
  },

  close() {
    this.dialog?.close();
    this.dialog?.remove();
    this.dialog = null;
    this.pending = false;
  },

  paint(view) {
    CodexSdkGoal.paint(view);
    for (const button of view.pane?.querySelectorAll('[data-sdk-action]') || [])
      button.disabled = !view.summary || !!this.pending;
  },

  // Returns true only for these exact slash commands; quoted prose is chat.
  async command(view, text, {preserveDraft = false} = {}) {
    const match = /^\/(fork|revert|compact|review|rename|goal)(?:\s+([\s\S]*))?$/.exec(text.trimEnd());
    if (!match) return false;
    if (match[1] === 'goal') return CodexSdkGoal.command(view, text, (match[2] || '').trim());
    if (this.pending) { view.setNotice('会话操作正在进行，请稍候。'); return true; }
    const action = match[1], argument = (match[2] || '').trim();
    const uid = view.uid, generation = view.generation, input = view.input;
    const current = () => view.current(generation) && view.uid === uid;
    const operation = {};
    this.pending = operation;
    this.paint(view);
    let succeeded = false;
    const requestId = crypto.randomUUID();
    const renameAudit = (phase,data={}) => { if(action==='rename') browserAuditEvent('sdk.rename.'+phase,{source:'codex',...data},{uid,requestId}); };
    renameAudit('invoked',{dialog:!argument});
    try {
      if (action === 'fork') {
        if (!await appConfirm(argument ? '从指定轮次创建分支？原会话保持不变。' : '创建当前会话的分支？将在新会话中继续，原会话保持不变。', {ok:'分支'})) return true;
        if (!current()) return true;
        const response = await view.request('api/codex-sdk/fork', {uid, last_turn_id: argument || null});
        if (!current()) return true;
        // Clear the source command before opening the new session (draft hooks).
        if (input?.value === text) {
          input.value = ''; view.fitInput();
          if (typeof CodexSdkCompose !== 'undefined') CodexSdkCompose.input(view);
        }
        await this.openFork(view, response);
        return true;
      }
      if (action === 'rename') {
        let name = argument;
        if (!name) {
          const modal = this.form('重命名会话', '输入此 Codex 会话的新名称。', '保存');
          const field = document.createElement('input');
          field.className = 'new-model-search'; field.setAttribute('aria-label', '会话名称'); field.required = true;
          field.value = view.summary?.resume?.thread?.name || S.sessions.find(session => session.uid === uid)?.title || '';
          modal.fields.append(field);
          modal.form.onsubmit = event => { event.preventDefault(); if (field.value.trim()) modal.finish(field.value.trim()); };
          field.focus(); field.select();
          name = await modal.answer;
        }
        if (!name || !current()) { renameAudit('finished',{outcome:name?'session_changed':'cancelled'}); return true; }
        renameAudit('requested',{title_length:name.length});
        await view.request('api/codex-sdk/rename', {uid, name, request_id:requestId});
        renameAudit('finished',{outcome:'succeeded'});
        succeeded = true;
        if (current()) SdkUI.logOperation(view, '会话已重命名。');
        await loadTermList(true);
        await loadSessions(true, true);
        const pending = view.pending(uid);
        if (current() && !view.agent && pending) {
          document.querySelector('#detail > .dhead')?.replaceWith(head(pending, 0));
          layoutSessionHead();
        }
      } else if (action === 'revert') {
        const turn = argument || await this.chooseRevert(view);
        if (!turn || !current()) return true;
        if (argument && !await appConfirm(`回退对话到此轮之前？\n\n将移除 ${turn} 及之后的对话，仅修改会话历史，不回滚工作区文件。`, {ok:'回退'})) return true;
        if (!current()) return true;
        operation.timelineUid = uid;
        const boundary = {after: SdkUI.operationBoundary(view, turn)};
        await view.request('api/codex-sdk/revert', {uid, before_turn_id:turn});
        if (current()) {
          if (input?.value === text) {
            input.value = ''; view.fitInput(); CodexSdkCompose.input(view);
          }
          if (await this.finishRevert(view, generation, operation))
            SdkUI.logOperation(view, '回退完成。', false, boundary);
        }
        succeeded = true;
      } else if (action === 'compact') {
        if (argument) throw new Error('用法：/compact（无需参数）');
        await view.request('api/codex-sdk/compact', {uid});
        if (current()) view.paintStatus();
        succeeded = true;
      } else if (action === 'review') {
        const target = argument ? this.reviewTarget(argument) : await this.chooseReview();
        if (!target || !current()) return true;
        await view.request('api/codex-sdk/review', {uid, target});
        if (current()) SdkUI.logOperation(view, '已请求代码审查。');
        succeeded = true;
      }
      if (succeeded && !preserveDraft && current() && input?.value === text) {
        input.value = ''; view.fitInput();
        if (typeof CodexSdkCompose !== 'undefined') CodexSdkCompose.input(view);
      }
    } catch (error) {
      renameAudit('finished',{outcome:'failed'});
      if (current()) view.setFeedback(`会话操作失败：${error.message}`, true);
    } finally {
      if (this.pending === operation) this.pending = false;
      if (current()) this.paint(view);
      if (operation.timelineUid) void followSelectedTimeline(false);
    }
    return true;
  },

  async openFork(view, response) {
    const sourceUid = view.uid, sourceAgent = view.agent;
    if (response.session) T.sdkSessions = [...T.sdkSessions.filter(row => row.uid !== response.uid), response.session];
    SdkView.selectMode(response.uid, null, 'sdk');
    // Native forks are normally persisted immediately, so hydrate their
    // inventory before opening instead of treating them as empty starts.
    if (!response.session?.sdk_pending || sourceUid.startsWith('kiro:')) await loadSessions(true, true);
    // An explicit fork keeps both branches available. Reuse the durable
    // parent visibility preference; child views must not reveal their owner.
    if (!sourceAgent && S.sessions.some(row => row.uid === sourceUid && row.fork_parent))
      await setForkParentVisibility([sourceUid], true);
    await loadSessions(true, true);
    await openSession(response.uid);
  },

  decorate(view, node, message) {
    if (message?.role !== 'user' || message.codex_turn_start !== true) return;
    SdkUI.decorateUserBubble(view, node, [
      ['回退', () => this.messageAction(view, node._sdkMessage, 'revert'),
        '回退到本轮开始前：移除本轮及之后的对话并将首条输入放回输入框'],
      ['分支', () => this.messageAction(view, node._sdkMessage, 'fork'),
        '从本轮开始前创建分支，并把首条输入带到新会话'],
    ]);
  },

  decorateAssistant(view, node) {
    SdkUI.decorateUserBubble(view, node, [
      ['从此处创建分支', () => this.assistantFork(view, node),
        '保留到此回复创建分支：携带截至此回复的对话在新会话继续，原会话保持不变'],
    ]);
  },

  async assistantFork(view, node) {
    if (this.pending) return;
    const {nextUser, hasGap} = SdkUI.nextUserBubble(view, node);
    if (hasGap) {
      view.setFeedback('此回复后存在折叠的历史缺口；请先展开紧随其后的历史记录再创建分支。', true);
      return;
    }
    let beforeTurn = null;
    if (nextUser) {
      const message = nextUser._sdkMessage;
      beforeTurn = message?.turn_id;
      if (message?.codex_turn_start !== true || !beforeTurn || beforeTurn === node._sdkMessage?.turn_id) {
        view.setFeedback('此处没有可用的轮次分界，请在完整轮次的最终回复上创建分支。', true);
        return;
      }
    } else if (view.turn) {
      view.setFeedback('当前回合尚未结束；请等待回复完成后再创建分支。', true);
      return;
    }
    const generation = view.generation, uid = view.uid, operation = {};
    const current = () => view.current(generation) && view.uid === uid;
    this.pending = operation; this.paint(view);
    try {
      const prompt = beforeTurn
        ? '保留到此回复创建分支？将携带截至此回复的对话在新会话继续，原会话保持不变。'
        : '创建当前会话的分支？将在新会话中继续，原会话保持不变。';
      if (!await appConfirm(prompt, {ok:'分支'})) return;
      if (!current()) return;
      const body = beforeTurn ? {uid, last_turn_id: beforeTurn, before_turn_id: beforeTurn} : {uid, last_turn_id: null};
      const response = await view.request('api/codex-sdk/fork', body);
      if (!current()) return;
      await this.openFork(view, response);
    } catch (error) {
      if (current()) view.setFeedback(`消息操作失败：${error.message}`, true);
    } finally {
      if (this.pending === operation) this.pending = false;
      if (current()) this.paint(view);
    }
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

  async finishRevert(view, generation, operation) {
    const uid = view.uid;
    const current = () => view.current(generation) && view.uid === uid;
    if (!view.agent) {
      // A native revert can rotate the rollout without changing thread ID.
      // Resolve that identity now, before restoring an editable message, rather
      // than leaving a second navigation to the next inventory poll.
      const loaded = await loadSessions(true, true);
      if (!current()) return false;
      if (!loaded) throw new Error('对话已回退，但刷新会话列表失败，请重新打开会话。');
      const target = followContinuedSession(uid);
      if (target !== uid) {
        SdkView.selectMode(target, null, 'sdk');
        await followSelectedTimeline(false, operation);
        return view.uid === target && S.sel === target && !!view.pane;
      }
    }
    view.turn = null; view.items.clear(); view.nodes.clear(); view.live.replaceChildren();
    await view.refreshHistory(generation, true);
    return current();
  },

  async messageAction(view, message, action) {
    if (this.pending || message?.codex_turn_start !== true || !message.turn_id) return;
    const generation = view.generation, uid = view.uid, operation = {};
    const current = () => view.current(generation) && view.uid === uid;
    this.pending = operation; this.paint(view);
    try {
      if (action === 'revert') {
        if (!await appConfirm('回退到本轮开始前？本轮及之后的对话会被移除，首条输入将放回输入框。工作区文件保持原样。', {ok:'回退'})) return;
        if (!current()) return;
        operation.timelineUid = uid;
        const boundary = {after: SdkUI.operationBoundary(view, message.turn_id)};
        await view.request('api/codex-sdk/revert', {uid, before_turn_id:message.turn_id});
        if (!current()) return;
        if (await this.finishRevert(view, generation, operation)) {
          const resultUid = view.uid, resultGeneration = view.generation;
          await this.restoreInput(view, String(message.text || ''));
          if (view.current(resultGeneration) && view.uid === resultUid) SdkUI.logOperation(view, '回退完成。', false, boundary);
        }
      } else {
        if (!await appConfirm('从本轮开始前创建分支？原会话保持不变，首条输入将追加到新分支的输入框。', {ok:'分支'})) return;
        if (!current()) return;
        const response = await view.request('api/codex-sdk/fork', {uid, last_turn_id:message.turn_id, before_turn_id:message.turn_id});
        if (!current()) return;
        await this.openFork(view, response);
        if (view.uid === response.uid) await this.restoreInput(view, String(message.text || ''));
      }
    } catch (error) { if (current()) view.setFeedback(`消息操作失败：${error.message}`, true); }
    finally {
      if (this.pending === operation) this.pending = false;
      this.paint(view);
      if (operation.timelineUid) void followSelectedTimeline(false);
    }
  },

  reviewTarget(argument) {
    const match = /^(uncommitted|branch|commit|custom)(?:\s+([\s\S]*))?$/.exec(argument);
    const kind = match?.[1], detail = (match?.[2] || '').trim();
    if (kind === 'uncommitted' && !detail) return {type:'uncommittedChanges'};
    if (detail && kind === 'branch') return {type:'baseBranch', branch:detail};
    if (detail && kind === 'commit') return {type:'commit', sha:detail};
    if (detail && kind === 'custom') return {type:'custom', instructions:detail};
    throw new Error('用法：/review uncommitted，或 /review branch 分支，/review commit SHA，/review custom 审查要求');
  },

  form(title, note, ok) {
    this.dialog?.remove();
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
    this.dialog = dialog;
    dialog.showModal();
    let finish;
    const answer = new Promise(resolve => { finish = resolve; });
    dialog.addEventListener('close', () => { finish(null); dialog.remove(); if (this.dialog === dialog) this.dialog = null; });
    form.querySelector('.modal-close').onclick = form.querySelector('[data-action="cancel"]').onclick = () => dialog.close();
    return {dialog, form, fields:form.querySelector('.sdk-action-fields'), error:form.querySelector('[role="status"]'),
      answer, finish: value => { finish(value); dialog.close(); }};
  },

  async chooseRevert(view) {
    const modal = this.form('回退对话', '选择要移除的首轮，该轮及之后的对话会被移除。仅回退会话历史，不回滚工作区文件。', '回退');
    const label = document.createElement('label');
    label.className = 'new-effort';
    const select = document.createElement('select');
    select.id = 'sdk-revert-turn'; select.setAttribute('aria-label', '回退轮次');
    label.append(select); modal.fields.append(label);
    const more = document.createElement('button');
    more.type = 'button'; more.className = 'btn'; more.textContent = '加载更多历史';
    modal.fields.append(more);
    const submit = modal.form.querySelector('[type="submit"]');
    const gapButton = () => view.history?.querySelector('.history-gap-backward')
      || view.history?.querySelector('.history-gap-load');
    const update = () => {
      if (!modal.dialog.open) return;
      const turns = new Map();
      // Use the exact same inputs as the bubble buttons, including live input
      // and the history loaded so far.
      for (const root of [view.live, view.history]) {
        const buttons = root.querySelectorAll('.sdk-bubble-menu button[aria-label="回退"]');
        for (const button of [...buttons].reverse()) {
          const {turn_id: id, text} = button.closest('.msg')._sdkMessage;
          if (!turns.has(id)) turns.set(id, text ? `${text.slice(0, 64)} · ${id}` : id);
        }
      }
      const selected = select.value;
      const options = [...turns];
      if (options.length !== select.length || options.some(([id, text], i) =>
        select.options[i].value !== id || select.options[i].text !== text)) {
        const fragment = document.createDocumentFragment();
        for (const [id, text] of options) fragment.append(new Option(text, id));
        select.replaceChildren(fragment);
        if (turns.has(selected)) select.value = selected;
      }
      more.hidden = !gapButton();
      submit.disabled = !select.length;
      if (!more.disabled) modal.error.textContent = select.length ? '' : '当前没有可回退的轮次。';
    };
    const observer = new MutationObserver(update);
    observer.observe(view.history, {childList:true});
    observer.observe(view.live, {childList:true});
    modal.dialog.addEventListener('close', () => observer.disconnect(), {once:true});
    more.onclick = async () => {
      const button = gapButton();
      if (!button || button.disabled) return;
      more.disabled = true;
      modal.error.textContent = '读取历史…';
      let failure;
      try {
        await button.onclick();
        failure = view.history?.querySelector('.history-page-error')?.textContent;
      } catch (error) {
        failure = `读取失败：${error.message}`;
      } finally {
        more.disabled = false;
      }
      update();
      if (failure && modal.dialog.open) modal.error.textContent = failure;
    };
    modal.form.onsubmit = event => {
      event.preventDefault();
      const selected = select.value;
      update();
      if (selected && select.value === selected) modal.finish(selected);
    };
    update();
    return modal.answer;
  },

  async chooseReview() {
    const modal = this.form('代码审查', '选择审查范围，审查结果会显示在当前会话中。', '开始审查');
    modal.fields.innerHTML = '<label class="new-effort"><select id="sdk-review-target" aria-label="审查范围">'
      + '<option value="uncommitted">未提交的更改</option><option value="branch">与基准分支比较</option>'
      + '<option value="commit">指定提交</option><option value="custom">自定义审查要求</option></select></label>'
      + '<input id="sdk-review-detail" class="new-model-search" aria-label="审查参数" hidden>';
    const kind = modal.fields.querySelector('select'), detail = modal.fields.querySelector('input');
    kind.onchange = () => {
      detail.hidden = kind.value === 'uncommitted';
      detail.placeholder = {branch:'基准分支，例如 main', commit:'提交 SHA', custom:'希望重点审查什么？'}[kind.value] || '';
      detail.required = !detail.hidden;
    };
    modal.form.onsubmit = event => {
      event.preventDefault();
      try { modal.finish(this.reviewTarget(`${kind.value} ${detail.hidden ? '' : detail.value}`.trim())); }
      catch (error) { modal.error.textContent = error.message; }
    };
    return modal.answer;
  },
};
