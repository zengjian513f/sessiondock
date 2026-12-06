#!/usr/bin/env python3
"""Typing over long histories keeps style work and report draft writes bounded.

Private fake SDKs and a synthetic HTTP history projection; real Chromium input,
node/Hub navigation and draft persistence. CDP counts affected elements rather
than gating on machine-dependent timing. No native CLI or production data.
"""
import argparse
import json
from pathlib import Path
import tempfile
import time
from types import SimpleNamespace
from urllib.parse import parse_qs, urlencode, urljoin, urlsplit

from playwright.sync_api import expect, sync_playwright
from frontend_framework_browser import launch_chromium
from history_fixtures import BINARY
from hub_fixtures import Hub
from node_auth_fixtures import TOKEN
from sdk_start_stop_fixtures import provider


def exercise_agy_research_links(page, screenshots, label):
    history = page.locator('.sdk-history')
    process = history.locator('.msg[data-role="user"]:has-text("History 3996:") + .turn-process')
    thinking = history.locator('.msg[data-role="thinking"]', has_text='History 3997:')
    toggle = process.locator('.turn-toolbar .fold-toggle')
    folded = toggle.get_attribute('aria-expanded') == 'false'
    if folded:
        toggle.click()
    disclosure = thinking.locator('.thinking-disclosure')
    closed = disclosure.get_attribute('aria-expanded') == 'false'
    if closed:
        disclosure.click()
    for message, text, step in [
        (thinking, 'N16-E006 / S001', 'S001'),
        (history.locator('.msg[data-role="assistant"]').filter(has_text='History 3998:'), 'N16-E006', None),
    ]:
        link = message.get_by_role('link', name=text, exact=True)
        with page.expect_popup() as opened:
            link.click()
        popup = opened.value
        expect(popup.get_by_role('heading', name='Labdesk 详情')).to_be_visible()
        params = {'eid': ['N16-E006'], 'project': ['n16']}
        if step:
            params['step'] = [step]
        assert parse_qs(urlsplit(popup.url).query) == params, popup.url
        popup.close()
        if screenshots:
            page.screenshot(path=str(screenshots / f'{label}-research-{step or "experiment"}.png'))
    if closed:
        disclosure.click()
    if folded:
        toggle.click()


def exercise_report(page, screenshots, label):
    report = page.locator('.dhead [data-report-bug]:visible')
    if not report.is_visible():
        page.locator('#a-more').click()
    report.click()
    dialog = page.locator('#bug-report-dialog')
    editor = page.locator('#bug-report-description')
    expect(editor).to_be_enabled()
    editor.click()
    expect(editor).to_be_focused()
    # A filtered backdrop held keyboard paints across frames over this history.
    assert dialog.evaluate("el => getComputedStyle(el, '::backdrop').backdropFilter") == 'none'
    initial_height = editor.bounding_box()['height']
    writes = []

    def observe(request):
        if request.method == 'POST' and urlsplit(request.url).path.endswith('/api/session/conversation'):
            data = request.post_data_json
            if data['uid'].startswith('report:'):
                writes.append(data['value']['text'])

    page.on('request', observe)
    try:
        description = '输入时保持流畅，停下来保存完整草稿。'
        for character in description:
            page.keyboard.insert_text(character)
            page.wait_for_timeout(120)
        editor.press('Shift+Enter')
        detail = 'N16-E006: multiline report'
        editor.press_sequentially(detail, delay=30)
        text = description + '\n' + detail
        expect(editor).to_have_value(text)
        expect(editor).to_be_focused()
        assert editor.bounding_box()['height'] > initial_height
        if screenshots:
            page.screenshot(path=str(screenshots / f'{label}-report.png'))
            dialog.screenshot(path=str(screenshots / f'{label}-report-dialog.png'))
        uid = page.evaluate('BUG_REPORT_DRAFT_UID')
        dialog.locator('.modal-close').click()
        assert all(page.evaluate('async () => await composerDraftWrites'))
        assert writes == [text], f'{label}: {len(writes)} report saves for one typing burst: {writes}'
        saved = page.request.get(urljoin(page.url, 'api/session/conversation?' + urlencode({'uid': uid})))
        assert saved.ok and saved.json()['draft']['value']['text'] == text, saved.text()
        print(f'PASS {label}: report typed with {len(writes)} draft save', flush=True)
    finally:
        page.remove_listener('request', observe)


def exercise(browser, base, source, width, theme, screenshots, label, report_only=False):
    context = browser.new_context(viewport={'width': width, 'height': 900},
                                  color_scheme=theme, service_workers='block')
    page = context.new_page()
    page.set_default_timeout(30000)
    errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))
    # Keep native metadata/cursors and only substitute the read-only projection.
    # Thousands of user/assistant bubbles and folded processes match an already
    # loaded long history, independently of each provider's on-disk format.
    messages = [{'role': ('user', 'thinking', 'assistant')[i % 3],
                 'text': f'History {i}: ' + 'Long conversation paragraph. ' * 15,
                 'ts': '2026-09-11T10:00:00.000Z'} for i in range(4000)]
    if source == 'agy':
        messages[-3]['text'] += '\n\n检查 `N16-E006 / S001` 的步骤。'
        messages[-2]['text'] += '\n\n可查看实验 N16-E006。'
        context.route('**/research-ledger/api/overview', lambda route: route.fulfill(
            json={'research_projects': ['n16'], 'projects_meta': {'n16': {'short': 'n16'}}}))
        context.route('**/research-ledger/experiments?*', lambda route: route.fulfill(
            content_type='text/html; charset=utf-8', body='<h1>Labdesk 详情</h1>'))

    def history(route):
        response = route.fetch()
        data = response.json()
        if data.get('reset'):
            data.update(messages=messages, partial=None, message_total=len(messages))
        route.fulfill(response=response, json=data)

    page.route('**/api/messages/**', history)
    try:
        page.goto(base, wait_until='networkidle')
        page.wait_for_function('T.listLoaded')
        row = page.locator(f'#side .item[data-uid^="{source}:"]').first
        if not row.is_visible():
            page.locator(f'#chips button[data-source="{source}"]').click()
        row.click()
        expect(page.locator('.sdk-history')).to_contain_text('History 3999:')
        editor = page.locator('#sdk-input')
        expect(editor).to_be_enabled()
        editor.fill('')
        editor.click()
        # Wait for startup/layout and the real draft store, before measuring keys.
        page.wait_for_function('''() => {
          const draft = composerDrafts.get(composerDraftOwner(S.sel));
          return draft && !draft.loading && draft.editVersion === draft.savedVersion;
        }''')
        # Some bridges finish their initial history reconciliation after the
        # first paint. Measure editing after that work, not startup rendering.
        page.evaluate('''() => new Promise(resolve => {
          let timer;
          const history = document.querySelector('.sdk-history');
          const observer = new MutationObserver(quiet);
          function quiet() {
            clearTimeout(timer);
            timer = setTimeout(() => { observer.disconnect(); resolve(); }, 800);
          }
          observer.observe(history, {childList:true, subtree:true});
          quiet();
        })''')
        if source == 'agy':
            exercise_agy_research_links(page, screenshots, label)
            exercise_report(page, screenshots, label)
            assert not errors, errors
        if report_only:
            return
        cdp = context.new_cdp_session(page)
        events, completed = [], []
        cdp.on('Tracing.dataCollected', lambda data: events.extend(data['value']))
        cdp.on('Tracing.tracingComplete', lambda data: completed.append(True))
        cdp.send('Tracing.start', {'categories': 'devtools.timeline', 'transferMode': 'ReportEvents'})
        started = time.monotonic()
        editor.press_sequentially('typing stays responsive', delay=5)
        elapsed = round((time.monotonic() - started) * 1000)
        # A genuine composer DOM change must also stay local. This independently
        # catches the broad CSS invalidation even when SEND avoids no-op writes.
        page.locator('#sdk-add').click()
        page.locator('#sdk-attach-menu [data-attach="quote"]').click()
        page.get_by_role('textbox', name='引用文字').fill('quoted context')
        page.locator('#sdk-compose-items .draft-quote .draft-remove').click()
        editor.click()
        cdp.send('Tracing.end')
        deadline = time.monotonic() + 10
        while not completed and time.monotonic() < deadline:
            page.wait_for_timeout(20)
        assert completed, 'Chromium trace did not complete'
        counts = [event['args'].get('elementCount', 0) for event in events
                  if event['name'] == 'UpdateLayoutTree']
        assert counts, 'Missing Chromium style-recalculation evidence'
        if max(counts) >= 500:
            trace = (screenshots or Path(tempfile.gettempdir())) / f'{label}-trace.json'
            trace.write_text(json.dumps(events))
            print(f'Unexpected history style work: {trace}', flush=True)
        # Before the fix, each key restyled >5,000 elements, including hidden
        # ordinary-history buttons. Input should touch only local controls.
        assert max(counts) < 500, (label, max(counts), sum(counts))
        expect(editor).to_have_value('typing stays responsive')
        expect(editor).to_be_focused()
        page.wait_for_function('''() => {
          const draft = composerDrafts.get(composerDraftOwner(S.sel));
          return draft.text === 'typing stays responsive' && draft.editVersion === draft.savedVersion;
        }''')
        # Editing must not discard the loaded history or make its controls inert.
        assert page.locator('.sdk-history .msg').count() > 3000
        box = page.locator('.sdk-msgs')
        box.hover()
        page.mouse.wheel(0, -650)
        process = page.locator('.sdk-history .turn-process').last
        process.locator('.turn-toolbar .fold-toggle').click()
        expect(process.locator('.turn-process-body')).to_be_visible()
        process.locator('.turn-toolbar .fold-toggle').click()
        expect(process.locator('.turn-process-body')).to_be_hidden()
        editor.click()
        if screenshots:
            page.screenshot(path=str(screenshots / f'{label}.png'))
        assert not errors, errors
        print(f'PASS {label}: 4000 messages, typing_ms={elapsed}, '
              f'max_restyled={max(counts)}, total_restyled={sum(counts)}, saved draft and history controls', flush=True)
    finally:
        context.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=BINARY)
    parser.add_argument('--hub-binary', type=Path)
    parser.add_argument('--sources', default='codex,claude,grok,agy,opencode,kiro,codebuddy')
    parser.add_argument('--screenshots', type=Path)
    parser.add_argument('--report-only', action='store_true', help='Only type in the report dialog over long Agy history')
    args = parser.parse_args()
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    hub_binary = args.hub_binary or args.binary.with_name('sessiondock-hub')
    with tempfile.TemporaryDirectory(prefix='sd-message-input-') as temporary, sync_playwright() as pw:
        root = Path(temporary)
        browser = launch_chromium(pw)
        try:
            for source in (['agy'] if args.report_only else args.sources.split(',')):
                work = root / source
                work.mkdir()
                research_env = {'SESSIONDOCK_LABDESK_URL': '/research-ledger/'} if source == 'agy' else {}
                with provider(source, work, args.binary, report=source == 'agy',
                              extra_env=research_env) as (base, peer, extra):
                    hub_root = work / 'hub'
                    hub_root.mkdir()
                    port = int(extra['SESSIONDOCK_NODE_BIND'].rsplit(':', 1)[1])
                    hub = Hub(hub_binary.resolve(), hub_root,
                              [SimpleNamespace(name='InputNode', token=TOKEN, port=port)])
                    hub.env.update(research_env)
                    hub.start()
                    try:
                        for mode, url, width, theme in [('node', base, 1600, 'light'),
                                ('hub', f'http://127.0.0.1:{hub.port}', 390, 'dark')]:
                            print(f'RUN {source}-{mode}-{width}-{theme}', flush=True)
                            exercise(browser, url, source, width, theme, args.screenshots,
                                     f'{source}-{mode}-{width}-{theme}', args.report_only)
                    finally:
                        hub.stop()
        finally:
            browser.close()


if __name__ == '__main__':
    main()
