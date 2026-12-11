'use strict';

// Presentation shared by SDK and CLI-backed conversation views. Callers own
// transport, draft identity and delivery evidence; these helpers never send.
const ConversationUI = {
  messageTimeFormatter: new Intl.DateTimeFormat('sv-SE', {
    year: 'numeric', month: '2-digit', day: '2-digit',
    hour: '2-digit', minute: '2-digit', second: '2-digit', hour12: false,
  }),
  messageHeader(node, message) {
    const header = el('div', 'message-header');
    const time = el('time', 'message-time');
    const actions = el('div', 'message-actions');
    actions.setAttribute('role', 'group');
    actions.setAttribute('aria-label', '消息操作');
    const copy = el('button', 'message-action');
    copy.innerHTML = uiIcon('copy');
    copy.type = 'button'; copy.title = '复制原文（保留链接地址）';
    copy.setAttribute('aria-label', '复制消息原文');
    copy.onclick = async () => {
      copy.disabled = true;
      try {
        await copyFileText(String(message.text || ''));
        copy.innerHTML = uiIcon('check'); copy.title = '已复制原文'; copy.dataset.copyState = 'copied';
      }
      catch (error) { copy.innerHTML = uiIcon('info'); copy.title = `复制失败：${error.message}`; copy.dataset.copyState = 'failed'; }
      finally { copy.disabled = false; }
    };
    actions.append(copy); header.append(time, actions); node.prepend(header);
    let knownTime = '', knownMs = NaN, knownSource = '';
    let initialized = false, renderedMs = NaN, renderedTime = '', renderedSource = '';
    const parseStamp = value => typeof value === 'string' ? (value ? Date.parse(value) : NaN)
      : (typeof value === 'number' || value instanceof Date) ? new Date(value).getTime() : NaN;
    const update = next => {
      message = next;
      node._messageData = next;
      const stamp = message.ts || message.timestamp || '';
      const stampMs = stamp === knownTime && knownSource === '原始时间' ? knownMs : parseStamp(stamp);
      if (Number.isFinite(stampMs)) { knownTime = stamp; knownMs = stampMs; knownSource = '原始时间'; }
      else if (knownSource !== '原始时间') {
        const received = message.received_at || '';
        const receivedMs = received === knownTime && knownSource === '后台接收时间' ? knownMs : parseStamp(received);
        if (Number.isFinite(receivedMs)) { knownTime = received; knownMs = receivedMs; knownSource = '后台接收时间'; }
      }
      if (initialized && Object.is(renderedMs, knownMs) && renderedTime === knownTime && renderedSource === knownSource) return;
      initialized = true; renderedMs = knownMs; renderedTime = knownTime; renderedSource = knownSource;
      const valid = Number.isFinite(knownMs);
      const date = valid ? new Date(knownMs) : null;
      const value = valid ? this.messageTimeFormatter.format(date) : '';
      time.hidden = !valid;
      if (time.textContent !== value) time.textContent = value;
      if (valid) { time.dateTime = date.toISOString(); time.title = `${knownSource} · 本地时间 · ${knownTime}`; }
      else { time.removeAttribute('datetime'); time.removeAttribute('title'); }
    };
    update(message);
    node._updateMessageHeader = update;
    return update;
  },

  resizeInput(input, {minHeight = 0, maxHeight = 240} = {}) {
    if (!input || CSS.supports('field-sizing', 'content')) return;
    input.style.height = 'auto';
    const height = input.scrollHeight;
    input.style.height = Math.min(maxHeight, Math.max(minHeight, height)) + 'px';
    input.style.overflowY = height > maxHeight ? 'auto' : 'hidden';
  },

  submitOnEnter(event, submit) {
    if (event.key !== 'Enter' || event.shiftKey || event.isComposing || MOBILE.matches) return false;
    event.preventDefault();
    void submit();
    return true;
  },

  queuedMessage(text, state, {uid, agent = null, className = ''} = {}) {
    const card = el('div', `msg queued-send ${className}`.trim());
    card.dataset.role = 'user';
    const body = el('div', 'mb');
    body.innerHTML = md(String(text || ''), true, [], {uid, agent, attachments:true});
    const foot = el('div', 'queued-send-foot'), status = el('span', 'queued-send-state', state);
    const actions = el('span', 'sdk-queue-actions');
    foot.append(status, actions); card.append(body, foot);
    return {card, body, foot, status, actions};
  },

  selectValue(select, value, label) {
    select.querySelector('option[value=""]')?.remove();
    if (value) {
      if (![...select.options].some(option => option.value === value)) select.append(new Option(value, value));
      select.value = value;
    } else {
      const placeholder = new Option(label, ''); placeholder.disabled = placeholder.hidden = true;
      select.prepend(placeholder); select.value = '';
    }
  },

  modelSearchNeeded(count) { return count > 10; },

  // Favorite models are a page preference, scoped per CLI source so the same
  // catalog ID never leaks a star across sources. Favorites sort first in every
  // model menu; `store` writes the documented `sessiondock.*` preference keys.
  modelFavorites: {
    all() {
      try {
        const saved = store.get('modelFavorites', {});
        return saved && typeof saved === 'object' && !Array.isArray(saved) ? saved : {};
      } catch { return {}; }
    },
    ids(scope) {
      return new Set(Array.isArray(this.all()[scope]) ? this.all()[scope] : []);
    },
    toggle(scope, id) {
      if (!scope || !id) return false;
      const all = this.all(), ids = new Set(Array.isArray(all[scope]) ? all[scope] : []);
      const on = !ids.delete(id);
      if (on) ids.add(id);
      all[scope] = [...ids];
      try { store.set('modelFavorites', all); } catch {}
      return on;
    },
    signature(scope) {
      return [...this.ids(scope)].sort().join('\u0000');
    },
  },

  bindModelPicker(button, menu, {models, selected, choose, place, onClose, favoriteScope}) {
    const search = menu.querySelector('.new-model-search');
    const box = menu.querySelector('.new-model-options');
    const isOpen = () => menu.matches(':popover-open');
    const scopeKey = () => {
      try {
        const value = typeof favoriteScope === 'function' ? favoriteScope() : favoriteScope || '';
        return String(value || '');
      } catch { return ''; }
    };
    const favoritesApi = this.modelFavorites;
    let all = [], rows = [], options = [], active = -1, renderedFavorites = '';
    const setActive = index => {
      options[active]?.classList.remove('active');
      active = options.length ? (index + options.length) % options.length : -1;
      const option = options[active];
      option?.classList.add('active');
      for (const target of [search, box]) {
        if (option) target.setAttribute('aria-activedescendant', option.id);
        else target.removeAttribute('aria-activedescendant');
      }
      option?.scrollIntoView({block: 'nearest'});
    };
    const render = (previous, focusFavorite = null) => {
      const keywords = search.value.toLocaleLowerCase().match(/\S+/g) || [];
      const scope = scopeKey(), favorites = favoritesApi.ids(scope);
      renderedFavorites = `${scope}\u0000${favoritesApi.signature(scope)}`;
      rows = all.filter(model => {
        const name = `${model.id} ${model.name || ''}`.toLocaleLowerCase();
        return keywords.every(keyword => name.includes(keyword));
      });
      // Favorites float to the top; Array#sort is stable, so catalog order stays.
      rows.sort((a, b) => Number(favorites.has(b.id)) - Number(favorites.has(a.id)));
      const favoriteCount = scope ? rows.filter(row => favorites.has(row.id)).length : 0;
      const choice = selected();
      const content = document.createDocumentFragment();
      options = rows.map(({id, name}, index) => {
        if (favoriteCount && index === 0) content.append(el('div', 'new-model-group', '收藏'));
        if (favoriteCount && index === favoriteCount && index < rows.length)
          content.append(el('div', 'new-model-group', '全部模型'));
        const row = el('div', 'new-model-row');
        const option = el('button', 'new-model-option');
        option.type = 'button';
        option.id = `${button.id}-option-${index}`;
        option.dataset.modelOption = String(index);
        option.setAttribute('role', 'option');
        option.setAttribute('aria-selected', String(id === choice));
        option.tabIndex = -1;
        option.title = id;
        option.append(el('span', '', name || id));
        if (name && name !== id) option.append(el('small', '', id));
        row.append(option);
        if (scope) {
          const on = favorites.has(id);
          const favorite = el('button', 'new-model-favorite');
          favorite.type = 'button';
          favorite.dataset.modelFavorite = String(index);
          favorite.classList.toggle('on', on);
          favorite.setAttribute('aria-pressed', String(on));
          favorite.title = on ? '取消收藏' : '收藏模型';
          favorite.setAttribute('aria-label', `${on ? '取消收藏' : '收藏'}模型：${name || id}`);
          favorite.innerHTML = uiIcon(on ? 'star-filled' : 'star');
          row.append(favorite);
        }
        content.append(row);
        return option;
      });
      if (!options.length) content.append(el('div', 'new-model-empty', '没有匹配的模型'));
      box.replaceChildren(content);
      place();
      const target = previous ?? (keywords.length ? null : choice);
      setActive(Math.max(0, rows.findIndex(row => row.id === target)));
      if (focusFavorite) {
        const index = rows.findIndex(row => row.id === focusFavorite);
        box.querySelector(`[data-model-favorite="${index}"]`)?.focus();
      }
    };
    // The star is a sibling of the option button, so it never selects the model
    // or closes the menu; the rebuilt list keeps the chosen star focused.
    const toggleFavorite = index => {
      const model = rows[index];
      if (!model) return;
      favoritesApi.toggle(scopeKey(), model.id);
      render(model.id, model.id);
    };
    const close = (focus = false) => {
      if (!isOpen()) return;
      menu.hidePopover();
      if (focus) button.focus();
    };
    const open = () => {
      if (button.disabled || isOpen()) return;
      all = models();
      if (!all.length) return;
      search.hidden = !this.modelSearchNeeded(all.length);
      search.value = '';
      menu.showPopover();
      render();
      (search.hidden ? box : search).focus();
    };
    const select = index => {
      const model = rows[index];
      if (!model) return;
      close(true);
      choose(model.id);
    };
    menu.addEventListener('beforetoggle', event => {
      const opening = event.newState === 'open';
      button.setAttribute('aria-expanded', String(opening));
      if (!opening) onClose?.();
    });
    button.onclick = () => isOpen() ? close() : open();
    button.onkeydown = event => {
      if (event.key === 'ArrowDown' || event.key === 'ArrowUp') { event.preventDefault(); open(); }
    };
    search.oninput = () => render();
    menu.onkeydown = event => {
      if (event.isComposing) return;
      // The star is a nested control: Enter/Space must toggle it, not choose a model.
      if ((event.key === 'Enter' || event.key === ' ') && event.target.closest?.('.new-model-favorite')) return;
      if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
        event.preventDefault();
        setActive(active + (event.key === 'ArrowDown' ? 1 : -1));
      } else if (event.key === 'Enter') {
        event.preventDefault();
        select(active);
      } else if (event.key === 'Escape') {
        event.preventDefault();
        event.stopPropagation();
        close(true);
      } else if (event.key === 'Tab') {
        close(true);
      }
    };
    box.onclick = event => {
      const favorite = event.target.closest('[data-model-favorite]');
      if (favorite) {
        event.preventDefault();
        event.stopPropagation();
        toggleFavorite(Number(favorite.dataset.modelFavorite));
        return;
      }
      const option = event.target.closest('[data-model-option]');
      if (option) select(Number(option.dataset.modelOption));
    };
    return {
      close, isOpen,
      refresh() {
        if (!isOpen()) return;
        const next = models();
        if (next.length !== all.length || next.some(({id, name}, i) => id !== all[i].id || name !== all[i].name)
            || `${scopeKey()}\u0000${favoritesApi.signature(scopeKey())}` !== renderedFavorites) {
          all = next;
          render(rows[active]?.id);
        } else {
          const choice = selected();
          options.forEach((option, i) => option.setAttribute('aria-selected', String(rows[i].id === choice)));
        }
      },
    };
  },

  bindPopover(button, menu, scope) {
    // A conversation status button can be replaced while its menu survives.
    // Keep one listener on the menu and point it at the current trigger.
    menu._trigger = button;
    if (!menu._bound) {
      menu._bound = true;
      menu.addEventListener('beforetoggle', event =>
        menu._trigger?.setAttribute('aria-expanded', String(event.newState === 'open')));
    }
    button.onclick = event => {
      event.preventDefault();
      if (button.disabled) return;
      if (menu.matches(':popover-open')) { menu.hidePopover(); return; }
      this.closePopovers(scope);
      menu.showPopover();
      this.placePopover(menu, button);
    };
  },

  closePopovers(scope) {
    for (const menu of scope?.querySelectorAll('.sdk-toolbar-menu, .sdk-bubble-menu, #sdk-model-menu') || [])
      if (menu.matches(':popover-open')) menu.hidePopover();
  },

  placePopover(menu, button, preferredWidth = 300) {
    const box = button.getBoundingClientRect(), zoom = menu.currentCSSZoom || 1;
    const timers = menu.dataset.statusLayout === 'timers';
    const taskList = timers || menu.classList.contains('background-command-list');
    const edge = 8, gap = 6, limit = Math.min(taskList ? 400 : preferredWidth, innerWidth - edge * 2);
    const status = menu.classList.contains('sdk-status-menu');
    menu.style.width = status && !timers ? 'max-content' : `${limit / zoom}px`;
    if (status) menu.style.maxWidth = `${limit / zoom}px`;
    const width = menu.getBoundingClientRect().width;
    const above = box.top - gap - edge, below = innerHeight - box.bottom - gap - edge;
    const up = above > below;
    const height = Math.max(0, up ? above : below) / zoom;
    menu.style.maxHeight = `${taskList ? Math.min(420, height) : height}px`;
    const left = taskList || menu.classList.contains('sdk-background-status-menu') ? box.left : box.right - width;
    menu.style.left = `${Math.max(edge, Math.min(left, innerWidth - edge - width)) / zoom}px`;
    menu.style.top = `${(up ? box.top - gap - menu.getBoundingClientRect().height : box.bottom + gap) / zoom}px`;
  },

  statusSummary(text, kind) {
    text = String(text || '');
    if ([...text].length <= 6) return text;
    const lead = text.split(/[：:，,。；;\s]/)[0];
    if (kind === 'scheduled') return lead;
    if (lead && [...lead].length <= 6) return lead;
    if (text.startsWith('不支持的命令')) return '命令不支持';
    if (text.startsWith('队列暂停')) return '队列暂停';
    return {blocked: '执行失败', retrying: '正在重试', working: '处理中', warning: '结果待核对',
      waiting: '等待处理', maintenance: '压缩中', connecting: '载入中', ready: '就绪', idle: '未运行'}[kind] || '前台待确认';
  },

  updateStatusDisclosure(notice, details) {
    notice._statusDetails = details;
    if (notice._statusDisclosureFrame != null) return;
    notice._statusDisclosureFrame = requestAnimationFrame(() => {
      notice._statusDisclosureFrame = null;
      const latest = notice._statusDetails;
      if (notice.isConnected && latest?.isConnected) this.updateStatusDisclosureNow(notice, latest);
    });
  },

  updateStatusDisclosureNow(notice, details) {
    const full = details.textContent.trim(), summary = notice.textContent.trim();
    const available = !notice.hidden && !!full
      && (full !== summary || notice.scrollWidth > notice.clientWidth + 1);
    if (notice.disabled !== !available) notice.disabled = !available;
    if (available) {
      for (const [name, value] of Object.entries({'aria-controls': details.id,
          'aria-haspopup': 'dialog', 'aria-expanded': String(details.matches(':popover-open'))}))
        if (notice.getAttribute(name) !== value) notice.setAttribute(name, value);
    } else {
      if (details.matches(':popover-open')) details.hidePopover();
      for (const attribute of ['aria-controls', 'aria-haspopup', 'aria-expanded'])
        if (notice.hasAttribute(attribute)) notice.removeAttribute(attribute);
    }
  },

  refreshToolTails(box) {
    if (!box) return;
    const hiddenSelector = '.silent-tool-result, .question-live-shadowed, [hidden], .hidden';
    const isHiddenNode = node => node.hasAttribute('hidden') || node.classList.contains('hidden')
      || node.classList.contains('silent-tool-result') || node.classList.contains('question-live-shadowed');
    const findLastVisible = parent => {
      for (let child = parent.lastElementChild; child; child = child.previousElementSibling) {
        if (isHiddenNode(child)) continue;
        const inner = child.lastElementChild ? findLastVisible(child) : null;
        if (inner) return inner;
        if (child.classList.contains('msg') || child.hasAttribute('data-sdk-item')) return child;
      }
      return null;
    };
    const last = box.closest(hiddenSelector) ? null : findLastVisible(box);
    const tailGroup = last?.closest('.grp') || null;
    if (box._tailGroup && box._tailGroup !== tailGroup) box._tailGroup._setTailAtEnd?.(false);
    for (const group of box.querySelectorAll('.grp.has-active-tool')) {
      if (group !== tailGroup) group._setTailAtEnd?.(false);
    }
    tailGroup?._setTailAtEnd?.(true);
    box._tailGroup = tailGroup;
  },

  toolComplete(message) {
    if (['pending', 'in_progress', 'inProgress', 'running'].includes(message.status)) return false;
    return message.role === 'tool_result' || !!message.result
      || ['completed', 'failed', 'declined', 'cancelled', 'canceled'].includes(message.status);
  },

  toolState(node) {
    return node ? this.disclosureSelectors.map(selector =>
      [...node.querySelectorAll(selector)].map(control =>
        control.getAttribute(selector === '.tool-wrap' ? 'aria-pressed' : 'aria-expanded'))) : null;
  },

  disclosureSelectors: ['.tool-out-actions .more', '.tool-toggle', '.tool-wrap', '.thinking-disclosure'],

  restoreToolState(node, state) {
    if (!state) return;
    this.disclosureSelectors.forEach((selector, group) => {
      node.querySelectorAll(selector).forEach((control, index) => {
        const attribute = selector === '.tool-wrap' ? 'aria-pressed' : 'aria-expanded';
        const previous = state[group][index];
        if (previous != null && control.getAttribute(attribute) !== previous) control.click();
      });
    });
  },

  voiceEnabled() {
    if (typeof VoiceInput !== 'object' || !VoiceInput) return false;
    if (typeof SessionDockCapabilities === 'object' && SessionDockCapabilities) {
      if (SessionDockCapabilities.config?.read_only === true) return false;
      if (!SessionDockCapabilities.allows('voice_input')) return false;
    }
    return true;
  },

  voiceStoragePrefix() {
    if (typeof STORAGE_PREFIX === 'string' && STORAGE_PREFIX) return STORAGE_PREFIX;
    return (typeof SessionDockCapabilities === 'object' && SessionDockCapabilities?.namespace) || 'sessiondock.';
  },

  voiceProviders() {
    const list = (typeof SessionDockCapabilities === 'object' && SessionDockCapabilities?.config?.voice_providers) || null;
    return Array.isArray(list) && list.length ? list : null;
  },

  voiceModel() {
    try {
      const raw = SessionDockCapabilities.stored('voiceModel', this.voiceStoragePrefix());
      const parsed = raw ? JSON.parse(raw) : VoiceInput.DEFAULT_MODEL;
      return VoiceInput.validModelId(parsed, this.voiceProviders());
    } catch {
      return VoiceInput.validModelId(VoiceInput.DEFAULT_MODEL, this.voiceProviders());
    }
  },

  setVoiceModel(id) {
    try {
      localStorage.setItem(this.voiceStoragePrefix() + 'voiceModel', JSON.stringify(id));
    } catch {}
  },

  voiceModelsCache() {
    try {
      const raw = SessionDockCapabilities.stored('voiceModelCatalog', this.voiceStoragePrefix());
      return raw ? JSON.parse(raw) : null;
    } catch {
      return null;
    }
  },

  setVoiceModelsCache(payload) {
    try {
      localStorage.setItem(this.voiceStoragePrefix() + 'voiceModelCatalog', JSON.stringify(payload));
    } catch {}
  },

  activeConversationTitle() {
    return document.querySelector('#new-session-dialog[open] #continue-session-reference:not([hidden])')?.textContent?.trim()
      || document.querySelector('#a-session-title')?.textContent?.trim() || '';
  },

  collectVisibleTurnMessages({limit = 6, dedupe = false, mapEntry = null} = {}) {
    const sdkActive = typeof SessionContentView === 'object'
      && SessionContentView?.kind === 'sdk'
      && typeof SdkView === 'object'
      && SdkView?.box?.isConnected;
    const box = sdkActive ? SdkView.box : document.querySelector('#msgs');
    const boxVisible = Boolean(box && box.isConnected && !box.hidden && !box.classList.contains('hidden'));
    const reversed = [];
    if (boxVisible) {
      const rawContainers = sdkActive
        ? [SdkView.live, SdkView.history].filter(c => c && c.isConnected && !c.hidden && !c.classList.contains('hidden'))
        : [box];
      for (const container of (rawContainers.length ? rawContainers : [box])) {
        for (let node = container.lastElementChild; node && reversed.length < limit; node = node.previousElementSibling) {
          if (!node.classList.contains('msg')) continue;
          const role = node.dataset.role || '';
          if (role !== 'user' && role !== 'assistant' && role !== 'assistant·subagent') continue;
          if (node.hidden || node.hasAttribute('hidden') || node.classList.contains('hidden')
              || node.classList.contains('tool-msg') || node.classList.contains('user-shell-command')
              || node.classList.contains('silent-tool-result') || node.classList.contains('turn-process')
              || node.classList.contains('turn-process-body') || node.classList.contains('grp')
              || node.classList.contains('tool-group') || node.classList.contains('sdk-tool-group')) continue;
          const raw = typeof node._messageData?.text === 'string'
            ? node._messageData.text
            : (typeof node._sdkMessage?.text === 'string'
              ? node._sdkMessage.text
              : (node.querySelector('.mb')?.textContent || ''));
          const normRole = role === 'user' ? 'user' : 'assistant';
          const trimmed = String(raw || '').trim();
          const entry = mapEntry ? mapEntry(normRole, trimmed) : (trimmed ? {role: normRole, text: trimmed} : null);
          if (!entry) continue;
          const prev = reversed[reversed.length - 1];
          if (dedupe && prev && prev.role === entry.role && prev.text === entry.text) continue;
          reversed.push(entry);
        }
        if (reversed.length >= limit) break;
      }
    }
    return {sdkActive, boxVisible, messages: reversed.reverse()};
  },

  collectVoiceContext() {
    const normalizeMessage = (role, rawText) => {
      const normRole = role === 'user' ? 'user' : 'assistant';
      const trimmed = String(rawText || '').trim();
      if (!trimmed || (normRole === 'user' && trimmed.startsWith('<user_shell_command>'))) return null;
      return {role: normRole, text: trimmed.length > 600 ? trimmed.slice(-600) : trimmed};
    };
    const {sdkActive, boxVisible, messages} = this.collectVisibleTurnMessages({
      limit: 6, dedupe: true, mapEntry: normalizeMessage,
    });
    const pushMessage = (role, rawText) => {
      const entry = normalizeMessage(role, rawText);
      if (!entry) return;
      const prev = messages[messages.length - 1];
      if (prev && prev.role === entry.role && prev.text === entry.text) return;
      messages.push(entry);
    };
    if (messages.length === 0 && boxVisible) {
      const appendStructured = list => {
        if (!Array.isArray(list)) return;
        for (const item of list) {
          if (!item || typeof item !== 'object' || item.silent || item.error) continue;
          const role = item.role || '';
          if (role !== 'user' && role !== 'assistant' && role !== 'assistant·subagent') continue;
          if (item.phase === 'commentary') continue;
          const raw = typeof item.text === 'string'
            ? item.text
            : (typeof item.content === 'string' ? item.content : '');
          pushMessage(role, raw);
        }
      };
      if (sdkActive) {
        appendStructured(SdkView.historyData?.messages);
        if (SdkView.items instanceof Map) {
          for (const item of SdkView.items.values()) {
            if (!item || typeof item !== 'object') continue;
            if (item.type === 'userMessage') {
              const raw = typeof item.text === 'string'
                ? item.text
                : (Array.isArray(item.content)
                  ? item.content.filter(c => c?.type === 'text' && typeof c.text === 'string').map(c => c.text).join('\n')
                  : '');
              pushMessage('user', raw);
            } else if (item.type === 'agentMessage') {
              pushMessage('assistant', item.text);
            }
          }
        } else {
          appendStructured(SdkView.items);
        }
      } else if (typeof cache === 'object' && cache && typeof viewKey === 'function' && typeof S === 'object' && S?.sel) {
        appendStructured(cache.get(viewKey(S.sel, S.agent))?.msgs);
      }
    }
    return {title: this.activeConversationTitle(), messages: messages.slice(-6)};
  },

  mountVoiceInput(input, buttonHost, {beforeElement = null, getUid = null} = {}) {
    if (!this.voiceEnabled() || !input || !buttonHost) return null;
    const resolveUidObj = () => {
      const uid = typeof getUid === 'function' ? String(getUid() || '').trim() : '';
      return uid ? {uid} : {};
    };
    return VoiceInput.attach({
      input,
      buttonHost,
      beforeElement,
      endpoint: '/api/voice/transcribe',
      realtimeEndpoint: '/api/voice/realtime',
      modelsEndpoint: '/api/voice/models',
      getProviders: () => this.voiceProviders(),
      getModel: () => this.voiceModel(),
      setModel: id => this.setVoiceModel(id),
      getModelsCache: () => this.voiceModelsCache(),
      setModelsCache: payload => this.setVoiceModelsCache(payload),
      getContext: () => this.collectVoiceContext(),
      getRequestExtra: resolveUidObj,
      getRealtimeParams: resolveUidObj,
      getHeaders: () => {
        const headers = {};
        if (typeof AUDIT_PAGE_ID === 'string' && AUDIT_PAGE_ID) headers['X-SessionDock-Page'] = AUDIT_PAGE_ID;
        if (typeof BUILD_ID === 'string' && BUILD_ID) headers['X-SessionDock-Build'] = BUILD_ID;
        return headers;
      },
    });
  },

  mountStaticVoiceInputs() {
    if (!this.voiceEnabled()) return;
    const bindings = [
      {
        input: document.querySelector('#cinput'),
        host: document.querySelector('#composer .cbtns'),
        before: document.querySelector('#csend'),
        getUid: () => (typeof composerUid === 'string' && composerUid) || (typeof S === 'object' && S?.sel) || '',
      },
      {
        input: document.querySelector('#continue-session-description'),
        host: document.querySelector('#continue-session-composer .cbtns'),
        before: document.querySelector('#continue-session-go'),
        getUid: () => (typeof newContinueOrigin === 'object' && newContinueOrigin?.uid) || (typeof S === 'object' && S?.sel) || '',
      },
      {
        input: document.querySelector('#bug-report-description'),
        host: document.querySelector('#bug-report-form .report-composer .cbtns'),
        before: document.querySelector('#bug-report-go'),
        getUid: () => (typeof S === 'object' && S?.sel) || '',
      },
    ];
    for (const item of bindings) {
      if (!item.input || !item.host || item.host.querySelector('[data-voice-input]')) continue;
      this.mountVoiceInput(item.input, item.host, {
        beforeElement: item.before,
        getUid: item.getUid,
      });
    }
  },
};

ConversationUI.mountStaticVoiceInputs();
