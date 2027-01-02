#!/usr/bin/env python3
"""Native Agy SDK through generic SessionDock HTTP/UI and a private fake CLI.

Requires the reviewer's integrated native-sdk routes/UI and a prebuilt binary.
No build, real CLI, credential, model, production home, or PTY is used here.
The test clicks SDK/SEND/STOP, types real input, reloads during accepted work,
and checks the native fixture's independently recorded input/argv/signal log.
"""
from __future__ import annotations

import argparse
from contextlib import ExitStack
from sdkhost_fixtures import stop_private_sdkhosts
import re
import base64
import json
import os
from pathlib import Path
import sqlite3
import subprocess
import sys
import tempfile
from types import SimpleNamespace
from urllib.parse import quote, urlsplit
from unittest.mock import patch

sys.dont_write_bytecode = True
from playwright.sync_api import expect, sync_playwright
from sdk_usage_fixtures import select_sdk_model, assert_inline_usage, assert_usage_outside_menu, close_more, refresh_usage
from agy_sdk_fixtures import AgyFixture, MODEL, SID, TITLE
from history_fixtures import BINARY, REPO, Corpus, claude_row, isolated_server
from hub_fixtures import Hub
from new_session_model_browser import open_dialog
from node_auth_fixtures import TOKEN, free_port, node_env
from send_browser import initialize
from media_browser import PNG


WATCH = r'''uid => {
  window.__agyEvents?.close();
  window.__agySnapshots = [];
  window.__agyEvents = new EventSource('/api/native-sdk/events?uid='+encodeURIComponent(uid));
  window.__agyEvents.addEventListener('sdk', event => {
    const snapshot=JSON.parse(event.data);
    if(snapshot.type==='snapshot') {
      window.__agySnapshots.push(snapshot);
      window.__agySnapshot=snapshot;
    }
  });
}'''


def watch(page, uid):
    page.evaluate(WATCH, uid)
    page.wait_for_function('window.__agySnapshots.length > 0')


def idle(page):
    page.wait_for_function('''window.__agySnapshot?.raw?.running === false &&
        NativeSdkView.raw?.running === false &&
        !(NativeSdkView.raw.input_queue || []).some(row =>
            ['preparing', 'queued', 'sending', 'accepted'].includes(row.state))''')


def post(page, base, method, body, *, ok=True):
    response = page.request.post(base + '/api/native-sdk/' + method, data=body)
    assert response.ok == ok, (method, response.status, response.text())
    return response.json()


def select_sdk(page, uid=None, connected=True):
    row = page.locator('#side .item[data-uid]').filter(has_text=TITLE).first if uid is None else page.locator(f'#side .item[data-uid="{uid}"]')
    expect(row).to_be_visible()
    uid = row.get_attribute('data-uid')
    row.click()
    expect(page.locator('#a-sdk')).to_be_visible()
    page.locator('#a-sdk').click()
    expect(page.locator('#sdk-input')).to_be_visible()
    page.locator('#sdk-input').click()
    if connected:
        from claude_sdk_browser import start_sdk_if_needed
        start_sdk_if_needed(page)
        page.wait_for_function('NativeSdkView.connected')
    return uid


def send(page, text):
    page.locator('#sdk-input').fill(text)
    with page.expect_response(lambda response: '/api/native-sdk/turn' in response.url and response.request.method == 'POST') as event:
        page.locator('#sdk-send').click(modifiers=['Shift'])
    assert event.value.ok, event.value.text()
    receipt = event.value.json()
    page.wait_for_function('''id =>
        (NativeSdkView.raw?.input_queue || []).some(row => row.request_id === id) ||
        (NativeSdkView.raw?.items || []).some(item => item.request_id === id)''',
        arg=receipt['request_id'])
    return receipt


def create_and_send(page, fixture, *, stall_after_eof=False):
    linger = fixture.root / 'linger-after-create'
    if stall_after_eof:
        linger.touch()
    try:
        open_dialog(page)
        page.locator('input[name="new-source"][value="agy"]').check()
        page.locator('#new-cwd').fill(str(fixture.work))
        with page.expect_response(lambda response: '/api/native-sdk/create' in response.url) as event:
            page.locator('#new-session-go').click()
    finally:
        linger.unlink(missing_ok=True)
    assert event.value.ok, event.value.text()
    receipt = event.value.json()
    sid = receipt['session_id']
    assert sid != SID
    assert (fixture.native / 'conversations' / (sid + '.db')).is_file()
    assert receipt['session']['source'] == 'agy'
    assert receipt['uid'].startswith('agy:')
    assert not [row for row in fixture.inputs() if row['sid'] == sid]
    if stall_after_eof:
        retry = page.request.post(event.value.url, data=event.value.request.post_data_json)
        assert retry.ok and retry.json()['session_id'] == sid, retry.text()
    expect(page.locator('#sdk-input')).to_be_visible()
    watch(page, receipt['uid'])
    send(page, 'created native conversation')
    expect(page.locator('.sdk-live')).to_contain_text('Synthetic Agy reply: created native conversation')
    expect(page.locator('#sdk-input')).to_have_value('')
    idle(page)
    inputs = [row for row in fixture.inputs('created native conversation') if row['sid'] == sid]
    assert len(inputs) == 1, inputs
    if stall_after_eof:
        ended = [row for row in fixture.events() if row['kind'] == 'create-eof']
        assert len(ended) == 1 and ended[0]['sid'] == sid, ended
        assert inputs[0]['pid'] != ended[0]['pid'], inputs
    return receipt


def exercise_create_close(browser, base, fixture, binary):
    with browser.new_context(viewport={'width': 1280, 'height': 900}) as context:
        page = context.new_page()
        page.goto(base, wait_until='domcontentloaded')
        page.wait_for_function('T.listLoaded')
        # Native init, the creation receipt and the catalog URI may spell the
        # same directory differently (notably Windows verbatim paths).
        (fixture.root / 'alternate-init-cwd').touch()
        created = create_and_send(page, fixture, stall_after_eof=True)
        assert create_and_send(page, fixture)['session_id'] != created['session_id']
        env = {key: os.environ[key] for key in ('PATH', 'LANG', 'HOME') if key in os.environ}
        env['SESSIONDOCK_LOCAL_URL'] = base

        def operator(*args):
            result = subprocess.run(
                [str(binary.resolve()), '--hub', base, '--json', *args],
                capture_output=True, text=True, timeout=40, env=env,
            )
            assert result.returncode == 0, result.stderr
            return json.loads(result.stdout)

        prompt = 'operator first prompt after delayed EOF'
        request = ('create', 'sdk', '--source', 'agy', '--cwd', str(fixture.work),
                   '--prompt', prompt, '--request-id', 'agy-create-close', '--wait', '--timeout', '25')
        linger = fixture.root / 'linger-after-create'
        linger.touch()
        try:
            created_by_cli = operator(*request)
            assert operator(*request)['sid'] == created_by_cli['sid']
        finally:
            linger.unlink()
        native_inputs = fixture.inputs(prompt)
        assert len(native_inputs) == 1 and created_by_cli['sid'] == f"agy:{native_inputs[0]['sid']}"
        snapshot = operator('watch', created_by_cli['sid'], '--mode', 'sdk', '--once')
        assert snapshot['raw']['session_id'] == native_inputs[0]['sid'], snapshot
        assert any('Synthetic Agy reply: ' + prompt in item.get('content', '')
                   for item in snapshot['raw'].get('items', [])), snapshot
        return {created['session_id'], native_inputs[0]['sid']}


def resize_sdk(page, uid, width):
    page.set_viewport_size({'width':width,'height':900})
    # Let the responsive media-query handler finish before deciding whether
    # the mobile list needs an actual session-row click.
    page.evaluate('() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))')
    if width <= 720 and not page.locator('.native-sdk-pane').is_visible():
        page.locator(f'#side .item[data-uid="{uid}"]').click()
    expect(page.locator('.native-sdk-pane')).to_be_visible()


def check_startup_interrupt(page, fixture, uid, screenshots=None, *, reject_first=False):
    watch(page, uid)
    cancel_count = sum(event['kind'] == 'cancel' for event in fixture.events())
    start = 'hold:interrupt-before-input'
    follow_up = 'after native interrupt'
    mode = fixture.root / 'interrupt-mode'
    if reject_first:
        mode.write_text('reject')
    send(page, start)
    stop = page.locator('#sdk-stop')
    notice = page.locator('#sdk-composer .sdk-status')
    with page.expect_response('**/api/native-sdk/interrupt') as stopped:
        stop.click()
    receipt = stopped.value.json()
    assert stopped.value.ok and receipt['pending'] and not receipt['interrupted'], receipt
    expect(notice).to_have_text('等待接收输入')
    expect(stop).to_be_disabled()
    assert page.evaluate('NativeSdkView.raw.cancel_requested === false')
    assert sum(event['kind'] == 'cancel' for event in fixture.events()) == cancel_count
    if screenshots:
        expect(notice).to_be_enabled()
        notice.press('Enter')
        details = page.locator('#sdk-status-menu')
        expect(details).to_be_visible()
        expect(details).to_contain_text('Agy 接收本轮输入后，SessionDock 会发送停止请求。')
        page.screenshot(path=str(screenshots / 'agy-interrupt-start.png'), full_page=True)
        page.keyboard.press('Escape')
        expect(details).to_be_hidden()
    send(page, follow_up)
    assert not fixture.inputs(follow_up)
    fixture.release('interrupt-input-ready')
    if reject_first:
        expect(notice).to_have_text('中断失败')
        expect(stop).to_be_enabled()
        assert not page.evaluate('NativeSdkView.raw.cancel_pending || NativeSdkView.raw.cancel_requested')
        mode.unlink()
        with page.expect_response('**/api/native-sdk/interrupt') as retried:
            stop.click()
        assert retried.value.ok and retried.value.json()['interrupted'], retried.value.text()
        cancel_count += 1
    idle(page)
    expect(page.locator('.native-sdk-pane .msgs')).to_contain_text('Synthetic Agy reply: ' + follow_up)
    assert page.evaluate("window.__agySnapshots.some(({raw}) => raw.last_turn?.status === 'interrupted')")
    assert page.evaluate('NativeSdkView.raw.cancel_pending === false')
    assert sum(event['kind'] == 'cancel' for event in fixture.events()) == cancel_count + 1
    assert len(fixture.inputs(start)) == len(fixture.inputs(follow_up)) == 1
    pid = fixture.inputs(start)[0]['pid']
    assert fixture.inputs(follow_up)[0]['pid'] == pid
    assert any(event['kind'] == 'turn_cancelled' and event['pid'] == pid for event in fixture.events())
    assert not any(event['kind'] == 'signal' and event['pid'] == pid for event in fixture.events())
    return pid


def check_writer_admission(page, fixture, screenshots=None):
    # SessionDock's concurrent read-only history/step queries open this same
    # database. Their own fd must not be mistaken for an independent TUI.
    own_fd = fixture.proc / str(fixture.server_pid) / 'fd/37'
    own_fd.parent.mkdir(parents=True, exist_ok=True)
    if not own_fd.exists():
        own_fd.symlink_to(fixture.native / 'conversations' / (SID + '.db'))
    send(page, 'while SessionDock reads native history')
    expect(page.locator('.sdk-msgs')).to_contain_text(
        'Synthetic Agy reply: while SessionDock reads native history')
    idle(page)
    send(page, 'hold:writer-self-reader')
    expect(page.locator('.sdk-msgs')).to_contain_text('Agy running writer-self-reader')
    page.locator('#sdk-input').fill('steer while SessionDock reads native history')
    with page.expect_response('**/api/native-sdk/steer') as steered:
        page.locator('#sdk-input').press('Control+Enter')
    assert steered.value.ok, steered.value.text()
    expect(page.locator('.sdk-msgs')).to_contain_text(
        'Agy steered: steer while SessionDock reads native history')
    assert len(fixture.steers('steer while SessionDock reads native history')) == 1
    fixture.release('writer-self-reader')
    idle(page)
    fixture.occupy()
    before = len(fixture.inputs())
    blocked = send(page, 'must not take over')['request_id']
    page.wait_for_function("NativeSdkView.raw.input_queue?.some(row=>row.text==='must not take over' && row.state==='failed')")
    refused = page.evaluate("NativeSdkView.raw.input_queue.find(row=>row.text==='must not take over')")
    assert 'agy_sdk_session_busy' in refused['error'], refused
    assert len(fixture.inputs()) == before
    row = page.locator(f'[data-queue-id="{refused["id"]}"]')
    if screenshots:
        page.screenshot(path=str(screenshots / 'agy-writer-busy.png'), full_page=True)
    fixture.unoccupy()
    row.get_by_role('button', name='撤销', exact=True).click()
    expect(row).to_have_count(0)
    warm = send(page, 'after external writer exits')['request_id']
    expect(page.locator('.sdk-msgs')).to_contain_text('Synthetic Agy reply: after external writer exits')
    idle(page)
    assert len(fixture.inputs('after external writer exits')) == 1
    assert fixture.inputs()[-1]['pid'] == fixture.inputs()[before - 1]['pid']
    if screenshots:
        page.screenshot(path=str(screenshots / 'agy-writer-released.png'), full_page=True)
    return blocked, warm


def exercise_writer_admission(browser, base, fixture, screenshots):
    with browser.new_context(viewport={'width': 1280, 'height': 900}, service_workers='block') as context:
        context.route('**/*', lambda route: route.continue_() if route.request.url.startswith(base + '/') else route.abort())
        page = context.new_page()
        own_fd = fixture.proc / str(fixture.server_pid) / 'fd/37'
        own_fd.parent.mkdir(parents=True, exist_ok=True)
        own_fd.symlink_to(fixture.native / 'conversations' / (SID + '.db'))
        page.goto(base, wait_until='domcontentloaded')
        page.wait_for_function('T.listLoaded')
        uid = select_sdk(page)
        watch(page, uid)
        send(page, 'warm Agy session')
        expect(page.locator('.sdk-msgs')).to_contain_text('Synthetic Agy reply: warm Agy session')
        idle(page)
        return check_writer_admission(page, fixture, screenshots)


def exercise_draft_gateway_recovery(browser, base, fixture, screenshots):
    draft_route = '**/api/session/conversation'
    turn_route = '**/api/native-sdk/turn'
    for width, theme, lost_ack in ((1280, 'dark', False), (390, 'light', True)):
        with browser.new_context(viewport={'width': width, 'height': 900},
                                 color_scheme=theme, service_workers='block') as context:
            context.route('**/*', lambda route: route.continue_() if route.request.url.startswith(base + '/') else route.abort())
            page = context.new_page()
            page.goto(base, wait_until='domcontentloaded')
            select_sdk(page)
            editor = page.locator('#sdk-input')
            button = page.locator('#sdk-send')
            text = 'draft saved before lost reply' if lost_ack else 'draft saved after gateway error'
            saves, turns = [], []
            committed_revision = None

            # Fail the save of the stable SDK submission ID, so the interruption
            # occurs during the real Send action and before the native turn.
            def gateway_error(route):
                nonlocal committed_revision
                body = route.request.post_data_json
                value = body['value']
                if value.get('text') != text or not value.get('sdkSubmission'):
                    return route.continue_()
                saves.append(body)
                if len(saves) > 1:
                    if lost_ack:
                        response = route.fetch()
                        assert response.ok and response.json()['draft']['revision'] == committed_revision
                        return route.fulfill(response=response)
                    return route.continue_()
                if lost_ack:
                    response = route.fetch()
                    assert response.ok, response.text()
                    committed_revision = response.json()['draft']['revision']
                    return route.fulfill(status=504, content_type='text/html', body='<h1>Gateway Timeout</h1>')
                route.fulfill(status=502, json={'error': '机器连接中断；写操作可能已执行，请核对目标机器状态'})

            page.route(draft_route, gateway_error)
            page.on('request', lambda request: turns.append(request.post_data_json)
                    if request.method == 'POST' and urlsplit(request.url).path == '/api/native-sdk/turn' else None)
            editor.fill(text)
            with page.expect_response(turn_route, timeout=8000) as sent:
                button.click()
            assert sent.value.ok, sent.value.text()
            expect(page.locator('.sdk-msgs')).to_contain_text('Synthetic Agy reply: ' + text)
            expect(editor).to_have_value('')
            assert len(saves) == 2 and len(turns) == len(fixture.inputs(text)) == 1, (len(saves), turns)
            first, retry = saves
            assert first['revision'] == retry['revision'] and first['value'] == retry['value']
            assert turns[0]['request_id'] == first['value']['sdkSubmission']['id']
            if screenshots:
                page.screenshot(path=str(screenshots / f'agy-draft-recovered-{width}-{theme}.png'), full_page=True)
    print('PASS Agy through Hub: a single Send recovers before/after draft commit, delivers once', flush=True)


def exercise(browser, base, fixture, screenshots=None):
    context = browser.new_context(viewport={'width': 1280, 'height': 900}, service_workers='block')
    context.route('**/*', lambda route: route.continue_() if route.request.url.startswith(base + '/') else route.abort())
    page = context.new_page()
    page.on('response', lambda response: print('SDK HTTP error', response.status, response.url, response.text(), flush=True) if '/api/native-sdk/' in response.url and response.status >= 400 else None)
    page.set_default_timeout(15000)
    errors = []
    page.on('pageerror', lambda error: errors.append(error.stack))
    try:
        # A slow native query must not hide the shared persisted quota.
        quota_dir = fixture.root / 'state/quotas'
        quota_dir.mkdir(parents=True, exist_ok=True)
        (quota_dir / 'agy.json').write_text(json.dumps({'source':'agy',
            'captured_at':'2020-10-17T03:02:16Z','buckets':[{'id':'standard',
            'group':'Agy Standard','window':'5h','remaining_percent':40}],'error':None}))
        (fixture.root / 'quota-hold').touch()
        def quota_calls():
            return [event for event in fixture.events() if event['kind']=='launch' and '-p' in event['argv']]
        page.goto(base, wait_until='domcontentloaded')
        page.wait_for_function('T.listLoaded')
        uid = select_sdk(page)
        expect(page.locator('.native-sdk-pane .sdk-status-row > .sdk-gauges')).to_contain_text('60%')
        page.wait_for_function('NativeSdkView.loadingUsage')
        # Settings opened concurrently joins the same Agy query.
        quotas = context.new_page()
        quotas.goto(base + '/quotas.html')
        expect(quotas.locator('section[data-source=agy]')).to_contain_text('60%')
        expect(quotas.locator('#quota-refresh')).to_be_disabled()
        if screenshots:
            screenshots.mkdir(parents=True, exist_ok=True)
            page.screenshot(path=str(screenshots / 'agy-sdk-cached-loading.png'), full_page=True)
        (fixture.root / 'quota-hold').unlink()
        expect(page.locator('.native-sdk-pane .sdk-status-row > .sdk-gauges')).to_contain_text('28%')
        expect(quotas.locator('section[data-source=agy]')).to_contain_text('28%')
        expect(quotas.locator('#quota-refresh')).to_be_enabled()
        page.wait_for_function('!NativeSdkView.loadingUsage')
        assert len(quota_calls()) == 1, 'settings and SDK must share the in-flight query'
        quotas.reload()
        expect(quotas.locator('#quota-refresh')).to_be_enabled()
        page.reload()
        expect(page.locator('.native-sdk-pane .sdk-status-row > .sdk-gauges')).to_contain_text('28%')
        page.wait_for_function('!NativeSdkView.loadingUsage')
        assert len(quota_calls()) == 1, 'fresh quota must survive page reloads without a CLI query'
        # Explicit refresh updates the shared cache, including failure cooldown.
        (fixture.root / 'quota-remaining').write_text('0.61')
        refresh_usage(page)
        expect(page.locator('.native-sdk-pane .sdk-status-row > .sdk-gauges')).to_contain_text('39%')
        page.wait_for_function('!NativeSdkView.loadingUsage')
        quotas.reload()
        expect(quotas.locator('section[data-source=agy]')).to_contain_text('39%')
        expect(quotas.locator('#quota-refresh')).to_be_enabled()
        assert len(quota_calls()) == 2
        (fixture.root / 'quota-fail').touch()
        quotas.locator('#quota-refresh').click()
        expect(quotas.locator('section[data-source=agy]')).to_contain_text('查询失败')
        expect(quotas.locator('section[data-source=agy]')).to_contain_text('39%')
        page.reload()
        expect(page.locator('.native-sdk-pane .sdk-status-row > .sdk-gauges')).to_contain_text('39%')
        page.wait_for_function('!NativeSdkView.loadingUsage')
        assert_inline_usage(page)
        expect(page.locator('.native-sdk-pane .sdk-gauges')).to_have_attribute('title',re.compile('查询失败'))
        assert len(quota_calls()) == 3, 'automatic reads must reuse a recent failed attempt'
        (fixture.root / 'quota-fail').unlink()
        (fixture.root / 'quota-remaining').unlink()
        refresh_usage(page)
        expect(page.locator('.native-sdk-pane .sdk-status-row > .sdk-gauges')).to_contain_text('28%')
        page.wait_for_function('!NativeSdkView.loadingUsage')
        page.keyboard.press('Escape')
        quotas.close()
        expect(page.locator('#native-media-note')).to_have_count(0)
        opened = post(page, base, 'open', {'uid': uid})
        assert opened['session_id'] == SID and opened['cwd'] == str(fixture.work)
        assert opened['capabilities']['send'] and opened['capabilities']['models']
        assert opened['capabilities']['respond'] is False
        watch(page, uid)
        models = post(page, base, 'models', {'uid': uid})
        assert MODEL in [row['id'] for row in models['models']], models
        assert not fixture.inputs(), 'open/model discovery must not submit a prompt'
        select_sdk_model(page, 'synthetic-agy')
        expect(page.locator('#sdk-model')).to_be_enabled()
        expect(page.locator('#sdk-effort')).to_be_visible()
        page.locator('#sdk-effort').select_option('high')
        if not page.locator('#native-sdk-mode').is_visible():page.locator('#sdk-more').click()
        page.locator('#native-sdk-mode').select_option('plan')
        expect(page.locator('#sdk-send')).to_be_enabled()
        assert not fixture.inputs(), 'selection must save settings without submitting a prompt'
        page.wait_for_function('model => NativeSdkView.nativeModel === model && NativeSdkView.nativeEffort === null', arg='synthetic-agy-high')
        page.keyboard.press('Escape')
        print('Agy: click SDK, type/send, sparse tool result, idempotent retry', flush=True)
        receipt = send(page, 'SDK 中文\nsecond line')
        expect(page.locator('.sdk-msgs')).to_contain_text('Synthetic Agy reply: SDK 中文')
        idle(page)
        for _ in range(4):
            toggle = page.locator('.sdk-msgs .turn-process.folded > .turn-toolbar .fold-toggle')
            if not toggle.count():
                break
            toggle.first.click()
        expect(page.locator('.sdk-msgs')).to_contain_text('synthetic tool output')
        post(page, base, 'turn', {'uid': uid, 'text': 'SDK 中文\nsecond line', 'request_id': receipt['request_id']})
        assert len(fixture.inputs('SDK 中文\nsecond line')) == 1
        assert fixture.inputs('SDK 中文\nsecond line')[0]['model'] == 'synthetic-agy-high'
        assert fixture.inputs('SDK 中文\nsecond line')[0]['effort'] is None
        assert fixture.inputs('SDK 中文\nsecond line')[0]['mode'] == 'plan'
        footer = page.locator('.native-sdk-pane .sdk-status-row > .sdk-gauges')
        expect(footer).to_have_attribute('title', re.compile('Agy Standard · 5小时：剩余 72%'))
        assert page.evaluate('() => NativeSdkView.raw?.usage?.total_tokens === 12800 || ((NativeSdkView.raw?.usage?.input_tokens || 0) + (NativeSdkView.raw?.usage?.output_tokens || 0) === 12800)'), page.evaluate('() => NativeSdkView.raw?.usage')
        assert_usage_outside_menu(page)
        # A long native diagnostic stays in the footer description; /usage clears it again.
        def expanded_usage(route):
            response = route.fetch()
            data = response.json()
            payload = data.get('raw', data)
            payload.setdefault('quota', {})['error'] = 'Delayed native quota diagnostic. ' * 80
            route.fulfill(response=response, json=data)
        page.route('**/api/native-sdk/usage', expanded_usage, times=1)
        before = len(fixture.inputs())
        refresh_usage(page)
        expect(footer).to_have_attribute('title', re.compile('72%'))
        expect(footer).to_have_attribute('title', re.compile('Delayed native quota diagnostic.'))
        expect(page.locator('#sdk-more-menu')).to_be_hidden()
        refresh_usage(page)
        expect(footer).not_to_have_attribute('title', re.compile('Delayed native quota diagnostic.'))
        assert len(fixture.inputs()) == before, 'slash query must never reach NDJSON user input'
        page.locator('#sdk-input').fill('/unknown-native-command')
        page.locator('#sdk-send').click()
        expect(page.locator('.native-sdk-pane .sdk-input-feedback[role="status"]')).to_contain_text('尚未映射')
        expect(page.locator('#sdk-input')).to_have_value('/unknown-native-command')
        assert len(fixture.inputs()) == before
        page.locator('#sdk-input').fill('')
        snapshot = page.evaluate('window.__agySnapshot')
        tool = next(item for item in snapshot['raw']['items'] if item['role'] == 'tool')
        assert tool['input']['AbsolutePath'] == str(fixture.work / 'synthetic.txt')
        assert tool['output'] == 'synthetic tool output'
        ids = [item['id'] for item in snapshot['raw']['items']]
        assert len(ids) == len(set(ids)), ids

        first_pid=fixture.inputs('SDK 中文\nsecond line')[0]['pid']
        initial_notices=page.locator('.sdk-live').inner_text().count('Native runtime restarted')
        send(page,'__ARTIFACT__');idle(page)
        assert fixture.inputs('__ARTIFACT__')[0]['pid']==first_pid, 'ordinary next turn restarted the native runtime'
        assert page.locator('.sdk-live').inner_text().count('Native runtime restarted')==initial_notices
        document=page.locator('.sdk-msgs a[data-file-ref^="file://"]').last
        expect(document).to_have_text('SessionDock 全量代码审计报告 (codebase_audit_report.md)')
        if screenshots:
            document.scroll_into_view_if_needed()
            page.screenshot(path=str(screenshots/'agy-artifact-link-wide.png'),full_page=True)
            resize_sdk(page,uid,390)
            page.emulate_media(color_scheme='dark')
            expect(page.locator('.native-sdk-pane')).to_be_visible()
            document.scroll_into_view_if_needed()
            page.screenshot(path=str(screenshots/'agy-artifact-link-narrow.png'),full_page=True)
            resize_sdk(page,uid,1280)
            page.emulate_media(color_scheme='light')
        # The real referenced native transcript must grant this file before
        # the same user-facing link opens its built-in preview.
        page.wait_for_function('''uid=>{
          if(!window.__artifactHistoryPending){
            window.__artifactHistoryPending=true;
            fetch('/api/messages/'+encodeURIComponent(uid)+'?window=1').then(r=>r.json())
              .then(view=>window.__artifactHistoryReady=view.messages.some(m=>(m.text||'').includes('完整报告：')))
              .finally(()=>window.__artifactHistoryPending=false);
          }
          return window.__artifactHistoryReady===true;
        }''',arg=uid,polling=100)
        with context.expect_page() as opened:document.click()
        preview=opened.value
        expect(preview.locator('#file-content')).to_contain_text('完整报告正文：保留运行中的子代理，修复文档链接。')
        if screenshots:preview.screenshot(path=str(screenshots/'agy-artifact-preview.png'),full_page=True)
        preview.close()
        print('Agy: consecutive rounds retain PID/background runtime; file URI artifact opens the actual document',flush=True)
        send(page,'__BACKGROUND__');idle(page)
        before_background=len(fixture.inputs())
        fixture.release('background')
        expect(page.locator('.sdk-msgs')).to_contain_text('后台子代理已完成审计，运行时未重启。')
        expect(page.locator('.sdk-msgs')).to_contain_text('回合结束后补齐的原生系统正文。')
        assert len(fixture.inputs())==before_background and fixture.inputs()[-1]['pid']==first_pid

        # Only an explicit setting change rebuilds the native argv/runtime.
        if not page.locator('#sdk-effort').is_visible():page.locator('#sdk-more').click()
        page.locator('#sdk-effort').select_option('low')
        page.wait_for_function('NativeSdkView.nativeModel === "synthetic-agy-low" && NativeSdkView.nativeEffort === null')
        page.keyboard.press('Escape')
        send(page,'after explicit effort change');idle(page)
        changed=fixture.inputs('after explicit effort change')[0]
        assert changed['pid']!=first_pid and changed['model']==MODEL and changed['effort'] is None
        notices=page.locator('.sdk-live').inner_text().count('Native runtime restarted')
        send(page,'same runtime after explicit setting');idle(page)
        assert fixture.inputs('same runtime after explicit setting')[0]['pid']==changed['pid']
        assert page.locator('.sdk-live').inner_text().count('Native runtime restarted')==notices

        print('Agy: metadata-only notifications hydrate native system/thinking/reply text without empty bubbles', flush=True)
        send(page, '__METADATA_ONLY__')
        expect(page.locator('.sdk-msgs')).to_contain_text('服务重启后，请核对子代理状态再继续审计。')
        expect(page.locator('.sdk-msgs')).to_contain_text('已接续原会话，正在核对各项审计结果。')
        expect(page.locator('.sdk-msgs')).to_contain_text('全部子代理状态已核对。')
        expect(page.locator('.sdk-msgs')).not_to_contain_text('"step_type"')
        expect(page.locator('.sdk-msgs')).not_to_contain_text('附加信息 · system_message')
        page.wait_for_function("window.__agySnapshot.raw.items.some(item=>item.role==='thinking' && item.content==='核对已有子代理的状态与历史记录。')")
        assert page.evaluate("window.__agySnapshot.raw.running"), 'body must appear before final result'
        assert page.locator('.sdk-live .msg[data-role="assistant"]').evaluate_all('(nodes)=>nodes.every(node=>node.textContent.trim().length>0)')
        if screenshots:
            for width, theme in ((1280,'light'),(390,'light'),(390,'dark')):
                resize_sdk(page,uid,width)
                page.emulate_media(color_scheme=theme)
                expect(page.locator('.native-sdk-pane')).to_be_visible()
                page.screenshot(path=str(screenshots / f'agy-metadata-{width}-{theme}.png'), full_page=True)
            resize_sdk(page,uid,1280)
            page.emulate_media(color_scheme='light')
        page.reload(wait_until='domcontentloaded')
        select_sdk(page, uid);watch(page,uid)
        expect(page.locator('.sdk-msgs')).to_contain_text('已接续原会话，正在核对各项审计结果。')
        assert len(fixture.inputs('__METADATA_ONLY__')) == 1
        fixture.release('metadata-only');idle(page)
        assert page.locator('.sdk-msgs .msg[data-role="assistant"]').filter(has_text='已接续原会话，正在核对各项审计结果。').count() == 1

        print('Agy: running request retry, FIFO, detach/reopen without cancellation', flush=True)
        held = send(page, 'hold:detached')
        expect(page.locator('.sdk-msgs')).to_contain_text('Agy running detached')
        # BUG-20261020-131530-fda8ec: navigation reconnects the browser
        # subscription, not the native runtime. Drop the test observer too so
        # it cannot accidentally keep accepted work alive during the switch.
        detached_pid = fixture.inputs('hold:detached')[0]['pid']
        native_launches = [event for event in fixture.events()
                           if event['kind'] == 'launch' and '--input-format' in event['argv']]
        page.evaluate('''() => {
            window.__agyEvents.close();
            window.__navigationStream = NativeSdkView.es;
        }''')
        page.locator('#sdk-input').fill('未发送的切换草稿')
        other = page.locator(f'#side .item[data-uid]:not([data-uid="{uid}"])').first
        expect(other).to_be_visible()
        other_uid = other.get_attribute('data-uid')
        other.click()
        page.wait_for_function('uids => S.sel === uids.other && SdkView.uid !== uids.agy',
                               arg={'other': other_uid, 'agy': uid})
        assert page.evaluate('window.__navigationStream.readyState === EventSource.CLOSED')
        select_sdk(page, uid)
        page.wait_for_function('NativeSdkView.connected && NativeSdkView.running')
        expect(page.locator('.sdk-msgs')).to_contain_text('Agy running detached')
        expect(page.locator('#sdk-input')).to_have_value('未发送的切换草稿')
        assert page.evaluate('NativeSdkView.es !== window.__navigationStream')
        assert len(fixture.inputs('hold:detached')) == 1
        assert [event for event in fixture.events()
                if event['kind'] == 'launch' and '--input-format' in event['argv']] == native_launches
        assert not any(event['kind'] == 'signal' for event in fixture.events())
        if screenshots:
            page.screenshot(path=str(screenshots / 'agy-navigation-attached.png'), full_page=True)
        page.locator('#sdk-input').fill('')
        watch(page, uid)
        post(page, base, 'turn', {'uid': uid, 'request_id': held['request_id'], 'text': 'hold:detached'})
        post(page, base, 'turn', {'uid': uid, 'request_id': 'queued-once', 'text': 'queued after detach'})
        # Closing this document also closes every EventSource; the accepted turn must survive.
        page.goto(base, wait_until='domcontentloaded')
        page.wait_for_function('T.listLoaded')
        fixture.release('detached')
        select_sdk(page, uid)
        watch(page, uid)
        expect(page.locator('.sdk-msgs')).to_contain_text('finished detached')
        expect(page.locator('.sdk-msgs')).to_contain_text('Synthetic Agy reply: queued after detach')
        idle(page)
        assert len(fixture.inputs('hold:detached')) == len(fixture.inputs('queued after detach')) == 1
        assert fixture.inputs('queued after detach')[0]['pid'] == detached_pid
        assert all(row['sid'] == SID for row in fixture.inputs())

        print('Agy: native turn cancellation retains the same runtime', flush=True)
        interrupted_pid = check_startup_interrupt(page, fixture, uid, screenshots)

        # Cancellation failure or slow native completion never escalates to
        # process signals. A repeated click while pending is idempotent.
        for mode in ('reject', 'pending'):
            (fixture.root / 'interrupt-mode').write_text(mode)
            token = 'interrupt-' + mode
            send(page, 'hold:' + token)
            expect(page.locator('.sdk-msgs')).to_contain_text('Agy running ' + token)
            with page.expect_response(lambda response: '/api/native-sdk/interrupt' in response.url) as stopped:
                page.locator('#sdk-stop').click()
            if mode == 'reject':
                assert not stopped.value.ok and '原生接口拒绝 CancelCascadeInvocation' in stopped.value.text()
                expect(page.locator('#sdk-stop')).to_be_enabled()
                assert page.evaluate('!NativeSdkView.raw.cancel_requested')
            else:
                expect(page.locator('#sdk-composer .sdk-status')).to_have_text('停止已受理')
                expect(page.locator('#sdk-stop')).to_be_disabled()
                assert post(page, base, 'interrupt', {'uid': uid})['raw']['interrupted']
            # The former five-second SIGKILL deadline must no longer exist.
            page.wait_for_timeout(5500)
            assert page.evaluate('NativeSdkView.running')
            assert not any(event['kind'] == 'signal' for event in fixture.events())
            assert len([event for event in fixture.events()
                        if event['kind'] == 'cancel' and event['mode'] == mode]) == 1
            fixture.release(token)
            idle(page)
            assert page.evaluate('NativeSdkView.raw.cancel_requested === false')
            (fixture.root / 'interrupt-mode').unlink()
            send(page, 'after interrupt-' + mode)
            expect(page.locator('.sdk-msgs')).to_contain_text('Synthetic Agy reply: after interrupt-' + mode)
            idle(page)
            assert fixture.inputs('after interrupt-' + mode)[0]['pid'] == interrupted_pid

        print('Agy: unsupported responses, stderr redaction, independent writer rejection', flush=True)
        post(page, base, 'respond', {'uid': uid, 'key': 'not-a-native-request', 'result': 'approve'}, ok=False)
        send(page, '__ERROR__')
        idle(page)
        expect(page.locator('.sdk-msgs')).to_contain_text('synthetic native error')
        diagnostic = page.evaluate('window.__agySnapshot.raw.diagnostics')
        assert 'synthetic transport diagnostic' in diagnostic
        assert fixture.env['AGY_SDK_FAKE_KEY'] not in diagnostic and '[redacted]' in diagnostic
        # A native execution error after admission completes the send
        # (docs/native-sdk.md): no visible queue record, nothing to remove.
        page.wait_for_function("!(NativeSdkView.raw.input_queue||[]).some(row=>row.text==='__ERROR__')")
        send(page, 'continue after native error')
        expect(page.locator('.sdk-msgs')).to_contain_text('Synthetic Agy reply: continue after native error')
        idle(page)
        assert fixture.inputs('__ERROR__')[-1]['pid'] == fixture.inputs('continue after native error')[-1]['pid']
        assert len(fixture.inputs('__ERROR__')) == 1

        print('Agy: recovered stream with stale ERROR receipt is not a failed send', flush=True)
        for marker, conflict in [('__HISTORICAL_ERROR__', False), ('好，请在独立工作区修复审计发现的问题，完成复审与验证；不要重复执行已经完成的任务，并保留当前会话。', True), ('__UNRECOVERED_STREAM__', False), ('__HISTORICAL_WITH_CURRENT_ERROR__', False)]:
            send(page, marker)
            idle(page)
            # Native admission completes the send; the execution outcome stays
            # in runtime state, never as a failed/unknown queue record.
            page.wait_for_function("text=>!(NativeSdkView.raw.input_queue||[]).some(row=>row.text===text)", arg=marker)
            raw = page.evaluate('NativeSdkView.raw')
            assert raw['error_kind'] == ('uncertain' if conflict else 'turn'), raw['error']
            if conflict:
                expect(page.locator('.sdk-msgs')).to_contain_text('最终结果：所有指定检查通过')
                expect(page.locator('.native-sdk-pane .sdk-status')).to_have_text('结果待核对')
                expect(page.locator('.native-sdk-pane .sdk-status')).to_have_attribute('data-state', 'warning')
                assert not any(item.get('id', '').startswith('agy:error:') and item.get('content', '').startswith('agy_sdk_result_conflict:') for item in raw['items'])
                assert 'result.status=ERROR' in raw['diagnostics']
                if screenshots:
                    for width, theme in [(1440, 'dark'), (675, 'light')]:
                        page.set_viewport_size({'width':width,'height':900})
                        page.emulate_media(color_scheme=theme)
                        page.screenshot(path=str(screenshots/f'agy-result-conflict-{width}-{theme}.png'),full_page=True)
                    page.set_viewport_size({'width':1440,'height':900})
                    page.emulate_media(color_scheme='dark')
            assert len(fixture.inputs(marker)) == 1
            if not conflict:
                followup = 'continue after ' + marker
                send(page, followup)
                expect(page.locator('.sdk-msgs')).to_contain_text('Synthetic Agy reply: ' + followup)
                idle(page)
                assert fixture.inputs(marker)[-1]['pid'] == fixture.inputs(followup)[-1]['pid']
                assert len(fixture.inputs(marker)) == 1
            if conflict:
                send(page, 'after conflicting result')
                expect(page.locator('.sdk-msgs')).to_contain_text('Synthetic Agy reply: after conflicting result')
                idle(page)
                assert fixture.inputs(marker)[-1]['pid'] == fixture.inputs('after conflicting result')[-1]['pid']
                assert len(fixture.inputs(marker)) == 1
                print('Agy: completed native turn ignores proven earlier-turn ERROR and keeps its runtime', flush=True)
                receipt = send(page, '__HISTORICAL_ERROR__')
                expect(page.locator('.sdk-msgs')).to_contain_text('本轮完整回复：历史错误未污染本轮。')
                idle(page)
                raw = page.evaluate('NativeSdkView.raw')
                assert not raw.get('error'), raw.get('error')
                assert not any(row['request_id'] == receipt['request_id'] for row in raw['input_queue'])
                assert 'prior turn; current native response completed' in raw['diagnostics']
                assert fixture.inputs(marker)[-1]['pid'] == fixture.inputs('__HISTORICAL_ERROR__')[-1]['pid']
                if screenshots:
                    for width, theme in [(1440, 'dark'), (675, 'light')]:
                        page.set_viewport_size({'width':width,'height':900})
                        page.emulate_media(color_scheme=theme)
                        page.screenshot(path=str(screenshots/f'agy-historical-result-{width}-{theme}.png'),full_page=True)
                    page.set_viewport_size({'width':1440,'height':900})
                    page.emulate_media(color_scheme='dark')
                send(page, 'next round after historical error')
                expect(page.locator('.sdk-msgs')).to_contain_text('Synthetic Agy reply: next round after historical error')
                idle(page)
                assert fixture.inputs(marker)[-1]['pid'] == fixture.inputs('next round after historical error')[-1]['pid']
        blocked_input, warm_input = check_writer_admission(page, fixture, screenshots)

        created = create_and_send(page, fixture)
        page.reload(wait_until='domcontentloaded')
        page.wait_for_function('T.listLoaded')
        select_sdk(page, created['uid'])
        expect(page.locator('#sdk-input')).to_have_value('')
        expect(page.locator('.sdk-msgs')).to_contain_text('Synthetic Agy reply: created native conversation')
        # Shared SessionDock attachments work even without native image content.
        watch(page, created['uid'])
        page.locator('#sdk-add').click()
        with page.expect_file_chooser() as chooser:
            page.locator('#sdk-attach-menu [data-attach=file]').click()
        chooser.value.set_files({'name': 'agy-attachment.png', 'mimeType': 'image/png', 'buffer': base64.b64decode(PNG)})
        expect(page.locator('#sdk-compose-items')).to_contain_text('agy-attachment.png')
        expect(page.locator('#native-media-note')).to_have_count(0)
        send(page, 'shared attachment through SDK')
        expect(page.locator('.sdk-msgs')).to_contain_text('Synthetic Agy reply: shared attachment through SDK')
        idle(page)
        expect(page.locator('#sdk-compose-items .draft-card')).to_have_count(0)
        assert list(fixture.work.rglob('agy-attachment.png')), 'shared upload was not published'
        assert any('agy-attachment.png' in row['text'] for row in fixture.inputs())
        assert not list((fixture.root / 'host').glob('sessiondock-*.json')), 'SDK must not create a PTY'
        if screenshots:
            screenshots.mkdir(parents=True, exist_ok=True)
            for width in (1280, 390, 320):
                resize_sdk(page,page.evaluate('S.sel'),width)
                expect(page.locator('#sdk-input')).to_be_visible()
                for theme in ('light', 'dark'):
                    page.emulate_media(color_scheme=theme)
                    assert_inline_usage(page)
                    expect(page.locator('#native-media-note')).to_have_count(0)
                    page.screenshot(path=str(screenshots / f'agy-sdk-{width}-{theme}.png'), full_page=True)
                    assert_usage_outside_menu(page)
                    if page.locator('#sdk-more').is_visible():
                        page.locator('#sdk-more').click()
                        page.screenshot(path=str(screenshots / f'agy-sdk-settings-{width}-{theme}.png'), full_page=True)
                        close_more(page)
        assert not errors, errors
        return blocked_input, warm_input
    except Exception:
        if screenshots:page.screenshot(path=str(screenshots/'agy-failure.png'),full_page=True)
        raise
    finally:
        context.close()


def exercise_rewind_echo(browser, base, fixture, screenshots, width=1280):
    sid = 'a6400000-0000-4000-8000-000000000064' if width >= 720 else 'a6400000-0000-4000-8000-000000000065'
    title = 'Agy rewind echo'
    fixture.seed(sid)
    with sqlite3.connect(fixture.native / 'conversation_summaries.db') as db:
        db.execute('UPDATE conversation_summaries SET title=? WHERE conversation_id=?', (title, sid))
    with sqlite3.connect(fixture.native / 'conversations' / f'{sid}.db') as db:
        db.execute('CREATE TABLE steps (idx INTEGER PRIMARY KEY,step_type INTEGER,status INTEGER,step_format INTEGER,step_payload BLOB,metadata BLOB)')
        db.executemany('INSERT INTO steps (idx,step_type,status) VALUES (?,?,3)', [(0, 14), (1, 1)])
    (fixture.root / 'native-echo-store').touch()
    (fixture.root / 'rewind-reply-delay').unlink(missing_ok=True)
    for gate in ('rewind-reply', 'rewind-reply-db'):
        (fixture.root / 'release' / gate).unlink(missing_ok=True)
    fixture.release('rewind-echo')
    prompt = '/swarm hold:rewind-echo'
    abandoned = '这条旧消息已回退'
    theme = 'dark' if width < 720 else 'light'
    context = browser.new_context(viewport={'width': width, 'height': 900}, color_scheme=theme,
                                  service_workers='block')
    try:
        page = context.new_page()
        page.goto(base, wait_until='domcontentloaded')
        page.wait_for_function('T.listLoaded')
        row = page.locator('#side .item[data-uid]').filter(has=page.locator(f'a[href*="{sid}"]'))
        uid = row.get_attribute('data-uid', timeout=20000)
        select_sdk(page, uid)
        watch(page, uid)
        history = page.locator('.sdk-history')
        live = page.locator('.sdk-live')
        composer = page.locator('#sdk-input')
        send(page, prompt)
        idle(page)
        send(page, abandoned)
        idle(page)
        old = history.locator('.msg[data-role="user"]').filter(has_text=abandoned)
        expect(old).to_be_visible(timeout=20000)
        if screenshots and width == 1280:
            page.screenshot(path=str(screenshots / 'agy-rewind-before.png'), full_page=True)
        revert = old.get_by_role('button', name='回退到此处之前', exact=True)
        confirm = page.locator('dialog.app-popup[open][data-popup-type="confirm"]')
        rejection = fixture.root / 'reject-rewind'
        rejection.touch()
        revert.click()
        with page.expect_response('**/api/native-sdk/revert') as rejected:
            confirm.get_by_role('button', name='回退', exact=True).click()
        assert not rejected.value.ok, rejected.value.text()
        alert = page.get_by_role('dialog', name='回退失败')
        expect(alert).to_contain_text('原生拒绝回退测试')
        expect(old).to_be_visible()
        expect(composer).to_have_value('')
        expect(page.locator('.sdk-operation-records li').filter(has_text='回退完成')).to_have_count(0)
        assert not any(row['kind'] == 'revert' and row['sid'] == sid for row in fixture.events())
        if screenshots:
            page.screenshot(path=str(screenshots / f'agy-rewind-failed-{width}-{theme}.png'), full_page=True)
        alert.get_by_role('button', name='知道了').click()
        expect(alert).to_be_hidden()
        rejection.unlink()
        # Keep serving the pre-revert checkpoint after the real native ACK.
        # Disable the ordinary idle poll so only rewind's own reads can catch up.
        cursor = page.evaluate('''uid => {
            S.lastSync = Date.now() + 60000;
            const entry = cache.get(uid);
            return {start: entry.end, head: entry.version.head, anchor: entry.anchor, window: 1};
        }''', uid)
        history_url = '/api/messages/' + quote(uid, safe='')
        stale = page.request.get(base + history_url, params=cursor)
        assert stale.ok and not stale.json()['reset'], stale.text()
        checkpoint = re.compile(re.escape(history_url) + r'\?')
        stale_reads = []

        def old_history(route):
            stale_reads.append(route.request.url)
            route.fulfill(response=stale)

        page.route(checkpoint, old_history)
        existing = '保留已有草稿' if width >= 720 else '/revert'
        composer.fill(existing)
        page.evaluate('''text => {
            window.__agyPrematureRestore = null;
            function observe() {
                const input = document.querySelector('#sdk-input');
                const messages = document.querySelector('.sdk-msgs');
                if (input?.value.includes(text)) {
                    window.__agyPrematureRestore = messages?.textContent.includes(text);
                    return;
                }
                requestAnimationFrame(observe);
            }
            requestAnimationFrame(observe);
        }''', abandoned)
        if width >= 720:
            revert.click()
            submit = confirm.get_by_role('button', name='回退', exact=True)
        else:
            page.locator('#sdk-send').click()
            page.get_by_role('combobox', name='回退消息').select_option(label=abandoned)
            submit = page.get_by_role('dialog', name='回退对话').get_by_role('button', name='回退', exact=True)
        with page.expect_response('**/api/native-sdk/revert') as reverted:
            submit.click()
        assert reverted.value.ok, reverted.value.text()
        page.wait_for_function('''() => window.__agyPrematureRestore !== null ||
            document.querySelector('.sdk-input-feedback').textContent.includes('正在同步对话历史')''')
        assert page.evaluate('window.__agyPrematureRestore') is None, 'the input returned while history was stale'
        expect(page.locator('.sdk-input-feedback').first).to_have_text('已回退，正在同步对话历史。')
        expect(old).to_be_visible()
        expect(composer).to_have_value(existing)
        if screenshots:
            page.screenshot(path=str(screenshots / f'agy-rewind-sync-{width}-{theme}.png'), full_page=True)
        if width >= 720:
            existing += '和同步期间的编辑'
            composer.fill(existing)
        with page.expect_response(lambda res: checkpoint.search(res.url) and res.ok, timeout=4000):
            pass
        assert len(stale_reads) >= 2, stale_reads
        page.unroute(checkpoint)
        restored = f'{existing}\n\n{abandoned}' if width >= 720 else abandoned
        expect(composer).to_have_value(restored, timeout=4000)
        page.wait_for_function('window.__agyPrematureRestore !== null')
        assert not page.evaluate('window.__agyPrematureRestore')
        page.evaluate('S.lastSync = Date.now()')
        expect(old).to_have_count(0)
        expect(live).not_to_contain_text(abandoned)
        footer = page.locator('#sdk-composer .sdk-status-row')
        status = footer.locator('.sdk-status')
        operation = page.locator('.sdk-msgs .sdk-operation-log').filter(has_text='回退完成')
        following_input = history.locator(
            '.sdk-operation-records:has-text("回退完成") + .msg[data-role="user"]'
        )
        background = footer.get_by_role('button', name='后台任务 2', exact=True)
        expect(status.get_by_role('status')).to_have_text('就绪')
        expect(status).to_have_attribute('data-state', 'ready')
        expect(footer).not_to_contain_text('回退完成')
        expect(operation).to_contain_text('操作记录')
        expect(operation).to_be_in_viewport()
        operation.click()
        expect(page.locator('.sdk-operation-records ol li time')).to_be_visible()
        operation.click()
        expect(background).to_be_in_viewport()
        if screenshots:
            page.screenshot(path=str(screenshots / f'agy-rewind-log-{width}-{theme}.png'), full_page=True)
        background.click()
        expect(page.get_by_role('dialog', name='后台任务')).to_contain_text('核对报告')
        page.keyboard.press('Escape')
        expect(operation).to_be_visible()
        # Repeat a message already present in retained history. The new
        # delivery must use the reused index, even when Agy generates its own
        # clientMessageId in SQLite and omits the stream echo.
        (fixture.root / 'rewind-reply-delay').touch()
        receipt = send(page, prompt)
        expect(operation).to_have_count(1)
        old_reply = history.locator('.msg[data-role="assistant"]').filter(has_text=abandoned)
        new_reply = history.locator('.msg[data-role="assistant"]').filter(has_text='回退后的新回复。')
        users = history.locator('.msg[data-role="user"]').filter(has_text=prompt)
        expect(users).to_have_count(2, timeout=20000)
        expect(following_input).to_contain_text(prompt)
        assert following_input.evaluate('(node, last) => node === last', users.last.element_handle())
        page.wait_for_function('''id => window.__agySnapshot?.raw?.items.some(
            item => item.request_id === id && item.role === 'user' && item.native_echo)''',
            arg=receipt['request_id'])
        expect(live.locator('.msg[data-role="user"]').filter(has_text=prompt)).to_have_count(0)
        # Cross a history poll with the new user step and the old reply still
        # in both SQLite and JSONL.
        page.wait_for_timeout(2200)
        assert any(event['kind'] == 'rewind-reply-pending' and event['sid'] == sid for event in fixture.events())
        expect(old_reply).to_have_count(0)
        expect(live).not_to_contain_text(abandoned)
        expect(new_reply).to_have_count(0)
        if screenshots:
            page.locator('.sdk-msgs').evaluate('box => box.scrollTop = box.scrollHeight')
            page.screenshot(path=str(screenshots / f'agy-rewind-pending-{width}-{theme}.png'), full_page=True)
        fixture.release('rewind-reply-db')
        # The replacement in SQLite now has a new creation time while JSONL
        # still has only the old line.
        page.wait_for_timeout(2200)
        assert any(event['kind'] == 'rewind-reply-in-db' and event['sid'] == sid for event in fixture.events())
        expect(old_reply).to_have_count(0)
        expect(new_reply).to_have_count(0)
        fixture.release('rewind-reply')
        idle(page)
        expect(new_reply).to_have_count(1, timeout=20000)
        assert new_reply.evaluate('(reply, user) => !!(user.compareDocumentPosition(reply) & Node.DOCUMENT_POSITION_FOLLOWING)',
                                  users.last.element_handle())
        assert not page.evaluate('''([id, abandoned]) => window.__agySnapshots.some(
            ({raw}) => raw.items.some(item => item.request_id === id &&
                item.role === 'assistant' && item.content.includes(abandoned)))''',
            [receipt['request_id'], abandoned]), 'bridge hydrated the abandoned reply'
        expect(following_input).to_contain_text(prompt)
        if screenshots:
            operation.click()
            expect(operation.locator('..').locator('li')).to_contain_text('回退完成')
            page.screenshot(path=str(screenshots / f'agy-rewind-after-{width}-{theme}.png'), full_page=True)
        items = page.evaluate('''id => window.__agySnapshot.raw.items.filter(
            item => item.request_id === id)''', receipt['request_id'])
        item = next(item for item in items if item['role'] == 'user')
        assert item.get('native_echo') is True, ('the bridge left the persisted input unbound', item)
        assert [item['role'] for item in items] == ['user', 'assistant']
        assert item['native']['step_index'] == next(
            row['first_removed'] for row in fixture.events() if row['kind'] == 'revert' and row['sid'] == sid)
        expect(live.locator('.msg[data-role="user"]')).to_have_count(0)
        expect(page.locator('.sdk-msgs')).not_to_contain_text(abandoned)
        expect(composer).to_have_value('')
        with sqlite3.connect(fixture.root / 'state/native-sdk-inputs.sqlite') as db:
            stored, = db.execute('SELECT row FROM inputs WHERE id=?', (receipt['queue_id'],)).fetchone()
        assert json.loads(stored)['consumption'] == 'observed'
        assert len({row['pid'] for row in fixture.inputs() if row['sid'] == sid}) == 1
        assert len([row for row in fixture.inputs(prompt) if row['sid'] == sid]) == 2
        page.reload(wait_until='domcontentloaded')
        page.wait_for_function('T.listLoaded')
        if width < 720:
            expect(composer).to_be_visible()
        else:
            select_sdk(page, uid)
        expect(history.locator('.msg[data-role="user"]').filter(has_text=prompt)).to_have_count(2)
        expect(live.locator('.msg[data-role="user"]')).to_have_count(0)
        expect(operation).to_have_count(1)
        expect(following_input).to_contain_text(prompt)
        if screenshots:
            operation.scroll_into_view_if_needed()
            page.screenshot(path=str(screenshots / f'agy-rewind-reloaded-{width}-{theme}.png'), full_page=True)
        if width == 1280:
            # Tabs opened on an older release have timestamp-only receipts.
            page.evaluate('''() => {
                const key = 'sessiondock.sdkOperationLogs';
                const logs = JSON.parse(sessionStorage.getItem(key));
                for (const [, entries] of logs) for (const entry of entries) {
                    delete entry.after;
                    entry.at = Date.parse('2026-10-18T00:00:30Z');
                }
                sessionStorage.setItem(key, JSON.stringify(logs));
            }''')
            page.reload(wait_until='domcontentloaded')
            page.wait_for_function('T.listLoaded')
            select_sdk(page, uid)
            expect(following_input).to_contain_text(prompt)
        exercise_foreground_rewind(page, fixture, uid, screenshots, width, theme)
        print('Agy: rewind, reused stdin step, history join and reload verified', flush=True)
    finally:
        context.close()


def exercise_foreground_rewind(page, fixture, uid, screenshots, width, theme):
    mode = fixture.root / 'interrupt-mode'
    status = fixture.root / 'foreground-status'
    held = 'hold:rewind-foreground'
    release = fixture.root / 'release' / 'rewind-foreground'
    release.unlink(missing_ok=True)
    mode.write_text('hold-result')
    status.write_text('RUNNING')
    try:
        composer = page.locator('#sdk-input')
        messages = page.locator('.sdk-msgs')
        feedback = page.locator('.sdk-input-feedback').first
        logs = page.locator('.sdk-operation-records li').filter(has_text='回退完成')
        completed_before = logs.count()
        message = messages.locator('.msg[data-role="user"]').filter(has_text=held)
        revert = message.get_by_role('button', name='回退到此处之前', exact=True)
        stop = page.locator('#sdk-stop')
        foreground = send(page, held)['request_id']
        expect(message).to_have_count(1)
        page.wait_for_function('''() => NativeSdkView.raw.items.some(item => item.native_echo &&
            item.content === 'hold:rewind-foreground')''')
        with page.expect_response('**/api/native-sdk/interrupt') as stopped:
            stop.click()
        assert stopped.value.json()['interrupted']
        status.write_text('IDLE,RUNNING,IDLE')
        revert.click()
        alert = page.get_by_role('dialog', name='暂时无法回退')
        expect(alert).to_contain_text('前台空闲')
        alert.get_by_role('button', name='知道了').click()
        expect(composer).to_have_value('')
        status.write_text('IDLE')
        page.wait_for_function('''() => NativeSdkView.raw.running && NativeSdkView.raw.foreground_idle
            && NativeSdkView.raw.foreground_cancelled''', timeout=12000)
        assert not release.exists()
        expect(revert).not_to_have_attribute('aria-description', re.compile('.+'))
        fork = message.get_by_role('button', name='从此处之前分支', exact=True)
        expect(fork).to_have_attribute('aria-description', re.compile('等待回合结束回执'))
        if screenshots:
            page.screenshot(path=str(screenshots / f'agy-foreground-ready-{width}-{theme}.png'), full_page=True)
        confirm = page.locator('dialog.app-popup[open][data-popup-type="confirm"]')
        if width >= 720:
            revert.click()

            def run_again_before_rpc(route):
                status.write_text('IDLE,RUNNING,IDLE')
                route.continue_()

            page.route('**/api/native-sdk/revert', run_again_before_rpc, times=1)
            with page.expect_response('**/api/native-sdk/revert') as busy:
                confirm.get_by_role('button', name='回退', exact=True).click()
            assert busy.value.status == 409 and busy.value.json()['code'] == 'agy_sdk_history_busy', busy.value.text()
            expect(alert).to_be_visible()
            expect(message).to_have_count(1)
            expect(composer).to_have_value('')
            alert.get_by_role('button', name='知道了').click()
            status.write_text('IDLE')
            page.wait_for_function('NativeSdkView.raw.revert_foreground === true', timeout=12000)
        if width < 720:
            composer.fill('/revert')
            page.locator('#sdk-send').click()
            page.get_by_role('combobox', name='回退消息').select_option(label=held)
            modal = page.get_by_role('dialog', name='回退对话')
        else:
            revert.click()
            modal = confirm
        held_requests = []
        page.route('**/api/native-sdk/revert', lambda route: held_requests.append(route), times=1)
        with page.expect_response('**/api/native-sdk/revert') as reverted:
            modal.get_by_role('button', name='回退', exact=True).click()
            expect(feedback).to_have_text('正在回退对话…')
            if screenshots:
                page.screenshot(path=str(screenshots / f'agy-foreground-request-{width}-{theme}.png'), full_page=True)
            held_requests.pop().continue_()
        assert reverted.value.ok and reverted.value.json()['reverted'], reverted.value.text()
        sid = reverted.value.json()['session_id']
        binding = json.loads((fixture.root / 'state' / 'sdk-adapters' / 'agy' / f'{sid}.json').read_text())
        assert binding['turn']['rewound_foreground'] == foreground
        assert binding['steers'] == []
        expect(message).to_have_count(0)
        expect(composer).to_have_value(held)
        expect(logs).to_have_count(completed_before + 1)
        assert page.evaluate('NativeSdkView.raw.running && NativeSdkView.raw.foreground_idle')
        assert not release.exists()
        if screenshots:
            page.screenshot(path=str(screenshots / f'agy-foreground-reverted-{width}-{theme}.png'), full_page=True)
        page.reload(wait_until='domcontentloaded')
        expect(composer).to_have_value(held)
        expect(message).to_have_count(0)
        watch(page, uid)
        pid = fixture.inputs(held)[-1]['pid']
        fixture.release('rewind-foreground')
        page.wait_for_function('NativeSdkView.connected && !NativeSdkView.raw.running')
        expect(messages).not_to_contain_text('已回退的迟到正文')
        expect(composer).to_have_value(held)
        send(page, '继续使用同一个 Agy 实例')
        idle(page)
        expect(messages).to_contain_text('Synthetic Agy reply: 继续使用同一个 Agy 实例')
        assert fixture.inputs('继续使用同一个 Agy 实例')[-1]['pid'] == pid
        assert not [row for row in fixture.events() if row['kind'] == 'signal' and row['pid'] == pid]
    finally:
        mode.unlink(missing_ok=True)
        status.unlink(missing_ok=True)


def diagnostic_events(fixture):
    """Read the real service's persisted trace after its normal shutdown flush."""
    records = [json.loads(line)
               for path in sorted((fixture.root / 'state/runtime-logs').glob('*.jsonl'))
               for line in path.read_text().splitlines()]
    return [row for row in records if row.get('event', '').startswith(('agy.sdk.', 'native_sdk.input_'))]


def check_diagnostic_logs(fixture, events):
    assert events, 'SDK diagnostics were not persisted'
    assert all(row.get('aggregation') == 'none' and 'repeat_count' not in row for row in events)
    encoded = json.dumps(events, ensure_ascii=False)
    for private in (fixture.env['AGY_SDK_FAKE_KEY'], '__UNRECOVERED_STREAM__',
                    '最终结果：所有指定检查通过', '历史错误未污染本轮', 'synthetic native error',
                    'The stream was interrupted. Please continue the task you were working on.'):
        assert private not in encoded, f'private native content escaped into metadata logs: {private}'
    results = [row for row in events if row['event'] == 'agy.sdk.result']
    for conflict, reason in [(True, 'recovered_response_with_stale_error'),
                             (False, 'missing_final_response')]:
        matches = [row for row in results if row['evidence']['reason'] == reason]
        assert matches, (reason, results)
        result = matches[0]
        delivery = result['delivery_id']
        trace = [row for row in events if row.get('delivery_id') == delivery]
        assert result['conflict'] == conflict and result['status'] == 'ERROR', result
        evidence = result['evidence']
        assert evidence['user_step'] < evidence['error_steps'][0] <= evidence['last_step'], evidence
        assert result['response_bytes'] > 0 and result['stdout_offset'] > 0
        assert result['native_pid'] != result['pid'], 'native PID was overwritten by the service logger'
        assert any(row['pid'] == result['native_pid'] for row in fixture.inputs())
        assert any(row['event'] == 'agy.sdk.input_written' and row['native_pid'] == result['native_pid'] for row in trace)
        assert any(row['event'] == 'agy.sdk.write_receipt' and row['written'] and not row['reused'] for row in trace)
        assert any(row['event'] == 'agy.sdk.step' and row['kind'] == 'user_input' for row in trace)
        finished = next(row for row in trace if row['event'] == 'agy.sdk.turn_finished')
        assert finished['runtime_retained'], finished
        # The send completes on native admission; the ERROR is a runtime outcome.
        transition = next(row for row in trace if row['event'] == 'native_sdk.input_transition' and row['to'] == 'completed')
        assert transition['attempts'] == 0
        assert not any(row['event'] == 'native_sdk.input_transition' and row['to'] in ('unknown', 'failed') for row in trace), trace
        assert transition['request_id'] and transition['uid'] and transition['source'] == 'agy'
        assert all(row['runtime_id'] == result['runtime_id'] for row in trace if 'runtime_id' in row)
        if conflict:
            assert evidence['response_suffix_matches'] and evidence['final_response_bytes'] > 0
            assert evidence['last_step'] > evidence['error_steps'][-1]
        assert not any(row['event'] in ('agy.sdk.interrupt', 'agy.sdk.terminate',
                                       'agy.sdk.kill_requested', 'agy.sdk.kill_signal') for row in trace)
    assert any(row['status'] == 'SUCCESS' for row in results), 'normal result tracing missing'
    inherited = next(row for row in results if row['evidence']['reason'] == 'historical_error_after_completed_response')
    assert inherited['status'] == 'ERROR' and inherited['effective_status'] == 'SUCCESS'
    assert inherited['historical_error'] and not inherited['conflict']
    assert inherited['evidence']['error_steps'] == []
    assert inherited['evidence']['prior_error_step'] < inherited['evidence']['user_step'] < inherited['evidence']['last_step']
    assert any(row['event'] == 'native_sdk.input_transition' and row['delivery_id'] == inherited['delivery_id']
               and row['to'] == 'completed' and row['consumption'] == 'observed' for row in events)
    assert any(row['evidence']['reason'] == 'missing_native_error' and row['effective_status'] == 'ERROR' for row in results)
    assert any(row['evidence']['reason'] == 'different_current_error' and row['effective_status'] == 'ERROR' for row in results)
    assert any(row['event'] == 'agy.sdk.interrupt' and row['sent']
               and row['method'] == 'CancelCascadeInvocation'
               and row['kill_background_tasks'] is False for row in events)
    cancel_pid = fixture.inputs('hold:interrupt-before-input')[0]['pid']
    cancel = next(row for row in events if row['event'] == 'agy.sdk.interrupt'
                  and row['native_pid'] == cancel_pid)
    assert any(row['event'] == 'agy.sdk.step' and row['kind'] == 'user_input'
               and row['delivery_id'] == cancel['delivery_id']
               and row['stdout_offset'] <= cancel['stdout_offset'] for row in events)
    assert not any(row['event'] in ('agy.sdk.kill_requested', 'agy.sdk.kill_signal')
                   and row.get('native_pid') == cancel_pid for row in events), 'turn cancellation killed the runtime'
    print('Agy: persisted request/delivery/runtime/step/result/queue trace and metadata-only logging verified', flush=True)


def check_writer_logs(events, blocked_input, warm_input):
    conflicts = [row for row in events if row['event'] == 'agy.sdk.writer_conflict']
    assert conflicts and all(row['holder_pid'] == 424242 for row in conflicts), conflicts
    for delivery, available, finish in [(blocked_input, False, 'native_sdk.input_transition'),
                                         (warm_input, True, 'agy.sdk.input_written')]:
        def index(event, state=None):
            return next(i for i, row in enumerate(events) if row['event'] == event
                        and row.get('delivery_id') == delivery
                        and (state is None or row['to'] == state))

        queued = index('native_sdk.input_transition', 'queued')
        sending = index('native_sdk.input_transition', 'sending')
        finished = index(finish, None if available else 'failed')
        checks = [(i, row) for i, row in enumerate(events[queued:finished], queued)
                  if row['event'] == 'agy.sdk.writer_check' and row['session_id'] == SID]
        assert len(checks) == 1 and sending < checks[0][0] < finished, checks
        assert checks[0][1]['available'] is available, checks
    assert not any(row['event'] == 'agy.sdk.turn_started' and row['delivery_id'] == blocked_input
                   for row in events)
    print('Agy: one writer check per warm send, explicit occupancy failure and same-process recovery verified', flush=True)


def assert_swarm_mobile_layout(dialog, viewport):
    assert dialog.bounding_box() == {'x': 0, 'y': 0, **viewport}
    toolbar = dialog.locator('.agy-swarm-header')
    toolbar_rect = toolbar.bounding_box()
    assert toolbar_rect['height'] <= 45
    for control in (toolbar.get_by_role('heading', name='Swarm 看板'),
                    toolbar.get_by_role('combobox', name='筛选成员'),
                    toolbar.get_by_role('button', name='关闭')):
        rect = control.bounding_box()
        assert abs(rect['y'] + rect['height'] / 2 - toolbar_rect['height'] / 2) <= 1
    expect(toolbar.locator('p')).to_be_hidden()
    feed = dialog.get_by_role('region', name=re.compile(r'^帖子'))
    expect(feed.locator('#agy-swarm-posts')).to_be_hidden()
    feed_rect = feed.bounding_box()
    assert feed_rect['width'] == viewport['width'] and feed_rect['y'] == toolbar_rect['height']


def exercise_swarm_board(browser, base, fixture, screenshots, surface):
    board_path = fixture.native / 'brain' / SID / '.system_generated/swarm'
    board_path.mkdir(exist_ok=True)
    anchor = board_path / 'swarm.json'
    roster = board_path / 'members.json'
    feed = board_path / 'board.jsonl'
    anchor.unlink(missing_ok=True)
    members = {'coordinator': {'conversation_id': SID, 'role': 'coordinator',
                               'phase': 'RUNNING', 'model': MODEL},
               'docs': {'role': 'worker', 'phase': 'WAITING', 'model': MODEL},
               'verifier': {'role': 'verifier', 'phase': 'STARTING', 'model': MODEL}}
    first = {'seq': 1, 'agent': 'coordinator', 'time': '2026-12-04T10:02:00Z',
             'text': '## 本轮任务\n\n@docs 核对 SDK 入口文档。@verifier 检查节点与 Hub 的行为。'}
    second = {'seq': 2, 'agent': 'docs', 'time': '2026-12-04T10:03:00Z',
              'text': '已核对 [SDK 文档](https://example.invalid/sdk) 和 `--swarm-only` 的用法。\n\n'
                      '```text\nnode：成员及帖子均可读取\nhub：同一看板经节点代理读取\n```'}
    third = {'seq': 3, 'agent': 'verifier', 'time': '2026-12-04T10:04:00Z',
             'text': '**验证完成**。节点和 Hub 显示同一批原生帖子。\n\n'
                     '- 草稿在关闭看板后仍可继续编辑。\n- 停止协调会话后仍可查看成员和帖子。\n\n'
                     '补充检查了任务执行期间的刷新。成员状态和帖子分别更新，第一轮核对时可以停留在旧帖子阅读。'
                     '等验证者发来结果，再往下查看结论。窄屏时也测试了草稿区与看板来回切换。'}
    new_posts = [
        {'seq': 4, 'agent': 'coordinator', 'time': '2026-12-04T10:05:00Z', 'text': '请 @docs 补充窄屏的操作说明。'},
        {'seq': 5, 'agent': 'docs', 'time': '2026-12-04T10:06:00Z', 'text': '已补充窄屏筛选与键盘操作说明。'},
    ]
    post_count = 3
    docs_count = 1
    title = 'SDK 文档和入口验收'
    task = '/swarm 让成员核对 SDK 文档，并由验证者验收。'
    css_value = '(node, prop) => getComputedStyle(node).getPropertyValue(prop)'
    for index, (width, theme) in enumerate(((1280, 'light'), (1280, 'dark'), (390, 'light'), (390, 'dark'))):
        mobile = width <= 720
        viewport = {'width': width, 'height': 560 if mobile else 900}
        context = browser.new_context(viewport=viewport, color_scheme=theme, is_mobile=mobile, has_touch=mobile,
                                      service_workers='block', permissions=['local-network-access'])
        try:
            page = context.new_page()
            page.goto(base, wait_until='domcontentloaded')
            page.wait_for_function('T.listLoaded')
            select_sdk(page, connected=False)
            request_count = len(fixture.inputs())
            composer = page.locator('#sdk-input')
            composer.fill('准备保留的会话草稿')
            prose = page.locator('.sdk-msgs .mb p').first
            expect(prose).to_be_visible()
            if screenshots and surface == 'node' and index in (0, 3):
                page.screenshot(path=screenshots / f'agy-session-{width}-{theme}.png')
            if mobile:
                page.locator('#sdk-more').tap()
                actions = page.locator('#sdk-more-menu')
            else:
                actions = page.locator('.sdk-pickers')
            actions.get_by_role('button', name='Swarm 看板', exact=True).click()
            dialog = page.get_by_role('dialog', name='Swarm 看板')
            expect(dialog).to_be_visible()
            heading = dialog.get_by_role('heading', name='Swarm 看板')
            close = dialog.get_by_role('button', name='关闭')
            member_panel = dialog.get_by_role('region', name='成员')
            all_members = member_panel.get_by_role('button', name='全部成员', exact=True)
            docs_member = member_panel.get_by_role('button', name=re.compile(r'^@docs\b'))
            picker = dialog.get_by_role('combobox', name='筛选成员')
            posts = dialog.get_by_role('article')
            authors = posts.locator('.message-header strong')
            for element, reference, properties in (
                (heading, page.locator('#settings-title'), ('font-family', 'font-size', 'line-height')),
                (close, page.locator('#settings-dialog .modal-close'), ('border-radius', 'background-color')),
            ):
                for prop in properties:
                    expect(element).to_have_css(prop, reference.evaluate(css_value, prop))
            expect(close).to_have_text('×')
            if index == 0:
                expect(dialog).to_contain_text('当前会话还没有 Swarm 看板')
                expect(member_panel).to_be_hidden()
                if screenshots:
                    page.screenshot(path=screenshots / f'agy-swarm-{surface}-empty.png')
                roster.write_text(json.dumps({'title': title, 'members': {}}))
                feed.write_text('')
                anchor.write_text(json.dumps({'version': 1, 'backend': 'local', 'swarm_id': SID}))
                expect(dialog.get_by_text('暂无帖子')).to_be_visible()
                expect(member_panel).to_be_hidden()
                if screenshots:
                    page.screenshot(path=screenshots / f'agy-swarm-{surface}-no-posts.png')
                roster.write_text(json.dumps({'title': title, 'members': members}))
                feed.write_text('\n'.join(map(json.dumps, (first, second, third))))
                expect(posts).to_have_count(2)
                expect(dialog).not_to_contain_text('验证完成')
                with feed.open('a') as file:
                    file.write('\n')
                expect(posts.last).to_contain_text('验证完成')
            expect(dialog).to_contain_text(title)
            feed_rect = dialog.get_by_role('region', name='帖子').bounding_box()
            if mobile:
                expect(member_panel).to_be_hidden()
                expect(picker).to_be_visible()
                expect(picker).to_have_value('')
                expect(picker.locator('option')).to_have_count(len(members) + 1)
                assert_swarm_mobile_layout(dialog, viewport)
            else:
                expect(picker).to_be_hidden()
                expect(member_panel.get_by_role('listitem')).to_have_count(len(members))
                expect(all_members).to_have_attribute('aria-pressed', 'true')
                expect(docs_member).to_have_attribute('aria-pressed', 'false')
                expect(member_panel).to_contain_text('等待中')
                expect(member_panel).to_contain_text(MODEL)
                roster_rect = member_panel.bounding_box()
                assert roster_rect['x'] + roster_rect['width'] <= feed_rect['x'] + 1
            expect(posts).to_have_count(post_count)
            expect(posts.first.get_by_role('heading', name='本轮任务')).to_be_visible()
            expect(posts.nth(1).get_by_role('link', name='SDK 文档')).to_be_visible()
            expect(posts.nth(1).locator('pre')).to_have_css('white-space', 'pre-wrap')
            for prop in ('font-family', 'font-size', 'line-height', 'white-space'):
                expect(posts.first.locator('p')).to_have_css(prop, prose.evaluate(css_value, prop))
            scroll = dialog.locator('.agy-swarm-posts')
            if mobile:
                page.mouse.move(width / 2, viewport['height'] / 2)
                page.mouse.wheel(0, -1000)
                expect(scroll).to_have_js_property('scrollTop', 0)
                expect(posts.first).to_be_in_viewport()
                assert scroll.evaluate('node => node.scrollHeight > node.clientHeight')
            if screenshots:
                page.screenshot(path=screenshots / f'agy-swarm-{surface}-{width}-{theme}.png')
            dialog_top = dialog.bounding_box()['y']
            if mobile:
                picker.select_option('docs')
                expect(picker).to_have_value('docs')
            else:
                if theme == 'dark':
                    docs_member.press('Space')
                else:
                    docs_member.click()
                expect(docs_member).to_have_attribute('aria-pressed', 'true')
                expect(all_members).to_have_attribute('aria-pressed', 'false')
                expect(dialog.get_by_role('heading', name='帖子 · @docs')).to_be_visible()
            expect(authors).to_have_text(['@docs'] * docs_count)
            assert abs(dialog.bounding_box()['y'] - dialog_top) <= 1
            if index == 0:
                members['monitor'] = {'role': 'monitor', 'phase': 'WAITING', 'model': MODEL}
                members['docs']['phase'] = 'STOPPED'
                roster.write_text(json.dumps({'title': title, 'members': members}))
                with feed.open('a') as file:
                    for entry in new_posts:
                        file.write(json.dumps(entry) + '\n')
                post_count += len(new_posts)
                docs_count += 1
                expect(docs_member).to_contain_text('已停止')
                expect(docs_member).to_have_attribute('aria-pressed', 'true')
                expect(docs_member).to_be_focused()
                expect(authors).to_have_text(['@docs'] * docs_count)
                expect(posts.last).to_contain_text('已补充窄屏筛选与键盘操作说明。')
            if screenshots:
                page.screenshot(path=screenshots / f'agy-swarm-{surface}-{width}-{theme}-filtered.png')
            if index == 2:
                landscape = {'width': 844, 'height': 390}
                page.set_viewport_size(landscape)
                expect(picker).to_have_value('docs')
                expect(picker).to_be_visible()
                expect(member_panel).to_be_hidden()
                expect(close).to_be_in_viewport()
                assert_swarm_mobile_layout(dialog, landscape)
                if screenshots:
                    page.screenshot(path=screenshots / f'agy-swarm-{surface}-landscape.png')
                page.set_viewport_size(viewport)
            if mobile:
                picker.select_option('monitor')
            else:
                member_panel.get_by_role('button', name=re.compile(r'^@monitor\b')).click()
            expect(dialog.get_by_text('该成员暂无帖子')).to_be_visible()
            expect(posts).to_have_count(0)
            assert abs(dialog.bounding_box()['y'] - dialog_top) <= 1
            if screenshots and index in (0, 3):
                page.screenshot(path=screenshots / f'agy-swarm-{surface}-{width}-member-empty.png')
            if mobile:
                picker.select_option('')
                expect(picker).to_have_value('')
            else:
                all_members.click()
                expect(all_members).to_have_attribute('aria-pressed', 'true')
                expect(docs_member).to_have_attribute('aria-pressed', 'false')
            expect(posts).to_have_count(post_count)
            if not mobile:
                page.keyboard.press('Escape')
            else:
                scroll.press('End')
                page.wait_for_function('node => node.scrollHeight - node.clientHeight - node.scrollTop <= 1',
                                       arg=scroll.element_handle())
                expect(posts.last).to_be_in_viewport()
                if index == 3:
                    picker.focus()
                    picker.select_option('docs')
                    expect(picker).to_have_value('docs')
                    del members['docs']
                    roster.write_text(json.dumps({'title': title, 'members': members}))
                    expect(picker.locator('option[value="docs"]')).to_have_count(0)
                    expect(picker).to_have_value('')
                    expect(picker).to_be_focused()
                    expect(posts).to_have_count(post_count)
                    expect(posts.last).to_contain_text('@docs')
                    anchor.unlink()
                    expect(dialog).to_contain_text('当前会话还没有 Swarm 看板')
                    expect(picker).to_be_hidden()
                    assert dialog.bounding_box() == {'x': 0, 'y': 0, **viewport}
                    if screenshots:
                        page.screenshot(path=screenshots / f'agy-swarm-{surface}-{width}-empty.png')
                close.tap()
            expect(dialog).to_be_hidden()
            expect(composer).to_have_value('准备保留的会话草稿')
            assert len(fixture.inputs()) == request_count
            if index == 0:
                from claude_sdk_browser import start_sdk_if_needed
                start_sdk_if_needed(page)
                page.wait_for_function('NativeSdkView.connected')
                composer.fill('/swarm board')
                page.locator('#sdk-send').click()
                expect(dialog).to_contain_text(title)
                expect(all_members).to_have_attribute('aria-pressed', 'true')
                assert not fixture.inputs('/swarm board')
                dialog.get_by_role('button', name='关闭').click()
                old = len(fixture.inputs(task))
                send(page, task)
                expect(page.locator('.sdk-msgs')).to_contain_text('Synthetic Agy reply: ' + task)
                assert len(fixture.inputs(task)) == old + 1
        finally:
            context.close()


def exercise_liveness(browser, base, fixture):
    """Stopped rename/fork and exited runtimes must not stick in sdk_uids or block move."""
    import signal
    import uuid
    with browser.new_context(viewport={'width': 1280, 'height': 900}) as context:
        page = context.new_page()
        page.set_default_timeout(20000)
        page.goto(base, wait_until='domcontentloaded')
        page.wait_for_function('T.listLoaded')
        uid = page.evaluate('sid => S.sessions.find(r => r.sid === sid).uid', SID)

        def live_uids():
            return page.request.get(base + '/api/live?force=1').json().get('sdk_uids', [])

        def tree_member(target_uid=uid):
            res = page.request.post(base + '/api/session/transfer/tree', data={'uid': target_uid})
            assert res.ok, res.text()
            return next(row for row in res.json()['sessions'] if row['uid'] == target_uid)

        assert uid not in live_uids() and tree_member()['selectable'] is True

        # 1. One-shot rename on a stopped session must not register it as live.
        renamed = post(page, base, 'rename', {
            'uid': uid, 'title': '停止态改名', 'request_id': str(uuid.uuid4()),
        })
        assert renamed['renamed'] is True, renamed
        assert uid not in live_uids(), live_uids()
        assert tree_member()['selectable'] is True, tree_member()

        # 2. One-shot fork from a stopped source must not leave the source live.
        forked = post(page, base, 'fork', {
            'uid': uid, 'request_id': str(uuid.uuid4()),
        })
        child_uid = forked['uid']
        assert child_uid in live_uids(), live_uids()
        assert uid not in live_uids(), live_uids()
        assert tree_member()['selectable'] is True, tree_member()
        post(page, base, 'stop', {'uid': child_uid})
        assert child_uid not in live_uids(), live_uids()

        # 3. Runtime crash during a turn clears sdk_uids and unblocks move,
        # while keeping the open pane able to send a follow-up turn.
        select_sdk(page, uid)
        watch(page, uid)
        assert uid in live_uids() and tree_member()['selectable'] is False
        send(page, '__CRASH__')
        idle(page)
        assert uid not in live_uids(), live_uids()
        assert tree_member()['selectable'] is True, tree_member()

        # 4. Sending again starts a new persistent runtime; killing that idle
        # runtime (EOF) clears sdk_uids and unblocks move without needing Stop.
        send(page, 'recover after crash')
        expect(page.locator('.sdk-msgs')).to_contain_text('Synthetic Agy reply: recover after crash')
        idle(page)
        assert uid in live_uids() and tree_member()['selectable'] is False
        pid = fixture.inputs('recover after crash')[-1]['pid']
        os.kill(pid, signal.SIGKILL)
        page.wait_for_function("() => (NativeSdkView.raw?.diagnostics || '').includes('agy_sdk_runtime_closed')")
        assert uid not in live_uids(), live_uids()
        assert tree_member()['selectable'] is True, tree_member()

        # 5. Reload after idle EOF stays read-only; explicit open restores sdk_uids
        # and blocks CLI takeover until Stop.
        page.reload(wait_until='domcontentloaded')
        page.wait_for_function('T.listLoaded')
        assert uid not in live_uids(), live_uids()
        post(page, base, 'open', {'uid': uid})
        assert uid in live_uids() and tree_member()['selectable'] is False
        takeover = page.request.post(base + '/api/term/takeover', data={'uid': uid, 'force': False})
        assert takeover.status == 409 and 'sdk_session_busy' in takeover.text(), takeover.text()
        post(page, base, 'stop', {'uid': uid})
        assert uid not in live_uids() and tree_member()['selectable'] is True
        print('PASS Agy SDK liveness: stopped rename/fork, crash exit, and idle EOF do not block move', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=BINARY)
    parser.add_argument('--ptyhost', type=Path, default=REPO / 'target/debug/ptyhost')
    parser.add_argument('--hub-binary', type=Path)
    parser.add_argument('--frontend', type=Path)
    parser.add_argument('--screenshots', type=Path)
    scope = parser.add_mutually_exclusive_group()
    scope.add_argument('--rewind-echo-only', action='store_true',
                       help='Exercise Agy rewind and the next input without a headless echo')
    scope.add_argument('--writer-check-only', action='store_true',
                       help='Exercise warm sends and external writer refusal')
    scope.add_argument('--swarm-only', action='store_true',
                       help='Exercise the read-only Swarm board on a node and through the Hub')
    scope.add_argument('--create-close-only', action='store_true',
                       help='Create an Agy session despite delayed EOF and send its first input')
    scope.add_argument('--draft-recovery-only', action='store_true',
                       help='Exercise Hub draft save recovery during an Agy send')
    scope.add_argument('--liveness-only', action='store_true',
                       help='Exercise Agy stopped rename/fork and exited-runtime liveness for move')
    args = parser.parse_args()
    os.environ.setdefault('PLAYWRIGHT_BROWSERS_PATH', str(Path.home() / '.cache/ms-playwright'))
    if args.frontend:
        os.environ['SESSIONDOCK_TEST_WEB_DIR'] = str(args.frontend.resolve())
    with tempfile.TemporaryDirectory(prefix='sessiondock-agy-sdk-') as tmp, ExitStack() as cleanup:
        root = Path(tmp).resolve()
        cleanup.callback(stop_private_sdkhosts, root)
        fixture = AgyFixture(root, args.ptyhost.resolve(strict=True))
        corpus = Corpus(root)
        corpus.put('navigation-history', 'claude', [
            claude_row('navigation-history', 'user', 'navigation-user', None,
                       '另一个会话的历史，用于验证 SDK 切换。'),
        ], [])
        port = None if args.writer_check_only or args.create_close_only or args.liveness_only else free_port()
        extra_env = dict(fixture.extra_env)
        if port is not None:
            extra_env.update(node_env(root, port, '127.0.0.0/8'))
        with patch.dict(os.environ, fixture.env):
            initialize('--initialize-lifecycle', root / 'ledger', args.binary.resolve(strict=True))
            with isolated_server(corpus, args.binary, host_dir=root / 'host',
                    lifecycle_dir=root / 'ledger', state_dir=root / 'state',
                    launcher_config=fixture.launcher, extra_env=extra_env) as (base, opener), sync_playwright() as pw:
                fixture.server_pid = opener.sessiondock_pid
                options = {'headless': True}
                if os.environ.get('PLAYWRIGHT_CHROMIUM_EXECUTABLE'):
                    options['executable_path'] = os.environ['PLAYWRIGHT_CHROMIUM_EXECUTABLE']
                browser = pw.chromium.launch(**options)
                try:
                    if args.screenshots:
                        args.screenshots.mkdir(parents=True, exist_ok=True)
                    if args.create_close_only:
                        recovered_sids = exercise_create_close(browser, base, fixture, args.binary)
                    elif args.liveness_only:
                        exercise_liveness(browser, base, fixture)
                    elif args.swarm_only:
                        exercise_swarm_board(browser, base, fixture, args.screenshots, 'node')
                    elif args.writer_check_only:
                        blocked_input, warm_input = exercise_writer_admission(browser, base, fixture, args.screenshots)
                    elif not (args.rewind_echo_only or args.draft_recovery_only):
                        blocked_input, warm_input = exercise(browser, base, fixture, args.screenshots)
                    if not (args.writer_check_only or args.swarm_only or args.draft_recovery_only or args.create_close_only or args.liveness_only):
                        exercise_rewind_echo(browser, base, fixture, args.screenshots)
                    if port is not None:
                        hub_root = root / 'hub'
                        hub_root.mkdir()
                        hub = Hub((args.hub_binary or args.binary.with_name('sessiondock-hub')).resolve(),
                                  hub_root, [SimpleNamespace(name='AgyTestNode', token=TOKEN, port=port)])
                        hub.start()
                        try:
                            hub_base = f'http://127.0.0.1:{hub.port}'
                            if args.swarm_only:
                                exercise_swarm_board(browser, hub_base, fixture, args.screenshots, 'hub')
                            elif args.rewind_echo_only:
                                exercise_rewind_echo(browser, hub_base, fixture, args.screenshots, width=390)
                            else:
                                exercise_draft_gateway_recovery(browser, hub_base, fixture, args.screenshots)
                        finally:
                            hub.stop()
                finally:
                    browser.close()
        if args.create_close_only:
            recovered = [row for row in diagnostic_events(fixture)
                         if row['event'] == 'agy.sdk.create_close_recovered']
            assert len(recovered) == 2 and {row['session_id'] for row in recovered} == recovered_sids, recovered
        elif not (args.rewind_echo_only or args.swarm_only or args.draft_recovery_only or args.liveness_only):
            events = diagnostic_events(fixture)
            check_writer_logs(events, blocked_input, warm_input)
            if not args.writer_check_only:
                check_diagnostic_logs(fixture, events)
    print('PASS Agy native SDK browser', flush=True)


if __name__ == '__main__':
    main()
