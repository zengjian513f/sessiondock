#!/usr/bin/env python3
"""Weak network UI: stalled headers/bodies, half-open SSE and lost SEND replies.

Every fault follows real clicks/typing against private fixtures. The 12/20/30 s
production deadlines are exercised without replacing fetch or shortening timers.
"""
import argparse
import asyncio
from pathlib import Path
import json
import tempfile
from types import SimpleNamespace
from urllib.parse import parse_qs, urlsplit
from playwright.sync_api import sync_playwright, expect
from composer_editor_browser import fixture
from codex_sdk_actions_browser import environment
from codex_sdk_browser import THREAD, build, server
from codex_sdk_queue_browser import QueueServer
from frontend_framework_browser import launch_chromium
from header_fold_browser import corpus, SID
from history_fixtures import BINARY, Corpus, claude_row, codex_message, encoded, isolated_server
from network_fault_fixtures import PausedTransport, StalledResponses
from private_hosts import private_hosts
from popups import on_popup
from runtime_layers_browser import rows, until
from send_browser import create_claude, wait_history
from session_start_fixtures import choose_mode
from sdk_ui_fixtures import start_sdk
from sdk_mode_fixtures import provider
from sdk_selection_fixtures import snapshots
from hub_fixtures import Hub, free_port
from node_auth_fixtures import TOKEN, node_env


def repeated_reconnect(browser, binary, screenshots=None):
    with tempfile.TemporaryDirectory(prefix='sessiondock-network-reconnect-') as tmp, StalledResponses() as faults:
        root = Path(tmp)
        data = build(root)
        with QueueServer(root / 'app.sock', data.paths['sdk'], THREAD) as fake, \
                server(data, binary, root / 'app.sock', environment(root, binary)) as base:
            for sdk, width, theme in ((True, 472, 'light'), (False, 1280, 'dark')):
                reload_sentinel = 'History available after page reload'
                retained = 'earlier synthetic answer' if sdk else reload_sentinel
                context = browser.new_context(viewport={'width': width, 'height': 850}, color_scheme=theme)
                page = context.new_page()
                page.goto(base, wait_until='domcontentloaded')
                page.locator(f'#side .item[data-uid="{data.uid("sdk")}"]').click()
                start_sdk(page)
                print(f'Opened synthetic SDK at {width}px', flush=True)
                expect(page.locator('.sdk-history')).to_contain_text(retained)
                if not sdk:
                    page.locator('#a-chat').click()
                else:
                    page.locator('#sdk-input').fill('keep this unsent draft through reconnect')
                page.wait_for_function('uiEventsReady')
                selector = '.sdk-history' if sdk else '#msgs'
                blocked, reads, connections, sdk_connections = [True], [], [], []

                def stall_read(route):
                    reads.append(route.request.url)
                    if blocked[0]:
                        faults.redirect(route, 'headers')
                    else:
                        route.continue_()

                def track_events(route):
                    connections.append(route.request.url)
                    route.continue_()

                def track_sdk_events(route):
                    sdk_connections.append(route.request.url)
                    route.continue_()

                page.route('**/api/messages/*?*', stall_read)
                page.route('**/api/events', track_events)
                page.route('**/api/codex-sdk/events?*', track_sdk_events)
                # The history timeout must replace the streams without a click.
                expect(page.locator('#network-status')).to_contain_text('会话同步暂时中断', timeout=35000)
                expect(page.locator(selector)).to_contain_text(retained)
                if screenshots:
                    page.screenshot(path=str(screenshots / f'{"sdk" if sdk else "chat"}-stalled.png'), full_page=True)
                expect(page.get_by_role('button', name='刷新页面', exact=True)).to_be_visible()
                page.wait_for_function('syncingViews.has(viewKey(S.sel, S.agent))')
                for _ in range(60):
                    if len(faults.entries) >= 2 and connections and (not sdk or sdk_connections):
                        break
                    page.wait_for_timeout(50)
                assert len(reads) >= 2, 'no automatic history read'
                assert len(connections) == 1, connections
                assert len(sdk_connections) == int(sdk), sdk_connections
                reads_before = len(reads)
                page.evaluate("() => { for (let i = 0; i < 6; i++) dispatchEvent(new Event('online')); }")
                expect(page.get_by_role('button', name='刷新页面', exact=True)).to_be_visible()
                if screenshots:
                    page.screenshot(path=str(screenshots / f'{"sdk" if sdk else "chat"}-reconnecting.png'), full_page=True)
                page.wait_for_timeout(300)
                assert len(reads) == reads_before, 'online notifications restarted the in-flight history read'
                assert len(connections) == 1, connections
                assert len(sdk_connections) == int(sdk), sdk_connections
                blocked[0] = False
                with data.paths['sdk'].open('ab') as stream:
                    stream.write(encoded(codex_message('assistant', f'Recovered {sdk} history sentinel')))
                faults.release()
                expect(page.locator('#network-status')).to_have_count(0, timeout=15000)
                expect(page.locator(selector)).to_contain_text(f'Recovered {sdk} history sentinel', timeout=15000)
                if sdk:
                    expect(page.locator('#sdk-input')).to_have_value('keep this unsent draft through reconnect')
                    assert not fake.methods('turn/start'), 'network recovery must never SEND'
                # A completed attempt does not suppress recovery when online again.
                context.set_offline(True)
                expect(page.locator('#network-status')).to_contain_text('网络已断开')
                before = len(connections)
                context.set_offline(False)
                expect(page.locator('#network-status')).to_have_count(0, timeout=15000)
                page.wait_for_function('uiEventsReady')
                assert len(connections) > before
                if screenshots:
                    page.screenshot(path=str(screenshots / f'{"sdk" if sdk else "chat"}-recovered.png'), full_page=True)
                page.unroute_all(behavior='ignoreErrors')
                if sdk:
                    page.wait_for_function('!composerUnloadProtected')
                    assert page.evaluate('!!CodexSdkCompose.states.get(SdkView.active)?.draft')
                    page.route('**/api/messages/*?*', lambda route: route.abort('failed'), times=1)
                    with data.paths['sdk'].open('ab') as stream:
                        stream.write(encoded(codex_message('assistant', reload_sentinel)))
                    expect(page.locator('#network-status > .network-status-text')).to_contain_text('会话同步暂时中断', timeout=25000)
                    if screenshots:
                        page.screenshot(path=str(screenshots / 'sdk-saved-draft-before-reload.png'), full_page=True)
                    prior_page = page.evaluate('AUDIT_PAGE_ID')
                    with page.expect_event('domcontentloaded'):
                        page.locator('#network-status').get_by_role('button', name='刷新页面').click()
                    page.wait_for_function('previous => AUDIT_PAGE_ID !== previous', arg=prior_page)
                    start_sdk(page)
                    expect(page.locator('#sdk-input')).to_have_value('keep this unsent draft through reconnect')
                    expect(page.locator('.sdk-history')).to_contain_text(reload_sentinel)
                    assert not fake.methods('turn/start'), 'page reload must never SEND'
                    if screenshots:
                        page.screenshot(path=str(screenshots / 'sdk-saved-draft-reloaded.png'), full_page=True)
                context.close()
                print(f'PASS automatic history recovery and single-flight online recovery ({"SDK/mobile" if sdk else "chat/desktop"})', flush=True)


def sdk_reconnect(browser, binary, screenshots=None, sources=('codex', 'claude', 'grok', 'agy', 'opencode', 'kiro', 'codebuddy')):
    for source in sources:
        with tempfile.TemporaryDirectory(prefix='sessiondock-reconnect-sdk-') as tmp:
            root = Path(tmp)
            with provider(source, root, binary) as (base, _, extra), snapshots() as events:
                hub_root = root / 'hub'; hub_root.mkdir()
                hub = Hub(binary.resolve().with_name('sessiondock-hub'), hub_root,
                          [SimpleNamespace(name='RecoveryNode', token=TOKEN,
                           port=int(extra['SESSIONDOCK_NODE_BIND'].rsplit(':', 1)[1]))])
                hub.start()
                try:
                    for label, url, width, theme in (('node', base, 472, 'light'),
                            ('hub', f'http://127.0.0.1:{hub.port}', 1280, 'dark')):
                        with StalledResponses() as faults:
                            context = browser.new_context(viewport={'width': width, 'height': 850}, color_scheme=theme)
                            page = context.new_page()
                            errors, writes, subscriptions = [], [], []
                            page.on('pageerror', lambda error: errors.append(str(error)))
                            api = 'codex-sdk' if source == 'codex' else 'native-sdk'
                            def opened(route):
                                writes.append(route.request.url)
                                route.fulfill(json={'ok': True, 'raw': {}})
                            def subscribe(route):
                                subscriptions.append(route.request.url)
                                route.continue_(url=events.url)
                            context.route(f'**/api/{api}/open', opened)
                            context.route(f'**/api/{api}/events?*', subscribe)
                            for endpoint in ('models', 'limits', 'usage', 'agents'):
                                context.route(f'**/api/{api}/{endpoint}*', lambda r: r.fulfill(json={'ok': True, 'raw': {}}))
                            raw = {'items': [{'id': 'live-answer', 'role': 'assistant', 'text': 'Live output before interruption'}],
                                   'requests': [], 'running': True, 'input_queue': [],
                                   'capabilities': {'interrupt': True}}
                            if source == 'codex':
                                raw = {'items': [{'id': 'live-answer', 'type': 'agentMessage', 'text': 'Live output before interruption'}],
                                       'turn': {'id': 'recovery-turn', 'status': 'inProgress'}, 'requests': [],
                                       'summary': {'settings': {}, 'queue': [], 'status': {'type': 'active'}}}
                            events.packet = {'type': 'snapshot', 'seq': 0, 'raw': raw}
                            page.goto(url, wait_until='domcontentloaded')
                            page.wait_for_function('T.listLoaded')
                            row = page.locator(f'#side .item[data-uid^="{source}:"]').first
                            if not row.is_visible(): page.locator(f'#chips button[data-source="{source}"]').click()
                            row.click()
                            page.locator('#a-sdk').click()
                            start_sdk(page)
                            expect(page.locator('.sdk-live')).to_contain_text('Live output before interruption')
                            page.locator('#sdk-input').fill('unsent reconnect draft')
                            # This established stream stays open but stops publishing. Only a
                            # new subscription can obtain the later server snapshot.
                            raw['items'][0]['text'] = 'Live output recovered after page reload'
                            reads, blocked = [], [True]
                            def history_read(route):
                                reads.append(route.request.url)
                                if len(reads) == 1: route.abort('failed')
                                elif blocked[0]: faults.redirect(route, 'headers')
                                else: route.continue_()
                            page.route('**/api/messages/*?*', history_read)
                            expect(page.locator('#network-status')).to_contain_text('会话同步暂时中断', timeout=20000)
                            for _ in range(200):
                                if faults.entries: break
                                page.wait_for_timeout(50)
                            assert faults.entries, 'the follow-up history request never reached the stalled transport'
                            page.wait_for_function('syncingViews.has(viewKey(S.sel, S.agent))')
                            page.wait_for_function('!composerUnloadProtected')
                            prior_page = page.evaluate('AUDIT_PAGE_ID')
                            before_reads, before_events = len(reads), len(subscriptions)
                            blocked[0] = False
                            if screenshots:
                                page.screenshot(path=str(screenshots / f'{source}-{label}-before-reload.png'), full_page=True)
                            with page.expect_event('domcontentloaded'):
                                page.get_by_role('button', name='刷新页面', exact=True).click()
                            page.wait_for_function('previous => AUDIT_PAGE_ID !== previous', arg=prior_page)
                            start_sdk(page)
                            expect(page.locator('.sdk-live')).to_contain_text(raw['items'][0]['text'])
                            expect(page.locator('#network-status')).to_have_count(0)
                            assert len(reads) > before_reads, 'no fresh history read'
                            assert len(subscriptions) == before_events + 1, subscriptions
                            if page.evaluate('!!CodexSdkCompose.states.get(SdkView.active)?.draft'):
                                expect(page.locator('#sdk-input')).to_have_value('unsent reconnect draft')
                            assert not errors, errors
                            if screenshots:
                                page.screenshot(path=str(screenshots / f'{source}-{label}-reloaded.png'), full_page=True)
                            if source == 'codex':
                                before_opens = len(writes)
                                page.locator('#sdk-input').fill('draft after page reload')
                                raw['items'][0]['text'] = 'Live output recovered after heartbeats stopped'
                                expect(page.locator('.sdk-live')).to_contain_text(raw['items'][0]['text'], timeout=36000)
                                assert len(subscriptions) == before_events + 2, subscriptions
                                assert len(writes) == before_opens, 'heartbeat recovery reopened the native session'
                                expect(page.locator('#sdk-input')).to_have_value('draft after page reload')
                                assert not errors, errors
                                if screenshots:
                                    page.screenshot(path=str(screenshots / f'{source}-{label}-heartbeat-recovered.png'), full_page=True)
                                print(f'PASS {source}/{label}: silent SDK stream recovers at the heartbeat deadline without an open request', flush=True)
                            page.unroute_all(behavior='ignoreErrors'); context.close()
                            print(f'PASS {source}/{label}: refresh button navigates and loads current history and SDK stream', flush=True)
                finally: hub.stop()


def history(browser, binary):
    with tempfile.TemporaryDirectory(prefix='sessiondock-network-history-') as tmp, StalledResponses() as faults:
        data = corpus(Path(tmp))
        audit = Path(tmp)/'audit'
        with isolated_server(data, binary, audit_dir=audit) as (base, _):
            context = browser.new_context(viewport={'width':390, 'height':850})
            page = context.new_page()
            page.goto(base, wait_until='networkidle')
            reads = []
            def stalled_read(route):
                reads.append(route.request.headers['x-sessiondock-trace'])
                if len(reads) == 1: faults.redirect(route, 'headers')
                else: route.continue_()
            page.route('**/api/messages/*?*', stalled_read)
            page.locator(f'#side .item[data-uid="{data.uid(SID)}"]').click()
            expect(page.locator('#detail')).to_contain_text('读取超时', timeout=15000)
            expect(page.get_by_role('button', name='重试读取', exact=True)).to_be_visible()
            expect(page.locator('#msgs')).to_contain_text('Fold sweep question', timeout=10000)
            assert len(reads) >= 2
            expect_transport_audit(page, audit, reads[0], 'history', 'headers')
            faults.release(); page.unroute('**/api/messages/*?*')
            context.set_offline(True)
            expect(page.locator('#network-status')).to_contain_text('网络已断开')
            expect(page.locator('#msgs')).to_contain_text('Fold sweep question')
            context.set_offline(False)
            expect(page.locator('#network-status')).to_have_count(0, timeout=15000)
            print('PASS first-read timeout/retry and mobile offline notice with history retained', flush=True)
            context.close()

            context = browser.new_context(viewport={'width':1280, 'height':900})
            page = context.new_page()
            connections = []
            def stall_events(route):
                connections.append(route.request.url)
                if len(connections) == 1: faults.redirect(route, 'events')
                else: route.continue_()
            page.route('**/api/events', stall_events)
            page.goto(base, wait_until='networkidle')
            page.wait_for_function('uiEventsReady && !uiEventApplying')
            def catalog(url):
                return urlsplit(url).path == '/api/sessions'
            page.route(catalog, lambda route: route.fulfill(status=503))
            sid = 'network-recovery-new-row'
            data.put(sid, 'claude', [claude_row(sid, 'user', 'net-u', None, 'New row after stalled events')], [])
            expect(page.locator('#network-status')).to_contain_text('实时同步中断', timeout=35000)
            page.unroute(catalog)
            expect(page.locator(f'#side .item[data-uid="{data.uid(sid)}"]')).to_be_visible(timeout=12000)
            expect(page.locator('#network-status')).to_have_count(0)
            assert len(connections) == 2, connections
            print('PASS half-open SSE detected, visible reconnect, new list baseline without reload', flush=True)
            context.close()


class HeldAccountRead(QueueServer):
    held = None
    hold = True

    async def _handle(self, writer, message):
        if self.hold and message.get('method') == 'account/rateLimits/read':
            self.held = writer, message
        else:
            await super()._handle(writer, message)

    async def release(self):
        self.hold = False
        await super()._handle(*self.held)


def backend_diagnostics(browser, binary):
    with tempfile.TemporaryDirectory(prefix='sd-wait-logs-') as tmp:
        root = Path(tmp)
        data = build(root)
        port = free_port()
        config = {**environment(root, binary), **node_env(root, port, '127.0.0.0/8')}
        with HeldAccountRead(root/'app.sock', data.paths['sdk'], THREAD) as fake, \
                server(data, binary, root/'app.sock', config), \
                PausedTransport(f'http://127.0.0.1:{port}', pause_path=b'/api/codex-sdk/events') as relay:
            hub_root = root/'hub'
            hub_root.mkdir()
            relay_port = urlsplit(relay.url).port
            hub = Hub(binary.resolve().with_name('sessiondock-hub'), hub_root,
                      [SimpleNamespace(name='DiagnosticNode', token=TOKEN, port=relay_port)])
            hub_log = hub_root/'runtime-logs'
            hub.env['SESSIONDOCK_RUNTIME_LOG_DIR'] = str(hub_log)
            node_log = root/'state/runtime-logs'
            hub.start()
            page = browser.new_page()
            requests, limits = {}, []
            def request_sent(request):
                path = urlsplit(request.url).path
                if path in ('/api/codex-sdk/events', '/api/codex-sdk/limits'):
                    requests[path.rsplit('/', 1)[1]] = request
            def response_received(response):
                if '/api/codex-sdk/limits?' in response.url:
                    limits.append(response.status)
            page.on('request', request_sent)
            page.on('response', response_received)

            def recorded(directory, trace, event, **fields):
                return any(row.get('trace') == trace and row.get('event') == event
                           and all(row.get(k) == v for k, v in fields.items()) for row in rows(directory))

            try:
                page.goto(f'http://127.0.0.1:{hub.port}', wait_until='domcontentloaded')
                page.locator('#side .item').filter(has_text='earlier synthetic question').first.click()
                start_sdk(page)
                assert fake.held and not limits, limits
                trace = requests['limits'].headers['x-sessiondock-trace']
                until(page, lambda: recorded(node_log, trace, 'backend.waiting', component='node',
                                             phase='codex_query_response', rpc='account/rateLimits/read'))
                until(page, lambda: recorded(hub_log, trace, 'backend.waiting', component='hub',
                                             phase='upstream_headers'))
                assert not limits, 'the waiting receipts must predate the HTTP answer'
                asyncio.run_coroutine_threadsafe(fake.release(), fake.loop).result(5)
                until(page, lambda: limits)
                assert limits[0] == 200, limits
                until(page, lambda: recorded(node_log, trace, 'backend.progress', next_phase='codex_quota_persist'))
                until(page, lambda: recorded(hub_log, trace, 'backend.progress', next_phase='upstream_response_body'))

                stream = parse_qs(urlsplit(requests['events'].url).query)['_trace_id'][0]
                page_id = page.evaluate('AUDIT_PAGE_ID')
                for directory, component in ((node_log, 'node'), (hub_log, 'hub')):
                    until(page, lambda: recorded(directory, stream, 'backend.stream_open', component=component, page=page_id))
                    until(page, lambda: recorded(directory, stream, 'backend.stream_first_bytes', component=component))
                relay.paused = True
                until(page, lambda: recorded(hub_log, stream, 'backend.waiting', kind='stream', phase='stream_source'), seconds=28)
                assert page.evaluate('CodexSdkView.connected'), 'expected receipt before the browser watchdog'
                relay.paused = False
                until(page, lambda: recorded(hub_log, stream, 'backend.progress', kind='stream', next_phase='downstream_poll'))
                page.locator('#a-chat').click()
                until(page, lambda: recorded(hub_log, stream, 'backend.stream_end'))
                print('PASS matching Hub/node waits before HTTP completes; SSE idle, resumed and end share the browser trace', flush=True)
            finally:
                relay.paused = False
                page.close()
                hub.stop()


def expect_transport_audit(page, audit, trace, route, phase):
    assert trace
    for _ in range(220):
        for path in audit.glob('browser-*.jsonl'):
            for line in path.read_text().splitlines():
                try:
                    event = json.loads(line)
                except json.JSONDecodeError:
                    continue
                if event.get('event') != 'browser.http.transport.failed' or event.get('trace_id') != trace:
                    continue
                data = event['data']
                assert data['route'] == route and data['phase'] == phase, data
                assert data['error_name'] == 'TimeoutError' and data['duration_ms'] >= 11000, data
                assert data['deadline_lateness_ms'] >= 0, data
                assert 'url' not in data, data
                return data
        page.wait_for_timeout(100)
    raise AssertionError(f'No correlated client transport failure for {route} {trace}')


def composer(browser, binary):
    with tempfile.TemporaryDirectory(prefix='sessiondock-network-composer-') as tmp, private_hosts(Path(tmp)), StalledResponses() as faults:
        root = Path(tmp)
        launcher = fixture(root, binary)
        audit = root/'audit'
        with isolated_server(Corpus(root), binary, host_dir=root/'host', lifecycle_dir=root/'ledger',
                launcher_config=launcher, state_dir=root/'state', audit_dir=audit, file_roots=(root/'work',),
                file_write_roots=(root/'work',)) as (base, _):
            context = browser.new_context(viewport={'width':1280, 'height':900})
            page = context.new_page()
            errors, sends = [], []
            page.on('pageerror', lambda error: errors.append(str(error)))
            page.on('request', lambda request: sends.append(request.post_data_json)
                if request.url.endswith('/api/session/conversation/send') else None)
            on_popup(page, lambda dialog: dialog.accept())
            page.goto(base, wait_until='networkidle')
            choose_mode(page, 'claude', 'cli')
            page.locator('#settings-dialog .modal-close').click()
            create_claude(page, base, root/'work', open_terminal=False)
            page.wait_for_function('composerUid && !composerDraft().loading && composerDraft().inputStatus?.state === "ready"')
            reads = []

            def read_draft(route):
                reads.append(route.request.headers['x-sessiondock-trace'])
                if len(reads) == 1:
                    faults.redirect(route, 'headers')
                else:
                    route.continue_()

            def draft_read_url(url):
                return '/api/session/conversation?uid=' in url

            page.route(draft_read_url, read_draft)
            with page.expect_request(lambda request: draft_read_url(request.url), timeout=15000) as read:
                page.reload(wait_until='domcontentloaded')
            expect_transport_audit(page, audit, read.value.headers['x-sessiondock-trace'], 'draft_read', 'headers')
            faults.release()
            page.unroute(draft_read_url)
            page.wait_for_function('composerUid && !composerDraft().loading && composerDraft().inputStatus?.state === "ready"')
            blocked = {'mode':'body'}
            saves = []
            save_traces = []
            def save(route):
                saves.append(route.request.post_data_json)
                save_traces.append(route.request.headers['x-sessiondock-trace'])
                if blocked['mode'] == 'body': faults.redirect(route, 'body')
                elif blocked['mode'] == 'fail': route.fulfill(status=503, json={'error':'synthetic save outage'})
                else: route.continue_()
            page.route('**/api/session/conversation', save)
            page.locator('#cinput').fill('draft body must time out')
            expect(page.locator('.draft-save-error')).to_contain_text('超时', timeout=15000)
            data = expect_transport_audit(page, audit, save_traces[0], 'draft_save', 'body')
            assert data['timing_status'] == 'matched' and data['resource']['response_start_ms'] is not None, data
            blocked['mode'] = ''; faults.release()
            page.wait_for_function('!composerSaving.has(composerDraft()) && !composerDraft().storageError && composerDraft().savedVersion === composerDraft().editVersion', timeout=20000)
            expect(page.locator('#cinput')).to_have_value('draft body must time out')
            assert len(saves) >= 2
            print('PASS response body timeout, automatic draft recovery and unchanged text', flush=True)

            blocked['mode'] = 'fail'
            page.locator('#csend').click()
            page.wait_for_function('!composerSending && !!composerDraft().storageError')
            count = len(saves); blocked['mode'] = ''
            page.wait_for_function('!composerSaving.has(composerDraft()) && !composerDraft().storageError', timeout=10000)
            assert len(saves) > count and len(sends) == 0
            page.unroute('**/api/session/conversation')
            print('PASS failed submission preparation resumes draft saves, never auto-SEND', flush=True)

            page.route('**/api/session/conversation/send', lambda route: faults.redirect(route, 'body'))
            page.locator('#csend').click()
            expect(page.locator('#cinput')).to_have_value('', timeout=26000)
            page.wait_for_function('!composerSending')
            assert len(sends) == 1
            wait_history(page, 'draft body must time out')
            faults.release(); page.unroute('**/api/session/conversation/send')
            assert not errors, errors
            print('PASS stalled SEND receipt is queried automatically, exactly one write', flush=True)
            context.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=BINARY)
    parser.add_argument('--screenshots', type=Path)
    args = parser.parse_args()
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    with sync_playwright() as pw:
        browser = launch_chromium(pw)
        try:
            repeated_reconnect(browser, args.binary, args.screenshots)
            sdk_reconnect(browser, args.binary, args.screenshots)
            history(browser, args.binary)
            backend_diagnostics(browser, args.binary)
            composer(browser, args.binary)
        finally:
            browser.close()


if __name__ == '__main__':
    main()
