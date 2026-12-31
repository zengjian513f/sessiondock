#!/usr/bin/env python3
"""Claude native SDK browser contract, using a private fake CLI only.

Requires already built SessionDock, Hub and ptyhost binaries. This suite never
builds Rust, calls a real provider or reads a real CLI home. Mode restoration
uses a private PTY running a fixed synthetic shell loop.
"""
from __future__ import annotations

import argparse
from sdk_usage_fixtures import select_sdk_model, assert_inline_usage, assert_usage_outside_menu, close_more, refresh_usage, reveal
import base64
import json
from pathlib import Path
from urllib.parse import quote, urlencode
import re
import tempfile
import time
import uuid

from claude_sdk_fixtures import ClaudeFixture, MonotonicClock, native_uid, project_key
from sdk_send_gesture_fixtures import click_native_steer
from history_fixtures import BINARY


def post(page, method, body, *, ok=True):
    result = page.evaluate("""async ({method,body}) => {
      const response = await fetch('/api/native-sdk/' + method, {
        method:'POST', headers:{'Content-Type':'application/json'}, body:JSON.stringify(body)});
      return {status:response.status, body:await response.json()};
    }""", {"method": method, "body": body})
    if ok:
        assert 200 <= result["status"] < 300 and result["body"].get("ok") is not False, result
    return result["body"]


def receipt(body):
    return body["raw"] if "uid" not in body and isinstance(body.get("raw"), dict) and "uid" in body["raw"] else body


def snapshot(page, uid):
    return page.evaluate(r"""async uid => {
      const controller = new AbortController();
      const timer = setTimeout(() => controller.abort(), 10000);
      try {
        const response = await fetch('/api/native-sdk/events?uid=' + encodeURIComponent(uid), {signal:controller.signal});
        if (!response.ok) throw Error('SSE HTTP ' + response.status);
        const reader = response.body.getReader(), decoder = new TextDecoder();
        let buffer = '';
        while (true) {
          const {done,value} = await reader.read();
          if (done) throw Error('SSE closed before snapshot');
          buffer += decoder.decode(value,{stream:true}).replace(/\r/g,'');
          let end;
          while ((end = buffer.indexOf('\n\n')) >= 0) {
            const event = buffer.slice(0,end); buffer = buffer.slice(end+2);
            const data = event.split('\n').filter(s => s.startsWith('data:')).map(s=>s.slice(5).trim()).join('\n');
            if (data) {
              const frame = JSON.parse(data);
              if (frame.type === 'snapshot') { await reader.cancel(); return frame; }
            }
          }
        }
      } finally { clearTimeout(timer); controller.abort(); }
    }""", uid)


def wait_snapshot(page, uid, predicate):
    deadline = time.monotonic() + 15
    last = None
    while time.monotonic() < deadline:
        last = snapshot(page, uid)
        if predicate(last["raw"]):
            return last
        page.wait_for_timeout(50)
    raise AssertionError("native snapshot condition not reached: " + json.dumps(last, ensure_ascii=False))


def start_sdk_if_needed(page):
    # SDK starts only from the explicit footer action; clicking the editor never starts it.
    page.wait_for_function('!SdkView.discovering')
    action = page.locator('#sdk-composer .composer-run-action')
    if action.is_visible():
        action.click()


def open_sdk(page, fixture, expect, uid=None):
    uid = uid or fixture.uid
    card = page.locator(f'#side .item[data-uid="{uid}"]')
    expect(card).to_be_attached()
    if not card.is_visible():
        # Reload can restore the mobile detail before its back button renders.
        back = page.locator('#detail .mobile-back')
        expect(back).to_be_visible()
        back.click()
    page.locator(f'#side .item[data-uid="{uid}"]').click()
    expect(page.locator("#a-sdk")).to_be_visible()
    page.locator("#a-sdk").click()
    start_sdk_if_needed(page)
    expect(page.locator("#sdk-input")).to_be_visible()
    expect(page.locator("#sdk-send")).to_be_enabled()
    page.wait_for_function("uid => NativeSdkView.connected && NativeSdkView.uid === uid",arg=uid)


def send(page, text, *, queue=False):
    page.locator("#sdk-input").fill(text)
    page.locator("#sdk-send").click(modifiers=["Shift"] if queue else [])


def confirm_permission_after_receipt(page, mode, capture, layout):
    from playwright.sync_api import expect
    draft = '保留这条草稿'
    editor = page.locator('#sdk-input')
    editor.fill(draft)
    # Delay painting the native confirmation while the real settings response arrives.
    gate = page.evaluate_handle("""mode => {
      const view = NativeSdkView, apply = view.applySnapshot;
      const gate = {view, apply, latest: null};
      view.applySnapshot = function(raw) {
        if (raw.settings?.permission_mode === mode) gate.latest = raw;
        else apply.call(this, raw);
      };
      return gate;
    }""", mode)
    permission = reveal(page, '#native-sdk-permission_mode')
    feedback = page.locator('.native-sdk-pane .sdk-input-feedback')
    send_button = page.locator('#sdk-send')
    try:
        with page.expect_response(lambda response: response.url.endswith('/api/native-sdk/settings')) as result:
            permission.select_option(mode)
        receipt = result.value.json()
        assert receipt['configured'] and receipt['settings']['permission_mode'] == mode, receipt
        expect(permission).to_be_disabled()
        expect(send_button).to_be_disabled()
        expect(send_button).to_have_attribute('title', '正在确认设置，确认后可以发送。')
        expect(feedback).to_have_text('设置已交给原生确认')
        close_more(page)
        capture(page, f'claude-sdk-{layout}-settings-pending.png')
        page.wait_for_function('gate => !!gate.latest', arg=gate)
    finally:
        gate.evaluate("""({view, apply, latest}) => {
          view.applySnapshot = apply;
          if (latest) apply.call(view, latest);
        }""")
        gate.dispose()
    expect(permission).to_be_enabled()
    expect(permission).to_have_value(mode)
    expect(send_button).to_be_enabled()
    assert '正在确认设置' not in (send_button.get_attribute('title') or ''), send_button.get_attribute('title')
    expect(feedback).to_be_hidden()
    expect(editor).to_have_value(draft)
    capture(page, f'claude-sdk-{layout}-settings-confirmed.png')
    editor.fill('')


def delta_burst(page, fixture, expect, *, thinking_frames=0):
    parts = [f"[{i:03}]" + ("界🙂" if i in (0, 149, 150, 299) else "") for i in range(300)]
    thinking = "".join(parts[:thinking_frames])
    expected = "".join(parts[thinking_frames:])
    # Count on the actual page subscription, before the renderer can coalesce paints.
    probe = page.evaluate_handle("""() => {
      const es = NativeSdkView.es;
      const counts = {};
      const listen = event => {
        const {type} = JSON.parse(event.data);
        counts[type] = (counts[type] || 0) + 1;
      };
      es.addEventListener('sdk', listen);
      return {es, counts, listen};
    }""")
    gate = fixture.root / 'delta-burst-hold'
    checkpoints = [(i, fixture.root / f'delta-burst-{i}') for i in (74, 224)]
    try:
        gate.touch()
        for _, checkpoint in checkpoints:
            checkpoint.touch()
        send(page, 'delta burst')
        for i, checkpoint in checkpoints:
            first = thinking_frames if i >= thinking_frames else 0
            page.wait_for_function('text => NativeSdkView.raw.items.some(item => item.text === text)',
                                   arg=''.join(parts[first:i + 1]))
            checkpoint.unlink()
        expect(page.locator('.sdk-live').get_by_text(expected, exact=True)).to_be_visible(timeout=15000)
        assert page.evaluate('NativeSdkView.running'), 'expected the quiet, live stdout edge'
        gate.unlink()
        page.wait_for_function("""([answer, thinking]) => {
          const has = (role, text) => NativeSdkView.raw.items.some(item => item.role === role && item.text === text);
          return !NativeSdkView.running && has('assistant', answer) && (!thinking || has('thinking', thinking));
        }""", arg=[expected, thinking])
        counts = probe.evaluate("""probe => {
          if (NativeSdkView.es !== probe.es) throw Error('SDK stream reconnected during burst');
          return probe.counts;
        }""")
        print(f'{page.evaluate("NativeSdkView.uid")} 300 frames, SSE {counts}', flush=True)
        assert counts.get('snapshot', 0) + counts.get('snapshot_delta', 0) > 0, counts
        assert sum(counts.values()) <= 100, counts
    finally:
        gate.unlink(missing_ok=True)
        for _, checkpoint in checkpoints:
            checkpoint.unlink(missing_ok=True)
        probe.evaluate("p => p.es.removeEventListener('sdk', p.listen)")
        probe.dispose()


def browser_check(fixture, base, screenshots, browser):
    from playwright.sync_api import expect
    def capture(page, name):
        if screenshots:
            screenshots.mkdir(parents=True, exist_ok=True)
            page.screenshot(path=str(screenshots / name), full_page=True)
    context = browser.new_context(viewport={"width": 1280, "height": 900}, color_scheme='light', service_workers="block")
    try:
        page = context.new_page()
        errors = []
        page.on('pageerror', lambda error: errors.append(str(error)))
        turns = []
        settings = []
        usage_requests = []
        page.on("request", lambda request: turns.append(request.post_data_json)
                if request.method == "POST" and "/api/native-sdk/turn" in request.url else None)
        page.on("request", lambda request: settings.append(request.post_data_json)
                if request.method == "POST" and "/api/native-sdk/settings" in request.url else None)
        page.on("request", lambda request: usage_requests.append(request.post_data_json)
                if request.method == "POST" and "/api/native-sdk/usage" in request.url else None)
        page.route('**/api/native-sdk/models', lambda route: route.fulfill(json={'ok': True, 'raw': {'models': [
            {'id': 'fake-claude', 'name': 'Synthetic Claude', 'efforts': ['low', 'high']},
            {'id': 'fake-claude-alt', 'name': 'Synthetic Claude Alternate', 'efforts': ['low', 'high']},
        ]}}))
        page.goto(base, wait_until="networkidle")
        page.locator(f'#side .item[data-uid="{fixture.uid}"]').click()
        expect(page.locator('#a-sdk')).to_be_visible()
        page.locator('#a-sdk').click()
        page.wait_for_function('!SdkView.discovering')
        expect(page.locator('#sdk-send')).to_be_disabled()
        expect(page.locator('#sdk-send')).to_have_attribute('title', 'SDK 未运行，请先启动。')
        open_sdk(page, fixture, expect)
        assert len(fixture.frames("spawn")) == 1
        deadline = time.monotonic() + 10
        while not any((req or {}).get('refresh') == 'auto' for req in usage_requests):
            assert time.monotonic() < deadline, f'Claude initial open did not request usage refresh=auto: {usage_requests}'
            page.wait_for_timeout(50)
        select_sdk_model(page, 'fake-claude-alt')
        select_sdk_model(page, 'fake-claude')
        expect(page.locator('#sdk-model')).to_be_enabled()
        page.locator('#sdk-effort').select_option('high')
        expect(page.locator('#sdk-send')).to_be_enabled()
        assert not fixture.frames('user'), 'selection submitted a native user message'
        assert any(frame['request'].get('model') == 'fake-claude' for frame in fixture.frames('control_request'))
        assert any(frame['request'].get('settings',{}).get('effortLevel') == 'high' for frame in fixture.frames('control_request'))
        send(page, "hello from browser")
        expect(page.locator(".sdk-live")).to_contain_text("Claude synthetic final hello from browser")
        final = wait_snapshot(page, fixture.uid, lambda raw: not raw["running"])
        assert final["raw"]["session_id"] == fixture.sid
        ids = [item["id"] for item in final["raw"]["items"]]
        assert len(ids) == len(set(ids)), ids
        assert len([frame for frame in fixture.frames("user") if frame["message"]["content"] == "hello from browser"]) == 1
        post(page, "turn", turns[-1])
        assert len([frame for frame in fixture.frames("user") if frame["message"]["content"] == "hello from browser"]) == 1
        refresh_usage(page)
        footer = page.locator('.native-sdk-pane .sdk-status-row > .sdk-gauges')
        expect(footer).to_have_attribute('title', re.compile(r'上下文：已用 0\.6%'))
        assert_usage_outside_menu(page)
        usage = wait_snapshot(page, fixture.uid, lambda raw: raw.get('usage', {}).get('tokens', {}).get('total_tokens') == 160)['raw']['usage']
        assert usage['tokens'] == {'input': 100, 'output': 20, 'reasoning': 5, 'cache': {'read': 30, 'write': 10}, 'total_tokens': 160}, usage
        assert usage['cost_usd'] == .01 and usage['context']['used_tokens'] == 1200, usage
        assert usage['context']['max_tokens'] == 200000 and usage['context']['percent'] == .6, usage
        capture(page, 'claude-sdk-wide-light-usage.png')
        # Multiple assistant blocks and a repeated HTTP acknowledgement never
        # add the cumulative native modelUsage a second time.
        confirm_permission_after_receipt(page, 'plan', capture, 'wide-light')
        reveal(page, '#native-sdk-fast_mode').select_option('true')
        wait_snapshot(page, fixture.uid, lambda raw: raw.get('settings', {}).get('fast_mode') is True)
        expect(page.locator('#native-sdk-fast_mode')).to_have_value('true')
        configured = dict(settings[-1])
        before = len([f for f in fixture.frames('control_request') if f['request']['subtype'] == 'apply_flag_settings'])
        post(page, 'settings', configured)
        assert len([f for f in fixture.frames('control_request') if f['request']['subtype'] == 'apply_flag_settings']) == before
        capture(page, 'claude-sdk-wide-light-settings.png')
        close_more(page)

        send(page, "hold")
        expect(page.locator(".sdk-live")).to_contain_text("streaming Claude progress")
        wait_snapshot(page, fixture.uid, lambda raw: raw["running"])
        accepted = dict(turns[-1])
        post(page, "turn", accepted)
        # Browser and individual SSE consumers can leave while work continues.
        original = snapshot(page, fixture.uid)["raw"]["progress"]["request_id"]
        response = click_native_steer(page, "live guidance", screenshots)
        post(page, "steer", response.request.post_data_json)
        expect(page.locator(".sdk-live").get_by_text("live guidance", exact=True)).to_have_count(1)
        send(page, "queued guidance", queue=True)
        queued = page.locator(".sdk-queued").filter(has_text="queued guidance")
        queued.get_by_role("button", name="立即引导", exact=True).click()
        expect(queued).to_have_count(0)
        expect(page.locator(".sdk-live").get_by_text("queued guidance", exact=True)).to_have_count(1)
        assert snapshot(page, fixture.uid)["raw"]["progress"]["request_id"] == original
        assert [f["message"]["content"] for f in fixture.frames("user") if f.get("priority") == "next"] == [
            "live guidance", "queued guidance"]
        context.close()
        context = browser.new_context(viewport={"width": 390, "height": 844}, color_scheme='dark', service_workers="block")
        page = context.new_page()
        page.on('pageerror', lambda error: errors.append(str(error)))
        compacts = []
        page.on('request', lambda request: compacts.append(request.post_data_json)
                if request.method == 'POST' and '/api/native-sdk/compact' in request.url else None)
        page.goto(base, wait_until="networkidle")
        open_sdk(page, fixture, expect)
        assert snapshot(page, fixture.uid)["raw"]["running"] is True
        assert len(fixture.frames("spawn")) == 1, "reload launched another independent runtime"
        assert len([frame for frame in fixture.frames("user") if frame["message"]["content"] == "hold"]) == 1
        confirm_permission_after_receipt(page, 'default', capture, 'mobile-dark')
        page.locator("#sdk-stop").click()
        expect(page.locator(".sdk-live")).to_contain_text("Claude interrupted")
        wait_snapshot(page, fixture.uid, lambda raw: not raw["running"])
        assert any(frame["request"]["subtype"] == "interrupt" for frame in fixture.frames("control_request"))

        # Slash command /plan sets Claude's permission_mode; Unix paths send as normal prompts.
        send(page, '/plan extra text')
        expect(page.locator('.native-sdk-pane .sdk-input-feedback')).to_contain_text('/plan')
        expect(page.locator('#sdk-input')).to_have_value('/plan extra text')
        with page.expect_response(lambda response: response.url.endswith('/api/native-sdk/settings') and response.request.method == 'POST') as plan_response:
            send(page, '/plan')
        assert plan_response.value.ok, plan_response.value.text()
        assert plan_response.value.request.post_data_json.get('permission_mode') == 'plan', plan_response.value.request.post_data_json
        wait_snapshot(page, fixture.uid, lambda raw: raw.get('settings', {}).get('permission_mode') == 'plan')
        expect(page.locator('#sdk-input')).to_have_value('')

        send(page, '/tmp/workspace/a.txt')
        expect(page.locator('.sdk-live')).to_contain_text('Claude synthetic final /tmp/workspace/a.txt')
        wait_snapshot(page, fixture.uid, lambda raw: not raw['running'])
        expect(page.locator('#sdk-input')).to_have_value('')
        assert fixture.frames('user')[-1]['message']['content'] == '/tmp/workspace/a.txt'

        send(page, "approval")
        request = wait_snapshot(page, fixture.uid, lambda raw: bool(raw["requests"]))["raw"]["requests"][0]
        assert request["type"] == "approval" and request["input"]["command"] == "printf synthetic"
        page.reload(wait_until="networkidle")
        open_sdk(page, fixture, expect)
        assert snapshot(page, fixture.uid)["raw"]["requests"][0]["key"] == request["key"]
        # Native request answers use exact keys and explicit decisions; generic
        # UI rendering is owned by the primary reviewer's shared browser suite.
        post(page, "respond", {"uid": fixture.uid, "key": request["key"], "result": {"behavior": "deny"}})
        expect(page.locator(".sdk-live")).to_contain_text("Claude synthetic final approval")
        denied = wait_snapshot(page, fixture.uid, lambda raw: not raw["running"])
        tools = [row for row in denied["raw"]["items"] if row["role"] == "tool"]
        assert any(row.get("result", {}).get("error") is True and "denied" in row["result"]["text"] for row in tools), tools

        send(page, "question")
        request = wait_snapshot(page, fixture.uid, lambda raw: bool(raw["requests"]))["raw"]["requests"][0]
        assert request["type"] == "question" and request["questions"][0]["multiSelect"] is False
        post(page, "respond", {"uid": fixture.uid, "key": request["key"], "result": {"answers": {"Choose a synthetic answer?": "Beta"}}})
        expect(page.locator(".sdk-live")).to_contain_text("Claude synthetic final question")
        wait_snapshot(page, fixture.uid, lambda raw: not raw["running"])
        assert any("Beta" in json.dumps(frame) for frame in fixture.frames("control_response"))

        send(page, 'elicitation')
        form = page.locator('[data-sdk-request]').filter(has_text='Synthetic MCP form')
        expect(form).to_be_visible()
        form.get_by_label('Synthetic choice', exact=True).select_option('Beta')
        expect(form.get_by_label('Synthetic enabled', exact=True)).to_be_checked()
        form.get_by_label('Synthetic enabled', exact=True).uncheck()
        form.get_by_label('Synthetic count', exact=True).fill('3')
        capture(page, 'claude-sdk-mobile-dark-elicitation.png')
        form.get_by_role('button', name='提交', exact=True).click()
        expect(page.locator('.sdk-live')).to_contain_text('Claude synthetic final elicitation')
        wait_snapshot(page, fixture.uid, lambda raw: not raw['running'])
        elicited = [f['response'].get('response') for f in fixture.frames('control_response') if f['response'].get('response', {}).get('action') == 'accept']
        assert {'action': 'accept', 'content': {'choice': 'Beta', 'enabled': False, 'count': 3}} in elicited, elicited

        send(page, 'elicitation-url')
        form = page.locator('[data-sdk-request]').filter(has_text='Synthetic MCP form')
        expect(form.get_by_role('link', name='打开授权页面')).to_have_attribute('href', 'https://example.invalid/authorize')
        form.get_by_role('button', name='取消', exact=True).click()
        expect(page.locator('.sdk-live')).to_contain_text('Claude synthetic final elicitation-url')
        wait_snapshot(page, fixture.uid, lambda raw: not raw['running'])

        send(page, 'dialog')
        dialog = page.locator('[data-sdk-request]').filter(has_text='Synthetic fallback choice')
        expect(dialog).to_be_visible()
        dialog.get_by_role('button', name='修改输入', exact=True).click()
        expect(page.locator('.sdk-live')).to_contain_text('Claude synthetic final dialog')
        wait_snapshot(page, fixture.uid, lambda raw: not raw['running'])
        assert any(f['response'].get('response') == {'behavior': 'completed', 'result': 'edit_prompt'} for f in fixture.frames('control_response'))

        page.locator('#sdk-add').click()
        with page.expect_file_chooser() as chooser:
            page.locator('#sdk-attach-menu [data-attach=image]').click()
        image = base64.b64decode('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII=')
        chooser.value.set_files({'name': 'synthetic-image.png', 'mimeType': 'image/png', 'buffer': image})
        expect(page.locator('#sdk-compose-items')).to_contain_text('synthetic-image.png')
        send(page, 'image from browser')
        expect(page.locator('.sdk-live')).to_contain_text('Claude synthetic final image from browser')
        wait_snapshot(page, fixture.uid, lambda raw: not raw['running'])
        prompt = fixture.frames('user')[-1]['message']['content']
        assert isinstance(prompt, str), prompt
        assert 'synthetic-image.png' in prompt and 'sessiondock_attachments' in prompt, prompt
        assert list(fixture.cwd.rglob('synthetic-image.png'))

        send(page, 'retry')
        wait_snapshot(page, fixture.uid, lambda raw: (raw.get('retry') or {}).get('attempt') == 1)
        expect(page.locator('.sdk-pane #sdk-status-menu')).to_contain_text('重试')
        expect(page.locator('.sdk-live')).to_contain_text('Claude synthetic final retry')
        wait_snapshot(page, fixture.uid, lambda raw: not raw['running'])

        send(page, 'rate-limit')
        expect(page.locator('.sdk-live')).to_contain_text('Claude synthetic final rate-limit')
        wait_snapshot(page, fixture.uid, lambda raw: raw.get('usage', {}).get('rate_limit_event', {}).get('status') == 'allowed_warning' and not raw['running'])
        reveal(page, '[data-sdk-action=compact]').click()
        compact = wait_snapshot(page, fixture.uid, lambda raw: (raw.get('compact') or {}).get('state') == 'success' and not raw['running'])
        assert compact['raw']['compact']['state'] == 'success'
        wait_snapshot(page, fixture.uid, lambda raw: raw.get('usage', {}).get('context', {}).get('used_tokens') == 200)
        assert len([f for f in fixture.frames('user') if f['message']['content'] == '/compact']) == 1
        post(page, 'compact', compacts[-1])
        assert len([f for f in fixture.frames('user') if f['message']['content'] == '/compact']) == 1, 'retried compact ran twice'

        with page.expect_response(lambda response: response.url.endswith('/api/native-sdk/compact') and response.request.method == 'POST') as compact_with_arg:
            send(page, '/compact 保留结论')
        assert compact_with_arg.value.ok, compact_with_arg.value.text()
        assert compact_with_arg.value.request.post_data_json.get('instructions') == '保留结论', compact_with_arg.value.request.post_data_json
        expect(page.locator('#sdk-input')).to_have_value('')
        wait_snapshot(page, fixture.uid, lambda raw: not raw['running'])
        assert any(f['message']['content'] == '/compact 保留结论' for f in fixture.frames('user'))

        send(page, 'usage-unavailable')
        expect(page.locator('.sdk-live')).to_contain_text('Claude synthetic final usage-unavailable')
        refresh_usage(page)
        degraded = wait_snapshot(page, fixture.uid, lambda raw: bool(raw.get('usage_errors')) and not raw['running'])['raw']
        assert degraded['usage']['context']['used_tokens'] == 200 and not degraded['error'], degraded
        expect(page.locator('.native-sdk-pane .sdk-status-row > .sdk-gauges')).to_have_attribute(
            'title', re.compile('synthetic experimental usage unavailable'))
        capture(page, 'claude-sdk-mobile-dark-usage-unavailable.png')
        send(page, "error")
        error = wait_snapshot(page, fixture.uid, lambda raw: bool(raw.get("error")))
        assert "synthetic native execution failure" in error["raw"]["error"]
        assert error['raw']['usage']['tokens'] == degraded['usage']['tokens'], error['raw']['usage']
        assert error['raw']['usage']['cost_usd'] == degraded['usage']['cost_usd'], error['raw']['usage']
        assert error['raw']['error_kind'] == 'turn'

        # Forking is a native lazy resume, frozen at a real chain UUID. The
        # provider writes the branch on its first actual browser input.
        source_text = fixture.path.read_text()
        source_rows = [json.loads(line) for line in source_text.splitlines()]
        with page.expect_response(lambda response: '/api/native-sdk/fork' in response.url) as forked:
            send(page, '/fork')
            page.locator('dialog.app-popup[open]').get_by_role('button', name='分支', exact=True).click()
        full = receipt(forked.value.json())
        full_request = forked.value.request.post_data_json
        full_path = fixture.path.with_name(full['session_id'] + '.jsonl')
        assert full['uid'] != fixture.uid and not full_path.exists(), full
        assert full['session']['sdk_fork']['resume_at'] == source_rows[-1]['uuid'], full
        page.wait_for_function('uid => NativeSdkView.connected && NativeSdkView.uid === uid', arg=full['uid'])
        send(page, 'browser full native fork')
        expect(page.locator('.sdk-live')).to_contain_text('Claude synthetic final browser full native fork')
        wait_snapshot(page, full['uid'], lambda raw: not raw['running'])
        assert fixture.path.read_text() == source_text
        full_rows = [json.loads(line) for line in full_path.read_text().splitlines()]
        assert all(row['sessionId'] == full['session_id'] for row in full_rows)
        assert [row['uuid'] for row in full_rows[:len(source_rows)]] == [row['uuid'] for row in source_rows]
        assert receipt(post(page, 'fork', full_request))['uid'] == full['uid']
        expect(page.locator('.sdk-history')).to_contain_text('earlier synthetic Claude answer')
        capture(page, 'claude-sdk-mobile-dark-full-fork.png')

        open_sdk(page, fixture, expect)
        first_user = next(row for row in source_rows if row.get('message', {}).get('content') == 'hello from browser')
        bubble = page.locator(f'.sdk-live [data-sdk-item="{first_user["uuid"]}"]')
        with page.expect_response(lambda response: '/api/native-sdk/fork' in response.url) as forked:
            bubble.get_by_role('button', name='从此处之前分支', exact=True).click()
            page.locator('dialog.app-popup[open]').get_by_role('button', name='分支', exact=True).click()
        partial = receipt(forked.value.json())
        assert partial['session']['sdk_fork']['resume_at'] == first_user['parentUuid'], partial
        page.wait_for_function('uid => NativeSdkView.connected && NativeSdkView.uid === uid', arg=partial['uid'])
        send(page, 'browser native fork before message')
        expect(page.locator('.sdk-live')).to_contain_text('Claude synthetic final browser native fork before message')
        wait_snapshot(page, partial['uid'], lambda raw: not raw['running'])
        partial_rows = [json.loads(line) for line in fixture.path.with_name(partial['session_id'] + '.jsonl').read_text().splitlines()]
        assert any(row.get('uuid') == 'seed-u' for row in partial_rows)
        assert not any(row.get('uuid') == first_user['uuid'] for row in partial_rows)
        assert fixture.path.read_text() == source_text
        assert len([row for row in fixture.frames('spawn') if '--fork-session' in row['args']]) == 2
        open_sdk(page, fixture, expect)

        # Creation has a native UUID and real path-derived UID, but no placeholder.
        created = receipt(post(page, "create", {"source": "claude", "request_id": "create-one", "cwd": str(fixture.cwd),
            "model": "fake-claude", "effort": "low"}))
        identity = uuid.UUID(created["session_id"])
        assert str(identity) == created["session_id"] and identity.version == 4 and identity.variant == uuid.RFC_4122, created
        path = fixture.projects / project_key(fixture.cwd) / (created["session_id"] + ".jsonl")
        assert created["uid"] == native_uid(path) and not path.exists(), created
        again = receipt(post(page, "create", {"source": "claude", "request_id": "create-one", "cwd": str(fixture.cwd),
            "model": "fake-claude", "effort": "low"}))
        assert again["uid"] == created["uid"]
        post(page, "open", {"uid": created["uid"]})
        assert not path.exists(), "open/initialize wrote a fake native history"
        post(page, "turn", {"uid": created["uid"], "request_id": "new-first-turn", "text": "created in SDK"})
        wait_snapshot(page, created["uid"], lambda raw: not raw["running"] and bool(raw["items"]))
        assert path.is_file()
        assert json.loads(path.read_text().splitlines()[0])["sessionId"] == created["session_id"]
        page.reload(wait_until='networkidle')
        open_sdk(page, fixture, expect, created['uid'])
        first = next(row for row in snapshot(page, created['uid'])['raw']['items'] if row['role'] == 'user')
        bubble = page.locator(f'.sdk-live [data-sdk-item="{first["id"]}"]')
        with page.expect_response(lambda response: '/api/native-sdk/fork' in response.url) as forked:
            bubble.get_by_role('button', name='从此处之前分支', exact=True).click()
            page.locator('dialog.app-popup[open]').get_by_role('button', name='分支', exact=True).click()
        empty = receipt(forked.value.json())
        assert empty['session']['sdk_fork']['empty'] is True, empty
        page.wait_for_function('uid => NativeSdkView.connected && NativeSdkView.uid === uid', arg=empty['uid'])
        send(page, 'browser native fork before first message')
        expect(page.locator('.sdk-live')).to_contain_text('Claude synthetic final browser native fork before first message')
        wait_snapshot(page, empty['uid'], lambda raw: not raw['running'])
        empty_rows = [json.loads(line) for line in path.with_name(empty['session_id'] + '.jsonl').read_text().splitlines()]
        assert not any(row.get('message', {}).get('content') == 'created in SDK' for row in empty_rows)

        # Simulate an independently running TUI in the private proc tree. It is
        # observed and rejected, with no signals or replacement process.
        independent = fixture.root / "proc/424242"
        independent.mkdir()
        (independent / "cmdline").write_bytes(("claude\0--resume\0" + created["session_id"] + "\0").encode())
        (independent / "stat").write_text("424242 (claude) S 1 " + " ".join(["0"] * 17) + " 100\n")
        conflict = post(page, "turn", {"uid": created["uid"], "request_id": "busy", "text": "must not send"}, ok=False)
        assert "busy" in json.dumps(conflict) or "independent" in json.dumps(conflict), conflict
        assert not any(frame["message"]["content"] == "must not send" for frame in fixture.frames("user"))
        assert (independent / "stat").is_file(), "independent writer was modified"

        capture(page, 'claude-sdk-mobile.png')
        assert not errors, errors
        assert not list((fixture.root / "host").glob("*.session")), "SDK path started a PTY"
    finally:
        context.close()


def idle_check(fixture, base, clock, screenshots=None, browser=None):
    from playwright.sync_api import expect
    control = browser.new_context(service_workers='block')
    try:

        def wake():
            assert control.request.get(base + '/api/health').ok
            time.sleep(.1)

        def open_page():
            context = browser.new_context(viewport={'width':1280, 'height':900}, service_workers='block')
            page = context.new_page()
            page.goto(base, wait_until='networkidle')
            open_sdk(page, fixture, expect)
            return context, page

        def loaded():
            return fixture.uid in control.request.get(base + '/api/live').json()['sdk_uids']

        context, page = open_page()
        reveal(page, '#native-sdk-permission_mode').select_option('plan')
        expect(page.locator('#native-sdk-permission_mode')).to_have_value('plan')
        reveal(page, '#native-sdk-fast_mode').select_option('true')
        expect(page.locator('#native-sdk-fast_mode')).to_have_value('true')
        close_more(page)
        send(page, 'hold')
        wait_snapshot(page, fixture.uid, lambda raw: raw['running'])
        first_pid = fixture.frames('spawn')[-1]['pid']
        context.close()
        clock.advance(650)
        wake()
        assert loaded(), 'active native turn was reaped without a subscriber'
        context, page = open_page()
        page.locator('#sdk-stop').click()
        expect(page.locator('.sdk-live')).to_contain_text('Claude interrupted')
        wait_snapshot(page, fixture.uid, lambda raw: not raw['running'])

        send(page, 'approval')
        expect(page.locator('[data-sdk-request]')).to_be_visible()
        context.close()
        clock.advance(650)
        wake()
        assert loaded(), 'pending native approval was reaped'
        context, page = open_page()
        page.locator('[data-sdk-request]').get_by_role('button', name='拒绝', exact=True).click()
        expect(page.locator('.sdk-live')).to_contain_text('Claude synthetic final approval')
        wait_snapshot(page, fixture.uid, lambda raw: not raw['running'])

        send(page, 'background')
        raw = wait_snapshot(page, fixture.uid, lambda raw: not raw['running'] and bool(raw['background_tasks']))['raw']
        assert raw['background_commands'] == [{'task': 'synthetic-background', 'command': 'printf synthetic',
                                               'description': 'Synthetic native background job'}], raw
        messages = base + '/api/messages/' + quote(fixture.uid, safe='')
        native = page.request.get(messages).json()['meta']
        commands = native['background_commands']
        assert [command['task'] for command in commands] == ['synthetic-background'], native
        log = commands[0]['ref']
        text = page.request.get(base + '/api/session/file?' + urlencode({'uid': fixture.uid, 'ref': log}))
        assert text.ok and text.text() == 'first native Claude log line\n', text.status
        timers = {timer['task']: timer for timer in native['background_timers']}
        assert set(timers) == {'cron-alpha', 'cron-beta'}, timers
        assert timers['cron-alpha']['schedule'] == '*/15 * * * *' and timers['cron-alpha']['due_at'].startswith('2030-'), timers
        assert timers['cron-beta']['prompt'] == 'Carried Claude timer', timers
        for label, footer in (
            ('sdk', page.locator('#sdk-composer .sdk-status-row')),
            ('conversation', page.locator('#conversation-status')),
        ):
            if label == 'conversation':
                page.locator('#a-chat').click()
            footer.get_by_role('button', name='后台任务 3', exact=True).click()
            menu = footer.get_by_role('dialog', name='后台任务')
            expect(menu).to_contain_text('Carried Claude timer')
            menu.get_by_role('button', name='printf synthetic', exact=False).click()
            dialog = page.get_by_role('dialog', name='后台输出')
            expect(dialog.get_by_label('日志输出')).to_contain_text('first native Claude log line')
            expect(dialog.get_by_role('link', name='下载完整日志')).to_be_visible()
            if screenshots:
                page.screenshot(path=str(screenshots / f'claude-background-{label}.png'))
            dialog.get_by_role('button', name='关闭').click()
        context.close()
        clock.advance(650)
        wake()
        assert loaded(), 'native background task was reaped after the main result'
        context, page = open_page()
        send(page, 'finish-background')
        raw = wait_snapshot(page, fixture.uid, lambda raw: not raw['running'] and not raw['background_tasks'])['raw']
        assert raw['background_commands'] == [], raw
        native = page.request.get(messages).json()['meta']
        assert not native.get('background_commands') and [r['task'] for r in native['background_timers']] == ['cron-alpha'], native
        clock.advance(650)
        wake()
        assert loaded(), 'observed native runtime was reaped'
        assert len(fixture.frames('spawn')) == 1
        context.close()

        clock.advance(31)
        wake()
        clock.advance(3601)
        wake()
        assert loaded(), 'quiet native runtime was reclaimed after page close'
        context, page = open_page()
        assert len(fixture.frames('spawn')) == 1
        assert fixture.frames('spawn')[-1]['pid'] == first_pid
        send(page, 'browser resumed after idle')
        expect(page.locator('.sdk-live')).to_contain_text('Claude synthetic final browser resumed after idle')
        resumed = wait_snapshot(page, fixture.uid, lambda raw: not raw['running'])['raw']
        assert resumed['settings']['permission_mode'] == 'plan' and resumed['settings']['fast_mode_state'] == 'on', resumed['settings']
        context.close()
    finally:
        control.close()


def fork_restart_check(fixture, binary, browser):
    from playwright.sync_api import expect
    failure = fixture.root / 'fork-initialize-fail-once'
    failure.write_text('synthetic transport failure')
    launcher = json.loads(fixture.launcher.read_text())
    launcher['profiles'][0]['env']['SESSIONDOCK_FAKE_FORK_FAIL_ONCE'] = str(failure)
    fixture.launcher.write_text(json.dumps(launcher))
    original = fixture.path.read_text()
    if True:
        with fixture.server(binary, preserve_sdkhosts=True) as base:
            context = browser.new_context(service_workers='block')
            page = context.new_page()
            page.goto(base, wait_until='networkidle')
            open_sdk(page, fixture, expect)
            fork = page.locator('.sdk-history .msg[data-role="assistant"]').last.get_by_role('button', name='从此处创建分支', exact=True)
            with page.expect_response(lambda response: '/api/native-sdk/fork' in response.url) as failed:
                fork.click()
                page.locator('dialog.app-popup[open]').get_by_role('button', name='分支', exact=True).click()
            assert not failed.value.ok
            count = len(fixture.frames('spawn'))
            retried = post(page, 'fork', failed.value.request.post_data_json, ok=False)
            assert 'already attempted' in json.dumps(retried), retried
            assert len(fixture.frames('spawn')) == count, 'unknown native fork was dispatched twice'
            expect(page.locator('.sdk-pane .sdk-input-feedback')).to_contain_text('操作失败')
            fork = page.locator('.sdk-history .msg[data-role="assistant"]').last.get_by_role('button', name='从此处创建分支', exact=True)
            with page.expect_response(lambda response: '/api/native-sdk/fork' in response.url) as forked:
                fork.click()
                page.locator('dialog.app-popup[open]').get_by_role('button', name='分支', exact=True).click()
            assert forked.value.ok, forked.value.text()
            created = receipt(forked.value.json())
            request = forked.value.request.post_data_json
            path = fixture.path.with_name(created['session_id'] + '.jsonl')
            page.wait_for_function('uid => NativeSdkView.connected && NativeSdkView.uid === uid', arg=created['uid'])
            assert not path.exists(), 'pending fork inserted a placeholder transcript'
            context.close()
        with fixture.server(binary) as base:
            context = browser.new_context(service_workers='block')
            page = context.new_page()
            page.goto(base, wait_until='networkidle')
            open_sdk(page, fixture, expect, created['uid'])
            assert not path.exists()
            before = len(fixture.frames('spawn'))
            assert receipt(post(page, 'fork', request))['uid'] == created['uid']
            assert len(fixture.frames('spawn')) == before, 'persisted fork receipt created another child'
            resumed = fixture.frames('spawn')[-1]
            assert resumed['sid'] == created['session_id'] and '--fork-session' in resumed['args']
            assert '--resume=' + str(fixture.path) in resumed['args']
            send(page, 'browser pending fork restored after restart')
            expect(page.locator('.sdk-live')).to_contain_text('Claude synthetic final browser pending fork restored after restart')
            wait_snapshot(page, created['uid'], lambda raw: not raw['running'])
            rows = [json.loads(line) for line in path.read_text().splitlines()]
            assert any(row.get('uuid') == 'seed-u' for row in rows)
            assert fixture.path.read_text() == original
            context.close()


def startup_hooks_check(fixture, binary, foreign_kind, browser):
    from playwright.sync_api import expect
    launcher = json.loads(fixture.launcher.read_text())
    launcher['profiles'][0]['env']['SESSIONDOCK_FAKE_STARTUP_HOOKS'] = '1'
    fixture.launcher.write_text(json.dumps(launcher))
    with fixture.server(binary) as base:
        context = browser.new_context(service_workers='block')
        try:
            page = context.new_page()
            page.goto(base, wait_until='networkidle')
            open_sdk(page, fixture, expect)
            assert '--resume=' + str(fixture.path) in fixture.frames('spawn')[-1]['args']
            send(page, 'browser startup hook resume')
            expect(page.locator('.sdk-live')).to_contain_text('Claude synthetic final browser startup hook resume')
            wait_snapshot(page, fixture.uid, lambda raw: not raw['running'])
            assert 'startup-hook-must-not-project' not in page.locator('.sdk-pane').inner_text()
            send(page, 'foreign-identity-' + foreign_kind)
            expect(page.locator('.sdk-pane #sdk-status-menu')).to_contain_text('native stream session_id differs')
            raw = wait_snapshot(page, fixture.uid, lambda raw: raw.get('error_kind') == 'transport')['raw']
            assert raw['session_id'] == fixture.sid
            assert not any('FOREIGN_NATIVE_CONTENT' in json.dumps(row) for row in raw['items'])
            assert not raw['requests'], 'foreign approval crossed the native SID guard'
            expect(page.locator('[data-sdk-request]')).to_have_count(0)
        finally:
            context.close()


def startup_cancel_check(fixture, binary, browser):
    from playwright.sync_api import expect
    with fixture.server(binary) as base:
        context = browser.new_context(viewport={'width': 1280, 'height': 900}, service_workers='block')
        try:
            page = context.new_page()
            page.goto(base, wait_until='networkidle')
            open_sdk(page, fixture, expect)
            reveal(page, '#native-sdk-permission_mode').select_option('plan')
            wait_snapshot(page, fixture.uid, lambda raw: raw['settings'].get('permission_mode') == 'plan')
            close_more(page)

            stop = page.locator('#a-session-toggle')
            if not stop.is_visible():
                page.locator('#a-more').click()
            expect(stop).to_have_attribute('aria-label', '停止会话')
            with page.expect_response(lambda response: response.url.endswith('/api/native-sdk/stop')) as stopped:
                stop.click()
            assert stopped.value.ok, stopped.value.text()
            (fixture.root / 'cancel-startup-approval').touch()

            page.reload(wait_until='networkidle')
            open_sdk(page, fixture, expect)
            assert len(fixture.frames('spawn')) == 2
            controls = [frame['request'] for frame in fixture.frames('control_request')]
            assert [frame['mode'] for frame in controls if frame['subtype'] == 'set_permission_mode'] == ['plan', 'plan']
            raw = snapshot(page, fixture.uid)['raw']
            assert [card['key'] for card in raw['requests']] == ['startup-pending'], raw['requests']

            expect(page.locator('[data-sdk-request="startup-cancelled"]')).to_have_count(0)
            card = page.locator('[data-sdk-request="startup-pending"]')
            card.get_by_role('button', name='拒绝', exact=True).click()
            expect(card).to_have_count(0)
            send(page, 'browser startup cancellation')
            expect(page.locator('.sdk-live')).to_contain_text('Claude synthetic final browser startup cancellation')
            assert [frame['response']['request_id'] for frame in fixture.frames('control_response')] == ['startup-pending']
        finally:
            context.close()


def startup_failure_check(fixture, binary, screenshots=None, browser=None):
    from playwright.sync_api import expect
    launcher = json.loads(fixture.launcher.read_text())
    launcher['profiles'][0]['env']['SESSIONDOCK_FAKE_STARTUP_FAILURE'] = '1'
    fixture.launcher.write_text(json.dumps(launcher))
    with fixture.server(binary) as base:
        context = browser.new_context(service_workers='block')
        try:
            page = context.new_page()
            page.goto(base, wait_until='networkidle')
            page.locator(f'#side .item[data-uid="{fixture.uid}"]').click()
            page.locator('#a-sdk').click()
            start_sdk_if_needed(page)
            expect(page.locator('.sdk-pane #sdk-status-menu')).to_contain_text('command not found')
            expect(page.locator('.sdk-pane #sdk-status-menu')).to_contain_text('[redacted]')
            assert 'synthetic-startup-secret' not in page.locator('.sdk-pane .sdk-status').inner_text()
            assert not page.evaluate('NativeSdkView.connected')
            assert not fixture.frames('user'), 'startup failure submitted a model prompt'
            if screenshots:
                screenshots.mkdir(parents=True, exist_ok=True)
                page.screenshot(path=str(screenshots / 'claude-sdk-startup-error.png'), full_page=True)
        finally:
            context.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--binary", type=Path, default=BINARY)
    parser.add_argument("--screenshots", type=Path)
    args = parser.parse_args()
    from playwright.sync_api import expect, sync_playwright
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(headless=True, args=['--no-sandbox'])
        try:
            with tempfile.TemporaryDirectory(prefix='sessiondock-claude-burst-') as temporary:
                fixture = ClaudeFixture(Path(temporary))
                with fixture.server(args.binary) as base:
                    context = browser.new_context()
                    try:
                        page = context.new_page()
                        page.goto(base, wait_until='networkidle')
                        open_sdk(page, fixture, expect)
                        delta_burst(page, fixture, expect)
                    finally:
                        context.close()
            for kind in ('user', 'approval'):
                with tempfile.TemporaryDirectory(prefix='sessiondock-claude-sdk-startup-hooks-') as temporary:
                    startup_hooks_check(ClaudeFixture(Path(temporary)), args.binary, kind, browser)
            with tempfile.TemporaryDirectory(prefix='sessiondock-claude-sdk-startup-') as temporary:
                startup_failure_check(ClaudeFixture(Path(temporary)), args.binary, args.screenshots, browser)
            with tempfile.TemporaryDirectory(prefix='sessiondock-claude-sdk-startup-cancel-') as temporary:
                startup_cancel_check(ClaudeFixture(Path(temporary)), args.binary, browser)
            with tempfile.TemporaryDirectory(prefix="sessiondock-claude-sdk-") as temporary:
                fixture = ClaudeFixture(Path(temporary))
                with fixture.server(args.binary) as base:
                    browser_check(fixture, base, args.screenshots, browser)
            with tempfile.TemporaryDirectory(prefix='sessiondock-claude-sdk-idle-') as temporary:
                fixture = ClaudeFixture(Path(temporary))
                clock = MonotonicClock(Path(temporary))
                with fixture.server(args.binary, extra_env=clock.env) as base:
                    idle_check(fixture, base, clock, args.screenshots, browser)
            with tempfile.TemporaryDirectory(prefix='sessiondock-claude-sdk-fork-restart-') as temporary:
                fork_restart_check(ClaudeFixture(Path(temporary)), args.binary, browser)
        finally:
            browser.close()
    print("PASS Claude native SDK: browser send/stop, usage/settings/compact/image/requests, startup approval cancellation, native fork boundaries/source preservation/deduplication, quiet/active/request/task/subscriber survival and same-instance reopen")


if __name__ == "__main__":
    main()
