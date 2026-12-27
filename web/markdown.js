'use strict';

// Keep the original line groups in place while the server prepares colours.
// The final newline of each group belongs to the source and stays copyable.
function fenceContent(lines, first, last) {
  if (last - first <= 48) return esc(lines.slice(first, last).join('\n'));
  const parts = [];
  let end = 0;
  for (let i = first; i < last; i += 48) {
    const next = Math.min(i + 48, last);
    const plain = lines.slice(i, next).join('\n') + (next < last ? '\n' : '');
    end += plain.length;
    parts.push(`<sd-syntax-slice class="syntax-lines" data-end="${end}" style="--syntax-lines:${next - i}">${esc(plain)}</sd-syntax-slice>`);
  }
  return parts.join('');
}

// 轻量 markdown: 代码块 / 表格 / 列表 / 引用 / 标题 / 行内标记
function md(text, full, media = [], context = {}, cache = null) {
  const canCache = Boolean(cache && full && !context.attachments && !media?.length);
  const reuse = canCache && cache.prefix && text.length >= cache.prefix.length && text.startsWith(cache.prefix);
  const baseOffset = reuse ? cache.prefix.length : 0;
  if (canCache && !reuse) { cache.prefix = ''; cache.html = ''; }
  const saved = canCache ? cache.html : '';
  if (canCache) { cache.reused = Boolean(reuse); cache.added = ''; }
  const source = reuse ? text.slice(baseOffset) : (full ? text : clipText(text));
  const lines = source.split('\n');
  const lineStarts = canCache ? new Array(lines.length) : null;
  if (lineStarts) {
    let pos = baseOffset;
    for (let k = 0; k < lines.length; k++) { lineStarts[k] = pos; pos += lines[k].length + 1; }
  }
  const output = [], prose = [];
  let hadUnclosedFence = false;
  const save = (line, html) => {
    if (!canCache || hadUnclosedFence || lineStarts[line] <= cache.prefix.length) return;
    cache.prefix = text.slice(0, lineStarts[line]);
    cache.added = output.join('') + html;
  };
  const flush = (end = lines.length) => {
    if (!prose.length) return;
    const first = end - prose.length;
    output.push(blocks(prose.join('\n'), media, context, canCache && !hadUnclosedFence
      ? (line, html) => save(first + line, html) : null));
    prose.length = 0;
  };
  for (let i = 0; i < lines.length;) {
    const attachment = context.attachments && messageAttachmentHtml(lines[i], media, context);
    if (attachment) {
      flush(i);
      output.push(attachment);
      i++;
      continue;
    }
    // 只有独立行上的 Markdown 围栏才是代码块。旧的 split(/```/)
    // 会把句子里提到的 ```python 也当成开头，后半条消息全吞进 pre。
    const open = lines[i].match(/^\s{0,3}(`{3,}|~{3,})[^\S\n]*(.*)$/);
    if (!open || (open[1][0] === '`' && open[2].includes('`'))) {
      prose.push(lines[i++]);
      continue;
    }
    const marker = open[1][0], width = open[1].length;
    let close = i + 1;
    for (; close < lines.length; close++) {
      const found = lines[close].match(/^\s{0,3}(`+|~+)\s*$/);
      if (found && found[1][0] === marker && found[1].length >= width) break;
    }
    // 未闭合围栏只在“展开全文”预览恰好截断时按代码处理；
    // 原文本本身未闭合时保留原样，不再把整条消息误判为代码。
    if (close === lines.length && (full || text.length <= CLIP)) {
      hadUnclosedFence = true;
      prose.push(lines[i++]);
      continue;
    }
    flush(i);
    const info = open[2].trim();
    const language = info.match(/^[\w+.-]+/)?.[0] || '';
    const code = fenceContent(lines, i + 1, close);
    const fence = `<pre><code class="code-block" data-code-lang="${esc(language)}">${code}</code></pre>`;
    if (close < lines.length && language.toLowerCase() === 'mermaid') {
      const vertical = /^\s*(?:flowchart|graph)\s+(?:TD|TB|BT)\b/i.test(lines[i + 1] || '');
      const grouped = lines.slice(i + 1, close).some(line => /^\s*subgraph\b/i.test(line));
      const height = Math.min(vertical || grouped ? 560 : 320,
        Math.max(94, 54 + (close - i - 1) * (vertical ? 41 : grouped ? 23 : 12)));
      const wide = /^\s*(?:flowchart|graph)\s+LR\b/i.test(lines[i + 1] || '');
      output.push(`<sd-mermaid${wide ? ' data-left-to-right' : ''} style="--diagram-height:${height}px">${fence}</sd-mermaid>`);
      if (!customElements.get('sd-mermaid') && typeof SessionDockAssets === 'object' && SessionDockAssets) {
        void SessionDockAssets.script('mermaid-preview.js').catch(() => {});
      }
    } else output.push(fence);
    if (canCache && !hadUnclosedFence && close < lines.length - 1) {
      save(close + 1, '');
    }
    i = close < lines.length ? close + 1 : close;
  }
  flush();
  const rendered = output.join('');
  if (canCache) {
    cache.html = saved + cache.added;
    cache.tail = rendered.slice(cache.added.length);
  }
  return (saved + rendered) || '<p></p>';
}

// SEND keeps attachments as textual paths in every CLI/SDK. Recognize that
// envelope in user prose, including live items and reloaded native history.
function messageAttachmentHtml(line, media, context) {
  const match = line.match(/^(附件[1-9]\d*): (\.\/sessiondock_attachments\/\d+\/[^\r\n]+|\.\\sessiondock_attachments\\\d+\\[^\r\n]+)\r?$/);
  if (!match || !context.uid) return '';
  const [, label, ref] = match;
  const name = ref.split(/[/\\]/).pop();
  const query = new URLSearchParams({uid: context.uid, ref});
  if (context.agent) query.set('agent', context.agent);
  // The node resolves the reference and applies its existing file checks. Do
  // not interpret a path in history as a browser URL or a native image input.
  const src = appUrl('/api/session/file') + '?' + query;
  if (/\.(png|jpe?g|gif|webp|avif|bmp|apng|ico|svg)$/i.test(name)) {
    const caption = esc(`${label}: ${name}`);
    const known = media?.find(item => item.ref === ref);
    if (known) {
      const preview = imageHtml({...known, alt: `${label}: ${name}`});
      if (preview) {
        context.attachmentRefs?.add(ref);
        return `<div class="media-gallery">${preview.replace('<a ', `<a data-file-ref="${esc(ref)}" data-file-href="${esc(src)}" `)}</div>`;
      }
    }
    const image = `<img loading="lazy" decoding="async" referrerpolicy="no-referrer" data-attachment-preview="true" src="${esc(src)}" alt="${caption}"><span>${caption}</span>`;
    const link = referenceLink(ref, image, context, true).replace('<a ', '<a class="media-link" ');
    return `<div class="media-gallery">${link}</div>`;
  }
  return `<p>${esc(label)}: ${referenceLink(ref, esc(name), context, true)}</p>`;
}

const RE_LIST = /^\s*([-*+]|\d+[.)])\s+/;
const RE_HEAD = /^\s*(#{1,6})\s+(.*)$/;
const RE_QUOTE = /^\s*>\s?/;
const RE_HR = /^\s*([-*_])\s*(\1\s*){2,}$/;
// 表格分隔行: |---|:--:|  至少一个竖线和一串短横
const isSep = s => /^\s*\|?[\s:|-]+\|[\s:|-]*$/.test(s) && s.includes('-');
const cells = s => s.trim().replace(/^\||\|$/g, '').split('|').map(x => x.trim());
const isTable = (ls, i) => ls[i].includes('|') && i + 1 < ls.length && isSep(ls[i + 1]);

function blocks(src, media = [], context = {}, checkpoint = null) {
  const ls = src.split('\n');
  let out = '', i = 0;
  const boundaries = [];
  const emit = html => {
    out += html;
    if (checkpoint) {
      boundaries.push({line: i, bytes: out.length});
      if (boundaries.length > 3) boundaries.shift();
    }
  };
  while (i < ls.length) {
    const line = ls[i];
    if (!line.trim()) { i++; continue; }

    if (isTable(ls, i)) {
      const head = cells(line);
      const align = cells(ls[i + 1]).map(c =>
        /^:-+:$/.test(c) ? 'center' : /-+:$/.test(c) ? 'right' : 'left');
      const at = j => `style="text-align:${align[j] || 'left'}"`;
      i += 2;
      const rows = [];
      while (i < ls.length && ls[i].trim() && ls[i].includes('|')) rows.push(cells(ls[i++]));
      emit(`<div class="tw"><table><thead><tr>${head.map((c, j) => `<th ${at(j)}>${inline(c, media, context)}</th>`).join('')}</tr></thead>`
        + `<tbody>${rows.map(r => `<tr>${r.map((c, j) => `<td ${at(j)}>${inline(c, media, context)}</td>`).join('')}</tr>`).join('')}</tbody></table></div>`);
      continue;
    }

    const h = line.match(RE_HEAD);
    if (h) { i++; emit(`<h3 class="h${h[1].length}">${inline(h[2], media, context)}</h3>`); continue; }

    if (RE_HR.test(line)) { i++; emit('<hr>'); continue; }

    if (RE_LIST.test(line)) {
      const tag = /^\s*\d/.test(line) ? 'ol' : 'ul';
      const start = tag === 'ol' ? parseInt(line.trim(), 10) : 1;
      const sameList = value => RE_LIST.test(value) && (/^\s*\d/.test(value) ? 'ol' : 'ul') === tag;
      const items = [];
      while (i < ls.length && sameList(ls[i])) {
        let item = ls[i++].replace(RE_LIST, '');
        while (i < ls.length && ls[i].trim() && !RE_LIST.test(ls[i]) && /^\s{2,}/.test(ls[i])) {
          item += '\n' + ls[i++].trim();     // 续行并入当前条目
        }
        items.push(`<li>${inline(item, media, context)}</li>`);
        // Blank lines between items make a loose list, not a new counter.
        // Only cross them when the next block is another item of this kind.
        let next = i;
        while (next < ls.length && !ls[next].trim()) next++;
        if (next < ls.length && sameList(ls[next])) i = next;
      }
      emit(`<${tag}${tag === 'ol' && start !== 1 ? ` start="${start}"` : ''}>${items.join('')}</${tag}>`);
      continue;
    }

    if (RE_QUOTE.test(line)) {
      const qs = [];
      while (i < ls.length && RE_QUOTE.test(ls[i])) qs.push(ls[i++].replace(RE_QUOTE, ''));
      emit(`<blockquote>${inline(qs.join('\n'), media, context)}</blockquote>`);
      continue;
    }

    const para = [];
    while (i < ls.length && ls[i].trim() && !RE_LIST.test(ls[i]) && !RE_HEAD.test(ls[i])
           && !RE_QUOTE.test(ls[i]) && !RE_HR.test(ls[i]) && !isTable(ls, i)) {
      para.push(ls[i++]);
    }
    if (para.length) emit(`<p>${inline(para.join('\n'), media, context)}</p>`);
    else i++;                                 // 兜底: 保证 i 一定前进
  }
  // Two blocks remain mutable: an unfinished line can still become a
  // table separator or merge into the preceding loose list.
  if (boundaries.length === 3) checkpoint(boundaries[0].line, out.slice(0, boundaries[0].bytes));
  return out;
}

const RE_MD_IMAGE = /!\[([^\]]*)\]\(\s*(<[^>]+>|[^\s)]+)(?:\s+["'][^"']*["'])?\s*\)/g;

function replaceInlineCodeSpans(s, onSpan) {
  if (!s.includes('`')) return s;
  let out = '', lineStart = 0;
  for (let nl = 0; nl <= s.length; nl++) {
    if (nl < s.length && s.charCodeAt(nl) !== 10) continue;
    const runs = [];
    const byLen = new Map();
    for (let p = lineStart; p < nl;) {
      if (s.charCodeAt(p) !== 96) { p++; continue; }
      let end = p + 1;
      while (end < nl && s.charCodeAt(end) === 96) end++;
      const len = end - p, idx = runs.length;
      runs.push({start: p, end, len});
      let bucket = byLen.get(len);
      if (!bucket) { bucket = {indices: [], pos: 0}; byLen.set(len, bucket); }
      bucket.indices.push(idx);
      p = end;
    }
    if (runs.length < 2) {
      out += s.slice(lineStart, nl);
    } else {
      let cursor = lineStart;
      for (let r = 0; r < runs.length;) {
        const open = runs[r], bucket = byLen.get(open.len);
        while (bucket.pos < bucket.indices.length && bucket.indices[bucket.pos] <= r) bucket.pos++;
        if (bucket.pos >= bucket.indices.length) { r++; continue; }
        const closeIdx = bucket.indices[bucket.pos];
        const close = runs[closeIdx];
        out += s.slice(cursor, open.start) + onSpan(s.slice(open.end, close.start));
        cursor = close.end;
        r = closeIdx + 1;
      }
      out += s.slice(cursor, nl);
    }
    if (nl < s.length) out += '\n';
    lineStart = nl + 1;
  }
  return out;
}

const RE_REFERENCE = /(?<![A-Za-z0-9_@/\\:.-])(?:(?:https?:\/\/|www\.)[^\s<>"'`\u0000，。；、！？]+|[A-Za-z]:[/\\][^\s<>"'`\u0000，。；、！？()[\]{}]*|(?:~\/|\.\.?\/|\/|[A-Za-z0-9_.-]+\/)[^\s<>"'`\u0000，。；、！？()[\]{}]+|[A-Za-z0-9_-][A-Za-z0-9_.-]*\.[A-Za-z][A-Za-z0-9_-]*(?::\d+(?::\d+)?|#L\d+(?:C\d+)?)?)/gi;
// Prose web addresses also link outside parentheses. Keep Markdown emphasis
// and Chinese prose delimiters outside the destination.
const RE_WEB_REFERENCE = /(?<![A-Za-z0-9_@/\\:.-])(?:https?:\/\/|www\.)[^\s<>"'`*\u0000，。；、！？（）【】“”‘’：]+/gi;
const labdeskBase = SessionDockCapabilities.integration('labdesk');
const experimentIdPattern = String.raw`(?:([A-Z0-9][A-Z0-9_-]*)-)?([ED]\d+)(?:[ \t]*/[ \t]*(S\d+))?`;
const RE_EXPERIMENT_ID = new RegExp(`^${experimentIdPattern}$`, 'i');
const RE_EXPERIMENT_REFERENCE = new RegExp(String.raw`(?<![\w@/\\:.#?&=%-])${experimentIdPattern}(?![\w@/\\#-]|\.\w|:\d)`, 'gi');
const labdeskNormalizeDir = (path, windows) => `/${windows ? path.toLowerCase() : path}/`
  .replace(windows ? /[/\\]+/g : /\/+/g, '/');
const LABDESK_CWD_CACHE_LIMIT = 2048;
let labdeskProjects = new Map();
let labdeskProjectsByPrefix = new Map();
const labdeskProjectByCwd = new Map();
let labdeskRefreshTimer = null;

function labdeskSessionCwd() {
  const row = indexedSessions().byUid.get(S.sel);
  return cache.get(viewKey(S.sel, S.agent))?.meta?.cwd
    || (S.agent ? row?.agent_items?.find(item => item.id === S.agent)?.cwd
      : row?.cwd || currentSessionCwd());
}

function labdeskProjectForCwd(cwd) {
  if (!cwd || !labdeskProjects.size) return;
  if (labdeskProjectByCwd.has(cwd)) return labdeskProjectByCwd.get(cwd);
  const windows = isWindowsDrivePath(cwd) || cwd.startsWith('\\\\');
  const path = labdeskNormalizeDir(cwd, windows);
  let match, lastEnd = -1, lastLength = 0;
  for (const [project, entry] of labdeskProjects) {
    const dir = windows ? entry.winDir : entry.posixDir;
    const start = path.lastIndexOf(dir);
    if (start < 0) continue;
    const end = start + dir.length;
    // Prefer the closest project directory, and the most specific path at that depth.
    if (end > lastEnd || (end === lastEnd && dir.length > lastLength)) {
      match = project;
      lastEnd = end;
      lastLength = dir.length;
    } else if (end === lastEnd && dir.length === lastLength) {
      match = undefined;
    }
  }
  if (labdeskProjectByCwd.size >= LABDESK_CWD_CACHE_LIMIT) {
    labdeskProjectByCwd.delete(labdeskProjectByCwd.keys().next().value);
  }
  labdeskProjectByCwd.set(cwd, match);
  return match;
}

function scheduleLabdeskProjects() {
  if (labdeskRefreshTimer === null && !document.hidden && !SessionDockNetwork.paused
      && document.querySelector('sd-labdesk-ref')) {
    labdeskRefreshTimer = setTimeout(refreshLabdeskProjects, 0);
  }
}

async function refreshLabdeskProjects() {
  if (document.hidden || SessionDockNetwork.paused || !document.querySelector('sd-labdesk-ref')) {
    labdeskRefreshTimer = null;
    return;
  }
  try {
    const response = await fetch(new URL('api/overview', labdeskBase), {
      cache: 'no-store', credentials: 'same-origin', signal: AbortSignal.timeout(8000),
    });
    if (!response.ok) return;
    const {research_projects, projects_meta} = await response.json();
    if (!Array.isArray(research_projects) || !projects_meta || typeof projects_meta !== 'object') return;
    const projects = new Map(), byPrefix = new Map();
    for (const project of new Set(research_projects)) {
      if (typeof project !== 'string' || !project || !Object.hasOwn(projects_meta, project)) continue;
      const {short, dir} = projects_meta[project] || {};
      if (typeof short !== 'string' || !/^[A-Z0-9][A-Z0-9_-]*$/i.test(short)) continue;
      const prefix = short.toUpperCase();
      const directory = typeof dir === 'string' && dir ? dir : project;
      projects.set(project, {
        prefix,
        directory,
        posixDir: labdeskNormalizeDir(directory, false),
        winDir: labdeskNormalizeDir(directory, true),
      });
      // Ambiguous abbreviations cannot safely identify a Labdesk route.
      byPrefix.set(prefix, byPrefix.has(prefix) ? null : project);
    }
    if (projects.size === labdeskProjects.size
        && [...projects].every(([project, {prefix, directory}]) => {
          const previous = labdeskProjects.get(project);
          return previous?.prefix === prefix && previous.directory === directory;
        })) return;
    labdeskProjects = projects;
    labdeskProjectsByPrefix = byPrefix;
    labdeskProjectByCwd.clear();
    document.querySelectorAll('sd-labdesk-ref').forEach(ref => ref.updateLink());
  } catch {
    // Preserve the last successful list when Labdesk is unavailable.
  } finally {
    labdeskRefreshTimer = setTimeout(refreshLabdeskProjects, 60000);
  }
}

if (labdeskBase) {
  customElements.define('sd-labdesk-ref', class extends HTMLElement {
    connectedCallback() {
      this.updateLink();
      scheduleLabdeskProjects();
    }

    updateLink() {
      const match = this.getAttribute('data-ref')?.match(RE_EXPERIMENT_ID);
      if (!match) return;
      const [, prefix, id, step] = match;
      const project = prefix ? labdeskProjectsByPrefix.get(prefix.toUpperCase())
        : labdeskProjectForCwd(this.dataset.cwd);
      const link = this.firstElementChild?.matches('a') ? this.firstElementChild : null;
      if (!project) {
        if (link) link.replaceWith(...link.childNodes);
        return;
      }
      const short = labdeskProjects.get(project).prefix;
      const url = new URL('experiments', labdeskBase);
      url.search = new URLSearchParams({eid: `${short}-${id.toUpperCase()}`, project});
      if (step) url.searchParams.set('step', step.toUpperCase());
      if (link) {
        if (link.href !== url.href) link.href = url.href;
        return;
      }
      const anchor = document.createElement('a');
      anchor.href = url.href;
      anchor.dataset.referenceKind = 'web';
      anchor.target = '_blank';
      anchor.rel = 'noopener noreferrer';
      anchor.append(...this.childNodes);
      this.append(anchor);
    }
  });
  document.addEventListener('visibilitychange', scheduleLabdeskProjects);
  addEventListener('sessiondock-network-resumed', scheduleLabdeskProjects);
}

function labdeskExperimentReference(ref, label, cwd) {
  const directory = cwd ? ` data-cwd="${esc(cwd)}"` : '';
  return `<sd-labdesk-ref data-ref="${esc(ref)}"${directory}>${label}</sd-labdesk-ref>`;
}

const isWindowsDrivePath = path => /^[A-Za-z]:[/\\]/.test(path);
function fileParentDirectory(path) {
  const slash = Math.max(path.lastIndexOf('/'), path.lastIndexOf('\\'));
  // A drive root includes its separator: X: alone is drive-relative.
  return isWindowsDrivePath(path) && slash === 2 ? path.slice(0, 3) : path.slice(0, slash) || '/';
}

function trimReference(raw) {
  let ref = raw.replace(/[.,;:!?]+$/, '');
  for (const [left, right] of [['(', ')'], ['[', ']']]) {
    while (ref.endsWith(right) && ref.split(right).length > ref.split(left).length) ref = ref.slice(0, -1);
  }
  return ref;
}

function taskOutputUrl(log, uid, agent) {
  const query = new URLSearchParams({uid, ref: log.ref, task: log.task});
  if (agent) query.set('agent', agent);
  return appUrl('file.html') + '?' + query;
}

document.addEventListener('click', event => {
  const link = event.target.closest?.('a.task-output-link');
  if (!link || event.defaultPrevented || event.button !== 0 || event.metaKey || event.ctrlKey || event.altKey || event.shiftKey) return;
  event.preventDefault();
  const query = new URL(link.href).searchParams;
  const uid = query.get('uid'), agent = query.get('agent'), ref = query.get('ref');
  const command = backgroundCommandNames(cache.get(viewKey(uid, agent))).get(ref);
  openTaskOutput({ref, task: query.get('task')}, {uid, agent_id: agent}, command, link);
});

function nativeFileLinks(files, context = {uid: S.sel, agent: S.agent}) {
  return (files || []).map(file => {
    if (typeof file.ref !== 'string') return '';
    if (file.task && context.uid) {
      const href = taskOutputUrl(file, context.uid, context.agent);
      return `<div class="mb native-file"><a class="task-output-link" href="${esc(href)}" target="_blank" rel="noopener noreferrer">${uiIcon('terminal')}查看后台输出 · ${esc(TaskOutput.number(file.task))}</a></div>`;
    }
    let name = file.ref.split(/[/\\]/).pop() || file.ref;
    if (/^file:\/\//i.test(file.ref)) {
      try { name = decodeURIComponent(name); } catch { /* 保留原始文件名 */ }
    }
    const link = referenceLink(file.ref, esc(name), context, true);
    return `<div class="mb native-file">附件：${link || esc(name)}</div>`;
  }).join('');
}

function referenceLink(ref, label, context, explicit = false) {
  let href = '';
  if (/^(https?:\/\/|www\.)/i.test(ref)) {
    try {
      const url = new URL(/^www\./i.test(ref) ? 'https://' + ref : ref);
      if (!['http:', 'https:'].includes(url.protocol)) return '';
      href = url.href;
    } catch { return ''; }
  } else {
    // Browser file:// navigation cannot reach a remote node. Resolve only
    // references present in this session, through its authenticated API.
    const withoutLine = ref.replace(/(?::\d+(?::\d+)?|#L\d+(?:C\d+)?)$/, '');
    const windowsDrive = isWindowsDrivePath(withoutLine);
    const fileUri = /^file:\/\//i.test(withoutLine);
    if (!context.uid || (!windowsDrive && !fileUri && /^[a-z][a-z0-9+.-]*:/i.test(withoutLine)) || ref.startsWith('//')) return '';
    if (/^[A-Z0-9]+(?:\/[A-Z0-9]+)+$/.test(ref)) return '';
    // Rendering is lexical only. Resolve history, existence and ambiguity on
    // explicit navigation/menu actions, never once per render or SSE update.
    // Require an ASCII first component for inferred POSIX paths so a slash
    // between phrases cannot turn the second phrase into an absolute path.
    if (!explicit && withoutLine.startsWith('/') && !/^\/[A-Za-z][A-Za-z0-9._+-]*(?:\/|$)/.test(withoutLine)) return '';
    const filename = /^[^\s/<>"'`=;|{}\[\]]+\.[a-zA-Z][\w.-]*$/.test(withoutLine);
    const path = windowsDrive || fileUri || /^(?:~\/|\.\.?\/|\/)[^\n]+$/.test(withoutLine)
      || (!/[\s<>"'`=;|{}\[\]]/.test(withoutLine) && withoutLine.includes('/')
          && (withoutLine.endsWith('/') || /^[^/]+\.[a-zA-Z][\w.-]*$/.test(withoutLine.split('/').pop())))
      || filename;
    if (!path && !explicit) return '';
    const query = new URLSearchParams({uid: context.uid, ref});
    if (context.agent) query.set('agent', context.agent);
    if (context.previewEnd) query.set('preview_end', context.previewEnd);
    href = appUrl('/api/session/file') + '?' + query;
    const open = appUrl('file.html') + '?' + query + '&open=1';
    return `<a href="${esc(open)}" data-file-ref="${esc(ref)}" data-file-href="${esc(href)}" target="_blank" rel="noopener noreferrer">${label}</a>`;
  }
  return `<a href="${esc(href)}" data-reference-kind="web" target="_blank" rel="noopener noreferrer">${label}</a>`;
}

const fileMenu = document.createElement('div');
fileMenu.id = 'file-menu'; fileMenu.className = 'ctx-menu'; fileMenu.hidden = true;
fileMenu.setAttribute('role', 'menu'); fileMenu.setAttribute('aria-label', '文件操作');
const fileMenuTargetText = document.createElement('div');
fileMenuTargetText.id = 'file-menu-target'; fileMenuTargetText.className = 'ctx-menu-target';
fileMenuTargetText.dir = 'auto';
fileMenu.appendChild(fileMenuTargetText);
fileMenu.setAttribute('aria-describedby', fileMenuTargetText.id);
for (const [action, label] of [['copy-path', '复制完整路径'],
  ['copy-directory', '复制所在目录路径'], ['download', '下载'],
  ['copy-url', '复制链接地址'], ['open-web', '在新标签页打开']]) {
  const button = document.createElement('button');
  button.type = 'button'; button.dataset.action = action; button.textContent = label;
  button.setAttribute('role', 'menuitem'); fileMenu.appendChild(button);
}
document.body.appendChild(fileMenu);
let fileMenuTarget = null;
function closeFileMenu() { fileMenu.hidden = true; fileMenuTarget = null; }

async function copyFileText(text) {
  if (navigator.clipboard?.writeText) {
    try { await navigator.clipboard.writeText(text); return; } catch { /* HTTP fallback */ }
  }
  const input = document.createElement('textarea');
  input.value = text; input.style.cssText = 'position:fixed;left:-10000px;top:0';
  document.body.appendChild(input); input.select();
  try { if (!document.execCommand('copy')) throw new Error('复制失败'); }
  finally { input.remove(); }
}

document.addEventListener('contextmenu', async event => {
  const link = event.target.closest('.mb a[data-file-ref], .mb a[data-local-path], .mb a[data-reference-kind="web"]');
  if (!link) return;
  event.preventDefault(); closeItemMenu();
  const target = fileMenuTarget = {path: link.dataset.localPath, href: link.dataset.fileHref || link.href,
    kind: link.dataset.referenceKind === 'web' ? 'web' : link.dataset.fileKind};
  const place = () => {
    fileMenu.hidden = false;
    placeFixedMenu(fileMenu, event.clientX, event.clientY);
  };
  if (link.dataset.fileRef) {
    fileMenuTargetText.textContent = '正在读取文件信息…';
    for (const button of fileMenu.querySelectorAll('button')) button.hidden = true;
    place();
    try {
      if (!SessionDockCapabilities.allows('files')) throw new Error('Rust 后端尚未实现文件解析与文件操作。');
      const query = new URL(target.href).searchParams, ref = query.get('ref');
      const data = await postJson('/api/session/resolve-files',
        {uid:query.get('uid'), agent:query.get('agent') || '', refs:[ref],
          preview_end: Number(query.get('preview_end')) || undefined}, {fallback: '无法读取文件信息'});
      const detail = data.targets?.find(item => item.ref === ref);
      const path = detail?.path || data.resolved?.[ref];
      if (typeof path !== 'string' || !(path.startsWith('/') || path.startsWith('\\\\') || isWindowsDrivePath(path))) {
        const failure = data.errors?.find(item => item.ref === ref);
        throw new Error(failure?.error || '文件不存在或有多个同名文件，请使用完整路径。');
      }
      if (fileMenuTarget !== target || !link.isConnected) return;
      target.path = path;
      target.kind = ['file', 'directory'].includes(detail?.kind) ? detail.kind : 'unknown';
    } catch (error) {
      if (fileMenuTarget === target) { fileMenuTargetText.textContent = error.message || '无法读取文件信息'; place(); }
      return;
    }
  }
  fileMenuTargetText.textContent = fileMenuTarget.kind === 'web' ? fileMenuTarget.href : fileMenuTarget.path;
  // 目录和类型未确认的目标不能下载，直接不显示该项，不留灰色菜单项。
  const actions = fileMenuTarget.kind === 'web'
    ? ['copy-url', 'open-web']
    : fileMenuTarget.kind === 'file' ? ['copy-path', 'copy-directory', 'download']
    : ['copy-path'];
  fileMenu.setAttribute('aria-label', fileMenuTarget.kind === 'web' ? '链接操作' : '文件操作');
  for (const button of fileMenu.querySelectorAll('button')) {
    button.hidden = !actions.includes(button.dataset.action);
  }
  place();
  fileMenu.querySelector('button:not([hidden])').focus({preventScroll: true});
});
document.addEventListener('pointerdown', event => {
  if (!fileMenu.contains(event.target)) closeFileMenu();
}, true);
addEventListener('resize', closeFileMenu);
document.addEventListener('scroll', event => {
  if (!fileMenu.contains(event.target)) closeFileMenu();
}, true);
fileMenu.addEventListener('keydown', event => {
  const buttons = [...fileMenu.querySelectorAll('button:not([hidden])')];
  const index = buttons.indexOf(document.activeElement);
  if (event.key === 'Escape') { event.preventDefault(); closeFileMenu(); }
  if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
    event.preventDefault();
    buttons[(index + (event.key === 'ArrowDown' ? 1 : buttons.length - 1)) % buttons.length].focus();
  }
});
fileMenu.addEventListener('click', async event => {
  const action = event.target.closest('button')?.dataset.action;
  const target = fileMenuTarget;
  if (!action || !target) return;
  closeFileMenu();
  try {
    if (action === 'copy-path') await copyFileText(target.path);
    else if (action === 'copy-directory' && target.kind === 'file') {
      await copyFileText(fileParentDirectory(target.path));
    }
    else if (action === 'copy-url') await copyFileText(target.href);
    else if (action === 'open-web') window.open(target.href, '_blank', 'noopener,noreferrer');
    else if (action === 'download') {
      const url = new URL(target.href); url.searchParams.set('download', '1');
      const link = document.createElement('a'); link.href = url.href;
      link.download = ''; document.body.appendChild(link); link.click(); link.remove();
    }
  } catch (error) { await appAlert(error.message || '文件操作失败'); }
});

function inline(s, media = [], context = {}) {
  s = String(s).replace(/\u0000/g, '');
  const codeSpans = [], codeLabels = [], codeText = [];
  s = replaceInlineCodeSpans(s, raw => {
    // Markdown 代码跨度允许内容中出现更长的反引号串，例如用单反引号
    // 包住 ```python。先占位再处理图片/粗体，避免代码内容被二次解析。
    const content = raw.startsWith(' ') && raw.endsWith(' ') && /\S/.test(raw)
      ? raw.slice(1, -1) : raw;
    const code = `<code>${esc(content)}</code>`;
    codeText.push(content);
    codeLabels.push(code);
    codeSpans.push(code);
    return `\u0000CODE${codeSpans.length - 1}\u0000`;
  });
  const images = [];
  s = s.replace(RE_MD_IMAGE, (_, alt, raw) => {
    const ref = raw.replace(/^<|>$/g, '');
    const found = media.find(x => x.ref === ref);
    const src = found?.src || ref;
    const html = imageHtml({ ...(found || {}), src, alt: alt || found?.alt || '图片' }, true);
    if (!html) return `[图片: ${alt || ref}]`;
    images.push(html);
    return `\u0000IMG${images.length - 1}\u0000`;
  });
  const links = [];
  const keepLink = html => {
    links.push(html);
    return `\u0000LINK${links.length - 1}\u0000`;
  };
  const keepCodeReference = (_raw, i) => {
    const ref = codeText[+i], code = codeLabels[+i];
    const match = labdeskBase && ref.match(RE_EXPERIMENT_ID);
    if (match && (match[1] || context.cwd)) {
      return keepLink(labdeskExperimentReference(ref, code, match[1] ? '' : context.cwd));
    }
    return keepLink(referenceLink(ref, code, context) || code);
  };
  const emphasis = text => text
    .replace(/\*\*([^*\n]+)\*\*/g, '<b>$1</b>')
    .replace(/(^|[^*\w])\*([^*\n]+)\*(?!\w)/g, '$1<i>$2</i>');
  // Standard Markdown links display their label only. Keep the destination
  // in link metadata for navigation/menu actions, never append it to the label.
  s = s.replace(/\[([^\]\n]+)\]\(\s*(<[^>\n]+>|(?:[^\s()]|\([^\s()]*\))+)(?:\s+["']([^"']*)["'])?\s*\)/g,
    (_raw, label, target, title) => {
      const content = emphasis(esc(label)).replace(/\u0000CODE(\d+)\u0000/g,
        (_, i) => codeLabels[+i] || '');
      const ref = target.replace(/^<|>$/g, '');
      let html = referenceLink(ref, content, context, true) || content;
      if (title !== undefined && html.startsWith('<a ')) html = html.replace('<a ', `<a title="${esc(title)}" `);
      return keepLink(html);
    });
  const linkCandidate = (raw, offset, source) => {
    // Do not link a suffix of a scheme, identifier or email address.
    if (offset && /[\w@/\\:.-]/.test(source[offset - 1])) return raw;
    const ref = trimReference(raw);
    const html = referenceLink(ref, esc(ref), context);
    return html ? keepLink(html) + raw.slice(ref.length) : raw;
  };
  // Existing Markdown links, images and code spans are already placeholders,
  // so web linkification cannot rewrite their labels or destinations.
  s = s.replace(RE_WEB_REFERENCE, linkCandidate);
  if (labdeskBase) {
    s = s.replace(RE_EXPERIMENT_REFERENCE, (ref, prefix) => prefix || context.cwd
      ? keepLink(labdeskExperimentReference(ref, esc(ref), prefix ? '' : context.cwd)) : ref);
  }
  // Parentheses opt file references in prose into linkification. Code spans
  // are explicit references too, including outside parentheses.
  const parenthesized = (part, explicit) => {
    // A complete target may itself contain balanced parentheses. Do not split
    // a URL or a filename such as report(final).pdf into several links.
    // Preserve every delimiter, space and optional Markdown title. Only wrap
    // the existing target substring; never synthesize a label or new text.
    const match = part.match(/^(\s*)(<([^<>\n]+)>|(?:[^\s()]|\([^\s()]*\))+)(\s+(?:["'][^"']*["'])\s*|\s*)$/);
    if (match && !match[2].includes('\u0000')) {
      const ref = match[3] || match[2];
      const html = referenceLink(ref, esc(ref), context, explicit);
      if (html) return match[1] + (match[3] ? '<' : '') + keepLink(html)
        + (match[3] ? '>' : '') + match[4];
    }
    return part.replace(/\u0000CODE(\d+)\u0000/g, keepCodeReference).replace(RE_REFERENCE, linkCandidate);
  };
  if (s.includes('(') || s.includes('（')) {
    const parts = [], stack = [];
    let start = 0, open = -1;
    for (let i = 0; i < s.length; i++) {
      if (s[i] === '(' || s[i] === '（') {
        if (!stack.length) open = i;
        stack.push(s[i] === '(' ? ')' : '）');
      } else if (stack.length && s[i] === stack[stack.length - 1]) {
        stack.pop();
        if (!stack.length) {
          parts.push(s.slice(start, open + 1), parenthesized(s.slice(open + 1, i), s[open - 1] === ']'), s[i]);
          start = i + 1;
        }
      }
    }
    parts.push(s.slice(start));
    s = parts.join('');
  }
  s = s.replace(/\u0000CODE(\d+)\u0000/g, keepCodeReference);
  return emphasis(esc(s))
    .replace(/\u0000LINK(\d+)\u0000/g, (_, i) => links[+i] || '')
    .replace(/\u0000CODE(\d+)\u0000/g, (_, i) => codeSpans[+i] || '')
    .replace(/\u0000IMG(\d+)\u0000/g, (_, i) => images[+i] || '');
}
