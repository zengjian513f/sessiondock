'use strict';

// Header responsive folding, session action menus, and directory filter.
/** Dropdown keyboard model shared by the session and header ⋯ menus:
 *  ArrowDown/ArrowUp on the trigger opens the menu and focuses its first/last
 *  item; inside the menu the arrows, Home and End rove among `items()`. */
function bindMenuKeyboard(button, menu, items, open) {
  button.onkeydown = event => {
    if (!['ArrowDown', 'ArrowUp'].includes(event.key)) return;
    event.preventDefault();
    open();
    const rows = items();
    (event.key === 'ArrowUp' ? rows.at(-1) : rows[0])?.focus();
  };
  menu.onkeydown = event => {
    if (event.target.type === 'search' || event.isComposing) return;
    const rows = items(), index = rows.indexOf(document.activeElement);
    const next = {ArrowDown: (index + 1) % rows.length,
      ArrowUp: (index - 1 + rows.length) % rows.length, Home: 0, End: rows.length - 1}[event.key];
    if (next === undefined) return;
    event.preventDefault();
    rows[next]?.focus();
  };
}

function labelSessionAction(button) {
  if (!button?.classList.contains('session-menu-action')) return;
  let label = button.querySelector('span');
  if (!label) button.appendChild(label = el('span'));
  label.textContent = button.ariaLabel;
}

function sessionActionsMarkup(actions, metadata = '') {
  return `<div class="session-actions">
    <button class="iconbtn" id="a-more" type="button" title="更多会话操作"
      aria-label="更多会话操作" aria-haspopup="menu" aria-expanded="false"
      aria-controls="session-actions-menu"><span aria-hidden="true">⋯</span></button>
    <div id="session-actions-menu" class="session-actions-menu" hidden>
      <div role="menu" aria-label="会话操作">${actions}</div>${metadata}
    </div>
  </div>`;
}

function setMenuExpanded(button, menu, open, restoreFocus = false) {
  if (menu) menu.hidden = !open;
  if (menu?.id === 'directory-filter-menu') $('#left')?.classList.toggle('dir-filter-open', !!open);
  button?.setAttribute('aria-expanded', String(!!open));
  if (!open && restoreFocus) button?.focus();
}

function closeSessionActions(restoreFocus = false) {
  const menu = $('#session-actions-menu');
  if (!menu || menu.hidden) return;
  const button = $('#a-more');
  setMenuExpanded(button, menu, false);
  // Apply any folding deferred while the user was interacting with the menu.
  layoutSessionHead(menu.closest('.dhead'));
  if (restoreFocus) button?.focus();
}

function bindSessionActions(heading) {
  syncSessionNotices();
  const button = heading.querySelector('#a-more');
  const menu = heading.querySelector('#session-actions-menu');
  if (!button || !menu) return;
  menu.querySelectorAll('button').forEach(item => {
    item.setAttribute('role', 'menuitem');
    labelSessionAction(item);
  });
  // 记住菜单里的原始顺序，layoutSessionHead 在各级排版之间搬动后还能按它归位
  [...menu.querySelector('[role="menu"]').children].forEach((node, i) => { node.dataset.order = i; });
  [...menu.querySelector('.dmeta')?.children || []].forEach((item, i) => { item.dataset.order = i; });
  const items = () => [...menu.querySelectorAll('button:not(:disabled):not([hidden])')];
  const open = () => {
    setMenuExpanded(button, menu, true);
    setMenuExpanded(heading.querySelector('#a-view-switch'), heading.querySelector('#session-view-menu'), false);
    closeForkChainMenu();
    placeDropdown(menu, button);
  };
  button.onclick = () => menu.hidden ? open() : closeSessionActions();
  bindMenuKeyboard(button, menu, items, open);
  menu.onclick = event => {
    if (event.target.closest('button')) closeSessionActions(true);
  };
  button.parentElement.addEventListener('focusout', event => {
    // 在菜单的元信息上按下鼠标选字时焦点落到 body（relatedTarget 为空），不算离开菜单；
    // 点到菜单外面由 document 的 click 兜底关闭
    if (event.relatedTarget && !button.parentElement?.contains(event.relatedTarget)) closeSessionActions();
  });
  layoutSessionHead(heading);
}

// 会话头任何宽度都只占一行，且不因折叠留白。一行上的重要程度：标题 → 操作按钮（按菜单顺序：
// 星标、折叠过程、搜索、启动/停止与冻结/恢复及接续、迁移会话树、报告、删除）→ 元信息（消息数、大小、起止时间、机器、目录、来源、
// 模型、会话号、分支）。宽屏/中屏长标题让到标题行的 40%（不少于 8em）为止，窄屏标题不让位；
// 标题之后先按顺序平铺操作，全放下了再把元信息按顺序跟在标题后面（.dbrief）；从放不下的那一项起
// 后面的全部收进 ⋯ 菜单（放不下某个按钮时元信息也不放，免得次要的露着、重要的反而折了）；
// 菜单空了 ⋯ 不显示。
// 消息数会随新消息变宽，留一点余量免得刚好放下的一项被裁掉
const HEAD_BRIEF_SLACK = 24;
// Keep the original controls as the single action/capability authority. The
// session toolbar gets lightweight entries that invoke those same controls.
function syncSessionGlobalActions(heading, list) {
  if (heading && !heading.isConnected) return;
  const dock = !!list && (document.body.classList.contains('side-collapsed')
    || (MOBILE.matches && document.body.classList.contains('mobile-detail')));
  let changed = false;
  for (const [index, id] of ['new-session', 'settings', 'page-reload', 'transfer-tasks'].entries()) {
    const source = document.getElementById(id);
    if (!source) continue;
    const enabled = dock && !source.hidden && !source.classList.contains('hidden');
    const proxyId = 'a-global-' + id;
    let proxy = heading?.querySelector('#' + proxyId);
    if (!enabled) proxy?.remove();
    else {
      if (!proxy) {
        proxy = el('button', 'session-menu-action');
        proxy.id = proxyId;
        proxy.type = 'button';
        proxy.dataset.order = index - 4;
        proxy.setAttribute('role', 'menuitem');
        proxy.appendChild(source.querySelector('svg').cloneNode(true));
        proxy.onclick = () => source.click();
        list.appendChild(proxy);
      }
      proxy.title = proxy.ariaLabel = source.ariaLabel || source.title;
      proxy.disabled = source.disabled;
      proxy.toggleAttribute('data-menu-only', source.hasAttribute('data-menu-only'));
      labelSessionAction(proxy);
    }
    if (source.hasAttribute('data-session-docked') !== enabled) {
      source.toggleAttribute('data-session-docked', enabled);
      changed = true;
    }
  }
  if (changed) {
    // Restore header order before measuring it again, including controls that
    // had been folded into its menu before the sidebar was hidden.
    closeHeaderMenu();
    for (const id of HEADER_ACTIONS) {
      const button = document.getElementById(id);
      button.querySelector(':scope > .menu-label')?.remove();
      button.removeAttribute('role');
      $('#header-more').before(button);
    }
    $('#header-more').hidden = !$('#header-menu').children.length;
    layoutHeader();
  }
}

let headLayoutEpoch = 0;
let sessionHeadLayoutFrame = 0;
function scheduleLayoutSessionHead() {
  if (sessionHeadLayoutFrame) return;
  sessionHeadLayoutFrame = requestAnimationFrame(() => {
    sessionHeadLayoutFrame = 0;
    layoutSessionHead();
  });
}
function headNodeSignature(node) {
  let sig = `${node.id || node.className}:${node.hidden ? 1 : 0}:${node.hasAttribute('data-menu-only') ? 1 : 0}`;
  if (node.matches('button')) {
    sig += `:${node.disabled ? 1 : 0}:${node.textContent}`;
  } else {
    sig += `:${node.textContent}`;
    for (const btn of node.querySelectorAll('button')) {
      sig += `,${btn.id || btn.className}:${btn.hidden ? 1 : 0}:${btn.disabled ? 1 : 0}`;
    }
  }
  return sig;
}
function sessionHeadLayoutKey(heading, tier, title, actions, list, meta, brief) {
  const h2 = title?.querySelector('h2');
  const parts = [
    headLayoutEpoch, tier, S.zoom, title?.clientWidth ?? 0,
    h2?.textContent || '', h2?.children.length || 0,
    title?.querySelector('.title-rename-input') ? 1 : 0,
  ];
  for (const node of actions.children) {
    if (node.classList.contains('session-actions')) continue;
    parts.push('a:' + headNodeSignature(node));
  }
  for (const node of list.children) parts.push('l:' + headNodeSignature(node));
  if (brief) for (const item of brief.children) parts.push(`b:${item.dataset.order}:${item.hidden ? 1 : 0}:${item.textContent}`);
  if (meta) for (const item of meta.children) parts.push(`m:${item.dataset.order}:${item.hidden ? 1 : 0}:${item.textContent}`);
  return parts.join('\x1f');
}

function layoutSessionHead(heading = $('#detail .dhead')) {
  if (sessionHeadLayoutFrame && heading === $('#detail .dhead')) {
    cancelAnimationFrame(sessionHeadLayoutFrame);
    sessionHeadLayoutFrame = 0;
  }
  SdkUI.syncTitleRename(heading);
  const wrap = heading?.querySelector('.session-actions');
  const menu = heading?.querySelector('#session-actions-menu');
  const list = menu?.querySelector('[role="menu"]');
  syncSessionGlobalActions(heading, list);
  if (!wrap || !menu || !list) return;
  // Background capability/task refreshes can request layout even when no
  // geometry changed. Keep an open menu and its focused/selected contents in
  // place; moving its children would also discard focus and text selection.
  // Explicit dismissal (including resize) applies the latest layout on close.
  if (!menu.hidden) return;
  const actions = wrap.parentElement;
  const tier = layoutTier();
  const title = heading.querySelector('.dtitle');
  const meta = menu.querySelector('.dmeta');
  let brief = heading.querySelector('.dbrief');
  let layoutKey = '';
  if (heading.isConnected && title) {
    layoutKey = sessionHeadLayoutKey(heading, tier, title, actions, list, meta, brief);
    if (layoutKey && title.clientWidth > 0 && heading._headLayoutKey === layoutKey) {
      for (const [menuId, anchorId] of [['session-view-menu', 'a-view-switch'], ['fork-chain-menu', 'a-fork-chain'], ['session-actions-menu', 'a-more']]) {
        const dropdown = heading.querySelector('#' + menuId), anchor = heading.querySelector('#' + anchorId);
        if (dropdown && !dropdown.hidden && anchor) placeDropdown(dropdown, anchor);
      }
      auditHeaderLayout(heading, tier, actions);
      return;
    }
  }
  const menuButtons = node => node.matches('button') ? [node] : [...node.querySelectorAll('button')];
  // 先把平铺出去的操作和元信息都收回菜单（保持原始顺序），量过宽度再按顺序往外放
  for (const node of actions.querySelectorAll(':scope > [data-from-menu]')) {
    delete node.dataset.fromMenu;
    for (const item of menuButtons(node)) {
      item.setAttribute('role', 'menuitem');
      labelSessionAction(item);
    }
    list.appendChild(node);
  }
  list.replaceChildren(...[...list.children].sort((a, b) => a.dataset.order - b.dataset.order));
  const more = wrap.querySelector('#a-more');
  if (more) more.hidden = false;   // 量宽度时按 ⋯ 在场算，免得它的显隐反过来改变放得下的项数
  if (meta && !brief) {
    brief = el('div', 'dbrief');
    actions.before(brief);
  }
  const items = meta ? [...meta.children, ...brief.children]
    .sort((a, b) => a.dataset.order - b.dataset.order) : [];
  for (const item of items) meta.appendChild(item);
  if (brief) brief.hidden = true;
  let keep = 0;
  if (heading.isConnected) {
    const h2 = title.querySelector('h2');
    const gap = parseFloat(getComputedStyle(title).columnGap) || 0;
    // 宽屏/中屏长标题最多占标题行的 40%（不少于 8em），其余让给操作和元信息；短标题只占自己的宽度。
    // 窄屏标题优先，操作和元信息只填标题右边剩下的空白
    const titleMax = tier === 'narrow' ? Infinity
      : Math.max(8 * parseFloat(getComputedStyle(h2).fontSize), title.clientWidth * 0.4);
    const titleWidth = Math.min(h2.getBoundingClientRect().width, titleMax);
    const room = actions.getBoundingClientRect().left - h2.getBoundingClientRect().left
      - titleWidth - gap * 2 - HEAD_BRIEF_SLACK;
    let used = 0;
    // 操作按钮先放：按菜单顺序逐个平铺，到放不下的那一个为止，它和后面的都留在菜单里
    const actionsGap = parseFloat(getComputedStyle(actions).columnGap) || 0;
    // Measure the candidates together. Inserting and measuring each button
    // separately forces one document layout per action on every refresh.
    // Deletion scope must stay readable; keep menu-only actions in the menu.
    const candidates = [...list.children].filter(node => !node.hasAttribute('data-menu-only'));
    for (const node of candidates) {
      node.dataset.fromMenu = '1';
      actions.insertBefore(node, wrap);
    }
    const widths = candidates.map(node => node.getBoundingClientRect().width + actionsGap);
    let shown = 0;
    for (const width of widths) {
      if (used + width > room) break;
      used += width;
      shown++;
    }
    const overflow = candidates.slice(shown);
    for (const node of overflow) delete node.dataset.fromMenu;
    if (overflow.length) list.replaceChildren(...[...list.children, ...overflow]
      .sort((a, b) => a.dataset.order - b.dataset.order));
    for (const node of candidates.slice(0, shown)) {
      for (const item of menuButtons(node)) item.removeAttribute('role');
    }
    // 操作全放下了，元信息再按固定顺序往标题后放，放不下的留在菜单里
    if (brief && !list.querySelector(':scope > :not([data-menu-only])')) {
      brief.hidden = false;
      for (const item of items) brief.appendChild(item);
      const briefGap = parseFloat(getComputedStyle(brief).columnGap) || 0;
      for (const item of items) {
        const width = item.getBoundingClientRect().width + (keep ? briefGap : 0);
        if (used + width > room) break;
        used += width;
        keep++;
      }
      for (const item of items.slice(keep)) meta.appendChild(item);
    }
  }
  if (brief) brief.hidden = !keep;
  heading.classList.toggle('head-flat', !list.children.length);
  if (more) {
    const menuEmpty = !list.children.length;
    more.title = more.ariaLabel = menuEmpty ? '会话信息' : '更多会话操作';
    more.hidden = menuEmpty && !meta?.children.length;
  }
  heading._headLayoutKey = heading.isConnected && title && title.clientWidth > 0
    ? sessionHeadLayoutKey(heading, tier, title, actions, list, meta, brief) : '';
  for (const [menuId, anchorId] of [['session-view-menu', 'a-view-switch'], ['fork-chain-menu', 'a-fork-chain'], ['session-actions-menu', 'a-more']]) {
    const dropdown = heading.querySelector('#' + menuId), anchor = heading.querySelector('#' + anchorId);
    if (dropdown && !dropdown.hidden && anchor) placeDropdown(dropdown, anchor);
  }
  auditHeaderLayout(heading, tier, actions);
}

// 排版结果按签名去重记 header.layout：档位、平铺了哪些操作、标题后放了几项元信息、
// 标题行有没有横向溢出（溢出就意味着右侧按钮会被 #right 裁掉）。
let headerLayoutSignature = '';
let headerAuditFrame = 0;
let headerAuditTarget = null;
function auditHeaderLayout(heading, tier, actions) {
  if (!SessionDockCapabilities.allows('audit') || !heading?.isConnected) return;   // head() 构建时先量一次，挂上之后才是真实排版
  headerAuditTarget = {heading, tier, actions};
  if (headerAuditFrame) return;
  headerAuditFrame = requestAnimationFrame(() => {
    headerAuditFrame = 0;
    const target = headerAuditTarget;
    headerAuditTarget = null;
    if (!target?.heading?.isConnected) return;
    try {
      const {heading: h, tier: t, actions: a} = target;
      const title = h.querySelector('.dtitle');
      const brief = h.querySelector('.dbrief');
      const data = {
        tier: t,
        inline: [...a.querySelectorAll('button')].filter(b => !b.hidden && b.offsetWidth)
          .map(b => b.id || (b.dataset.reportBug !== undefined ? 'report-bug' : b.className.split(' ')[0])),
        brief: brief && !brief.hidden ? brief.children.length : 0,
        menu_meta: h.querySelector('#session-actions-menu .dmeta')?.children.length ?? null,
        title_overflow: title ? title.scrollWidth - title.clientWidth : null,
        width: title?.clientWidth ?? null, head_height: h.offsetHeight,
      };
      const signature = JSON.stringify(data);
      if (signature === headerLayoutSignature) return;
      headerLayoutSignature = signature;
      browserAuditEvent('header.layout', data);
    } catch { /* 审计不能影响排版 */ }
  });
}

document.addEventListener('click', event => {
  if (!event.target.closest('.session-actions')) closeSessionActions();
}, true);
document.addEventListener('keydown', event => {
  if (event.key === 'Escape' && $('#session-actions-menu')?.hidden === false) {
    event.preventDefault();
    event.stopImmediatePropagation();
    closeSessionActions(true);
  }
}, true);
addEventListener('resize', () => closeSessionActions());
for (const media of [MOBILE, MEDIUM]) media.addEventListener('change', () => layoutSessionHead());
// 拖分割线、开合左栏、改窗口都会改变详情区宽度，元信息随之在标题后和 ⋯ 之间进出
{
  let detailWidth = -1;
  new ResizeObserver(entries => {
    const width = entries.at(-1)?.contentRect.width ?? -1;
    if (width === detailWidth) return;
    detailWidth = width;
    layoutSessionHead();
  }).observe($('#detail'));
  new MutationObserver(() => { syncConversationStatusClass(); scheduleLayoutSessionHead(); }).observe($('#detail'), {childList: true});
  document.fonts?.ready.then(() => { headLayoutEpoch++; layoutSessionHead(); });   // 字体换过之后文字宽度会变
}

function toolbarOptionRow(kind, value, button) {
  const row = el('div', 'toolbar-option');
  const pin = el('label', 'toolbar-pin'), input = document.createElement('input');
  input.type = 'checkbox';
  input.checked = toolbarPins[kind].has(value);
  input.setAttribute('aria-label', `在工具栏显示${button.ariaLabel || button.title}`);
  pin.title = input.ariaLabel;
  pin.appendChild(input);
  row.append(pin, button);
  $(`#toolbar-${kind}-menu`).appendChild(row);
  input.onchange = () => {
    input.checked ? toolbarPins[kind].add(value) : toolbarPins[kind].delete(value);
    store.set(`toolbarPins.${kind}`, [...toolbarPins[kind]]);
    renderView();
    renderChips();
  };
  return row;
}
function closeToolbarMenus(restoreFocus = false) {
  for (const trigger of document.querySelectorAll('#header-menu [data-toolbar-menu]')) {
    const menu = document.getElementById(trigger.getAttribute('aria-controls'));
    if (restoreFocus && !menu.hidden) trigger.focus();
    setMenuExpanded(trigger, menu, false);
  }
}
function openToolbarMenu(trigger) {
  closeDirectoryFilter();
  closeToolbarMenus();
  const menu = document.getElementById(trigger.getAttribute('aria-controls'));
  setMenuExpanded(trigger, menu, true);
  positionToolbarMenu(trigger);
}
function positionToolbarMenu(trigger) {
  const menu = document.getElementById(trigger.getAttribute('aria-controls'));
  placeSubmenu(menu, trigger);
}

function bindDirectoryFilter() {
  const button = $('#directory-filter'), menu = $('#directory-filter-menu');
  const list = $('#directory-filter-list'), all = $('#directory-filter-all'), none = $('#directory-filter-none');
  const query = $('#directory-filter-query'), empty = $('#directory-filter-empty');
  let paths = [], optionRows = [];
  const filterRows = () => {
    const term = query.value.trim().toLowerCase();
    let matches = 0;
    for (let i = 0; i < optionRows.length; i++) {
      const entry = optionRows[i];
      const nextHidden = term ? !entry.lowerText.includes(term) : false;
      if (entry.row.hidden !== nextHidden) entry.row.hidden = nextHidden;
      if (!nextHidden) matches++;
    }
    empty.hidden = matches > 0;
    if (!empty.hidden) empty.textContent = optionRows.length ? '没有匹配的目录' : '暂无会话目录';
    list.scrollTop = 0;
  };
  const updateButton = () => {
    button.classList.toggle('on', S.directories !== null);
    button.setAttribute('aria-description', S.directories === null ? '显示所有文件夹'
      : S.directories.size ? `已选择 ${S.directories.size} 个文件夹` : '未选择文件夹');
  };
  const apply = directories => {
    const previous = S.directories;
    if (previous === null || previous.size > 1) {
      store.set('visibleDirectories.lastMultiple', previous === null ? null : [...previous]);
    }
    S.directories = directories;
    store.set('visibleDirectories', directories === null ? null : [...directories]);
    for (let i = 0; i < optionRows.length; i++) {
      const checkbox = optionRows[i].checkbox;
      const nextChecked = directories === null || directories.has(checkbox.value);
      if (checkbox.checked !== nextChecked) checkbox.checked = nextChecked;
    }
    updateButton();
    renderSide();
  };
  bindFilterShortcut(list, '.directory-filter-row', label => {
    if (menu.hidden) return false;
    const path = label.querySelector('input').value;
    if (S.directories?.size === 1 && S.directories.has(path)) {
      const saved = store.get('visibleDirectories.lastMultiple', undefined);
      if (saved === null) apply(null);
      else if (Array.isArray(saved)) {
        const directories = directoryFilterSelection(saved);
        if (directories.size > 1) apply(directories);
      }
    } else {
      apply(new Set([path]));
    }
    return true;
  });
  const items = () => {
    const controls = [query, all, none];
    for (let i = 0; i < optionRows.length; i++) {
      if (!optionRows[i].row.hidden) controls.push(optionRows[i].checkbox);
    }
    return controls;
  };
  const listPaths = () => {
    const latest = new Map();
    for (const session of sidebarSessions()) {
      const path = sessionDirectoryFilterKey(session);
      const time = parseIsoTime(session.updated);
      if (time > (latest.get(path) ?? -Infinity)) latest.set(path, time);
    }
    return [...latest.keys()].sort((a, b) => latest.get(b) - latest.get(a) || a.localeCompare(b));
  };
  const renderOptions = () => {
    const rows = document.createDocumentFragment();
    const nextRows = new Array(paths.length);
    for (let i = 0; i < paths.length; i++) {
      const path = paths[i];
      const display = path || '(未知)';
      const label = el('label', 'directory-filter-row');
      label.title = filterShortcutHint;
      const checkbox = document.createElement('input');
      checkbox.type = 'checkbox';
      checkbox.value = path;
      checkbox.checked = S.directories === null || S.directories.has(path);
      label.append(checkbox, el('span', '', display));
      rows.appendChild(label);
      nextRows[i] = {row: label, checkbox, lowerText: display.toLowerCase()};
    }
    optionRows = nextRows;
    list.replaceChildren(rows);
  };
  list.onchange = event => {
    const checkbox = event.target;
    const directories = new Set(S.directories ?? paths);
    if (checkbox.checked) directories.add(checkbox.value);
    else directories.delete(checkbox.value);
    apply(directories);
  };
  const open = focusTarget => {
    if (!menu.hidden) return;
    closeHeaderMenu();
    // The open menu keeps this snapshot even when list sync changes the sidebar.
    paths = measureBrowserWork('directory.catalog', listPaths, {sessions: S.sessions.length});
    query.value = '';
    optionRows = [];
    list.replaceChildren();
    empty.hidden = paths.length > 0;
    if (!empty.hidden) empty.textContent = '暂无会话目录';
    setMenuExpanded(button, menu, true);
    // Focus only needs the controls. Laying out the checkboxes as part of the
    // focus call would make opening synchronously lay out the entire list.
    if (focusTarget) measureBrowserWork('directory.focus', () => focusTarget.focus({preventScroll: true}));
    else list.scrollTop = 0;
    measureBrowserWork('directory.options', renderOptions, {directories: paths.length});
  };
  query.oninput = filterRows;
  all.onclick = () => apply(null);
  none.onclick = () => apply(new Set());
  button.onclick = event => {
    if (!menu.hidden) closeDirectoryFilter(true);
    else open(event.pointerType === 'touch' ? all : query);
  };
  bindMenuKeyboard(button, menu, items, open);
  menu.addEventListener('focusout', event => {
    if (event.relatedTarget && event.relatedTarget !== button && !menu.contains(event.relatedTarget)) {
      closeDirectoryFilter();
    }
  });
  updateButton();
}

function closeDirectoryFilter(restoreFocus = false) {
  const menu = $('#directory-filter-menu');
  if (!menu.hidden) setMenuExpanded($('#directory-filter'), menu, false, restoreFocus);
}

// 顶栏按空间逐级收，任何一级都不因折叠留白：
//   1. Agent / 组织方式 / 分层 的文字标签
//   2. 主机标题（.brand-name）
//   3. 机器 chip 缩成首字母（首字母相同则前两个字母），不显示会话数（仅中央站、机器筛选可见时）
//   4. 右侧按钮从末尾折进 ⋯
// 筛选条被挤压或整条顶栏横向溢出才进入下一级；放得下就按相反顺序展开。
const HEADER_ACTIONS = ['new-session', 'page-reload', 'transfer-tasks', 'session-cleanup', 'trash', 'report-bug', 'settings']
  .filter(id => !PROJECT_VIEW.cwd || id !== 'new-session');
const HEADER_FOLD_LABELS = 'header-fold-labels';
const HEADER_FOLD_BRAND = 'header-fold-brand';
const HEADER_FOLD_NODES = 'header-fold-nodes';
function closeHeaderMenu(restoreFocus = false) {
  closeDirectoryFilter();
  closeToolbarMenus();
  const menu = $('#header-menu');
  if (!menu || menu.hidden) return;
  const button = $('#header-more-btn');
  setMenuExpanded(button, menu, false);
  layoutHeader();
  if (restoreFocus) button?.focus();
}
const headerBtnWidths = new Map();
let headerMoreWidth = 30;
const headerFoldNeed = Object.create(null);
function headerStageKey(stage) {
  if (stage === HEADER_FOLD_NODES) return `${headLayoutEpoch}:${S.zoom}:${$('#node-picker')?.hidden ? 1 : 0}:${$('#node-chips')?.textContent || ''}`;
  if (stage === HEADER_FOLD_BRAND) return `${headLayoutEpoch}:${S.zoom}:${$('.brand-name')?.textContent || ''}`;
  return `${headLayoutEpoch}:${S.zoom}:${$('#chips')?.textContent || ''}:${$('#view')?.children.length || 0}:${$('#nest')?.children.length || 0}`;
}
function layoutHeader() {
  const header = $('header'), filters = header?.querySelector('.header-filters');
  const actions = header?.querySelector('.header-actions');
  const more = $('#header-more'), menu = $('#header-menu');
  if (!filters || !actions || !more || !menu || !menu.hidden) return;
  if (getComputedStyle(header).display === 'none') return;
  const overflowPx = () => Math.max(filters.scrollWidth - filters.clientWidth,
    header.scrollWidth - header.clientWidth);
  const squeezed = () => overflowPx() > 0;
  const picker = $('#node-picker');
  const canFoldNodes = !!(picker && !picker.hidden);
  const nextActionIn = (button, container) => HEADER_ACTIONS.slice(HEADER_ACTIONS.indexOf(button.id) + 1)
    .map(id => document.getElementById(id)).find(other => other.parentElement === container);
  const restoreButton = button => {
    button.querySelector(':scope > span.menu-label')?.remove();
    button.removeAttribute('role');
    button.removeAttribute('data-folded-menu-only');
    (nextActionIn(button, more.parentElement) || more).before(button);
  };
  const foldButton = button => {
    let label = button.querySelector(':scope > span.menu-label');
    if (!label) button.appendChild(label = el('span', 'menu-label'));
    label.textContent = button.ariaLabel || button.title;
    button.setAttribute('role', 'menuitem');
    button.toggleAttribute('data-folded-menu-only', button.hasAttribute('data-menu-only'));
    menu.insertBefore(button, nextActionIn(button, menu) || menu.querySelector('[data-toolbar-menu]'));
  };
  for (const button of menu.querySelectorAll(':scope > [data-folded-menu-only]:not([data-menu-only])')) {
    restoreButton(button);
  }
  const inlineButtons = () => HEADER_ACTIONS.map(id => document.getElementById(id))
    .filter(button => button && !button.hidden && !button.hasAttribute('data-session-docked') && button.parentElement !== menu);
  for (const button of inlineButtons()) {
    if (button.hasAttribute('data-menu-only')) foldButton(button);
  }
  more.hidden = !menu.children.length;
  if (MOBILE.matches && canFoldNodes) header.classList.add(HEADER_FOLD_NODES);
  let deficit = overflowPx();
  if (deficit > 0) {
    if (!header.classList.contains(HEADER_FOLD_LABELS)) {
      header.classList.add(HEADER_FOLD_LABELS);
      if ((deficit = overflowPx()) <= 0) return;
    }
    if (!header.classList.contains(HEADER_FOLD_BRAND)) {
      header.classList.add(HEADER_FOLD_BRAND);
      if ((deficit = overflowPx()) <= 0) return;
    }
    if (canFoldNodes && !header.classList.contains(HEADER_FOLD_NODES)) {
      header.classList.add(HEADER_FOLD_NODES);
      if ((deficit = overflowPx()) <= 0) return;
    }
    const buttons = inlineButtons();
    if (buttons.length) {
      const actionsGap = parseFloat(getComputedStyle(actions).columnGap) || 0;
      const widths = buttons.map(button => {
        const w = button.offsetWidth || 30;
        headerBtnWidths.set(button.id, w);
        return w;
      });
      if (!more.hidden && more.offsetWidth) headerMoreWidth = more.offsetWidth;
      const moreCost = more.hidden ? headerMoreWidth + actionsGap : 0;
      let freed = 0;
      let foldStart = buttons.length;
      for (let i = buttons.length - 1; i >= 0 && freed < deficit + moreCost; i--) {
        freed += widths[i] + actionsGap;
        foldStart = i;
      }
      more.hidden = false;
      for (let i = buttons.length - 1; i >= foldStart; i--) foldButton(buttons[i]);
      // Subpixel zoom or gap changes can leave 1px overflow; finish any remaining suffix.
      for (let i = foldStart - 1; i >= 0 && squeezed(); i--) foldButton(buttons[i]);
    }
    more.hidden = !menu.children.length;
    return;
  }
  // 没被挤压：按相反顺序展开，先用可用空隙预算过滤明显放不下的试探，避免稳态重复试探重排。
  const headerGap = parseFloat(getComputedStyle(header).columnGap) || 0;
  const actionsGap = parseFloat(getComputedStyle(actions).columnGap) || 0;
  const freeSpace = () => Math.max(0, actions.offsetLeft - (filters.offsetLeft + filters.offsetWidth) - headerGap);
  if (!more.hidden && more.offsetWidth) headerMoreWidth = more.offsetWidth;
  const foldedButtons = [...menu.querySelectorAll(':scope > button:not([data-menu-only])')];
  let free = freeSpace();
  for (const button of foldedButtons) {
    const willHideMore = menu.children.length === 1;
    const needed = (headerBtnWidths.get(button.id) || 30) + actionsGap
      - (willHideMore ? headerMoreWidth + actionsGap : 0);
    if (free < needed - 2) return;
    restoreButton(button);
    more.hidden = !menu.children.length;
    const over = overflowPx();
    if (over <= 0) {
      if (button.offsetWidth) headerBtnWidths.set(button.id, button.offsetWidth);
      free = freeSpace();
      continue;
    }
    if (button.offsetWidth) headerBtnWidths.set(button.id, button.offsetWidth);
    foldButton(button);
    more.hidden = false;
    return;
  }
  if (MOBILE.matches) return;
  const tryUnfoldStage = stage => {
    if (!header.classList.contains(stage)) return true;
    const key = headerStageKey(stage);
    const cached = headerFoldNeed[stage];
    if (cached && cached.key === key && free < cached.need - 2) return false;
    header.classList.remove(stage);
    const over = overflowPx();
    if (over > 0) {
      headerFoldNeed[stage] = {key, need: free + over};
      header.classList.add(stage);
      return false;
    }
    delete headerFoldNeed[stage];
    free = freeSpace();
    return true;
  };
  if (!tryUnfoldStage(HEADER_FOLD_NODES)) return;
  if (!tryUnfoldStage(HEADER_FOLD_BRAND)) return;
  tryUnfoldStage(HEADER_FOLD_LABELS);
}
{
  const button = $('#header-more-btn'), menu = $('#header-menu');
  const items = () => [...menu.querySelectorAll('button:not(:disabled):not(.hidden)')];
  const open = () => {
    closeDirectoryFilter();
    setMenuExpanded(button, menu, true);
  };
  button.onclick = () => menu.hidden ? open() : closeHeaderMenu();
  bindMenuKeyboard(button, menu, items, open);
  menu.addEventListener('click', event => {
    if (event.target.closest('button') && !event.target.closest('[data-toolbar-menu]')) closeHeaderMenu(true);
  });
  $('#header-more').addEventListener('focusout', event => {
    if (event.relatedTarget && !$('#header-more').contains(event.relatedTarget)
        && !event.relatedTarget.closest('.toolbar-options')) closeHeaderMenu();
  });
  document.addEventListener('click', event => {
    if (!event.target.closest('#header-more, .toolbar-options, #directory-filter')) closeHeaderMenu();
  }, true);
  document.addEventListener('keydown', event => {
    if (event.key !== 'Escape' || event.isComposing) return;
    if (!$('#directory-filter-menu').hidden || !menu.hidden) {
      event.preventDefault();
      event.stopImmediatePropagation();
      if (!$('#directory-filter-menu').hidden) closeDirectoryFilter(true);
      else if ($('.toolbar-options:not([hidden])')) closeToolbarMenus(true);
      else closeHeaderMenu(true);
    }
  }, true);
  addEventListener('resize', () => closeHeaderMenu());
  for (const media of [MOBILE, MEDIUM]) media.addEventListener('change', layoutHeader);
  // 视口、断点换挡、机器/来源筛选增减、会话计数变宽都会改变筛选条的内容宽度。
  // 收标签/标题会改 chips 和 brand 的宽度，observer 会再进来一次；layoutHeader
  // 只在仍被挤压时加下一级、放得下才展开，同步试探并收回，不会收-放循环。
  // 新建按钮随终端能力出现/消失时由 term.js 直接调 layoutHeader()。
  const observer = new ResizeObserver(() => {
    layoutHeader();
    const trigger = $('#header-menu [data-toolbar-menu][aria-expanded="true"]');
    if (trigger) positionToolbarMenu(trigger);
  });
  for (const node of [$('header'), $('.brand'), ...$('.header-filters').children]) observer.observe(node);
  bindDirectoryFilter();
  layoutHeader();
}

