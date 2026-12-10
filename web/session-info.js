/* Top-level work adjacency. All writes go through the receiving session's node. */
(() => {
  'use strict';
  const $ = selector => document.querySelector(selector);
  const esc = value => String(value ?? '').replace(/[&<>"']/g, c => ({'&':'&amp;', '<':'&lt;', '>':'&gt;', '"':'&quot;', "'":'&#39;'}[c]));
  const embedded = new URLSearchParams(location.search).get('embedded') === '1' && window.parent !== window;
  document.body.classList.toggle('si-embedded', embedded);
  if (embedded) document.addEventListener('click', event => {
    const link = event.target.closest('a');
    if (link && new URL(link.href).pathname === new URL('./', location.href).pathname) link.target = '_top';
  });
  const params = new URLSearchParams(location.search);
  const selected = embedded && window.frameElement?.sessionDockInfoTarget;
  let uid = selected && selected.query === params.toString() ? selected.uid : '';
  const kinds = {continues:'接续', branches:'任务分支', references:'引用'};
  const sourceLabels = {claude:'Claude', codex:'Codex', grok:'Grok', opencode:'OpenCode', agy:'Agy', kiro:'Kiro', codebuddy:'CodeBuddy', droid:'Droid', omp:'OMP'};
  const badgeClasses = {claude:'b-claude', codex:'b-codex', grok:'b-grok', opencode:'b-opencode', agy:'b-agy', kiro:'b-kiro', codebuddy:'b-codebuddy', droid:'b-droid', omp:'b-omp'};
  const kiroIcon = `<svg class="source-icon" data-source="kiro" viewBox="0 0 24 24" aria-hidden="true"><path fill="currentColor" d="M12 2.5c-4.7 0-8.5 3.6-8.5 8.2v8.1c0 .9 1 1.4 1.7.8l2.1-1.7c.5-.4 1.2-.4 1.7 0l1.9 1.5c.6.5 1.6.5 2.2 0l1.9-1.5c.5-.4 1.2-.4 1.7 0l2.1 1.7c.7.6 1.7.1 1.7-.8v-8.1c0-4.6-3.8-8.2-8.5-8.2zm-3.1 7.2a1.4 1.4 0 1 1 0 2.8 1.4 1.4 0 0 1 0-2.8zm6.2 0a1.4 1.4 0 1 1 0 2.8 1.4 1.4 0 0 1 0-2.8z"/></svg>`;
  const sourceIcon = source => source === 'kiro' ? kiroIcon : SessionDockCard.icon(source);
  let data, candidates = [], direction = 'predecessor', sequence = 0, saving = false;
  const address = row => ({sid:`${row.source}:${row.sid}`, ...(row.node_id ? {node:row.node_id} : {}), ...(row.record_required && row.path ? {record:row.path} : {})});
  const infoUrl = row => `session-info.html?${new URLSearchParams({...address(row), ...(embedded ? {embedded:'1'} : {})})}`;
  const conversationUrl = row => `./?${new URLSearchParams(address(row))}`;
  async function request(path, body) {
    const response = await fetch(path, body ? {method:'POST', headers:{'Content-Type':'application/json'}, body:JSON.stringify({...body, _build:document.querySelector('meta[name="sessiondock-build"]').content})} : {});
    const result = await response.json();
    if (!response.ok) throw new Error(result.error || `请求失败（${response.status}）`);
    return result;
  }
  function card(item, side) {
    const direct = item.distance === 1;
    const label = item.title || item.sid || '会话标识不可用';
    const title = item.available ? `<a class="si-relation-title t" title="${esc(label)}" href="${esc(infoUrl(item))}">${esc(label)}</a>` : `<span class="si-relation-title t">${esc(label)}</span>`;
    const meta = `${item.node_name || item.node_id || '本机'} · ${kinds[item.kind] || item.kind} · ${direct ? '直接' : `间接 ${item.distance} 层`}`;
    const badgeClass = badgeClasses[item.source] || `b-${item.source || 'unknown'}`;
    return `<article class="si-relation sd-session-card ${esc(badgeClass)}" data-uid="${esc(item.uid)}" data-side="${side}">
      <span class="ico">${sourceIcon(item.source)}</span><div class="body">
      ${title}
      <div class="m" title="${esc(meta)}">${esc(meta)}${(item.path_status || item.status) === 'candidate' ? ' · <span class="si-candidate">待核实</span>' : ''}${item.available ? '' : ' · 会话不可用'}</div>
      <details class="si-more"><summary aria-label="关系详情与操作" title="关系详情与操作"><svg viewBox="0 0 24 24" aria-hidden="true"><circle cx="5" cy="12" r="1.5"/><circle cx="12" cy="12" r="1.5"/><circle cx="19" cy="12" r="1.5"/></svg></summary>
      <div class="si-relation-detail">
      <div class="cwd card-path">${esc(sourceLabels[item.source] || item.source)} · ${esc(item.sid || '会话标识不可用')}</div>
      ${item.artifact ? `<div class="si-artifact">${esc(item.artifact)}</div>` : ''}
      ${item.evidence ? `<details class="si-evidence"><summary>关系依据</summary><pre>${esc(item.evidence)}</pre></details>` : ''}
      <div class="si-actions">${item.available ? `<a href="${esc(conversationUrl(item))}">打开会话</a>` : ''}
      ${direct ? `${item.status === 'candidate' ? '<button type="button" data-confirm>确认关系</button>' : ''}<button type="button" data-remove>移除关系</button>` : ''}</div></div></details></div></article>`;
  }
  function render() {
    const row = data.session;
    document.title = `${row.title || row.sid} · 会话信息`;
    $('#info-open').href = conversationUrl(row); $('#info-open').hidden = false;
    const facts = [['机器', row.node_name || row.node_id || '本机'], ['Agent', row.source], ['SID', row.sid], ['目录', row.cwd || '—'], ['创建时间', row.created || '—'], ['更新时间', row.updated || '—']];
    $('#info-summary').innerHTML = `<h2>${esc(row.title || row.sid)}</h2><dl class="si-facts">${facts.map(([k,v]) => `<div><dt>${esc(k)}</dt><dd>${esc(v)}</dd></div>`).join('')}</dl>`;
    $('#info-summary').hidden = false; $('#info-relations').hidden = false; $('#info-hints').hidden = !row.relations_top_level;
    for (const [side, all, direct] of [['predecessor', data.ancestors, data.predecessors], ['successor', data.descendants, data.successors]]) {
      $(`#${side}-count`).textContent = `${all.length} · 直接 ${direct.length}`;
      $(`#info-${side}s`).innerHTML = all.length ? all.map(item => card(item, side)).join('') : '<p class="si-empty">尚无已记录的关系</p>';
      $(`#add-${side}`).disabled = !row.relations_top_level;
    }
    $('#info-status').textContent = !row.relations_top_level ? '此会话不是顶级会话，前后序关系仅用于顶级会话。'
      : data.partial ? '部分机器暂不可用；前后序列表可能不完整。已保存的关系会保留。' : '';
  }
  async function refresh() {
    const version = ++sequence;
    $('#info-refresh').disabled = true;
    try {
      if (!uid && (params.get('sid') || params.get('uid'))) {
        const result = await request('api/sessions/resolve', {links:[{sid:params.get('sid') || params.get('uid'),node:params.get('node') || ''}], record:params.get('record')});
        const match = result.results?.[0];
        if (version !== sequence) return;
        if (match?.status === 'ambiguous' && match.alternatives?.length) {
          const status = $('#info-status');
          status.textContent = '此标识对应多条记录，请选择要查看的会话。';
          for (const session of match.alternatives) {
            const target = new URL(location.href);
            target.searchParams.delete('uid');
            target.searchParams.set('sid', session.sid);
            if (session.node) target.searchParams.set('node', session.node);
            const record = session.record_required || match.alternatives.some(other => other !== session && other.node === session.node);
            if (record && session.record) target.searchParams.set('record', session.record);
            const choice = document.createElement('a');
            choice.href = target.href;
            choice.textContent = [session.node_name || session.node, session.title || session.sid, record && session.record].filter(Boolean).join(' · ');
            status.append(choice);
          }
          if (embedded) parent.sessionContentLoad(document, 'ready');
          return;
        }
        if (match?.status !== 'found') throw new Error(match?.status === 'missing' ? '找不到这条会话记录。' : '暂时无法确定会话位置。');
        uid = match.session.uid;
      }
      if (!uid) throw new Error('链接缺少会话标识。');
      const next = await request(`api/session/info?${new URLSearchParams({uid})}`);
      if (version !== sequence) return;
      data = next; render();
      if (embedded) parent.sessionContentLoad(document, 'ready');
      SessionDockResearch.load(data.session, data.research_previous_nodes, data.research_previous_refs);
    } catch (error) { if (version === sequence) {
      $('#info-status').textContent = `读取失败：${error.message}`;
      if (embedded) parent.sessionContentLoad(document, 'error');
    } }
    finally { if (version === sequence) $('#info-refresh').disabled = false; }
  }
  function choices() {
    const search = $('#relation-search').value.trim().toLocaleLowerCase();
    const selected = $('#relation-target').value;
    const rows = candidates.filter(row => row.uid !== uid && (!search || [row.title,row.cwd,row.sid,row.node_name,row.uid].join(' ').toLocaleLowerCase().includes(search)));
    $('#relation-target').innerHTML = '<option value="">请选择会话</option>' + rows.map(row => `<option value="${esc(row.uid)}">${esc(`${row.node_name || '本机'} · ${row.title || row.sid} · ${row.sid}`)}</option>`).join('');
    if (rows.some(row => row.uid === selected)) $('#relation-target').value = selected;
  }
  async function edit(side) {
    direction = side; $('#relation-form').reset(); $('#relation-error').textContent = '';
    $('#relation-form-title').textContent = side === 'predecessor' ? '添加前序' : '添加后序';
    $('#info-editor').hidden = false; $('#relation-search').focus();
    $('#relation-target').innerHTML = '<option value="">正在读取顶级会话…</option>';
    try { const result = await request('api/sessions/relations'); candidates = result.sessions || []; choices();
      if (result.partial) $('#relation-error').textContent = '部分机器暂不可用，仅列出当前可见的顶级会话。';
    } catch (error) { $('#relation-error').textContent = error.message; }
  }
  let hintsLoaded = false;
  $('#info-hints').ontoggle = async () => {
    if (!$('#info-hints').open || hintsLoaded) return;
    $('#hint-content').textContent = '正在读取开场消息…';
    try {
      const result = await request(`api/session/relations/hints?${new URLSearchParams({uid})}`);
      const messages = (result.messages || []).filter(item => item.documents.length || item.session_ids.length);
      $('#hint-content').innerHTML = messages.length ? messages.map(item => `<article class="si-relation"><p>消息 ${item.ordinal + 1}</p><pre>${esc(item.text)}</pre></article>`).join('') : '<p class="si-empty">前五条用户消息中未发现文档或 UUID 线索</p>';
      hintsLoaded = true;
    } catch (error) { $('#hint-content').textContent = `读取失败：${error.message}；收起后展开可重试。`; }
  };
  $('#info-refresh').onclick = () => { hintsLoaded = false; if ($('#info-hints').open) $('#info-hints').ontoggle(); refresh(); };
  $('#add-predecessor').onclick = () => edit('predecessor');
  $('#add-successor').onclick = () => edit('successor');
  $('#relation-cancel').onclick = () => { $('#info-editor').hidden = true; };
  $('#relation-search').oninput = choices;
  $('#relation-form').onsubmit = async event => {
    event.preventDefault(); if (saving) return;
    const target = $('#relation-target').value; if (!target) return;
    saving = true; $('#relation-save').disabled = true; $('#relation-error').textContent = '';
    try {
      await request('api/session/predecessor', {uid:direction === 'predecessor' ? uid : target, predecessor_uid:direction === 'predecessor' ? target : uid,
        kind:$('#relation-kind').value, status:$('#relation-state').value, artifact:$('#relation-artifact').value, evidence:$('#relation-evidence').value});
      $('#info-editor').hidden = true; await refresh();
    } catch (error) { $('#relation-error').textContent = `保存失败：${error.message}`; }
    finally { saving = false; $('#relation-save').disabled = false; }
  };
  $('#info-relations').onclick = async event => {
    const button = event.target.closest('[data-remove],[data-confirm]'); if (!button || saving) return;
    const card = button.closest('.si-relation'), previous = card.dataset.side === 'predecessor';
    const item = (previous ? data.predecessors : data.successors).find(row => row.uid === card.dataset.uid);
    if (!item) return;
    saving = true; button.disabled = true;
    try {
      await request('api/session/predecessor', {uid:previous ? uid : item.uid, predecessor_uid:previous ? item.uid : uid,
        kind:item.kind, status:'confirmed', artifact:item.artifact, evidence:item.evidence, remove:button.hasAttribute('data-remove')});
      await refresh();
    } catch (error) { $('#info-status').textContent = `保存失败：${error.message}`; }
    finally { saving = false; button.disabled = false; }
  };
  refresh();
})();
