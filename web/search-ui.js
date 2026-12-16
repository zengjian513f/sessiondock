'use strict';

// Search term tokenization, regex worker, and DOM highlight annotations.
function searchTerms(text) {
  const terms = [], chars = Array.from(text);
  let term = '', quoted = false;
  for (let i = 0; i < chars.length; i++) {
    const c = chars[i];
    if (quoted && c === '\\' && (chars[i + 1] === '"' || chars[i + 1] === '\\')) {
      term += chars[++i];
    } else if (c === '"') {
      quoted = !quoted;
    } else if (!quoted && /[\s\u0085]/u.test(c)) {
      if (term) { terms.push(term); term = ''; }
    } else {
      term += c;
    }
  }
  if (term) terms.push(term);
  return [...new Set(terms)];
}

// 与 search.rs whole_word 一致：[\p{L}\p{N}_] 邻字挡住全词，但汉字/假名/谚文
// 与其它字母之间是边界。「无法识别的tag」能命中 tag，「猫猫」不能命中「猫」。
function literalSource(term) {
  const src = term.replace(/[.*+?^${}()|[\]\\]/g, '\\$&');
  if (!S.opts.word) return src;
  const cjk = '\\p{Script=Han}\\p{Script=Hiragana}\\p{Script=Katakana}\\p{Script=Hangul}\\p{Script=Bopomofo}';
  // JS has no class intersection; a letter outside those scripts is the other side.
  const nonCjkLetter = `(?:(?![${cjk}])\\p{L})`;
  const split = `(?<=[${cjk}])(?=${nonCjkLetter})|(?<=${nonCjkLetter})(?=[${cjk}])`;
  const before = `(?:(?<![\\p{L}\\p{N}_])|${split})`;
  const after = `(?:(?![\\p{L}\\p{N}_])|${split})`;
  return `${before}(?:${src})${after}`;
}

// Individual message previews and highlighting match any term, even when
// the session-level AND is satisfied by terms in different messages.
let reTermCache = {term: null, cased: null, word: null, regex: null, single: null, global: null};
function reTerm(global) {
  const c = reTermCache, cased = !!S.opts.case, word = !!S.opts.word, regex = !!S.opts.regex;
  if (c.term !== S.term || c.cased !== cased || c.word !== word || c.regex !== regex) {
    let src = null, single = null, glob = null;
    if (regex) {
      src = S.term;
      if (word) src = `(?<!\\w)(?:${src})(?!\\w)`;
    } else {
      const terms = searchTerms(S.term).sort((a, b) => b.length - a.length);
      if (terms.length) src = terms.map(literalSource).join('|');
    }
    if (src !== null) {
      const base = (cased ? '' : 'i') + (regex ? '' : 'u');
      try {
        single = new RegExp(src, base);
        glob = new RegExp(src, base + 'g');
      } catch {
        single = glob = null;   // 正则写到一半是常态, 不该炸掉整个界面
      }
    }
    reTermCache = {term: S.term, cased, word, regex, single, global: glob};
  }
  const re = global ? reTermCache.global : reTermCache.single;
  if (re) re.lastIndex = 0;
  return re;
}

let regexWorker = null, regexGeneration = '', regexRequest = 0, regexPaintTimer = null;
let regexResultRevision = 0, regexSearchRevision = 0, regexFailed = false;
let regexFailureCount = 0, regexFailureLoggedAt = -Infinity;
const regexResults = new Map(), regexPending = new Map(), regexByText = new Map();
function resetRegexSearch() {
  regexSearchRevision++;
  regexFailed = false;
  regexWorker?.terminate();
  regexWorker = null;
  regexGeneration = '';
  regexResults.clear();
  for (const job of regexPending.values()) job.resolve([]);
  regexPending.clear();
  regexByText.clear();
  clearTimeout(regexPaintTimer);
  regexPaintTimer = null;
}

function regexMatches(text) {
  if (regexFailed) return Promise.resolve([]);
  const re = reTerm(true);
  if (!re) return Promise.resolve([]);
  const generation = `${re.source}\0${re.flags}`;
  if (regexGeneration !== generation) {
    resetRegexSearch();
    regexGeneration = generation;
  }
  text = String(text ?? '');
  if (regexResults.has(text)) return Promise.resolve(regexResults.get(text));
  if (regexByText.has(text)) return regexByText.get(text);
  if (!regexWorker) {
    regexWorker = new Worker(appUrl('regex-worker.js'));
    regexWorker.onmessage = ({data}) => {
      if (regexFailureCount) {
        browserAuditEvent('search.regex_worker_recovered', {failures: regexFailureCount});
        regexFailureCount = 0;
      }
      const job = regexPending.get(data.id);
      if (!job) return;
      regexPending.delete(data.id);
      regexByText.delete(job.text);
      data.ranges.matched = !!data.matched;
      regexResults.set(job.text, data.ranges);
      job.resolve(data.ranges);
      if (regexPaintTimer === null) regexPaintTimer = setTimeout(() => {
        regexPaintTimer = null;
        regexResultRevision++;
        renderSide();
      }, 50);
    };
    regexWorker.onerror = event => {
      event.preventDefault();
      resetRegexSearch();
      regexFailed = true;
      $('#stat').textContent = '正则匹配暂不可用，请按 Enter 重试或修改搜索内容。';
      $('#stat').classList.add('err');
      regexFailureCount++;
      if (performance.now() - regexFailureLoggedAt >= 10000) {
        regexFailureLoggedAt = performance.now();
        console.warn('正则匹配 worker 不可用；可按 Enter 重试。');
        browserAuditEvent('search.regex_worker_failed', {failures: regexFailureCount}, {severity: 'error'});
      }
    };
  }
  const id = ++regexRequest;
  let resolve;
  const promise = new Promise(done => { resolve = done; });
  regexPending.set(id, {text, promise, resolve});
  regexByText.set(text, promise);
  regexWorker.postMessage({id, text, source: re.source, flags: re.flags, limit: MARK_MAX});
  return promise;
}

function regexCached(text) {
  if (!reTerm(true)) return [];
  // Starting a request also invalidates results from a changed query/options.
  regexMatches(text);
  return regexResults.get(String(text ?? '')) || [];
}

// 本地过滤对每个会话和 agent 行都调用；按查询与影响编译结果的选项缓存（无 g 标志，test 无状态）。
const LITERAL_MATCH_CACHE_LIMIT = 16384;
let literalSearchCache = {term: null, cased: null, word: null, mode: null, res: [], matched: new Map()};
function literalSearchState() {
  const c = literalSearchCache, cased = !!S.opts.case, word = !!S.opts.word, mode = S.opts.mode || 'all';
  if (c.term !== S.term || c.cased !== cased || c.word !== word || c.mode !== mode) {
    const res = (c.term === S.term && c.cased === cased && c.word === word) ? c.res
      : searchTerms(S.term).map(term => new RegExp(literalSource(term), cased ? 'u' : 'iu'));
    literalSearchCache = {term: S.term, cased, word, mode, res, matched: new Map()};
  }
  return literalSearchCache;
}

function matchesSearch(text) {
  if (S.opts.regex) return hasTerm(text);
  const state = literalSearchState();
  let hit = state.matched.get(text);
  if (hit !== undefined) return hit;
  const test = re => re.test(text);
  hit = state.mode === 'any' ? state.res.some(test) : state.res.every(test);
  if (state.matched.size >= LITERAL_MATCH_CACHE_LIMIT) state.matched.clear();
  state.matched.set(text, hit);
  return hit;
}

function hasTerm(t) {
  if (!S.term) return false;
  if (S.opts.regex) return !!regexCached(t).matched;
  const re = reTerm(false);
  return re ? re.test(t) : false;
}

function hl(text) {
  text = String(text);
  if (S.term && S.opts.regex) {
    let html = '', last = 0;
    for (const [start, end] of regexCached(text)) {
      html += esc(text.slice(last, start)) + `<mark>${esc(text.slice(start, end))}</mark>`;
      last = end;
    }
    return html + esc(text.slice(last));
  }
  const re = S.term && reTerm(true);
  if (!re) return esc(text);
  let html = '', last = 0;
  for (const match of text.matchAll(re)) {
    if (!match[0]) continue;
    html += esc(text.slice(last, match.index)) + `<mark>${esc(match[0])}</mark>`;
    last = match.index + match[0].length;
  }
  return html + esc(text.slice(last));
}

// The server's 40-character context can hide the hit below the sidebar's
// two-line clamp. Keep a short Unicode-safe lead-in; the title retains the
// full excerpt. Apply this to both newly created and reconciled rows.
function sidebarSnippet(text) {
  const start = S.opts.regex ? regexCached(text)[0]?.[0] : reTerm(false)?.exec(text)?.index;
  if (start !== undefined) {
    const before = Array.from(text.slice(0, start));
    if (before.length > 8) text = '…' + before.slice(-8).join('') + text.slice(start);
  }
  return hl(text);
}

function activeSearchBox() {
  return SessionContentView.kind === 'sdk' ? SdkView.box : $('#msgs');
}

let hasActiveSearchMarks = false, hasActiveSearchHashits = false;
const searchMarkCounts = new WeakMap();
// Repainting or switching panes must not give the same query another quota.
const searchExpansionStates = new WeakMap();
const searchHighlightKey = () => JSON.stringify([S.term, S.opts.case, S.opts.word, S.opts.regex]);

function bindSearchDisclosure(node, text, expanded, open) {
  node.dataset.searchDisclosure = '';
  node._searchDisclosure = key => {
    const box = node.closest('.msgs');
    if (!box || !node.isConnected || node.closest('.turn-process-body[hidden]')) return;
    if (expanded() || node._searchManuallyCollapsed) return;
    const source = text();
    let run = node._searchDisclosureRun;
    if (run?.key !== key || run.source !== source
        || (S.opts.regex && run.regexRevision !== regexSearchRevision)) {
      const texts = Array.isArray(source) ? source : [source];
      const result = S.opts.regex
        ? Promise.all(texts.map(regexMatches)).then(ranges => ranges.some(matches => matches.matched))
        : texts.some(hasTerm);
      run = node._searchDisclosureRun = {key, source, result, regexRevision: regexSearchRevision};
    }
    const apply = matched => {
      if (key !== searchHighlightKey() || node._searchDisclosureRun !== run
          || (S.opts.regex && run.regexRevision !== regexSearchRevision)
          || !node.isConnected || node.closest('.msgs') !== box
          || expanded() || node._searchManuallyCollapsed) return;
      if (!matched) { node.classList.remove('hashit'); return; }
      let state = searchExpansionStates.get(box);
      if (state?.key !== key) {
        state = {key, opened: new Set()};
        searchExpansionStates.set(box, state);
      }
      if (state.opened.size >= AUTO_OPEN_MAX) {
        for (const prior of state.opened) if (!box.contains(prior)) state.opened.delete(prior);
      }
      if (state.opened.size >= AUTO_OPEN_MAX && !state.opened.has(node)) {
        hasActiveSearchHashits = true;
        node.classList.add('hashit');
      } else {
        state.opened.add(node);
        node.classList.remove('hashit');
        open();
      }
    };
    if (typeof run.result === 'boolean') apply(run.result);
    else return run.result.then(apply);
  };
}

function prepareSearchDisclosures(root, key) {
  const pending = [];
  for (const node of [root, ...root.querySelectorAll('[data-search-disclosure]')]) {
    if (!node.hasAttribute?.('data-search-disclosure')) continue;
    const work = node._searchDisclosure?.(key);
    if (work) pending.push(work);
  }
  return pending;
}

function stampDiffViewSearchKey(root, value) {
  if (root.parentElement?.classList.contains('file-change-body')) root._searchHighlightKey = value;
  else for (const viewNode of root.querySelectorAll('.file-change-body > *')) viewNode._searchHighlightKey = value;
}

function markSearchHost(el) {
  const slice = el?.closest?.('.code-block > .syntax-lines, .tool-out.wrap > .tool-lines');
  if (slice) slice.setAttribute('data-has-mark', '');
  const mermaid = el?.closest?.('sd-mermaid');
  if (mermaid) mermaid.setAttribute('data-has-mark', '');
}

function disposeSearchMarkObserver(box) {
  if (!box) return;
  const state = searchMarkCounts.get(box);
  if (!state) return;
  state.observer?.disconnect();
  state.marks?.clear();
  searchMarkCounts.delete(box);
}

function clearSearchAnnotations(root) {
  for (const mark of root.querySelectorAll('mark')) {
    const parent = mark.parentNode;
    mark.replaceWith(document.createTextNode(mark.textContent));
    parent.normalize();
    const slice = parent.closest('sd-syntax-slice');
    if (slice) queueSyntaxSlice(slice, slice._visible);
  }
  if (root.hasAttribute?.('data-has-mark')) root.removeAttribute('data-has-mark');
  root.querySelectorAll('[data-has-mark]').forEach(node => node.removeAttribute('data-has-mark'));
  root.querySelectorAll('.hashit').forEach(node => node.classList.remove('hashit'));
  stampDiffViewSearchKey(root, '');
  if (!S.term) disposeSearchMarkObserver(root.closest?.('.msgs') || root);
}

function searchMarkBudget(root) {
  const box = root.closest('.msgs');
  if (!box) return MARK_MAX - root.querySelectorAll('mark').length;
  let state = searchMarkCounts.get(box);
  if (!state) {
    const marks = new Set(box.querySelectorAll('mark'));
    const update = mark => {
      if (box.contains(mark)) marks.add(mark);
      else marks.delete(mark);
    };
    const visit = node => {
      if (node.nodeType !== 1) return;
      if (node.matches('mark')) update(node);
      node.querySelectorAll('mark').forEach(update);
    };
    const apply = records => {
      for (const {addedNodes, removedNodes} of records) {
        addedNodes.forEach(visit);
        removedNodes.forEach(visit);
      }
    };
    state = {marks, apply, observer: new MutationObserver(apply)};
    searchMarkCounts.set(box, state);
    state.observer.observe(box, {childList: true, subtree: true});
  }
  state.apply(state.observer.takeRecords());
  return Math.max(0, MARK_MAX - state.marks.size);
}

// Query changes only repaint annotations. Keep the opened conversation, its
// disclosure choices and scroll position, including the hidden ordinary view.
function refreshSearchHighlights() {
  S.cur = -1;
  if (hasActiveSearchMarks || hasActiveSearchHashits || S.term) {
    const boxes = document.querySelectorAll('#msgs, .sdk-msgs');
    if (hasActiveSearchMarks || hasActiveSearchHashits) {
      for (const box of boxes) clearSearchAnnotations(box);
      hasActiveSearchMarks = false;
      hasActiveSearchHashits = false;
    }
    if (S.term) {
      for (const box of boxes) markMatches(box);
    }
  }
  updateMatchNav();
}

/** 在已渲染的 DOM 里给命中词套 <mark>, 走文本节点所以不会破坏标签。 */
function markMatches(root) {
  if (!S.term) return 0;
  const key = searchHighlightKey();
  const budget = searchMarkBudget(root);
  if (!budget) return 0;
  const history = root.closest('.sdk-history');
  if (history) history._searchHighlightKey = key;
  stampDiffViewSearchKey(root, '__partial__');
  const disclosures = prepareSearchDisclosures(root, key);
  if (S.opts.regex) return markRegexMatches(root, key, disclosures);
  const re = reTerm(true);
  if (!re) return 0;
  // 只高亮正文: 折叠预览是正文副本, 高亮在那里会造成重复计数。
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT, {
    acceptNode: n => {
      const msg = n.parentElement.closest('.msg');
      return n.parentElement.closest('mark, .hashit, .turn-process-body[hidden], .mb[hidden], .fold-preview, .thinking-disclosure, .katex, .mermaid-toolbar')
        || !msg || !SEARCH_ROLES.has(msg.dataset.role)
        ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT;
    },
  });
  let count = 0;
  // Advance the walker before replacing its current node.
  for (let t = walker.nextNode(); t && count < budget;) {
    const frag = document.createDocumentFragment();
    let last = 0, m;
    re.lastIndex = 0;
    while ((m = re.exec(t.nodeValue))) {
      if (!m[0]) { re.lastIndex += re.unicode && t.nodeValue.codePointAt(re.lastIndex) > 0xffff ? 2 : 1; continue; }
      frag.append(t.nodeValue.slice(last, m.index));
      const mk = document.createElement('mark');
      mk.textContent = m[0];
      frag.appendChild(mk);
      hasActiveSearchMarks = true;
      last = m.index + m[0].length;
      if (++count >= budget) break;
    }
    const next = count < budget ? walker.nextNode() : null;
    if (last) {
      const host = t.parentElement;
      frag.append(t.nodeValue.slice(last));
      t.replaceWith(frag);
      markSearchHost(host);
    }
    t = next;
  }
  if (count < budget) stampDiffViewSearchKey(root, key);
  return count;
}

async function markRegexMatches(root, key, disclosures) {
  if (disclosures.length) await Promise.all(disclosures);
  if (key !== searchHighlightKey() || !root.isConnected) return;
  if (!searchMarkBudget(root)) { updateMatchNav(); return; }
  const walker = document.createTreeWalker(root, NodeFilter.SHOW_TEXT, {
    acceptNode: n => {
      const msg = n.parentElement?.closest('.msg');
      return n.parentElement?.closest('mark, .hashit, .turn-process-body[hidden], .mb[hidden], .fold-preview, .thinking-disclosure, .katex, .mermaid-toolbar')
        || !msg || !SEARCH_ROLES.has(msg.dataset.role)
        ? NodeFilter.FILTER_REJECT : NodeFilter.FILTER_ACCEPT;
    },
  });
  const targets = [];
  for (let node = walker.nextNode(); node; node = walker.nextNode()) targets.push(node);
  let capped = false;
  for (const node of targets) {
    const text = node.nodeValue;
    const ranges = await regexMatches(text);
    if (key !== searchHighlightKey() || !root.isConnected) return;
    if (!node.isConnected || node.nodeValue !== text || node.parentElement.closest('mark')) continue;
    const budget = searchMarkBudget(root);
    if (budget <= 0) { capped = true; break; }
    if (!ranges.length) continue;
    const fragment = document.createDocumentFragment();
    let last = 0;
    for (const [start, end] of ranges.slice(0, budget)) {
      fragment.append(text.slice(last, start));
      const mark = document.createElement('mark');
      mark.textContent = text.slice(start, end);
      fragment.append(mark);
      hasActiveSearchMarks = true;
      last = end;
    }
    const host = node.parentElement;
    fragment.append(text.slice(last));
    node.replaceWith(fragment);
    markSearchHost(host);
    if (ranges.length >= budget) { capped = true; break; }
  }
  if (!capped) stampDiffViewSearchKey(root, key);
  updateMatchNav();
}

function visibleSearchMarks(box) {
  return [...(box?.querySelectorAll('mark') || [])].filter(mark =>
    mark.checkVisibility ? mark.checkVisibility({visibilityProperty: true}) : mark.offsetParent);
}

function jumpMark(delta) {
  const box = activeSearchBox(), marks = visibleSearchMarks(box);
  if (!marks.length) return;
  const index = marks.findIndex(mark => mark.classList.contains('cur'));
  const next = index < 0 ? (delta > 0 ? 0 : marks.length - 1) : (index + delta + marks.length) % marks.length;
  focusSearchMark(box, marks[next]);
}

function focusSearchMark(box, mark) {
  box.querySelector('mark.cur')?.classList.remove('cur');
  mark.classList.add('cur');
  jumpWithinConversation(mark);
  updateMatchNav();
}

function updateMatchNav({jump = false} = {}) {
  const c = $('#mcount');
  if (!c) return 0;
  c.parentElement.hidden = !S.term;
  if (!S.term) {
    if (c.textContent !== '本页无匹配') c.textContent = '本页无匹配';
    c.classList.remove('capped');
    c.removeAttribute('title');
    if (!c._navBound) {
      $('#m-prev').onclick = () => jumpMark(-1);
      $('#m-next').onclick = () => jumpMark(1);
      c._navBound = true;
    }
    return 0;
  }
  const box = activeSearchBox();
  const hits = box?.querySelectorAll('mark').length || 0;
  const markCapped = hits >= MARK_MAX;
  const current = box?.querySelector('mark.cur');
  const marks = current ? visibleSearchMarks(box) : null;
  const index = marks?.indexOf(current) ?? -1;
  S.cur = index;
  c.textContent = index >= 0 ? `${index + 1}/${marks.length}${markCapped ? '+' : ''} 处匹配`
    : hits ? `${hits}${markCapped ? '+' : ''} 处匹配` : '本页无匹配';
  const capped = markCapped || Boolean(box?.querySelector('.hashit'));
  c.classList.toggle('capped', capped);
  if (capped) {
    c.title = `命中过多：只标注前 ${MARK_MAX} 处、自动展开前 ${AUTO_OPEN_MAX} 条，其余标 ● 需手动展开`;
  } else {
    c.removeAttribute('title');
  }
  $('#m-prev').onclick = () => jumpMark(-1);
  $('#m-next').onclick = () => jumpMark(1);
  c._navBound = true;
  if (jump && hits) jumpMark(1);
  return hits;
}

let searchResultJump = null;
function cancelSearchResultJump() {
  searchResultJump?.abort();
  searchResultJump = null;
}

async function openSearchResult(uid, agent) {
  const opening = openSession(uid, agent, {exact: true});
  const view = inflight, key = searchHighlightKey();
  const jump = searchResultJump = new AbortController();
  const signal = AbortSignal.any([jump.signal, view.signal]);
  const current = () => !signal.aborted && key === searchHighlightKey()
    && S.sel === uid && S.agent === agent;
  $('#detail').addEventListener('click', event => {
    if (event.target.closest('.session-views button')) jump.abort();
  }, {capture: true, signal});
  try {
    await opening;
    if (!current()) return;
    // A saved console layout can cover the conversation. Keep its layout
    // preference while revealing the history this result belongs to.
    if (typeof T !== 'undefined' && !$('#termpane').classList.contains('hidden')) closeTermPane(true);
    if (!SessionContentView.kind && !sessionHasChatView(uid) && SdkView.available(uid, agent))
      SessionContentView.open('sdk', uid, agent);
    const kind = SessionContentView.kind, generation = kind === 'sdk' ? SdkView.generation : null;
    const samePane = () => current() && SessionContentView.kind === kind
      && (generation == null || SdkView.current(generation));
    let box = activeSearchBox();
    if (!box) return;
    await markMatches(box);
    if (!samePane()) return;
    const first = visibleSearchMarks(box)[0];
    const gap = box.querySelector('.history-gap');
    const button = gap?.querySelector('.history-gap-load');
    if (button && historyPagesEnabled() && !(first?.compareDocumentPosition(gap) & Node.DOCUMENT_POSITION_FOLLOWING)) {
      // The first match may be in the omitted middle even when the tail has
      // matches. Read forward only as far as the first matching page.
      const re = reTerm(false);
      const until = async messages => {
        for (const message of messages) {
          if (!samePane()) break;
          if (!SEARCH_ROLES.has(message.role) || !message.text) continue;
          if (S.opts.regex ? (await regexMatches(message.text)).length : re?.test(message.text)) return true;
        }
        return false;
      };
      const located = await loadHistoryPage(uid, agent, button, 'all', {signal, current: samePane, until});
      if (!located || !samePane()) return;
      box = activeSearchBox();
      if (!box) return;
      await markMatches(box);
    }
    if (!samePane() || box !== activeSearchBox()) return;
    const mark = visibleSearchMarks(box)[0];
    if (mark) focusSearchMark(box, mark);
  } finally {
    jump.abort();
    if (searchResultJump === jump) searchResultJump = null;
  }
}

