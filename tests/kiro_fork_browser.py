#!/usr/bin/env python3
"""Kiro rewind via native message-scoped fork: node/Hub, history/live, capability gating."""
from __future__ import annotations

import argparse
from contextlib import ExitStack
import gzip
import json
import time
import sqlite3
from pathlib import Path
import tempfile
from types import SimpleNamespace

from sdk_ui_fixtures import start_sdk
from playwright.sync_api import expect, sync_playwright

from browser_runtime import wait_for_async
from codex_sdk_browser import server
from history_fixtures import BINARY, REPO
from hub_fixtures import Hub, free_port
from kiro_sdk_browser import api, api_raw
from kiro_sdk_fixtures import KiroFixture
from node_auth_fixtures import TOKEN, node_env
from sdkhost_fixtures import stop_private_sdkhosts
from send_browser import initialize


def wait_for_kiro_uid(page, sid):
    return wait_for_async(page, """async sid => {
        await loadSessions(true);
        return S.sessions.find(row => row.sid === sid)?.uid;
    }""", arg=sid, polling=250)


def exercise(browser, base, fixture, label, width, theme, screenshots, baseline=False):
    context = browser.new_context(viewport={"width": width, "height": 900}, color_scheme=theme,
                                  service_workers="block")
    page = context.new_page()
    page.set_default_timeout(20000)
    page.goto(base, wait_until="domcontentloaded")
    uid = wait_for_kiro_uid(page, fixture.sid)
    if page.evaluate('uid => !!S.sessions.find(s=>s.uid===uid)?.fork_parent', uid):
        page.evaluate('uid => setForkParentVisibility([uid], true)', uid)
    page.locator(f'#side .item[data-uid="{uid}"]').click()
    start_sdk(page)
    page.wait_for_function("SdkView.connected && !SdkView.readOnly")
    if not baseline:
        no_identity = page.locator('.sdk-live .msg[data-role="user"]').filter(has_text='审查第 42 轮：')
        expect(no_identity).to_have_count(1)
        expect(no_identity.locator('.sdk-bubble-menu')).to_have_count(0)
    # Older turns are projected history; newer turns arrive in the live snapshot.
    turn = 4 if theme == 'light' else 44
    bubble = page.locator('.sdk-history .msg[data-role="user"], .sdk-live .msg[data-role="user"]').filter(has_text=f'审查第 {turn:02d} 轮：')
    expect(bubble).to_have_count(1)
    menu = bubble.locator('.sdk-bubble-menu')
    if screenshots:
        page.screenshot(path=str(screenshots / f'{label}-{width}-{theme}-menu.png'), full_page=True)
    if baseline:
        expect(menu).to_contain_text('从此处之前分支')
        with page.expect_response(lambda r: r.url.endswith('/api/native-sdk/fork')) as failed:
            menu.get_by_role('button', name='从此处之前分支', exact=True).click()
        assert 'kiro_sdk_fork_position_unavailable' in failed.value.text(), failed.value.text()
        print('REPRODUCED: message branch is offered but backend rejects its position', flush=True)
        context.close()
        return
    expect(menu.get_by_role('button', name='回退', exact=True)).to_be_visible()
    expect(menu.get_by_role('button', name='分支', exact=True)).to_be_visible()
    action = '回退' if width == 390 else '分支'
    retained = turn - 1 if action == '回退' else turn
    draft = f'审查第 {turn:02d} 轮：核对会话历史、工具调用与恢复边界。' if action == '回退' else ''
    requests = []
    page.on('request', lambda request: requests.append(request.post_data_json)
            if request.url.endswith('/api/native-sdk/fork') else None)
    native_count = len(fixture.received('session/fork'))
    native_before = (fixture.v3_dir / 'messages.jsonl').read_bytes()
    page.locator('#sdk-input').fill('取消时保留草稿')
    menu.get_by_role('button', name=action, exact=True).click()
    confirmation = page.locator('dialog.app-popup[open]')
    expect(confirmation).to_contain_text('新会话会带回这条输入' if action == '回退' else '新会话保留该轮及回复')
    if action == '回退': expect(confirmation).to_contain_text('原会话会隐藏')
    assert not requests
    if screenshots: page.screenshot(path=str(screenshots / f'{label}-{width}-{theme}-confirm.png'), full_page=True)
    confirmation.get_by_role('button', name='取消', exact=True).click()
    expect(page.locator('#sdk-input')).to_have_value('取消时保留草稿')
    assert page.evaluate('uid => S.sel===uid && !sessionHidden(S.sessions.find(s=>s.uid===uid))', uid)
    assert len(fixture.received('session/fork')) == native_count and not requests
    assert (fixture.v3_dir / 'messages.jsonl').read_bytes() == native_before
    page.locator('#sdk-input').fill('/fork user-04')
    page.locator('#sdk-send').click()
    confirmation.get_by_role('button', name='取消', exact=True).click()
    expect(page.locator('#sdk-input')).to_have_value('/fork user-04')
    assert not requests
    page.locator('#sdk-input').fill('')
    if action == '回退':
        page.route('**/api/native-sdk/fork', lambda route: route.fulfill(status=503, json={'error': 'synthetic fork failure'}))
        menu.get_by_role('button', name=action, exact=True).click()
        confirmation.get_by_role('button', name=action, exact=True).click()
        expect(page.locator('.sdk-input-feedback:visible')).to_contain_text('synthetic fork failure')
        assert page.evaluate('uid => S.sel===uid && !sessionHidden(S.sessions.find(s=>s.uid===uid))', uid)
        page.unroute('**/api/native-sdk/fork')
    native_before = (fixture.v3_dir / 'messages.jsonl').read_bytes()
    with page.expect_response(lambda r: r.url.endswith('/api/native-sdk/fork')) as fork:
        menu.get_by_role('button', name=action, exact=True).click()
        confirmation.get_by_role('button', name=action, exact=True).click()
    assert fork.value.ok, fork.value.text()
    result = fork.value.json()
    new_uid = result['uid']
    assert new_uid != uid and ('~' in new_uid) == ('~' in uid), result
    page.wait_for_function('uid => S.sel === uid && SdkView.uid === uid && SdkView.connected && !SdkView.readOnly', arg=new_uid)
    expect(page.locator('.sdk-live')).to_contain_text(f'第 {retained:02d} 轮审查完成')
    expect(page.locator('#sdk-input')).to_have_value(draft)
    if draft:
        wait_for_async(page, '''async ([uid, text]) =>
            (await readServerComposerDraft(uid)).value?.text === text''',
            arg=[new_uid, draft], polling=250)
    expect(page.locator('.native-history-warning:visible')).to_have_count(0)
    expect(page.locator('.sdk-msgs')).not_to_contain_text(f'审查第 {retained + 1:02d} 轮：')
    try:
        page.wait_for_function('([uid, visible]) => { const row=S.sessions.find(s=>s.uid===uid); return row?.fork_parent && !!row.fork_parent_visible===visible; }', arg=[uid, action == '分支'])
    except Exception:
        print('VISIBILITY DIAGNOSTICS', page.evaluate('S.sessions'), flush=True)
        raise
    request = fork.value.request.post_data_json
    assert 'hide_source' not in request
    assert (request.get('intent') == 'rewind') == (action == '回退'), request
    if action == '回退':
        for spec in (uid, 'kiro:' + fixture.sid):
            resolved = page.request.post(base + '/api/sessions/resolve', data={'links':[{'sid':spec}]}).json()
            assert resolved['results'][0]['session']['uid'] == new_uid, resolved
        exact = page.request.post(base + '/api/sessions/resolve', data={'exact':True, 'links':[{'sid':uid}]}).json()
        assert exact['results'][0]['session']['uid'] == uid, exact
    params = {'identity':'sid'}
    inventory = page.request.get(base + '/api/sessions', params=params, headers={'x-sessiondock-list':'new'}).json()
    native = next(r for r in inventory['sessions'] if r['source'] == 'kiro' and r['sid'] == result['session_id'])
    assert 'uid' not in native and new_uid not in json.dumps(native), native
    delta = page.request.get(base + '/api/sessions', params=params, headers={'x-sessiondock-list':inventory['list_version']}).json()
    assert delta['list_delta']['collections']['sessions']['key'] == 'sid', delta
    active = page.request.get(base + '/api/live', params=params).json()
    assert active['identity'] == 'sid' and 'uids' not in active, active
    assert any(r['sid'] == native['sid'] and r.get('record') == native.get('record') for r in active['sessions']), active
    resolved = page.request.post(base + '/api/sessions/resolve', data={'identity':'sid','links':[{'sid':new_uid}]}).json()
    assert resolved['results'][0]['session']['sid'] == 'kiro:' + result['session_id'] and new_uid not in json.dumps(resolved), resolved
    scope = {'node':native['node_id'], 'identity':'sid'}
    address = ('kiro:' + fixture.sid) if action == '回退' else 'kiro:' + result['session_id']
    info = page.request.get(base + '/api/session/info', params={**scope,'sid':address})
    assert info.ok and info.json()['session']['sid'] == native['sid'] and 'uid' not in info.json()['session'], info.text()
    history = page.request.get(base + '/api/messages/' + address, params=scope)
    assert history.ok and 'uid' not in history.json().get('meta', {}), history.text()
    mark = page.request.post(base + '/api/session/star', params=scope, data={'sid':address,'starred':True})
    assert mark.ok, mark.text()
    info = page.request.get(base + '/api/session/info', params={**scope, 'sid':new_uid}).json()
    assert info['session']['starred'] is True, info
    mark = page.request.post(base + '/api/session/star', params=scope, data={'sid':new_uid,'starred':False})
    assert mark.ok, mark.text()
    assert request['before' if action == '回退' else 'messageId'] == f'user-{turn:02d}', request
    params = fixture.received('session/fork')[-1]['params']
    anchor = f'answer-{retained:02d}' if action == '回退' else f'user-{turn:02d}'
    assert params['_meta']['kiro'] == {'messageId': anchor, 'createdReason': 'rewind'}, params
    assert 'messageId' not in params and 'before' not in params
    native_fork = fixture.sessions / 'bucket_v3' / result['session_id'] / 'messages.jsonl'
    rows = [json.loads(line) for line in native_fork.read_text().splitlines()]
    assert len(rows) == (retained + 1) * 2 and rows[-1]['id'] == f'answer-{retained:02d}'
    assert (fixture.v3_dir / 'messages.jsonl').read_bytes() == native_before
    forks = len(fixture.received('session/fork'))
    assert api(page, 'fork', request)['uid'] == new_uid
    assert len(fixture.received('session/fork')) == forks, 'Retry duplicated the branch'
    if screenshots:
        page.screenshot(path=str(screenshots / f'{label}-{width}-{theme}-fork.png'), full_page=True)
    page.reload(wait_until='domcontentloaded')
    try:
        page.wait_for_function('uid => SdkView.uid === uid && SdkView.connected', arg=new_uid)
    except Exception:
        print('RELOAD DIAGNOSTICS', page.evaluate('''() => ({url:location.href, selected:S.sel,
          uid:SdkView.uid, connected:SdkView.connected, readOnly:SdkView.readOnly,
          live:[...S.liveSdk], row:S.sessions.find(s=>s.uid===S.sel),
          text:document.querySelector('#detail')?.innerText})'''), flush=True)
        raise
    expect(page.locator('.sdk-live')).to_contain_text(f'第 {retained:02d} 轮审查完成')
    expect(page.locator('#sdk-input')).to_have_value(draft)
    page.wait_for_function('([uid, visible]) => { const row=S.sessions.find(s=>s.uid===uid); return row?.fork_parent && !!row.fork_parent_visible===visible; }', arg=[uid, action == '分支'])
    if action == '回退':
        page.locator('#a-fork-chain').click()
        toggle = page.locator(f'#fork-chain-menu .chain-row[data-uid="{uid}"] .chain-toggle')
        expect(toggle).to_have_text('显示')
        toggle.click()
        expect(toggle).to_have_text('隐藏')
        toggle.click()
        expect(toggle).to_have_text('显示')
        page.locator('#a-fork-chain').click()
    assert not fixture.received('session/prompt'), 'Fork/load unexpectedly sent a prompt'
    print(f'PASS {label} {width} {theme}: native ID, retained turn, source preserved, retry, reload', flush=True)
    context.close()


def capability_gating(browser, base, fixture):
    page = browser.new_page()
    page.goto(base, wait_until='domcontentloaded')
    uid = wait_for_kiro_uid(page, fixture.sid)
    api(page, 'stop', {'uid': uid})
    marker = fixture.sessions / 'no-fork-message-id'
    marker.touch()
    if page.evaluate('uid => !!S.sessions.find(s=>s.uid===uid)?.fork_parent', uid):
        page.evaluate('uid => setForkParentVisibility([uid], true)', uid)
    page.locator(f'#side .item[data-uid="{uid}"]').click()
    start_sdk(page)
    page.wait_for_function('SdkView.connected && SdkView.capabilities.fork_at_message === false')
    expect(page.locator('.sdk-bubble-menu')).to_have_count(0)
    assert page.evaluate('SdkView.capabilities.fork === true')
    forks = len(fixture.received('session/fork'))
    denied = api_raw(page, 'fork', {'uid': uid, 'messageId': 'user-00', 'request_id': 'not-advertised'})
    assert 'kiro_sdk_fork_position_unavailable' in json.dumps(denied), denied
    assert len(fixture.received('session/fork')) == forks
    full = api(page, 'fork', {'uid': uid, 'request_id': 'full-without-position-support'})
    assert full['uid'] != uid
    marker.unlink()
    bad = api_raw(page, 'fork', {'uid': uid, 'messageId': 'unknown-native-id', 'request_id': 'unknown-position'})
    assert 'MESSAGE_NOT_FOUND' in json.dumps(bad), bad
    assert not fixture.received('session/prompt')
    api(page, 'stop', {'uid': uid})
    print('PASS missing position capability: hidden per-turn action, backend refusal, whole-session fork retained; invalid ID surfaces native error', flush=True)
    page.close()


def exercise_live_prompt(browser, base, fixture, label, screenshots):
    width, theme = (390, "dark") if label == "hub" else (1280, "light")
    context = browser.new_context(viewport={"width": width, "height": 900}, color_scheme=theme,
                                  service_workers="block")
    page = context.new_page()
    page.goto(base, wait_until="domcontentloaded")
    uid = wait_for_kiro_uid(page, fixture.sid)
    page.evaluate("uid => setForkParentVisibility([uid], true)", uid)
    page.locator(f'#side .item[data-uid="{uid}"]').click()
    start_sdk(page)
    page.wait_for_function("SdkView.connected && !SdkView.readOnly && SdkView.capabilities.fork_at_message")
    text = f"核对刚发送的消息能否创建新会话（{label}）"
    bubbles = page.locator('.sdk-live .msg[data-role="user"]').filter(has_text=text)
    replies = page.locator('.sdk-live .msg[data-role="assistant"]').filter(has_text=text)
    for count in (1, 2):
        gate = fixture.sessions / "wait-user-message-id"
        gate.touch()
        page.locator("#sdk-input").fill(text)
        page.locator("#sdk-send").click()
        expect(bubbles).to_have_count(count)
        bubble = bubbles.nth(count - 1)
        expect(bubble.get_by_role("button", name="回退", exact=True)).to_have_count(0)
        gate.unlink()
        expect(replies).to_have_count(count)
        page.wait_for_function("SdkView.raw?.last_turn?.status === 'completed' && !SdkView.running")
        expect(bubble.get_by_role("button", name="回退", exact=True)).to_be_visible()
        expect(bubble.get_by_role("button", name="分支", exact=True)).to_be_visible()

    rows = [json.loads(line) for line in (fixture.v3_dir / "messages.jsonl").read_text().splitlines()]
    first, first_reply, second, _ = rows[-4:]
    assert first["id"] != second["id"]
    wait_for_async(page, """async ([uid, text, expected]) => {
        const response = await fetch('/api/messages/' + encodeURIComponent(uid));
        if (!response.ok) return false;
        const messages = (await response.json()).messages.filter(row => row.role === 'user' && row.text === text);
        return messages.map(row => row.message_id).join(',') === expected.join(',');
    }""", arg=[uid, text, [first["id"], second["id"]]], polling=250)
    loads_before = len(fixture.received("session/load"))
    action = "回退" if label == "hub" else "分支"
    button = bubbles.first.get_by_role("button", name=action, exact=True)
    button.scroll_into_view_if_needed()
    if screenshots:
        page.screenshot(path=str(screenshots / f"{label}-new-message.png"), full_page=True)
    button.click()
    confirmation = page.locator("dialog.app-popup[open]")
    expect(confirmation).to_contain_text("新会话会带回这条输入" if action == "回退" else "新会话保留该轮及回复")
    assert len(fixture.received("session/load")) == loads_before, "Message actions required reopening the source"
    if screenshots:
        page.screenshot(path=str(screenshots / f"{label}-new-message-confirm.png"), full_page=True)
    with page.expect_response(lambda r: r.url.endswith("/api/native-sdk/fork")) as fork:
        confirmation.get_by_role("button", name=action, exact=True).click()
    assert fork.value.ok, fork.value.text()
    assert fork.value.request.post_data_json["before" if action == "回退" else "messageId"] == first["id"]
    result = fork.value.json()
    page.wait_for_function("uid => SdkView.uid === uid && SdkView.connected", arg=result["uid"])
    expect(bubbles).to_have_count(0 if action == "回退" else 1)
    expect(replies).to_have_count(0 if action == "回退" else 1)
    expect(page.locator("#sdk-input")).to_have_value(text if action == "回退" else "")
    target = fixture.sessions / "bucket_v3" / result["session_id"] / "messages.jsonl"
    assert json.loads(target.read_text().splitlines()[-1])["id"] == (rows[-5]["id"] if action == "回退" else first_reply["id"])
    print(f"PASS {label}: {action} from a just-sent prompt, with distinct native IDs for duplicate text", flush=True)
    context.close()


def verify_rewind_chain(page, base, fixture, original_sid, middle_sid):
    def row(spec):
        query = page.request.post(base + '/api/sessions/resolve', data={'links':[{'sid':spec}]}).json()
        return query['results'][0]['session']

    def public(action, data):
        response = page.request.post(base + '/api/session/' + action, params={'identity':'sid'}, data=data)
        assert response.ok, (action, response.text())
        return response.json()

    middle = row('kiro:' + middle_sid)['uid']
    api(page, 'open', {'uid':middle})
    sibling = api(page, 'fork', {'uid':middle,'request_id':'independent-after-rewind'})
    child = api(page, 'fork', {'uid':middle,'request_id':'mounted-under-rewind'})
    public('nest', {'sid':middle, 'parent_sid':sibling['uid']})
    public('nest', {'sid':child['uid'], 'parent_sid':middle})
    public('star', {'sid':middle, 'starred':True})
    public('group', {'sid':middle, 'set_group':True, 'group':'rewind group'})
    upload_id = 'identity-json-attachment'
    blob = b'{ "uid": "example-user-content", "spaces": [ 1, 2 ] }'
    attachment = '/api/session/conversation/attachment'
    upload = page.request.post(base + attachment, params={'sid':middle,'id':upload_id,'name':'sample.json'},
                               headers={'content-type':'application/json'}, data=blob)
    assert upload.ok and upload.json()['size'] == len(blob), upload.text()
    api(page, 'open', {'uid':middle})
    prior_count = len(fixture.received('session/prompt'))
    draft = {'uid':middle,'request_id':'same-turn-through-lineage','text':'verify original receipt'}
    api(page, 'turn', draft)
    wait_for_async(page, """async uid => {
        const query = new URLSearchParams({uid, request_id: 'same-turn-through-lineage'});
        const response = await fetch('/api/session/submission?' + query);
        return response.ok && (await response.json()).state === 'completed';
    }""", arg=middle, polling=250)
    # Opening a stopped provider loads the original history again. Its own
    # request receipt and the private input ledger survive the restart.
    # The durable admission response can precede the ACP wire write.
    deadline = time.monotonic() + 10
    while len(fixture.received('session/prompt')) == prior_count and time.monotonic() < deadline:
        time.sleep(.05)
    assert len(fixture.received('session/prompt')) == prior_count + 1, (prior_count,fixture.received('session/prompt'))
    api(page, 'stop', {'uid':middle})
    api(page, 'open', {'uid':middle})
    latest = api(page, 'fork', {'uid':middle, 'intent':'rewind', 'messageId':'user-00', 'request_id':'second-rewind'})
    assert row('kiro:' + original_sid)['uid'] == latest['uid'] == row(middle)['uid']
    assert row(sibling['uid'])['uid'] == sibling['uid']
    staged = page.request.get(base + attachment, params={'sid':'kiro:' + latest['session_id'], 'id':upload_id})
    assert staged.ok and staged.body() == blob, (staged.status, staged.body())
    info = lambda sid: page.request.get(base + '/api/session/info', params={'sid':sid}).json()['session']
    assert info(original_sid)['nest_parent']['sid'] == sibling['session_id']
    assert info(original_sid)['starred'] and info(original_sid)['group'] == 'rewind group'
    assert info(child['uid'])['nest_parent']['sid'] == latest['session_id']
    replay = api(page, 'turn', {**draft,'uid':latest['uid']})
    assert len(fixture.received('session/prompt')) == prior_count + 1, (prior_count,replay,fixture.received('session/prompt'))
    mismatch = api_raw(page, 'turn', {**draft,'uid':latest['uid'],'text':'different text'})
    assert mismatch['status'] == 409 and len(fixture.received('session/prompt')) == prior_count + 1, mismatch
    receipt = page.request.get(base + '/api/session/submission', params={'sid':'kiro:' + latest['session_id'], 'request_id':draft['request_id']})
    assert receipt.ok and receipt.json()['request_id'] == draft['request_id'], receipt.text()
    public('nest', {'sid':original_sid,'parent_sid':None})
    assert not info(latest['uid']).get('nest_parent')
    page.goto(base + '/?sid=kiro:' + original_sid)
    page.wait_for_function('sid => S.sessions.find(r => r.uid === S.sel)?.sid === sid', arg=latest['session_id'])
    print('PASS two rewinds, separate fork, parent and child, explicit detach, star/group, original submission and retry', flush=True)


def recover_native_receipt(root, binary, env, fixture):
    # Recreate the interruption between the durable provider result and the
    # metadata write while the fixture node is stopped.
    state = root / 'state'
    with sqlite3.connect(state / 'native-sdk-inputs.sqlite') as db:
        raw, = db.execute('SELECT intent FROM rewinds WHERE projected=1 ORDER BY rowid DESC LIMIT 1').fetchone()
        intent = json.loads(raw)
        db.execute('UPDATE rewinds SET projected=0 WHERE intent=?', (raw,))
    path = state / 'session-metadata.json'
    doc = json.loads(path.read_text())
    source = doc['sessions'][intent['uid']]
    expected_sid = source.pop('rewind_sid')
    for row in doc['sessions'].values():
        if any(o['uid'] == intent['uid'] for o in row.get('rewind_origins', [])):
            row.pop('rewind_origins')
            row.pop('rewind_request', None)
    path.write_text(json.dumps(doc))
    before = len(fixture.received('session/fork'))
    with server(SimpleNamespace(root=root), binary, 'off', env) as base, sync_playwright() as p:
        browser = p.chromium.launch(headless=True)
        try:
            page = browser.new_page()
            page.goto(base + '/?sid=kiro:' + intent['sid'])
            page.wait_for_function('sid => S.sessions.find(row => row.uid === S.sel)?.sid === sid', arg=expected_sid)
            page.reload()
            page.wait_for_function('sid => S.sessions.find(row => row.uid === S.sel)?.sid === sid', arg=expected_sid)
            assert len(fixture.received('session/fork')) == before
            verify_rewind_chain(page, base, fixture, intent['sid'], expected_sid)
        finally:
            browser.close()
    print('PASS recovered confirmed rewind after interrupted publication without another native fork', flush=True)


def exercise_old_prompt_ids(root, binary, env, fixture, port, screenshots):
    from urllib.parse import quote

    text = "补齐原消息的回退与分支"
    sid = fixture.empty_sid
    def open_source(page, base):
        page.goto(base, wait_until="domcontentloaded")
        uid = wait_for_kiro_uid(page, sid)
        page.locator(f'#side .item[data-uid="{uid}"]').click()
        start_sdk(page)
        return uid

    with sync_playwright() as p:
        browser = p.chromium.launch(headless=True)
        with server(SimpleNamespace(root=root), binary, "off", env) as base:
            page = browser.new_page()
            open_source(page, base)
            replies = page.locator('.sdk-live .msg[data-role="assistant"]').filter(has_text=text)
            omit = fixture.sessions / "omit-user-message-id"
            for count in (1, 2, 3):
                if count == 2:
                    omit.touch()
                page.locator("#sdk-input").fill(text)
                page.locator("#sdk-send").click()
                expect(replies).to_have_count(count)
                page.wait_for_function("SdkView.raw?.last_turn?.status === 'completed' && !SdkView.running")
                if count == 2:
                    omit.unlink()
            page.locator("#sdk-input").fill("steer-hold")
            page.locator("#sdk-send").click()
            expect(page.locator(".sdk-live")).to_contain_text("Partial response before stop")
            page.wait_for_function("SdkView.running")
            page.close()
        before = {method: len(fixture.received(method)) for method in ("session/load", "session/prompt")}
        native_rows = [json.loads(line) for line in (fixture.empty_dir / "messages.jsonl").read_text().splitlines()]
        ids = [row["id"] for row in native_rows[::2]]
        assert len(set(ids)) == 4, ids

        # Simulate an old node checkpoint with the original hosted ACP output intact.
        stripped = []
        for database in (root / "state/sdk-adapters/kiro").glob("*.sqlite"):
            with sqlite3.connect(database) as db:
                state = db.execute("SELECT json_extract(state, '$.session_id') FROM checkpoint").fetchone()
                if state != (sid,):
                    continue
                db.execute("UPDATE checkpoint SET state=json_remove(state, '$.prompt_id_evidence')")
                for ordinal, value in db.execute("SELECT ordinal, value FROM items WHERE owner='[]'").fetchall():
                    row = json.loads(gzip.decompress(value) if isinstance(value, bytes) else value)
                    if row.get("role") == "user" and (mid := row.pop("message_id", None)):
                        stripped.append(mid)
                        db.execute("UPDATE items SET value=? WHERE owner='[]' AND ordinal=?",
                                   (json.dumps(row), ordinal))
        assert stripped == [ids[0], ids[2], ids[3]], stripped

        with ExitStack() as stack:
            base = stack.enter_context(server(SimpleNamespace(root=root), binary, "off", env))
            hub_root = root / "hub-old-prompts"
            hub_root.mkdir()
            hub = Hub(binary.with_name("sessiondock-hub"), hub_root,
                      [SimpleNamespace(name="KiroNode", token=TOKEN, port=port)])
            hub.start()
            stack.callback(hub.stop)
            for label, url, action, index in (
                ("node", base, "分支", 0), ("hub", f"http://127.0.0.1:{hub.port}", "回退", 2),
            ):
                context = browser.new_context(viewport={"width": 390 if label == "hub" else 1280, "height": 900},
                                              color_scheme="dark" if label == "hub" else "light")
                page = context.new_page()
                uid = open_source(page, url)
                bubbles = page.locator('.sdk-live .msg[data-role="user"]').filter(has_text=text)
                expect(bubbles).to_have_count(3)
                for position in (0, 2):
                    bubble = bubbles.nth(position)
                    for name in ("回退", "分支"):
                        expect(bubble.get_by_role("button", name=name, exact=True)).to_be_visible()
                expect(bubbles.nth(1).locator(".sdk-bubble-menu")).to_have_count(0)
                page.wait_for_function("SdkView.running")
                active = page.locator('.sdk-live .msg[data-role="user"]').filter(has_text="steer-hold")
                expect(active.get_by_role("button", name="分支", exact=True)).to_be_visible()
                history = page.request.get(f"{url}/api/messages/{quote(uid, safe='')}")
                assert history.ok, history.text()
                assert [row.get("message_id") for row in history.json()["messages"] if row["role"] == "user"] == [
                    ids[0], None, ids[2], ids[3],
                ]
                # Only the branch from the previous iteration can have started a load.
                assert len(fixture.received("session/load")) == before["session/load"] + (label == "hub")
                assert len(fixture.received("session/prompt")) == before["session/prompt"]
                button = bubbles.nth(index).get_by_role("button", name=action, exact=True)
                button.scroll_into_view_if_needed()
                if screenshots:
                    page.screenshot(path=str(screenshots / f"{label}-old-prompt-ids.png"), full_page=True)
                button.click()
                confirmation = page.locator("dialog.app-popup[open]")
                with page.expect_response(lambda response: response.url.endswith("/api/native-sdk/fork")) as fork:
                    confirmation.get_by_role("button", name=action, exact=True).click()
                assert fork.value.ok, fork.value.text()
                assert fork.value.request.post_data_json["before" if action == "回退" else "messageId"] == ids[index]
                page.wait_for_function("uid => SdkView.uid === uid && SdkView.connected", arg=fork.value.json()["uid"])
                expect(bubbles).to_have_count(index if action == "回退" else index + 1)
                if action == "分支":
                    first_branch = fork.value.json()["session_id"]
                context.close()

            page = browser.new_page()
            page.goto(base, wait_until="domcontentloaded")
            uid = wait_for_kiro_uid(page, first_branch)
            page.locator(f'#side .item[data-uid="{uid}"]').click()
            start_sdk(page)
            new_count = len(fixture.received("session/new"))
            def refresh_before_receipt(route):
                response = route.fetch()
                assert response.ok, response.text()
                page.evaluate("loadSessions(true)")
                assert page.evaluate("S.sel") == uid
                route.fulfill(response=response)
            page.route("**/api/native-sdk/fork", refresh_before_receipt)
            page.locator('.sdk-live .msg[data-role="user"]').get_by_role("button", name="回退", exact=True).click()
            with page.expect_response(lambda response: response.url.endswith("/api/native-sdk/fork")) as rewind:
                page.locator("dialog.app-popup[open]").get_by_role("button", name="回退", exact=True).click()
            assert rewind.value.ok, rewind.value.text()
            receipt = rewind.value.json()
            page.wait_for_function("uid => SdkView.uid === uid && SdkView.connected", arg=receipt["uid"])
            expect(page.locator('.sdk-msgs .msg[data-role="user"]')).to_have_count(0)
            expect(page.locator("#sdk-input")).to_have_value(text)
            assert len(fixture.received("session/new")) == new_count + 1
            page.unroute("**/api/native-sdk/fork")
            assert api(page, "fork", rewind.value.request.post_data_json)["uid"] == receipt["uid"]
            assert len(fixture.received("session/new")) == new_count + 1
            page.close()
        browser.close()
    print("PASS node and Hub: recovered old prompt IDs without reloading the native session", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=BINARY)
    parser.add_argument('--screenshots', type=Path)
    parser.add_argument('--baseline', action='store_true')
    parser.add_argument('--only', choices=['node', 'hub'])
    args = parser.parse_args()
    args.binary = args.binary.resolve()
    sdkhost = next(path for path in (args.binary.with_name("sdkhost"), REPO / "target/release/sdkhost",
                                    REPO / "target/debug/sdkhost") if path.is_file())
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='sd-kfork-') as temporary:
        root = Path(temporary)
        for name in ('claude', 'codex', 'grok', 'state'):
            (root / name).mkdir()
        fixture = KiroFixture(root, args.binary.resolve().with_name('ptyhost'))
        rows = []
        for turn in range(45):
            for kind, mid, text in [('user', 'user', f'审查第 {turn:02d} 轮：核对会话历史、工具调用与恢复边界。'),
                                    ('assistant', 'answer', f'第 {turn:02d} 轮审查完成，保留此前已确认的上下文。')]:
                rows.append({'id': None if kind == 'user' and turn == 42 else f'{mid}-{turn:02d}', 'timestamp': '2026-10-22T00:00:00Z',
                             'payload': {'type': kind, 'content': text}})
        (fixture.v3_dir / 'messages.jsonl').write_text(''.join(json.dumps(r, ensure_ascii=False) + '\n' for r in rows))
        initialize('--initialize-lifecycle', root / 'ledger', args.binary.resolve())
        port = free_port()
        env = {**fixture.env, **node_env(root, port, '127.0.0.0/8'),
               'SESSIONDOCK_KIRO_ROOT': str(fixture.sessions),
               'SESSIONDOCK_FILE_ROOTS': str(root), 'SESSIONDOCK_FILE_WRITE_ROOTS': str(root),
               'SESSIONDOCK_SDKHOST_BIN': str(sdkhost),
               'SESSIONDOCK_NATIVE_SDKS': 'auto', 'SESSIONDOCK_LIFECYCLE_DIR': str(root / 'ledger'),
               'SESSIONDOCK_STATE_DIR': str(root / 'state'), 'SESSIONDOCK_PTYHOST_DIR': str(fixture.host_dir)}
        try:
            with ExitStack() as stack:
                base = stack.enter_context(server(SimpleNamespace(root=root), args.binary, 'off', env))
                hub_root = root / 'hub'
                hub_root.mkdir()
                hub = Hub(args.binary.resolve().with_name('sessiondock-hub'), hub_root,
                          [SimpleNamespace(name='KiroNode', token=TOKEN, port=port)])
                hub.start()
                stack.callback(hub.stop)
                with sync_playwright() as p:
                    browser = p.chromium.launch(headless=True)
                    try:
                        for label, url in [('node', base), ('hub', f'http://127.0.0.1:{hub.port}')]:
                            if args.only and args.only != label:
                                continue
                            for width, theme in [(1280, 'light'), (390, 'dark'), (1280, 'dark'), (390, 'light')]:
                                exercise(browser, url, fixture, label, width, theme, args.screenshots, args.baseline)
                                if args.baseline:
                                    return
                        capability_gating(browser, base, fixture)
                        for label, url in [('node', base), ('hub', f'http://127.0.0.1:{hub.port}')]:
                            if not args.only or args.only == label:
                                exercise_live_prompt(browser, url, fixture, label, args.screenshots)
                    finally:
                        browser.close()
            recover_native_receipt(root, args.binary, env, fixture)
            exercise_old_prompt_ids(root, args.binary, env, fixture, port, args.screenshots)
        finally:
            stop_private_sdkhosts(root)
    print('Kiro message fork browser: PASS')


if __name__ == '__main__':
    main()
