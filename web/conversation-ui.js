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
      const options = select.options;
      let found = false;
      for (let i = 0; i < options.length; i++) {
        if (options[i].value === value) { found = true; break; }
      }
      if (!found) select.append(new Option(value, value));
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
    _cache: null,
    _scopes: new Map(),
    _listening: false,
    _empty: Object.freeze({set: new Set(), signature: ''}),
    _invalidate() {
      this._cache = null;
      this._scopes.clear();
    },
    _ensureListener() {
      if (this._listening || typeof addEventListener !== 'function') return;
      this._listening = true;
      addEventListener('storage', () => this._invalidate());
    },
    _data() {
      this._ensureListener();
      if (this._cache) return this._cache;
      try {
        const saved = store.get('modelFavorites', {});
        this._cache = saved && typeof saved === 'object' && !Array.isArray(saved) ? saved : {};
      } catch {
        this._cache = {};
      }
      return this._cache;
    },
    _scopeEntry(scope) {
      if (!scope) return this._empty;
      this._data();
      let entry = this._scopes.get(scope);
      if (!entry) {
        const raw = this._cache[scope];
        const set = new Set(Array.isArray(raw) ? raw : []);
        const signature = set.size ? [...set].sort().join('\u0000') : '';
        entry = {set, signature};
        this._scopes.set(scope, entry);
      }
      return entry;
    },
    all() {
      return {...this._data()};
    },
    ids(scope) {
      return new Set(this._scopeEntry(scope).set);
    },
    toggle(scope, id) {
      if (!scope || !id) return false;
      const all = {...this._data()};
      const ids = new Set(Array.isArray(all[scope]) ? all[scope] : []);
      const on = !ids.delete(id);
      if (on) ids.add(id);
      all[scope] = [...ids];
      this._cache = all;
      this._scopes.delete(scope);
      try { store.set('modelFavorites', all); } catch { this._invalidate(); }
      return on;
    },
    signature(scope) {
      return this._scopeEntry(scope).signature;
    },
  },

  bindModelPicker(button, menu, {models, selected, choose, place, onClose, favoriteScope, refreshCatalog}) {
    const search = menu.querySelector('.new-model-search');
    const box = menu.querySelector('.new-model-options');
    const refreshButton = menu.querySelector('.sdk-model-refresh');
    const refreshStatus = menu.querySelector('.sdk-model-refresh-status');
    const isOpen = () => menu.matches(':popover-open');
    const scopeKey = () => {
      try {
        const value = typeof favoriteScope === 'function' ? favoriteScope() : favoriteScope || '';
        return String(value || '');
      } catch { return ''; }
    };
    const favoritesApi = this.modelFavorites;
    const rowCache = new Map();
    const favGroupNode = el('div', 'new-model-group', '收藏');
    const allGroupNode = el('div', 'new-model-group', '全部模型');
    const emptyNode = el('div', 'new-model-empty', '没有匹配的模型');
    let allSource = null, all = [], rows = [], options = [], active = -1, activeOption = null, renderedFavorites = '';
    const sameModels = next => {
      if (next === allSource && next.length === all.length
          && (!all.length || (next[0]?.id === all[0].id && next[all.length - 1]?.id === all[all.length - 1].id))) {
        return true;
      }
      if (next.length !== all.length) return false;
      for (let i = 0; i < next.length; i++) {
        if (next[i].id !== all[i].id || (next[i].name || '') !== all[i].rawName) return false;
      }
      return true;
    };
    const setModels = next => {
      if (sameModels(next)) {
        allSource = next;
        return false;
      }
      allSource = next;
      all = new Array(next.length);
      for (let i = 0; i < next.length; i++) {
        const item = next[i];
        const id = item.id;
        const rawName = item.name || '';
        all[i] = {
          id,
          name: item.name,
          rawName,
          searchText: `${id} ${rawName}`.toLocaleLowerCase(),
        };
      }
      if (rowCache.size > all.length + 32) {
        const keep = new Set();
        for (let i = 0; i < all.length; i++) keep.add(all[i].id);
        for (const key of rowCache.keys()) {
          if (!keep.has(key)) rowCache.delete(key);
        }
      }
      return true;
    };
    const ensureRow = (id, name) => {
      let entry = rowCache.get(id);
      const rawName = name || '';
      const displayName = rawName || id;
      const wantSmall = Boolean(rawName && rawName !== id);
      if (!entry) {
        const row = el('div', 'new-model-row');
        const option = el('button', 'new-model-option');
        option.type = 'button';
        option.id = '';
        option.dataset.modelOption = '';
        option.setAttribute('role', 'option');
        option.setAttribute('aria-selected', 'false');
        option.tabIndex = -1;
        option.title = id;
        const titleSpan = el('span', '', displayName);
        option.append(titleSpan);
        let idSmall = null;
        if (wantSmall) {
          idSmall = el('small', '', id);
          option.append(idSmall);
        }
        row.append(option);
        entry = {
          row,
          option,
          titleSpan,
          idSmall,
          smallAttached: wantSmall,
          renderedName: rawName,
          favorite: null,
          favUse: null,
          favAttached: false,
          on: null,
          ariaLabelDirty: false,
          index: -1,
          selected: null,
        };
        rowCache.set(id, entry);
        return entry;
      }
      if (entry.renderedName !== rawName) {
        entry.renderedName = rawName;
        entry.titleSpan.textContent = displayName;
        if (wantSmall && !entry.smallAttached) {
          if (!entry.idSmall) entry.idSmall = el('small', '', id);
          entry.option.append(entry.idSmall);
          entry.smallAttached = true;
        } else if (!wantSmall && entry.smallAttached) {
          entry.idSmall.remove();
          entry.smallAttached = false;
        }
        entry.ariaLabelDirty = true;
      }
      return entry;
    };
    const setActive = index => {
      if (activeOption) {
        activeOption.classList.remove('active');
        activeOption = null;
      }
      active = options.length ? (index + options.length) % options.length : -1;
      const option = active >= 0 ? options[active] : null;
      if (option) {
        option.classList.add('active');
        activeOption = option;
      }
      for (const target of [search, box]) {
        if (option) target.setAttribute('aria-activedescendant', option.id);
        else target.removeAttribute('aria-activedescendant');
      }
      option?.scrollIntoView({block: 'nearest'});
    };
    const render = (previous, focusFavorite = null) => {
      if (activeOption) {
        activeOption.classList.remove('active');
        activeOption = null;
      }
      active = -1;
      const query = search.value;
      const keywords = query ? query.toLocaleLowerCase().match(/\S+/g) || [] : [];
      const kwLen = keywords.length;
      const scope = scopeKey();
      const favEntry = favoritesApi._scopeEntry(scope);
      const favorites = favEntry.set;
      const hasFavs = Boolean(scope && favorites.size);
      renderedFavorites = `${scope}\u0000${favEntry.signature}`;
      const favRows = hasFavs ? [] : null;
      const otherRows = [];
      for (let i = 0; i < all.length; i++) {
        const model = all[i];
        if (kwLen) {
          const text = model.searchText;
          let matched = true;
          for (let k = 0; k < kwLen; k++) {
            if (!text.includes(keywords[k])) { matched = false; break; }
          }
          if (!matched) continue;
        }
        if (hasFavs && favorites.has(model.id)) favRows.push(model);
        else otherRows.push(model);
      }
      // Favorites float to the top while preserving catalog order in each partition.
      const favoriteCount = hasFavs ? favRows.length : 0;
      rows = favoriteCount ? (otherRows.length ? favRows.concat(otherRows) : favRows) : otherRows;
      const choice = selected();
      const expectedNodes = [];
      options = new Array(rows.length);
      for (let index = 0; index < rows.length; index++) {
        const {id, name} = rows[index];
        if (favoriteCount && index === 0) expectedNodes.push(favGroupNode);
        if (favoriteCount && index === favoriteCount) expectedNodes.push(allGroupNode);
        const entry = ensureRow(id, name);
        const option = entry.option;
        if (entry.index !== index) {
          const indexStr = String(index);
          option.id = `${button.id}-option-${indexStr}`;
          option.dataset.modelOption = indexStr;
          if (entry.favorite) entry.favorite.dataset.modelFavorite = indexStr;
          entry.index = index;
        }
        const isSelected = id === choice;
        if (entry.selected !== isSelected) {
          entry.selected = isSelected;
          option.setAttribute('aria-selected', isSelected ? 'true' : 'false');
        }
        if (scope) {
          let fav = entry.favorite;
          if (!fav) {
            fav = el('button', 'new-model-favorite');
            fav.type = 'button';
            fav.dataset.modelFavorite = String(index);
            fav.innerHTML = uiIcon('star');
            entry.favorite = fav;
            entry.favUse = fav.querySelector('use');
          } else if (fav.dataset.modelFavorite !== String(index)) {
            fav.dataset.modelFavorite = String(index);
          }
          if (!entry.favAttached) {
            entry.row.append(fav);
            entry.favAttached = true;
          }
          const on = hasFavs && favorites.has(id);
          if (entry.on !== on || entry.ariaLabelDirty) {
            entry.on = on;
            entry.ariaLabelDirty = false;
            fav.classList.toggle('on', on);
            fav.setAttribute('aria-pressed', on ? 'true' : 'false');
            fav.title = on ? '取消收藏' : '收藏模型';
            fav.setAttribute('aria-label', `${on ? '取消收藏' : '收藏'}模型：${name || id}`);
            if (entry.favUse) entry.favUse.setAttribute('href', on ? '#i-star-filled' : '#i-star');
            else fav.innerHTML = uiIcon(on ? 'star-filled' : 'star');
          }
        } else if (entry.favAttached) {
          entry.favorite.remove();
          entry.favAttached = false;
        }
        expectedNodes.push(entry.row);
        options[index] = option;
      }
      if (!options.length) expectedNodes.push(emptyNode);
      let sameDom = box.childElementCount === expectedNodes.length;
      if (sameDom) {
        let child = box.firstElementChild;
        for (let i = 0; i < expectedNodes.length; i++, child = child.nextElementSibling) {
          if (child !== expectedNodes[i]) { sameDom = false; break; }
        }
      }
      if (!sameDom) box.replaceChildren(...expectedNodes);
      place();
      const target = previous ?? (kwLen ? null : choice);
      let targetIdx = 0;
      if (target != null) {
        for (let i = 0; i < rows.length; i++) {
          if (rows[i].id === target) { targetIdx = i; break; }
        }
      }
      setActive(targetIdx);
      if (focusFavorite) {
        for (let i = 0; i < rows.length; i++) {
          if (rows[i].id === focusFavorite) {
            rowCache.get(focusFavorite)?.favorite?.focus();
            break;
          }
        }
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
      const next = models();
      if (!next.length && (!refreshButton || refreshButton.disabled)) return;
      setModels(next);
      search.hidden = !this.modelSearchNeeded(all.length);
      search.value = '';
      if (refreshStatus && !refreshButton.hasAttribute('aria-busy')) refreshStatus.textContent = '';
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
    if (refreshButton) {
      refreshButton.onclick = async () => {
        if (refreshButton.hasAttribute('aria-busy')) return;
        refreshButton.setAttribute('aria-busy', 'true');
        refreshButton.setAttribute('aria-disabled', 'true');
        refreshStatus.textContent = '正在刷新…';
        let refreshed = false;
        try {
          refreshed = Boolean(await refreshCatalog());
        } finally {
          refreshButton.removeAttribute('aria-busy');
          refreshButton.removeAttribute('aria-disabled');
          refreshStatus.textContent = refreshed ? '已刷新' : '刷新失败，可重试';
        }
      };
    }
    search.oninput = () => render();
    menu.onkeydown = event => {
      if (event.isComposing) return;
      if (event.target === refreshButton) {
        if (event.key === 'Tab' && event.shiftKey) {
          event.preventDefault();
          (search.hidden ? box : search).focus();
          return;
        }
        if (event.key !== 'Escape' && event.key !== 'Tab') return;
      }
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
        if (refreshButton && !refreshButton.disabled && !event.shiftKey && (event.target === search || event.target === box)) {
          event.preventDefault();
          refreshButton.focus();
        } else close(true);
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
      refresh: () => {
        if (!isOpen()) return;
        const next = models();
        const scope = scopeKey();
        const favSig = `${scope}\u0000${favoritesApi._scopeEntry(scope).signature}`;
        const prevActiveId = rows[active]?.id;
        if (setModels(next) || favSig !== renderedFavorites) {
          const needsSearch = this.modelSearchNeeded(all.length);
          if (needsSearch) search.hidden = false;
          else if (!search.value && document.activeElement !== search) search.hidden = true;
          render(prevActiveId);
        } else {
          const choice = selected();
          for (let i = 0; i < rows.length; i++) {
            const id = rows[i].id, isSelected = id === choice;
            const entry = rowCache.get(id);
            if (entry && entry.selected !== isSelected) {
              entry.selected = isSelected;
              entry.option.setAttribute('aria-selected', isSelected ? 'true' : 'false');
            }
          }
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

  positionAnchoredPopover(popover, anchor, {gap = 8, margin = 8, fallbackWidth = 0, fallbackHeight = 0, round = false} = {}) {
    if (!popover) return 'above';
    const zoom = popover.currentCSSZoom || 1;
    const vw = window.innerWidth, vh = window.innerHeight;
    const box = popover.getBoundingClientRect();
    const w = box.width || fallbackWidth;
    const h = box.height || fallbackHeight;
    const fmt = v => `${round ? Math.round(v / zoom) : v / zoom}px`;
    if (!anchor || !anchor.isConnected) {
      popover.style.left = fmt(Math.max(margin, vw - w - margin));
      popover.style.top = fmt(Math.max(margin, vh - h - 64));
      return 'above';
    }
    const anchorRect = anchor.getBoundingClientRect();
    const x = Math.max(margin, Math.min(anchorRect.right - w, vw - w - margin));
    let y = anchorRect.top - h - gap;
    let placement = 'above';
    if (y < margin && anchorRect.bottom + gap + h <= vh - margin) {
      y = anchorRect.bottom + gap;
      placement = 'below';
    } else {
      y = Math.max(margin, Math.min(y, vh - h - margin));
    }
    popover.style.left = fmt(x);
    popover.style.top = fmt(y);
    return placement;
  },

  placePopover(menu, button, preferredWidth = 300) {
    const box = button.getBoundingClientRect(), zoom = menu.currentCSSZoom || 1;
    const timers = menu.dataset.statusLayout === 'timers';
    const taskList = timers || menu.classList.contains('background-command-list');
    const edge = 8, gap = 6, limit = Math.min(taskList ? 400 : preferredWidth, innerWidth - edge * 2);
    const status = menu.classList.contains('sdk-status-menu');
    const autoWidth = status && !timers;
    menu.style.width = autoWidth ? 'max-content' : `${limit / zoom}px`;
    if (status) menu.style.maxWidth = `${limit / zoom}px`;
    const above = box.top - gap - edge, below = innerHeight - box.bottom - gap - edge;
    const up = above > below;
    const height = Math.max(0, up ? above : below) / zoom;
    menu.style.maxHeight = `${taskList ? Math.min(420, height) : height}px`;
    // Single geometry read after width/maxHeight writes: fixed-width menus already know their viewport width.
    const menuRect = autoWidth || up ? menu.getBoundingClientRect() : null;
    const width = autoWidth ? menuRect.width : limit;
    const left = taskList || menu.classList.contains('sdk-background-status-menu') ? box.left : box.right - width;
    menu.style.left = `${Math.max(edge, Math.min(left, innerWidth - edge - width)) / zoom}px`;
    menu.style.top = `${(up ? box.top - gap - menuRect.height : box.bottom + gap) / zoom}px`;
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

  voiceAllowed() {
    if (typeof SessionDockCapabilities === 'object' && SessionDockCapabilities) {
      if (SessionDockCapabilities.config?.read_only === true) return false;
      if (!SessionDockCapabilities.allows('voice_input')) return false;
      return true;
    }
    return false;
  },

  voiceEnabled() {
    return typeof VoiceInput === 'object' && !!VoiceInput && this.voiceAllowed();
  },

  _voiceLoadPromise: null,
  _pendingVoiceMounts: [],

  ensureVoiceInput() {
    if (typeof VoiceInput === 'object' && VoiceInput) return Promise.resolve(VoiceInput);
    if (!this.voiceAllowed() || typeof SessionDockAssets !== 'object' || !SessionDockAssets) return Promise.resolve(null);
    if (this._voiceLoadPromise) return this._voiceLoadPromise;
    this._voiceLoadPromise = Promise.all([
      SessionDockAssets.style('voice-input.css'),
      SessionDockAssets.script('voice-input.js'),
    ]).then(() => {
      const pending = this._pendingVoiceMounts.splice(0);
      for (const entry of pending) {
        if (entry.cancelled || !entry.input.isConnected || !entry.buttonHost.isConnected) continue;
        if (entry.buttonHost.querySelector('[data-voice-input]')) continue;
        entry.real = this._attachVoiceInputNow(entry.input, entry.buttonHost, entry.opts);
        globalThis.__sdImeLoader?.reposition?.(entry.buttonHost.closest('.composer-row'));
      }
      return globalThis.VoiceInput || null;
    }, () => {
      this._voiceLoadPromise = null;
      return null;
    });
    return this._voiceLoadPromise;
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

  _attachVoiceInputNow(input, buttonHost, {beforeElement = null, getUid = null} = {}) {
    if (!this.voiceEnabled() || !input || !buttonHost) return null;
    const resolveUidObj = () => {
      const uid = typeof getUid === 'function' ? String(getUid() || '').trim() : '';
      return uid ? {uid} : {};
    };
    const handle = VoiceInput.attach({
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
    globalThis.__sdImeLoader?.reposition?.(buttonHost.closest('.composer-row'));
    return handle;
  },

  mountVoiceInput(input, buttonHost, opts = {}) {
    if (!this.voiceAllowed() || !input || !buttonHost) return null;
    if (typeof VoiceInput === 'object' && VoiceInput) {
      return this._attachVoiceInputNow(input, buttonHost, opts);
    }
    const entry = {input, buttonHost, opts, cancelled: false, real: null};
    this._pendingVoiceMounts.push(entry);
    if (!opts.deferLoad) void this.ensureVoiceInput();
    return {
      destroy() {
        entry.cancelled = true;
        entry.real?.destroy?.();
        entry.real = null;
      },
    };
  },

  mountStaticVoiceInputs() {
    if (!this.voiceAllowed()) return;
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
        deferLoad: true,
      });
    }
  },
};

ConversationUI.mountStaticVoiceInputs();

// Zero-bundler Tier-2 lazy loader for WebIme + SessionDockIme.
// Loads zero files when web_ime is disabled or read_only; when enabled but turned
// off by user prefs, mounts only a lightweight toggle icon and defers web-ime.js
// (90 KB), web-ime.css (26 KB), and sessiondock-ime.js (15 KB) until first activation.
(() => {
  if (typeof SessionDockCapabilities !== 'object' || !SessionDockCapabilities) return;
  if (SessionDockCapabilities.config?.read_only === true || SessionDockCapabilities.config?.web_ime !== true) return;
  if (typeof SessionDockAssets !== 'object' || !SessionDockAssets) return;
  const KEYBOARD_SVG = '<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="2.25" y="5" width="19.5" height="14" rx="2.5"/><rect x="5.95" y="8.2" width="1.9" height="1.9" rx="0.55" fill="currentColor" stroke="none"/><rect x="9.35" y="8.2" width="1.9" height="1.9" rx="0.55" fill="currentColor" stroke="none"/><rect x="12.75" y="8.2" width="1.9" height="1.9" rx="0.55" fill="currentColor" stroke="none"/><rect x="16.15" y="8.2" width="1.9" height="1.9" rx="0.55" fill="currentColor" stroke="none"/><rect x="5.95" y="11.3" width="1.9" height="1.9" rx="0.55" fill="currentColor" stroke="none"/><rect x="9.35" y="11.3" width="1.9" height="1.9" rx="0.55" fill="currentColor" stroke="none"/><rect x="12.75" y="11.3" width="1.9" height="1.9" rx="0.55" fill="currentColor" stroke="none"/><rect x="16.15" y="11.3" width="1.9" height="1.9" rx="0.55" fill="currentColor" stroke="none"/><rect x="7.2" y="14.4" width="9.6" height="1.8" rx="0.9" fill="currentColor" stroke="none"/></svg>';
  let fullLoading = null;
  let disposed = false;
  const loadFullIme = () => fullLoading ||= Promise.all([
    SessionDockAssets.style('sessiondock-ime.css'),
    SessionDockAssets.style('web-ime.css'),
    SessionDockAssets.script('web-ime.js'),
  ]).then(() => SessionDockAssets.script('sessiondock-ime.js')).catch(() => { fullLoading = null; });

  let savedEnabled = false;
  try {
    const raw = JSON.parse(SessionDockCapabilities.stored('webIme.v1', ConversationUI.voiceStoragePrefix()) || '{}');
    savedEnabled = Boolean(raw.enabled);
  } catch {}
  if (savedEnabled) {
    void loadFullIme();
    return;
  }

  void SessionDockAssets.style('sessiondock-ime.css').catch(() => {});

  const positionGroup = (host, group) => {
    const anchorBefore = host.querySelector('[data-voice-input]')
      || host.querySelector('#sdk-stop, #csend, #sdk-send, #continue-session-go, #bug-report-go, .btn.go');
    if (group.parentElement !== host) {
      if (anchorBefore && anchorBefore.parentElement === host) host.insertBefore(group, anchorBefore);
      else host.appendChild(group);
    } else if (anchorBefore && group.nextElementSibling !== anchorBefore) {
      host.insertBefore(group, anchorBefore);
    }
  };

  const mountRow = row => {
    if (disposed || !row) return;
    const host = row.querySelector('.cbtns');
    const input = row.querySelector('textarea');
    if (!host || !input) return;
    if (host.querySelector('.sd-ime-group[data-ime-controls]')) return;
    let group = host.querySelector('.sd-ime-group[data-ime-placeholder]');
    if (!group) {
      group = document.createElement('div');
      group.className = 'sd-ime-group';
      group.dataset.imePlaceholder = '1';
      group.innerHTML = `<button class="btn sd-ime-toggle" type="button" aria-pressed="false" title="双拼（单击开关，右键或长按打开设置与热词）" aria-label="双拼">${KEYBOARD_SVG}</button><button class="btn sd-ime-menu-btn" type="button" hidden aria-haspopup="dialog" aria-expanded="false" title="双拼设置与热词" aria-label="双拼设置">▾</button>`;
      const toggleBtn = group.querySelector('.sd-ime-toggle');
      let holdTimer = null, suppressClick = false;
      toggleBtn.addEventListener('mousedown', e => { if (e.button === 0) e.preventDefault(); });
      toggleBtn.addEventListener('pointerdown', e => {
        if (!e.isPrimary || (e.pointerType === 'mouse' && e.button !== 0)) return;
        clearTimeout(holdTimer);
        holdTimer = setTimeout(() => {
          holdTimer = null;
          suppressClick = true;
          globalThis.__sdImePendingAction = {type: 'popover', row};
          void loadFullIme();
        }, 360);
      });
      const clearHold = () => { clearTimeout(holdTimer); holdTimer = null; };
      toggleBtn.addEventListener('pointerup', clearHold);
      toggleBtn.addEventListener('pointercancel', clearHold);
      toggleBtn.addEventListener('pointerleave', clearHold);
      toggleBtn.addEventListener('contextmenu', e => {
        e.preventDefault();
        clearHold();
        globalThis.__sdImePendingAction = {type: 'popover', row};
        void loadFullIme();
      });
      toggleBtn.addEventListener('click', e => {
        if (suppressClick) { suppressClick = false; e.preventDefault(); e.stopPropagation(); return; }
        globalThis.__sdImePendingAction = {type: 'enable', inputEl: input};
        void loadFullIme();
      });
    }
    positionGroup(host, group);
  };

  const mountAll = () => {
    if (disposed) return;
    for (const row of document.querySelectorAll('.composer-row')) mountRow(row);
  };

  let obs = null;
  const rightPane = document.getElementById('right');
  if (rightPane) {
    const watched = new WeakSet();
    const watch = el => {
      if (!el || watched.has(el)) return;
      watched.add(el);
      obs.observe(el, {childList: true});
    };
    const syncTargets = () => {
      watch(rightPane);
      const contentView = document.getElementById('session-content-view');
      if (contentView) {
        watch(contentView);
        const sdkView = contentView.querySelector(':scope > .sdk-view');
        if (sdkView) watch(sdkView);
        watch((sdkView || contentView).querySelector(':scope > #sdk-composer'));
      }
    };
    obs = new MutationObserver(() => {
      if (disposed) return;
      syncTargets();
      mountAll();
    });
    syncTargets();
  }

  globalThis.__sdImeLoader = {
    reposition(row) {
      if (disposed || !row) return;
      const host = row.querySelector('.cbtns');
      const group = host?.querySelector('.sd-ime-group[data-ime-placeholder]');
      if (host && group) positionGroup(host, group);
    },
    dispose() {
      disposed = true;
      obs?.disconnect();
      obs = null;
      globalThis.__sdImeLoader = null;
    },
  };
  mountAll();
})();
