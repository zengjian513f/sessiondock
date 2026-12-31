#!/usr/bin/env python3
"""SDK FIFO queue, explicit steer/cancel/retry and reload through Chromium.

Private fake app-server only. All turns are held until the test completes them.
"""
from __future__ import annotations
import argparse
import asyncio
from http.client import HTTPConnection
from http.server import ThreadingHTTPServer
import threading
from urllib.parse import urlsplit
import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
from playwright.sync_api import expect, sync_playwright
from codex_sdk_browser import THREAD, build, server
from codex_sdk_controls_browser import ControlsServer
from codex_sdk_actions_browser import environment
from history_fixtures import BINARY
from codex_ledger_fixtures import queue_rows, legacy_queue
from hub_fixtures import Hub, free_port
from hub_fake_node import NodeHandler
from session_cli_browser import cli
from node_auth_fixtures import TOKEN, node_env
from sdk_ui_fixtures import start_sdk


QUEUE_ERROR = 'Synthetic queued rejection for <workspace> & notes'


class QueueServer(ControlsServer):
    async def _handle(self, writer, message):
        method, params = message.get('method'), message.get('params') or {}
        if method == 'turn/start':
            assert not self.turn, 'a queued input started before the preceding turn finished'
            text = params['input'][0]['text']
            if text.startswith('reject once') and not getattr(self, 'rejected', False):
                self.rejected = True
                await self.send(writer, {'id': message['id'], 'error': {'code': -32000, 'message': QUEUE_ERROR}})
                return
            self.turn = f"queue-turn-{len(self.methods('turn/start'))}"
            self.current_text = text
            await self.notify('thread/status/changed', {'status': {'type': 'active', 'activeFlags': []}})
            await self.notify('turn/started', {'turn': {'id': self.turn, 'status': 'inProgress', 'items': []}})
            await self._user_item(self.turn, text)
            await self.send(writer, {'id': message['id'], 'result': {'turn': {'id': self.turn}}})
        elif method == 'thread/resume':
            await self.send(writer, {'id': message['id'], 'result': {'thread': {'id': THREAD,
                'path': str(self.rollout), 'status': {'type': 'active' if self.turn else 'idle'}, 'turns': []},
                'model': self.settings['model'], 'reasoningEffort': self.settings['effort']}})
        elif method == 'thread/turns/list':
            assert params['limit'] == 1 and params['sortDirection'] == 'desc', params
            data = ([{
                'id': self.turn, 'status': 'inProgress', 'items': [],
            }] if self.turn else [])
            if getattr(self, 'complete_during_hydration', False):
                self.complete_during_hydration = False
                turn, self.turn = self.turn, None
                await self.notify('turn/completed', {'turn': {'id': turn, 'status': 'completed', 'items': []}})
                await self.notify('thread/status/changed', {'status': {'type': 'idle'}})
            await self.send(writer, {'id': message['id'], 'result': {'data': data, 'nextCursor': None}})
        else:
            await super()._handle(writer, message)

    def complete(self):
        async def finish():
            turn, self.turn = self.turn, None
            await self.notify('thread/status/changed', {'status': {'type': 'idle'}})
            await self.notify('turn/completed', {'turn': {'id': turn, 'status': 'completed', 'items': []}})
        asyncio.run_coroutine_threadsafe(finish(), self.loop).result(timeout=5)

    def stream_usage(self, total):
        asyncio.run_coroutine_threadsafe(self.notify('thread/tokenUsage/updated', {
            'tokenUsage': {'last': {'totalTokens': total}, 'modelContextWindow': 100000},
        }), self.loop).result(timeout=5)


def open_page(browser, base, width, theme):
    context = browser.new_context(viewport={'width': width, 'height': 844}, color_scheme=theme, service_workers='block')
    context.route('**/*', lambda route: route.continue_() if route.request.url.startswith(base + '/') else route.abort())
    page = context.new_page()
    page.goto(base, wait_until='networkidle')
    page.locator('#side .item').filter(has_text='earlier synthetic question').first.click()
    start_sdk(page)
    expect(page.locator('#sdk-input')).to_be_enabled()
    page.locator('#sdk-input').click()
    page.wait_for_function('CodexSdkView.connected')
    return context, page


def wait_during_growth(binary, base, submitted, home):
    # The browser has just sent this exact input through the real node.
    # Inject alternating 503s on its read routes and forward successful polls.
    target = urlsplit(base)
    assert target.hostname == '127.0.0.1'
    resolve, receipt = '/api/sessions/resolve', '/api/session/submission'
    changed = {'code': 'session_error', 'error': '会话在读取期间变化，请重试'}
    faults = {resolve: [changed], receipt: [changed]}
    calls = []
    class Handler(NodeHandler):
        def forward(self):
            path = urlsplit(self.path).path
            calls.append(path)
            if path not in ('/api/meta', resolve, receipt):
                return self._json({'error': 'unexpected request'}, 400)
            body = self.rfile.read(int(self.headers.get('Content-Length', 0)))
            if faults.get(path):
                return self._json(faults[path].pop(0), 503)
            conn = HTTPConnection(target.hostname, target.port, timeout=5)
            try:
                conn.request(self.command, self.path, body, {'Content-Type':'application/json'})
                response = conn.getresponse()
                self._json(json.loads(response.read()), response.status)
            finally:
                conn.close()
        do_GET = do_POST = forward
    with ThreadingHTTPServer(('127.0.0.1', 0), Handler) as server:
        worker = threading.Thread(target=server.serve_forever, daemon=True)
        worker.start()
        proxy = f'http://127.0.0.1:{server.server_port}'
        def read(command, timeout=None, **opts):
            args = [] if timeout is None else ['--timeout', str(timeout)]
            return cli(binary, proxy, home, base, command, submitted['uid'], '--mode', 'sdk',
                       '--request-id', submitted['request_id'], *args, **opts)
        try:
            assert read('wait', 5)['turn_status'] == 'completed'
            assert calls.count(resolve) == 2 and calls.count(receipt) == 2, calls
            faults[receipt] = [changed]
            assert read('wait')['turn_status'] == 'completed'
            faults[receipt] = [changed, changed]
            assert changed['error'] in read('status', succeeds=False)
            assert len(faults[receipt]) == 1
            for error in ({**changed, 'error':'another session failure'}, {**changed, 'code':'different_error'}):
                faults[receipt] = [error, error]
                assert error['error'] in read('wait', 3, succeeds=False)
                assert len(faults[receipt]) == 1
            # Each phase would individually fit a fresh timeout, but resolution
            # and polling share the one deadline supplied by the caller.
            faults[resolve] = [changed] * 3
            faults[receipt] = [changed] * 4
            assert '等待超时' in read('wait', 1, succeeds=False)
            assert read('wait', 5)['turn_status'] == 'completed'
        finally:
            server.shutdown()
            worker.join()
    print('PASS wait retries only the live-read conflict during SID resolution and receipt polling', flush=True)


def exercise(browser, base, fake, width, theme, screenshots, label, binary):
    context, page = open_page(browser, base, width, theme)
    errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))
    box, send = page.locator('#sdk-input'), page.locator('#sdk-send')
    def submit(text):
        box.fill(text); send.click(modifiers=['Shift']); expect(box).to_have_value('')
    def row(text):
        return page.locator('.sdk-queued').filter(has_text=text)
    def click_while_streaming(button, action):
        button.scroll_into_view_if_needed()
        button.evaluate('node => window.queuePointerTarget = node')
        box = button.bounding_box()
        page.mouse.move(box['x'] + box['width'] / 2, box['y'] + box['height'] / 2)
        page.mouse.down()
        try:
            fake.usage_tick = getattr(fake, 'usage_tick', 1000) + 1
            fake.stream_usage(fake.usage_tick)
            page.wait_for_function('n => CodexSdkView.summary?.usage?.last?.totalTokens === n', arg=fake.usage_tick)
            connected = page.evaluate('queuePointerTarget.isConnected')
            if screenshots:
                page.screenshot(path=str(screenshots / f'{label}-{action}-pointer.png'))
        finally:
            page.mouse.up()
        assert connected, f'{action}: streaming output replaced the button between pointer down/up'
    starts, steers = len(fake.methods('turn/start')), len(fake.methods('turn/steer'))
    with page.expect_request(lambda req: req.url.endswith('/api/codex-sdk/turn')) as first_send:
        submit('working ' + label)
    submitted = first_send.value.post_data_json
    expect(send).to_have_text('引导')
    source = '  <div class="notice">Saving A & B</div>'
    diff = '\n'.join([
        'diff --git a/panel.js b/panel.js', '--- a/panel.js', '+++ b/panel.js',
        '@@ -1,2 +1,3 @@', ' const panel = `', '+' + source, ' `;', '',
    ])
    command = {'id': 'panel-diff', 'type': 'commandExecution', 'status': 'completed',
               'command': 'git diff -- panel.js', 'aggregatedOutput': diff, 'exitCode': 0}
    asyncio.run_coroutine_threadsafe(fake.notify('item/completed', {'turnId': fake.turn, 'item': command}),
                                     fake.loop).result(timeout=5)
    tool = page.locator('.sdk-live [data-sdk-item="panel-diff"]')
    diff_line = tool.locator('.tool-diff-line.add > code')
    expect(diff_line).to_have_text(source)
    recall_text = '撤回后编辑 · 中文\n保留第二行 ' + label
    submit(recall_text)
    expect(row(recall_text)).to_contain_text('已排队，当前回合结束后发送')
    page.locator('.sdk-tool-group:has([data-sdk-item="panel-diff"]) .fold-toggle').click()
    expect(diff_line).to_be_visible()
    if screenshots:
        page.screenshot(path=str(screenshots / f'{label}-diff-and-queue.png'))
    box.fill('已有草稿')
    # A rejected cancellation must not restore or discard anything.
    page.route('**/api/codex-sdk/queue', lambda route: route.fulfill(status=409,
        content_type='application/json', body='{"error":"synthetic cancellation conflict"}'), times=1)
    row('撤回后编辑').get_by_role('button', name='撤回编辑', exact=True).click()
    expect(page.locator('.sdk-input-feedback')).to_contain_text('synthetic cancellation conflict')
    expect(box).to_have_value('已有草稿')
    click_while_streaming(row('撤回后编辑').get_by_role('button', name='撤回编辑', exact=True), 'edit')
    expect(row('撤回后编辑')).to_have_count(0)
    expect(box).to_have_value('已有草稿\n\n' + recall_text)
    expect(box).to_be_focused()
    page.reload(wait_until='networkidle')
    expect(box).to_have_value('已有草稿\n\n' + recall_text)
    page.wait_for_function('CodexSdkView.connected')
    submit('编辑后重新排队 ' + label)
    row('编辑后重新排队').get_by_role('button', name='撤销', exact=True).click()
    expect(page.locator('.sdk-queued')).to_have_count(0)
    # A lost acknowledgment followed by reload/retry must keep one submission.
    cancel_text = '撤销这条尚未发送的消息 ' + label
    def lose_reply(route):
        route.fetch()
        route.abort('failed')
    page.route('**/api/codex-sdk/turn', lose_reply)
    box.fill(cancel_text); send.click(modifiers=['Shift'])
    expect(row('撤销这条')).to_be_visible()
    expect(page.locator('.sdk-input-feedback')).to_contain_text('发送失败')
    expect(box).to_have_value(cancel_text)
    page.unroute('**/api/codex-sdk/turn', lose_reply)
    page.reload(wait_until='networkidle')
    expect(box).to_have_value(cancel_text)
    send.click(modifiers=['Shift']); expect(box).to_have_value('')
    expect(page.locator('.sdk-queued')).to_have_count(1)
    submit('立即引导当前工作 ' + label)
    first = '/tmp开头的路径请从结果中排除 · ' + label
    second = '/tmp/fixture-notes.txt 请检查这份文件 · ' + label
    submit(first)
    submit(second)
    expect(page.locator('.sdk-queued')).to_have_count(4)
    assert len(fake.methods('turn/start')) == starts + 1
    assert len(fake.methods('turn/steer')) == steers
    click_while_streaming(row('撤销这条').locator('[data-queue-action="cancel"]'), 'cancel')
    expect(page.locator('.sdk-queued')).to_have_count(3)
    click_while_streaming(row('立即引导当前').locator('[data-queue-action="steer"]'), 'steer')
    expect(page.locator('.sdk-queued')).to_have_count(2)
    assert len(fake.methods('turn/steer')) == steers + 1
    assert fake.methods('turn/steer')[-1]['params']['expectedTurnId'] == fake.turn
    page.reload(wait_until='networkidle')
    page.wait_for_function('CodexSdkView.connected')
    expect(row(first)).to_be_visible()
    expect(row(second)).to_be_visible()
    if screenshots:
        page.screenshot(path=str(screenshots / f'{label}-queue.png'))
    working_turn = fake.turn
    fake.complete()
    expect(page.locator('.sdk-live')).to_contain_text(first)
    expect(page.locator('.sdk-queued')).to_have_count(1)
    assert fake.methods('turn/start')[-1]['params']['input'][0]['text'] == first
    # The first input was consumed and evicted from the live queue. A later
    # client must still identify that exact completed turn by its request ID.
    receipt = page.request.get(base + '/api/session/submission', params={
        'uid': submitted['uid'], 'request_id': submitted['request_id']})
    assert receipt.ok, receipt.text()
    row_receipt = receipt.json()
    assert (row_receipt['turn_id'], row_receipt['turn_status'], row_receipt['consumption']) == (
        working_turn, 'completed', 'observed'), row_receipt
    if label == 'node-1280-light':
        before = len(fake.methods('turn/start'))
        wait_during_growth(binary, base, submitted, fake.rollout.parent)
        assert len(fake.methods('turn/start')) == before
    replay = page.request.post(base + '/api/codex-sdk/turn', data=submitted)
    assert replay.ok and replay.json()['raw']['state'] == 'sent', replay.text()
    for changed in ({'text': 'changed after completion'}, {'effort': 'high'}, {'expected_turn_id': fake.turn}):
        conflict = page.request.post(base + '/api/codex-sdk/turn', data={**submitted, **changed})
        assert conflict.status == 409 and conflict.json()['code'] == 'request_conflict', conflict.text()
    fake.complete()
    expect(page.locator('.sdk-live')).to_contain_text(second)
    expect(page.locator('.sdk-queued')).to_have_count(0)
    assert fake.methods('turn/start')[-1]['params']['input'][0]['text'] == second
    fake.rejected = False
    submit('reject once ' + label)
    fake.complete()
    expect(row('reject once').locator('.queued-send-state')).to_contain_text(QUEUE_ERROR)
    if screenshots:
        page.screenshot(path=str(screenshots / f'{label}-failed.png'))
    row('reject once').locator('[data-queue-action="retry"]').click()
    expect(page.locator('.sdk-live')).to_contain_text('reject once')
    expect(page.locator('.sdk-queued')).to_have_count(0)
    fake.complete()
    expect(send).to_have_text('发送')
    assert not errors, errors
    context.close()
    print('PASS ' + label + ': queue/cancel/explicit steer/FIFO/reload/retry', flush=True)


def exercise_existing(browser, base, fake, screenshots):
    # The turn began in a TUI before this bridge connected. Resume metadata
    # intentionally excludes turns; no new turn/started notification follows.
    fake.turn = 'already-running-in-terminal'
    context, page = open_page(browser, base, 1280, 'light')
    page.locator('#sdk-input').fill('引导已经运行的终端回合')
    page.locator('#sdk-send').click(modifiers=['Shift'])
    row = page.locator('.sdk-queued').filter(has_text='引导已经运行')
    button = row.locator('[data-queue-action="steer"]')
    expect(button).to_be_enabled()
    page.reload(wait_until='networkidle')
    expect(button).to_be_enabled()
    # A daemon reconnect must recover the same turn without another SEND.
    resumes = len(fake.methods('thread/resume'))
    fake.disconnect()
    page.wait_for_function("() => document.querySelector('#sdk-model')?.value === 'fake-sol'")
    expect(button).to_be_enabled(timeout=15000)
    before = len(fake.methods('turn/steer'))
    button.click()
    expect(row).to_have_count(0)
    assert len(fake.methods('turn/steer')) == before + 1
    assert fake.methods('turn/steer')[-1]['params']['expectedTurnId'] == fake.turn
    assert fake.methods('thread/turns/list'), 'missing active-turn recovery'
    if screenshots:
        page.screenshot(path=str(screenshots / 'existing-turn-steered.png'))
    fake.complete()
    expect(page.locator('#sdk-send')).to_have_text('发送')
    context.close()
    print('PASS existing TUI turn: steer after initial attach, reload and daemon reconnect', flush=True)
    assert len(fake.methods('thread/resume')) > resumes
    fake.turn = 'completes-during-recovery'
    fake.complete_during_hydration = True
    fake.disconnect()
    context, page = open_page(browser, base, 390, 'dark')
    expect(page.locator('#sdk-send')).to_have_text('发送')
    page.locator('#sdk-input').fill('结束后的新回合')
    page.locator('#sdk-send').click()
    expect(page.locator('.sdk-live')).to_contain_text('结束后的新回合')
    fake.complete()
    context.close()
    print('PASS completion during active-turn recovery does not resurrect stale work', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=BINARY)
    parser.add_argument('--screenshots', type=Path)
    args = parser.parse_args()
    if args.screenshots: args.screenshots.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='sd-sdk-queue-') as tmp, sync_playwright() as p:
        root = Path(tmp); corpus = build(root)
        state = root/'state'
        port = free_port()
        env = {**environment(root, args.binary), **node_env(root, port, '127.0.0.0/8')}
        browser = p.chromium.launch(headless=True)
        try:
            with QueueServer(root/'app.sock', corpus.paths['sdk'], THREAD) as fake:
                with server(corpus, args.binary, root/'app.sock', env) as base:
                    exercise_existing(browser, base, fake, args.screenshots)
                    hub_root = root/'hub'; hub_root.mkdir()
                    hub = Hub(args.binary.with_name('sessiondock-hub').resolve(), hub_root,
                              [SimpleNamespace(name='QueueNode', token=TOKEN, port=port)])
                    hub.start()
                    try:
                        for mode, url, width, theme in [('node', base, 1280, 'light'), ('node', base, 390, 'dark'),
                                ('hub', f'http://127.0.0.1:{hub.port}', 1280, 'dark'), ('hub', f'http://127.0.0.1:{hub.port}', 390, 'light')]:
                            exercise(browser, url, fake, width, theme, args.screenshots, f'{mode}-{width}-{theme}', args.binary)
                    finally: hub.stop()
                    context, page = open_page(browser, base, 390, 'dark')
                    page.locator('#sdk-input').fill('working across service restart')
                    page.locator('#sdk-send').click()
                    expect(page.locator('#sdk-send')).to_have_text('引导')
                    page.locator('#sdk-input').fill('durable queued message across service restart')
                    page.locator('#sdk-send').click(modifiers=['Shift'])
                    expect(page.locator('.sdk-queued')).to_have_count(1)
                    context.close()
                assert queue_rows(state.parent)
                with server(corpus, args.binary, root/'app.sock', env) as base:
                    context, page = open_page(browser, base, 390, 'dark')
                    expect(page.locator('.sdk-queued')).to_contain_text('durable queued message')
                    fake.complete()
                    expect(page.locator('.sdk-live')).to_contain_text('durable queued message')
                    expect(page.locator('.sdk-queued')).to_have_count(0)
                    fake.complete(); context.close()
                print('PASS persisted queue across node restart without premature send', flush=True)
        finally: browser.close()


if __name__ == '__main__': main()
