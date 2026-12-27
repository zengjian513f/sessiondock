'use strict';

/* ---------- 回收站 ---------- */
// 删除只是把会话文件移进 ~/.local/share/sessiondock/trash/，这里是它唯一的出口：
// 看还剩什么、放回原处、或者真的删掉。
let trashItems = [];
let trashBusy = false;
let trashScope = [];

function openTrash() {
  const dlg = $('#trash-dialog');
  if (!dlg.open) dlg.showModal();
  loadTrash();
}

async function loadTrash({ keepNote = false } = {}) {
  if (!keepNote) setTrashNote('');   // 刷新列表不能把刚做完那件事的回执抹掉
  $('#trash-list').innerHTML = '<div class="trash-empty">正在读取回收站…</div>';
  try {
    const scope = selectedNodeIds();
    const r = await fetch(appUrl('api/trash' + (HUB_MODE ? '?nodes=' + scope.join(',')
      : trashCapable() ? '?limit=200' : '')));
    const d = await r.json();
    if (!r.ok) throw new Error(d.error || r.status);
    applyNodeState(d, 'trash');
    trashScope = scope;
    trashItems = Array.isArray(d.items) ? d.items : [];
    renderTrash(d);
    return true;
  } catch (e) {
    trashItems = [];
    $('#trash-list').innerHTML = '<div class="trash-empty">读取失败</div>';
    setTrashNote('读取回收站失败: ' + e.message, true);
    return false;
  }
}

function renderTrash(info) {
  const dir = info?.dir || '';
  const total = Number.isInteger(info?.count) ? info.count : trashItems.length;
  $('#trash-sub').textContent = trashItems.length
    ? `${total} 个已删除会话 · 共 ${fmtSize(info?.size || 0)} · ${dir}`
      + (info?.next_cursor ? ` · 仅显示最近 ${trashItems.length} 条` : '')
    : `回收站是空的 · ${dir}`;
  $('#trash-purge-all').disabled = !trashItems.length;
  $('#trash-list').innerHTML = trashItems.length
    ? trashItems.map(trashRow).join('')
    : '<div class="trash-empty">没有已删除的会话</div>';
}


function trashTreeSize(it) { const count = new Set((it.sessions || []).map(m => `${m.source}:${m.sid}`)).size; return count > 1 ? count : 0; }
function trashCascadeUids(items) {
  return [...new Set(items.filter(it => it.deferred).flatMap(it => [...(it.sessions || []), ...(it.cascade_sessions || [])].map(row => row.uid)))];
}
function trashCascadeWarning(items) {
  const key = row => `${nodeOf(row.uid) || ''}:${row.source}:${row.sid}`;
  const children = [...new Map(items.filter(it => it.deferred).flatMap(it => {
    const parents = new Set((it.sessions || []).map(key));
    return (it.cascade_sessions || []).filter(row => !parents.has(key(row)));
  }).map(row => [key(row), row])).values()];
  return children.length ? `\n\n还将连同 ${children.length} 个子会话一起彻底删除（包括仍在列表和回收站中的子会话）：\n${children.map(row => '• ' + (row.title || row.sid)).join('\n')}` : '';
}

function trashRow(it) {
  const badge = SOURCES[it.source] ? icon(it.source) : '';
  const where = it.restorable
    ? `<div class="trash-origin" title="${esc(it.origin)}">${it.deferred ? '父会话可恢复；子会话彻底删除后自动清理' : trashTreeSize(it) ? '恢复整棵树到各自原路径' : '恢复到 ' + esc(shortCwd(it.origin, 200))}</div>`
    : `<div class="trash-origin warn">${esc(it.reason || '无法恢复')}</div>`;
  return `<div class="trash-item" data-id="${esc(it.id)}">
    <div class="trash-main">
      <div class="trash-title">${badge}<span>${esc(it.title)}</span></div>
      <div class="trash-meta">
        <span>${esc(fmtTime(it.deleted_at))} 删除</span>
        <span>${fmtSize(it.size)}</span>
        ${it.deferred ? '<span>待删除 · 保留子会话依赖的历史</span>' : trashTreeSize(it) ? `<span>会话树 · ${trashTreeSize(it)} 个会话</span>` : ''}
        <span class="trash-cwd" title="${esc(it.cwd)}">${esc(nodeDirectory(it, 34))}</span>
      </div>
      ${where}
    </div>
    <div class="trash-acts">
      <button type="button" class="btn" data-act="restore"${it.restorable ? '' : ' disabled'}>${trashTreeSize(it) ? '恢复整棵树' : '恢复'}</button>
      <button type="button" class="btn danger" data-act="purge">彻底删除</button>
    </div>
  </div>`;
}

function setTrashNote(text, isError = false) {
  const box = $('#trash-note');
  box.textContent = text || '';
  box.classList.toggle('err', !!text && isError);
}

async function trashPost(path, body, btn) {
  trashBusy = true;
  if (btn) btn.disabled = true;
  try {
    return await postJson(path, body, {fallback: s => `请求失败: ${s}`});
  } catch (e) {
    setTrashNote(e.status ? e.message : '请求失败: ' + e.message, true);
    return null;
  } finally {
    trashBusy = false;
    if (btn) btn.disabled = false;
  }
}

$('#trash-list').onclick = async e => {
  const btn = e.target.closest('button[data-act]');
  if (!btn || trashBusy) return;
  const id = btn.closest('.trash-item')?.dataset.id;
  const item = trashItems.find(x => x.id === id);
  if (!item) return;
  if (btn.dataset.act === 'restore') {
    const d = await trashPost('api/trash/restore', { id: item.id }, btn);
    if (!d) return;
    if (await loadTrash({ keepNote: true })) {
      setTrashNote(trashTreeSize(item) ? `已恢复「${item.title}」整棵会话树，共 ${trashTreeSize(item)} 个会话。` : `已恢复「${item.title}」到 ${d.path}`);
    }
    cancelSearch(true);
    await loadSessions(true);       // 恢复的会话立即回到左侧列表
    return;
  }
  const subject = trashTreeSize(item) ? `会话树「${item.title}」（${trashTreeSize(item)} 个会话）` : `「${item.title}」`;
  if (!await appConfirm(`彻底删除${subject}?\n\n文件将从磁盘移除, 不可恢复。${trashCascadeWarning([item])}`, {ok:'彻底删除', danger:true})) return;
  const d = await trashPost('api/trash/purge', { id: item.id, uids: trashCascadeUids([item]) }, btn);
  if (!d) return;
  if (await loadTrash({ keepNote: true })) {
    const failed = (d.errors || []).length;
    setTrashNote(failed ? `彻底删除失败：${d.errors.join('；')}` : `已彻底删除「${item.title}」, 释放 ${fmtSize(d.freed || 0)}`, !!failed);
  }
  await loadSessions(true);
};

async function purgeAllTrash() {
  if (!trashItems.length || trashBusy) return;
  if (!await appConfirm(`清空回收站?\n\n将从磁盘彻底删除 ${trashItems.length} 个${trashItems.some(trashTreeSize) ? '回收站条目（包含完整会话树）' : '会话'}, 不可恢复。${trashCascadeWarning(trashItems)}`, {ok:'清空回收站', danger:true})) return;
  const d = await trashPost('api/trash/purge' + (HUB_MODE ? '?nodes=' + trashScope.join(',') : ''),
    { all: true, uids: trashCascadeUids(trashItems) }, $('#trash-purge-all'));
  if (!d) return;
  const failed = (d.errors || []).length;
  if (await loadTrash({ keepNote: true })) {
    setTrashNote(`已彻底删除 ${d.removed || 0} 个会话, 释放 ${fmtSize(d.freed || 0)}`
      + (failed ? `; ${failed} 个失败: ${d.errors[0]}` : ''), !!failed);
  }
  await loadSessions(true);
}

$('#trash').onclick = openTrash;
$('#trash-reload').onclick = () => loadTrash();
$('#trash-purge-all').onclick = purgeAllTrash;
$('#trash-close').onclick = $('#trash-done').onclick = () => $('#trash-dialog').close();
$('#trash-dialog').addEventListener('click', e => {
  if (e.target === $('#trash-dialog')) $('#trash-dialog').close();
});

// 终端后端是每台机器的服务端设置，不进 localStorage：换个浏览器看到的必须是同一份。
// 机器的名称和配色都保存在中央服务端；接入和移除机器仍是服务器操作。
const MACHINE_COLORS = [
  ['', '默认'], ['blue', '蓝'], ['violet', '紫'], ['amber', '琥珀'], ['teal', '青'],
  ['rose', '玫红'], ['lime', '青柠'], ['cyan', '天蓝'], ['fuchsia', '品红'],
];

function machineTargets() {
  if (!HUB_MODE) {
    return SessionDockCapabilities.config.terminal_create === true || typeof T !== 'undefined' && T.enabled
      ? [{id: '', name: '本机', color: '', online: true, local: true, enabled: true}] : [];
  }
  // 按注册表顺序列全部机器，停用的原位留着（只剩勾选框能把它接回来），不往后挪
  const machines = Nodes.machines.length ? Nodes.machines : Nodes.list;
  return machines.map(node => {
    const on = node.enabled !== false;
    const cap = on ? Nodes.capabilities[node.id] || {} : {};
    return {id: node.id, name: node.name, color: node.color || '',
            online: on ? node.online : null, local: false, enabled: on,
            terminal: !!cap.enabled};
  });
}

function setMachineNote(text, isError = false) {
  const note = $('#machine-note');
  note.textContent = text || '';
  note.hidden = !text;
  note.dataset.state = isError ? 'error' : 'ok';
}

function renderMachineSettings(refreshClients = false) {
  renderClientMatrix();
  const rows = $('#machine-rows');
  const targets = machineTargets();
  // 会话列表超时不代表客户端接口不可达。首次拿到机器或重新打开此页时独立读取。
  if (refreshClients && HUB_MODE && !targets.length) {
    void loadNodes().then(() => renderMachineSettings()).catch(() => {});
  }
  for (const target of targets) {
    const entry = machineClients.get(target.id);
    if (target.enabled !== false && (refreshClients || !entry)
        && !entry?.loading && !machineClientPolls.has(target.id)) void loadMachineClients(target);
  }
  const active = document.activeElement;
  // 正在输入机器名时不要重绘，否则光标和未提交的文字都会没；拖动中也不能换 DOM
  if (active && rows.contains(active) && active.tagName === 'INPUT' && active.type === 'text') return;
  if (machineDrag) return;
  if (machineOrderTimer) return;      // 键盘排序尚未提交：别用服务端的旧顺序盖掉它
  closeMachinePalette();
  const focusedGrip = active?.dataset?.machineGrip;
  rows.textContent = '';
  if (!targets.length) {
    const empty = document.createElement('p');
    empty.className = 'setting-note';
    empty.textContent = '暂无可用机器。';
    rows.append(empty);
    return;
  }
  for (const target of targets) {
    rows.append(machineRow(target));
  }
  if (focusedGrip) $(`[data-machine-grip="${focusedGrip}"]`)?.focus();   // 方向键挪完焦点留在原行
}

// 机器的配色就是名字左边那个色块：点开直接挑，右边不再重复一栏下拉。
let machinePalette = null;

function closeMachinePalette() {
  if (!machinePalette) return;
  machinePalette.palette.hidden = true;
  machinePalette.button.setAttribute('aria-expanded', 'false');
  machinePalette = null;
}

function machineColor(target) {
  const wrap = document.createElement('div');
  wrap.className = 'machine-color';
  if (target.local) {                  // 本机没有注册表，也就没有可改的配色
    const swatch = document.createElement('span');
    swatch.className = 'machine-swatch';
    swatch.dataset.nodeColor = target.color;
    wrap.append(swatch);
    return wrap;
  }

  const label = (MACHINE_COLORS.find(([value]) => value === target.color) || ['', '默认'])[1];
  const button = document.createElement('button');
  button.type = 'button';
  button.className = 'machine-swatch';
  button.dataset.nodeColor = target.color;
  button.dataset.machineColor = target.id;
  button.setAttribute('aria-haspopup', 'true');
  button.setAttribute('aria-expanded', 'false');
  button.setAttribute('aria-label', `${target.name} 的配色：${label}`);

  const palette = document.createElement('div');
  palette.className = 'machine-palette';
  palette.setAttribute('role', 'listbox');
  palette.setAttribute('aria-label', `${target.name} 的配色`);
  palette.hidden = true;
  for (const [value, name] of MACHINE_COLORS) {
    const option = document.createElement('button');
    option.type = 'button';
    option.className = 'machine-swatch';
    option.dataset.nodeColor = value;
    option.setAttribute('role', 'option');
    option.setAttribute('aria-selected', String(value === target.color));
    option.setAttribute('aria-label', name);
    option.title = name;
    option.onclick = async () => {
      closeMachinePalette();
      await saveMachine(target, {color: value}, button);
      $(`[data-machine-color="${target.id}"]`)?.focus();
    };
    palette.append(option);
  }

  button.onclick = () => {
    const wasOpen = !palette.hidden;
    closeMachinePalette();
    if (wasOpen) return;
    palette.hidden = false;
    button.setAttribute('aria-expanded', 'true');
    machinePalette = {wrap, button, palette};
    palette.querySelector('[aria-selected="true"]')?.focus();
  };
  wrap.append(button, palette);
  return wrap;
}

document.addEventListener('pointerdown', event => {
  if (machinePalette && !machinePalette.wrap.contains(event.target)) closeMachinePalette();
});

$('#settings-dialog').addEventListener('keydown', event => {
  if (event.key !== 'Escape' || !machinePalette) return;
  const button = machinePalette.button;   // Esc 先收调色板，别顺手把设置框也关了
  closeMachinePalette();
  button.focus();
  event.preventDefault();
  event.stopPropagation();
});

function machineRow(target) {
  const row = document.createElement('div');
  row.className = 'machine-row' + (target.enabled === false ? ' machine-off' : '');
  row.dataset.machine = target.id;

  const head = document.createElement('div');
  head.className = 'machine-head';
  if (!target.local) {
    // 顺序由用户拖出来（键盘用方向键），机器筛选和新建会话下拉都按这个顺序
    const grip = document.createElement('button');
    grip.type = 'button';
    grip.className = 'machine-grip';
    grip.dataset.machineGrip = target.id;
    grip.title = '拖动调整顺序；也可按 ↑ ↓';
    grip.setAttribute('aria-label', `调整 ${target.name} 的顺序：拖动，或按上下方向键`);
    grip.innerHTML = '<span aria-hidden="true">⋮⋮</span>';
    grip.onpointerdown = event => startMachineDrag(event, row, grip);
    grip.onkeydown = event => {
      const step = {ArrowUp: -1, ArrowDown: 1}[event.key];
      if (!step) return;
      event.preventDefault();
      moveMachineRow(row, step);
    };
    head.append(grip);
    // 双系统的两台机器一台开着另一台必然关着：没勾选的不显示、不检查，就当不存在
    const toggle = document.createElement('input');
    toggle.type = 'checkbox';
    toggle.className = 'machine-enabled';
    toggle.checked = target.enabled !== false;
    toggle.title = toggle.checked ? '取消勾选后这台机器不显示、不检查' : '勾选后重新接入这台机器';
    toggle.setAttribute('aria-label', `启用 ${target.name}`);
    toggle.onchange = () => void saveMachine(target, {enabled: toggle.checked}, toggle);
    head.append(toggle);
  }
  head.append(machineColor(target));

  if (target.local) {
    const label = document.createElement('b');
    label.textContent = target.name;
    head.append(label);
  } else {
    const name = document.createElement('input');
    name.type = 'text';
    name.value = target.name;
    name.maxLength = 80;
    name.setAttribute('aria-label', `${target.name} 的名称`);
    name.onchange = () => void saveMachine(target, {name: name.value}, name);
    name.onkeydown = event => {
      if (event.key !== 'Enter' || event.isComposing || event.keyCode === 229) return;
      event.preventDefault();
      name.blur();
    };
    head.append(name);
  }
  row.append(head);
  return row;
}

// ---- AI 客户端矩阵：每台机器 × 每种客户端的版本、是否最新与手动更新 ----
// 每台机器自己回答 api/clients（中央经 api/nodes/<id>/ 直连那台机器），连同它查到
// 的最新版本号。更新在那台机器上后台跑 CLI 自带的 update，不经过任何会话；页面
// 每 2 秒轮询到它结束。
const machineClients = new Map();        // 机器 id → 版本查询结果与正在提交的更新
const machineClientPolls = new Map();    // 机器 id → 轮询定时器
const CLIENT_POLL_MS = 2000;

function machineApi(target, path) {
  return target.local ? path : `api/nodes/${target.id}/${path}`;
}

function clientName(client) {
  return SOURCES[client.source]?.name || client.source;
}

function clientUpdateSummary(target, client, readError = '') {
  const update = client.update || {};
  const name = `${target.name}：${clientName(client)}`;
  if (update.running) return readError
    ? `${name} 更新已受理，暂时无法读取更新结果（${readError}），正在重试。`
    : `${target.name}：正在更新 ${clientName(client)}…`;
  if (update.interrupted || update.ok == null) return `${name} 更新结果未知，请核对当前版本。`;
  if (update.ok) {
    const version = update.after;
    if (!version) return `${name} 更新命令已完成，未读到当前版本。`;
    if (update.before && update.before !== version) return `${name} 已更新 ${update.before} → ${version}。`;
    if (client.latest && !client.latest_state && compareVersions(version, client.latest) >= 0) {
      return `${name} 已是最新版本 ${version}。`;
    }
    return `${name} 更新命令已完成，当前${update.before ? '仍' : '版本'}为 ${version}。`;
  }
  const lines = String(update.output || '').trim().split('\n');
  const reason = lines.find(line => /error|failed|denied|timed? out|失败|错误|无法|超时|已终止/i.test(line))
    || lines.at(-1);
  const code = update.code == null ? '' : `（退出码 ${update.code}）`;
  return `${name} 更新失败${code}${reason ? `：${reason}` : '。'}`;
}

// 每个客户端保留独立结果。即使更新后探测不到可执行文件、矩阵中只剩“无”，也能查看命令输出。
function renderClientResults(box, machines) {
  let panel = $('#client-results');
  if (!panel) {
    panel = document.createElement('details');
    panel.id = 'client-results';
    panel.className = 'setting-note';
    panel.append(document.createElement('summary'));
    box.after(panel);
  }
  const previous = new Map([...panel.querySelectorAll('details')].map(item => [item.dataset.key, item]));
  for (const target of machines) {
    const entry = machineClients.get(target.id);
    if (!entry) continue;
    for (const client of entry.results.values()) {
      const key = JSON.stringify([target.id, client.id]);
      let item = previous.get(key);
      if (!item) {
        item = document.createElement('details');
        item.dataset.key = key;
        item.className = 'setting-note';
        item.append(document.createElement('summary'), document.createElement('pre'));
        panel.append(item);
      }
      previous.delete(key);
      const update = client.update;
      item.dataset.state = (update.running ? entry.error : !update.ok) ? 'error' : 'ok';
      const summary = clientUpdateSummary(target, client, entry.error);
      if (item.firstChild.textContent !== summary) item.firstChild.textContent = summary;
      const time = update.started_at ? new Date(update.started_at * 1000).toLocaleString('zh-CN') : '';
      const detail = [time, update.output, !client.installed && client.detail].filter(Boolean).join('\n');
      if (item.lastChild.textContent !== detail) item.lastChild.textContent = detail;
    }
  }
  for (const item of previous.values()) item.remove();
  const count = panel.childElementCount - 1;
  panel.hidden = !count;
  panel.firstChild.textContent = `最近更新（${count}）`;
}

function scheduleMachineClients(target) {
  clearTimeout(machineClientPolls.get(target.id));
  machineClientPolls.delete(target.id);
  const entry = machineClients.get(target.id);
  if (![...entry.results.values()].some(client => client.update.running)
      && (entry.error || !entry.clients?.some(client => client.latest_state === 'pending'))) return;
  machineClientPolls.set(target.id, setTimeout(() => {
    machineClientPolls.delete(target.id);
    if (entry.error && (!$('#settings-dialog').open || $('#settings-machines').hidden)) return;
    const current = machineTargets().find(item => item.id === target.id && item.enabled !== false);
    if (current) void loadMachineClients(current);
  }, CLIENT_POLL_MS));
}

function machineClientEntry(target) {
  const entry = machineClients.get(target.id) || {
    clients: null, error: '', seq: 0, submitting: new Set(), results: new Map(),
  };
  machineClients.set(target.id, entry);
  return entry;
}

async function loadMachineClients(target) {
  const entry = machineClientEntry(target);
  // 更新开始后才发出的答复才算数：早先那次读取若晚到，会把本地刚标上的
  // "更新中"当成已结束，报出上一次更新的结果
  const seq = ++entry.seq;
  entry.loading = true;
  if (!entry.clients) renderClientMatrix();
  try {
    const response = await fetch(appUrl(machineApi(target, 'api/clients')), {cache: 'no-store'});
    const data = await response.json().catch(() => ({}));
    if (seq !== entry.seq) return;
    entry.offline = data.node_offline || [502, 503, 504].includes(response.status);
    if (response.status === 404 && !data.code) throw new Error('这台机器的 SessionDock 版本不支持查看客户端');
    if (!response.ok || data.error) throw new Error(data.error || `请求失败（HTTP ${response.status}）`);
    if (!Array.isArray(data.clients)) throw new Error('未收到客户端列表');
    const recovering = !!entry.error;
    entry.clients = data.clients;
    entry.error = '';
    // 刚提交的更新可能在第一次读取时就已结束。旧节点重启、配置撤销时也可能找不到记录。
    for (const [id, previous] of entry.results) {
      if (!previous.update.running || entry.submitting.has(id)) continue;
      const found = entry.clients.find(client => client.id === id);
      const current = found?.update ? found : {...previous,
        update: {interrupted: true, output: '节点未返回本次更新记录。'}};
      if (!current.update.running || recovering) {
        setMachineNote(clientUpdateSummary(target, current), !current.update.running && !current.update.ok);
      }
      entry.results.set(id, current);
    }
    for (const client of entry.clients) {
      if (client.update && !entry.submitting.has(client.id)) entry.results.set(client.id, client);
    }
  } catch (error) {
    if (seq !== entry.seq) return;
    entry.error = error.message || String(error);
    for (const client of entry.results.values()) {
      if (client.update.running) setMachineNote(clientUpdateSummary(target, client, entry.error), true);
    }
  } finally {
    if (seq === entry.seq) entry.loading = false;
  }
  renderClientMatrix();
  scheduleMachineClients(target);
}

// 版本号按数字段比较；核心相同时带预发布后缀的更旧。无法比较时当作相同。
function compareVersions(a, b) {
  const parts = v => String(v).split('-')[0].split('.').map(n => parseInt(n, 10));
  const [x, y] = [parts(a), parts(b)];
  for (let i = 0; i < Math.max(x.length, y.length); i++) {
    const d = (x[i] || 0) - (y[i] || 0);
    if (Number.isNaN(d)) return 0;
    if (d) return Math.sign(d);
  }
  return String(a).includes('-') === String(b).includes('-') ? 0 : String(a).includes('-') ? -1 : 1;
}

// 列只含至少一台机器装了的客户端；行是启用的机器，机器列表的顺序
function renderClientMatrix() {
  const box = $('#client-matrix');
  if (!box) return;
  const machines = machineTargets().filter(target => target.enabled !== false);
  const installed = entry => (entry?.clients || []).filter(client => client.installed);
  const sources = Object.keys(SESSIONDOCK_CLIS).filter(source =>
    machines.some(target => installed(machineClients.get(target.id)).some(client => client.source === source)));
  box.textContent = '';
  renderClientResults(box, machines);
  if (!machines.length) return;
  const table = document.createElement('table');
  table.className = 'client-matrix';
  const head = table.createTHead().insertRow();
  for (const label of ['机器', ...sources.map(source => SOURCES[source]?.name || source)]) {
    const th = document.createElement('th');
    th.scope = 'col';
    th.textContent = label;
    head.append(th);
  }
  const body = table.createTBody();
  for (const target of machines) {
    const row = body.insertRow();
    row.dataset.machine = target.id;
    const name = document.createElement('th');
    name.scope = 'row';
    name.title = target.name;
    const swatch = document.createElement('span');
    swatch.className = 'machine-swatch';
    swatch.dataset.nodeColor = target.color;
    name.append(swatch, document.createTextNode(target.name));
    row.append(name);
    const entry = machineClients.get(target.id);
    const pending = entry && [...entry.results.values()].some(client => client.update.running);
    const status = entry?.error && !pending ? (entry.offline ? '离线' : '读取失败')
      : !entry?.clients ? '…' : '';
    if (status) {
      const cell = row.insertCell();
      cell.colSpan = Math.max(1, sources.length);
      cell.className = 'client-status';
      cell.textContent = status;
      if (entry?.error) cell.title = entry.error;
      continue;
    }
    for (const source of sources) {
      const client = installed(entry).find(item => item.source === source);
      const cell = row.insertCell();
      cell.dataset.clientSource = source;
      if (client) fillClientCell(cell, target, client, entry);
      else {
        cell.className = 'client-missing';
        cell.textContent = '无';
        cell.title = entry.clients.find(item => item.source === source)?.detail || '未配置';
      }
    }
  }
  box.append(table);
}

// 不同平台或发布渠道的版本号不能互相比较。查询中或失败时不拿旧的缓存结论高亮。
function fillClientCell(cell, target, client, entry) {
  const running = entry.submitting.has(client.id) || !!entry.results.get(client.id)?.update.running;
  const latest = !entry.error && !client.latest_state && client.latest;
  const outdated = client.version && latest && compareVersions(client.version, latest) < 0;
  cell.dataset.state = entry.error ? 'unknown' : running ? 'running' : outdated ? 'outdated'
    : client.version && latest ? 'current' : 'unknown';
  const version = document.createElement('code');
  version.className = 'client-version';
  version.textContent = client.version || '?';
  const button = document.createElement('button');
  button.type = 'button';
  button.className = 'client-update';
  button.textContent = entry.error ? '?' : running ? '…' : '↑';
  button.disabled = running || !!entry.error;
  button.setAttribute('aria-label', `更新 ${target.name} 上的 ${clientName(client)}`);
  button.onclick = () => void updateMachineClient(target, client);
  const lookup = client.latest_state === 'pending' ? '正在查询最新版本'
    : client.latest_state === 'failed' ? '最新版本查询失败' : '';
  const tips = [client.detail || '', entry.error || lookup ||
    (running ? '正在更新' : outdated ? `可更新到 ${latest}`
      : cell.dataset.state === 'current' ? `已是最新（${latest}）` : '未查到最新版本')];
  if (client.update && !running) {
    tips.push(clientUpdateSummary(target, client));
    if (client.update.output) tips.push(client.update.output);
  }
  cell.title = tips.filter(Boolean).join('\n\n');
  const wrap = document.createElement('span');
  wrap.className = 'client-cell';
  wrap.append(version, button);
  cell.append(wrap);
}

async function updateMachineClient(target, client) {
  const entry = machineClientEntry(target);
  if (entry.error || entry.submitting.has(client.id) || entry.results.get(client.id)?.update.running) return;
  // 版本轮询会替换整张表和 client 对象，提交状态单独按客户端记录。
  entry.submitting.add(client.id);
  const name = `${target.name}：${clientName(client)}`;
  setMachineNote(`${name} 正在提交更新…`);
  renderClientMatrix();
  try {
    const response = await fetch(appUrl(machineApi(target, 'api/clients/update')), {
      method: 'POST', headers: {'Content-Type': 'application/json'},
      body: JSON.stringify({id: client.id}),
    });
    const data = await response.json().catch(() => ({}));
    const alreadyRunning = response.status === 409 && data.code === 'client_update_running';
    if (!alreadyRunning && (data.node_offline || response.status >= 400 && response.status < 500)) {
      setMachineNote(`${name} 更新未提交：${data.error || `HTTP ${response.status}`}`, true);
      return;
    }
    if (!alreadyRunning && (!response.ok || data.error || !data.started)) {
      throw new Error(data.error || `请求失败（HTTP ${response.status}）`);
    }
    // 回执之后只采信新的读取，不继承同一客户端上一次命令的输出。
    const current = {...client, update: {running: true}};
    entry.results.set(client.id, current);
    setMachineNote(clientUpdateSummary(target, current));
    entry.seq++;
    entry.loading = false;
    entry.error = '';
  } catch (error) {
    setMachineNote(`${name} 未确认是否受理，请先核对更新记录（${error.message || error}）。`, true);
    void loadMachineClients(target);
  } finally {
    entry.submitting.delete(client.id);
    renderClientMatrix();
    scheduleMachineClients(target);
  }
}

// 两类请求的路径不同：展示属性是中央自己的接口，终端后端要转发给那台机器。
async function machineSettingsRequest(url, body) {
  const traceId = requestId(), started = performance.now();
  try {
    const data = await postJson(url, body, {
      checkError: true, fallback: s => `请求失败（HTTP ${s}）`,
      headers: {'X-SessionDock-Page': AUDIT_PAGE_ID, 'X-SessionDock-Trace': traceId},
    });
    browserAuditEvent('settings.saved', {url, status: 200, duration_ms: performance.now() - started}, {traceId});
    return data;
  } catch (error) {
    browserAuditEvent('settings.save_failed', {url, status: error.status ?? null, duration_ms: performance.now() - started},
      {traceId, severity: 'error'});
    throw error;
  }
}

async function machinePost(url, body, control) {
  control.disabled = true;
  setMachineNote('正在保存…');
  try {
    return await machineSettingsRequest(url, body);
  } finally {
    control.disabled = false;
  }
}

// ---- 机器顺序：指针拖动 + 方向键 ----
let machineDrag = null;
let machineOrderTimer = 0;
let machineOrderVersion = 0;   // 每次用户排序 +1；旧保存的重画不覆盖更新的顺序

function startMachineDrag(event, row, grip) {
  if (event.button !== 0 || machineDrag) return;
  event.preventDefault();
  const rows = $('#machine-rows');
  const before = [...rows.children].map(r => r.dataset.machine);
  machineDrag = {row, grip, before};
  row.classList.add('dragging');
  // 监听放在 document 上：行一被 insertBefore 挪动，浏览器就会释放指针捕获，
  // 捕获在把手上的话第一次换位之后就收不到 pointermove 了
  const move = e => {
    if (e.pointerId !== event.pointerId) return;
    // 拿指针所在的那一行当目标：在它上半就插到它前面，下半就插到它后面
    const y = e.clientY;
    for (const other of rows.children) {
      if (other === row) continue;
      const r = other.getBoundingClientRect();
      if (y < r.top || y > r.bottom) continue;
      const after = y > r.top + r.height / 2;
      const want = after ? other.nextSibling : other;
      if (want !== row && want !== row.nextSibling) rows.insertBefore(row, want);
      break;
    }
  };
  const finish = e => {
    if (e.pointerId !== event.pointerId) return;
    document.removeEventListener('pointermove', move);
    document.removeEventListener('pointerup', finish);
    document.removeEventListener('pointercancel', finish);
    row.classList.remove('dragging');
    const dragged = machineDrag;
    machineDrag = null;
    const after = [...rows.children].map(r => r.dataset.machine);
    if (after.join() !== dragged.before.join()) { machineOrderVersion++; void saveMachineOrder(after); }
  };
  document.addEventListener('pointermove', move);
  document.addEventListener('pointerup', finish);
  document.addEventListener('pointercancel', finish);
}

function moveMachineRow(row, step) {
  const rows = $('#machine-rows');
  const target = step < 0 ? row.previousElementSibling : row.nextElementSibling?.nextElementSibling;
  if (step < 0 && !row.previousElementSibling) return;
  if (step > 0 && !row.nextElementSibling) return;
  rows.insertBefore(row, target || null);
  row.querySelector('.machine-grip')?.focus();
  machineOrderVersion++;
  // 顺序在按键当下就定下来：防抖期间若有一次周期性的机器列表刷新重画了行，
  // 定时器再去读 DOM 会拿到服务端的旧顺序，把用户刚按出来的顺序提交丢。
  const ids = [...rows.children].map(r => r.dataset.machine);
  clearTimeout(machineOrderTimer);   // 连按几下只提交最后的顺序
  machineOrderTimer = setTimeout(() => {
    machineOrderTimer = 0;
    void saveMachineOrder(ids);
  }, 400);
}

async function saveMachineOrder(ids) {
  // 一次保存的"重载 + 重画"只在没有更新的用户排序时进行：拖动后的重载若晚于
  // 紧接着的键盘排序，重画会把新顺序盖回旧的，随后的防抖保存再把旧顺序提交上去。
  const version = machineOrderVersion;
  const current = () => version === machineOrderVersion;
  try {
    const data = await machineSettingsRequest('api/nodes/order', {ids});
    setMachineNote('顺序已保存。');
    if (!current()) return;             // 更新的排序正在保存，它会自己重载
    Nodes.machines = data.machines;
    await loadNodes();                  // 机器筛选和新建会话下拉跟着换顺序
    if (current()) renderMachineSettings();
  } catch (error) {
    setMachineNote(`顺序保存失败：${error.message || error}`, true);
    if (!current()) return;
    await loadNodes().catch(() => {});
    if (current()) renderMachineSettings();   // 回到服务端仍然认的顺序
  }
}

async function saveMachine(target, patch, control) {
  if (target.local) return;                 // 本机模式没有注册表，没有可改的机器身份
  const before = {name: target.name, color: target.color, enabled: target.enabled !== false};
  if ((patch.name ?? target.name) === target.name && (patch.color ?? target.color) === target.color
      && (patch.enabled ?? before.enabled) === before.enabled) return;
  try {
    const data = await machinePost(`api/nodes/${target.id}/display`, patch, control);
    Object.assign(target, {name: data.node.name, color: data.node.color, enabled: data.node.enabled});
    const node = Nodes.list.find(n => n.id === target.id);
    if (node) Object.assign(node, {name: data.node.name, color: data.node.color});
    if (data.node.enabled !== before.enabled) {
      // 机器出现或消失：机器筛选、会话列表、终端能力都要按新的机器集合重来
      setMachineNote(data.node.enabled ? `已重新接入 ${data.node.name}，正在检查…`
        : `已停用 ${data.node.name}：不显示、不检查，视同不存在。`);
      await loadNodes();
      renderMachineSettings();
      await Promise.allSettled([loadSessions(true), refreshLive(true),
        typeof loadTermList === 'function' ? loadTermList() : null]);
      renderMachineSettings();
      return;
    }
    setMachineNote(`已保存 ${data.node.name}。`);
    if (typeof renderNodes === 'function') renderNodes();
    renderMachineSettings();
  } catch (error) {
    if (control.type === 'checkbox') control.checked = before.enabled;
    else if (control.tagName === 'INPUT') control.value = before.name;
    else renderMachineSettings();       // 色块回到服务端仍然认的那个颜色
    setMachineNote(`保存失败：${error.message || error}`, true);
  }
}

// 控制台粘贴文件：默认关；开启后粘贴的文件存入会话目录并把路径填入终端（term.js）。
function consolePasteFilesEnabled() {
  return store.get('consolePasteFiles', false) === true;
}

function showSettingsTab(name) {
  if (!['appearance', 'features', 'machines'].includes(name)) name = 'appearance';
  for (const tab of document.querySelectorAll('.settings-tab')) {
    const on = tab.dataset.tab === name;
    tab.classList.toggle('on', on);
    tab.ariaSelected = String(on);
    tab.tabIndex = on ? 0 : -1;
  }
  $('#settings-appearance').hidden = name !== 'appearance';
  $('#settings-features').hidden = name !== 'features';
  $('#settings-machines').hidden = name !== 'machines';
  $('#settings-sub').textContent = name === 'machines'
    ? '机器设置保存在中央服务端，所有浏览器一致'
    : name === 'features' ? '功能偏好保存在此浏览器' : '界面偏好保存在浏览器';
  store.set('settingsTab', name);
  if (name === 'machines') renderMachineSettings(true);
}

const settingsTabs = [...document.querySelectorAll('.settings-tab')];
for (const [index, tab] of settingsTabs.entries()) {
  tab.onclick = () => showSettingsTab(tab.dataset.tab);
  tab.onkeydown = event => {
    const last = settingsTabs.length - 1;
    const next = {ArrowLeft: index === 0 ? last : index - 1,
      ArrowRight: index === last ? 0 : index + 1, Home: 0, End: last}[event.key];
    if (next === undefined) return;
    event.preventDefault();
    for (const candidate of settingsTabs) candidate.tabIndex = candidate === settingsTabs[next] ? 0 : -1;
    settingsTabs[next].focus();
  };
}

$('.settings-tabs').addEventListener('focusout', event => {
  if (event.currentTarget.contains(event.relatedTarget)) return;
  for (const tab of settingsTabs) tab.tabIndex = tab.ariaSelected === 'true' ? 0 : -1;
});

for (const select of document.querySelectorAll('[data-agent-start-mode]')) {
  select.onchange = () => {
    store.set('agentStartMode.' + select.dataset.agentStartMode, select.value);
    refreshSessionRunControls();
  };
}

function openSettings() {
  for (const select of document.querySelectorAll('[data-agent-start-mode]'))
    select.value = agentStartMode(select.dataset.agentStartMode);
  applyInterfaceScale();
  $('#setting-font').value = store.get('font', 'ubuntu');
  $('#setting-theme').value = store.get('theme', 'system');
  $('#setting-list-path').value = timelineTintOnly ? 'tint' : 'full';
  $('#setting-cache').value = String(cacheLimitMb);
  $('#setting-sleep').value = String(SessionDockSleep.minutes);
  $('#setting-stop-concurrency').value = String(sessionStopConcurrency());
  $('#setting-cleanup-days').value = String(sessionCleanupDays());
  $('#setting-console-paste-files').checked = consolePasteFilesEnabled();
  setMachineNote('');
  showSettingsTab(store.get('settingsTab', 'appearance'));
  $('#settings-dialog').showModal();
}

$('#settings').onclick = openSettings;
$('#settings-dialog').addEventListener('click', e => {
  if (e.target === $('#settings-dialog')) $('#settings-dialog').close();
});
let scaleSliderActive = false;
$('#setting-scale').onpointerdown = e => {
  scaleSliderActive = true;
  showScaleIndicator(e.target.value, true);
};
$('#setting-scale').oninput = e => {
  applyInterfaceScale(e.target.value, true);
  showScaleIndicator(e.target.value, scaleSliderActive);
};
const finishScaleSlider = () => {
  if (!scaleSliderActive) return;
  scaleSliderActive = false;
  showScaleIndicator(interfaceScale());
};
window.addEventListener('pointerup', finishScaleSlider);
window.addEventListener('pointercancel', finishScaleSlider);
$('#setting-scale').onblur = finishScaleSlider;
$('#setting-scale-reset').onclick = () => {
  applyInterfaceScale(100, true);
  showScaleIndicator(100);
};
$('#setting-font').onchange = e => applyFont(e.target.value, true);
$('#setting-theme').onchange = e => applyTheme(e.target.value, true);
$('#setting-list-path').onchange = e => setTimelineTintOnly(e.target.value === 'tint');
$('#setting-cache').onchange = e => {
  cacheLimitMb = Math.max(0, +e.target.value || 0);
  CACHE_MAX_BYTES = cacheLimitMb ? cacheLimitMb * 1024 * 1024 : Infinity;
  store.set('cacheMb', cacheLimitMb);
  trimCache();
};
$('#setting-stop-concurrency').onchange = e => store.set('stopConcurrency', Number(e.target.value));
$('#setting-cleanup-days').onchange = e => {
  const days = Number(e.target.value);
  if (Number.isInteger(days) && days > 0) store.set('cleanupDays', days);
  e.target.value = String(sessionCleanupDays());
  paintCleanupCount();
};
$('#setting-console-paste-files').onchange = e => store.set('consolePasteFiles', e.target.checked === true);

(() => {
  const entry = $('#quota-open');
  if (!entry || entry.dataset.quotaLazyBound === '1') return;
  entry.dataset.quotaLazyBound = '1';
  let loadQuotas = null;
  const ensureQuotas = () => loadQuotas ||= Promise.all([
    SessionDockAssets.style('quotas.css'),
    SessionDockAssets.script('cycle-usage.js'),
    SessionDockAssets.script('quotas.js'),
  ]).catch(error => { loadQuotas = null; throw error; });
  entry.addEventListener('click', event => {
    event.preventDefault();
    $('#quota-dialog')?.remove();
    const dialog = document.createElement('dialog');
    dialog.id = 'quota-dialog';
    dialog.className = 'app-dialog';
    dialog.setAttribute('aria-labelledby', 'quota-title');
    dialog.innerHTML = '<div class="quota-panel"><div class="modal-head"><h2 id="quota-title">Agent 用量</h2><button id="quota-refresh" class="btn" type="button">刷新</button><button class="modal-close" type="button" aria-label="关闭">×</button></div><div id="quota-tabs" class="quota-tabs" role="tablist" aria-label="Agent 类型" hidden></div><div class="quota-body"><p id="quota-status" role="status">正在加载用量视图…</p><div id="quota-agents"></div></div></div>';
    dialog.querySelector('.modal-close').onclick = () => dialog.close();
    dialog.addEventListener('click', e => { if (e.target === dialog) dialog.close(); });
    dialog.addEventListener('close', () => dialog.remove(), {once: true});
    document.body.append(dialog);
    dialog.showModal();
    void ensureQuotas().then(() => {
      if (dialog.isConnected && typeof initQuotas === 'function') void initQuotas(dialog);
    }).catch(error => {
      if (!dialog.isConnected) return;
      const status = dialog.querySelector('#quota-status');
      if (status) status.textContent = `加载用量视图失败：${error.message || error}`;
    });
  });
})();
