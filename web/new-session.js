'use strict';

// ---------------------------------------------------------------- 新建会话
function windowsSessionDir(path) {
  return isWindowsDrivePath(path) || /^(?:\\\\|\/\/)[^\\/]+[\\/][^\\/]+/.test(path);
}

function absoluteSessionDir(path) {
  return path.startsWith('/') || windowsSessionDir(path);
}

function suggestedSessionDir(cwd) {
  if (!absoluteSessionDir(cwd)) return false;
  const path = cwd.replace(/\/+$/, '') || '/';
  // CLI/SDK 经常在这些易失根目录里生成一次性测试会话。它们仍属于会话
  // 历史，但不该因一次自动任务污染“最近使用”的新建目录建议。
  return !['/tmp', '/var/tmp', '/dev/shm'].some(
    root => path === root || path.startsWith(root + '/'));
}

function commonSessionDirs(includeOtherNodes = false) {
  const dirs = new Map();
  const rowFor = cwd => {
    const key = cwdPathKey(cwd);
    if (!dirs.has(key)) dirs.set(key, { cwd, count: 0, updated: '' });
    return dirs.get(key);
  };
  for (const s of S.sessions) {
    if (s.nest_parent?.sid || s.agent_id) continue;
    if (HUB_MODE && !includeOtherNodes && s.node_id !== newNodeId()) continue;
    const cwd = String(s.cwd || '');
    if (!suggestedSessionDir(cwd)) continue;
    const row = rowFor(cwd);
    row.count++;
    if ((s.updated || '') > row.updated) row.updated = s.updated || '';
  }
  const keys = includeOtherNodes && HUB_MODE
    ? [...new Set([newDirsKey(), ...Nodes.machines.map(node => 'newDirs.' + node.id)])]
    : [newDirsKey()];
  for (const key of keys) {
    for (const [i, cwd] of store.get(key, []).entries()) {
      if (typeof cwd !== 'string' || !absoluteSessionDir(cwd)) continue;
      const row = rowFor(cwd);
      row.recent = Math.max(row.recent || 0, 20 - i);
    }
  }
  const home = newNodeCapabilities().home;
  if (home) rowFor(home);
  return [...dirs.values()].sort((a, b) =>
    (b.recent || 0) - (a.recent || 0) || b.count - a.count
    || (a.updated < b.updated ? 1 : a.updated > b.updated ? -1 : 0)
    || a.cwd.localeCompare(b.cwd));
}

function currentSessionCwd() {
  return S.sessions.find(row => row.uid === S.sel)?.cwd
    || T.pending.find(row => pendingUid(row.name) === S.sel)?.cwd || '';
}

// 当前会话目录与其他机器的候选须先确认存在；沿用普通最近/常用排序。
// 每次打开或切换机器重新检查，过期响应不能覆盖新的目录列表。
let commonCwdRun = 0;
async function loadSharedCwdOptions() {
  const run = ++commonCwdRun, node = newNodeId();
  const canCheck = newNodeCapabilities().enabled
    && SessionDockCapabilities.allows('terminal_complete_dir');
  const selectedKey = cwdPathKey(currentSessionCwd());
  const known = new Set(cwdCompletion.common.map(row => cwdPathKey(row.cwd))
    .filter(key => key !== selectedKey));
  const candidates = canCheck ? commonSessionDirs(true) : cwdCompletion.common;
  const pending = canCheck ? candidates.filter(row => !known.has(cwdPathKey(row.cwd))) : [];
  const current = () => run === commonCwdRun && node === newNodeId()
    && $('#new-session-dialog').open;
  // 一次检查整批路径，不能把每个历史目录都变成一次跨机器补全请求。
  // 即使没有待检查路径，也等打开弹窗的同步步骤完成后再检查 current()。
  const existing = await (pending.length
    ? newNodeExistingDirs(pending.map(row => row.cwd), node) : []);
  for (const path of existing) {
    known.add(cwdPathKey(path));
  }
  if (!current()) return;
  cwdCompletion.common = canCheck
    ? candidates.filter(row => known.has(cwdPathKey(row.cwd))) : candidates;
  cwdCompletion.commonLoading = false;
  if (!$('#new-cwd-picker').hidden) {
    // 打开时即使继承了目录，也保持推荐列表；只有用户输入才切到匹配。
    if (cwdCompletion.mode === 'common') renderCommonCwdOptions();
    else scheduleCwdCompletions();
  }
}

const CWD_COMPLETION_DELAY = 120;
const cwdCompletion = {
  timer: null, abort: null, sequence: 0,
  rows: [], completions: [], forValue: '', active: -1, mode: 'common', common: [], commonLoading: false,
};

function canCompleteCwd(value) {
  const path = String(value || '').trim();
  return absoluteSessionDir(path) || path === '~' || /^~[\\/]/.test(path);
}

function cancelCwdCompletionRequest() {
  if (cwdCompletion.timer) clearTimeout(cwdCompletion.timer);
  cwdCompletion.timer = null;
  cwdCompletion.abort?.abort();
  cwdCompletion.abort = null;
  cwdCompletion.sequence++;
}

function closeCwdPicker() {
  const input = $('#new-cwd'), picker = $('#new-cwd-picker');
  cancelCwdCompletionRequest();
  cwdCompletion.rows = [];
  cwdCompletion.completions = [];
  cwdCompletion.forValue = '';
  cwdCompletion.active = -1;
  $('#new-cwd-options').replaceChildren();
  picker.hidden = true;
  input.setAttribute('aria-expanded', 'false');
  input.removeAttribute('aria-activedescendant');
}

function cwdOption(path, meta = '', kind = 'recent') {
  return { path: String(path || ''), meta: String(meta || ''), kind };
}

function cwdPathKey(path) {
  // 只在匹配时统一 Windows 路径，显示、请求、提交都保留原文。
  let value = String(path || '');
  if (windowsSessionDir(value)) value = value.replaceAll('\\', '/').toLowerCase();
  return value === '/' ? value : value.replace(/\/+$/, '');
}

function matchingRecentCwdOptions(value = '') {
  const query = String(value || '').trim().toLocaleLowerCase();
  const windowsQuery = query.replaceAll('\\', '/');
  return cwdCompletion.common
    .filter(row => !query || (windowsSessionDir(row.cwd)
      ? row.cwd.replaceAll('\\', '/').toLocaleLowerCase().includes(windowsQuery)
      : row.cwd.toLocaleLowerCase().includes(query)))
    .map(row => cwdOption(row.cwd, row.count ? `${row.count} 个会话` : '', 'recent'));
}

function renderCwdOptions(value, recentRows, completionRows = [], completionNote = '') {
  const input = $('#new-cwd'), picker = $('#new-cwd-picker');
  const box = $('#new-cwd-options');
  const rawRecent = recentRows.map(row => typeof row === 'string'
    ? cwdOption(row, '', 'recent') : row);
  const rawCompletions = completionRows.map(row => typeof row === 'string'
    ? cwdOption(row, '', 'completion') : row);
  const completionFirst = absoluteSessionDir(value);
  const seen = new Set();
  const unique = rows => rows.filter(row => {
    const key = cwdPathKey(row.path);
    if (seen.has(key)) return false;
    seen.add(key);
    return true;
  });
  const completions = completionFirst ? unique(rawCompletions) : [];
  // 本机候选与跨机检查结果一起呈现，避免先显示一版再插入、重排。
  const recent = unique(cwdCompletion.commonLoading ? [] : rawRecent);
  if (!completionFirst) completions.push(...unique(rawCompletions));
  const options = completionFirst
    ? [...completions, ...recent] : [...recent, ...completions];
  cwdCompletion.mode = value ? 'matching' : 'common';
  cwdCompletion.rows = options.map(row => row.path);
  // recent 与建议中的同一路径只画一次，但它仍是文件系统补全候选；
  // Tab 计算公共前缀时不能因为视觉去重而把它漏掉。
  cwdCompletion.completions = rawCompletions.map(row => row.path);
  cwdCompletion.forValue = value;
  cwdCompletion.active = -1;
  box.replaceChildren();
  box.setAttribute('aria-busy', String(cwdCompletion.commonLoading));
  $('#new-cwd-options-title').textContent = value ? '匹配目录' : '最近使用';
  picker.hidden = false;

  const section = label => {
    const heading = document.createElement('div');
    heading.className = 'new-cwd-section';
    heading.setAttribute('role', 'presentation');
    heading.textContent = label;
    box.appendChild(heading);
  };
  const note = message => {
    const messageNode = document.createElement('div');
    messageNode.className = 'new-cwd-empty';
    messageNode.textContent = message;
    box.appendChild(messageNode);
  };
  const addOption = ({path, meta, kind}, index) => {
    const option = document.createElement('button');
    option.type = 'button';
    option.id = `new-cwd-option-${index}`;
    option.className = 'new-cwd-option';
    option.dataset.cwdKind = kind;
    option.dataset.cwdOption = String(index);
    option.setAttribute('role', 'option');
    option.setAttribute('aria-selected', 'false');
    option.title = path;
    const label = document.createElement('span');
    label.className = 'new-cwd-option-path';
    label.textContent = path;
    option.appendChild(label);
    if (meta) {
      const detail = document.createElement('span');
      detail.className = 'new-cwd-option-meta';
      detail.textContent = meta;
      option.appendChild(detail);
    }
    box.appendChild(option);
  };

  if (!value) {
    recent.forEach(addOption);
    if (!recent.length) note(cwdCompletion.commonLoading ? '正在读取目录…' : '还没有使用过的目录');
  } else {
    let offset = 0;
    const addGroup = (label, rows, empty = '') => {
      if (!rows.length && !empty) return;
      section(label);
      rows.forEach((row, index) => addOption(row, offset + index));
      offset += rows.length;
      if (!rows.length && empty) note(empty);
    };
    if (completionFirst) {
      addGroup('补全建议', completions, completionNote);
      addGroup('最近匹配', recent, cwdCompletion.commonLoading ? '正在读取目录…' : '');
    } else {
      addGroup('最近匹配', recent, cwdCompletion.commonLoading ? '正在读取目录…' : '');
      addGroup('补全建议', completions, completionNote);
    }
    if (!recent.length && !completions.length && !completionNote && !cwdCompletion.commonLoading) note('没有匹配的目录');
  }
  input.setAttribute('aria-expanded', 'true');
  input.removeAttribute('aria-activedescendant');
  $('#new-cwd-completion-status').textContent = options.length
    ? (value ? `${recent.length} 个最近匹配，${completions.length} 个补全建议`
             : `${recent.length} 个最近目录`)
    : (cwdCompletion.commonLoading ? '正在读取目录…' : completionNote || '没有匹配的目录');
}

function renderCommonCwdOptions() {
  renderCwdOptions('', matchingRecentCwdOptions());
}

function setCwdCompletionActive(step) {
  const rows = cwdCompletion.rows;
  if (!rows.length) return;
  const old = cwdCompletion.active;
  const next = old < 0
    ? (step > 0 ? 0 : rows.length - 1)
    : (old + step + rows.length) % rows.length;
  cwdCompletion.active = next;
  const options = [...$('#new-cwd-options').querySelectorAll('[data-cwd-option]')];
  options.forEach((option, index) => {
    const active = index === next;
    option.classList.toggle('active', active);
    option.setAttribute('aria-selected', String(active));
  });
  const option = options[next];
  $('#new-cwd').setAttribute('aria-activedescendant', option.id);
  option.scrollIntoView({ block: 'nearest' });
}

function setCwdValue(value, refresh = true) {
  const input = $('#new-cwd');
  newCwdCheck++;
  input.value = value;
  $('#new-session-error').textContent = '';
  input.focus();
  input.setSelectionRange(value.length, value.length);
  if (refresh) scheduleCwdCompletions();
}

function longestCommonPrefix(values) {
  if (!values.length) return '';
  let prefix = values[0];
  const windows = windowsSessionDir(prefix) || prefix.startsWith('~\\');
  const same = (a, b) => a === b || (windows && a.toLowerCase() === b.toLowerCase());
  for (const value of values.slice(1)) {
    let i = 0;
    while (i < prefix.length && i < value.length && same(prefix[i], value[i])) i++;
    prefix = prefix.slice(0, i);
    if (!prefix) break;
  }
  return prefix;
}

function applyCwdTabCompletion() {
  const input = $('#new-cwd');
  if (!cwdCompletion.rows.length) return;
  if (cwdCompletion.active >= 0) {
    setCwdValue(cwdCompletion.rows[cwdCompletion.active]);
    return;
  }
  const rows = cwdCompletion.completions;
  if (!rows.length) return;
  if (rows.length === 1) {
    setCwdValue(rows[0]);
    return;
  }
  const value = input.value.trim();
  const prefix = longestCommonPrefix(rows);
  if (prefix.length > value.length) {
    setCwdValue(prefix, false);
    cwdCompletion.forValue = prefix;
    $('#new-cwd-completion-status').textContent =
      `已补全公共前缀，仍有 ${rows.length} 个补全建议`;
  }
}

async function loadCwdCompletions(complete = false) {
  cancelCwdCompletionRequest();
  const input = $('#new-cwd');
  const value = input.value.trim();
  const recent = matchingRecentCwdOptions(value);
  if (!SessionDockCapabilities.allows('terminal_complete_dir')) {
    renderCwdOptions(value, recent, [], '请填写已配置白名单中的现有工作目录；不会自动创建目录。');
    return;
  }
  if (!canCompleteCwd(value)) {
    renderCwdOptions(value, recent);
    return;
  }
  const controller = new AbortController();
  const sequence = ++cwdCompletion.sequence;
  cwdCompletion.abort = controller;
  try {
    const params = new URLSearchParams({ path: value });
    const response = await fetch(appUrl(`api/term/complete-dir?${params}`),
      { signal: controller.signal, cache: 'no-store' });
    const data = await response.json();
    if (sequence !== cwdCompletion.sequence || input.value.trim() !== value) return;
    const rows = response.ok && Array.isArray(data.directories)
      ? data.directories.filter(path => typeof path === 'string' && canCompleteCwd(path)).slice(0, 24)
      : [];
    renderCwdOptions(value, recent, rows, response.ok
      ? (rows.length ? '' : '没有补全建议')
      : (data.error || '目录补全暂不可用'));
    if (complete) applyCwdTabCompletion();
  } catch (error) {
    if (error.name !== 'AbortError' && sequence === cwdCompletion.sequence) {
      renderCwdOptions(value, recent, [], '目录补全暂不可用');
    }
  } finally {
    if (cwdCompletion.abort === controller) cwdCompletion.abort = null;
  }
}

function scheduleCwdCompletions() {
  cancelCwdCompletionRequest();
  const value = $('#new-cwd').value.trim();
  if (!value) {
    renderCommonCwdOptions();
    return;
  }
  const recent = matchingRecentCwdOptions(value);
  if (!canCompleteCwd(value)) {
    renderCwdOptions(value, recent);
    return;
  }
  renderCwdOptions(value, recent, [], '正在查找目录…');
  cwdCompletion.timer = setTimeout(() => loadCwdCompletions(false), CWD_COMPLETION_DELAY);
}

// ---- 模型与推理强度选择器：每台机器、每个来源的 CLI 自己的列表 ----
// 新建会话和报告问题各用一个实例（元素 id 前缀不同）。两个控件始终在原位，
// 读取中/不可用时只是禁用并换文字，不改布局。
const modelCatalogs = new Map();

function fetchModelCatalog(node, source, options = {}) {
  const refresh = options?.refresh === true;
  const key = (HUB_MODE ? node + '|' : '') + source + '|' + agentStartMode(source);
  if (refresh) modelCatalogs.delete(key);
  if (!modelCatalogs.has(key)) {
    modelCatalogs.set(key, (async () => {
      try {
        const params = new URLSearchParams({source, ...(HUB_MODE ? {node} : {}), ...(refresh ? {refresh: '1'} : {})});
        const sdk = agentStartMode(source) === 'sdk' && source === 'codex' && SessionDockCapabilities.config.codex_sdk === true
          && (!HUB_MODE || Nodes.capabilities[node]?.codex_sdk === true);
        const native = agentStartMode(source) === 'sdk' && nativeSdkAvailable(source, node);
        const response = native
          ? await fetch(appUrl('api/native-sdk/models'),{method:'POST',headers:{'Content-Type':'application/json'},
            body:JSON.stringify({source,...(HUB_MODE?{_node:node}:{}),...(refresh?{refresh:true}:{})}),cache:'no-store'})
          : await fetch(appUrl(`${sdk ? 'api/codex-sdk/models' : 'api/term/models'}?${params}`), {cache: 'no-store'});
        const data = response.ok ? await response.json() : null;
        if (native) return data ? SdkUI.nativeSdkModelCatalog(data.raw || data, source) : null;
        if (sdk && Array.isArray(data?.raw?.data)) return SdkUI.codexModelCatalog(data.raw);
        return Array.isArray(data?.models) ? (source === 'agy' ? SdkUI.agyModelCatalog(data) : data) : null;
      } catch { return null; }
    })().then(catalog => {
      if (!catalog) modelCatalogs.delete(key); // 下次打开再试
      return catalog;
    }));
  }
  return modelCatalogs.get(key);
}

/** 模型按机器和来源记住；强度跨机器和弹窗共享，服务档位按弹窗、机器和模型记住。 */
function createModelPicker(prefix, {source, node, storeKey}) {
  const el = name => document.getElementById(`${prefix}-${name}`);
  const button = el('model'), label = el('model-label'), menu = el('model-menu');
  const select = el('effort');
  const refreshBtn = el('model-refresh');
  const tierSelect = el('service-tier');
  const picker = {catalog: null, key: '', model: '', effort: '', seq: 0};
  const tierKey = () => `${storeKey}Tier.${picker.key}|${picker.model}`;
  const info = id => picker.catalog?.models.find(model => model.id === id
    || model.variants && Object.values(model.variants).includes(id)) || null;
  const controls = (text, title, enabled) => {
    label.textContent = text;
    label.classList.toggle('default', !enabled);
    button.title = title;
    button.disabled = !enabled;
  };
  const setRefreshState = ({busy = false, disabled = busy, title = '刷新模型列表'} = {}) => {
    if (!refreshBtn) return;
    refreshBtn.disabled = disabled;
    if (busy) refreshBtn.setAttribute('aria-busy', 'true');
    else refreshBtn.removeAttribute('aria-busy');
    refreshBtn.title = title;
    refreshBtn.setAttribute('aria-label', title);
  };
  picker.apply = (model, effort, persist = false) => {
    const catalog = picker.catalog, chosen = info(model);
    const shown = chosen || info(catalog?.default_model);
    picker.model = shown?.id || '';
    const availableEfforts = shown?.efforts || catalog?.efforts || [];
    // Variant groups only allow combinations actually listed by Agy. Plain
    // models retain CLI-default/explicit flag behavior (no support metadata).
    const agy = source() === 'agy';
    const variants = shown?.variants;
    const efforts = agy && !variants && availableEfforts.length ? ['', ...availableEfforts] : availableEfforts;
    const priorEffort = variants && model !== shown.id
      ? Object.entries(variants).find(([, id]) => id === model)?.[0] : undefined;
    effort = priorEffort ?? effort;
    const effortKey = `modelEffort.${source()}|${picker.model}`;
    const remembered = store.get(effortKey, '');
    picker.effort = efforts.includes(effort) ? effort : efforts.includes(remembered) ? remembered
      : efforts.includes('high') ? 'high'
      : efforts.includes(shown?.default_effort) ? shown.default_effort : efforts[0] || '';
    const droidCliDefault = source() === 'droid' && agentStartMode(source()) === 'cli';
    const name = shown ? shown.name || shown.id : catalog?.models.length ? '选择模型' : droidCliDefault ? 'CLI 默认模型' : '模型不可用';
    controls(name, shown && shown.name !== shown.id ? `${shown.name}（${shown.id}）` : '模型：' + name,
      !!catalog?.models.length);
    const options = variants ? [...(Object.hasOwn(variants, '') ? [''] : []), ...catalog.efforts] : efforts;
    select.replaceChildren(...options.map(value => {
      const option = new Option((agy ? SdkUI.agyEffortLabel(value) : value) || 'CLI 默认', value);
      option.disabled = !efforts.includes(value);
      if (option.disabled) option.title = '该模型不提供此强度';
      return option;
    }));
    if (droidCliDefault && !options.length) select.add(new Option('CLI 默认强度', ''));
    select.value = picker.effort;
    select.disabled = !efforts.length;
    select.parentElement.title = efforts.length ? '推理强度' : '该 CLI 不支持选择推理强度';
    const tiers = source() === 'codex' && Array.isArray(shown?.service_tiers) ? shown.service_tiers : [];
    const tierOptions = CodexSdkControls.tierOptions(tiers);
    tierSelect.parentElement.hidden = tierOptions.length < 2;
    tierSelect.replaceChildren(new Option('配置默认', ''), ...tierOptions);
    const savedTier = store.get(tierKey(), '');
    tierSelect.value = !tierSelect.parentElement.hidden && tierOptions.some(option => option.value === savedTier)
      ? savedTier : '';
    if (persist) store.set(`${storeKey}.${picker.key}`, {model: picker.model});
    if (persist && (effort || source() === 'agy') && picker.model && efforts.includes(effort)) store.set(effortKey, effort);
  };
  picker.refresh = async (options = {}) => {
    const force = options?.force === true;
    const current = source(), where = node(), seq = ++picker.seq;
    picker.close();
    const nextKey = (HUB_MODE ? where + '|' : '') + current;
    if (!current || current === 'shell') {
      picker.key = nextKey;
      picker.catalog = null;
      picker.model = picker.effort = '';
      picker.apply('', '');
      controls('模型不可用', '终端会话不选择模型', false);
      setRefreshState({busy: false, disabled: true, title: '终端会话不选择模型'});
      return;
    }
    const prevCatalog = force && picker.key === nextKey ? picker.catalog : null;
    const prevModel = force && picker.key === nextKey ? picker.model : '';
    const prevEffort = force && picker.key === nextKey ? picker.effort : '';
    picker.key = nextKey;
    picker.catalog = null;
    picker.model = picker.effort = '';
    picker.apply('', '');
    controls(force ? '刷新模型…' : '读取模型…',
      force ? '正在重新探测并更新该 CLI 的模型列表' : '正在读取该 CLI 的模型列表', false);
    setRefreshState({busy: force, disabled: true, title: force ? '正在刷新模型列表…' : '正在读取模型列表…'});
    const catalog = await fetchModelCatalog(where, current, {refresh: force});
    if (seq !== picker.seq) return;
    if (!catalog?.models?.length && prevCatalog) {
      picker.catalog = prevCatalog;
      picker.apply(prevModel, prevEffort);
      setRefreshState({busy: false, disabled: false, title: '刷新失败，已保留原模型列表；点击重试'});
      return;
    }
    setRefreshState({busy: false, disabled: false, title: '刷新模型列表'});
    picker.catalog = catalog;
    const saved = store.get(`${storeKey}.${picker.key}`, {}) || {};
    picker.apply(prevModel || saved.model || '', prevEffort || undefined);
    if (!catalog) controls('模型不可用', '该机器没有返回模型列表，将使用 CLI 默认模型', false);
  };
  /** 请求体里的具体选择；目录不可用时才由 CLI 自行决定。 */
  picker.choice = () => {
    const variants = info(picker.model)?.variants;
    if (variants) return {model: variants[picker.effort]};
    return {...(picker.model ? {model: picker.model} : {}),
      ...(picker.effort ? {effort: picker.effort} : {}),
      ...(tierSelect.value ? {service_tier: tierSelect.value} : {})};
  };
  // 浮层与模型+强度这一组等宽，下方放不下时翻到上方。getBoundingClientRect 是缩放后的
  // 像素，写回 style 前除以界面缩放。
  const place = () => {
    const zoom = menu.currentCSSZoom || 1, gap = 4, edge = 8;
    const group = button.closest('.new-choice').getBoundingClientRect();
    const pick = button.getBoundingClientRect();
    const below = innerHeight - pick.bottom - gap - edge, above = pick.top - gap - edge;
    const up = below < 160 && above > below;
    menu.style.left = `${group.left / zoom}px`;
    menu.style.width = `${group.width / zoom}px`;
    menu.style.maxHeight = `${Math.max(0, up ? above : below) / zoom}px`;
    const top = up ? pick.top - gap - menu.getBoundingClientRect().height : pick.bottom + gap;
    menu.style.top = `${top / zoom}px`;
  };
  const options = ConversationUI.bindModelPicker(button, menu, {
    models: () => picker.catalog?.models || [],
    selected: () => picker.model,
    choose: id => picker.apply(id, undefined, true),
    favoriteScope: () => source(),
    place,
  });
  picker.close = options.close;
  addEventListener('resize', () => { if (options.isOpen()) place(); });
  addEventListener('scroll', e => { if (options.isOpen() && !menu.contains(e.target)) place(); }, true);
  select.onchange = e => picker.apply(picker.model, e.currentTarget.value, true);
  tierSelect.onchange = () => store.set(tierKey(), tierSelect.value);
  if (refreshBtn) refreshBtn.onclick = () => picker.refresh({force: true});
  const dialog = button.closest('dialog');
  dialog.addEventListener('pointerdown', e => {
    if (!button.parentElement.contains(e.target)) picker.close();
  });
  dialog.addEventListener('close', () => picker.close());
  return picker;
}

const NewModels = createModelPicker('new', {
  source: () => $('#new-session-dialog input[name="new-source"]:checked')?.value || '',
  node: () => newNodeId(), storeKey: 'newModel'});
const BugReportModels = createModelPicker('bug-report', {
  source: () => bugReportSource(), node: () => bugReportNode(), storeKey: 'bugReportModel'});

let newContinueOrigin = null;
function continueSessionEnabled() {
  if (!conversationSendEnabled()) return false;
  if (T.enabled && SessionDockCapabilities.allows('terminal_create')) return true;
  if (HUB_MODE) {
    return Nodes.list.some(node => node.online !== false && (
      Nodes.capabilities[node.id]?.codex_sdk === true
      || Object.values(Nodes.capabilities[node.id]?.native_sdks || {}).some(Boolean)
    ));
  }
  return SessionDockCapabilities.config.codex_sdk === true
    || Object.values(SessionDockCapabilities.config.native_sdks || {}).some(Boolean);
}

function nextContinuationTitle(title) {
  const text = String(title || '').trim();
  const suffix = /\s*(?:\((\d+)\)|（(\d+)）|\[(\d+)\]|［(\d+)］|【(\d+)】)\s*$/.exec(text);
  const base = suffix ? text.slice(0, suffix.index).trimEnd() : text;
  const number = suffix ? BigInt(suffix.slice(1).find(value => value !== undefined)) + 1n : 2n;
  return `${base} (${number < 2n ? 2n : number})`;
}

function openNewSessionDialog(origin = null) {
  // The ordinary button's click event is not a continuation source.
  newContinueOrigin = origin?.uid ? {...origin} : null;
  const dialog = $('#new-session-dialog');
  $('#new-session-title').textContent = newContinueOrigin ? '接续会话' : '新建会话';
  $('#continue-session-composer').hidden = !newContinueOrigin;
  $('#continue-session-reference').hidden = !newContinueOrigin;
  $('#continue-session-reference').textContent = newContinueOrigin
    ? `原会话：${newContinueOrigin.title || ''} · ${newContinueOrigin.sid}` : '';
  $('#continue-session-options').hidden = !newContinueOrigin;
  document.querySelectorAll('#continue-session-options input').forEach(input => { input.checked = true; });
  $('#continue-session-description').value = '';
  $('#new-session-form input[value="shell"]').closest('label').hidden = !!newContinueOrigin;
  closeCwdPicker();
  newCreateAttempt = null;
  modelCatalogs.clear(); // 每次打开都读一遍：CLI 升级或换配置后列表会变
  prepareNewNode();
  $('#new-cwd').value = PROJECT_VIEW.cwd || currentSessionCwd();
  if (newContinueOrigin) {
    void ConversationUI.ensureVoiceInput();
    const input = $(`#new-session-form input[value="${CSS.escape(newContinueOrigin.source)}"]`);
    if (input) input.checked = true;
  }
  refreshNewNodeFields();
  NewModels.refresh();
  dialog.showModal();
  if (PROJECT_VIEW.cwd && !newContinueOrigin) {
    $('#new-session-form input[name="new-source"]:checked:not(:disabled)')?.focus();
    return;
  }
  if (newContinueOrigin) closeCwdPicker();
  else renderCommonCwdOptions();
  setTimeout(() => {
    const input = newContinueOrigin ? $('#continue-session-description') : $('#new-cwd');
    autoGrow($('#continue-session-description'));
    input.focus();
    if (!newContinueOrigin) input.select();
  }, 0);
}

document.addEventListener('click', event => {
  if (!event.target.closest('[data-continue-session]') || !continueSessionEnabled()) return;
  const info = cache.get(viewKey(S.sel, S.agent))?.meta || S.sessions.find(row => row.uid === S.sel);
  if (info?.sid) openNewSessionDialog(info);
});

$('#continue-session-description').addEventListener('input', event => autoGrow(event.target));
$('#continue-session-description').addEventListener('keydown', event => {
  if (event.key === 'Enter' && !event.shiftKey && !event.isComposing && !MOBILE.matches) {
    event.preventDefault();
    $('#new-session-form').requestSubmit();
  }
});

function selectPendingSidebarRow(uid, added) {
  const row = added ? null : document.querySelector(`#side .item[data-uid="${CSS.escape(uid)}"]`);
  if (!row) {
    renderSide();
    return;
  }
  document.querySelectorAll('#side .item.sel').forEach(item => item.classList.remove('sel'));
  row.classList.add('sel');
}

function showNewSessionStage(info, {historyMode = 'push'} = {}) {
  if (!T.pendingModes.has(info.name)) T.pendingModes.set(info.name, T.mode);
  // 临时会话也必须完整切换视图；列表或字体慢时不能继续显示/操作旧终端。
  inflight?.abort();
  closeWatch();
  closeTermPane(true);
  progressDone();
  // create 返回后 term/list 可能还没拉完；先把服务端刚确认的新 tmux 放进本地
  // pending，详情页的终端切换、输入框和附件可以立即使用。
  const added = !T.pending.some(x => x.name === info.name);
  if (added) T.pending.push({ ...info, started: pendingStartedAt(info) });
  cancelSearch(true);
  S.sel = pendingUid(info.name);
  rememberComposerSession(composerDraft(S.sel), info);
  S.agent = null;
  store.set('sel', S.sel);
  store.set('agent', null);
  updateSessionUrl(S.sel, null, historyMode);
  // Clicking an existing pending row must reach term/claim immediately. A full
  // sidebar rebuild can take seconds for large histories and blocks attach.
  selectPendingSidebarRow(S.sel, added);
  showSessionCount(sidebarSessions().length);
  const src = SOURCES[info.source];
  const title = pendingTitle(info);
  setSessionPageTitle(title);
  disposeMessageObservers($('#msgs'));
  $('#detail').innerHTML = `<div class="dhead" data-uid="${esc(S.sel)}"><div class="dtitle">
    <button class="mobile-back" title="返回会话列表" aria-label="返回会话列表">←</button>
    <h2>${sessionHeaderIcon(info.source)}<span>${esc(title)}</span></h2>
    <div class="dhead-actions" aria-label="会话操作">
      ${consoleButtonMarkup()}
      ${sessionActionsMarkup(`
      <button class="session-menu-action" id="a-session-toggle" type="button"></button>
      <button class="session-menu-action" data-report-bug ${bugReportsEnabled() ? '' : 'hidden'} title="报告当前会话问题"
        aria-label="报告当前会话问题">${uiIcon('bug')}</button>
      <button class="session-menu-action danger" id="a-session-action" data-menu-only></button>
      `, `
    <div class="dmeta"><span id="mcount-total">0 条消息</span>
      ${info.node_name ? `<span class="meta-node node-badge" data-node-color="${nodeColor(info.node_name)}">${esc(info.node_name)}</span>` : ''}
      <span class="meta-secondary meta-cwd">${headDirectoryMarkup({...info, uid: S.sel})}</span>
      <span class="meta-source">${esc(src.name)}</span></div>`)}
    </div></div>
  </div><div id="msgs" class="msgs"><div class="empty new-session-wait">${esc(pendingStageMessage(info))}</div></div>`;
  paintHeadDirectory();
  stickBottom($('#msgs'), true);
  watchBottom($('#msgs'));
  PROJECT_VIEW.bindListButton($('#detail .mobile-back'), showMobileList);
  bindConsoleButton($('#a-term'), S.sel);
  renderPendingSessionAction(info);
  bindSessionActions($('#detail .dhead'));
  if (typeof auditDetailRendered === 'function') auditDetailRendered('new-session', {name: info.name});
  PROJECT_VIEW.setListOpen(false);
  showMobileDetail();
  T.uid = S.sel;
  renderComposer();
  renderTakeoverBtn();
}

// Bug-report worker rows (`kind: "bug-report"`) carry the manifest status so
// an injection failure is visible instead of a silently idle CLI.
const WORKER_STATUS_TEXT = {
  starting: '处理会话正在启动', injecting: '正在注入缺陷报告提示词', submitted: '已发送',
  submitted_unconfirmed: '提示词已粘贴，但未能确认提交', failed: '未发送，输入已保留',
};
function workerStatusMessage(info) {
  if (info?.kind !== 'bug-report' || !info.worker_status) return '';
  const text = WORKER_STATUS_TEXT[info.worker_status] || info.worker_status;
  return info.worker_error ? `${text}：${info.worker_error}` : text;
}

/** 启动型行（SSH 与代理的 receipt）唯一的状态来源。头部按钮、侧栏副标题、
 *  右键菜单和等待页文案都从这里取值，不各自拿 state/running 推断。
 *  本页刚观察到的宿主退出（T.ended，按实例）先于服务端落账生效，列表轮询
 *  回来一份仍写着 running 的旧行也不会把按钮翻回"停止"。 */
function pendingPhase(row) {
  if (!row) return 'gone';
  const ended = typeof T !== 'undefined' && T.ended?.get?.(`tmux:${row.name}`);
  if (ended && (!row.instance_id || ended.instanceId === row.instance_id)) return 'exited';
  if (row.state === 'exited') return 'exited';
  if (row.state === 'failed') return 'failed';
  if (terminalListUncertain(pendingUid(row.name))) return 'uncertain';
  if (row.state === 'cancel_requested') return 'stopping';
  if (row.state === 'uncertain') return 'uncertain';
  if (row.state === 'prepared' || row.state === 'starting') return 'starting';
  if (row.running === false || row.stale) return 'stopping';
  return 'running';
}

/** Sidebar meta text of a receipt-backed pending row (other rows keep "等待首条消息"). */
function pendingStateLabel(s) {
  if (!s.record_id) return '等待首条消息';
  if (s.kind === 'bug-report' && s.worker_status && s.worker_status !== 'starting'
      && pendingPhase(s) === 'running')
    return WORKER_STATUS_TEXT[s.worker_status] || s.worker_status;
  switch (pendingPhase(s)) {
    case 'exited': return '已结束';
    case 'failed': return '启动失败';
    case 'stopping': return '正在停止';
    case 'uncertain': return '运行状态不确定';
    case 'starting': return '正在启动';
    default: return s.source === 'shell' ? '交互式终端'
      : sessiondockCli(s.source)?.nativeHistory === false ? '在控制台查看回复' : '等待首条消息';
  }
}

// 等待页只说用户看得懂的事：启动、结束、停止、还没找到记录。关联方法、
// 证据和 uid 不出现在这里；后台每 1.5 s 自动重试关联，页面无需重试按钮。
const PENDING_RECORD_GRACE_MS = 60_000;
const pendingFirstInput = new Map();

function pendingStageMessage(info) {
  const worker = workerStatusMessage(info);
  if (worker) return worker;
  switch (pendingPhase(info)) {
    case 'starting': return '正在启动…';
    case 'exited': return info.source === 'shell' && !info.final_screen?.id ? '会话已结束，没有留下最后画面。' : '会话已结束。';
    case 'failed': return '启动失败。';
    case 'stopping': return '正在停止…';
    case 'uncertain': return '暂时无法确认会话状态。';
    default: break;
  }
  if (info.binding?.state === 'confirmed') return '正在打开会话…';
  if (info.source !== 'shell' && sessiondockCli(info.source)?.nativeHistory !== false
      && !info.declared_sid && pendingRecordMissing(info))
    return '会话在运行，但还没找到它的记录，终端可以继续用。';
  return '';
}

// "还没找到记录"只在用户真的从本页发过消息一分钟后才说；首个回车是唯一依据。
function pendingRecordMissing(info) {
  const at = pendingFirstInput.get(info.name);
  return at !== undefined && Date.now() - at >= PENDING_RECORD_GRACE_MS;
}

function notePendingInput(name) {
  if (pendingFirstInput.has(name) || !T.pending.some(row => row.name === name)) return;
  pendingFirstInput.set(name, Date.now());
  setTimeout(() => refreshPendingStage(name), PENDING_RECORD_GRACE_MS + 50);
}

function pendingSessionRow(name) {
  return (typeof pendingTmuxSessions === 'function' ? pendingTmuxSessions() : [])
    .find(row => row.name === name)
    || T.pending.find(row => row.name === name)
    || null;
}

/** SSH 会话和代理会话同一套结构：运行中是"停止"（先 Ctrl-D，再宿主停止；行保留、
 *  结束后留有最终画面），结束后是"删除"（discard，最终画面一并删）。其它待定行沿用"删除"（先停再丢弃）。 */
function pendingShellRunning(row) {
  return row?.source === 'shell' && pendingPhase(row) === 'running';
}

function pendingTitle(info) {
  return info?.title || `新建 ${SOURCES[info?.source]?.name || ''} 会话`;
}

function renderPendingSessionAction(info, button = $('#a-session-action')) {
  if (!button || S.sel !== pendingUid(info.name)) return;
  const current = pendingSessionRow(info.name) || { ...info, running: false, stale: true, state: 'exited' };
  paintSessionRunControl(button.closest('.dhead')?.querySelector('#a-session-toggle'),
    {...current, uid:pendingUid(info.name), pending:true});
  paintSessionDeleteAction({...current, uid:pendingUid(info.name), pending:true}, button);
}

function refreshPendingStage(name) {
  if (S.sel !== pendingUid(name)) return;
  const current = pendingSessionRow(name);
  if (!current) {
    renderPendingSessionAction({ name, source: 'shell' });
    return;
  }
  const wait = $('.new-session-wait');
  if (wait) wait.textContent = pendingStageMessage(current);
  renderPendingSessionAction(current);
  if (composerUid === pendingUid(name) && current.source !== 'shell'
      && ['exited', 'failed'].includes(current.state)
      && !$('#compose-items [data-conversation-restart]')) renderComposerItems();
}

/** 本页观察到宿主退出后，页面立刻进入结束态（头部"删除"、副标题"已结束"），
 *  并强制刷一次列表让服务端落账跟上；不等下一轮轮询。 */
function notePendingEnded(name) {
  const row = T.pending.find(row => row.name === name);
  if (row) { row.running = false; row.stale = true; }
  refreshPendingStage(name);
  if (row && typeof renderSide === 'function') renderSide();
  paintLive();
  void loadTermList(false, '', true);
}

/** 选中的启动型行在两次列表之间从服务端消失（另一个页面删了它）：详情页不能
 *  留着旧头部。 */
function pendingSelectionGone(name) {
  const info = T.pending.find(row => row.name === name) || { name };
  discardAbandonedNewSession(info);
  const detail = $('#detail');
  if (detail && !S.sel) {
    SessionContentView.close();
    detail.innerHTML = '<div class="empty">该会话已被删除。</div>';
  }
}

const pendingReceiptPayload = row => ({
  record_id: row.record_id, instance_id: row.instance_id, ...(HUB_MODE ? {_node: row.node_id} : {}),
});

async function stopPendingSession(info, button) {
  if (!await appConfirm(`停止会话「${pendingTitle(info)}」?\n\n停止后才可以删除会话记录。`)) return;
  if (button) button.disabled = true;
  try {
    const result = await post('api/term/kill', pendingReceiptPayload(info));
    if (result.error) throw new Error(result.error);
    const current = T.pending.find(row => row.record_id === info.record_id);
    if (current) Object.assign(current, result);
    paintLive();
    if (S.sel === pendingUid(info.name)) {
      const wait = $('.new-session-wait');
      if (wait) wait.textContent = '正在停止…';
    }
    await loadTermList();
  } catch (error) { await appAlert(error.message || '停止失败，请重试。'); }
  finally { if (button) button.disabled = false; }
}

async function deletePendingSession(info, button) {
  if (info.source === 'shell'
      && !await appConfirm(`删除会话「${pendingTitle(info)}」?\n\n会话记录和它的最终画面会一并删除，无法恢复。`)) return;
  if (button) button.disabled = true;
  try {
    await discardPendingSession(info);
    await loadTermList();
    if (typeof loadSessions === 'function') await loadSessions(true);
  } catch (error) { await appAlert(error.message || '删除失败，请重试。'); }
  finally { if (button) button.disabled = false; }
}

async function discardPendingSession(info) {
  // A finished receipt (exited/failed/cancelled) is dropped from the pending
  // view through `term/discard`; a running one must be stopped first.
  const current = T.pending.find(row => row.record_id === info.record_id) || info;
  if (current.running && !current.stale) {
    const result = await post('api/term/kill', pendingReceiptPayload(current));
    if (result.error) throw new Error(result.error);
    Object.assign(current, result);
  }
  const dropped = await post('api/term/discard', pendingReceiptPayload(current));
  if (dropped.error) throw new Error(dropped.error);
  discardAbandonedNewSession(info);
}

/** SSH/shell receipts have no conversation archive; the PTY is the session. */
function sessionIsPtyOnly(uid = S.sel) {
  if (!uid) return false;
  const row = [...(T.pending || []), ...(T.list || [])]
    .find(item => item.uid === uid || pendingUid(item.name) === uid);
  if (row) return row.source === 'shell';
  return typeof sessionTermMeta === 'function' && sessionTermMeta(uid)?.source === 'shell';
}

/** A CLI whose conversation SessionDock cannot read yet (OpenCode) shows its
 *  replies only in the PTY: the console leads the page like SSH, while the
 *  composer keeps the CLI's own send path and input checks. */
function sessionTerminalFirst(uid = S.sel) {
  if (sessionIsPtyOnly(uid)) return true;
  if (!uid) return false;
  const row = [...(T.pending || []), ...(T.list || [])]
    .find(item => item.uid === uid || pendingUid(item.name) === uid);
  const source = row?.source || (typeof sessionTermMeta === 'function' && sessionTermMeta(uid)?.source)
    || String(uid).split(':')[0];
  return sessiondockCli(source)?.nativeHistory === false;
}

async function openPendingSession(info, {historyMode = 'push'} = {}) {
  const pending = { ...info, name: info.tmuxName || info.name };
  showNewSessionStage(pending, {historyMode});
  // Agent 会话留在对话页，直到用户打开控制台。SSH 运行中默认 PTY 在
  // 输入框上方；结束后有最终画面则全幅只读显示。记住的布局优先。
  const running = pending.running && !pending.stale;
  const retained = T.views?.get(pending.name)?.keepOutput || T.views?.get(pending.name)?.ended;
  const remembered = T.openViews.has(pending.name) && running;
  const finalScreen = pending.source === 'shell' && pending.final_screen && !running;
  const noChat = !sessionHasChatView(pending.source, nodeOf(pendingUid(pending.name)));
  // 已结束但留有最终画面的 SSH 会话：控制台面板里只读显示它。
  if ((pending.source === 'shell' || sessiondockCli(pending.source)?.nativeHistory === false || noChat)
      && (running || retained || pending.final_screen))
    await openTermPane(pending.name, true, noChat ? 'full' : (remembered ? null : (finalScreen ? 'full' : 'collapsed')), true);
  else if (remembered)
    await openTermPane(pending.name, true, null, true);
  resolveNewSession(pending);
}

function discardAbandonedNewSession(info) {
  const uid = pendingUid(info.name);
  pendingFirstInput.delete(info.name);
  T.pending = (T.pending || []).filter(x => x.name !== info.name);
  T.list = (T.list || []).filter(x => x.name !== info.name);
  const sid = info.declared_sid;
  if (sid && Array.isArray(S.sessions)) {
    S.sessions = S.sessions.filter(session => String(session.sid) !== String(sid));
  }
  T.openViews.delete(info.name);
  store.set('termviews', [...T.openViews]);
  disposeTermView(info.name);

  const draft = composerDrafts.get(uid);
  for (const attachment of draft?.attachments || []) {
    if (attachment.preview) URL.revokeObjectURL(attachment.preview);
  }
  composerDrafts.delete(uid);
  deleteComposerDraftStorage(uid);
  if (composerUid === uid) composerUid = null;
  syncComposerUnloadProtection();

  if (S.sel === uid) {
    const previousMode = T.pendingModes.get(info.name);
    if (['normal', 'collapsed', 'full'].includes(previousMode)) T.mode = previousMode;
    S.sel = null;
    T.uid = null;
    store.set('sel', null);
    SessionContentView.close();
    $('#composer').classList.add('hidden');
    $('#detail').innerHTML = '<div class="empty">从左侧选择一个会话</div>';
    ensureConsolePlaceholder();
    if (typeof auditDetailRendered === 'function') auditDetailRendered('discarded', {name: info.name});
    showMobileList();
  }
  T.pendingModes.delete(info.name);
  renderSide();
  showSessionCount(sidebarSessions().length);
  paintLive();
}

async function resolveNewSession(info) {
  // Periodic term/list is authoritative for this launch-only view. Never run
  // filename-based resolution or automatic draft/receipt cleanup.
  const current = T.pending.find(row => row.record_id === info.record_id);
  const pendingId = pendingUid(info.name);
  // A launch that declared its full SID on the command line is associated
  // by the runtime catalog (same host name + instance nonce, immutable
  // metadata), never by cwd/time/filename; follow it to the real session
  // while keeping this page's existing pending terminal view.
  // A pending Codex/Grok launch whose binding the server confirmed
  // (process evidence, or `POST /api/term/bind`) is followed the same way.
  const associated = current && (current.declared_sid || current.binding?.state === 'confirmed');
  const terminalLinked = associated && (T.list || []).find(row => row.name === current.name
    && row.instance_id === current.instance_id && row.uid);
  // ptyhost removes its routing record immediately after exit. A durable
  // binding still names the exact native row, so follow that history even
  // when there is no terminal left to reopen.
  const nativeLinked = current?.binding?.state === 'confirmed'
    && S.sessions.find(row => row.uid === current.binding.uid
      && row.source === current.binding.source
      && String(row.sid) === String(current.binding.sid));
  const linked = terminalLinked || nativeLinked;
  if (linked && S.sel === pendingId && !S.agent) {
    migrateComposerDraft(pendingId, linked.uid);
    // The pending view holds a launch-kind lease and socket; the native
    // console claims a native lease on the same host, so release ours first.
    // Reopen it on the native session when it was open (or remembered open
    // — a mobile layout change parks the pane without forgetting it).
    const reopen = (!$('#termpane').classList.contains('hidden') && T.name === current.name)
      || T.openViews.has(current.name);
    const existing = T.views.get(current.name);
    if (existing && existing.bindingUid === pendingId) {
      rememberTermOpen(current.name, false);
      disposeTermView(current.name);
    }
    // Following a CLI's first native record keeps the user's current surface.
    // Runtime discovery must not turn its composer into a fullscreen terminal.
    const hasChat = sessionHasChatView(linked.uid);
    SdkView.selectMode(linked.uid, null, reopen ? 'terminal' : (hasChat ? 'chat' : defaultSessionView(linked.uid)));
    T.uid = linked.uid;
    await openSession(linked.uid, null, {follow: true, historyMode: 'replace'});
    if (S.sel === linked.uid && !S.agent && reopen && terminalLinked) await openTermPane(current.name);
    T.pendingModes.delete(info.name);
    paintLive();
    return;
  }
  if (current && S.sel === pendingId && typeof refreshPendingStage === 'function')
    refreshPendingStage(info.name);
}

let newCreateAttempt = null;
function newSessionRequestId(source, cwd) {
  const key = JSON.stringify([newNodeId(), source, agentStartMode(source), cwd, NewModels.choice()]);
  if (newCreateAttempt?.key !== key) newCreateAttempt = {key,
    rows: termRows(),
    id: requestId()};
  return newCreateAttempt.id;
}

async function createNewSession(e) {
  e.preventDefault();
  if (newSessionCreating) return;
  if (newContinueOrigin && typeof staleBuildShown !== 'undefined' && staleBuildShown) {
    $('#new-session-error').textContent = '页面已更新，请重新加载后再提交';
    return;
  }
  const origin = newContinueOrigin;
  const description = $('#continue-session-description').value;
  const continuationRequirements = Array.from(document.querySelectorAll('#continue-session-options input:checked'),
    input => `${input.value}。`).join('\n');
  const source = $('#new-session-dialog input[name="new-source"]:checked')?.value;
  const cwd = PROJECT_VIEW.cwd || $('#new-cwd').value.trim();
  const go = origin ? $('#continue-session-go') : $('#new-session-go'), error = $('#new-session-error');
  error.textContent = '';
  if (!source) { error.textContent = '没有可用的会话类型'; return; }
  if (!cwd) { error.textContent = '请选择启动目录'; return; }
  const unavailable = agentStartUnavailable(source, newNodeId());
  if (unavailable) { error.textContent = unavailable; return; }
  newSessionCreating = true;
  go.disabled = true;
  go.textContent = '创建中…';
  const dirsKey = newDirsKey();
  try {
    const requestId = newSessionRequestId(source, cwd);
    const request = { source, cwd, cols: 120, rows: newCreateAttempt.rows,
      request_id: requestId, ...(origin ? {continuation_uid:origin.uid} : {}), ...(HUB_MODE ? {_node: newNodeId()} : {}),
      ...NewModels.choice() };
    const sdk = agentStartMode(source) === 'sdk';
    const endpoint = sdk ? (source === 'codex' ? 'api/codex-sdk/create' : 'api/native-sdk/create') : 'api/term/create';
    let d = await post(endpoint, request);
    if (d.needs_create) {
      if (PROJECT_VIEW.cwd) throw new Error('所选机器上无法启动此项目。');
      const target = String(d.cwd || cwd);
      if (!await appConfirm(`启动目录不存在：\n${target}\n\n是否创建该目录并继续？`)) {
        $('#new-cwd').focus();
        return;
      }
      go.textContent = '创建目录中…';
      d = await post(endpoint, { ...request, cwd: target, create_cwd: true });
    }
    if (d.error) { error.textContent = PROJECT_VIEW.error(d.error); return; }
    if (!PROJECT_VIEW.cwd) {
      const recent = [d.cwd, ...store.get(dirsKey, []).filter(x => x !== d.cwd)].slice(0, 8);
      store.set(dirsKey, recent);
    }
    if (sdk && d.session) T.sdkSessions = [...T.sdkSessions.filter(row => row.uid !== d.uid), d.session];
    if (origin) {
      const uid = sdk ? d.uid : pendingUid(d.name);
      const draft = composerDraft(uid);
      await hydrateComposerDraft(uid, true);
      if (draft.loadFailed) throw new Error(draft.storageError || '接续消息读取失败');
      // A retried create may return the same instance: preserve an existing
      // draft rather than replacing it or issuing another first SEND.
      if (!draft.text && !draft.requestId) {
        draft.continuation_title = nextContinuationTitle(origin.title);
        draft.text = `${draft.continuation_title}\n\n接续以下会话：\n会话标识：${origin.uid}\n会话 ID：${origin.sid}`
          + (origin.agent_id ? `\n子代理：${origin.agent_id}` : '')
          + (origin.node_name ? `\n机器：${origin.node_name}` : '')
          + (origin.cwd ? `\n目录：${origin.cwd}` : '')
          + (continuationRequirements ? `\n\n${continuationRequirements}` : '')
          + `\n\n${description.trim() || '请接续该会话继续处理。'}`;
      }
      if (!await persistComposerDraft(uid)) throw new Error(draft.storageError || '接续消息保存失败');
    }
    if (sdk) {
      $('#new-session-dialog').close();
      SdkView.selectMode(d.uid, null, 'sdk');
      ConsoleUI.busy.add(d.uid);
      try {
        await openSession(d.uid);
        await SdkView.startSession(d.uid);
        if (origin) {
          await CodexSdkCompose.sendInitial(SdkView.active, d.uid);
        } else if (PROJECT_VIEW.prompt && SdkView.uid === d.uid && !SdkView.active?.input?.value.trim()) {
          await SdkUI.restoreInput(SdkView.active, PROJECT_VIEW.prompt + '\n\n');
        }
      } finally {
        ConsoleUI.busy.delete(d.uid);
        refreshSessionRunControls();
      }
      void loadSessions(true, true);
      return;
    }
    $('#new-session-dialog').close();
    await openPendingSession(d);
    if (origin && composerDraftOwner(S.sel) === composerDraftOwner(pendingUid(d.name)))
      await submitComposer({initial: true});
    else if (!origin && PROJECT_VIEW.prompt && d.source !== 'shell'
        && composerDraftOwner(S.sel) === composerDraftOwner(pendingUid(d.name))) {
      const uid = pendingUid(d.name), draft = composerDraft(uid);
      if (draft && !draft.text && !draft.requestId) {
        draft.text = PROJECT_VIEW.prompt + '\n\n';
        const input = $('#cinput');
        if (input && composerUid === uid && !input.value.trim()) {
          input.value = draft.text;
          autoGrow(input);
        }
        void persistComposerDraft(uid);
      }
    }

    // The backend instance is ready; list refresh must not block the conversation.
    void loadTermList();
  } catch (err) {
    error.textContent = PROJECT_VIEW.error(err.message || '创建失败');
  } finally {
    newSessionCreating = false;
    go.disabled = false;
    go.textContent = origin ? '发送' : '创建';
  }
}

let newSessionCreating = false;

$('#new-session').onclick = openNewSessionDialog;
$('#new-session-form').onsubmit = createNewSession;
$('#new-session-dialog .modal-close').onclick = () => $('#new-session-dialog').close();
$('#new-session-dialog .modal-cancel').onclick = () => $('#new-session-dialog').close();
$('#new-cwd-clear').onclick = () => setCwdValue('');
$('#new-cwd').oninput = () => {
  newCwdCheck++;
  $('#new-session-error').textContent = '';
  scheduleCwdCompletions();
};
$('#new-cwd').onkeydown = e => {
  if (e.isComposing) return;
  if (e.key === 'Tab' && !e.shiftKey && canCompleteCwd(e.currentTarget.value)) {
    e.preventDefault();
    if (cwdCompletion.mode === 'matching' && cwdCompletion.completions.length
        && cwdCompletion.forValue === e.currentTarget.value.trim()) {
      applyCwdTabCompletion();
    } else {
      loadCwdCompletions(true);
    }
  } else if (e.key === 'ArrowDown' && cwdCompletion.rows.length) {
    e.preventDefault();
    setCwdCompletionActive(1);
  } else if (e.key === 'ArrowUp' && cwdCompletion.rows.length) {
    e.preventDefault();
    setCwdCompletionActive(-1);
  } else if (e.key === 'Enter' && cwdCompletion.active >= 0) {
    e.preventDefault();
    setCwdValue(cwdCompletion.rows[cwdCompletion.active]);
  }
};
$('#new-cwd-options').onclick = e => {
  const option = e.target.closest('[data-cwd-option]');
  if (!option) return;
  e.preventDefault();
  const path = cwdCompletion.rows[Number(option.dataset.cwdOption)];
  if (path) setCwdValue(path);
};
$('#new-session-dialog').addEventListener('close', closeCwdPicker);
$('#new-session-form .new-source').addEventListener('change', () => NewModels.refresh());
$('#new-node').addEventListener('change', () => NewModels.refresh());
bindDialogBackdropClose($('#new-session-dialog'));

bootTerm();
