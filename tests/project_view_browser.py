#!/usr/bin/env python3
"""Embedded project view with native SessionDock new-session and SDK composer."""
from __future__ import annotations

import argparse
from contextlib import ExitStack
from html import escape
from pathlib import Path
from types import SimpleNamespace
import tempfile
from time import monotonic
from urllib.parse import parse_qs, urlencode, urlsplit

from playwright.sync_api import expect, sync_playwright

from claude_sdk_fixtures import ClaudeFixture
from history_fixtures import BINARY
from hub_fixtures import FakeNode, Hub, free_port
from network_fault_fixtures import StalledResponses
from node_auth_fixtures import TOKEN, node_env


def open_project_frame(page, base, project_url):
    page.route(base + '/embed-fixture', lambda route: route.fulfill(
        content_type='text/html',
        body='<style>body{margin:0} iframe{width:100%;height:100dvh;border:0}</style>'
             f'<iframe title="project" src="{escape(project_url, quote=True)}"></iframe>'))
    page.goto(base + '/embed-fixture')
    return page.frame_locator('iframe')


def exercise_windows_projects(browser, base, other, screenshots):
    original = other.state()['row']
    for name, project, child, width, theme in (
        ('drive', r'C:\Work Area\项目', r'\\?\c:\work area\项目/sub', 1100, 'light'),
        ('unc', '//Server/Share/Work', r'\\?\UNC\server\SHARE\work\sub', 390, 'dark'),
    ):
        title = 'Windows project ' + name
        other.set(row={**original, 'title': title, 'cwd': child})
        page = browser.new_page(viewport={'width': width, 'height': 760}, color_scheme=theme,
                                service_workers='block')
        try:
            url = base + '/?' + urlencode({'embedded_project': project + '\\'})
            frame = open_project_frame(page, base, url)
            expect(frame.locator('html')).to_have_class('project-view')
            if width <= 720:
                frame.get_by_role('button', name='会话列表', exact=True).click()
            expect(frame.locator('#side .item')).to_have_count(1, timeout=12000)
            expect(frame.locator('#side .item')).to_contain_text(title)
            # The fake node ignores project=, so the Hub must filter its rows too.
            checks = frame.locator('html').evaluate('''async (_, project) => {
              async function paths(scope) {
                const url = appUrl('api/sessions?' + new URLSearchParams({project: scope}));
                const {data} = await SessionDockNetwork.readList(url);
                return data.sessions.map(row => row.cwd);
              }
              return [await paths(project), await paths(project.slice(0, -1)),
                      PROJECT_VIEW.match({cwd: project + '-archive'}),
                      PROJECT_VIEW.match({cwd: project + '/../../outside'})];
            }''', project)
            assert checks == [[child], [], False, False], checks
            frame.locator('#project-view-tools #new-session').click()
            dialog = frame.get_by_role('dialog', name='新建会话')
            expect(dialog).to_be_visible()
            expect(dialog.locator('#new-cwd')).to_be_hidden()
            expect(dialog.locator('#new-cwd')).to_have_value(project)
            if screenshots:
                page.screenshot(path=str(screenshots / f'{width}-{theme}-windows-{name}.png'))
            page.goto(url)
            expect(page.locator('html')).not_to_have_class('project-view')
        finally:
            page.close()
            other.set(row=original)
    print('PASS embedded Windows drive and UNC scope, directory boundaries and launcher cwd', flush=True)


def exercise_link_recovery(browser, base, project, theme, screenshots):
    missing = 'claude:00000000-0000-4000-8000-000000000000'
    project_url = base + '/?' + urlencode({'embedded_project': str(project), 'sid': missing})
    page = browser.new_page(viewport={'width': 390, 'height': 760}, color_scheme=theme,
                            service_workers='block')
    frame = open_project_frame(page, base, project_url)
    toggle = frame.get_by_role('button', name='会话列表', exact=True)
    notice = frame.locator('#session-link-notice')
    title = frame.locator('#a-session-title')
    expect(notice).to_contain_text('找不到此会话')
    expect(toggle).to_be_visible()
    expect(frame.locator('#left')).to_be_hidden()
    if screenshots:
        page.screenshot(path=str(screenshots / f'390-{theme}-missing-link.png'))
    toggle.click()
    row = frame.locator('#side .item').filter(has_text='earlier synthetic Claude prompt')
    expect(row).to_be_visible()
    if screenshots:
        page.screenshot(path=str(screenshots / f'390-{theme}-missing-link-list.png'))
    row.click()
    expect(title).to_have_text('earlier synthetic Claude prompt')
    expect(notice).to_be_hidden()
    frame.locator('html').evaluate('() => history.back()')
    expect(notice).to_contain_text('找不到此会话')
    expect(toggle).to_be_visible()
    frame.locator('html').evaluate('() => history.forward()')
    expect(title).to_have_text('earlier synthetic Claude prompt')
    expect(notice).to_be_hidden()
    frame.locator('html').evaluate('() => history.back()')
    expect(notice).to_contain_text('找不到此会话')
    toggle.click()
    row.click()
    expect(notice).to_be_hidden()
    expect(frame.locator('#left')).to_be_hidden()
    expect(title).to_have_text('earlier synthetic Claude prompt')
    page.close()

    page = browser.new_page(viewport={'width': 390, 'height': 760}, color_scheme=theme,
                            service_workers='block')
    catalog_available = False

    def catalog(route):
        if catalog_available:
            route.continue_()
        else:
            route.fulfill(status=503)

    page.route(lambda url: urlsplit(url).path == '/api/sessions', catalog)
    frame = open_project_frame(page, base, project_url)
    expect(frame.locator('#detail .empty')).to_have_text('从会话列表选择一个会话')
    frame.get_by_role('button', name='会话列表', exact=True).click()
    retry = frame.locator('#side .load-retry')
    expect(retry).to_be_visible()
    catalog_available = True
    retry.click()
    frame.locator('#side .item').filter(has_text='earlier synthetic Claude prompt').click()
    expect(frame.locator('#a-session-title')).to_have_text('earlier synthetic Claude prompt')
    page.close()


def exercise(browser, base, project, width, theme, screenshots):
    page = browser.new_page(viewport={'width': width, 'height': 760}, color_scheme=theme,
                            service_workers='block')
    errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))
    page.add_init_script("""(() => {
      window.removedWorkerScopes = [];
      navigator.serviceWorker.getRegistrations = async () =>
        ['/', '/other-app/'].map(path => ({
          scope: new URL(path, location.origin).href,
          unregister: async () => window.removedWorkerScopes.push(path),
        }));
    })()""")
    prompt = f'Labdesk 实验 N16-E006（{width} {theme}）'
    project_url = base + '/?' + urlencode({'embedded_project': str(project), 'embedded_prompt': prompt})
    scoped_requests = set()

    def track_scope(request):
        url = urlsplit(request.url)
        if url.path in ('/api/sessions', '/api/term/list', '/api/events'):
            if parse_qs(url.query).get('project') == [str(project)]:
                scoped_requests.add(url.path)

    page.on('request', track_scope)
    frame = open_project_frame(page, base, project_url)
    expect(frame.locator('html')).to_have_class('project-view')
    expect(frame.locator('#directory-filter')).to_be_hidden()
    assert frame.locator('html').evaluate('() => window.removedWorkerScopes') == ['/']
    toggle = frame.get_by_role('button', name='会话列表', exact=True)
    if width <= 720:
        expect(frame.locator('#left')).to_be_hidden()
        toggle.click()
        expect(frame.locator('#project-list-close')).to_be_focused()
    else:
        expect(toggle).to_be_hidden()
    expect(frame.locator('#side .item[data-uid^="claude:"]').first).to_be_visible()
    expect(frame.locator('#side .item').filter(has_text='Not this project')).to_have_count(0)
    rows = frame.locator('html').evaluate('''async () => {
      const url = appUrl('api/sessions?' + PROJECT_VIEW.scope(new URLSearchParams()));
      const {data} = await SessionDockNetwork.readList(url);
      return data.sessions.map(({cwd, title}) => ({cwd, title}));
    }''')
    assert scoped_requests == {'/api/sessions', '/api/term/list', '/api/events'}, scoped_requests
    assert rows and all(row['cwd'] == str(project) or row['cwd'].startswith(f'{project}/') for row in rows), rows
    expect(frame.locator('#side .cwd-path').first).not_to_be_visible()
    expect(frame.locator('#project-view-tools #new-session')).to_be_visible()
    if screenshots:
        page.screenshot(path=str(screenshots / f'{width}-{theme}-list.png'))
    frame.locator('#project-view-tools #new-session').click()
    dialog = frame.get_by_role('dialog', name='新建会话')
    expect(dialog).to_be_visible()
    expect(dialog.locator('#new-cwd')).not_to_be_visible()
    expect(dialog.locator('#new-node')).to_be_visible()
    expect(dialog.locator('#new-model')).to_be_visible()
    expect(dialog.locator('#new-effort')).to_be_visible()
    expect(dialog.locator('.new-source label').filter(has=frame.locator('input[value="claude"]'))).to_be_visible()
    dialog.locator('label:has(input[value="claude"])').click()
    expect(dialog.locator('#new-model-label')).not_to_have_text('读取模型…')
    if screenshots:
        page.screenshot(path=str(screenshots / f'{width}-{theme}-new.png'))
    with page.expect_response(lambda res: res.url.endswith('/api/native-sdk/create')) as created:
        dialog.locator('#new-session-go').click()
    assert created.value.ok, created.value.text()
    assert created.value.request.post_data_json['cwd'] == str(project)
    expect(frame.locator('#sdk-input')).to_be_visible()
    # The embedding page's context is prefilled into the new session, never sent.
    expect(frame.locator('#sdk-input')).to_have_value(prompt + '\n\n')
    expect(frame.locator('#sdk-input')).to_be_focused()
    expect(frame.locator('.sdk-live')).not_to_contain_text(prompt)
    if screenshots:
        page.screenshot(path=str(screenshots / f'{width}-{theme}-prefill.png'))
    expect(frame.locator('#detail .meta-cwd').first).not_to_be_visible()
    frame.locator('#sdk-input').fill(f'Project reply fixture {width} {theme}')
    frame.locator('#sdk-send').click()
    expect(frame.locator('.sdk-live')).to_contain_text(f'Claude synthetic final Project reply fixture {width} {theme}')
    if screenshots:
        page.screenshot(path=str(screenshots / f'{width}-{theme}-reply.png'))
    expect(frame.locator('#side .item').filter(has_text='Not this project')).to_have_count(0)
    draft = frame.locator('#sdk-input')
    draft.fill('调整窗口时保留草稿')
    draft.evaluate('node => { window.originalDraft = node; }')
    header = frame.locator('#detail .dhead')
    uid = header.get_attribute('data-uid')
    if width > 720:
        expect(frame.locator('#left')).to_be_visible()
        page.locator('iframe').evaluate("node => { node.style.width = '660px'; }")
    expect(toggle).to_be_visible()
    expect(frame.locator('#left')).to_be_hidden()
    expect(draft).to_have_value('调整窗口时保留草稿')
    toggle.click()
    expect(toggle).to_have_attribute('aria-expanded', 'true')
    expect(frame.locator('#left')).to_be_visible()
    expect(frame.locator('#right')).to_have_attribute('inert', '')
    expect(frame.locator('#project-view-tools #new-session')).to_be_visible()
    close = frame.locator('#project-list-close')
    expect(close).to_be_focused()
    if screenshots:
        page.screenshot(path=str(screenshots / f'{width}-{theme}-drawer.png'))
    close.press('Escape')
    expect(toggle).to_be_focused()
    expect(frame.locator('#left')).to_be_hidden()
    expect(draft).to_have_value('调整窗口时保留草稿')
    toggle.click()
    if width > 720:
        page.locator('iframe').evaluate("node => { node.style.width = ''; }")
        expect(frame.locator('#left')).to_be_visible()
        expect(toggle).to_be_hidden()
    else:
        frame.locator('#project-list-scrim').click(position={'x': width - 8, 'y': 110})
        expect(frame.locator('#left')).to_be_hidden()
    expect(frame.locator('#right')).not_to_have_attribute('inert', '')
    expect(draft).to_have_value('调整窗口时保留草稿')
    assert draft.evaluate('node => node === window.originalDraft')
    expect(header).to_have_attribute('data-uid', uid)
    if width <= 720:
        toggle.click()
        frame.locator('#side .item').filter(has_text='earlier synthetic Claude prompt').click()
        expect(frame.locator('#left')).to_be_hidden()
        expect(frame.locator('#a-session-title')).to_have_text('earlier synthetic Claude prompt')
    page.goto(project_url)
    expect(page.locator('html')).not_to_have_class('project-view')
    expect(page.locator('#side .item').filter(has_text='Not this project')).to_have_count(1)
    assert not errors, errors
    page.close()

def exercise_scope_notifications(browser, base, project, outside):
    ordinary = browser.new_page()
    embedded = browser.new_page()
    scoped_reads = []
    embedded.on('request', lambda r: scoped_reads.append(r.url)
                if urlsplit(r.url).path == '/api/sessions' else None)
    embedded.add_init_script('''
      window.projectInitials = 0;
      const NativeEvents = window.EventSource;
      window.EventSource = class extends NativeEvents {
        constructor(url, options) {
          super(url, options);
          if (new URL(url, location.href).pathname === '/api/events') {
            this.addEventListener('change', event => {
              if (JSON.parse(event.data).initial) window.projectInitials++;
            });
          }
        }
      };
    ''')
    ordinary.goto(base)
    embedded_url = base + '/?' + urlencode({'embedded_project': str(project)})
    frame = open_project_frame(embedded, base, embedded_url)
    expect(frame.locator('#side .item').first).to_be_visible()
    ordinary.wait_for_function('uiEventsReady && !uiEventApplying')
    frame.locator('html').evaluate('''async () => {
      const deadline = performance.now() + 10000;
      while (window.projectInitials < 2 || !uiEventsReady || uiEventApplying) {
        if (performance.now() >= deadline) throw Error('Project notifications did not connect');
        await new Promise(resolve => setTimeout(resolve, 50));
      }
    }''')
    before = len(scoped_reads)
    row = outside.state()['row']
    outside.set(row={**row, 'title': 'Outside changed through notification'})
    expect(ordinary.locator('#side')).to_contain_text('Outside changed through notification', timeout=12000)
    assert len(scoped_reads) == before, scoped_reads[before:]
    expect(frame.locator('#side')).not_to_contain_text('Outside changed through notification')
    outside.set(row=row)
    print('PASS project SSE: outside title invalidates the ordinary catalog only', flush=True)
    ordinary.close()
    embedded.close()


def exercise_stream_recovery(browser, base, project, outside, screenshots):
    with StalledResponses() as faults:
        page = browser.new_page(viewport={'width': 1100, 'height': 760}, color_scheme='dark',
                                service_workers='block')
        connections = []
        block_catalog = False
        restore_stream = False

        def events(route):
            connections.append(monotonic())
            if len(connections) == 1:
                faults.redirect(route, 'events')
            elif restore_stream:
                route.continue_()
            else:
                route.fulfill(content_type='text/event-stream',
                              body='event: change\ndata: {"initial":true}\n\n'
                                   'event: heartbeat\ndata: {}\n\n')

        def catalog(route):
            if block_catalog:
                route.fulfill(status=503)
            else:
                route.continue_()

        page.route(lambda url: urlsplit(url).path == '/api/events', events)
        page.route(lambda url: urlsplit(url).path == '/api/sessions', catalog)
        project_url = base + '/?' + urlencode({'embedded_project': str(project)})
        frame = open_project_frame(page, base, project_url)
        frame.locator('#side .item').filter(has_text='earlier synthetic Claude prompt').click()
        expect(frame.locator('#a-session-title')).to_have_text('earlier synthetic Claude prompt')
        frame.locator('html').evaluate('''() => {
          window.syncNoticeSeen = false;
          new MutationObserver(records => {
            if (records.some(record => [...record.addedNodes].some(node => node.id === 'network-status')))
              window.syncNoticeSeen = true;
          }).observe(document.body, {childList:true, subtree:true});
        }''')

        row = outside.state()['row']
        outside.set(row={**row, 'cwd': str(project), 'title': 'Project catalog refreshed during stream outage'})
        faults.release()
        expect(frame.locator('#side')).to_contain_text('Project catalog refreshed during stream outage')
        expect(frame.locator('#network-status')).to_have_count(0)
        assert not frame.locator('html').evaluate('() => window.syncNoticeSeen')
        expect(frame.locator('.sdk-history')).to_contain_text('earlier synthetic Claude answer')
        if screenshots:
            page.screenshot(path=str(screenshots / '1100-dark-sync-fallback.png'))

        with page.expect_response(lambda response: urlsplit(response.url).path == '/api/events'
                                  and len(connections) >= 3, timeout=12000):
            block_catalog = True
            expect(frame.locator('#network-status')).to_contain_text('实时同步中断', timeout=12000)
        expect(frame.locator('.sdk-history')).to_contain_text('earlier synthetic Claude answer')
        assert connections[2] - connections[1] >= 2.8, connections
        if screenshots:
            page.screenshot(path=str(screenshots / '1100-dark-sync-stale.png'))
        block_catalog = False
        outside.set(row=row)
        expect(frame.locator('#side')).not_to_contain_text('Project catalog refreshed during stream outage', timeout=12000)
        expect(frame.locator('#network-status')).to_have_count(0, timeout=12000)
        restore_stream = True
        frame.locator('html').evaluate('''async () => {
          const deadline = performance.now() + 20000;
          while (uiEventsRecovering || !uiEventsReady || uiEventApplying) {
            if (performance.now() >= deadline) throw Error('Project notifications did not recover');
            await new Promise(resolve => setTimeout(resolve, 50));
          }
        }''')
        page.close()
    print('PASS project SSE: short disconnects back off, scoped reads keep UI fresh, failed reads warn until recovery', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=BINARY)
    parser.add_argument('--screenshots', type=Path)
    args = parser.parse_args()
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='sessiondock-project-view-') as tmp, ExitStack() as stack:
        root = Path(tmp)
        fixture = ClaudeFixture(root)
        other = FakeNode('b' * 32, 'Outside')
        stack.callback(other.stop)
        outside = dict(other.state()['row'], title='Not this project', cwd=str(fixture.cwd) + '-archive')
        other.set(row=outside)
        port = free_port()
        stack.enter_context(fixture.server(args.binary, node_env(root, port, '127.0.0.0/8')))
        hub_root = root / 'hub'
        hub_root.mkdir()
        native = SimpleNamespace(name='Project', token=TOKEN, port=port)
        hub = Hub(args.binary.with_name('sessiondock-hub'), hub_root, [native, other])
        hub.start()
        stack.callback(hub.stop)
        with sync_playwright() as p:
            browser = p.chromium.launch()
            exercise_scope_notifications(browser, f'http://127.0.0.1:{hub.port}', fixture.cwd, other)
            exercise_stream_recovery(browser, f'http://127.0.0.1:{hub.port}', fixture.cwd, other, args.screenshots)
            for theme in ('dark', 'light'):
                exercise_link_recovery(browser, f'http://127.0.0.1:{hub.port}', fixture.cwd, theme, args.screenshots)
            for width, theme in ((1100,'light'), (390,'dark'), (1100,'dark'), (390,'light')):
                exercise(browser, f'http://127.0.0.1:{hub.port}', fixture.cwd, width, theme, args.screenshots)
            exercise_windows_projects(browser, f'http://127.0.0.1:{hub.port}', other, args.screenshots)
            browser.close()
    print('PASS embedded project view browser')


if __name__ == '__main__':
    main()
