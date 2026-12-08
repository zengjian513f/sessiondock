'use strict';

/**
 * SessionDock <-> WebIme integration adapter.
 * - Capability-gated by `SessionDockCapabilities.config.web_ime === true` (and non-read-only).
 * - Mounts a compact "拼" IME activation button (plus desktop settings split chevron)
 *   beside the voice microphone control across CLI, SDK, continue-session, and bug-report composers.
 * - Uses `SessionDockCapabilities.stored` under the active `sessiondock.*` / `sessiondock.hub.*` namespace.
 * - Syncs active session title, project identifiers, recent clean user/assistant turns,
 *   and custom hotwords to `PUT /api/ime/context` with `domain: "dev"`.
 * - Never intercepts terminal helper inputs inside `#termpane` or `.xterm-helper-textarea`.
 */
(() => {
  if (typeof globalThis.WebIme !== 'object' || !globalThis.WebIme) return;
  if (typeof SessionDockCapabilities === 'object' && SessionDockCapabilities) {
    if (SessionDockCapabilities.config?.read_only === true) return;
    if (SessionDockCapabilities.config?.web_ime !== true) return;
  } else {
    return;
  }

  const PREFS_KEY = 'webIme.v1';
  const PREFS_VERSION = 2;
  const LONG_PRESS_MS = 360;
  const BASE = new URL('.', location.href).pathname.replace(/\/+$/, '');
  const API_BASE = `${BASE}/api/ime`;
  const KEYBOARD_SVG = `<svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="2.25" y="5" width="19.5" height="14" rx="2.5"/><rect x="5.95" y="8.2" width="1.9" height="1.9" rx="0.55" fill="currentColor" stroke="none"/><rect x="9.35" y="8.2" width="1.9" height="1.9" rx="0.55" fill="currentColor" stroke="none"/><rect x="12.75" y="8.2" width="1.9" height="1.9" rx="0.55" fill="currentColor" stroke="none"/><rect x="16.15" y="8.2" width="1.9" height="1.9" rx="0.55" fill="currentColor" stroke="none"/><rect x="5.95" y="11.3" width="1.9" height="1.9" rx="0.55" fill="currentColor" stroke="none"/><rect x="9.35" y="11.3" width="1.9" height="1.9" rx="0.55" fill="currentColor" stroke="none"/><rect x="12.75" y="11.3" width="1.9" height="1.9" rx="0.55" fill="currentColor" stroke="none"/><rect x="16.15" y="11.3" width="1.9" height="1.9" rx="0.55" fill="currentColor" stroke="none"/><rect x="7.2" y="14.4" width="9.6" height="1.8" rx="0.9" fill="currentColor" stroke="none"/></svg>`;

  function storagePrefix() {
    if (typeof ConversationUI === 'object' && typeof ConversationUI?.voiceStoragePrefix === 'function') {
      return ConversationUI.voiceStoragePrefix();
    }
    if (typeof STORAGE_PREFIX === 'string' && STORAGE_PREFIX) return STORAGE_PREFIX;
    return SessionDockCapabilities.namespace || 'sessiondock.';
  }

  function loadPrefs() {
    try {
      const raw = JSON.parse(SessionDockCapabilities.stored(PREFS_KEY, storagePrefix()) || '{}');
      const migrated = Number(raw.prefsVersion || 1) >= PREFS_VERSION;
      return {
        prefsVersion: PREFS_VERSION,
        enabled: Boolean(raw.enabled),
        useNeural: raw.useNeural !== false,
        vkbMode: ['auto', 'always', 'never'].includes(raw.vkbMode) ? raw.vkbMode : 'auto',
        keycapHints: migrated && ['show', 'subtle', 'hide'].includes(raw.keycapHints) ? raw.keycapHints : 'hide',
        customHotwords: typeof raw.customHotwords === 'string' ? raw.customHotwords : '',
      };
    } catch {
      return {
        prefsVersion: PREFS_VERSION,
        enabled: false,
        useNeural: true,
        vkbMode: 'auto',
        keycapHints: 'hide',
        customHotwords: '',
      };
    }
  }

  function savePrefs(p) {
    try {
      localStorage.setItem(storagePrefix() + PREFS_KEY, JSON.stringify(p));
    } catch {}
  }

  function parseCustomHotwords(text) {
    const out = [];
    for (const rawLine of String(text || '').split('\n')) {
      const line = rawLine.trim();
      if (!line || line.startsWith('#')) continue;
      const parts = line.split(/\s+/);
      const word = parts[0];
      const weight = parts[1] && !Number.isNaN(Number(parts[1])) ? Number(parts[1]) : 7.0;
      const pinyin = parts.length > 2 ? parts.slice(2).join(' ') : null;
      out.push({ text: word, weight, pinyin });
    }
    return out;
  }

  function detectSessionUid() {
    if (typeof SdkView === 'object' && SdkView?.uid && SdkView?.box?.isConnected) {
      return String(SdkView.uid);
    }
    if (typeof composerUid === 'string' && composerUid) return composerUid;
    if (typeof S === 'object' && S?.sel) return String(S.sel);
    const sel = document.querySelector('#side .item.sel[data-uid]');
    if (sel?.dataset?.uid) return sel.dataset.uid;
    return '';
  }

  function extractDevHotwords(title, messages) {
    const terms = new Map();
    const addTerm = (raw, weight) => {
      const token = String(raw || '').trim();
      if (!token || token.length < 2 || token.length > 32) return;
      if (/^[0-9._-]+$/.test(token)) return;
      const prev = terms.get(token) || 0;
      if (weight > prev) terms.set(token, weight);
    };

    const corpus = [title, ...messages.map(m => m.text)].join('\n');
    // Extract technical ASCII identifiers (CamelCase, snake_case, kebab-case, crate/file names)
    const asciiRe = /\b(?:[A-Z][a-zA-Z0-9]{2,}|[a-z][a-z0-9]*(?:[-_][a-z0-9]+)+|[A-Z]{2,}[0-9]*)\b/g;
    for (const match of corpus.matchAll(asciiRe)) {
      const tok = match[0];
      if (/^(?:the|and|for|with|from|this|that|http|https|true|false|null|none|undefined)$/i.test(tok)) continue;
      addTerm(tok, 5.2);
      if (terms.size >= 40) break;
    }

    // Include project directory basename if visible in header/detail
    const cwdEl = document.querySelector('.dtitle .cwd, .dsub, #a-cwd');
    if (cwdEl?.textContent) {
      const segs = cwdEl.textContent.trim().split(/[\\/]/).filter(Boolean);
      const base = segs[segs.length - 1];
      if (base) addTerm(base, 6.0);
    }

    return [...terms.entries()].slice(0, 32).map(([text, weight]) => ({ text, weight, pinyin: null }));
  }

  const prefs = loadPrefs();
  let activeSessionUid = detectSessionUid();
  let lastSyncKey = '';
  let syncTimer = null;
  let lastSyncSummary = { scope: 'sessiondock:global', hotword_count: 0, sample_hotwords: [], message_count: 0 };
  let popoverOpen = false;
  let popoverAnchor = null;
  const mountedControls = new Set();

  const ime = globalThis.WebIme.init({
    endpoint: BASE,
    apiPrefix: '/api/ime',
    wsPath: '/api/ime/ws',
    appId: 'sessiondock',
    commitDiagnostics: true,
    initialEnabled: prefs.enabled,
    pageSize: 5,
    useNeural: prefs.useNeural,
    keycapHints: prefs.keycapHints,
    forceVirtualKeyboard: prefs.vkbMode,
    selector: 'textarea:not([data-ime-ignore]):not(.xterm-helper-textarea):not(#termpane textarea), input[type="text"]:not([data-ime-ignore]):not(#termpane input), input[type="search"]:not([data-ime-ignore]):not(#termpane input)',
    getContext: () => {
      const uid = detectSessionUid();
      if (uid && uid !== activeSessionUid) {
        activeSessionUid = uid;
        lastSyncSummary = { ...lastSyncSummary, message_count: 0 };
        scheduleSync(60);
      } else if (prefs.enabled && lastSyncSummary.message_count === 0) {
        scheduleSync(120);
      }
      return {
        scope: activeSessionUid ? `sessiondock:session:${activeSessionUid}` : 'sessiondock:global',
        domain: 'dev',
        managedRemotely: true,
      };
    },
    onKeyboardHeightChange: px => {
      if (px > 0) {
        const active = document.activeElement;
        const scroller = active?.id === 'sdk-input'
          ? (typeof SdkView === 'object' ? SdkView?.box : null)
          : document.getElementById('msgs');
        if (scroller) {
          requestAnimationFrame(() => {
            scroller.scrollTop = scroller.scrollHeight;
          });
        }
      }
      if (popoverOpen) {
        requestAnimationFrame(() => positionPopover());
      }
    },
    onCommit: () => {
      if (popoverOpen) void refreshUserWords();
    },
    onOpenSettings: anchor => {
      if (popoverOpen) closePopover();
      else void openPopover(anchor);
    },
    voiceHold: (() => {
      let activeVoice = null;
      return {
        canStart: el => Boolean(globalThis.VoiceInput?.forInput?.(el)?.canStartExternalHold?.()),
        start: el => {
          const v = globalThis.VoiceInput?.forInput?.(el);
          if (!v || !v.startExternalHold?.()) return false;
          activeVoice = v;
          return true;
        },
        setCancel: flag => {
          activeVoice?.setExternalHoldCancel?.(flag);
        },
        end: cancelled => {
          const v = activeVoice;
          activeVoice = null;
          v?.endExternalHold?.(cancelled);
        },
      };
    })(),
  });

  globalThis.SessionDockIme = Object.freeze({
    ime,
    syncNow: force => syncSessionContext(force !== false),
    getLastSync: () => lastSyncSummary,
    setEnabled: flag => applyEnabled(flag),
    openSettings: anchor => openPopover(anchor),
    closeSettings: () => closePopover(),
    setCustomHotwords: text => {
      prefs.customHotwords = String(text || '');
      savePrefs(prefs);
      if (customHwEl) customHwEl.value = prefs.customHotwords;
      return syncSessionContext(true);
    },
  });

  /* ---------- Dev Context & Hotword Sync ---------- */

  function cleanMessageForIme(raw, maxChars = 1000) {
    let text = String(raw || '').replace(/\r\n?/g, '\n').trim();
    if (!text) return '';

    // 1. Strip fenced code blocks (ASCII identifiers are extracted separately from raw text)
    text = text.replace(/```[\s\S]*?```/g, '\n');
    // 2. Replace Markdown links `[label](url)` -> `label`, drop bare URLs and table dividers
    text = text.replace(/\[([^\]]{1,80})\]\((?:https?:\/\/|file:\/\/|\/)[^)\s]+\)/g, '$1');
    text = text.replace(/\b(?:https?|file):\/\/\S+/g, '');

    const keptLines = [];
    for (const rawLine of text.split('\n')) {
      const line = rawLine.trim();
      if (!line) continue;
      if (/^\|[\s|:-]+\|$/.test(line)) continue;
      const nonWs = line.replace(/\s+/g, '');
      const cjkCount = (nonWs.match(/[\u3400-\u9fff]/g) || []).length;
      if (nonWs.length > 28 && cjkCount * 7 < nonWs.length) continue;
      const cleanedLine = line
        .replace(/[`*#]/g, '')
        .replace(/^\s*[-•>]+\s*/, '')
        .replace(/\|/g, ' ')
        .replace(/\s+/g, ' ')
        .trim();
      if (cleanedLine) keptLines.push(cleanedLine);
    }

    const sentences = [];
    for (const line of keptLines) {
      for (const part of line.split(/(?<=[。！？；])/)) {
        const s = part.trim();
        if (s) sentences.push(s);
      }
    }
    if (!sentences.length) return '';

    const full = sentences.join(' ');
    if (full.length <= maxChars) return full;

    // Structure-aware head (opening summary/conclusion) + tail (closing context) on sentence boundaries
    const headBudget = Math.floor(maxChars * 0.45);
    const headParts = [];
    let used = 0;
    let idx = 0;
    while (idx < sentences.length) {
      const s = sentences[idx];
      if (used + s.length > headBudget && headParts.length > 0) break;
      if (s.length > headBudget && headParts.length === 0) break;
      headParts.push(s);
      used += s.length + 1;
      idx += 1;
    }

    const tailParts = [];
    for (let j = sentences.length - 1; j >= idx; j -= 1) {
      const s = sentences[j];
      if (used + s.length <= maxChars) {
        tailParts.push(s);
        used += s.length + 1;
      } else if (!tailParts.length && !headParts.length) {
        tailParts.push(s.slice(-maxChars));
        break;
      } else {
        break;
      }
    }
    tailParts.reverse();
    return [...headParts, ...tailParts].join(' ');
  }

  function collectImeContext() {
    const sdkActive = typeof SessionContentView === 'object'
      && SessionContentView?.kind === 'sdk'
      && typeof SdkView === 'object'
      && SdkView?.box?.isConnected;
    const box = sdkActive ? SdkView.box : document.querySelector('#msgs');
    const reversedRaw = [];
    if (box && box.isConnected && !box.hidden && !box.classList.contains('hidden')) {
      const rawContainers = sdkActive
        ? [SdkView.live, SdkView.history].filter(c => c && c.isConnected && !c.hidden && !c.classList.contains('hidden'))
        : [box];
      const containers = rawContainers.length ? rawContainers : [box];
      for (const container of containers) {
        for (let node = container.lastElementChild; node && reversedRaw.length < 8; node = node.previousElementSibling) {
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
          const trimmed = String(raw || '').trim();
          if (!trimmed) continue;
          reversedRaw.push({
            role: role === 'user' ? 'user' : 'assistant',
            rawText: trimmed,
          });
        }
        if (reversedRaw.length >= 8) break;
      }
    }
    const recentRaw = reversedRaw.reverse();
    const cleanedMessages = [];
    for (const m of recentRaw) {
      const cleaned = cleanMessageForIme(m.rawText, 1000);
      if (cleaned) {
        cleanedMessages.push({ role: m.role, text: cleaned });
      }
    }
    const continueRef = document.querySelector('#new-session-dialog[open] #continue-session-reference:not([hidden])')?.textContent?.trim() || '';
    const sessionTitle = document.querySelector('#a-session-title')?.textContent?.trim() || '';
    return {
      title: continueRef || sessionTitle,
      rawMessages: recentRaw.map(m => ({ role: m.role, text: m.rawText })),
      messages: cleanedMessages,
    };
  }

  async function syncSessionContext(force = false) {
    if (!prefs.enabled) return null;
    const uid = detectSessionUid();
    activeSessionUid = uid;
    const imeCtx = collectImeContext();
    const title = String(imeCtx?.title || '');
    const recentMessages = Array.isArray(imeCtx?.messages) ? imeCtx.messages : [];
    const autoHotwords = extractDevHotwords(title, imeCtx?.rawMessages || recentMessages);
    const customHotwords = parseCustomHotwords(prefs.customHotwords);

    const mergedMap = new Map();
    for (const hw of autoHotwords) mergedMap.set(hw.text, hw);
    for (const hw of customHotwords) mergedMap.set(hw.text, hw);
    const hotwords = [...mergedMap.values()];

    const scope = uid ? `sessiondock:session:${uid}` : 'sessiondock:global';
    const lastTxt = recentMessages[recentMessages.length - 1]?.text || '';
    const syncKey = `${scope}|${title}|${recentMessages.length}|${lastTxt.slice(0, 40)}|${lastTxt.slice(-40)}|${prefs.customHotwords}`;
    if (!force && syncKey === lastSyncKey) return lastSyncSummary;

    try {
      const res = await fetch(`${API_BASE}/context`, {
        method: 'PUT',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({
          scope,
          domain: 'dev',
          ttl_sec: 7200,
          hotwords,
          recent_messages: recentMessages.map(m => ({ role: m.role, text: m.text })),
        }),
      });
      if (res.ok) {
        lastSyncKey = syncKey;
        const data = await res.json();
        lastSyncSummary = {
          scope: data.scope || scope,
          hotword_count: data.hotword_count ?? hotwords.length,
          sample_hotwords: hotwords.map(h => h.text).slice(0, 24),
          message_count: recentMessages.length,
        };
        if (popoverOpen) renderPopoverSummary();
        return lastSyncSummary;
      }
      lastSyncKey = '';
    } catch {
      lastSyncKey = '';
    }
    return null;
  }

  function scheduleSync(delayMs = 260) {
    if (!prefs.enabled) return;
    clearTimeout(syncTimer);
    syncTimer = setTimeout(() => {
      void syncSessionContext(false);
    }, delayMs);
  }

  /* ---------- Popover Settings & Hotwords ---------- */

  const pop = document.createElement('div');
  pop.id = 'sd-ime-popover';
  pop.setAttribute('popover', 'manual');
  pop.hidden = true;
  pop.setAttribute('role', 'dialog');
  pop.setAttribute('aria-label', '双拼设置');
  pop.innerHTML = `
    <div class="sd-ime-pop-head">
      <h3>双拼</h3>
      <span class="sd-ime-pop-meta" id="sd-ime-status-text">就绪</span>
    </div>
    <div class="sd-ime-pop-row">
      <label><input type="checkbox" id="sd-ime-opt-neural"> <span>上下文语义重排</span></label>
      <span class="sd-ime-pop-meta">零声母 a/e/o · -/= 翻页</span>
    </div>
    <div class="sd-ime-pop-row">
      <span>触屏软键盘</span>
      <select id="sd-ime-opt-vkb">
        <option value="auto">自动（触屏开启）</option>
        <option value="always">始终开启</option>
        <option value="never">仅物理键盘</option>
      </select>
    </div>
    <div class="sd-ime-pop-row">
      <span>双拼键标提示</span>
      <select id="sd-ime-opt-hints">
        <option value="show">显示</option>
        <option value="subtle">淡化</option>
        <option value="hide">隐藏</option>
      </select>
    </div>
    <div class="sd-ime-pop-section">
      <div class="sd-ime-pop-sec-head">
        <span id="sd-ime-ctx-label">当前会话开发热词（0）</span>
        <button type="button" class="btn" id="sd-ime-resync-btn" style="padding:2px 7px;font-size:11px">同步</button>
      </div>
      <div class="sd-ime-hw-tags" id="sd-ime-hw-tags"></div>
    </div>
    <div class="sd-ime-pop-section">
      <div class="sd-ime-pop-sec-head">
        <span>额外热词偏置（每行：词 [权重] [可选拼音]）</span>
      </div>
      <textarea id="sd-ime-custom-hotwords" data-ime-ignore rows="3" spellcheck="false" placeholder="例如：&#10;反代配置 7.5&#10;SessionDock 7.0"></textarea>
      <div class="sd-ime-pop-actions">
        <span class="sd-ime-pop-hint">自动叠加当前会话术语与近期对话</span>
        <button type="button" class="btn" id="sd-ime-save-hw" style="padding:3px 9px;font-size:11.5px">应用热词</button>
      </div>
    </div>
    <div class="sd-ime-pop-section">
      <div class="sd-ime-pop-sec-head">
        <span>个人已学习词条</span>
        <button type="button" class="btn" id="sd-ime-refresh-words" style="padding:2px 7px;font-size:11px">刷新</button>
      </div>
      <div class="sd-ime-hw-tags" id="sd-ime-user-words"></div>
    </div>
  `;
  document.body.appendChild(pop);

  const statusText = pop.querySelector('#sd-ime-status-text');
  const optNeural = pop.querySelector('#sd-ime-opt-neural');
  const optVkb = pop.querySelector('#sd-ime-opt-vkb');
  const optHints = pop.querySelector('#sd-ime-opt-hints');
  const ctxLabel = pop.querySelector('#sd-ime-ctx-label');
  const hwTagsEl = pop.querySelector('#sd-ime-hw-tags');
  const customHwEl = pop.querySelector('#sd-ime-custom-hotwords');
  const userWordsEl = pop.querySelector('#sd-ime-user-words');

  optNeural.checked = prefs.useNeural;
  optVkb.value = prefs.vkbMode;
  optHints.value = prefs.keycapHints;
  customHwEl.value = prefs.customHotwords;

  function syncButtonsUi() {
    const pressed = String(prefs.enabled);
    const nextTitle = prefs.enabled
      ? '双拼已开启（单击关闭，右键或长按打开设置与热词）'
      : '双拼（单击开启，右键或长按打开设置与热词）';
    const menuHidden = !prefs.enabled;
    for (const ctrl of [...mountedControls]) {
      if (!ctrl.group.isConnected) {
        mountedControls.delete(ctrl);
        continue;
      }
      if (ctrl.group.classList.contains('ime-on') !== prefs.enabled) {
        ctrl.group.classList.toggle('ime-on', prefs.enabled);
      }
      if (ctrl.toggleBtn.getAttribute('aria-pressed') !== pressed) {
        ctrl.toggleBtn.setAttribute('aria-pressed', pressed);
      }
      if (ctrl.toggleBtn.title !== nextTitle) {
        ctrl.toggleBtn.title = nextTitle;
      }
      if (ctrl.menuBtn.hidden !== menuHidden) {
        ctrl.menuBtn.hidden = menuHidden;
      }
      const expanded = String(popoverOpen && popoverAnchor === ctrl.group);
      if (ctrl.menuBtn.getAttribute('aria-expanded') !== expanded) {
        ctrl.menuBtn.setAttribute('aria-expanded', expanded);
      }
    }
  }

  function applyEnabled(nextEnabled) {
    prefs.enabled = Boolean(nextEnabled);
    savePrefs(prefs);
    ime.setEnabled(prefs.enabled);
    if (!prefs.enabled) {
      closePopover();
    } else {
      void syncSessionContext(true);
    }
    syncButtonsUi();
  }

  function positionPopover() {
    const anchor = (popoverAnchor && popoverAnchor.isConnected)
      ? popoverAnchor
      : ([...mountedControls].find(c => c.group.isConnected)?.group || null);
    const margin = 8;
    const zoom = pop.currentCSSZoom || 1;
    const vw = window.innerWidth;
    const vh = window.innerHeight;
    const popRect = pop.getBoundingClientRect();
    const popW = popRect.width || Math.min(350, vw - margin * 2);
    const popH = popRect.height || 340;

    if (!anchor) {
      pop.style.left = `${Math.round(Math.max(margin, vw - popW - margin) / zoom)}px`;
      pop.style.top = `${Math.round(Math.max(margin, vh - popH - 64) / zoom)}px`;
      return;
    }

    const rect = anchor.getBoundingClientRect();
    let left = rect.right - popW;
    left = Math.max(margin, Math.min(left, vw - popW - margin));

    let top = rect.top - popH - 8;
    if (top < margin && rect.bottom + 8 + popH <= vh - margin) {
      top = rect.bottom + 8;
    } else {
      top = Math.max(margin, Math.min(top, vh - popH - margin));
    }
    pop.style.left = `${Math.round(left / zoom)}px`;
    pop.style.top = `${Math.round(top / zoom)}px`;
  }

  async function openPopover(anchor = null) {
    popoverAnchor = anchor || ([...mountedControls].find(c => c.group.isConnected)?.group || null);
    if (popoverOpen) {
      positionPopover();
      return;
    }
    popoverOpen = true;
    pop.hidden = false;
    try {
      if (typeof pop.showPopover === 'function' && !pop.matches(':popover-open')) {
        pop.showPopover();
      }
    } catch {}
    positionPopover();
    syncButtonsUi();
    await Promise.all([refreshStatus(), syncSessionContext(true), refreshUserWords()]);
    if (popoverOpen) positionPopover();
  }

  function closePopover() {
    if (!popoverOpen) return;
    popoverOpen = false;
    popoverAnchor = null;
    try {
      if (typeof pop.hidePopover === 'function' && pop.matches(':popover-open')) {
        pop.hidePopover();
      }
    } catch {}
    pop.hidden = true;
    syncButtonsUi();
  }

  function renderPopoverSummary() {
    const list = lastSyncSummary?.sample_hotwords || [];
    const total = lastSyncSummary?.hotword_count || list.length;
    ctxLabel.textContent = activeSessionUid
      ? `当前会话热词（${total} 条 · 对话 ${lastSyncSummary?.message_count || 0} 轮）`
      : `全局自定义热词（${total} 条）`;
    hwTagsEl.innerHTML = '';
    if (!list.length) {
      hwTagsEl.innerHTML = '<span class="sd-ime-pop-hint">进入会话后自动提取项目术语与近期对话</span>';
      return;
    }
    for (const word of list) {
      const tag = document.createElement('span');
      tag.className = 'sd-ime-hw-tag';
      tag.textContent = word;
      hwTagsEl.appendChild(tag);
    }
  }

  async function refreshStatus() {
    try {
      const res = await fetch(`${API_BASE}/status`);
      if (!res.ok) {
        statusText.textContent = '不可用';
        return;
      }
      const d = await res.json();
      const transport = ime.wsConnected ? 'WS' : 'HTTP';
      statusText.textContent = d.neural_model
        ? `${String(d.neural_model).replace(/\.gguf$/i, '')} · ${transport}`
        : `快速词库 · ${transport}`;
    } catch {
      statusText.textContent = '离线';
    }
  }

  async function refreshUserWords() {
    try {
      const res = await fetch(`${API_BASE}/user-words?limit=24`);
      if (!res.ok) return;
      const d = await res.json();
      const items = d.items || [];
      userWordsEl.innerHTML = '';
      if (!items.length) {
        userWordsEl.innerHTML = '<span class="sd-ime-pop-hint">暂无个人词条</span>';
        return;
      }
      for (const item of items) {
        const tag = document.createElement('span');
        tag.className = 'sd-ime-hw-tag';
        const label = document.createElement('span');
        label.textContent = `${item.word} (${item.count})`;
        const del = document.createElement('button');
        del.type = 'button';
        del.title = '遗忘该词';
        del.textContent = '×';
        del.addEventListener('click', async () => {
          await fetch(`${API_BASE}/user-words`, {
            method: 'DELETE',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ scope: null, word: item.word }),
          });
          void refreshUserWords();
        });
        tag.append(label, del);
        userWordsEl.appendChild(tag);
      }
    } catch {}
  }

  /* ---------- Mount Composer Controls Across All 4 SessionDock Composer Surfaces ---------- */

  function createControlGroup(inputEl) {
    const group = document.createElement('div');
    group.className = 'sd-ime-group';
    group.dataset.imeControls = 'true';
    group.innerHTML = `
      <button class="btn sd-ime-toggle" type="button" aria-pressed="false" title="双拼（单击开关，右键或长按打开设置与热词）" aria-label="双拼">${KEYBOARD_SVG}</button>
      <button class="btn sd-ime-menu-btn" type="button" hidden aria-haspopup="dialog" aria-expanded="false" title="双拼设置与热词" aria-label="双拼设置">▾</button>
    `;
    const toggleBtn = group.querySelector('.sd-ime-toggle');
    const menuBtn = group.querySelector('.sd-ime-menu-btn');

    toggleBtn.addEventListener('mousedown', e => {
      if (e.button === 0) e.preventDefault();
    });
    menuBtn.addEventListener('mousedown', e => {
      if (e.button === 0) e.preventDefault();
    });

    let holdTimer = null;
    let suppressClick = false;
    toggleBtn.addEventListener('pointerdown', e => {
      if (!e.isPrimary || (e.pointerType === 'mouse' && e.button !== 0)) return;
      clearTimeout(holdTimer);
      holdTimer = setTimeout(() => {
        holdTimer = null;
        suppressClick = true;
        if (popoverOpen) closePopover();
        else void openPopover(group);
      }, LONG_PRESS_MS);
    });
    const clearHold = () => {
      clearTimeout(holdTimer);
      holdTimer = null;
    };
    toggleBtn.addEventListener('pointerup', clearHold);
    toggleBtn.addEventListener('pointercancel', clearHold);
    toggleBtn.addEventListener('pointerleave', clearHold);

    toggleBtn.addEventListener('contextmenu', e => {
      e.preventDefault();
      clearHold();
      if (popoverOpen) closePopover();
      else void openPopover(group);
    });

    toggleBtn.addEventListener('click', e => {
      if (suppressClick) {
        suppressClick = false;
        e.preventDefault();
        e.stopPropagation();
        return;
      }
      const next = !prefs.enabled;
      applyEnabled(next);
      if (next && inputEl && inputEl.isConnected && !inputEl.disabled) {
        inputEl.focus();
      }
    });

    menuBtn.addEventListener('click', e => {
      e.stopPropagation();
      if (popoverOpen) closePopover();
      else void openPopover(group);
    });

    const entry = { group, toggleBtn, menuBtn, inputEl };
    mountedControls.add(entry);
    return entry;
  }

  function ensureMountedInRow(row) {
    if (!row) return;
    const host = row.querySelector('.cbtns');
    const input = row.querySelector('textarea');
    if (!host || !input) return;
    let group = host.querySelector('.sd-ime-group[data-ime-controls]');
    if (!group) {
      group = createControlGroup(input).group;
    }
    const anchorBefore =
      host.querySelector('[data-voice-input]')
      || host.querySelector('#sdk-stop, #csend, #sdk-send, #continue-session-go, #bug-report-go, .btn.go');
    if (group.parentElement !== host) {
      if (anchorBefore && anchorBefore.parentElement === host) {
        host.insertBefore(group, anchorBefore);
      } else {
        host.appendChild(group);
      }
    } else if (anchorBefore && group.nextElementSibling !== anchorBefore) {
      host.insertBefore(group, anchorBefore);
    }
  }

  function mountAllComposers() {
    for (const row of document.querySelectorAll('.composer-row')) {
      ensureMountedInRow(row);
    }
    syncButtonsUi();
  }

  document.addEventListener('pointerdown', e => {
    if (!popoverOpen) return;
    if (pop.contains(e.target)) return;
    if (e.target?.closest?.('.sd-ime-group, [data-kb-act="settings"], [data-act="settings"]')) return;
    closePopover();
  }, { capture: true });

  document.addEventListener('keydown', e => {
    if (e.key === 'Escape' && popoverOpen) {
      e.preventDefault();
      e.stopPropagation();
      e.stopImmediatePropagation();
      closePopover();
    }
  }, { capture: true });

  window.addEventListener('resize', () => {
    if (popoverOpen) positionPopover();
  });

  optNeural.addEventListener('change', () => {
    prefs.useNeural = optNeural.checked;
    savePrefs(prefs);
    ime.setUseNeural(prefs.useNeural);
  });

  optVkb.addEventListener('change', () => {
    prefs.vkbMode = optVkb.value;
    savePrefs(prefs);
    ime.opts.forceVirtualKeyboard = prefs.vkbMode;
    ime.setVirtualMode(ime.detectInitialVirtualMode());
  });

  optHints.addEventListener('change', () => {
    prefs.keycapHints = optHints.value;
    savePrefs(prefs);
    ime.setKeycapHints(prefs.keycapHints);
  });

  pop.querySelector('#sd-ime-resync-btn').addEventListener('click', () => {
    void syncSessionContext(true);
  });

  pop.querySelector('#sd-ime-save-hw').addEventListener('click', async () => {
    prefs.customHotwords = customHwEl.value;
    savePrefs(prefs);
    await syncSessionContext(true);
  });

  pop.querySelector('#sd-ime-refresh-words').addEventListener('click', () => {
    void refreshUserWords();
  });

  // Watch dynamic SDK composer mounts and top-level conversation switching via shallow childList observers
  const rightPane = document.getElementById('right');
  if (rightPane) {
    const observedTargets = new WeakSet();
    let obs = null;
    const syncShallowTargets = () => {
      let added = false;
      const watch = el => {
        if (!el || observedTargets.has(el)) return;
        observedTargets.add(el);
        obs.observe(el, { childList: true });
        added = true;
      };
      watch(rightPane);
      watch(document.getElementById('detail'));
      watch(document.getElementById('msgs'));
      const contentView = document.getElementById('session-content-view');
      if (contentView) {
        watch(contentView);
        const sdkView = contentView.querySelector(':scope > .sdk-view');
        if (sdkView) watch(sdkView);
        const sdkHost = sdkView || contentView;
        watch(sdkHost.querySelector(':scope > #sdk-composer'));
        const sdkMsgs = sdkHost.querySelector(':scope > .sdk-msgs');
        if (sdkMsgs) {
          watch(sdkMsgs);
          watch(sdkMsgs.querySelector(':scope > .sdk-history'));
          watch(sdkMsgs.querySelector(':scope > .sdk-live'));
        }
      }
      return added;
    };
    obs = new MutationObserver(records => {
      const addedContainer = syncShallowTargets();
      const layoutMutated = addedContainer || records.some(rec => {
        const t = rec.target;
        return t === rightPane
          || t?.id === 'session-content-view'
          || t?.id === 'sdk-composer'
          || t?.id === 'detail'
          || t?.classList?.contains?.('sdk-view');
      });
      if (layoutMutated) mountAllComposers();
      const uid = detectSessionUid();
      if (uid !== activeSessionUid) {
        activeSessionUid = uid;
        lastSyncSummary = { ...lastSyncSummary, message_count: 0 };
        scheduleSync(120);
      } else if (prefs.enabled) {
        scheduleSync(600);
      }
    });
    syncShallowTargets();
  }

  document.addEventListener('focusin', ev => {
    if (!prefs.enabled) return;
    if (ev.target?.matches?.('#cinput, #sdk-input, #continue-session-description, #bug-report-description')) {
      scheduleSync(80);
    }
  }, { capture: true });

  mountAllComposers();
  if (prefs.enabled) {
    scheduleSync(150);
  }
})();
