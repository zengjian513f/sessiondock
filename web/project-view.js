'use strict';

// The compact project view is an opt-in, same-origin embedding of this page.
const PROJECT_VIEW = (() => {
  const input = (new URLSearchParams(location.search).get('embedded_project') || '').trim();
  // The Hub can serve Windows rows on a Unix host. Match the lexical key in
  // ProjectScope, but keep the supplied spelling for new-session requests.
  const windowsPath = /^(?:[a-z]:[\\/]|\\\\|\/\/)/i;
  const windows = windowsPath.test(input);
  const path = input.replace(windows ? /[\\/]+$/ : /\/+$/, '');
  const validParts = parts => parts.split('/').every(part => part && part !== '.' && part !== '..');
  function windowsKey(value) {
    if (!windowsPath.test(value)) return '';
    const key = value.replace(/[\\/]+$/, '').replaceAll('\\', '/').toLowerCase()
      .replace(/^\/\/\?\/unc\//, '//').replace(/^\/\/\?\/(?=[a-z]:\/)/, '');
    if (/^[a-z]:\//.test(key)) return validParts(key.slice(3)) ? key : '';
    if (/^\/\/[^/?]+\/./.test(key)) return validParts(key.slice(2)) ? key : '';
    return '';
  }
  let sameOriginFrame = false;
  try { sameOriginFrame = window.parent !== window && window.parent.location.origin === location.origin; } catch {}
  const key = windows ? windowsKey(path) : path.startsWith('/') && validParts(path.slice(1)) ? path : '';
  const cwd = sameOriginFrame && key ? path : '';
  const match = row => {
    if (!cwd) return true;
    const raw = String(row?.cwd || '');
    const candidate = windows ? windowsKey(raw) : raw.replace(/\/+$/, '');
    return candidate === key || candidate.startsWith(key + '/');
  };
  // The embedding page may name what it is showing; new sessions start with
  // this text in the composer (never sent automatically).
  const prompt = cwd ? String(new URLSearchParams(location.search).get('embedded_prompt') || '')
    .replace(/\r\n?/g, '\n').trim().slice(0, 4000) : '';
  const rows = items => cwd ? items.filter(match) : items;
  const scope = query => { if (cwd) query.set('project', cwd); return query; };
  const inheritPreference = key => /^(theme|font|interfaceScale|modelFavorites|newNode|newModel[\w]*\..+|agentStartMode\..+)$/.test(key);
  const error = text => cwd ? String(text).replaceAll(cwd, '当前项目') : text;
  const narrow = matchMedia('(max-width: 720px)');

  function setListOpen(open, restoreFocus = true) {
    if (!cwd || (open && !narrow.matches)
        || document.body.classList.contains('project-list-open') === open) return;
    const toggle = document.getElementById('project-list-toggle');
    document.body.classList.toggle('project-list-open', open);
    document.getElementById('right').inert = open;
    document.getElementById('project-list-scrim').hidden = !open;
    const close = document.getElementById('project-list-close');
    close.hidden = !open;
    toggle?.setAttribute('aria-expanded', String(open));
    if (open) close.focus();
    else if (restoreFocus) toggle?.focus({preventScroll: true});
  }

  function bindListButton(button, fallback) {
    if (!cwd) { button.onclick = fallback; return; }
    button.id = 'project-list-toggle';
    button.innerHTML = '<svg class="ui-icon" aria-hidden="true"><use href="#i-list"/></svg>';
    button.title = button.ariaLabel = '会话列表';
    button.setAttribute('aria-controls', 'left');
    button.setAttribute('aria-expanded', String(document.body.classList.contains('project-list-open')));
    button.onclick = () => setListOpen(true);
  }

  if (cwd) {
    document.documentElement.classList.add('project-view');
    const toolbar = document.getElementById('project-view-tools');
    toolbar.hidden = false;
    toolbar.append(document.getElementById('new-session'));
    document.getElementById('project-list-close').onclick = () => setListOpen(false);
    document.getElementById('project-list-scrim').onclick = () => setListOpen(false);
    narrow.addEventListener('change', event => {
      if (!event.matches) setListOpen(false, false);
    });
    document.addEventListener('DOMContentLoaded', () => {
      window.parent.postMessage({type: 'sessiondock-project-ready'}, location.origin);
      document.addEventListener('keydown', event => {
        if (event.key !== 'Escape' || event.defaultPrevented
            || document.querySelector('dialog[open], :popover-open')) return;
        if (document.body.classList.contains('project-list-open')) {
          event.preventDefault();
          setListOpen(false);
          return;
        }
        if (event.target.closest?.('input, textarea, select, [contenteditable], #xterm')) return;
        window.parent.postMessage({type: 'sessiondock-project-close'}, location.origin);
      });
    });
  }

  return {cwd, prompt, match, rows, scope, inheritPreference, error, bindListButton, setListOpen};
})();
