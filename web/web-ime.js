'use strict';

/**
 * WebIme — Embeddable Pinyin Jiajia Double-Pinyin Web IME SDK
 * Zero external dependencies. Compatible with MyTavern, SessionDock, Desktop keyboards & Android Chrome/PWA.
 *
 * Confirmed scheme & interaction rules:
 * - Pinyin Jiajia with strict `o` zero-initial, no fuzzy pinyin.
 * - Bidirectional left + right cursor context sent on every compose request.
 * - Desktop paging: `-` (prev page) and `=` (next page).
 * - Android touch mode: `inputmode="none"` + docked 26-key Pinyin Jiajia soft keyboard
 *   with multi-touch rollover, spatial touch coordinates, spacebar cursor drag, code/symbol panel,
 *   popover top-layer support over `<dialog>` modals, and automatic collapse on physical keyboards.
 * - Transparent WebSocket + HTTP/2 fallback (works cleanly behind HTTP-only proxies like driftnode.cn).
 */
globalThis.WebIme = (() => {
  const KEYCAP_ROWS = Object.freeze([
    Object.freeze([
      { k: 'q', hint: 'er/ing' },
      { k: 'w', hint: 'ei' },
      { k: 'e', hint: 'e' },
      { k: 'r', hint: 'en' },
      { k: 't', hint: 'eng' },
      { k: 'y', hint: 'ong' },
      { k: 'u', hint: 'ch', init: true },
      { k: 'i', hint: 'sh', init: true },
      { k: 'o', hint: '零/uo', init: true },
      { k: 'p', hint: 'ou' },
    ]),
    Object.freeze([
      { k: 'a', hint: 'a' },
      { k: 's', hint: 'ai' },
      { k: 'd', hint: 'ao' },
      { k: 'f', hint: 'an' },
      { k: 'g', hint: 'ang' },
      { k: 'h', hint: 'iang' },
      { k: 'j', hint: 'ian' },
      { k: 'k', hint: 'iao' },
      { k: 'l', hint: 'in' },
    ]),
    Object.freeze([
      { k: 'z', hint: 'un' },
      { k: 'x', hint: 'ue/uai' },
      { k: 'c', hint: 'uan' },
      { k: 'v', hint: 'zh/ui', init: true },
      { k: 'b', hint: 'ia/ua' },
      { k: 'n', hint: 'iu' },
      { k: 'm', hint: 'ie' },
    ]),
  ]);

  const KEY_HINT_MAP = (() => {
    const m = Object.create(null);
    for (const row of KEYCAP_ROWS) {
      for (const item of row) m[item.k] = item;
    }
    return m;
  })();

  // Canonical 10-9-7 QWERTY key centers matching ime-scheme::KEYCAP_HINTS.
  const KEY_CENTERS = (() => {
    const m = Object.create(null);
    const rowOffsets = [0.5, 1.0, 2.0];
    KEYCAP_ROWS.forEach((row, rIdx) => {
      row.forEach((item, cIdx) => {
        m[item.k] = { x: rowOffsets[rIdx] + cIdx, y: rIdx + 0.5 };
      });
    });
    return m;
  })();

  const CN_PUNCT = Object.freeze({
    ',': '，',
    '.': '。',
    '?': '？',
    '!': '！',
    ';': '；',
    ':': '：',
    '(': '（',
    ')': '）',
    '[': '【',
    ']': '】',
    '<': '《',
    '>': '》',
    '\\': '、',
    '^': '……',
    '_': '——',
    '~': '～',
  });

  const SYM_SETS = Object.freeze({
    cn: ['1', '2', '3', '4', '5', '6', '7', '8', '9', '0', '，', '。', '？', '！', '：', '；', '、', '“', '”', '（', '）', '【', '】', '《', '》', '……', '——', '·', '～', '-', '=', '+'],
    code: ['1', '2', '3', '4', '5', '6', '7', '8', '9', '0', '/', '_', '-', '=', '`', '~', '(', ')', '[', ']', '{', '}', '<', '>', ':', ';', '"', "'", '.', ',', '|', '\\'],
  });

  let instance = null;

  function normalizeBaseUrl(endpoint) {
    if (!endpoint) return '';
    return String(endpoint).replace(/\/+$/, '');
  }

  function resolveWsUrl(base, wsPath) {
    const tail = wsPath || '/ws';
    if (/^wss?:\/\//i.test(base)) return `${base}${tail}`;
    if (/^https?:\/\//i.test(base)) {
      return `${base.replace(/^http/i, 'ws')}${tail}`;
    }
    const proto = location.protocol === 'https:' ? 'wss:' : 'ws:';
    const prefix = base.startsWith('/') ? base : (base ? `/${base}` : '');
    return `${proto}//${location.host}${prefix}${tail}`;
  }

  function resolveHttpUrl(base, apiPrefix, path) {
    const fullPath = `${apiPrefix}${path}`;
    if (/^https?:\/\//i.test(base)) return `${base}${fullPath}`;
    const prefix = base.startsWith('/') ? base : (base ? `/${base}` : '');
    return `${prefix}${fullPath}`;
  }

  function showTopLayer(el) {
    el.hidden = false;
    try {
      if (typeof el.showPopover === 'function' && !el.matches(':popover-open')) {
        el.showPopover();
      }
    } catch {}
  }

  function hideTopLayer(el) {
    try {
      if (typeof el.hidePopover === 'function' && el.matches(':popover-open')) {
        el.hidePopover();
      }
    } catch {}
    el.hidden = true;
  }

  function isEditableTarget(el, selector) {
    if (!el || !(el instanceof HTMLElement)) return false;
    if (el.disabled || el.readOnly) return false;
    if (el.hasAttribute('data-ime-ignore')) return false;
    if (el.matches(selector)) return true;
    return false;
  }

  function isNativeEditableElement(el) {
    if (!el || !(el instanceof HTMLElement)) return false;
    if (el.disabled || el.readOnly) return false;
    if (el.isContentEditable) return true;
    if (el.tagName === 'TEXTAREA') return true;
    if (el.tagName === 'INPUT') {
      const t = (el.type || 'text').toLowerCase();
      return !['button', 'checkbox', 'color', 'file', 'hidden', 'image', 'radio', 'range', 'reset', 'submit'].includes(t);
    }
    return false;
  }

  function readCursorContext(el) {
    if (!el) return { left: '', right: '' };
    if (typeof el.selectionStart === 'number' && typeof el.value === 'string') {
      const start = el.selectionStart;
      const end = el.selectionEnd ?? start;
      const left = el.value.slice(Math.max(0, start - 180), start);
      const right = el.value.slice(end, Math.min(el.value.length, end + 40));
      return { left, right };
    }
    return { left: '', right: '' };
  }

  function insertTextIntoElement(el, text) {
    if (!el) return;
    if (document.activeElement !== el) {
      el.focus({ preventScroll: true });
    }
    let inserted = false;
    try {
      if (typeof document.execCommand === 'function') {
        inserted = document.execCommand('insertText', false, text);
      }
    } catch {}
    if (!inserted && typeof el.setRangeText === 'function') {
      const start = el.selectionStart ?? el.value.length;
      const end = el.selectionEnd ?? start;
      el.setRangeText(text, start, end, 'end');
      el.dispatchEvent(new InputEvent('input', {
        bubbles: true,
        cancelable: false,
        inputType: 'insertText',
        data: text,
      }));
    }
  }

  function deleteBackwardInElement(el) {
    if (!el) return;
    if (document.activeElement !== el) {
      el.focus({ preventScroll: true });
    }
    const start = el.selectionStart ?? 0;
    const end = el.selectionEnd ?? start;
    if (start === 0 && end === 0) return;
    let deleted = false;
    try {
      if (typeof document.execCommand === 'function') {
        deleted = document.execCommand('delete', false);
      }
    } catch {}
    if (!deleted && typeof el.setRangeText === 'function') {
      const delStart = start === end ? Math.max(0, start - 1) : start;
      el.setRangeText('', delStart, end, 'end');
      el.dispatchEvent(new InputEvent('input', {
        bubbles: true,
        cancelable: false,
        inputType: 'deleteContentBackward',
        data: null,
      }));
    }
  }

  function moveCursorInElement(el, deltaChars) {
    if (!el || typeof el.selectionStart !== 'number') return;
    const next = Math.max(0, Math.min(el.value.length, el.selectionStart + deltaChars));
    el.setSelectionRange(next, next);
  }

  function measureCaretRect(el) {
    const rect = el.getBoundingClientRect();
    if (typeof el.selectionStart !== 'number') {
      return { left: rect.left + 8, top: rect.top + 8, bottom: rect.bottom };
    }
    const cs = getComputedStyle(el);
    const mirror = document.createElement('div');
    const props = [
      'boxSizing', 'width', 'paddingTop', 'paddingRight', 'paddingBottom', 'paddingLeft',
      'borderTopWidth', 'borderRightWidth', 'borderBottomWidth', 'borderLeftWidth',
      'fontFamily', 'fontSize', 'fontWeight', 'fontStyle', 'letterSpacing',
      'lineHeight', 'textTransform', 'wordSpacing', 'tabSize',
    ];
    mirror.style.position = 'fixed';
    mirror.style.visibility = 'hidden';
    mirror.style.pointerEvents = 'none';
    mirror.style.left = '-99999px';
    mirror.style.top = '0';
    mirror.style.whiteSpace = el.tagName === 'TEXTAREA' ? 'pre-wrap' : 'pre';
    mirror.style.wordWrap = 'break-word';
    mirror.style.overflow = 'hidden';
    for (const p of props) mirror.style[p] = cs[p];

    const pos = el.selectionStart;
    mirror.textContent = el.value.slice(0, pos);
    const marker = document.createElement('span');
    marker.textContent = '\u200b';
    mirror.appendChild(marker);
    document.body.appendChild(mirror);

    const lineH = parseFloat(cs.lineHeight) || (parseFloat(cs.fontSize) || 14) * 1.4;
    const x = rect.left + marker.offsetLeft - el.scrollLeft;
    const y = rect.top + marker.offsetTop - el.scrollTop;
    mirror.remove();

    return {
      left: Math.max(rect.left, Math.min(rect.right - 16, x)),
      top: Math.max(rect.top, Math.min(rect.bottom, y)),
      bottom: Math.max(rect.top + lineH, Math.min(rect.bottom + 6, y + lineH)),
    };
  }

  class ImeController {
    constructor(opts = {}) {
      this.opts = Object.assign({
        endpoint: '',
        apiPrefix: '/api/v1',
        wsPath: '/ws',
        appId: 'web',
        initialEnabled: true,
        selector: 'textarea:not([data-ime-ignore]), input[type="text"]:not([data-ime-ignore]), input[type="search"]:not([data-ime-ignore])',
        scopes: null,
        getContext: null,
        pageSize: 5,
        useNeural: true,
        keycapHints: 'hide', // 'show' | 'subtle' | 'hide'
        forceVirtualKeyboard: 'auto', // 'auto' | 'always' | 'never'
        syncBudgetMs: 45,
        haptics: true,
        showPillWhenDisabled: false,
        onKeyboardHeightChange: null,
        onCandidates: null,
        onModeChange: null,
        onCommit: null,
        onOpenSettings: null,
        voiceHold: null,
      }, opts);

      this.baseUrl = normalizeBaseUrl(this.opts.endpoint);
      this.apiPrefix = normalizeBaseUrl(this.opts.apiPrefix);
      this.wsPath = this.opts.wsPath || '/ws';
      this.enabled = Boolean(this.opts.initialEnabled);
      this.cnMode = true;
      this.nativeKeyboardEscape = false;
      this.virtualKbMode = this.detectInitialVirtualMode();
      this.kbVisible = false;
      this.kbShifted = false;
      this.symMode = false;
      this.symTab = 'cn';
      this.drawerOpen = false;
      this.openDoubleQuote = false;
      this.openSingleQuote = false;

      // Active focused input & composing state
      this.activeEl = null;
      this.savedInputMode = new WeakMap();
      this.rawKeys = '';
      this.keyInputs = [];
      this.candidates = [];
      this.preeditPinyin = '';
      this.stage = 'fast';
      this.tier1Ms = 0;
      this.tier2Ms = null;
      this.neuralModel = null;
      this.page = 0;
      this.activeIdx = 0;
      this.userInteractedWithPage = false;

      // Shift solo-tap tracking
      this.shiftDownOnly = false;
      this.systemImeActive = false;

      // Networking state
      this.ws = null;
      this.wsConnected = false;
      this.wsEverOpened = false;
      this.wsFailCount = 0;
      this.wsDisabledFallbackHttp = false;
      this.wsReconnectDelay = 400;
      this.wsReconnectTimer = null;
      this.seq = 0;
      this.lastContextHash = '';
      this.activeScopeNames = ['global'];
      this.httpAbort = null;

      // Multi-touch rollover & gestures
      this.activePointers = new Map();
      this.bsRepeatTimer = null;
      this.spaceDrag = null;

      this.ac = new AbortController();
      this.buildDom();
      this.bindGlobalEvents();
      if (this.enabled) {
        this.connectWs();
      }
    }

    detectInitialVirtualMode() {
      if (this.opts.forceVirtualKeyboard === 'always') return true;
      if (this.opts.forceVirtualKeyboard === 'never') return false;
      const coarse = globalThis.matchMedia?.('(pointer: coarse)')?.matches || false;
      const androidUa = /Android/i.test(navigator.userAgent || '');
      return coarse || androidUa;
    }

    setVirtualMode(isVirtual) {
      this.virtualKbMode = Boolean(isVirtual);
      if (this.activeEl) {
        this.applyInputMode(this.activeEl);
        if (this.virtualKbMode && this.enabled && !this.nativeKeyboardEscape) {
          this.showVirtualKeyboard();
        } else {
          this.hideVirtualKeyboard();
        }
      }
      this.render();
      this.opts.onModeChange?.(this.getState());
    }

    setEnabled(flag) {
      this.enabled = Boolean(flag);
      if (!this.enabled) {
        this.clearComposing();
        if (this.activeEl) this.restoreInputMode(this.activeEl);
        this.hideVirtualKeyboard();
      } else {
        if (!this.wsConnected && !this.ws && !this.wsDisabledFallbackHttp) {
          this.connectWs();
        }
        const focused = document.activeElement;
        if (!this.activeEl && isEditableTarget(focused, this.opts.selector)) {
          this.activeEl = focused;
        }
        if (this.activeEl) {
          this.applyInputMode(this.activeEl);
          this.syncHostContext(false);
          if (this.virtualKbMode && !this.nativeKeyboardEscape) {
            this.showVirtualKeyboard();
          }
        }
      }
      this.render();
      this.opts.onModeChange?.(this.getState());
    }

    setUseNeural(flag) {
      this.opts.useNeural = Boolean(flag);
      if (this.rawKeys) this.requestCompose();
      this.render();
      this.opts.onModeChange?.(this.getState());
    }

    setKeycapHints(mode) {
      this.opts.keycapHints = mode;
      this.kbEl.dataset.hints = mode;
      this.opts.onModeChange?.(this.getState());
    }

    getState() {
      return {
        enabled: this.enabled,
        cnMode: this.cnMode,
        virtualKbMode: this.virtualKbMode,
        nativeKeyboardEscape: this.nativeKeyboardEscape,
        wsConnected: this.wsConnected,
        transport: this.wsConnected ? 'ws' : 'http',
        useNeural: this.opts.useNeural,
        keycapHints: this.opts.keycapHints,
        neuralModel: this.neuralModel,
        rawKeys: this.rawKeys,
        candidatesCount: this.candidates.length,
      };
    }

    /* ---------- Networking ---------- */

    connectWs() {
      if (this.ac.signal.aborted || this.wsDisabledFallbackHttp) return;
      try {
        const ws = new WebSocket(resolveWsUrl(this.baseUrl, this.wsPath));
        this.ws = ws;
        ws.addEventListener('open', () => {
          this.wsConnected = true;
          this.wsEverOpened = true;
          this.wsFailCount = 0;
          this.wsReconnectDelay = 400;
          this.lastContextHash = '';
          this.syncHostContext(true);
          this.renderPill();
        });
        ws.addEventListener('message', ev => {
          this.handleWsMessage(ev.data);
        });
        ws.addEventListener('close', () => {
          const wasOpen = this.wsConnected;
          this.wsConnected = false;
          this.ws = null;
          if (!wasOpen && !this.wsEverOpened) {
            this.wsFailCount += 1;
            // Behind HTTP-only reverse proxies (e.g. Connection: ""), stop retrying WS and use clean HTTP/2
            if (this.wsFailCount >= 2) {
              this.wsDisabledFallbackHttp = true;
              this.renderPill();
              return;
            }
          }
          this.renderPill();
          if (!this.ac.signal.aborted && this.enabled) {
            clearTimeout(this.wsReconnectTimer);
            this.wsReconnectTimer = setTimeout(() => {
              this.wsReconnectDelay = Math.min(8000, this.wsReconnectDelay * 1.6);
              this.connectWs();
            }, this.wsReconnectDelay);
          }
        });
        ws.addEventListener('error', () => {});
      } catch {
        this.wsConnected = false;
        this.wsDisabledFallbackHttp = true;
      }
    }

    wsSend(obj) {
      if (this.ws && this.ws.readyState === WebSocket.OPEN) {
        this.ws.send(JSON.stringify(obj));
        return true;
      }
      return false;
    }

    handleWsMessage(raw) {
      let msg;
      try {
        msg = JSON.parse(raw);
      } catch {
        return;
      }
      if (msg.type === 'candidates') {
        if (msg.seq !== this.seq) return;
        this.applyComposeResponse(msg.payload);
      }
    }

    async refreshContext(force = true) {
      return this.syncHostContext(force);
    }

    async syncHostContext(force = false) {
      if (typeof this.opts.getContext !== 'function') {
        this.activeScopeNames = this.resolveScopeNames(null);
        return;
      }
      let ctx = null;
      try {
        ctx = this.opts.getContext(this.activeEl);
      } catch {
        return;
      }
      if (!ctx || !ctx.scope) {
        this.activeScopeNames = this.resolveScopeNames(null);
        return;
      }
      this.activeScopeNames = this.resolveScopeNames(ctx.scope);

      // Host can set `managedRemotely: true` when it syncs the scope via a dedicated server endpoint
      if (ctx.managedRemotely) {
        return;
      }

      const payload = {
        scope: String(ctx.scope),
        domain: ctx.domain || null,
        ttl_sec: ctx.ttl_sec || 3600,
        hotwords: Array.isArray(ctx.hotwords) ? ctx.hotwords : [],
        recent_messages: Array.isArray(ctx.recent_messages) ? ctx.recent_messages : [],
      };
      const hash = JSON.stringify(payload);
      if (!force && hash === this.lastContextHash) return;
      this.lastContextHash = hash;

      if (!this.wsSend({ type: 'context.sync', payload })) {
        try {
          await fetch(resolveHttpUrl(this.baseUrl, this.apiPrefix, '/context'), {
            method: 'PUT',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(payload),
          });
        } catch {}
      }
    }

    resolveScopeNames(dynamicScope) {
      const list = ['global'];
      if (this.opts.appId) list.push(`app:${this.opts.appId}`);
      const extra = typeof this.opts.scopes === 'function'
        ? this.opts.scopes(this.activeEl)
        : this.opts.scopes;
      if (Array.isArray(extra)) {
        for (const s of extra) {
          if (s && !list.includes(s)) list.push(String(s));
        }
      }
      if (dynamicScope && !list.includes(dynamicScope)) {
        list.push(String(dynamicScope));
      }
      return list;
    }

    requestCompose() {
      const rawKeys = this.rawKeys;
      if (!rawKeys) {
        this.candidates = [];
        this.preeditPinyin = '';
        this.page = 0;
        this.activeIdx = 0;
        this.render();
        return;
      }

      this.seq += 1;
      const mySeq = this.seq;
      this.stage = 'pending';
      this.userInteractedWithPage = false;

      const { left, right } = readCursorContext(this.activeEl);
      let ctxDomain = null;
      let dynamicScope = null;
      if (typeof this.opts.getContext === 'function') {
        try {
          const ctx = this.opts.getContext(this.activeEl);
          ctxDomain = ctx?.domain || null;
          dynamicScope = ctx?.scope || null;
        } catch {}
      }
      const scopes = this.resolveScopeNames(dynamicScope);
      this.activeScopeNames = scopes;

      const payload = {
        raw_keys: rawKeys,
        key_inputs: this.keyInputs.slice(),
        scopes,
        left_text: left,
        right_text: right,
        domain: ctxDomain,
        max_candidates: 25,
        use_neural: this.opts.useNeural,
      };

      const sent = this.wsSend({
        type: 'compose',
        seq: mySeq,
        payload,
        sync_budget_ms: this.opts.syncBudgetMs,
      });

      if (!sent) {
        this.httpAbort?.abort();
        const ac = new AbortController();
        this.httpAbort = ac;
        fetch(resolveHttpUrl(this.baseUrl, this.apiPrefix, '/compose'), {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify(payload),
          signal: ac.signal,
        })
          .then(r => (r.ok ? r.json() : null))
          .then(data => {
            if (data && mySeq === this.seq) {
              this.applyComposeResponse(data);
            }
          })
          .catch(() => {});
      }
    }

    applyComposeResponse(resp) {
      if (!resp) return;
      if (resp.stage === 'refined' && this.userInteractedWithPage) {
        this.stage = 'refined';
        this.tier2Ms = resp.tier2_ms;
        this.neuralModel = resp.neural_model || this.neuralModel;
        this.opts.onCandidates?.(resp);
        this.renderHeaderMetaOnly();
        return;
      }

      this.stage = resp.stage || 'fast';
      this.preeditPinyin = resp.preedit_pinyin || resp.raw_keys || this.rawKeys;
      this.candidates = Array.isArray(resp.candidates) ? resp.candidates : [];
      this.tier1Ms = resp.tier1_ms || 0;
      this.tier2Ms = resp.tier2_ms ?? null;
      this.neuralModel = resp.neural_model || this.neuralModel;
      this.page = 0;
      this.activeIdx = 0;

      this.opts.onCandidates?.(resp);
      this.render();
    }

    sendCommitFeedback(code, word, leftBefore) {
      const payload = {
        scopes: this.activeScopeNames,
        code,
        word,
        left_text: leftBefore,
      };
      if (!this.wsSend({ type: 'commit', ...payload })) {
        fetch(resolveHttpUrl(this.baseUrl, this.apiPrefix, '/commit'), {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify(payload),
        }).catch(() => {});
      }
      this.opts.onCommit?.(payload);
    }

    forgetCandidate(word) {
      if (!word) return;
      if (!this.wsSend({ type: 'forget', scope: null, word })) {
        fetch(resolveHttpUrl(this.baseUrl, this.apiPrefix, '/user-words'), {
          method: 'DELETE',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ scope: null, word }),
        }).catch(() => {});
      }
      if (this.rawKeys) this.requestCompose();
    }

    /* ---------- Composing Actions ---------- */

    pushKey(ch, touchPoint = null) {
      if (this.rawKeys.length >= 48) return;
      this.ensureActiveInputFocus();
      this.rawKeys += ch;
      this.keyInputs.push({ key: ch, touch: touchPoint });
      this.drawerOpen = false;
      this.requestCompose();
      this.render();
    }

    popKey() {
      if (!this.rawKeys) return false;
      this.rawKeys = this.rawKeys.slice(0, -1);
      this.keyInputs.pop();
      this.drawerOpen = false;
      if (!this.rawKeys) {
        this.clearComposing();
      } else {
        this.requestCompose();
        this.render();
      }
      return true;
    }

    clearComposing() {
      this.seq += 1;
      this.rawKeys = '';
      this.keyInputs = [];
      this.candidates = [];
      this.preeditPinyin = '';
      this.page = 0;
      this.activeIdx = 0;
      this.drawerOpen = false;
      this.render();
    }

    commitCandidateAt(globalIndex, appendText = '') {
      const cand = this.candidates[globalIndex];
      if (!cand) {
        if (this.rawKeys) this.commitRaw(appendText);
        return;
      }
      const { left } = readCursorContext(this.activeEl);
      const consumed = Math.max(1, Math.min(this.rawKeys.length, cand.consumed_keys || this.rawKeys.length));
      const consumedCode = this.rawKeys.slice(0, consumed);

      insertTextIntoElement(this.activeEl, cand.text + appendText);
      if (cand.source !== 'raw_ascii') {
        this.sendCommitFeedback(consumedCode, cand.text, left);
      }

      if (consumed < this.rawKeys.length) {
        this.rawKeys = this.rawKeys.slice(consumed);
        this.keyInputs = this.keyInputs.slice(consumed);
        this.drawerOpen = false;
        this.requestCompose();
        this.render();
      } else {
        this.clearComposing();
      }
    }

    commitRaw(appendText = '') {
      if (!this.rawKeys) return;
      insertTextIntoElement(this.activeEl, this.rawKeys + appendText);
      this.clearComposing();
    }

    turnPage(delta) {
      if (!this.candidates.length) return;
      const totalPages = Math.max(1, Math.ceil(this.candidates.length / this.opts.pageSize));
      const next = this.page + delta;
      if (next < 0 || next >= totalPages) return;
      this.page = next;
      this.activeIdx = 0;
      this.userInteractedWithPage = true;
      this.renderFloat();
    }

    moveHighlight(delta) {
      if (!this.candidates.length) return;
      const pageSize = this.opts.pageSize;
      const total = this.candidates.length;
      const curGlobal = this.page * pageSize + this.activeIdx;
      const nextGlobal = Math.max(0, Math.min(total - 1, curGlobal + delta));
      this.page = Math.floor(nextGlobal / pageSize);
      this.activeIdx = nextGlobal % pageSize;
      this.userInteractedWithPage = true;
      this.renderFloat();
    }

    mapChinesePunctuation(key) {
      if (key === '"') {
        this.openDoubleQuote = !this.openDoubleQuote;
        return this.openDoubleQuote ? '“' : '”';
      }
      if (key === "'") {
        this.openSingleQuote = !this.openSingleQuote;
        return this.openSingleQuote ? '‘' : '’';
      }
      if (key === '.') {
        const { left } = readCursorContext(this.activeEl);
        if (left && /[0-9]$/.test(left)) return '.';
      }
      return CN_PUNCT[key] || null;
    }

    /* ---------- Focus & inputmode Management ---------- */

    applyInputMode(el) {
      if (!el) return;
      if (!this.savedInputMode.has(el)) {
        this.savedInputMode.set(el, el.getAttribute('inputmode'));
      }
      if (this.enabled && this.virtualKbMode && !this.nativeKeyboardEscape) {
        el.setAttribute('inputmode', 'none');
      } else {
        this.restoreInputMode(el);
      }
    }

    restoreInputMode(el) {
      if (!el || !this.savedInputMode.has(el)) return;
      const prev = this.savedInputMode.get(el);
      if (prev === null || prev === undefined) {
        el.removeAttribute('inputmode');
      } else {
        el.setAttribute('inputmode', prev);
      }
    }

    showVirtualKeyboard() {
      if (!this.kbVisible) {
        this.kbVisible = true;
        showTopLayer(this.kbEl);
      }
      this.notifyKeyboardHeight();
    }

    hideVirtualKeyboard() {
      this.abortSpaceVoiceHold(true);
      if (this.kbVisible) {
        this.kbVisible = false;
        hideTopLayer(this.kbEl);
        hideTopLayer(this.keyPopEl);
        this.drawerOpen = false;
      }
      this.notifyKeyboardHeight();
    }

    ensureActiveInputFocus() {
      if (!this.activeEl || !this.activeEl.isConnected || this.activeEl.disabled) return false;
      if (this.enabled && this.virtualKbMode && !this.nativeKeyboardEscape) {
        this.applyInputMode(this.activeEl);
      }
      if (document.activeElement !== this.activeEl) {
        this.activeEl.focus({ preventScroll: true });
      }
      return true;
    }

    abortSpaceVoiceHold(cancelled = true) {
      if (!this.spaceDrag) return;
      clearTimeout(this.spaceDrag.voiceTimer);
      this.spaceDrag.voiceTimer = null;
      const wasVoice = this.spaceDrag.voiceActive;
      this.spaceDrag = null;
      if (this.kbSpaceBtn) {
        this.kbSpaceBtn.dataset.pressed = 'false';
        delete this.kbSpaceBtn.dataset.voiceState;
      }
      if (wasVoice) {
        this.opts.voiceHold?.end?.(Boolean(cancelled));
      }
    }

    notifyKeyboardHeight() {
      const h = this.kbVisible ? Math.ceil(this.kbEl.getBoundingClientRect().height) : 0;
      document.documentElement.classList.toggle('wime-kb-open', h > 0);
      document.documentElement.style.setProperty('--ime-keyboard-height', `${h}px`);
      this.opts.onKeyboardHeightChange?.(h);
    }

    escapeToNativeKeyboard() {
      this.nativeKeyboardEscape = true;
      this.clearComposing();
      this.hideVirtualKeyboard();
      if (this.activeEl) {
        const el = this.activeEl;
        this.restoreInputMode(el);
        el.blur();
        setTimeout(() => {
          el.focus({ preventScroll: false });
          this.renderPill();
        }, 40);
      }
      this.render();
    }

    returnFromNativeKeyboard() {
      this.nativeKeyboardEscape = false;
      if (this.activeEl && this.enabled && this.virtualKbMode) {
        this.applyInputMode(this.activeEl);
        this.showVirtualKeyboard();
      }
      this.render();
    }

    /* ---------- Global Event Listeners ---------- */

    bindGlobalEvents() {
      const { signal } = this.ac;

      document.addEventListener('focusin', ev => {
        const target = ev.target;
        if (!isEditableTarget(target, this.opts.selector)) return;
        if (this.activeEl && this.activeEl !== target) {
          this.clearComposing();
          this.restoreInputMode(this.activeEl);
        }
        this.activeEl = target;
        if (!this.enabled) {
          this.renderPill();
          return;
        }
        this.applyInputMode(target);
        this.syncHostContext(false);
        if (this.virtualKbMode && !this.nativeKeyboardEscape) {
          this.showVirtualKeyboard();
        }
        this.render();
      }, { signal, capture: true });

      document.addEventListener('focusout', ev => {
        const target = ev.target;
        if (target !== this.activeEl) return;
        setTimeout(() => {
          const focused = document.activeElement;
          if (focused === this.activeEl) return;
          // Keep the docked virtual keyboard visible when tapping non-input areas of the screen
          // (messages, buttons, empty space) until explicitly dismissed or focusing a native-only field.
          if (this.kbVisible && this.enabled && this.virtualKbMode && !this.nativeKeyboardEscape) {
            const activeAlive = Boolean(this.activeEl && this.activeEl.isConnected && !this.activeEl.disabled);
            const movedToExcludedInput = Boolean(
              focused
              && focused !== this.activeEl
              && isNativeEditableElement(focused)
              && !isEditableTarget(focused, this.opts.selector)
            );
            if (activeAlive && !movedToExcludedInput) {
              return;
            }
          }
          if (this.activeEl) {
            this.clearComposing();
            this.restoreInputMode(this.activeEl);
            this.activeEl = null;
          }
          this.hideVirtualKeyboard();
          this.render();
        }, 60);
      }, { signal, capture: true });

      document.addEventListener('compositionstart', () => {
        this.systemImeActive = true;
        this.clearComposing();
        this.renderPill();
      }, { signal, capture: true });

      document.addEventListener('compositionend', () => {
        this.systemImeActive = false;
        this.renderPill();
      }, { signal, capture: true });

      document.addEventListener('keydown', ev => this.onKeyDown(ev), { signal, capture: true });
      document.addEventListener('keyup', ev => this.onKeyUp(ev), { signal, capture: true });

      window.addEventListener('resize', () => {
        if (this.rawKeys && !this.kbVisible) this.positionFloat();
        if (this.kbVisible) this.notifyKeyboardHeight();
      }, { signal });

      window.visualViewport?.addEventListener('resize', () => {
        if (this.rawKeys && !this.kbVisible) this.positionFloat();
        if (this.kbVisible) this.notifyKeyboardHeight();
      }, { signal });

      window.addEventListener('scroll', () => {
        if (this.rawKeys && !this.kbVisible) this.positionFloat();
      }, { signal, capture: true });

      window.addEventListener('blur', () => {
        this.abortSpaceVoiceHold(true);
      }, { signal });
    }

    consumeEvent(ev) {
      ev.preventDefault();
      ev.stopPropagation();
      ev.stopImmediatePropagation();
    }

    onKeyDown(ev) {
      if (!this.enabled || !this.activeEl || document.activeElement !== this.activeEl) return;
      if (ev.isComposing || ev.keyCode === 229 || this.systemImeActive) return;

      if (
        this.kbVisible
        && this.opts.forceVirtualKeyboard === 'auto'
        && ev.isTrusted
        && !['Escape', 'Shift', 'Control', 'Alt', 'Meta', 'Tab'].includes(ev.key)
      ) {
        this.virtualKbMode = false;
        this.restoreInputMode(this.activeEl);
        this.hideVirtualKeyboard();
        this.render();
      }

      if (ev.key === 'Shift') {
        if (!ev.repeat) this.shiftDownOnly = true;
        return;
      } else {
        this.shiftDownOnly = false;
      }

      if (ev.ctrlKey && ev.code === 'Space') {
        this.consumeEvent(ev);
        if (this.rawKeys) this.commitRaw();
        this.cnMode = !this.cnMode;
        this.render();
        this.opts.onModeChange?.(this.getState());
        return;
      }

      if (ev.ctrlKey || ev.metaKey || ev.altKey) return;
      if (!this.cnMode) return;

      const composing = this.rawKeys.length > 0;

      if (/^[a-zA-Z]$/.test(ev.key)) {
        this.consumeEvent(ev);
        this.pushKey(ev.key, null);
        return;
      }

      if (composing) {
        if (ev.key === "'" && !this.rawKeys.endsWith("'")) {
          this.consumeEvent(ev);
          this.pushKey("'", null);
          return;
        }
        if (ev.key === '-' || ev.key === 'PageUp') {
          this.consumeEvent(ev);
          this.turnPage(-1);
          return;
        }
        if (ev.key === '=' || ev.key === 'PageDown') {
          this.consumeEvent(ev);
          this.turnPage(1);
          return;
        }
        if (ev.key === 'ArrowLeft') {
          this.consumeEvent(ev);
          this.moveHighlight(-1);
          return;
        }
        if (ev.key === 'ArrowRight') {
          this.consumeEvent(ev);
          this.moveHighlight(1);
          return;
        }
        if (ev.key === ' ') {
          this.consumeEvent(ev);
          this.commitCandidateAt(this.page * this.opts.pageSize + this.activeIdx);
          return;
        }
        if (/^[1-9]$/.test(ev.key)) {
          const slot = Number(ev.key) - 1;
          if (slot < this.opts.pageSize) {
            const globalIdx = this.page * this.opts.pageSize + slot;
            if (globalIdx < this.candidates.length) {
              this.consumeEvent(ev);
              this.commitCandidateAt(globalIdx);
              return;
            }
          }
        }
        if (ev.key === 'Enter') {
          this.consumeEvent(ev);
          this.commitRaw();
          return;
        }
        if (ev.key === 'Backspace') {
          this.consumeEvent(ev);
          this.popKey();
          return;
        }
        if (ev.key === 'Escape') {
          this.consumeEvent(ev);
          this.clearComposing();
          return;
        }
        if (ev.key === 'Delete' && ev.shiftKey) {
          this.consumeEvent(ev);
          const cand = this.candidates[this.page * this.opts.pageSize + this.activeIdx];
          if (cand) this.forgetCandidate(cand.text);
          return;
        }
        const punct = this.mapChinesePunctuation(ev.key);
        if (punct) {
          this.consumeEvent(ev);
          this.commitCandidateAt(this.page * this.opts.pageSize + this.activeIdx, punct);
          return;
        }
      } else {
        const punct = this.mapChinesePunctuation(ev.key);
        if (punct) {
          this.consumeEvent(ev);
          insertTextIntoElement(this.activeEl, punct);
        }
      }
    }

    onKeyUp(ev) {
      if (!this.enabled || !this.activeEl || document.activeElement !== this.activeEl) return;
      if (ev.key === 'Shift' && this.shiftDownOnly) {
        this.shiftDownOnly = false;
        if (this.rawKeys) this.commitRaw();
        this.cnMode = !this.cnMode;
        this.render();
        this.opts.onModeChange?.(this.getState());
      }
    }

    /* ---------- DOM Construction ---------- */

    buildDom() {
      const fl = document.createElement('div');
      fl.className = 'wime-float';
      fl.setAttribute('popover', 'manual');
      fl.hidden = true;
      fl.setAttribute('role', 'listbox');
      fl.setAttribute('aria-label', '拼音加加候选词');
      fl.addEventListener('pointerdown', e => e.preventDefault());
      fl.innerHTML = `
        <div class="wime-float-head">
          <div class="wime-preedit">
            <span class="wime-preedit-py"></span>
            <span class="wime-preedit-raw"></span>
          </div>
          <div class="wime-head-meta">
            <span class="wime-stage-dot" data-stage="fast"></span>
            <span class="wime-pager">
              <button type="button" class="wime-pager-btn" data-page="-1" title="上一页 (-)">-</button>
              <span class="wime-page-label">1/1</span>
              <button type="button" class="wime-pager-btn" data-page="1" title="下一页 (=)">=</button>
            </span>
          </div>
        </div>
        <div class="wime-cands"></div>
      `;
      fl.querySelectorAll('.wime-pager-btn').forEach(btn => {
        btn.addEventListener('click', () => this.turnPage(Number(btn.dataset.page)));
      });
      document.body.appendChild(fl);
      this.floatEl = fl;
      this.floatPyEl = fl.querySelector('.wime-preedit-py');
      this.floatRawEl = fl.querySelector('.wime-preedit-raw');
      this.floatStageEl = fl.querySelector('.wime-stage-dot');
      this.floatPageEl = fl.querySelector('.wime-page-label');
      this.floatPrevBtn = fl.querySelector('[data-page="-1"]');
      this.floatNextBtn = fl.querySelector('[data-page="1"]');
      this.floatCandsEl = fl.querySelector('.wime-cands');

      const pill = document.createElement('div');
      pill.className = 'wime-pill';
      pill.setAttribute('popover', 'manual');
      pill.hidden = true;
      pill.addEventListener('pointerdown', e => e.preventDefault());
      pill.innerHTML = `
        <button type="button" class="wime-pill-btn" data-act="mode">拼加·中</button>
        <button type="button" class="wime-pill-btn" data-act="kb" title="切换触屏软键盘">软键盘</button>
        <button type="button" class="wime-pill-btn" data-act="settings" hidden title="双拼设置与热词">设置</button>
        <span class="wime-pill-note"></span>
      `;
      pill.querySelector('[data-act="mode"]').addEventListener('click', () => {
        if (this.rawKeys) this.commitRaw();
        this.cnMode = !this.cnMode;
        this.render();
      });
      pill.querySelector('[data-act="kb"]').addEventListener('click', () => {
        if (this.nativeKeyboardEscape) {
          this.returnFromNativeKeyboard();
        } else {
          this.setVirtualMode(!this.virtualKbMode);
        }
      });
      const pillSettingsBtn = pill.querySelector('[data-act="settings"]');
      if (typeof this.opts.onOpenSettings === 'function') {
        pillSettingsBtn.hidden = false;
        pillSettingsBtn.addEventListener('click', () => this.opts.onOpenSettings(pillSettingsBtn));
      }
      document.body.appendChild(pill);
      this.pillEl = pill;
      this.pillModeBtn = pill.querySelector('[data-act="mode"]');
      this.pillKbBtn = pill.querySelector('[data-act="kb"]');
      this.pillNoteEl = pill.querySelector('.wime-pill-note');

      const pop = document.createElement('div');
      pop.className = 'wime-key-pop';
      pop.setAttribute('popover', 'manual');
      pop.hidden = true;
      pop.innerHTML = `<span class="wime-key-pop-main"></span><span class="wime-key-pop-hint"></span>`;
      document.body.appendChild(pop);
      this.keyPopEl = pop;
      this.keyPopMain = pop.querySelector('.wime-key-pop-main');
      this.keyPopHint = pop.querySelector('.wime-key-pop-hint');

      this.buildVirtualKeyboardDom();
    }

    buildVirtualKeyboardDom() {
      const kb = document.createElement('div');
      kb.className = 'wime-kb';
      kb.setAttribute('popover', 'manual');
      kb.hidden = true;
      kb.dataset.hints = this.opts.keycapHints;
      kb.dataset.pinchOwner = 'true';
      kb.setAttribute('role', 'region');
      kb.setAttribute('aria-label', '拼音加加虚拟键盘');
      kb.addEventListener('pointerdown', e => {
        if (!e.target.closest('.wime-kb-drawer, .wime-kb-strip')) {
          e.preventDefault();
        }
      });

      const bar = document.createElement('div');
      bar.className = 'wime-kb-bar';
      const strip = document.createElement('div');
      strip.className = 'wime-kb-strip';
      const barRight = document.createElement('div');
      barRight.style.display = 'flex';
      barRight.style.gap = '4px';
      barRight.innerHTML = `
        <button type="button" class="wime-kb-tool wime-kb-icon" data-kb-act="drawer" hidden title="展开候选" aria-label="展开候选"><svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M4 6l4 4 4-4"/></svg></button>
        <button type="button" class="wime-kb-tool wime-kb-icon" data-kb-act="hints" title="切换双拼键标" aria-label="切换双拼键标"><svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="2" y="2.2" width="12" height="11.6" rx="2.2"/><path d="M5.6 9.2L8 4.6l2.4 4.6M6.4 7.8h3.2M5 11.4h6"/></svg></button>
        <button type="button" class="wime-kb-tool wime-kb-icon" data-kb-act="settings" hidden title="双拼设置与热词" aria-label="双拼设置与热词"><svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M6.8 1.8h2.4l.5 1.6 1.2.7 1.6-.4 1.2 2.1-1.2 1.2v1.6l1.2 1.2-1.2 2.1-1.6-.4-1.2.7-.5 1.6H6.8l-.5-1.6-1.2-.7-1.6.4-1.2-2.1 1.2-1.2V7.2L2.3 6l1.2-2.1 1.6.4 1.2-.7z"/><circle cx="8" cy="8" r="2"/></svg></button>
        <button type="button" class="wime-kb-tool wime-kb-icon" data-kb-act="native" title="切回系统键盘" aria-label="切回系统键盘"><svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><circle cx="8" cy="8" r="5.8"/><path d="M2.4 8h11.2M8 2.2c1.7 1.6 2.6 3.6 2.6 5.8S9.7 12.2 8 13.8C6.3 12.2 5.4 10.2 5.4 8S6.3 3.8 8 2.2z"/></svg></button>
        <button type="button" class="wime-kb-tool wime-kb-icon" data-kb-act="hide" title="收起键盘" aria-label="收起键盘"><svg viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="2" y="2.2" width="12" height="7.4" rx="1.6"/><path d="M4.6 4.8h.8M7.6 4.8h.8M10.6 4.8h.8M5.4 7.2h5.2M5.6 11.8L8 14l2.4-2.2"/></svg></button>
      `;
      bar.append(strip, barRight);

      const pre = document.createElement('div');
      pre.className = 'wime-kb-preedit';
      pre.dataset.empty = 'true';
      pre.innerHTML = `<span class="wime-kb-preedit-text"></span><span class="wime-kb-preedit-meta"></span>`;

      const body = document.createElement('div');
      body.className = 'wime-kb-body';

      const drawer = document.createElement('div');
      drawer.className = 'wime-kb-drawer';
      drawer.hidden = true;

      const grid = document.createElement('div');
      grid.className = 'wime-kb-grid';

      const letterArea = document.createElement('div');
      letterArea.style.display = 'flex';
      letterArea.style.flexDirection = 'column';
      letterArea.style.gap = '6px';

      KEYCAP_ROWS.forEach((rowItems, rowIdx) => {
        const rowEl = document.createElement('div');
        rowEl.className = 'wime-kb-row';
        rowEl.dataset.row = String(rowIdx);

        if (rowIdx === 2) {
          const shiftBtn = document.createElement('button');
          shiftBtn.type = 'button';
          shiftBtn.className = 'wime-key wime-key-fn wime-key-wide';
          shiftBtn.dataset.fn = 'shift';
          shiftBtn.textContent = '中/英';
          rowEl.appendChild(shiftBtn);
        }

        for (const item of rowItems) {
          const keyEl = document.createElement('button');
          keyEl.type = 'button';
          keyEl.className = 'wime-key';
          keyEl.dataset.key = item.k;
          keyEl.innerHTML = `
            <span class="wime-key-main">${item.k}</span>
            <span class="wime-key-hint" data-init="${item.init ? 'true' : 'false'}">${item.hint}</span>
          `;
          rowEl.appendChild(keyEl);
        }

        if (rowIdx === 2) {
          const bsBtn = document.createElement('button');
          bsBtn.type = 'button';
          bsBtn.className = 'wime-key wime-key-fn wime-key-wide';
          bsBtn.dataset.fn = 'backspace';
          bsBtn.setAttribute('aria-label', '退格');
          bsBtn.textContent = '⌫';
          rowEl.appendChild(bsBtn);
        }

        letterArea.appendChild(rowEl);
      });

      const bottomRow = document.createElement('div');
      bottomRow.className = 'wime-kb-row';
      bottomRow.dataset.row = '3';
      bottomRow.innerHTML = `
        <button type="button" class="wime-key wime-key-fn wime-key-wide" data-fn="sym">123</button>
        <button type="button" class="wime-key wime-key-fn" data-fn="comma">，</button>
        <button type="button" class="wime-key wime-key-space" data-fn="space">拼音加加 · 滑动移光标</button>
        <button type="button" class="wime-key wime-key-fn" data-fn="period">。</button>
        <button type="button" class="wime-key wime-key-enter" data-fn="enter">换行</button>
      `;

      grid.append(letterArea, bottomRow);

      const symPanel = document.createElement('div');
      symPanel.className = 'wime-sym-panel';
      symPanel.hidden = true;
      symPanel.innerHTML = `
        <div class="wime-sym-tabs">
          <button type="button" class="wime-kb-tool" data-sym-tab="cn" data-active="true">中文/数字</button>
          <button type="button" class="wime-kb-tool" data-sym-tab="code">代码/半角</button>
          <button type="button" class="wime-kb-tool" style="margin-left:auto" data-fn="sym-back">返回键盘</button>
        </div>
        <div class="wime-sym-grid"></div>
      `;

      body.append(grid, symPanel, drawer);
      kb.append(pre, bar, body);
      document.body.appendChild(kb);

      this.kbEl = kb;
      this.kbStripEl = strip;
      this.kbDrawerBtn = barRight.querySelector('[data-kb-act="drawer"]');
      this.kbHintsBtn = barRight.querySelector('[data-kb-act="hints"]');
      this.kbSettingsBtn = barRight.querySelector('[data-kb-act="settings"]');
      this.kbNativeBtn = barRight.querySelector('[data-kb-act="native"]');
      this.kbPreeditEl = pre;
      this.kbPreeditText = pre.querySelector('.wime-kb-preedit-text');
      this.kbPreeditMeta = pre.querySelector('.wime-kb-preedit-meta');
      this.kbGridEl = grid;
      this.kbLetterAreaEl = letterArea;
      this.kbDrawerEl = drawer;
      this.kbSymPanelEl = symPanel;
      this.kbSymGridEl = symPanel.querySelector('.wime-sym-grid');
      this.kbShiftBtn = kb.querySelector('[data-fn="shift"]');
      this.kbSpaceBtn = kb.querySelector('[data-fn="space"]');
      this.kbCommaBtn = kb.querySelector('[data-fn="comma"]');
      this.kbPeriodBtn = kb.querySelector('[data-fn="period"]');

      this.bindVirtualKeyboardEvents();
      this.renderSymbolGrid();
      if (typeof ResizeObserver === 'function') {
        this.kbResizeObserver = new ResizeObserver(() => {
          if (this.kbVisible) this.notifyKeyboardHeight();
        });
        this.kbResizeObserver.observe(kb);
      }
    }

    bindVirtualKeyboardEvents() {
      this.kbDrawerBtn.addEventListener('pointerdown', e => {
        e.preventDefault();
        this.drawerOpen = !this.drawerOpen;
        this.renderVirtualKeyboard();
      });

      this.kbHintsBtn.addEventListener('pointerdown', e => {
        e.preventDefault();
        const order = ['show', 'subtle', 'hide'];
        const next = order[(order.indexOf(this.opts.keycapHints) + 1) % order.length];
        this.setKeycapHints(next);
      });

      this.kbSettingsBtn.addEventListener('pointerdown', e => {
        e.preventDefault();
        this.opts.onOpenSettings?.(this.kbSettingsBtn);
      });

      this.kbNativeBtn.addEventListener('pointerdown', e => {
        e.preventDefault();
        this.escapeToNativeKeyboard();
      });

      this.kbEl.querySelector('[data-kb-act="hide"]').addEventListener('pointerdown', e => {
        e.preventDefault();
        this.clearComposing();
        this.hideVirtualKeyboard();
        const prev = this.activeEl;
        this.activeEl = null;
        if (prev) {
          this.restoreInputMode(prev);
          prev.blur();
        }
        this.render();
      });

      this.kbSymPanelEl.querySelectorAll('[data-sym-tab]').forEach(btn => {
        btn.addEventListener('pointerdown', e => {
          e.preventDefault();
          this.symTab = btn.dataset.symTab;
          this.kbSymPanelEl.querySelectorAll('[data-sym-tab]').forEach(b => {
            b.dataset.active = String(b.dataset.symTab === this.symTab);
          });
          this.renderSymbolGrid();
        });
      });
      this.kbSymPanelEl.querySelector('[data-fn="sym-back"]').addEventListener('pointerdown', e => {
        e.preventDefault();
        this.symMode = false;
        this.renderVirtualKeyboard();
      });

      const commitActivePointer = (pid, finalClientX, finalClientY) => {
        const info = this.activePointers.get(pid);
        if (!info) return;
        this.activePointers.delete(pid);
        if (info.el) info.el.dataset.pressed = 'false';
        if (this.activePointers.size === 0) hideTopLayer(this.keyPopEl);

        const key = info.key;
        if (!key) return;
        this.ensureActiveInputFocus();
        const touch = this.computeNormalizedTouch(finalClientX, finalClientY, info.el);
        if (!this.cnMode) {
          const out = this.kbShifted ? key.toUpperCase() : key;
          insertTextIntoElement(this.activeEl, out);
          if (this.kbShifted) {
            this.kbShifted = false;
            this.renderVirtualKeyboard();
          }
          return;
        }
        const outKey = this.kbShifted ? key.toUpperCase() : key;
        if (this.kbShifted) {
          this.kbShifted = false;
          this.renderVirtualKeyboard();
        }
        this.pushKey(outKey, touch);
      };

      this.kbLetterAreaEl.addEventListener('pointerdown', e => {
        const keyEl = e.target.closest('.wime-key[data-key]');
        if (!keyEl) return;
        e.preventDefault();
        if (this.opts.haptics) navigator.vibrate?.(6);

        for (const [oldPid, oldInfo] of Array.from(this.activePointers.entries())) {
          commitActivePointer(oldPid, oldInfo.x, oldInfo.y);
        }

        keyEl.dataset.pressed = 'true';
        try { keyEl.setPointerCapture(e.pointerId); } catch {}
        const info = { key: keyEl.dataset.key, el: keyEl, x: e.clientX, y: e.clientY };
        this.activePointers.set(e.pointerId, info);
        this.showKeyPop(keyEl);
      });

      this.kbLetterAreaEl.addEventListener('pointermove', e => {
        const info = this.activePointers.get(e.pointerId);
        if (!info) return;
        info.x = e.clientX;
        info.y = e.clientY;
        const under = document.elementFromPoint(e.clientX, e.clientY)?.closest?.('.wime-key[data-key]');
        if (under && under !== info.el) {
          if (info.el) info.el.dataset.pressed = 'false';
          under.dataset.pressed = 'true';
          info.el = under;
          info.key = under.dataset.key;
          this.showKeyPop(under);
        }
      });

      const onLetterUp = e => {
        if (!this.activePointers.has(e.pointerId)) return;
        e.preventDefault();
        commitActivePointer(e.pointerId, e.clientX, e.clientY);
      };
      this.kbLetterAreaEl.addEventListener('pointerup', onLetterUp);
      this.kbLetterAreaEl.addEventListener('pointercancel', e => {
        const info = this.activePointers.get(e.pointerId);
        if (!info) return;
        if (info.el) info.el.dataset.pressed = 'false';
        this.activePointers.delete(e.pointerId);
        if (this.activePointers.size === 0) hideTopLayer(this.keyPopEl);
      });

      this.kbShiftBtn.addEventListener('pointerdown', e => {
        e.preventDefault();
        if (this.opts.haptics) navigator.vibrate?.(6);
        if (this.rawKeys) this.commitRaw();
        this.cnMode = !this.cnMode;
        this.kbShifted = false;
        this.render();
      });

      const bsBtn = this.kbEl.querySelector('[data-fn="backspace"]');
      const doBackspace = () => {
        this.ensureActiveInputFocus();
        if (this.rawKeys) {
          this.popKey();
        } else {
          deleteBackwardInElement(this.activeEl);
        }
      };
      const stopBsRepeat = () => {
        clearTimeout(this.bsRepeatTimer);
        clearInterval(this.bsRepeatTimer);
        this.bsRepeatTimer = null;
        bsBtn.dataset.pressed = 'false';
      };
      bsBtn.addEventListener('pointerdown', e => {
        e.preventDefault();
        if (this.opts.haptics) navigator.vibrate?.(6);
        bsBtn.dataset.pressed = 'true';
        doBackspace();
        this.bsRepeatTimer = setTimeout(() => {
          this.bsRepeatTimer = setInterval(doBackspace, 65);
        }, 360);
      });
      bsBtn.addEventListener('pointerup', stopBsRepeat);
      bsBtn.addEventListener('pointercancel', stopBsRepeat);
      bsBtn.addEventListener('pointerleave', stopBsRepeat);

      this.kbEl.querySelector('[data-fn="sym"]').addEventListener('pointerdown', e => {
        e.preventDefault();
        this.symMode = !this.symMode;
        this.drawerOpen = false;
        this.renderVirtualKeyboard();
      });

      this.kbCommaBtn.addEventListener('pointerdown', e => {
        e.preventDefault();
        this.ensureActiveInputFocus();
        const ch = this.cnMode ? '，' : ',';
        if (this.rawKeys) {
          this.commitCandidateAt(0, ch);
        } else {
          insertTextIntoElement(this.activeEl, ch);
        }
      });

      this.kbPeriodBtn.addEventListener('pointerdown', e => {
        e.preventDefault();
        this.ensureActiveInputFocus();
        const ch = this.cnMode ? this.mapChinesePunctuation('.') : '.';
        if (this.rawKeys) {
          this.commitCandidateAt(0, ch);
        } else {
          insertTextIntoElement(this.activeEl, ch);
        }
      });

      const SPACE_VOICE_HOLD_MS = 320;
      const SPACE_VOICE_CANCEL_PX = 48;
      this.kbSpaceBtn.addEventListener('pointerdown', e => {
        e.preventDefault();
        this.ensureActiveInputFocus();
        this.abortSpaceVoiceHold(true);
        this.kbSpaceBtn.dataset.pressed = 'true';
        try { this.kbSpaceBtn.setPointerCapture(e.pointerId); } catch {}
        const drag = {
          pid: e.pointerId,
          startX: e.clientX,
          startY: e.clientY,
          lastStepX: e.clientX,
          moved: false,
          voiceActive: false,
          voiceCancel: false,
          voiceTimer: null,
        };
        this.spaceDrag = drag;
        const vh = this.opts.voiceHold;
        if (!this.rawKeys && vh && this.activeEl && (!vh.canStart || vh.canStart(this.activeEl))) {
          drag.voiceTimer = setTimeout(() => {
            drag.voiceTimer = null;
            if (this.spaceDrag !== drag || drag.moved || this.rawKeys) return;
            const started = vh.start?.(this.activeEl, this.kbSpaceBtn);
            if (!started) return;
            drag.voiceActive = true;
            this.kbSpaceBtn.dataset.voiceState = 'recording';
            this.kbSpaceBtn.textContent = '松开发送语音 · 上滑取消';
            if (this.opts.haptics) navigator.vibrate?.(12);
          }, SPACE_VOICE_HOLD_MS);
        }
      });
      this.kbSpaceBtn.addEventListener('pointermove', e => {
        const drag = this.spaceDrag;
        if (!drag || drag.pid !== e.pointerId) return;
        if (drag.voiceActive) {
          const nextCancel = (drag.startY - e.clientY) >= SPACE_VOICE_CANCEL_PX;
          if (nextCancel !== drag.voiceCancel) {
            drag.voiceCancel = nextCancel;
            this.kbSpaceBtn.dataset.voiceState = nextCancel ? 'cancel' : 'recording';
            this.kbSpaceBtn.textContent = nextCancel ? '松开取消语音' : '松开发送语音 · 上滑取消';
            this.opts.voiceHold?.setCancel?.(nextCancel);
          }
          return;
        }
        if (drag.voiceTimer && (Math.abs(e.clientX - drag.startX) >= 12 || Math.abs(e.clientY - drag.startY) >= 14)) {
          clearTimeout(drag.voiceTimer);
          drag.voiceTimer = null;
        }
        if (this.rawKeys) return;
        const dx = e.clientX - drag.lastStepX;
        const stepPx = 14;
        if (Math.abs(dx) >= stepPx) {
          const steps = Math.trunc(dx / stepPx);
          drag.lastStepX += steps * stepPx;
          drag.moved = true;
          moveCursorInElement(this.activeEl, steps);
          if (this.opts.haptics) navigator.vibrate?.(4);
        }
      });
      const finishSpace = (e, cancelledEvent = false) => {
        const drag = this.spaceDrag;
        if (!drag || (e && drag.pid !== e.pointerId)) return;
        clearTimeout(drag.voiceTimer);
        drag.voiceTimer = null;
        const wasMoved = drag.moved;
        const wasVoice = drag.voiceActive;
        const voiceCancel = drag.voiceCancel || cancelledEvent;
        this.spaceDrag = null;
        this.kbSpaceBtn.dataset.pressed = 'false';
        delete this.kbSpaceBtn.dataset.voiceState;
        if (wasVoice) {
          this.opts.voiceHold?.end?.(Boolean(voiceCancel));
          this.renderVirtualKeyboard();
          return;
        }
        if (cancelledEvent || wasMoved) return;
        if (this.rawKeys) {
          this.commitCandidateAt(0);
        } else {
          insertTextIntoElement(this.activeEl, ' ');
        }
      };
      this.kbSpaceBtn.addEventListener('pointerup', e => finishSpace(e, false));
      this.kbSpaceBtn.addEventListener('pointercancel', e => finishSpace(e, true));

      this.kbEl.querySelector('[data-fn="enter"]').addEventListener('pointerdown', e => {
        e.preventDefault();
        this.ensureActiveInputFocus();
        if (this.opts.haptics) navigator.vibrate?.(8);
        if (this.rawKeys) {
          this.commitRaw();
          return;
        }
        if (this.activeEl?.tagName === 'TEXTAREA') {
          insertTextIntoElement(this.activeEl, '\n');
        } else if (this.activeEl) {
          this.activeEl.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }));
        }
      });
    }

    computeNormalizedTouch(clientX, clientY, keyEl = null) {
      const key = keyEl?.dataset?.key;
      const center = key ? KEY_CENTERS[key] : null;
      if (keyEl && center) {
        const kr = keyEl.getBoundingClientRect();
        if (kr.width > 0 && kr.height > 0) {
          const dx = Math.max(-0.55, Math.min(0.55, (clientX - kr.left) / kr.width - 0.5));
          const dy = Math.max(-0.55, Math.min(0.55, (clientY - kr.top) / kr.height - 0.5));
          const x = Math.max(0, Math.min(10, center.x + dx));
          const y = Math.max(0, Math.min(3, center.y + dy));
          return { x: Number(x.toFixed(3)), y: Number(y.toFixed(3)) };
        }
      }
      const rect = this.kbLetterAreaEl.getBoundingClientRect();
      if (!rect.width || !rect.height) return null;
      const x = Math.max(0, Math.min(10, ((clientX - rect.left) / rect.width) * 10.0));
      const y = Math.max(0, Math.min(3, ((clientY - rect.top) / rect.height) * 3.0));
      return { x: Number(x.toFixed(3)), y: Number(y.toFixed(3)) };
    }

    showKeyPop(keyEl) {
      const rect = keyEl.getBoundingClientRect();
      const k = keyEl.dataset.key;
      const hint = KEY_HINT_MAP[k];
      this.keyPopMain.textContent = this.kbShifted ? k.toUpperCase() : k;
      this.keyPopHint.textContent = this.cnMode && hint ? hint.hint : '';
      showTopLayer(this.keyPopEl);
      const zoom = this.keyPopEl.currentCSSZoom || 1;
      this.keyPopEl.style.left = `${(rect.left + rect.width / 2) / zoom}px`;
      this.keyPopEl.style.top = `${(rect.top - 6) / zoom}px`;
    }

    renderSymbolGrid() {
      const list = SYM_SETS[this.symTab] || SYM_SETS.cn;
      this.kbSymGridEl.innerHTML = '';
      for (const sym of list) {
        const b = document.createElement('button');
        b.type = 'button';
        b.className = 'wime-sym-key';
        b.textContent = sym;
        b.addEventListener('pointerdown', e => {
          e.preventDefault();
          this.ensureActiveInputFocus();
          if (this.opts.haptics) navigator.vibrate?.(5);
          insertTextIntoElement(this.activeEl, sym);
        });
        this.kbSymGridEl.appendChild(b);
      }
    }

    /* ---------- Rendering ---------- */

    render() {
      this.renderPill();
      if (this.kbVisible) {
        hideTopLayer(this.floatEl);
        this.renderVirtualKeyboard();
      } else {
        this.renderFloat();
      }
    }

    renderPill() {
      if (!this.activeEl || this.kbVisible || (!this.enabled && !this.opts.showPillWhenDisabled)) {
        hideTopLayer(this.pillEl);
        return;
      }
      showTopLayer(this.pillEl);
      this.pillModeBtn.textContent = !this.enabled
        ? '拼加·关'
        : (this.cnMode ? '拼加·中' : '拼加·英');
      this.pillModeBtn.dataset.on = String(this.enabled && this.cnMode);
      this.pillKbBtn.textContent = this.nativeKeyboardEscape ? '回双拼键盘' : '软键盘';
      this.pillKbBtn.dataset.on = String(this.nativeKeyboardEscape);

      if (this.systemImeActive) {
        this.pillNoteEl.textContent = '系统输入法中·切英文启用双拼';
      } else if (this.opts.useNeural && this.neuralModel) {
        this.pillNoteEl.textContent = this.wsConnected ? 'BaseLM' : 'BaseLM·HTTP';
      } else {
        this.pillNoteEl.textContent = '-/= 翻页';
      }
    }

    renderHeaderMetaOnly() {
      this.floatStageEl.dataset.stage = this.stage;
      if (this.stage === 'pending') {
        this.floatStageEl.textContent = '…';
        return;
      }
      const ms = this.tier2Ms != null ? `${(this.tier1Ms + this.tier2Ms).toFixed(0)}ms` : `${this.tier1Ms.toFixed(0)}ms`;
      this.floatStageEl.textContent = this.stage === 'refined' ? `BaseLM ${ms}` : `快速 ${ms}`;
    }

    renderFloat() {
      if (!this.activeEl || !this.rawKeys || this.kbVisible || !this.enabled) {
        hideTopLayer(this.floatEl);
        return;
      }

      this.floatPyEl.textContent = this.preeditPinyin || this.rawKeys;
      this.floatRawEl.textContent = this.rawKeys;
      this.renderHeaderMetaOnly();

      const pageSize = this.opts.pageSize;
      const totalPages = Math.max(1, Math.ceil(this.candidates.length / pageSize));
      this.page = Math.min(this.page, totalPages - 1);
      this.floatPageEl.textContent = `${this.page + 1}/${totalPages}`;
      this.floatPrevBtn.disabled = this.page <= 0;
      this.floatNextBtn.disabled = this.page >= totalPages - 1;

      const start = this.page * pageSize;
      const slice = this.candidates.slice(start, start + pageSize);
      this.floatCandsEl.innerHTML = '';

      slice.forEach((cand, i) => {
        const globalIdx = start + i;
        const btn = document.createElement('button');
        btn.type = 'button';
        btn.className = 'wime-cand';
        btn.dataset.active = String(i === this.activeIdx);
        btn.setAttribute('role', 'option');
        btn.setAttribute('aria-selected', String(i === this.activeIdx));

        const idxSpan = document.createElement('span');
        idxSpan.className = 'wime-cand-idx';
        idxSpan.textContent = String(i + 1);
        const textSpan = document.createElement('span');
        textSpan.textContent = cand.text;
        btn.append(idxSpan, textSpan);

        if (cand.annotation) {
          const tag = document.createElement('span');
          tag.className = 'wime-cand-tag';
          tag.dataset.kind = cand.source === 'hotword' ? 'hotword' : 'other';
          tag.textContent = cand.annotation;
          btn.appendChild(tag);
        }

        btn.addEventListener('click', () => this.commitCandidateAt(globalIdx));
        this.floatCandsEl.appendChild(btn);
      });

      showTopLayer(this.floatEl);
      this.positionFloat();
    }

    positionFloat() {
      if (!this.activeEl || this.floatEl.hidden) return;
      const caret = measureCaretRect(this.activeEl);
      const box = this.floatEl.getBoundingClientRect();
      const zoom = this.floatEl.currentCSSZoom || 1;
      const vw = window.visualViewport?.width || window.innerWidth;
      const vh = window.visualViewport?.height || window.innerHeight;
      const margin = 8;

      let left = caret.left;
      if (left + box.width > vw - margin) {
        left = Math.max(margin, vw - box.width - margin);
      }
      let top = caret.bottom + 6;
      if (top + box.height > vh - margin) {
        top = Math.max(margin, caret.top - box.height - 6);
      }
      this.floatEl.style.left = `${Math.round(left / zoom)}px`;
      this.floatEl.style.top = `${Math.round(top / zoom)}px`;
    }

    renderVirtualKeyboard() {
      if (!this.kbVisible) return;

      this.kbShiftBtn.textContent = this.cnMode ? '中/英' : '英/中';
      this.kbShiftBtn.dataset.active = String(!this.cnMode);
      this.kbCommaBtn.textContent = this.cnMode ? '，' : ',';
      this.kbPeriodBtn.textContent = this.cnMode ? '。' : '.';
      if (!this.spaceDrag?.voiceActive) {
        const hasVoice = Boolean(
          this.opts.voiceHold
          && this.activeEl
          && (!this.opts.voiceHold.canStart || this.opts.voiceHold.canStart(this.activeEl))
        );
        this.kbSpaceBtn.textContent = this.rawKeys
          ? '首选上屏'
          : (hasVoice
            ? (this.cnMode ? '拼音加加 · 滑移 / 长按语音' : 'Space · 滑移 / 长按语音')
            : (this.cnMode ? '拼音加加 · 滑动移光标' : 'Space · 滑动移光标'));
      }

      this.kbGridEl.hidden = this.symMode;
      this.kbSymPanelEl.hidden = !this.symMode;

      this.kbStripEl.innerHTML = '';
      this.kbHintsBtn.hidden = Boolean(this.rawKeys);
      this.kbHintsBtn.dataset.active = String(this.opts.keycapHints !== 'hide');
      this.kbSettingsBtn.hidden = Boolean(this.rawKeys) || typeof this.opts.onOpenSettings !== 'function';
      this.kbNativeBtn.hidden = Boolean(this.rawKeys);
      if (this.rawKeys) {
        this.kbPreeditEl.dataset.empty = 'false';
        this.kbPreeditText.textContent = `${this.preeditPinyin || this.rawKeys}  [${this.rawKeys}]`;
        const ms = this.tier2Ms != null ? `${(this.tier1Ms + this.tier2Ms).toFixed(0)}ms` : `${this.tier1Ms.toFixed(0)}ms`;
        this.kbPreeditMeta.textContent = this.stage === 'pending'
          ? '解码中…'
          : (this.stage === 'refined' ? `BaseLM · ${ms}` : `快速 · ${ms}`);
        this.kbDrawerBtn.hidden = this.candidates.length <= 4;
        this.kbDrawerBtn.dataset.active = String(this.drawerOpen);

        this.candidates.slice(0, 14).forEach((cand, idx) => {
          const b = document.createElement('button');
          b.type = 'button';
          b.className = 'wime-kb-cand';
          b.dataset.first = String(idx === 0);
          b.textContent = cand.text;
          b.addEventListener('pointerdown', e => {
            e.preventDefault();
            if (this.opts.haptics) navigator.vibrate?.(6);
            this.commitCandidateAt(idx);
          });
          this.kbStripEl.appendChild(b);
        });
      } else {
        this.kbPreeditEl.dataset.empty = 'true';
        this.kbPreeditText.textContent = this.cnMode
          ? (this.opts.useNeural ? '拼音加加 · BaseLM' : '拼音加加 · 快速')
          : '英文直输';
        this.kbPreeditMeta.textContent = this.cnMode ? '中' : 'EN';
        this.kbDrawerBtn.hidden = true;
        this.drawerOpen = false;
      }

      this.kbDrawerEl.hidden = !this.drawerOpen;
      if (this.drawerOpen) {
        this.kbDrawerEl.innerHTML = '';
        this.candidates.forEach((cand, idx) => {
          const b = document.createElement('button');
          b.type = 'button';
          b.className = 'wime-drawer-cand';
          b.textContent = cand.text;
          b.addEventListener('pointerdown', e => {
            e.preventDefault();
            if (this.opts.haptics) navigator.vibrate?.(6);
            this.commitCandidateAt(idx);
          });
          this.kbDrawerEl.appendChild(b);
        });
      }

      this.notifyKeyboardHeight();
    }

    destroy() {
      this.ac.abort();
      this.kbResizeObserver?.disconnect();
      clearTimeout(this.wsReconnectTimer);
      this.httpAbort?.abort();
      this.ws?.close();
      if (this.activeEl) this.restoreInputMode(this.activeEl);
      hideTopLayer(this.floatEl);
      hideTopLayer(this.pillEl);
      hideTopLayer(this.keyPopEl);
      hideTopLayer(this.kbEl);
      this.floatEl.remove();
      this.pillEl.remove();
      this.keyPopEl.remove();
      this.kbEl.remove();
      document.documentElement.classList.remove('wime-kb-open');
      document.documentElement.style.setProperty('--ime-keyboard-height', '0px');
    }
  }

  return Object.freeze({
    init(options) {
      if (instance) instance.destroy();
      instance = new ImeController(options);
      return instance;
    },
    getInstance() {
      return instance;
    },
    KEYCAP_ROWS,
  });
})();
