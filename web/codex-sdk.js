'use strict';

// Codex SDK 默认视图（docs/codex-sdk.md）；旧“对话/终端”入口保留为退役过渡。
// 已落盘的历史仍由普通读模型给出，气泡与消息模式完全相同；进行中的回合、
// 审批和提问来自节点与共享 Codex app-server 的连接（/api/codex-sdk/*）。
// 这里只负责呈现与交互，不解析终端画面，也不另存历史。
const CODEX_SDK_STREAM_STALL_MS = 30000;
const CodexSdkView = {
  ...SdkUI.methods,
  uid: '', agent: null, pane: null, es: null, generation: 0,
  box: null, history: null, live: null, notice: null, input: null,
  turn: null, items: new Map(), nodes: new Map(), requests: new Map(),
  summary: null, models: [], historyTimer: 0, historyData: null,
  limits: null, redeemKeys: new Map(),
  limitsRead: null, limitsRetryTimer: 0, limitsRetryDelay: 1000, limitsRecordedAt: null, limitsFresh: false,
  openRead: null, openFailed: false, openRetryTimer: 0, openRetryDelay: 1000,
  toolbarObserver: null, toolbarBindings: null, toolbarWidth: null,
  pendingAtOpen: false,
  streamItems: new Set(), streamOutputDeltas: new Map(), streamTimer: 0, streamStatusDirty: false,

  available(uid, agent) {
    return SessionDockCapabilities.config.codex_sdk === true
      && (!HUB_MODE || hubSdkViewAvailable('codex', nodeOf(uid)))
      && String(uid || '').startsWith('codex:') && !String(uid).startsWith('tmux:');
  },

  open(uid, pane, agent = null, {historyReady = null, readOnly = false, observing = false} = {}) {
    this.close();
    this.stopped = false;
    this.uid = uid; this.agent = agent; this.pane = pane;
    this.historyReady = historyReady;
    this.readOnly = readOnly;
    this.pendingAtOpen = !agent && !!this.pending(uid);
    const generation = ++this.generation;
    const remembered=UsageUI.remembered(uid,agent);
    this.limits=null;this.cachedUsage=remembered?.usage || null;
    this.limitsRecordedAt=null;this.limitsAccountAt=null;
    SdkUI.mount(this, {name: 'Codex', readOnly, historyReady,
      settings: (view, values) => CodexSdkControls.settings(view, values)});
    pane.querySelector('.sdk-gauges').innerHTML = `
      <span class="sdk-gauge" data-gauge="context" hidden></span>
      <span class="sdk-gauge" data-gauge="5h" hidden></span>
      <span class="sdk-gauge" data-gauge="7d" hidden></span>
      <span class="sdk-credits" hidden></span>`;
    pane.querySelector('.sdk-options').insertAdjacentHTML('beforebegin', '<button class="btn" id="sdk-usage-toggle" type="button" aria-expanded="false" aria-controls="sdk-usage-menu" hidden>用量</button>');
    pane.querySelector('.sdk-pickers').insertAdjacentHTML('beforeend', '<div class="new-model-menu sdk-toolbar-menu sdk-usage-menu" id="sdk-usage-menu" popover="auto" aria-label="用量"></div>');
    pane.querySelector('#sdk-more-menu').innerHTML = `<span class="sdk-reset" hidden>
      <label class="new-effort" title="可兑换的限额重置卡"><span class="visually-hidden">重置卡</span><select id="sdk-reset-card"></select></label>
      <button class="btn" id="sdk-reset-use" type="button" title="兑换所选重置卡">兑换</button></span>`;
    pane.querySelector('#sdk-reset-use').onclick = () => this.redeem();
    CodexSdkCompose.mount(this);
    CodexSdkActions.mount(this);
    CodexSdkControls.mount(this);
    CodexSdkGoal.mount(this);
    const tokenDetail=el('section','sdk-inline-usage');tokenDetail.id='sdk-token-detail';tokenDetail.setAttribute('aria-label','用量');
    pane.querySelector('#sdk-more-menu').append(tokenDetail);
    this.mountToolbar(generation);
    this.paintPickers();
    this.paintGauges();
    UsageUI.watchQuota(pane,UsageUI.accountKey(uid),quota=>this.applyQuota(quota,true));
    this.applyQuota(UsageUI.quota(uid));
    // Account collection is shared by every session on this node. It does not
    // resume the selected thread, including an externally running CLI.
    const quotaRead=new AbortController();this.quotaRead=quotaRead;
    void (async()=>{
      for(const refresh of [false,true]) {
        try {
          const quota=await UsageUI.readQuota(uid,quotaRead.signal,refresh);
          if(!this.current(generation))return;
          this.applyQuota(quota);
        } catch(error) { if(quotaRead.signal.aborted)return; }
      }
    })();
    void this.loadRecordedUsage(generation);
    this.refreshHistory(generation);
    this.setNotice('载入中', 'connecting');
    this.start(generation, false, observing);
  },

  close() {
    this.sdkCursor = null;
    this.cancelSnapshotBuild();
    UsageUI.watchers.delete(this.pane);
    if(this.uid)UsageUI.remember(this.uid,this.agent,{usage:this.summary && Object.hasOwn(this.summary,'usage') ? this.summary.usage : this.cachedUsage});
    this.quotaRead?.abort();this.quotaRead=null;
    this.recordedRead?.abort();this.recordedRead=null;this.recordedEnd=null;this.recordedAt=null;this.recordedModel=null;
    this.setConnected(false);
    if (this.input) PathCompletion.close(this.input);
    CodexSdkCompose.close(this);
    CodexSdkActions.close(this);
    CodexSdkControls.close(this);
    CodexSdkGoal.close(this);
    this.generation++;
    this.es?.close();
    this.es = null;
    SdkUI.closeToolbar(this);
    disposeMessageObservers(this.box);
    clearTimeout(this.historyTimer);
    clearTimeout(this.openRetryTimer);
    clearTimeout(this.reconnectTimer);
    clearTimeout(this.streamWatchdog);
    this.cancelStreamPaint();
    this.openRead?.abort();
    this.openRead = null; this.openFailed = false; this.openRetryTimer = 0; this.openRetryDelay = 1000;
    clearTimeout(this.limitsRetryTimer);
    this.limitsRead?.abort();
    this.limitsRead = null; this.limitsRetryTimer = 0; this.limitsRetryDelay = 1000;
    this.items.clear(); this.nodes.clear(); this.requests.clear();
    this.turn = null; this.replayOmitted = new Set(); this.summary = null; this.cachedUsage = null; this.limits = null; this.limitsRecordedAt = null; this.limitsFresh = false;
    this.models = [];
    this.pane = this.box = this.history = this.live = this.notice = this.input = null;
    this.uid = ''; this.agent = null; this.historyData = null; this.historyEntry = null;
    this.historyReady = null; this.historyFailed = false;
    this._questionHistoryData = null; this._questionHistoryMessages = null; this._questionHistoryBase = null;
  },

  layoutToolbar(width = this.toolbarWidth) {
    if (!this.pane) return;
    const row = this.pane.querySelector('.sdk-status-row'), gauges = this.pane.querySelector('.sdk-gauges');
    this.toolbarWidth = width ?? row.clientWidth;
    const more = this.pane.querySelector('#sdk-more-menu');
    const usage = this.pane.querySelector('#sdk-usage-toggle');
    const credits = this.pane.querySelector('.sdk-credits');
    if (gauges && (gauges.parentElement !== row || gauges.nextElementSibling !== credits)) row.insertBefore(gauges, usage);
    if (credits && (credits.parentElement !== row || credits.nextElementSibling !== usage)) row.insertBefore(credits, usage);
    if (!usage.hidden) usage.hidden = true;
    const permissions = this.pane.querySelector('#sdk-permissions'), reset = this.pane.querySelector('.sdk-reset');
    if (permissions && permissions.parentElement !== more) more.append(permissions);
    if (reset && (reset.parentElement !== more || reset.previousElementSibling !== permissions)) more.append(reset);
    SdkUI.layoutFooter(this, ['.sdk-model', '.sdk-effort', '.sdk-tier', '.sdk-mode']
      .map(selector => this.pane.querySelector(selector))
      .concat([...this.pane.querySelectorAll('.sdk-policy')], this.pane.querySelector('[data-sdk-action="review"]')));
    this.updateStatusDisclosure();
  },

  async start(generation, reconnecting = false, observing = false) {
    if (this.readOnly || !this.current(generation) || this.openRead || this.es) return;
    if (!reconnecting) this.observeOnly = observing && !!this.agent;
    clearTimeout(this.openRetryTimer);
    this.openRetryTimer = 0;
    const read = new AbortController();
    this.openRead = read;
    this.setNotice('载入中', 'connecting');
    const uid = this.uid;
    // Account reads do not depend on resuming this thread or recovering its turn.
    this.loadLimits(generation);
    try {
      // Fresh runtime ownership already confirmed this retained thread. Its
      // event snapshot includes the summary; re-entry needs no extra open RPC.
      const opened = observing ? null : await this.request('api/codex-sdk/open', {uid}, read.signal);
      if (!this.current(generation)) return;
      // Stopping the conflicting CLI may mark this failed SDK pane stopped.
      // A successful explicit/retry open is a new live attachment, not a SEND.
      if(this.openFailed && this.stopped){this.stopped=false;this.pane.querySelector('#sdk-send').disabled=false;}
      if (opened) {
        this.summary = opened.raw || {};
        this.seedGauges();
      }
    } catch (error) {
      if (!this.current(generation)) return;
      this.openFailed = true;
      this.setNotice(`无法打开 SDK 模式：${error.message}`, 'blocked', true);
      // An independent writer can exit outside this page. Resume again after
      // it releases the lock; never replay a turn or rebuild the draft/history.
      if (error.code === 'codex_sdk_thread_busy') {
        this.openRetryTimer = setTimeout(() => this.start(generation), this.openRetryDelay);
        this.openRetryDelay = Math.min(this.openRetryDelay * 2, 30000);
      } else if (reconnecting && (!error.status || error.status >= 500)) {
        this.scheduleReconnect();
      }
      return;
    } finally {
      if (this.openRead === read) this.openRead = null;
    }
    if (!this.current(generation)) return;
    this.openFailed = false; this.openRetryDelay = 1000;
    this.setNotice('载入中', 'connecting');
    this.loadModels(generation);
    this.connectEvents(generation);
  },

  connectEvents(generation) {
    const uid = this.uid;
    const query = new URLSearchParams({uid, agent: this.agent || ''});
    if (this.observeOnly) query.set('observe', '1');
    query.set('resume', '1');
    if (this.sdkCursor) query.set('cursor', this.sdkCursor);
    identifySdkStream(query, uid);
    const es = new EventSource(appUrl(`api/codex-sdk/events?${query}`));
    this.es = es;
    let received = false;
    const activity = () => {
      if (!this.current(generation) || this.es !== es) return;
      clearTimeout(this.streamWatchdog);
      this.streamWatchdog = setTimeout(() => {
        if (!this.current(generation) || this.es !== es) return;
        browserAuditEvent('sdk.stream.reconnect', {reason: 'heartbeat_timeout'}, {uid});
        disconnected(true);
      }, CODEX_SDK_STREAM_STALL_MS);
    };
    es.addEventListener('resumed', () => {
      if (!this.current(generation) || this.es !== es) return;
      activity();
      received = true;
      this.setConnected(true);
      this.paintStatus();
    });
    es.addEventListener('sdk', event => {
      if (!this.current(generation) || this.es !== es) return;
      let packet;
      try { packet = JSON.parse(event.data); } catch { return; }
      activity();
      received = true;
      if (packet.type === 'snapshot') {
        measureBrowserWork('codex.snapshot', () => this.applySnapshot(packet.raw),
          {items: packet.raw?.items?.length || 0});
        this.sdkCursor = event.lastEventId || null;
        return;
      }
      measureBrowserWork('codex.event', () => this.applyEvent(packet.method, packet.raw || {}),
        {method: packet.method, items: this.items.size});
      if (this.es === es && packet.method !== 'bridge/reset') this.sdkCursor = event.lastEventId || null;
    });
    const disconnected = (stalled = false) => {
      if (!this.current(generation) || this.es !== es) return;
      if (this.snapshotBuild || this.eventDrain) this.sdkCursor = null;
      this.cancelSnapshotBuild();
      this.reconnecting ||= this.connected;
      this.setConnected(false);
      this.setNotice(this.reconnecting ? '重连中' : '载入中', 'connecting');
      if (stalled || ((this.sdkCursor || query.has('cursor')) && (received || es.readyState !== EventSource.CLOSED))) {
        es.close();
        this.scheduleReconnect();
      } else if (es.readyState === EventSource.CLOSED) {
        if (this.observeOnly) {
          this.es = null;
          this.readOnly = true;
          this.setNotice('未运行', 'idle');
          void refreshLive(true).catch(() => {});
        } else this.scheduleReconnect();
      }
    };
    es.onerror = () => disconnected();
    es.addEventListener('heartbeat', activity);
    activity();
  },

  reconnect() {
    clearTimeout(this.streamWatchdog);
    if (this.snapshotBuild || this.eventDrain) this.sdkCursor = null;
    this.cancelSnapshotBuild();
    if (!this.pane) return;
    this.es?.close();
    this.es = null;
    this.start(this.generation, true, true);
  },

  scheduleReconnect() {
    clearTimeout(this.reconnectTimer);
    const generation = this.generation;
    this.reconnectTimer = setTimeout(() => {
      if (this.current(generation)) this.reconnect();
    }, 800);
  },

  retryOpen() {
    if (this.openFailed) this.start(this.generation);
  },

  async loadModels(generation) {
    try {
      const response = await fetch(appUrl(`api/codex-sdk/models?${new URLSearchParams({uid: this.uid, ...(this.agent ? {agent: this.agent} : {})})}`));
      const data = await response.json();
      if (!this.current(generation) || !data?.ok) return;
      this.models = (data.raw?.data || []).filter(model => !model.hidden);
      this.paintPickers();
    } catch { /* 模型列表只影响选择器，发送仍使用会话当前设置 */ }
  },

  // ---------------------------------------------------------------- 用量
  async loadLimits(generation = this.generation) {
    if (!this.current(generation) || this.limitsRead) return;
    clearTimeout(this.limitsRetryTimer);
    this.limitsRetryTimer = 0;
    const read = new AbortController();
    this.limitsRead = read;
    const requestedAt = new Date().toISOString();
    try {
      const response = await fetch(appUrl(`api/codex-sdk/limits?${new URLSearchParams({uid: this.uid})}`), {
        signal: read.signal, headers: {'X-SessionDock-Trace': requestId(), 'X-SessionDock-Page': AUDIT_PAGE_ID},
      });
      const data = await response.json();
      if (!this.current(generation)) return;
      if (!response.ok || !data?.ok) throw new Error('limits unavailable');
      UsageUI.rememberQuota(this.uid,data.quota);
      if (!this.applyLimits(data.raw, data.captured_at || requestedAt)) {
        throw new Error('limits superseded');
      }
      this.limitsRetryDelay = 1000;
    } catch {
      // A newer quota summary can supersede the response without carrying
      // individual reset cards. Retry with the same backoff as a failed read.
      if (this.current(generation)) {
        this.limitsRetryTimer = setTimeout(() => this.loadLimits(generation), this.limitsRetryDelay);
        this.limitsRetryDelay = Math.min(this.limitsRetryDelay * 2, 30000);
      }
    } finally {
      if (this.limitsRead === read) this.limitsRead = null;
    }
  },

  async loadRecordedUsage(generation) {
    if(this.recordedRead || this.connected || !this.uid)return;
    const read=new AbortController();this.recordedRead=read;
    try {
      const params=new URLSearchParams({uid:this.uid,agent:this.agent || ''});
      const response=await fetch(appUrl(`api/codex-sdk/recorded-usage?${params}`),{signal:read.signal});
      if(!response.ok)return;
      const data=await response.json();
      if(!this.current(generation) || this.connected)return;
      this.cachedUsage=data.usage;this.recordedAt=data.captured_at;this.recordedModel=data.model;
      const recorded=data.recorded_limits;
      if(!this.limitsFresh && !this.limits && recorded?.rateLimits) {
        this.limits=recorded.rateLimits;this.limitsRecordedAt=recorded.capturedAt || '';
      }
      this.paintGauges();this.paintPickers();
    } catch(error) { /* Keep the last successful measurement if a read fails. */ }
    finally { if(this.recordedRead===read)this.recordedRead=null; }
  },

  applyQuota(quota, shared=false) {
    if((this.limitsFresh && !shared) || !quota?.captured_at)return;
    if(shared && this.limitsFresh && Date.parse(quota.captured_at)<=Date.parse(this.limitsObservedAt))return;
    if(this.limitsAccountAt && Date.parse(this.limitsAccountAt)>Date.parse(quota.captured_at))return;
    const windows=(quota.buckets || []).filter(row=>['codex:primary','codex:secondary'].includes(row.id) && Number.isFinite(row.remaining_percent));
    const credit=(quota.buckets || []).find(row=>['codex:credits','credits'].includes(row.id) && row.remaining_text!=null);
    this.limitsAccountAt=quota.captured_at;
    this.limits={limitId:'codex'};
    if(credit){
      const unlimited=['不限量','无限','unlimited'].includes(String(credit.remaining_text).toLowerCase());
      const balance=Number(credit.remaining_text);
      if(unlimited || Number.isFinite(balance))this.limits.credits={unlimited,balance:unlimited ? null : balance,hasCredits:balance>0};
    }
    for(const row of windows)this.limits[row.id.split(':')[1]]={usedPercent:100-row.remaining_percent,windowDurationMins:UsageUI.minutes(row.window),resetsAt:row.resets_at ? Date.parse(row.resets_at)/1000 : null};
    this.limitsRecordedAt=quota.captured_at;this.paintGauges();
  },

  applyLimits(raw, capturedAt=new Date().toISOString()) {
    // Order full reads by the server's query time, never browser arrival time.
    const previous=UsageUI.quota(this.uid);
    if(previous?.captured_at && Date.parse(capturedAt)<Date.parse(previous.captured_at))return false;
    this.limits = raw?.rateLimitsByLimitId?.codex || raw?.rateLimits || null;
    this.limitsRecordedAt = null;
    this.limitsFresh = true;
    this.limitsObservedAt = capturedAt;
    this.limitsAccountAt = capturedAt;
    this.paintResetCards(raw?.rateLimitResetCredits);
    UsageUI.rememberCodexLimits(this.uid,raw,this.limitsObservedAt);
    this.paintGauges();
    this.layoutToolbar();
    return true;
  },

  seedGauges() {
    // The local rollout is already available; a slow/failed account request
    // must not hide its last recorded windows. Fresh account data always wins.
    const recorded = this.summary?.recorded_limits;
    if (!this.limitsFresh && !this.limits && recorded?.rateLimits) {
      this.limits = recorded.rateLimits;
      this.limitsRecordedAt = recorded.capturedAt || '';
    }
    this.paintGauges();
  },

  /** 与其它 agent 共用窗口名称。 */
  windowLabel(minutes) {
    return UsageUI.window(minutes);
  },

  gauge(slot, label, used, title) {
    const node = this.pane?.querySelector(`[data-gauge="${slot}"]`);
    if (!node) return;
    node.hidden = !Number.isFinite(used);
    UsageUI.title(node,node.hidden ? '' : title);
    if (node.hidden) return;
    const gauge=UsageUI.gauge(label,used,'');
    node.classList.toggle('low',gauge.classList.contains('low'));
    node.replaceChildren(...gauge.childNodes);
  },

  paintGauges() {
    if (!this.pane) return;
    const gauges=this.pane.querySelector('.sdk-gauges');
    if (!gauges) return;
    const bucket = this.limits || {};
    const quota=UsageUI.quota(this.uid);
    const model=sdkSettingValue(this,'model',this.summary?.settings?.model || this.recordedModel || '');
    const usage = this.summary && Object.hasOwn(this.summary,'usage') ? this.summary.usage : this.cachedUsage;
    const usageState = JSON.stringify([
      this.uid, this.agent, model, this.limits || null, this.limitsRecordedAt ?? null,
      this.connected, this.recordedAt ?? null, quota || null,
      usage?.modelContextWindow ?? null, usage?.last?.totalTokens ?? null,
    ]);
    if (gauges.dataset.usageState === usageState) return;
    gauges.dataset.usageState = usageState;
    const selection=UsageUI.quotaSelection(quota,'codex',model);
    UsageUI.paintQuotaMenu(this.pane.querySelector('#sdk-more-menu'),quota,selection.other);
    for(const group of gauges.querySelectorAll(':scope > .sdk-quota-group'))group.remove();
    const multipleGroups=selection.inline.length>1;
    if(multipleGroups) {
      const groups=document.createDocumentFragment();
      UsageUI.appendQuotas(groups,quota,'codex',selection.inline);
      gauges.insertBefore(groups,gauges.querySelector('.sdk-credits'));
    }
    const windows = multipleGroups ? [] : quota ? selection.inline.flatMap(([,rows])=>rows)
      .filter(row=>Number.isFinite(row.remaining_percent)).map(row=>({usedPercent:100-row.remaining_percent,
        windowDurationMins:UsageUI.minutes(row.window),resetsAt:row.resets_at ? Date.parse(row.resets_at)/1000 : null}))
      : [bucket.primary, bucket.secondary].filter(window => window && Number.isFinite(window.usedPercent));
    const slots = {'5h': null, '7d': null};
    const others = [];
    for (const window of windows) {
      const slot = {300:'5h',10080:'7d'}[window.windowDurationMins];
      if (slot) slots[slot] = window; else others.push(window);
    }
    // 官方窗口是 5h 与 7d；其它时长的窗口借用空闲的格子，不丢信息。
    for (const window of others) {
      const free = Object.keys(slots).find(key => !slots[key]);
      if (free) slots[free] = window;
    }
    for (const [slot, window] of Object.entries(slots)) {
      if (!window) { this.gauge(slot, slot, NaN, ''); continue; }
      const label = this.windowLabel(window.windowDurationMins);
      const reset = () => UsageUI.reset(window.resetsAt == null ? null : window.resetsAt * 1000);
      const recorded = this.limitsRecordedAt != null
        ? `；上次记录${this.limitsRecordedAt ? ` ${new Date(this.limitsRecordedAt).toLocaleString()}` : ''}` : '';
      this.gauge(slot, label, window.usedPercent,
        () => `${label} 窗口已用 ${UsageUI.percent(window.usedPercent)}%，剩余 ${UsageUI.percent(Math.max(0,100-window.usedPercent))}%${reset()}${recorded}`);
    }
    const detail=this.pane.querySelector('#sdk-token-detail');
    if(detail){detail.replaceChildren();detail.hidden=true;}
    const size = usage?.modelContextWindow;
    const used = usage?.last?.totalTokens;
    if (size && used != null) {
      this.gauge('context', '上下文', used / size * 100,
        `上下文已用 ${Math.min(100, Math.round(used / size * 100))}%（${used.toLocaleString()} / ${size.toLocaleString()} tokens）${!this.connected && this.recordedAt ? `；最近落盘测量 ${UsageUI.time(this.recordedAt)}` : ''}`);
    } else this.gauge('context', '上下文', NaN, '');
    const credits = bucket.credits;
    const creditNode = this.pane.querySelector('.sdk-credits');
    const balance = credits?.balance == null || String(credits.balance).trim()==='' ? NaN : Number(credits.balance);
    creditNode.hidden = !credits || (!credits.unlimited && !Number.isFinite(balance));
    if (!creditNode.hidden) {
      creditNode.textContent = credits.unlimited ? '🪙 无限'
        : `🪙 ${Number.isFinite(balance) ? balance.toLocaleString(undefined, {maximumFractionDigits: 0}) : credits.balance}`;
      creditNode.title = `金币余额（usage credits）${this.limitsRecordedAt ? `；记录于 ${UsageUI.time(this.limitsRecordedAt)}` : ''}`;
      creditNode.setAttribute('aria-label', creditNode.textContent.replace('🪙', '金币'));
    }
    this.layoutToolbar();
  },

  paintResetCards(resetCards) {
    const cards = resetCards?.credits || [];
    const count = resetCards?.availableCount;
    const holder = this.pane?.querySelector('.sdk-reset');
    if (!holder) return;
    const usable = cards.filter(row => !row.status || row.status === 'available');
    const hidden = !(count > 0) || (cards.length > 0 && !usable.length);
    if (holder.hidden !== hidden) holder.hidden = hidden;
    if (hidden) return;

    const select = holder.querySelector('select');
    const options = usable.map(card => {
      const expires = card.expiresAt ? ` · ${new Date(card.expiresAt * 1000).toLocaleDateString(undefined, {year: '2-digit', month: 'numeric', day: 'numeric'})} 到期` : '';
      const option = new Option(`${card.title || '限额重置卡'}${expires}`, card.id);
      if (card.description) option.title = card.description;
      return option;
    });
    if (!cards.length) options.push(new Option(`重置卡 ×${count}`, ''));

    // Replacing unchanged options makes the open native picker redraw on mobile.
    const unchanged = options.length === select.options.length && options.every((option, index) => {
      const current = select.options[index];
      return current.value === option.value && current.textContent === option.textContent && current.title === option.title;
    });
    if (!unchanged) {
      const chosen = select.value;
      select.replaceChildren(...options);
      if (options.some(option => option.value === chosen)) select.value = chosen;
    }
    const title = `共 ${count} 张可兑换`;
    if (select.title !== title) select.title = title;
    const button = holder.querySelector('#sdk-reset-use'), label = `兑换 (${count})`;
    if (button.textContent !== label) button.textContent = label;
  },

  async redeem() {
    const select = this.pane?.querySelector('#sdk-reset-card');
    if (!select) return;
    const creditId = select.value, label = select.selectedOptions[0]?.textContent || '重置卡';
    this.closeToolbarMenus();
    const ok = await appConfirm(`兑换「${label}」？将重置对应的 Codex 限额窗口，且不可撤销。`, {ok: '兑换'});
    if (!ok || !this.pane) return;
    // 同一张卡的重试沿用同一个幂等键；成功后才换新键。
    const key = this.redeemKeys.get(creditId) || crypto.randomUUID();
    this.redeemKeys.set(creditId, key);
    const button = this.pane.querySelector('#sdk-reset-use');
    button.disabled = select.disabled = true;
    try {
      const data = await this.request('api/codex-sdk/reset-credit',
        {uid: this.uid, credit_id: creditId || null, idempotency_key: key});
      this.redeemKeys.delete(creditId);
      UsageUI.rememberQuota(this.uid,data.quota);
      if (!this.applyLimits(data.raw.limits, data.captured_at)) void this.loadLimits();
      const outcome = data.raw.outcome?.outcome;
      this.setFeedback({reset: '已兑换，限额窗口已重置。', alreadyRedeemed: '这张卡此前已兑换，已刷新用量。',
        nothingToReset: '当前没有可重置的限额窗口，未消耗卡片。', noCredit: '没有可用的重置卡。'}[outcome]
        || `兑换结果：${outcome || '未知'}`, outcome !== 'reset' && outcome !== 'alreadyRedeemed');
    } catch (error) {
      this.setFeedback(`兑换失败：${error.message}`, true);
    } finally {
      if (this.pane) button.disabled = select.disabled = false;
    }
  },

  paintPickers() {
    if (!this.pane) return;
    const modelSelect = this.pane.querySelector('#sdk-model');
    const currentModel = this.summary?.settings?.model || this.recordedModel || '';
    const modelName = sdkSettingValue(this, 'model', currentModel);
    modelSelect.replaceChildren();
    for (const model of this.models) modelSelect.append(new Option(model.model, model.model));
    if (modelName && ![...modelSelect.options].some(option => option.value === modelName))
      modelSelect.append(new Option(modelName, modelName));
    ConversationUI.selectValue(modelSelect, modelName, '选择模型');
    modelSelect.title = modelName || '模型';
    modelSelect.closest('label').hidden = false;
    const select = this.pane.querySelector('#sdk-effort');
    const model = this.models.find(row => row.model === modelName);
    let chosen = sdkSettingValue(this, 'effort', this.summary?.settings?.effort || '');
    const switching = modelName !== currentModel;
    select.replaceChildren();
    for (const effort of model?.supportedReasoningEfforts || []) {
      const option = new Option(UsageUI.effort(effort.reasoningEffort), effort.reasoningEffort);
      option.title = effort.description || '';
      select.append(option);
    }
    if (chosen && ![...select.options].some(option => option.value === chosen)) {
      if (switching && !this.settingChoices.has('effort')) chosen = '';
      else select.append(new Option(UsageUI.effort(chosen), chosen));
    }
    ConversationUI.selectValue(select, chosen, '选择强度');
    select.title = `推理强度：${select.selectedOptions[0]?.textContent || '未返回'}`;
    select.closest('label').hidden = false;
    CodexSdkControls.paintTier(this);
    sdkSyncSettings(this);
    this.paintGauges();
    this.layoutToolbar();
  },

  // ---------------------------------------------------------------- 历史

  turnTailComplete() {
    return !this.turn && (this.connected
      || !['working', 'waiting'].includes(this.historyData?.activity?.state));
  },

  paintHistory() {
    const data = this.historyData;
    if (!data || !this.history) return;
    if(this.readOnly && this.recordedEnd!==data.end) {
      this.recordedEnd=data.end;
      void this.loadRecordedUsage(this.generation);
    }
    let messages = data?.messages || [];
    let tailComplete = this.turnTailComplete();
    const turnId = this.turn?.id;
    const items = turnId ? [...this.items.values()] : [];
    const replayUser = items.find(item => item.type === 'userMessage');
    // Compaction can precede the first user item, including in a manual turn
    // with no user item at all. The rollout checkpoint has no turn id.
    const activity = data.activity;
    const compactStart = activity?.turn_id === turnId && items.some(item => item.type === 'contextCompaction')
      ? Date.parse(activity.state === 'working' ? activity.ts : this.turn.ts || this.turn.received_at) : NaN;
    const inTurn = message => message.turn_id === turnId
      || (message.event_kind === 'compact' && Date.parse(message.ts) >= compactStart);
    const nativeStart = turnId ? messages.findIndex(message =>
      inTurn(message) && (replayUser || message.role !== 'user')) : -1;
    const partial = data.partial;
    const tailStart = partial?.head || 0;
    const firstTailItem = partial && turnId
      ? messages.slice(tailStart).find(inTurn) : null;
    // Codex can assign different IDs to the same input in the SDK and rollout.
    // A preceding turn in the loaded tail proves the turn starts after the gap.
    const startsInTail = (firstTailItem?.role === 'user' || firstTailItem?.event_kind === 'compact')
      && firstTailItem === messages[nativeStart]
      && nativeStart > tailStart && messages.slice(tailStart, nativeStart).some(message =>
        message.turn_id && message.turn_id !== turnId);
    const crossesGap = firstTailItem && !startsInTail && (nativeStart < tailStart || firstTailItem.role !== 'user'
      || !firstTailItem.native_item_id || firstTailItem.native_item_id !== replayUser?.id);
    this.replayOmitted = new Set();
    this.messageTimeReplayStart = null;
    if (crossesGap || (turnId && nativeStart < 0)) {
      // A turn can span hours and the omitted middle. Turn identity alone does
      // not locate its replay relative to the history gap. Join at an actual
      // native item in the loaded tail, retaining all history before that item.
      const indices = new Map(items.map((item, index) => [item.id, index]));
      const start = crossesGap ? tailStart : 0;
      let joined = false;
      for (let i = start; i < messages.length; i++) {
        const message = messages[i], index = indices.get(message.native_item_id);
        if ((message.turn_id && message.turn_id !== turnId) || index == null || !itemMessage(items[index])) continue;
        this.replayOmitted = new Set(items.slice(0, index).map(item => item.id));
        this.messageTimeReplayStart = i;
        messages = messages.slice(0, i);
        joined = true;
        break;
      }
      // Older records may lack item IDs. Keep their authoritative paginated
      // history until an identifiable overlap arrives; never relocate replay
      // before the gap into the live tail or discard loaded native messages.
      if (crossesGap && !joined) this.replayOmitted = new Set(items.map(item => item.id));
    } else if (nativeStart >= 0) {
      this.messageTimeReplayStart = nativeStart;
      messages = messages.slice(0, nativeStart);
      tailComplete = true;
    }
    SdkUI.paintHistory(this, messages, {tailComplete, showCompaction: true,
      decorate: (node, message) => CodexSdkActions.decorate(this, node, message)});
    SdkUI.refreshMessageTimes(this);
    SdkUI.ungroupTools(this);
    CodexSdkQuestions.paint(this);
    // 已经落盘的回合从实时区移除，避免同一回合出现两次。
    for (const [id, node] of this.nodes) {
      if (!this.items.has(id) || this.replayOmitted.has(id)) { node.remove(); this.nodes.delete(id); }
    }
    let next = SdkUI.skipOperationRecords(this.live.firstChild);
    for (const item of this.items.values()) {
      if (!this.nodes.has(item.id) && !this.replayOmitted.has(item.id)) this.paintItem(item);
      const node = this.nodes.get(item.id);
      if (!node) continue;
      if (node !== next) this.live.insertBefore(node, next);
      next = SdkUI.skipOperationRecords(node.nextSibling);
    }
    SdkUI.groupTools(this);
    SdkUI.syncAssistantBubbles(this);
    if (this.summary) this.paintStatus();
  },

  // ---------------------------------------------------------------- 事件

  cancelSnapshotBuild() {
    clearTimeout(this.snapshotBuild?.timer);
    clearTimeout(this.eventDrain?.timer);
    this.snapshotBuild = null;
    this.eventDrain = null;
  },

  drainSnapshotEvents(job) {
    if (!job.events.length) return;
    this.eventDrain = job;
    const drain = () => {
      if (this.eventDrain !== job || !this.current(job.generation) || this.snapshotBuild) return;
      const start = performance.now();
      let count = 0;
      while (job.read < job.events.length && count++ < 32 && performance.now() - start < 8) {
        const event = job.events[job.read++];
        if (event.snapshot) this.applySnapshot(event.snapshot, true);
        else this.applyEvent(event.method, event.raw, true);
        if (this.eventDrain !== job || this.snapshotBuild) return;
      }
      if (job.read < job.events.length) job.timer = setTimeout(drain, 0);
      else this.eventDrain = null;
    };
    job.timer = setTimeout(drain, 0);
  },

  applySnapshot(raw, queued = false) {
    const backlog = this.eventDrain || this.snapshotBuild;
    if (!queued && backlog) { backlog.events.push({snapshot: raw}); return; }
    const items = raw.items || [];
    if (items.length < 80) { this.applySnapshotNow(raw); return; }
    const job = {generation: this.generation, index: 0, nodes: new Map(), events: [], timer: 0};
    this.snapshotBuild = job;
    const prepare = () => {
      if (this.snapshotBuild !== job || !this.current(job.generation)) return;
      measureBrowserWork('codex.prepare', () => {
        const start = performance.now();
        do {
          const item = items[job.index++];
          let message = item.questions?.length ? null : itemMessage(item);
          if (message) {
            message = SdkUI.messageTime(this, {...message, id: item.id, turn_id: raw.turn?.id,
              ts: item.ts || item.timestamp, received_at: item.received_at, status: item.status});
            job.nodes.set(item, {node: msgNode(message), ts: message.ts});
          }
        } while (job.index < items.length && performance.now() - start < 8);
      });
      if (job.index < items.length) { job.timer = setTimeout(prepare, 0); return; }
      this.snapshotBuild = null;
      this.preparedItems = job.nodes;
      try { measureBrowserWork('codex.commit', () => this.applySnapshotNow(raw)); }
      finally { this.preparedItems = null; }
      const backlog = this.eventDrain || {events: job.events, read: 0, generation: job.generation};
      this.drainSnapshotEvents(backlog);
    };
    job.timer = setTimeout(prepare, 0);
  },

  applySnapshotNow(raw) {
    this.cancelStreamPaint();
    const stick = this.nearBottom();
    SdkUI.ungroupTools(this);
    this.setConnected(true);
    // The SDK may attach between two identical global live snapshots.
    // Reconcile ownership on this connection's snapshot as well.
    queueUiChange({live: true});
    this.summary = raw.summary || {};
    this.updateBackgroundTasks(raw.background_commands === undefined ? this.summary : raw);
    void CodexSdkGoal.load(this);
    this.seedGauges();
    this.turn = raw.turn || null;
    this.items = new Map((raw.items || []).map(item => [item.id, item]));
    const toolStates = new Map([...this.nodes].map(([id, node]) => [id, ConversationUI.toolState(node)]));
    this.live.replaceChildren();
    this.nodes.clear();
    this.requests = new Map((raw.requests || []).map(request => [request.key, request]));
    for (const request of this.requests.values()) this.paintRequest(request);
    CodexSdkQuestions.paint(this);
    this.replayOmitted = new Set();
    if (this.historyData) this.paintHistory();
    else for (const item of this.items.values()) this.paintItem(item);
    SdkUI.groupTools(this);
    SdkUI.syncAssistantBubbles(this);
    for (const [id, node] of this.nodes) ConversationUI.restoreToolState(node, toolStates.get(id));
    this.paintPickers();
    CodexSdkActions.paint(this);
    CodexSdkControls.paint(this);
    this.paintStatus();
    this.paintQueue();
    if (this.preparedItems) {
      paintSyntax(this.live); renderFormulae(this.live);
      schedulePreviewTails();
    }
    if (stick) this.scrollBottom();
  },

  applyEvent(method, raw, queued = false) {
    const backlog = this.eventDrain || this.snapshotBuild;
    if (!queued && backlog) {
      if (method === 'bridge/stopped' || method === 'bridge/reset') this.cancelSnapshotBuild();
      else { backlog.events.push({method, raw}); return; }
    }
    // Reduce every token in order, but do not lay out the whole pane for each
    // SSE packet. Raw reasoning is not displayed at all. Lifecycle/request
    // events flush preceding text before changing its turn or item identity.
    if (['item/agentMessage/delta', 'item/plan/delta', 'item/commandExecution/outputDelta',
      'item/reasoning/summaryTextDelta', 'item/reasoning/textDelta'].includes(method)) {
      const retrying = !!this.summary?.retry_error;
      this.streamStatusDirty ||= retrying;
      if (this.summary) this.summary.retry_error = null;
      const target = this.items.get(raw.itemId);
      if (target && method !== 'item/reasoning/textDelta') {
        if (method === 'item/reasoning/summaryTextDelta') {
          const parts = Array.isArray(target.summary) ? target.summary : (target.summary = []);
          const index = raw.summaryIndex || 0;
          while (parts.length <= index) parts.push('');
          parts[index] += raw.delta || '';
        } else if (method === 'item/commandExecution/outputDelta') {
          const chunk = raw.delta || '';
          target.aggregatedOutput = (target.aggregatedOutput || '') + chunk;
          this.streamOutputDeltas.set(target.id, (this.streamOutputDeltas.get(target.id) || '') + chunk);
        } else {
          target.text = (target.text || '') + (raw.delta || '');
        }
        this.streamItems.add(target.id);
      }
      if ((this.streamItems.size || retrying) && !this.streamTimer)
        this.streamTimer = setTimeout(() => measureBrowserWork('codex.stream',
          () => this.flushStreamPaint(), {items: this.streamItems.size}), 32);
      return;
    }
    this.flushStreamPaint();
    if (method === 'bridge/stopped') {
      SdkView.stopped(this.uid, this.agent);
      return;
    }
    if (method === 'bridge/reset') {
      this.sdkCursor = null;
      this.updateBackgroundTasks({});
      this.reconnecting ||= this.connected;
      this.setConnected(false);
      queueUiChange({live: true});
      this.setNotice(this.reconnecting ? '重连中' : '载入中', 'connecting');
      this.es?.close();
      this.scheduleReconnect();
      return;
    }
    // Do not move a disclosure away from the pointer between press and release.
    const stick = this.nearBottom() && !this.box?.querySelector('.more:active');
    switch (method) {
      case 'bridge/backgroundCommands':
        this.updateBackgroundTasks(raw);
        return;
      case 'bridge/capacityRetry':
        if (this.summary) this.summary.capacity_retry = raw.delay_seconds ? raw : null;
        this.paintStatus();
        return;
      case 'bridge/queue':
        if (this.summary) { this.summary.queue = raw.queue; this.summary.accepted = raw.accepted; }
        this.paintQueue();
        CodexSdkQuestions.paint(this);
        CodexSdkActions.paint(this);
        CodexSdkControls.paint(this);
        this.paintStatus();
        if (stick) this.scrollBottom();
        return;
      case 'thread/resumed':
        this.summary = raw.summary || this.summary;
        this.paintPickers();
        CodexSdkActions.paint(this);
        CodexSdkControls.paint(this);
        this.paintStatus();
        return;
      case 'thread/status/changed':
        if (this.summary) this.summary.status = raw.status;
        CodexSdkActions.paint(this);
        CodexSdkControls.paint(this);
        this.paintStatus();
        return;
      case 'thread/goal/updated':
        CodexSdkGoal.updated(this, raw.goal);
        CodexSdkActions.paint(this);
        CodexSdkControls.paint(this);
        this.paintStatus();
        return;
      case 'thread/goal/cleared':
        CodexSdkGoal.updated(this, null);
        CodexSdkActions.paint(this);
        CodexSdkControls.paint(this);
        this.paintStatus();
        return;
      case 'thread/settings/updated':
        if (this.summary) this.summary.settings = raw.threadSettings;
        this.paintPickers();
        CodexSdkActions.paint(this);
        CodexSdkControls.paint(this);
        this.paintStatus();
        return;
      case 'thread/name/updated':
        if (this.summary?.resume?.thread) this.summary.resume.thread.name = raw.threadName;
        void loadSessions(true, true);
        return;
      case 'thread/tokenUsage/updated':
        if (this.summary) this.summary.usage = raw.tokenUsage;
        this.paintStatus();
        return;
      case 'account/rateLimits/updated':
        // Inference notifications can keep a previous plan's quota scale even
        // when their reset window matches the current account. Both increases
        // and decreases must be confirmed; receipt time is not measurement time.
        // Do not broadcast these sparse, unversioned measurements as snapshots.
        if (raw.rateLimits && !this.limitsRetryTimer) void this.loadLimits();
        return;
      case 'error':
        if (this.summary) {
          this.summary.retry_error = raw.willRetry === true ? raw.error : null;
          this.summary.last_error = raw.willRetry === true ? null : raw.error;
        }
        if (raw.willRetry !== true && raw.error?.message) this.setFeedback(`执行失败：${raw.error.message}`, true);
        this.paintStatus();
        return;
    }
    const item = raw.item;
    if (method === 'item/started' || method === 'item/completed') {
      if (item) {
        item.sdk_active = method === 'item/started';
        item.sdk_turn_id ??= raw.turnId;
        if (item.type === 'contextCompaction')
          item.status = method === 'item/started' ? 'inProgress' : 'completed';
      }
      const old = item?.id ? this.nodes.get(item.id) : null;
      const preview = !item?.id || this.replayOmitted?.has(item.id) || item.questions?.length ? null : itemMessage(item);
      if (!old || (preview && old.dataset.role === preview.role
          && (old._updateMessage || item.type === 'commandExecution'))) {
        if (this.summary) this.summary.retry_error = null;
        if (item?.id) {
          this.streamOutputDeltas.delete(item.id);
          this.items.set(item.id, item);
          if (preview) {
            const firstRequest = this.live.querySelector(':scope > .sdk-request');
            const tail = firstRequest ? firstRequest.previousElementSibling : this.live.lastElementChild;
            const group = !old && isGroupableTool(preview) && tail?.classList.contains('sdk-tool-group')
              ? tail : null;
            this.paintItem(item, false, group);
            const node = this.nodes.get(item.id);
            if (!old && !group) SdkUI.appendLiveTool(this, node);
            if (node && S.term && SEARCH_ROLES.has(node.dataset.role)) markMatches(node);
            if (S.term) updateMatchNav();
          }
        }
        if (preview?.role === 'user' || (!old && preview?.role === 'assistant')) SdkUI.syncAssistantBubbles(this);
        if (preview?.role === 'user') SdkUI.scheduleOperationLog(this);
        if (item?.type === 'userMessage' || item?.questions?.length) CodexSdkQuestions.paint(this);
        this.paintStatus();
        if (stick) this.scrollBottom();
        return;
      }
    }
    if (!['turn/started', 'turn/completed', 'thread/reverted', 'item/started', 'item/completed',
          'serverRequest/resolved'].includes(method) && !SDK_REQUEST_METHODS.has(method)) {
      return;
    }
    SdkUI.ungroupTools(this);
    switch (method) {
      case 'turn/started':
        this.turn = raw.turn; this.items.clear(); this.streamOutputDeltas.clear(); this.replayOmitted = new Set();
        if (this.summary) { this.summary.last_error = null; this.summary.retry_error = null; this.summary.last_turn = null; }
        break;
      case 'turn/completed':
        this.turn = null; this.items.clear(); this.streamOutputDeltas.clear();
        if (this.summary) {
          this.summary.last_turn = {id: raw.turn?.id, status: raw.turn?.status};
          this.summary.retry_error = null;
          if (raw.turn?.status === 'completed') this.summary.last_error = null;
        }
        if (raw.turn?.status === 'failed' && raw.turn.error) {
          if (this.summary) this.summary.last_error = raw.turn.error;
          if (raw.turn.error.message) this.setFeedback(`执行失败：${raw.turn.error.message}`, true);
        }
        this.scheduleHistory();
        this.loadLimits();
        break;
      case 'thread/reverted':
        this.turn = null; this.items.clear(); this.streamOutputDeltas.clear(); this.requests.clear(); this.nodes.clear();
        this.live.replaceChildren();
        if (this.summary) { this.summary.usage = null; this.summary.last_error = null; this.summary.retry_error = null; this.summary.last_turn = null; }
        this.refreshHistory(this.generation, true);
        break;
      case 'item/started': case 'item/completed':
        if (this.summary) this.summary.retry_error = null;
        if (item?.id) { this.streamOutputDeltas.delete(item.id); this.items.set(item.id, item); this.paintItem(item); }
        break;
      case 'serverRequest/resolved': {
        const key = JSON.stringify(raw.requestId);
        this.requests.delete(key);
        this.live.querySelector(`[data-sdk-request="${CSS.escape(key)}"]`)?.remove();
        break;
      }
      default:
        if (SDK_REQUEST_METHODS.has(method)) {
          const request = {key: raw.key, method, params: raw.params || {}};
          this.requests.set(request.key, request);
          this.paintRequest(request);
        }
    }
    CodexSdkQuestions.paint(this);
    SdkUI.groupTools(this);
    SdkUI.syncAssistantBubbles(this);
    CodexSdkActions.paint(this);
    CodexSdkControls.paint(this);
    this.paintStatus();
    if (stick) this.scrollBottom();
  },

  cancelStreamPaint() {
    clearTimeout(this.streamTimer);
    this.streamTimer = 0;
    this.streamItems.clear();
    this.streamOutputDeltas.clear();
    this.streamStatusDirty = false;
  },

  flushStreamPaint() {
    if (!this.streamTimer) return;
    clearTimeout(this.streamTimer);
    this.streamTimer = 0;
    if (!this.pane) { this.streamItems.clear(); this.streamOutputDeltas.clear(); return; }
    const stick = this.nearBottom() && !this.box?.querySelector('.more:active');
    const groups = new Set();
    let mountedChanged = false, searchMarked = false;
    for (const id of this.streamItems) {
      const item = this.items.get(id);
      const before = this.nodes.get(id);
      const group = before?.closest('.sdk-tool-group');
      if (group && !before._sdkCommand) groups.add(group);
      if (item) this.paintItem(item, true);
      else this.streamOutputDeltas.delete(id);
      const node = this.nodes.get(id);
      if (group && node?._sdkCommand && !group._updateExternalTool?.(node, node._sdkToolMessage))
        groups.add(group);
      if (Boolean(before) !== Boolean(node)) mountedChanged = true;
      if (node && S.term && SEARCH_ROLES.has(node.dataset.role)) { markMatches(node); searchMarked = true; }
    }
    this.streamItems.clear();
    this.streamOutputDeltas.clear();
    // Text/output deltas do not change membership, requests, actions or usage.
    // Update only affected summaries; leave unrelated tools and the composer in place.
    for (const group of groups) {
      group._toolItems = [...group.querySelectorAll(':scope > [data-sdk-item]')].map(node => node._sdkToolMessage);
      group._refreshToolTail?.();
    }
    if (mountedChanged) ConversationUI.refreshToolTails(this.box);
    if (S.term && (searchMarked || mountedChanged)) updateMatchNav();
    if (this.streamStatusDirty) this.paintStatus();
    else if (this.notice.dataset.turnProgress && this.turn)
      this.setTurnProgress(sdkTurnProgress(this.turn, this.items.values()));
    this.streamStatusDirty = false;
    if (stick) this.scrollBottom();
  },

  // ---------------------------------------------------------------- 渲染
  paintItem(item, appended = false, appendGroup = null) {
    const streamDelta = appended ? this.streamOutputDeltas.get(item.id) : undefined;
    this.streamOutputDeltas.delete(item.id);
    let message = this.replayOmitted?.has(item.id) || item.questions?.length ? null : itemMessage(item);
    const old = this.nodes.get(item.id);
    if (!message) { old?.remove(); this.nodes.delete(item.id); return; }
    message = SdkUI.messageTime(this, {...message, id: item.id, turn_id: this.turn?.id,
      ts: item.ts || item.timestamp, received_at: item.received_at});
    let firstInput;
    if (message.role === 'user' && this.turn?.id) {
      // Recovery can report the earlier inputs on the turn before the
      // browser sees new live items. Keep their native order.
      const isInput = candidate => candidate.type === 'userMessage';
      firstInput = this.turn.items?.find(isInput) || [...this.items.values()].find(isInput);
    }
    const decoratedMessage = {...message, codex_turn_start: firstInput?.id === item.id};
    if (old?._updateMessage && old.dataset.role === message.role) {
      old._updateMessage(message);
      old._sdkMessage = decoratedMessage;
      return;
    }
    message.status = item.status;
    if (old && item.type === 'commandExecution' && updateCommandOutput(old, message, appended, streamDelta)) {
      old._updateMessageHeader?.(message);
      old._sdkMessage = decoratedMessage;
      old._sdkToolMessage = message;
      old._toolItems = [message];
      if (!appended) old.parentElement?._updateExternalTool?.(old, message);
      return;
    }
    const toolState = TOOL_ROLES.has(message.role) ? ConversationUI.toolState(old) : null;
    const ready = this.preparedItems?.get(item);
    const node = ready && ready.ts === message.ts ? ready.node : msgNode(message);
    node.dataset.sdkItem = item.id;
    node._sdkCommand = item.type === 'commandExecution';
    node._sdkMessage = decoratedMessage;
    node._sdkToolMessage = message;
    CodexSdkActions.decorate(this, node, decoratedMessage);
    if (item.status === 'inProgress' && TOOL_ROLES.has(message.role)) {
      const status = node.querySelector('.tool-status') || el('div', 'tool-status');
      status.textContent = '运行中…';
      if (!status.parentElement) node.querySelector('.tool-entry')?.append(status);
    }
    if (old) old.replaceWith(node);
    else if (appendGroup) appendGroup._appendExternalTool(node);
    else {
      // Match history reconciliation: live items precede all pending cards.
      const firstRequest = this.live.querySelector(':scope > .sdk-request');
      this.live.insertBefore(node, firstRequest);
    }
    ConversationUI.restoreToolState(node, toolState);
    if (old && node._sdkCommand) {
      node._sdkToolIndex = old._sdkToolIndex;
      if (!appended) node.parentElement?._updateExternalTool?.(node, message);
    }
    this.nodes.set(item.id, node);
  },

  paintRequest(request) {
    const old = this.live.querySelector(`[data-sdk-request="${CSS.escape(request.key)}"]`);
    const card = requestCard(request, result => this.answer(request, result, card));
    card.dataset.sdkRequest = request.key;
    if (old) old.replaceWith(card); else this.live.append(card);
  },

  paintStatus() {
    if (!this.pane) return;
    paintSelectedAgentStatus(this.uid, this.agent);
    if (this.stopped) {
      SdkUI.paintBackgroundStatus(this.notice);
      this.pane.querySelector('#sdk-send').disabled = true;
      this.pane.querySelector('#sdk-stop').hidden = true;
      this.setNotice('会话已停止；重新打开 SDK 可继续。', 'idle', true);
      return;
    }
    const active = !!this.turn;
    const background = !this.agent && sessionBackgroundWorking(this.uid, !active);
    SdkUI.paintBackgroundStatus(this.notice, background ? '后台运行' : '',
      active || this.summary?.capacity_retry ? '仍有后台任务或子代理运行。'
        : '主回合已结束，仍有后台任务或子代理运行。可以发送新消息。');
    const stop = this.pane.querySelector('#sdk-stop');
    const stopTarget = this.turn?.id || this.summary?.capacity_retry?.retry_at || null;
    stop.hidden = !active && !this.summary?.capacity_retry;
    if (this.stopRequest && (stop.hidden || this.stopRequest.target !== stopTarget)) this.stopRequest = null;
    stop.disabled = !this.connected || !!this.stopRequest;
    if (this.reconnecting) { this.setNotice('重连中', 'connecting'); return; }
    const send = this.pane.querySelector('#sdk-send');
    sdkSyncSettings(this);
    SdkUI.setSendButtonMode(send, active ? 'queue' : 'send');
    send.title = active ? '当前回合结束后发送；排队消息可撤销或立即引导；Ctrl+Enter 直接引导' : '开始新回合';
    SdkUI.paintSend(this);
    this.paintQueue();
    this.paintGauges();
    if (this.stopRequest) {
      this.setNotice(this.stopRequest.accepted ? '正在停止\n等待原生确认当前回合结束。若久无响应，可在标题栏停止 SDK 模式。' : '正在请求停止', 'waiting');
      return;
    }
    const status = this.summary?.status || {};
    const observed = observedConversationActivity(this.historyData?.activity, this.uid, this.agent);
    // Idle describes the daemon's availability, not the preceding turn's
    // outcome. Prefer an observed native completion over older disk history.
    const previous = this.summary?.last_turn ? this.summary.last_turn.status
      : SdkUI.recordedTurnOutcome(this, observed.activity, {idle: status.type === 'idle'});
    const interrupted = !active && ['interrupted', 'incomplete'].includes(previous);
    const compact = [...this.items.values()].findLast(item => item.type === 'contextCompaction');
    const parts = [];
    let kind = 'ready';
    const nativeError = !active && status.type === 'systemError'
      && this.historyData?.activity?.state === 'failed'
      ? this.historyData.activity.error : null;
    const lastError = this.summary?.last_error?.message;
    const errorText = (active || status.type === 'systemError' ? lastError : null) || nativeError;
    const capacityRetry = this.summary?.capacity_retry;
    if (capacityRetry) {
      parts.push(`正在重试，${capacityRetry.delay_seconds} 秒后自动重试（${new Date(capacityRetry.retry_at).toLocaleTimeString()}）；可停止重试。${capacityRetry.error?.message || ''}`);
      kind = 'retrying';
    }
    else if (errorText) { parts.push(`错误：${errorText}`); kind = 'blocked'; }
    else if (this.summary?.retry_error?.message) { parts.push(`正在重试：${this.summary.retry_error.message}`); kind = 'retrying'; }
    if (!parts.length) {
      if (status.type === 'systemError') { parts.push('系统错误'); kind = 'blocked'; }
      else if (status.activeFlags?.includes('waitingOnApproval')) { parts.push('待批准'); kind = 'waiting'; }
      else if (status.activeFlags?.includes('waitingOnUserInput')) { parts.push('待回答'); kind = 'waiting'; }
      else if (compact?.status === 'inProgress') { parts.push('压缩中'); kind = 'maintenance'; }
      else if (active) {
        if (this.connected) { this.setTurnProgress(sdkTurnProgress(this.turn, this.items.values())); return; }
        parts.push('处理中'); kind = 'working';
      }
      else if (interrupted) {
        const reason = observed.activity?.state === 'aborted' ? observed.activity.reason
          : previous === 'incomplete' ? 'SDK 已空闲，原生回合未写入结束事件' : '';
        parts.push('就绪\n上一回合已中断' + (reason ? '：' + reason : ''));
      }
      else if (lastError) parts.push(`就绪\n上一回合失败：${lastError}`);
      else parts.push('就绪');
    }
    this.setNotice(parts.join(' '), kind);
  },

  // ---------------------------------------------------------------- 操作
  paintQueue() {
    const holder = this.pane?.querySelector('.sdk-queue');
    if (!holder) return;
    // Status/usage deltas must not replace the button between pointerdown/up.
    const contents = JSON.stringify([!!this.turn, this.summary?.queue || [], this.summary?.accepted || []]);
    if (holder._sdkQueueBusy || holder._sdkQueueContents === contents) return;
    holder._sdkQueueContents = contents;
    const expanded = new Set([...holder.querySelectorAll('details[open]')].map(node => node.dataset.receiptId));
    holder.replaceChildren();
    for (const item of this.summary?.accepted || []) {
      if (item.receipt_dismissed) continue;
      const ended = ['completed', 'interrupted', 'failed'].includes(item.turn_status);
      const state = ended
        ? `${item.turn_status === 'interrupted' ? '回合已中断' : '回合已结束'}，未见输入记录`
        : '已发送，等待原生记录';
      const {card, actions} = ConversationUI.queuedMessage(item.text, state,
        {uid: this.uid, agent: this.agent, className: 'sdk-accepted'});
      card.dataset.receiptId = item.id;
      if (!ended) { holder.append(card); continue; }
      // A terminal turn cannot keep an unconsumed receipt in a waiting state.
      // Retain the evidence in the existing disclosure/queue styles.
      const details = el('details', 'event-details');
      details.dataset.receiptId = item.id;
      details.open = expanded.has(item.id);
      details.append(el('summary', '', state), card);
      const dismiss = el('button', 'queued-send-dismiss', '移除提示');
      dismiss.type = 'button';
      dismiss.title = '保留投递回执，不重新发送消息';
      dismiss.onclick = async () => {
        const generation = this.generation;
        holder._sdkQueueBusy = true; dismiss.disabled = true;
        try { await this.request('api/codex-sdk/queue', {uid: this.uid, id: item.id, action: 'dismiss'}); }
        catch (error) { if (this.current(generation)) this.setFeedback(`移除提示失败：${error.message}`, true); }
        finally {
          holder._sdkQueueBusy = false; holder._sdkQueueContents = null;
          if (this.current(generation)) this.paintQueue();
        }
      };
      actions.append(dismiss);
      holder.append(details);
    }
    for (const item of this.summary?.queue || []) {
      const state = item.state === 'failed' ? (item.error || '发送失败') : item.state === 'sending' ? '正在发送…' : '已排队，当前回合结束后发送';
      const {card, foot, actions: controls} = ConversationUI.queuedMessage(item.text, state,
        {uid: this.uid, agent: this.agent, className: 'sdk-queued'});
      card.dataset.queueId = item.id;
      for (const [action, label] of [['cancel', '撤销'], ...(item.state === 'queued' ? [['edit', '撤回编辑']] : []), [item.state === 'failed' ? 'retry' : 'steer', item.state === 'failed' ? (item.direct_steer ? '重试引导' : '重试') : '立即引导']]) {
        const button = document.createElement('button');
        button.type = 'button'; button.className = 'queued-send-dismiss';
        button.dataset.queueAction = action; button.textContent = label;
        button.title = action === 'steer' ? '将这条消息立即引导到正在进行的回合（steer）' : label;
        button.disabled = item.state === 'sending' || ((action === 'steer' || (action === 'retry' && item.direct_steer)) && !this.turn);
        button.onclick = async () => {
          const generation = this.generation;
          holder._sdkQueueBusy = true;
          for (const node of foot.querySelectorAll('button')) node.disabled = true;
          try {
            if (action === 'edit') await CodexSdkCompose.recall(this, item.text,
              () => this.request('api/codex-sdk/queue', {uid: this.uid, id: item.id, action: 'cancel'}));
            else await this.request('api/codex-sdk/queue', {uid: this.uid, id: item.id, action});
            if (action === 'cancel' && this.current(generation)) {
              const state = CodexSdkCompose.states.get(this), holder = state?.draft || state;
              if (holder?.sdkSubmission?.id === item.id) {
                delete holder.sdkSubmission;
                if (state.draft) void persistComposerDraft(this.uid);
              }
            }
          }
          catch (error) { if (this.current(generation)) this.setFeedback(`队列操作失败：${error.message}`, true); }
          finally {
            holder._sdkQueueBusy = false;
            holder._sdkQueueContents = null;
            if (this.current(generation)) this.paintQueue();
          }
        };
        controls.append(button);
      }
      holder.append(card);
    }
  },

  async send(operation = 'turn') {
    const input = this.input;
    if (!input || !this.pane) return;
    const expectedTurn = this.turn?.id, steer = operation === 'steer' && !!expectedTurn;
    const generation = this.generation;
    const button = this.pane.querySelector('#sdk-send');
    if (button.disabled) { this.setFeedback(SdkUI.sendUnavailable(this), false, true); return; }
    this.setFeedback('');
    button.disabled = true;
    button.setAttribute('aria-busy', 'true');
    let steerRequest, steerOutcome;
    const auditUid=this.uid;
    try {
      const payload = await CodexSdkCompose.collect(this);
      if (!payload || !this.current(generation)) return;
      const text = payload.text;
      if (!steer && await this.command(text)) {
        return;
      }
      // A leading slash can be part of a path or ordinary prose.
      if (!steer && /^\/[a-z][a-z0-9_-]*(?:\s|$)/i.test(text)) {
        this.setFeedback('不支持的命令。输入 /help 查看可用命令；草稿已保留。', true);
        return;
      }
      const request_id = await CodexSdkCompose.submission(payload, null, null, this.agent, steer ? 'steer' : undefined);
      if(steer)steerRequest=request_id;
      if(steer)browserAuditEvent('sdk.steer.requested',{source:'codex'},{uid:payload.uid,requestId:request_id});
      const response = await this.request('api/codex-sdk/turn', {
        uid: payload.uid, text, attachments: payload.attachments, quotes: payload.quotes,
        request_id, ...(steer ? {expected_turn_id:expectedTurn} : {}),
      });
      if(steer)steerOutcome=response.raw?.accepted ? 'native_received' : 'unconfirmed';
      if (!await CodexSdkCompose.accepted(this, payload, response, request_id)) return;
      if(steer && response.raw?.accepted !== true)throw new Error(response.raw?.error || '原生尚未确认接收引导，请核对投递记录。');
      await CodexSdkCompose.sent(this, payload);
    } catch (error) {
      if (this.current(generation)) this.setFeedback(`发送失败：${error.message}`, true);
    } finally {
      if(steerRequest)browserAuditEvent('sdk.steer.finished',{source:'codex',outcome:steerOutcome || 'unconfirmed'},{uid:auditUid,requestId:steerRequest});
      if (this.current(generation)) CodexSdkCompose.failed(this);
      button.disabled = false;
      button.removeAttribute('aria-busy');
      if (this.current(generation)) sdkSyncSettings(this);
    }
  },

  async command(text) {
    if (await CodexSdkActions.command(this, text) || await CodexSdkControls.command(this, text)) return true;
    const match = text.trimEnd().match(/^\/(help|model|effort|status|stop|new)(?:\s+([\s\S]*))?$/);
    if (!match) return false;
    const [, command, value] = match;
    switch (command) {
      case 'help': this.setNotice('可用命令：/model [模型]、/effort [强度]、/plan、/default、/permissions、/shell 命令（或 !命令）、/rename [名称]、/goal（目标设置）、/goal resume、/goal pause、/goal clear、/fork、/revert、/compact、/review、/status、/stop、/new。'); break;
      case 'model': case 'effort': {
        const select = this.pane.querySelector(`#sdk-${command}`);
        if (value) {
          if (![...select.options].some(option => option.value === value)) throw new Error(`${command === 'model' ? '模型' : '推理强度'}不在可选列表中`);
          await CodexSdkControls.settings(this, {[command]:value});
        } else select.focus();
        break;
      }
      case 'status': this.setNotice(`模型：${this.summary?.settings?.model || '未返回'}；推理强度：${this.summary?.settings?.effort || '未返回'}；${this.turn ? '运行中' : '空闲'}`); break;
      case 'stop': await this.interrupt(); break;
      case 'new': document.querySelector('#new-session')?.click(); break;
    }
    if (this.input?.value === text) { this.input.value = ''; this.fitInput(); CodexSdkCompose.input(this); }
    return true;
  },

  async interrupt() {
    const generation = this.generation;
    const stop = this.pane.querySelector('#sdk-stop');
    if (stop.hidden || stop.disabled) return;
    const request = {target: this.turn?.id || this.summary?.capacity_retry?.retry_at || null, accepted: false};
    this.setFeedback('');
    this.stopRequest = request;
    this.paintStatus();
    try {
      await this.request('api/codex-sdk/interrupt', {uid: this.uid});
      if (this.current(generation) && this.stopRequest === request) {
        request.accepted = true;
        this.paintStatus();
      }
    } catch (error) {
      if (this.current(generation) && this.stopRequest === request) {
        this.stopRequest = null;
        this.paintStatus();
        this.setFeedback(`中断失败：${error.message}`, true);
      }
    }
  },

  async answer(request, result, card) {
    const generation = this.generation;
    card.querySelectorAll('button, input, textarea').forEach(control => { control.disabled = true; });
    try {
      await this.request('api/codex-sdk/respond', {uid: this.uid, key: request.key, result});
      card.classList.add('sdk-answered');
    } catch (error) {
      if (this.current(generation)) {
        card.querySelectorAll('button, input, textarea').forEach(control => { control.disabled = false; });
        this.setFeedback(`回答失败：${error.message}`, true);
      }
    }
  },
};

const SDK_REQUEST_METHODS = new Set([
  'item/commandExecution/requestApproval', 'item/fileChange/requestApproval',
  'item/tool/requestUserInput', 'item/permissions/requestApproval', 'mcpServer/elicitation/request',
]);

function userMessageText(item) {
  return (item.content || []).map(part => {
    if (part.type === 'text') return part.text || '';
    if (part.type === 'image') return `[图片] ${part.url || ''}`;
    if (part.type === 'localImage') return `[图片] ${part.path || ''}`;
    if (part.type === 'skill' || part.type === 'mention') return '';
    return '';
  }).filter(Boolean).join('\n');
}

const SDK_JSON = value => typeof value === 'string' ? value : JSON.stringify(value ?? null, null, 2);

function sdkTurnProgress(turn, items) {
  const toolLabels = {
    commandExecution: 'Shell 命令', fileChange: '修改文件', mcpToolCall: 'MCP 工具',
    dynamicToolCall: '工具调用', collabAgentToolCall: '子代理工具', webSearch: '网页搜索',
    imageView: '查看图片', imageGeneration: '生成图片',
  };
  const tools = [];
  let thinking = false, replying = false, replies = 0, summaries = 0;
  for (const item of items) {
    if (item.sdk_turn_id && item.sdk_turn_id !== turn.id) continue;
    const active = (item.sdk_active ?? item.status === 'inProgress')
      && !['completed', 'failed', 'declined', 'interrupted', 'cancelled', 'canceled'].includes(item.status);
    if (item.type === 'reasoning') {
      thinking ||= active;
      for (const part of item.summary || []) {
        if (part && !/^\s*$/.test(part)) summaries += SdkUI.characterCount(part);
      }
    } else if (item.type === 'agentMessage' && item.phase !== 'commentary' && item.text && !/^\s*$/.test(item.text)) {
      replying ||= active;
      replies += SdkUI.characterCount(item.text);
    } else if (active && Object.hasOwn(toolLabels, item.type)) {
      tools.push(item.tool || toolLabels[item.type]);
    }
  }
  const label = replying ? '生成回复' : tools.length ? '执行工具' : thinking ? '思考中' : '处理中';
  return {label, tools, replies, summaries, started: Date.parse(turn.ts || turn.received_at)};
}

/** app-server ThreadItem → 消息模式的消息对象，由同一个 msgNode 渲染。 */

function itemMessage(item) {
  const done = ['completed', 'failed', 'declined'].includes(item.status);
  const failed = item.status === 'failed' || item.status === 'declined';
  switch (item.type) {
    case 'userMessage': return {role: 'user', text: userMessageText(item)};
    case 'agentMessage': return item.text ? {role: 'assistant', text: item.text, phase: item.phase} : null;
    case 'plan': return item.text ? {role: 'assistant', text: item.text} : null;
    case 'reasoning': {
      const text = (item.summary || []).filter(part => part?.trim()).join('\n\n');
      return text ? {role: 'thinking', text} : null;
    }
    case 'commandExecution': {
      const command = item.commandActions?.[0]?.command || item.command || '';
      const output = item.aggregatedOutput || '';
      return {role: 'tool', name: 'shell', streamOutput: !done, summary: `$ ${command}`, text: item.command || command,
        result: done || output ? {role: 'tool_result', text: output, exit_code: item.exitCode ?? undefined,
          duration_s: item.durationMs != null ? item.durationMs / 1000 : undefined,
          error: failed || (item.exitCode != null && item.exitCode !== 0)} : null};
    }
    case 'fileChange': {
      const changes = item.changes || [];
      const kind = change => typeof change.kind === 'string' ? change.kind : change.kind?.type || '';
      return {role: 'tool', name: 'apply_patch', summary: `修改 ${changes.length} 个文件`,
        text: changes.map(change => `${kind(change)} ${change.path}`.trim()).join('\n'),
        result: done ? {role: 'tool_result', text: changes.map(change => change.diff || '').join('\n'),
          error: failed} : null};
    }
    case 'mcpToolCall':
      return {role: 'tool', name: `${item.server}.${item.tool}`, summary: `${item.server} · ${item.tool}`,
        text: SDK_JSON(item.arguments),
        result: done ? {role: 'tool_result', text: item.error ? SDK_JSON(item.error) : SDK_JSON(item.result),
          error: !!item.error || failed} : null};
    case 'dynamicToolCall':
      return {role: 'tool', name: item.tool, summary: item.tool, text: SDK_JSON(item.arguments),
        result: done ? {role: 'tool_result', text: SDK_JSON(item.contentItems), error: item.success === false || failed} : null};
    case 'collabAgentToolCall':
      return {role: 'tool', name: item.tool, summary: `${item.tool}${item.prompt ? ' · ' + item.prompt : ''}`,
        text: SDK_JSON(item), result: done || item.status === 'interrupted'
          ? {role: 'tool_result', text: SDK_JSON(item.agentsStates || {}), error: failed || item.status === 'interrupted'} : null};
    case 'webSearch':
      return {role: 'tool', name: 'web_search', summary: `搜索 ${item.query || item.action?.query || item.action?.url || ''}`,
        text: SDK_JSON(item.action || item.query)};
    case 'imageView': return {role: 'tool', name: 'view_image', summary: `查看图片 ${item.path || ''}`, text: item.path || ''};
    case 'enteredReviewMode': return {role: 'assistant', text: `开始审查：${item.review || ''}`};
    case 'exitedReviewMode': return item.review ? {role: 'assistant', text: item.review} : null;
    case 'contextCompaction': return item.status === 'completed' || item.completedAtMs > 0
      ? {role: 'event', event_kind: 'compact', counted: false, text: '已压缩'} : null;
    case 'functionCallOutput':
      return {role: 'tool_result', name: item.name, text: SDK_JSON(item.output)};
    default: return {role: 'tool', name: item.type, summary: item.type, text: SDK_JSON(item)};
  }
}

const SDK_DECISIONS = {
  accept: '批准', acceptForSession: '本会话内批准', decline: '拒绝', cancel: '拒绝并中断',
};

function sdkDecisionLabel(decision) {
  if (typeof decision === 'string') return SDK_DECISIONS[decision] || decision;
  if (decision?.acceptWithExecpolicyAmendment) return '批准并记住此命令';
  const network = decision?.applyNetworkPolicyAmendment?.network_policy_amendment;
  if (network) return `${network.action === 'deny' ? '始终拒绝' : '始终允许'} ${network.host}`;
  return JSON.stringify(decision);
}

/** 服务端请求的题卡：审批、提问、权限、MCP 表单。按钮回传原生结构。 */
function requestCard(request, submit) {
  const params = request.params || {};
  const card = document.createElement('div');
  card.className = 'msg sdk-request';
  card.dataset.role = 'question';
  const body = document.createElement('div');
  body.className = 'mb';
  card.append(body);
  const line = (text, cls = '') => {
    if (!text) return;
    const p = document.createElement('p');
    if (cls) p.className = cls;
    p.textContent = text;
    body.append(p);
  };
  const pre = text => {
    if (!text) return;
    const block = document.createElement('pre');
    block.textContent = text;
    body.append(block);
  };
  const actions = document.createElement('div');
  actions.className = 'sdk-request-actions';
  const button = (label, result, go = false) => {
    const b = document.createElement('button');
    b.type = 'button';
    b.className = 'btn' + (go ? ' go' : '');
    b.textContent = label;
    b.onclick = () => {
      const value = typeof result === 'function' ? result() : result;
      if (value != null) submit(value);
    };
    actions.append(b);
    return b;
  };
  switch (request.method) {
    case 'item/commandExecution/requestApproval': {
      const network = params.networkApprovalContext;
      line(network ? `需要批准网络访问：${network.protocol || ''} ${network.host || ''}` : '需要批准执行命令', 'sdk-request-title');
      if (!network) pre(params.command);
      line(params.cwd ? `目录：${params.cwd}` : '');
      line(params.reason);
      const decisions = params.availableDecisions || ['accept', 'acceptForSession', 'decline', 'cancel'];
      decisions.forEach((decision, index) => button(sdkDecisionLabel(decision), {decision}, index === 0));
      break;
    }
    case 'item/fileChange/requestApproval':
      line('需要批准文件修改', 'sdk-request-title');
      line(params.reason);
      line(params.grantRoot ? `授权目录：${params.grantRoot}` : '');
      ['accept', 'acceptForSession', 'decline', 'cancel']
        .forEach((decision, index) => button(SDK_DECISIONS[decision], {decision}, index === 0));
      break;
    case 'item/permissions/requestApproval':
      line('需要授予额外权限', 'sdk-request-title');
      line(params.reason);
      pre(SDK_JSON(params.permissions));
      button('授予（本回合）', {permissions: params.permissions || {}, scope: 'turn'}, true);
      button('授予（本会话）', {permissions: params.permissions || {}, scope: 'session'});
      button('拒绝', {permissions: {}, scope: 'turn'});
      break;
    case 'item/tool/requestUserInput': {
      line('Codex 需要你回答', 'sdk-request-title');
      const readers = SdkUI.appendQuestionFields(body, params.questions || [], {
        namePrefix: `sdk-q-${request.key}`,
        codex: true,
        formatAnswer(question, _index, {picked, typed}) {
          return [question.id, {answers: typed ? [typed] : picked.length ? [picked[0]] : []}];
        },
      });
      button('提交', () => ({answers: Object.fromEntries(readers.map(read => read()))}), true);
      break;
    }
    case 'mcpServer/elicitation/request': {
      line(`${params.serverName || 'MCP'} 请求确认`, 'sdk-request-title');
      line(params.message);
      if (params.url) {
        try {
          const url = new URL(params.url);
          if (['http:', 'https:'].includes(url.protocol)) {
            const link = document.createElement('a');
            link.href = url.href; link.target = '_blank'; link.rel = 'noopener noreferrer';
            link.textContent = params.url;
            body.append(link);
          }
        } catch {}
        button('已完成', {action: 'accept', content: null}, true);
      } else {
        pre(SDK_JSON(params.requestedSchema));
        const input = document.createElement('textarea');
        input.className = 'sdk-json';
        input.placeholder = '按上面的结构填写 JSON';
        input.value = '{}';
        body.append(input);
        const error = document.createElement('p');
        error.className = 'sdk-control-error'; error.setAttribute('role', 'alert'); error.hidden = true;
        body.append(error);
        button('提交', () => {
          try {
            const content = JSON.parse(input.value);
            error.hidden = true; input.removeAttribute('aria-invalid');
            return {action: 'accept', content};
          } catch (failure) {
            error.textContent = `JSON 格式无效：${failure.message}`; error.hidden = false;
            input.setAttribute('aria-invalid', 'true'); input.focus();
            return null;
          }
        }, true);
      }
      button('拒绝', {action: 'decline', content: null});
      button('取消', {action: 'cancel', content: null});
      break;
    }
    default:
      line(request.method);
      pre(SDK_JSON(params));
  }
  card.append(actions);
  return card;
}

// Async questions arrive as agentMessage.questions, not server requests. Their
// answer is an ordinary user message; explicit submission may steer a live turn.
const CodexSdkQuestions = {
  answered: new Set(),

  paint(view) {
    if (!view.live) return;
    const historyData = view.historyData || null;
    const messages = historyData?.messages || null;
    const length = messages?.length || 0;
    if (view._questionHistoryData !== historyData
        || view._questionHistoryMessages !== messages
        || view._questionHistoryLength !== length
        || view._questionHistoryEnd !== historyData?.end
        || view._questionHistoryPartial !== historyData?.partial
        || !view._questionHistoryBase) {
      const basePending = new Map();
      let baseLastUser = '';
      for (const message of messages || []) {
        if (message.role === 'user') { basePending.clear(); baseLastUser = String(message.text || '').trim(); }
        if (message.role !== 'tool' || !/(^|[._])request_user_input_async$/.test(message.name || '')) continue;
        try {
          const questions = JSON.parse(message.text).questions;
          if (questions?.length) basePending.set(message.call_id, questions);
        } catch (_) { /* A malformed historical tool call is still shown as a tool. */ }
      }
      view._questionHistoryData = historyData;
      view._questionHistoryMessages = messages;
      view._questionHistoryLength = length;
      view._questionHistoryEnd = historyData?.end;
      view._questionHistoryPartial = historyData?.partial;
      view._questionHistoryBase = {pending: basePending, lastUser: baseLastUser};
    }
    const pending = new Map(view._questionHistoryBase.pending);
    let lastUser = view._questionHistoryBase.lastUser;
    for (const item of view.items.values()) {
      if (item.type === 'userMessage') {
        const text = userMessageText(item).trim();
        if (text !== lastUser) pending.clear();
        lastUser = text;
      }
      if (item.type === 'agentMessage' && item.questions?.length) pending.set(item.id, item.questions);
    }
    const scope = JSON.stringify([view.uid, view.agent]);
    // Accepted answers still supersede their historical question after reload,
    // including when only the terminal receipt's notice has been dismissed.
    for (const row of [...(view.summary?.queue || []), ...(view.summary?.accepted || [])]) {
      if (row.id?.startsWith('sdk-question:')) pending.delete(row.id.slice('sdk-question:'.length));
    }
    let changed = false;
    for (const card of view.live.querySelectorAll('[data-sdk-async-question]')) {
      if (!pending.has(card.dataset.sdkAsyncQuestion)) {
        card.remove();
        changed = true;
      }
    }
    for (const [id, questions] of pending) {
      if (!id) continue;
      const requestId = `sdk-question:${id}`;
      const key = `${scope}:${id}`;
      if (this.answered.has(key) || (view.summary?.queue || []).some(row => row.id === requestId)) continue;
      if (view.live.querySelector(`[data-sdk-async-question="${CSS.escape(id)}"]`)) continue;
      const request = {key: id, method: 'item/tool/requestUserInput', params: {questions: questions.map((q, i) => ({
        id: String(i), question: q.title, isOther: true,
        options: (q.options || []).map(label => ({label})),
      }))}};
      const card = requestCard(request, async result => {
        const answers = questions.map((q, i) => result.answers[String(i)]?.answers?.[0] || '');
        if (answers.some(answer => !answer)) {
          view.setFeedback('请回答每个问题后提交。', true);
          return;
        }
        const generation = view.generation;
        const text = questions.map((q, i) => `${q.title}\n• ${answers[i]}`).join('\n\n');
        card.querySelectorAll('button, input').forEach(control => { control.disabled = true; });
        try {
          const response = await view.request('api/codex-sdk/turn', {uid: view.uid, request_id: requestId, text});
          if (this.answered.size >= 500) this.answered.delete(this.answered.values().next().value);
          this.answered.add(key);
          card.classList.add('sdk-answered');
          card.querySelector('button').textContent = '已提交';
          if (view.current(generation) && view.turn && response.raw?.state === 'queued') {
            await view.request('api/codex-sdk/queue', {uid: view.uid, id: requestId, action: 'steer'});
          }
        } catch (error) {
          if (!view.current(generation)) return;
          if (this.answered.has(key)) {
            view.setFeedback(`回答已保存到队列，立即引导失败：${error.message}。可在队列中重试。`, true);
          } else {
            card.querySelectorAll('button, input').forEach(control => { control.disabled = false; });
            view.setFeedback(`回答失败：${error.message}`, true);
          }
        }
      });
      card.dataset.sdkAsyncQuestion = id;
      card.querySelector('button').textContent = '提交回答';
      view.live.append(card);
      changed = true;
    }
    if (changed) ConversationUI.refreshToolTails(view.box);
  },
};
