'use strict';

// Shared labels and quota identity for SDK and conversation status bars.
const UsageUI = (() => {
  const el = globalThis.SessionDockDom?.el
    || ((tag, cls, text) => { const n = document.createElement(tag); if (cls) n.className = cls; if (text != null) n.textContent = text; return n; });
  return {
  sessions: new Map(),
  accounts: new Map(),
  accountKey(uid) { return `${HUB_MODE ? nodeOf(uid) : ''}:${String(uid).split(':')[0]}`; },
  remembered(uid, agent) { return this.sessions.get(viewKey(uid,agent)); },
  remember(uid, agent, data) {
    if (!uid) return;
    const key = viewKey(uid, agent);
    this.sessions.delete(key);
    if (this.sessions.size >= 500) this.sessions.delete(this.sessions.keys().next().value);
    this.sessions.set(key, structuredClone(data));
  },
  quota(uid) { return this.accounts.get(this.accountKey(uid)); },
  watchers: new Map(),
  channel: null,
  watchQuota(holder, key, paint) {
    for(const [element] of this.watchers)if(!element.isConnected)this.watchers.delete(element);
    this.watchers.set(holder,{key,paint});
    this.openChannel();
  },
  openChannel() {
    if(this.channel || typeof BroadcastChannel==='undefined')return;
    // Older clients publish unconfirmed inference notifications on the old channel.
    this.channel=new BroadcastChannel(`sessiondock.quotas.v2.${new URL('./',location.href).pathname}`);
    this.channel.onmessage=event=>{
      const {key,quota}=event.data || {};
      if(typeof key==='string')this.publishQuota(key,quota,false);
    };
  },
  publishQuota(key, quota, broadcast=true) {
    const previous=this.accounts.get(key);
    if(!quota || previous===quota)return;
    if(previous?.buckets?.length && !quota.captured_at && !quota.buckets?.length)return;
    if(previous?.captured_at && !(Date.parse(quota.captured_at)>=Date.parse(previous.captured_at)))return;
    this.accounts.set(key,quota);
    for(const [element,{key:watched,paint}] of this.watchers) {
      if(!element.isConnected)this.watchers.delete(element);
      else if(watched===key || watched===null)paint(quota,key);
    }
    if(broadcast){this.openChannel();this.channel?.postMessage({key,quota});}
  },
  rememberQuota(uid, quota) {
    this.publishQuota(this.accountKey(uid),quota);
  },
  rememberCodexLimits(uid, raw, capturedAt=new Date().toISOString()) {
    const limits=raw?.rateLimitsByLimitId || {codex:raw?.rateLimits};
    // Only complete account reads reach this path; absent buckets are removed.
    const buckets=[];
    for(const [id,limit] of Object.entries(limits)) {
      for(const name of ['primary','secondary']) {
        const window=limit?.[name];
        if(!window)continue;
        buckets.push({id:`${id}:${name}`,group:limit.limitName || id,window:window.windowDurationMins,
          remaining_percent:Number.isFinite(window.usedPercent)?100-window.usedPercent:null,
          resets_at:window.resetsAt==null?null:new Date(window.resetsAt*1000).toISOString()});
      }
      if(limit?.credits)buckets.push({id:`${id}:credits`,group:`${limit.limitName || id} credits`,
        remaining_text:limit.credits.unlimited?'不限量':limit.credits.balance});
    }
    const resets=raw?.rateLimitResetCredits;
    if(resets){
      const expiries=(resets.credits || []).filter(row=>row.status==='available' && Number.isFinite(row.expiresAt)).map(row=>row.expiresAt);
      buckets.push({id:'reset-credits',group:'重置卡',remaining_text:Number.isFinite(resets.availableCount)?`${resets.availableCount} 张`:null,
        expires_at:expiries.length?new Date(Math.min(...expiries)*1000).toISOString():null});
    }
    this.rememberQuota(uid,{source:'codex',captured_at:capturedAt,buckets});
  },
  inflightReads: new Map(),
  lastReads: new Map(),
  quotaSources: new Set(['codex', 'agy', 'claude', 'kiro', 'droid']),
  async readQuota(uid, signal, refresh=false) {
    const key = `${this.accountKey(uid)}:${refresh ? 'refresh' : 'read'}`;
    let task = this.inflightReads.get(key);
    if (!task) {
      const node=HUB_MODE ? nodeOf(uid) : '';
      const source=String(uid).split(':')[0];
      const path=node ? `api/nodes/${encodeURIComponent(node)}/api/quotas` : 'api/quotas';
      task = (async () => {
        const response=await fetch(appUrl(path + (refresh ? `/refresh?cached=true&source=${encodeURIComponent(source)}` : '')),{method:refresh?'POST':'GET',cache:'no-store',signal:AbortSignal.timeout(30000)});
        if(!response.ok)throw new Error('quota snapshot unavailable');
        const data=await response.json();
        const quota=data.agents?.find(item=>item.source===source);
        this.rememberQuota(uid,quota);
        this.lastReads.set(key, Date.now());
        return this.quota(uid);
      })().finally(() => { if (this.inflightReads.get(key) === task) this.inflightReads.delete(key); });
      this.inflightReads.set(key, task);
    }
    if (!signal) return task;
    if (signal.aborted) throw signal.reason;
    return await new Promise((resolve, reject) => {
      const onAbort = () => reject(signal.reason);
      signal.addEventListener('abort', onAbort, {once: true});
      task.then(value => { signal.removeEventListener('abort', onAbort); resolve(value); },
        error => { signal.removeEventListener('abort', onAbort); reject(error); });
    });
  },
  minutes(value) {
    if (typeof value === 'number') return value;
    const named = {five_hour:300, seven_day:10080, weekly:10080};
    if (Object.hasOwn(named,value)) return named[value];
    const match = /^(\d+(?:\.\d+)?)([dhm])$/i.exec(value || '');
    return match ? Number(match[1]) * ({d:1440,h:60,m:1})[match[2].toLowerCase()] : NaN;
  },
  window(value) {
    if(value==='spend_limit')return '消费限额';
    if(value==='monthly')return '月度';
    const minutes = this.minutes(value);
    if (!Number.isFinite(minutes) || minutes <= 0) return value || '额度';
    return minutes % 1440 === 0 ? `${minutes/1440}天` : minutes % 60 === 0 ? `${minutes/60}小时` : `${minutes}分钟`;
  },
  group(value) {
    return {'Gemini Models':'Gemini','Claude and GPT models':'Claude/GPT',codex:'Codex'}[value] || value || '额度';
  },
  shortLabel(label) {
    if(label==='上下文')return 'ctx';
    if(label==='月度')return '1m';
    return label.replace(/^(\d+(?:\.\d+)?)小时$/, '$1h')
      .replace(/^(\d+(?:\.\d+)?)天$/, '$1d').replace(/^(\d+(?:\.\d+)?)分钟$/, '$1min');
  },
  effort(value) { return {none:'无',minimal:'最低',low:'低',medium:'中',high:'高',xhigh:'极高',max:'最高'}[value] || value; },
  numberFormat0: new Intl.NumberFormat(undefined, {maximumFractionDigits: 0}),
  numberFormat1: new Intl.NumberFormat(undefined, {maximumFractionDigits: 1}),
  numberFormat2: new Intl.NumberFormat(undefined, {maximumFractionDigits: 2}),
  timeFormatter: new Intl.DateTimeFormat(undefined, {month:'2-digit',day:'2-digit',hour:'2-digit',minute:'2-digit',hour12:false}),
  timeCache: new Map(),
  percent(value) { return this.numberFormat1.format(value); },
  creditSourceLines(bucket) {
    const count=value=>Number.isFinite(value) ? this.numberFormat2.format(value) : 'N/A';
    const lines=(bucket.credit_sources || []).map(part=>{
      const kind={plan:'套餐',bonus:'赠送',addon:'加购'}[part.kind] || 'Credits';
      const name=part.name ? `${kind} · ${part.name}` : kind;
      const amount=part.unlimited ? '无限' : `${count(part.remaining)} / ${count(part.limit)} Credits`;
      const expiry=part.expires_on ? `；到期 ${part.expires_on}`
        : Number.isFinite(part.days_until_expiry) ? `；剩余 ${part.days_until_expiry} 天` : '';
      return `${name}：剩余 ${amount}（已用 ${count(part.used)}）${expiry}${part.expired ? '；已到期，不计入余额' : ''}`;
    });
    if(typeof bucket.overages_enabled==='boolean') {
      lines.push(`超额计费：${bucket.overages_enabled ? '已开启' : '已关闭'}（不计入金币余额）`);
      for(const row of bucket.overages || [])if(Number.isFinite(row.used) && row.used>0)
        lines.push(`超额已用 ${count(row.used)} Credits${Number.isFinite(row.charges) ? `；费用 ${count(row.charges)} ${row.currency || ''}` : ''}${Number.isFinite(row.rate) ? `；单价 ${row.rate} ${row.currency || ''}/Credit` : ''}`);
    }
    return lines;
  },
  creditTitle(bucket, quota) {
    const raw=bucket.remaining_text,amount=raw==='不限量' ? '无限' : this.numberFormat2.format(Number(raw));
    return [`金币余额：${amount} Credits`,...this.creditSourceLines(bucket),
      ...(quota?.captured_at ? [`记录于 ${this.time(quota.captured_at)}`] : []),
      ...(quota?.error ? [`查询未完成：${quota.error}`] : [])].join('\n');
  },
  appendCreditBalances(holder, quota) {
    for(const bucket of quota?.buckets || []) {
      if(!Array.isArray(bucket.credit_sources) || bucket.remaining_text==null)continue;
      const raw=bucket.remaining_text,number=Number(raw);
      if(raw!=='不限量' && (String(raw).trim()==='' || !Number.isFinite(number)))continue;
      const node=el('span','sdk-credits',`🪙 ${raw==='不限量' ? '无限' : this.numberFormat0.format(number)}`);node.dataset.balance=bucket.id;
      node.setAttribute('aria-label',`金币余额 ${raw==='不限量' ? '无限' : this.numberFormat2.format(number)} Credits`);
      node.title=this.creditTitle(bucket,quota);node.setAttribute('aria-description',node.title);
      holder.append(node);
    }
  },
  quotaAmount(bucket, source) {
    if (!Number.isFinite(bucket?.used) && !Number.isFinite(bucket?.limit)) return '';
    const count = value => Number.isFinite(value) ? this.numberFormat2.format(value) : 'N/A';
    const amount = bucket.remaining_text === '不限量' ? count(bucket.used) : `${count(bucket.used)} / ${count(bucket.limit)}`;
    const unit = bucket.unit || (source === 'kiro' ? 'Credits' : '');
    return unit ? `${amount} ${unit}` : amount;
  },
  time(value) {
    const cacheable = typeof value === 'string' || typeof value === 'number';
    if (cacheable && this.timeCache.has(value)) return this.timeCache.get(value);
    const date = new Date(value);
    const text = Number.isFinite(date.getTime())
      ? this.timeFormatter.format(date)
      : date.toLocaleString(undefined, {month:'2-digit',day:'2-digit',hour:'2-digit',minute:'2-digit',hour12:false});
    if (cacheable && text !== 'Invalid Date') {
      if (this.timeCache.size >= 128) this.timeCache.delete(this.timeCache.keys().next().value);
      this.timeCache.set(value, text);
    }
    return text;
  },
  countdown(value) {
    const end = typeof value === 'number' ? (value < 1e11 ? value * 1000 : value) : Date.parse(value);
    if (!Number.isFinite(end)) return 'N/A';
    const remaining = end - Date.now();
    if (remaining <= 0) return '已到期';
    const minutes = Math.floor(remaining / 60000);
    const days = Math.floor(minutes / 1440);
    return (days ? `${days}d ` : '') + String(Math.floor(minutes / 60) % 24).padStart(2,'0')
      + ':' + String(minutes % 60).padStart(2,'0');
  },
  reset(value) { return value == null || value === '' ? '' : `；重置剩余 ${this.countdown(value)}`; },
  clocks: new Map(),
  clock: null,
  clockVisibilityBound: false,
  flushClocks() {
    const paused = document.hidden || Boolean(globalThis.SessionDockSleep?.sleeping);
    for (const [element, refresh] of this.clocks) {
      if (!element.isConnected) this.clocks.delete(element);
      else if (!paused) refresh();
    }
    if (!this.clocks.size && this.clock != null) {
      clearInterval(this.clock);
      this.clock = null;
    }
  },
  title(node, value, description=false) {
    this.clocks.delete(node);
    const update = () => {
      const text = typeof value === 'function' ? value() : value;
      if (node.title !== text) node.title = text;
      if (description && node.getAttribute('aria-description') !== text) node.setAttribute('aria-description',text);
    };
    update();
    if (typeof value !== 'function') return;
    this.clocks.set(node,update);
    if (!this.clockVisibilityBound) {
      this.clockVisibilityBound = true;
      document.addEventListener('visibilitychange', () => {
        if (!document.hidden && !globalThis.SessionDockSleep?.sleeping && this.clocks.size) this.flushClocks();
      });
    }
    if (this.clock == null) this.clock = setInterval(() => this.flushClocks(), 15000);
  },
  groups(buckets) {
    const groups = new Map();
    for (const bucket of buckets || []) {
      const name = bucket.group || bucket.id || '额度';
      if (!groups.has(name)) groups.set(name,[]);
      groups.get(name).push(bucket);
    }
    return [...groups].map(([name,rows])=>[name,rows.sort((a,b)=>(this.minutes(a.window)||Infinity)-(this.minutes(b.window)||Infinity))]);
  },
  quotaSelection(quota, source, model = '') {
    const groups=this.groups((quota?.buckets || []).filter(b=>b.window != null || Number.isFinite(b.remaining_percent)));
    const slug=value=>String(value || '').toLowerCase().replace(/[^a-z0-9]+/g,'-').replace(/^-|-$/g,'');
    const selected=slug(model);
    let current=null;
    if(source==='agy') {
      const family=/(^|-)gemini(-|$)/.test(selected) ? 'gemini'
        : /(^|-)(claude|gpt)(-|$)/.test(selected) ? 'third-party' : null;
      current=groups.find(([name])=>family==='gemini' ? /^gemini(?: models)?$/i.test(name)
        : family==='third-party' && /^(claude and gpt models|claude\/gpt)$/i.test(name));
    } else if(source==='codex') {
      const matches=groups.map(group=>({group,score:Math.max(0,...[group[0],...group[1].map(b=>b.id?.replace(/:(primary|secondary)$/, ''))]
        .map(value=>{const key=slug(value);return key && key!=='codex' && (selected===key || selected.startsWith(key+'-')) ? key.length : 0;}))}));
      current=matches.filter(match=>match.score>0).sort((a,b)=>b.score-a.score)[0]?.group;
      current ||= groups.find(([name,rows])=>/^codex$/i.test(name) || rows.some(b=>/^codex:(primary|secondary)$/.test(b.id)));
    } else if(source==='droid' && selected && !/^custom(-|$)/.test(selected)) {
      // Factory consumes Standard first, then the Core pool for open models.
      const core=/^(inkling|mistral|glm|kimi|qwen|nemotron|deepseek|minimax|muse|beam)(-|$)/.test(selected);
      const standard=groups.find(([name])=>/^standard$/i.test(name));
      const exhausted=standard?.[1].some(b=>Number.isFinite(b.remaining_percent) && b.remaining_percent<=0);
      if(core && exhausted)current=groups.find(([name])=>/^core$/i.test(name));
      else if(core || /^(claude|gpt|gemini|grok)(-|$)/.test(selected))current=standard;
    }
    // Unknown model mappings keep every pool visible without choosing one.
    if(!current && groups.length===1 && !['agy','droid','codex'].includes(source))current=groups[0];
    if(!current && source==='agy' && groups.length===1 && /^agy standard$/i.test(groups[0][0]))current=groups[0];
    return {inline:current ? [current] : groups,other:current ? groups.filter(group=>group!==current) : []};
  },
  paintQuotaMenu(menu, quota, groups) {
    let section=menu.querySelector(':scope > .sdk-other-quotas');
    if(!section){section=el('section','sdk-usage-group sdk-other-quotas');menu.append(section);}
    section.hidden=!groups.length;
    if (!groups.length && section.dataset.quota === 'empty') return;
    const signature=groups.length ? JSON.stringify([groups,quota?.captured_at,quota?.error]) : 'empty';
    if(section.dataset.quota===signature)return;
    section.dataset.quota=signature;section.replaceChildren();
    if(!groups.length)return;
    section.append(el('h4','','其他额度'));
    for(const [name,buckets] of groups) {
      const group=el('div','sdk-quota-group');
      group.append(el('span','sdk-quota-name',this.group(name)));
      const windows=el('div','sdk-quota-windows');group.append(windows);
      for(const bucket of buckets) {
        const label=this.window(bucket.window);
        const title=()=>`${name} · ${label}${this.reset(bucket.resets_at)}${quota?.captured_at ? `；更新于 ${this.time(quota.captured_at)}` : ''}`;
        let node;
        if (Number.isFinite(bucket.remaining_percent)) {
          node = this.gauge(label, 100 - bucket.remaining_percent, title);
        } else {
          node = el('span', 'sdk-gauge', `${this.shortLabel(label)} ${bucket.remaining_text || 'N/A'}`);
          this.title(node, title);
        }
        windows.append(node);
      }
      section.append(group);
    }
    if(quota?.error) {
      const error=String(quota.error),note=el('p','sdk-control-note',error.length>200 ? `${error.slice(0,200)}…` : error);
      note.title=error;section.append(note);
    }
  },
  gauge(label,used,title='',options=false) {
    const opts=typeof options==='object' && options ? options : {showOverflow:Boolean(options)};
    const node=el('span','sdk-gauge');if(title)this.title(node,title);
    const value=Math.max(0,Math.min(100,used)),bar=el('i','sdk-bar'),fill=el('u');
    fill.style.width=`${value}%`;bar.append(fill);
    for(const [key,text] of Object.entries({role:'progressbar','aria-label':opts.ariaLabel || `${label} 已用`,'aria-valuemin':'0','aria-valuemax':'100','aria-valuenow':String(value)}))bar.setAttribute(key,text);
    const display=opts.exactPercent ? `${this.percent(Math.max(0,used))}%`
      : value>0 && value<0.1 ? '<0.1%' : value<100 && value>99.9 ? '>99.9%' : `${this.percent(opts.showOverflow && used>100 ? used : value)}%`;
    if(opts.valuetext || (opts.showOverflow && used>100))bar.setAttribute('aria-valuetext',opts.valuetext || display);
    if(opts.showLabel!==false)node.append(el('span','',this.shortLabel(label)));
    node.append(bar,el('b','',display));node.classList.toggle('low',(opts.roundLow ? Math.round(value) : value)>=80);
    return node;
  },
  appendQuotas(holder,quota,source,selection=null) {
    const groups=(selection || this.groups(quota?.buckets)).filter(([,rows])=>rows.some(bucket=>bucket.window!=null || Number.isFinite(bucket.remaining_percent)));
    for(const [name,buckets] of groups) {
      let target=holder;
      if(source==='agy' || source==='droid' || groups.length>1) {
        const group=el('span','sdk-quota-group'),label=el('span','sdk-quota-name',this.group(name));label.title=name;
        target=el('span','sdk-quota-windows');group.append(label,target);holder.append(group);
      }
      for(const bucket of buckets) {
        const amount=this.quotaAmount(bucket,source);
        if(!Number.isFinite(bucket.remaining_percent)) {
          if(bucket.window!=null) {
            const label=this.window(bucket.window),node=el('span','sdk-gauge',`${this.shortLabel(label)} ${bucket.remaining_text || 'N/A'}`);
            this.title(node,()=>`${name} · ${label}：${bucket.remaining_text || '暂无数据'}${amount ? `（已用 ${amount}）` : ''}${this.reset(bucket.resets_at)}`);
            target.append(node);
          }
          continue;
        }
        const label=this.window(bucket.window || (source==='agy'?'额度':name)),used=100-bucket.remaining_percent;
        const usedText=`${this.percent(used)}%${amount ? `（${amount}）` : ''}`;
        const title=()=>`${name} · ${label} 已用 ${usedText}，剩余 ${this.percent(bucket.remaining_percent)}%${this.reset(bucket.resets_at)}${quota.captured_at ? `；更新于 ${this.time(quota.captured_at)}`:''}`;
        target.append(this.gauge(label,used,title,{ariaLabel:`${name} ${label} 已用`,valuetext:amount ? usedText : ''}));
      }
      if(target!==holder && !target.childElementCount)target.parentElement.remove();
    }
  },
  };
})();
