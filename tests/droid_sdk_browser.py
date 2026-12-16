#!/usr/bin/env python3
"""Droid read-model and SDK flow through Chromium, using an isolated JSON-RPC peer."""
import argparse
import json
import tempfile
import uuid
from sdk_usage_fixtures import refresh_native_sdk_models, select_sdk_model
from pathlib import Path
from urllib.parse import parse_qs, urlsplit
from droid_sdk_fixtures import DroidFixture
from history_fixtures import BINARY
from claude_sdk_browser import delta_burst, post, receipt, snapshot, wait_snapshot, open_sdk, send


THINKING = '检查 E014/S002 的实验目录。\n也要核对 M2-E014 的研究登记。'
TOOL_THINKING = 'Check the synthetic tool result before replying.'


def open_research_link(page, expect, link, eid, step=None):
    with page.expect_popup() as pop:
        link.click()
    popup = pop.value
    expect(popup.get_by_role('heading', name='Labdesk 详情')).to_be_visible()
    assert urlsplit(popup.url).path == '/research-ledger/experiments'
    params = {'eid': [eid], 'project': ['m2']}
    if step:
        params['step'] = [step]
    assert parse_qs(urlsplit(popup.url).query) == params
    popup.close()


def thinking_references(page, expect, screenshot=None):
    thinking = page.locator('.sdk-history .msg[data-role="thinking"]').filter(has_text='的实验目录')
    process_toggle = page.locator('.sdk-history .turn-process .fold-toggle').first
    if process_toggle.is_visible() and process_toggle.get_attribute('aria-expanded') == 'false':
        process_toggle.click()
    disclosure = thinking.locator('.thinking-disclosure')
    if disclosure.get_attribute('aria-expanded') == 'false':
        disclosure.click()
    body = thinking.locator('.mb')
    expect(body).to_be_visible()
    for label, step in [('E014/S002', 'S002'), ('M2-E014', None)]:
        open_research_link(page, expect, body.get_by_role('link', name=label, exact=True), 'M2-E014', step)
    disclosure.click()
    expect(body).to_be_hidden()
    disclosure.click()
    if screenshot:
        body.scroll_into_view_if_needed()
        page.screenshot(path=str(screenshot),full_page=True)


def tool_thinking(page, uid, expect, screenshot=None):
    send(page, 'tool')
    raw = wait_snapshot(page, uid, lambda r: not r['running'] and any(
        i.get('text') == 'Droid final tool' for i in r['items']))['raw']
    thoughts = [(i['id'], i['text']) for i in raw['items']
                if i.get('native_id') == 'tool-message' and i['role'] == 'thinking']
    assert thoughts == [('thinking:tool-message:2', TOOL_THINKING)], thoughts
    assert any(i.get('result', {}).get('text') == 'synthetic tool output' for i in raw['items'])
    live = page.locator('.sdk-live')
    expect(live.get_by_text('Droid final tool', exact=True)).to_be_visible()
    toggle = live.locator('.turn-process').last.locator('.turn-toolbar .fold-toggle')
    if toggle.count() and toggle.get_attribute('aria-expanded') == 'false':
        toggle.click()
    expect(live).not_to_contain_text('OpaqueDroidSignature')
    thought = live.locator('.msg[data-role="thinking"]').filter(has_text=TOOL_THINKING)
    disclosure = thought.locator('.thinking-disclosure')
    expect(disclosure).to_be_visible()
    if disclosure.get_attribute('aria-expanded') == 'false':
        disclosure.click()
    expect(thought.locator('.mb')).to_be_visible()
    expect(thought.locator('.mb')).to_have_text(TOOL_THINKING)
    if screenshot:
        thought.scroll_into_view_if_needed()
        page.screenshot(path=str(screenshot), full_page=True)


def check(fixture,base,screenshots,browser):
    from playwright.sync_api import expect
    context=browser.new_context(viewport={'width':1280,'height':900},color_scheme='light')
    try:
        page=context.new_page()
        page.context.route('**/research-ledger/api/overview', lambda route: route.fulfill(
            json={'research_projects': ['m2'], 'projects_meta': {'m2': {'short': 'm2', 'dir': fixture.cwd.name}}}))
        page.context.route('**/research-ledger/experiments?*', lambda route: route.fulfill(
            content_type='text/html; charset=utf-8', body='<h1>Labdesk 详情</h1>'))
        page.goto(base,wait_until='networkidle')
        expect(page.locator(f'#side .item[data-uid="{fixture.uid}"]')).to_be_visible()
        open_sdk(page,fixture,expect)
        thinking_references(page,expect,screenshots/'droid-research-wide-light.png' if screenshots else None)
        expect(page.locator('.sdk-history')).to_contain_text('earlier Droid answer')
        refresh_native_sdk_models(page, screenshots / 'droid-model-refresh.png' if screenshots else None)
        select_sdk_model(page, 'fake-droid-2')
        expect(page.locator('#sdk-send')).to_be_enabled()
        page.locator('#sdk-effort').select_option('high')
        expect(page.locator('#sdk-send')).to_be_enabled()
        send(page,'hello from browser E011')
        raw=wait_snapshot(page,fixture.uid,lambda r:not r['running'] and any(
            item.get('text') == 'Droid final hello from browser E011' for item in r['items']))['raw']
        assert raw['model']=='fake-droid-2' and raw['effort']=='high',raw
        assert any(item.get('text') == 'hello from browser E011' for item in raw['items']), raw
        expect(page.locator('.native-sdk-pane').get_by_text('hello from browser E011',exact=True)).to_have_count(1)
        reply = page.locator('.native-sdk-pane .msg[data-role="assistant"]').filter(has_text='Droid final hello from browser')
        open_research_link(page, expect, reply.get_by_role('link', name='E011', exact=True), 'M2-E011')
        if screenshots:page.screenshot(path=str(screenshots/'droid-wide-light.png'),full_page=True)
        delta_burst(page,fixture,expect,thinking_frames=150)
        send(page,'approval')
        req=wait_snapshot(page,fixture.uid,lambda r:bool(r['requests']))['raw']['requests'][0]
        assert req['type']=='approval'
        page.locator(f'[data-sdk-request="{req["key"]}"]').get_by_role('button',name='拒绝',exact=True).click()
        wait_snapshot(page,fixture.uid,lambda r:not r['running'])
        send(page,'question')
        req=wait_snapshot(page,fixture.uid,lambda r:bool(r['requests']))['raw']['requests'][0]
        assert req['questions'][0]['question']=='Choose one?'
        card=page.locator(f'[data-sdk-request="{req["key"]}"]');card.get_by_text('Beta',exact=True).click();card.get_by_role('button',name='提交',exact=True).click()
        wait_snapshot(page,fixture.uid,lambda r:not r['running'])
        tool_thinking(page,fixture.uid,expect,screenshots/'droid-tool-thinking-wide-light.png' if screenshots else None)
        send(page,'error')
        raw=wait_snapshot(page,fixture.uid,lambda r:(r.get('last_turn') or {}).get('status')=='failed')['raw']
        assert raw['error']=='Synthetic authentication failure'
        send(page,'hold')
        wait_snapshot(page,fixture.uid,lambda r:r['running'])
        page.reload(wait_until='networkidle');open_sdk(page,fixture,expect)
        assert snapshot(page,fixture.uid)['raw']['running']
        page.locator('#sdk-stop').click()
        wait_snapshot(page,fixture.uid,lambda r:not r['running'])
        page.set_viewport_size({'width':390,'height':844});page.emulate_media(color_scheme='dark');open_sdk(page,fixture,expect)
        thinking_references(page,expect,screenshots/'droid-research-mobile-dark.png' if screenshots else None)
        if screenshots:page.screenshot(path=str(screenshots/'droid-mobile-dark.png'),full_page=True)
        page.set_viewport_size({'width':1280,'height':900})
        if not page.locator('#new-session').is_visible():page.locator('#header-more-btn').click()
        page.locator('#new-session').click();page.locator('#new-session-form label:has(input[value="droid"])').click()
        page.locator('#new-cwd').fill(str(fixture.cwd))
        with page.expect_response(lambda r:r.url.endswith('/api/native-sdk/create')) as creation:page.locator('#new-session-go').click()
        assert creation.value.ok,creation.value.text()
        created=creation.value.json()
        identity=uuid.UUID(created['session_id'])
        assert str(identity)==created['session_id'] and identity.version==4 and identity.variant==uuid.RFC_4122,created
        post(page,'open',{'uid':created['uid']})
        post(page,'turn',{'uid':created['uid'],'request_id':'first-turn','text':'new Droid'})
        wait_snapshot(page,created['uid'],lambda r:not r['running'] and bool(r['items']))
        assert any(f.get('method')=='droid.initialize_session' and f['params']['sessionId']==created['session_id'] for f in fixture.frames())
        post(page,'turn',{'uid':created['uid'],'request_id':'first-turn','text':'new Droid'})
        assert sum(f.get('method')=='droid.add_user_message' and f['params']['text']=='new Droid' for f in fixture.frames())==1
        assert sum(f.get('method')=='droid.add_user_message' and f['params']['text']=='hold' for f in fixture.frames())==1
        assert not any(f.get('method')=='droid.add_user_message' and f['params']['text'].startswith('/model') for f in fixture.frames())
    finally:
        context.close()


def restart_check(fixture,browser):
    from playwright.sync_api import expect
    with fixture.server(BINARY,preserve_sdkhosts=True) as base:
        context=browser.new_context()
        try:
            page=context.new_page();page.goto(base,wait_until='networkidle');open_sdk(page,fixture,expect)
            send(page,'hold');wait_snapshot(page,fixture.uid,lambda r:r['running'])
        finally:
            context.close()
    checkpoint = fixture.root / 'state' / 'sdk-adapters' / 'droid' / (fixture.uid.encode().hex() + '.json')
    saved = json.loads(checkpoint.read_text())
    saved['items'].append({'id':'thinking:old:0', 'native_id':'old', 'role':'thinking',
                           'native_type':'thinking', 'text':'', 'content':''})
    checkpoint.write_text(json.dumps(saved))
    with fixture.server(BINARY) as base:
        context=browser.new_context()
        try:
            page=context.new_page();page.goto(base,wait_until='networkidle');open_sdk(page,fixture,expect)
            assert len(fixture.frames('spawn'))==1
            raw = snapshot(page,fixture.uid)['raw']
            assert raw['running']
            assert not any(i['id'] == 'thinking:old:0' for i in raw['items'])
            assert sum(f.get('method')=='droid.add_user_message' for f in fixture.frames())==1
            page.locator('#sdk-stop').click();wait_snapshot(page,fixture.uid,lambda r:not r['running'])
        finally:
            context.close()


def hub_check(root, screenshots, browser):
    from node_auth_fixtures import node_env,free_port,TOKEN
    from hub_fixtures import Hub
    from types import SimpleNamespace
    from playwright.sync_api import expect
    f=DroidFixture(root);port=free_port();extra=node_env(Path(root),port,'127.0.0.0/8')
    with f.server(BINARY,extra) as base:
        hub_root=Path(root)/'hub';hub_root.mkdir()
        hub=Hub(BINARY.with_name('sessiondock-hub'),hub_root,[SimpleNamespace(name='DroidNode',token=TOKEN,port=port)])
        hub.start()
        try:
            context=browser.new_context(viewport={'width':390,'height':844},color_scheme='dark')
            try:
                page=context.new_page()
                page.goto(f'http://127.0.0.1:{hub.port}',wait_until='networkidle')
                row=page.locator('#side .item[data-uid^="droid:"]').first;expect(row).to_be_visible();uid=row.get_attribute('data-uid')
                open_sdk(page,f,expect,uid=uid);send(page,'hub Droid');expect(page.locator('.native-sdk-pane')).to_contain_text('Droid final hub Droid')
                tool_thinking(page,uid,expect,screenshots/'droid-tool-thinking-hub-mobile-dark.png' if screenshots else None)
                delta_burst(page,f,expect,thinking_frames=150)
            finally:
                context.close()
        finally:hub.stop()


def cli_check(root,screenshots,browser):
    import json
    from private_hosts import private_hosts
    from codebuddy_cli_browser import wait_start
    from playwright.sync_api import expect
    f=DroidFixture(root);config=json.loads(f.launcher.read_text());config['host_binary']=str(BINARY.with_name('ptyhost'));f.launcher.write_text(json.dumps(config))
    with private_hosts(f.root/'host'),f.server(BINARY) as base:
        context=browser.new_context(viewport={'width':1280,'height':900})
        try:
            page=context.new_page();page.goto(base,wait_until='networkidle')
            page.locator(f'#side .item[data-uid="{f.uid}"]').click();expect(page.locator('#a-chat')).to_be_visible()
            page.locator('#a-term').click();expect(page.locator('#termpane')).to_be_visible()
            start=wait_start(f,lambda r:'--resume' in r['args']);assert start['args'][-1]==f.sid
            page.wait_for_function("T.ws?.readyState === WebSocket.OPEN")
            page.locator('#termpane .xterm-helper-textarea').focus();page.keyboard.type('DROID_TERMINAL_INPUT');page.keyboard.press('Enter')
            page.wait_for_function("() => Array.from({length:T.term.buffer.active.length},(_,i)=>T.term.buffer.active.getLine(i)?.translateToString()||'').join(' ').includes('Droid CLI echoed: DROID_TERMINAL_INPUT')")
            if screenshots:page.screenshot(path=str(screenshots/'droid-cli-wide.png'),full_page=True)
            page.request.post(base+'/api/session/stop',data={'uid':f.uid})
            if not page.locator('#settings').is_visible():page.locator('#header-more-btn').click()
            page.locator('#settings').click();page.locator('.settings-tab[data-tab="features"]').click();page.locator('[data-agent-start-mode="droid"]').select_option('cli');page.locator('#settings-dialog .modal-close').click()
            page.locator('#new-session').click();page.locator('#new-session-form label:has(input[value="droid"])').click();page.locator('#new-cwd').fill(str(f.cwd))
            with page.expect_response(lambda r:r.url.endswith('/api/term/create')) as created:page.locator('#new-session-go').click()
            assert created.value.ok,created.value.text()
            wait_start(f,lambda r:'--resume' not in r['args']);expect(page.locator('#a-chat')).to_have_attribute('aria-pressed','true')
            page.set_viewport_size({'width':390,'height':844});page.emulate_media(color_scheme='dark')
            page.reload(wait_until='networkidle')
            expect(page.locator('dialog.app-popup[open]')).to_have_count(0)
            if page.locator('body').evaluate("e => e.classList.contains('mobile-detail')"):
                expect(page.locator('#detail .mobile-back')).to_be_visible();page.locator('#detail .mobile-back').click()
            if not page.locator('#new-session').is_visible():page.locator('#header-more-btn').click()
            page.locator('#new-session').click();expect(page.locator('#new-session-form label:has(input[value="droid"])')).to_be_visible()
            if screenshots:page.screenshot(path=str(screenshots/'droid-picker-mobile-dark.png'),full_page=True)
        finally:
            context.close()


def trash_check(root,browser):
    from trash_interactions_browser import confirm
    from playwright.sync_api import expect
    f=DroidFixture(root);settings=f.path.with_suffix('.settings.json');settings.write_text('{"modelId":"fake-droid"}');trash=Path(root)/'trash';trash.mkdir()
    with f.server(BINARY,{'SESSIONDOCK_TRASH_DIR':str(trash)}) as base:
        context=browser.new_context()
        try:
            page=context.new_page();page.goto(base,wait_until='networkidle')
            page.locator(f'#side .item[data-uid="{f.uid}"]').click()
            if not page.locator('#a-session-action').is_visible():page.locator('#a-more').click()
            page.locator('#a-session-action').click();confirm(page,True)
            expect(page.locator('#detail')).to_contain_text('已移入回收站');assert not f.path.exists() and not settings.exists()
            page.locator('#detail-open-trash').click();page.locator('.trash-item [data-act=restore]').click()
            expect(page.locator('#trash-list')).to_contain_text('没有已删除的会话');assert f.path.is_file() and settings.is_file()
        finally:
            context.close()


def main():
    from playwright.sync_api import sync_playwright
    ap=argparse.ArgumentParser();ap.add_argument('--screenshots',type=Path);args=ap.parse_args()
    if args.screenshots:args.screenshots.mkdir(parents=True,exist_ok=True)
    with sync_playwright() as p:
        browser=p.chromium.launch(headless=True)
        try:
            with tempfile.TemporaryDirectory(prefix='sessiondock-droid-browser-') as root:
                f=DroidFixture(root)
                rows = [json.loads(line) for line in f.path.read_text().splitlines()]
                rows[-1]['message']['content'].insert(0, {'type': 'thinking', 'thinking': THINKING})
                f.path.write_text(''.join(json.dumps(row) + '\n' for row in rows))
                with f.server(BINARY, {'SESSIONDOCK_LABDESK_URL': '/research-ledger/'}) as base:
                    check(f,base,args.screenshots,browser)
            with tempfile.TemporaryDirectory(prefix='sessiondock-droid-restart-') as root:restart_check(DroidFixture(root),browser)
            with tempfile.TemporaryDirectory(prefix='sessiondock-droid-hub-') as root:hub_check(root,args.screenshots,browser)
            with tempfile.TemporaryDirectory(prefix='sessiondock-droid-cli-') as root:cli_check(root,args.screenshots,browser)
            with tempfile.TemporaryDirectory(prefix='sessiondock-droid-trash-') as root:trash_check(root,browser)
        finally:
            browser.close()
    print('Droid SDK Chromium: PASS')


if __name__=='__main__':main()
