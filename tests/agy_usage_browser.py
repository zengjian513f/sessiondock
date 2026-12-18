#!/usr/bin/env python3
"""Agy cached status and conditional token details, using a private synthetic CLI."""
from contextlib import ExitStack
from types import SimpleNamespace
import argparse
import json
import os
import re
from pathlib import Path
import tempfile
from unittest.mock import patch

from playwright.sync_api import expect, sync_playwright
from agy_sdk_browser import resize_sdk, select_sdk, send
from agy_sdk_fixtures import AgyFixture, SID
from hub_fixtures import Hub, free_port
from node_auth_fixtures import TOKEN, node_env
from sdkhost_fixtures import stop_private_sdkhosts
from history_fixtures import BINARY, REPO, Corpus, isolated_server
from send_browser import initialize
from sdk_usage_fixtures import select_sdk_model, assert_inline_usage, assert_usage_outside_menu, refresh_usage


def compact_button(page):
    button=page.get_by_role('button',name='压缩上下文')
    if not button.is_visible():
        page.locator('#sdk-more').click()
    expect(button).to_be_visible()
    return button


def exercise_compaction(page, fixture, footer, screenshots):
    inputs=len(fixture.inputs())
    pid=fixture.inputs()[-1]['pid']
    uid=page.evaluate('S.sel')
    usage=fixture.root/'context-usage.json'
    usage.write_text(json.dumps({'estimatedTokensUsed':520257,'maxContextTokens':512000}))
    expect(footer).to_have_attribute('title',re.compile(r'已用 101\.6%.*压缩时机由 Agy 决定'),timeout=15000)
    expect(footer.locator('.sdk-gauge').first.locator('b')).to_have_text('101.6%')
    expect(footer.get_by_role('progressbar',name='上下文 已用')).to_have_attribute('aria-valuetext','101.6%')
    assert not any(row['kind']=='compact' for row in fixture.events())
    for width,theme in [(1280,'light'),(390,'dark')]:
        resize_sdk(page, uid, width)
        page.emulate_media(color_scheme=theme)
        expect(compact_button(page)).to_be_enabled()
        page.screenshot(path=str(screenshots/f'agy-over-context-{width}-{theme}.png'),full_page=True)
        page.keyboard.press('Escape')
    page.locator('#sdk-input').fill('压缩时保留草稿')
    (fixture.root/'compact-hold').touch()
    (fixture.root/'executor-needs-model').touch()
    with page.expect_response('**/api/native-sdk/compact') as compacted:
        compact_button(page).click()
        expect(page.locator('.native-sdk-pane .sdk-status')).to_contain_text('压缩中')
        expect(compact_button(page)).to_be_disabled()
        page.screenshot(path=str(screenshots/'agy-compacting-390-dark.png'),full_page=True)
        page.keyboard.press('Escape')
        (fixture.root/'compact-hold').unlink()
    assert compacted.value.ok,compacted.value.text()
    expect(page.locator('.sdk-operation-log')).to_contain_text('压缩完成')
    expect(page.locator('.native-sdk-pane .sdk-status')).to_have_text('就绪')
    expect(footer).to_have_attribute('title',re.compile('已用 12.5%'))
    expect(page.locator('#sdk-input')).to_have_value('压缩时保留草稿')
    page.screenshot(path=str(screenshots/'agy-compacted-390-dark.png'),full_page=True)
    replay=page.request.post(compacted.value.url,data=compacted.value.request.post_data_json)
    assert replay.ok,replay.text()
    assert len([row for row in fixture.events() if row['kind']=='compact'])==1
    (fixture.root/'compact-no-checkpoint').touch()
    page.locator('#sdk-input').fill('/compact')
    with page.expect_response('**/api/native-sdk/compact') as failed:
        page.locator('#sdk-send').click()
    assert not failed.value.ok
    expect(page.locator('.sdk-input-feedback[role="status"]')).to_contain_text('Agy 未写入新的压缩检查点')
    expect(page.locator('#sdk-input')).to_have_value('/compact')
    (fixture.root/'compact-no-checkpoint').unlink()
    with page.expect_response('**/api/native-sdk/compact') as retried:
        page.locator('#sdk-send').click()
    assert retried.value.ok,retried.value.text()
    expect(page.locator('#sdk-input')).to_have_value('')
    assert page.evaluate('S.sel')==uid and len(fixture.inputs())==inputs
    compactions=[row for row in fixture.events() if row['kind']=='compact']
    assert len(compactions)==3 and {row['pid'] for row in compactions}=={pid},compactions
    assert {(row['model'],row['plan_model']) for row in compactions}=={('gemini-synthetic','MODEL_TEST_0')},compactions
    (fixture.root/'executor-needs-model').unlink()
    page.set_viewport_size({'width':1280,'height':900})
    page.emulate_media(color_scheme='light')


def exercise(browser, base, fixture, screenshots):
    context = browser.new_context(viewport={'width': 1280, 'height': 900}, service_workers='block')
    context.route('**/*', lambda route: route.continue_() if route.request.url.startswith(base + '/') else route.abort())
    page = context.new_page()
    page.set_default_timeout(10000)
    errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))
    buckets = [
        {'id':'gemini-weekly','group':'Gemini Models','window':'weekly','remaining_percent':68.25167536735535,'resets_at':'2026-10-23T22:06:57Z'},
        {'id':'gemini-5h','group':'Gemini Models','window':'5h','remaining_percent':99.7},
        {'id':'3p-weekly','group':'Claude and GPT models','window':'seven_day','remaining_percent':53.429800271987915},
        {'id':'3p-5h','group':'Claude and GPT models','window':'5h','remaining_percent':100}]
    (fixture.root/'quota-groups.json').write_text(json.dumps([{'name':name,'buckets':[
        {'id':b['id'],'window':b['window'],'remaining_fraction':b['remaining_percent']/100,
         'reset_time':b.get('resets_at')} for b in buckets if b['group']==name]}
        for name in ['Gemini Models','Claude and GPT models']]))
    quota={'source':'agy','captured_at':'2026-10-19T10:00:00Z','buckets':buckets}
    context.route('**/api/quotas',lambda route:route.fulfill(json={'agents':[quota]}))
    def grouped_quota(route):
        response=route.fetch();data=response.json()
        payload=data.get('raw',data)
        payload['quota']={**quota,'captured_at':payload.get('quota',{}).get('captured_at',quota['captured_at'])}
        route.fulfill(response=response,json=data)
    context.route('**/api/native-sdk/usage',grouped_quota)
    def grouped_snapshot(route):
        response=route.fetch();data=response.json()
        data['agents']=[{**quota,'captured_at':q.get('captured_at',quota['captured_at'])} if q['source']=='agy' else q for q in data['agents']]
        route.fulfill(response=response,json=data)
    context.route('**/api/quotas/refresh*',grouped_snapshot)
    held_open=[]
    context.route('**/api/native-sdk/open',lambda route:held_open.append(route))
    page.goto(base, wait_until='domcontentloaded')
    page.wait_for_function('T.listLoaded')
    # /open is held, so selection must not wait for the native connection.
    select_sdk(page, connected=False)
    with page.expect_request('**/api/native-sdk/open'):
        page.locator('#sdk-composer .composer-run-action').click()
    footer=page.locator('.native-sdk-pane .sdk-status-row > .sdk-gauges')
    expect(footer.locator('.sdk-quota-name')).to_have_text(['Gemini','Claude/GPT'])
    expect(page.locator('[data-sdk-action="compact"]')).to_be_hidden()
    assert held_open,'cold quota must render while native open is blocked'
    for route in held_open:route.continue_()
    context.unroute('**/api/native-sdk/open')
    page.wait_for_function('NativeSdkView.connected && !NativeSdkView.loadingUsage && !!NativeSdkView.raw.session_id')
    select_sdk_model(page, 'gemini-synthetic')
    page.wait_for_function('!NativeSdkView.settingChoices.size')
    page.keyboard.press('Escape')
    # No token data: only the selected pool stays inline; no empty token card.
    if page.locator('#sdk-more').is_visible():page.locator('#sdk-more').click()
    expect(page.locator('#sdk-more-menu .sdk-quota-name')).to_have_text(['Claude/GPT'])
    assert_usage_outside_menu(page)
    page.screenshot(path=str(screenshots/'agy-no-tokens-four-windows-1280-light.png'),full_page=True)
    page.keyboard.press('Escape')
    page.set_viewport_size({'width':390,'height':900})
    page.evaluate('new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)))')
    if not page.locator('#sdk-input').is_visible():
        selected=page.evaluate('S.sel');page.locator(f'#side .item[data-uid="{selected}"]').click()
    for theme in ('light','dark'):
        page.emulate_media(color_scheme=theme)
        if page.locator('#sdk-more').is_visible():page.locator('#sdk-more').click()
        assert_usage_outside_menu(page)
        page.screenshot(path=str(screenshots/f'agy-no-tokens-four-windows-390-{theme}.png'),full_page=True)
        page.keyboard.press('Escape')
    page.set_viewport_size({'width':1280,'height':900})
    page.emulate_media(color_scheme='light')
    (fixture.root/'context-usage.json').write_text(json.dumps({'estimatedTokensUsed':235426,'maxContextTokens':256000}))
    send(page,'用量下拉实际发送 synthetic turn')
    expect(page.locator('.native-sdk-pane')).to_contain_text('Synthetic Agy reply')
    expect(footer).to_have_attribute('title',re.compile('已用 92.0%'))
    expect(footer).to_have_attribute('title',re.compile('235,426 / 256,000 tokens'))
    page.locator('#sdk-input').fill('保留草稿 retained draft')
    for width in (1280,390,320):
        page.set_viewport_size({'width':width,'height':900})
        page.evaluate('new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve)))')
        if width<500 and not page.locator('#sdk-input').is_visible():
            selected=page.evaluate('S.sel')
            page.locator(f'#side .item[data-uid="{selected}"]').click()
        for theme in ('light','dark'):
            print(f'Agy usage: {width}px {theme}',flush=True)
            page.emulate_media(color_scheme=theme)
            # Cumulative accounting belongs to Agent usage settings.
            for text in ('累计 Token：12,800','输入 Token：12,000','输出 Token：800','缓存读取：9,000'):
                expect(footer).not_to_have_attribute('title',re.compile(re.escape(text)))
            assert_usage_outside_menu(page)
            expect(footer.locator('.sdk-quota-name')).to_have_text(['Gemini'])
            expect(footer.locator('.sdk-quota-windows .sdk-gauge > span')).to_have_text(['5h','7d'])
            for raw in ('weekly','seven_day'):expect(footer).not_to_contain_text(raw)
            expect(footer).to_have_attribute('title',re.compile('剩余 68.3%'))
            if page.locator('#sdk-more').is_visible():
                page.locator('#sdk-more').click()
                menu=page.locator('#sdk-more-menu');bounds=menu.bounding_box()
                assert bounds['x']>=0 and bounds['y']>=0 and bounds['x']+bounds['width']<=width+1,bounds
                assert menu.evaluate('n=>n.scrollWidth<=n.clientWidth+1')
                expect(menu).not_to_contain_text('12,800')
            expect(page.locator('#native-sdk-mode')).to_be_visible()
            page.screenshot(path=str(screenshots/f'agy-usage-{width}-{theme}.png'),full_page=True)
            page.keyboard.press('Escape')
            assert_inline_usage(page)
            page.screenshot(path=str(screenshots/f'agy-footer-{width}-{theme}.png'),full_page=True)
            expect(page.locator('#sdk-input')).to_have_value('保留草稿 retained draft')
    # Select both known families and an unknown model through the real picker.
    for model,inline,other in [('claude-synthetic',['Claude/GPT'],['Gemini']),
                               ('unknown-synthetic',['Gemini','Claude/GPT'],[]),
                               ('gemini-synthetic',['Gemini'],['Claude/GPT'])]:
        page.keyboard.press('Escape')
        select_sdk_model(page, model)
        page.wait_for_function('!NativeSdkView.settingChoices.size')
        expect(footer.locator('.sdk-quota-name')).to_have_text(inline)
        if not page.locator('#sdk-more-menu').is_visible():page.locator('#sdk-more').click()
        expect(page.locator('#sdk-more-menu .sdk-quota-name')).to_have_text(other)
        expect(page.locator('#sdk-input')).to_have_value('保留草稿 retained draft')
    page.keyboard.press('Escape')
    page.wait_for_function('!NativeSdkView.loadingUsage')
    (fixture.root/'quota-hold').touch()
    context.unroute('**/api/native-sdk/usage',grouped_quota)
    context.unroute('**/api/quotas/refresh*',grouped_snapshot)
    before=len(fixture.inputs())
    refresh_usage(page)
    page.wait_for_function('NativeSdkView.loadingUsage')
    expect(footer).to_have_attribute('title',re.compile('剩余 68.3%'))
    expect(footer).not_to_have_attribute('title',re.compile('累计 Token'))
    page.screenshot(path=str(screenshots/'agy-usage-loading.png'),full_page=True)
    (fixture.root/'quota-groups.json').unlink()
    (fixture.root/'quota-remaining').write_text('0.09')
    (fixture.root/'quota-hold').unlink()
    expect(footer).to_have_attribute('title',re.compile('剩余 9%'))
    expect(footer.locator('.sdk-quota-group .sdk-gauge.low')).to_be_visible()
    page.wait_for_function('!NativeSdkView.loadingUsage')
    (fixture.root/'quota-fail').touch()
    refresh_usage(page)
    expect(footer).to_have_attribute('title',re.compile('查询失败'))
    expect(footer).to_have_attribute('title',re.compile('剩余 9%'))
    page.screenshot(path=str(screenshots/'agy-usage-failed.png'),full_page=True)
    (fixture.root/'quota-fail').unlink()
    page.wait_for_function('!NativeSdkView.loadingUsage')
    def long_quota(route):
        response=route.fetch();data=response.json();payload=data.get('raw',data)
        payload['quota']['buckets'].append({'group':'Claude / GPT Enterprise shared premium 模型额度长名称','window':'weekly','remaining_percent':0})
        payload['quota']['buckets'].append({'group':'缺失额度字段','window':'5h'})
        payload['quota']['error']='Delayed native quota diagnostic. '*80
        route.fulfill(response=response,json=data)
    context.route('**/api/native-sdk/usage',long_quota,times=1)
    refresh_usage(page)
    expect(footer).to_have_attribute('title',re.compile('Enterprise shared premium'))
    expect(footer).to_contain_text('缺失额度字段')
    expect(footer).to_contain_text('100%')
    expect(footer).to_contain_text('N/A')
    expect(page.locator('#sdk-more-menu .sdk-quota-name')).to_have_count(0)
    page.screenshot(path=str(screenshots/'agy-usage-long-menu.png'),full_page=True)
    page.keyboard.press('Escape')
    # The long diagnostic stays in the footer description and never opens ⋯.
    expect(footer).to_have_attribute('title',re.compile('Delayed native quota diagnostic.'))
    expect(page.locator('#sdk-more-menu')).to_be_hidden()
    assert_inline_usage(page)
    page.screenshot(path=str(screenshots/'agy-usage-long.png'),full_page=True)
    page.wait_for_function('!NativeSdkView.loadingUsage')
    refresh_usage(page)
    expect(footer).not_to_have_attribute('title',re.compile('Delayed native quota diagnostic.'))
    exercise_compaction(page,fixture,footer,screenshots)
    # Native state updates independently of cumulative result.usage, including
    # compaction, missing estimates, native errors and identity mismatches.
    page.set_viewport_size({'width':1280,'height':900})
    for usage, expected in [({'estimatedTokensUsed':'12800','maxContextTokens':'256000','estimatedAfterCompaction':True},'已用 5.0%'),
                            ({'estimatedTokensUsed':0,'maxContextTokens':256000},'已用 0.0%')]:
        (fixture.root/'context-usage.json').write_text(json.dumps(usage))
        expect(footer).to_have_attribute('title',re.compile(expected),timeout=15000)
        expect(footer).not_to_have_attribute('title',re.compile('累计 Token'))
    for usage in ({}, {'estimatedTokensUsed':50}, {'estimatedTokensUsed':50,'maxContextTokens':0}):
        (fixture.root/'context-usage.json').write_text(json.dumps(usage))
        page.locator('#sdk-input').fill('/context');page.locator('#sdk-send').click()
        page.wait_for_function('!NativeSdkView.loadingUsage')
        expect(footer).not_to_have_attribute('title',re.compile('已用 .*tokens'))
    (fixture.root/'context-usage.json').write_text(json.dumps({'estimatedTokensUsed':64000,'maxContextTokens':256000}))
    for mode in ('reject','wrong-sid','end'):
        (fixture.root/'context-mode').write_text(mode)
        page.locator('#sdk-input').fill('/context');page.locator('#sdk-send').click()
        page.wait_for_function('!NativeSdkView.loadingUsage')
        expect(footer).to_have_attribute('title',re.compile('用量 context'))
        expect(footer).not_to_have_attribute('title',re.compile('已用 .*tokens'))
    (fixture.root/'context-mode').unlink()
    page.locator('#sdk-input').fill('/context');page.locator('#sdk-send').click()
    expect(footer).to_have_attribute('title',re.compile('已用 25.0%'))
    expect(footer).not_to_have_attribute('title',re.compile('用量 context'))
    page.reload(wait_until='domcontentloaded')
    expect(page.locator('.native-sdk-pane .sdk-status-row > .sdk-gauges')).to_have_attribute('title',re.compile('已用 25.0%'))
    assert len(fixture.inputs())==before,'usage refresh must never submit a native turn'
    assert not errors, errors
    context.close()
    print('PASS Agy usage: selected model pools, unknown model, cached refresh/loading/failure, immediate slash, 3 widths, light/dark', flush=True)


def exercise_pending_model(browser, base, fixture, sibling_sid, screenshots, surface):
    context = browser.new_context(viewport={'width':1280,'height':900}, color_scheme='light', service_workers='block')
    context.route('**/*', lambda route: route.continue_() if route.request.url.startswith(base + '/') else route.abort())
    try:
        page = context.new_page()
        page.goto(base, wait_until='domcontentloaded')
        def uid_for(sid):
            return page.wait_for_function('sid => S.sessions.find(row => row.sid === sid)?.uid', arg=sid).json_value()
        original, sibling = uid_for(SID), uid_for(sibling_sid)
        footer = page.locator('.native-sdk-pane .sdk-gauges')
        notice = page.locator('[data-agy-next-launch] [role="status"]')
        def expect_pool(name, remaining):
            expect(footer.locator('.sdk-quota-name')).to_have_text([name])
            expect(footer.locator('.sdk-quota-group .sdk-gauge')).to_have_attribute('title', re.compile(f'剩余 {remaining}%'))

        select_sdk(page, sibling)
        select_sdk_model(page, 'gemini-synthetic')
        refresh_usage(page)
        expect_pool('Gemini', 72)
        select_sdk(page, original)
        select_sdk_model(page, 'gemini-synthetic')
        expect_pool('Gemini', 72)
        token = f'quota-model-{surface}'
        (fixture.root/'foreground-status').write_text('RUNNING')
        send(page, 'hold:' + token)
        expect(page.locator('.sdk-msgs')).to_contain_text('Agy running ' + token)
        # Preview the chosen account pool even before the settings request
        # returns. A failed choice restores the last confirmed pool.
        held_settings = []
        page.route('**/api/native-sdk/settings', lambda route: held_settings.append(route), times=1)
        with page.expect_request('**/api/native-sdk/settings'):
            select_sdk_model(page, 'claude-synthetic')
        expect(page.locator('#sdk-model')).to_have_value('claude-synthetic')
        expect_pool('Claude/GPT', 43)
        assert page.evaluate('NativeSdkView.raw.model') == 'gemini-synthetic'
        held_settings.pop().fulfill(status=503, json={'error':'synthetic settings failure'})
        expect_pool('Gemini', 72)

        select_sdk_model(page, 'claude-synthetic')
        expect(page.locator('#sdk-model')).to_have_value('claude-synthetic')
        expect(notice).to_contain_text('当前回合使用 Gemini Synthetic。下一回合将使用 Claude Synthetic。')
        expect_pool('Claude/GPT', 43)
        page.wait_for_function('!NativeSdkView.settingChoices.size')
        select_sdk_model(page, 'gemini-synthetic')
        expect_pool('Gemini', 72)
        expect(notice).to_be_hidden()
        page.wait_for_function('!NativeSdkView.settingChoices.size')
        select_sdk_model(page, 'claude-synthetic')
        expect(notice).to_contain_text('当前回合使用 Gemini Synthetic。下一回合将使用 Claude Synthetic。')
        expect_pool('Claude/GPT', 43)
        assert fixture.inputs('hold:' + token)[0]['model'] == 'gemini-synthetic'
        page.screenshot(path=str(screenshots/f'agy-pending-busy-{surface}-1280-light.png'))
        select_sdk(page, sibling)
        expect_pool('Gemini', 72)
        select_sdk(page, original)
        expect(notice).to_contain_text('当前回合使用 Gemini Synthetic')
        expect_pool('Claude/GPT', 43)
        (fixture.root/'foreground-status').write_text('IDLE')
        expect(notice).to_contain_text('当前会话使用 Gemini Synthetic。下一条消息使用 Claude Synthetic。')
        expect_pool('Claude/GPT', 43)
        for width in (1280,390):
            resize_sdk(page, original, width)
            expect(notice).to_contain_text('当前会话使用 Gemini Synthetic')
            for theme in ('light','dark'):
                page.emulate_media(color_scheme=theme)
                expect_pool('Claude/GPT', 43)
                page.screenshot(path=str(screenshots/f'agy-pending-{surface}-{width}-{theme}.png'))
                page.locator('#sdk-more').click()
                expect(page.locator('#sdk-more-menu .sdk-quota-name')).to_have_text('Gemini')
                page.screenshot(path=str(screenshots/f'agy-pending-menu-{surface}-{width}-{theme}.png'))
                page.keyboard.press('Escape')
        fixture.release(token)
        expect(notice).to_be_hidden()
        expect_pool('Claude/GPT', 43)
        send(page, f'apply Claude settings on {surface}')
        expect(page.locator('.sdk-msgs')).to_contain_text(f'Synthetic Agy reply: apply Claude settings on {surface}')
        expect_pool('Claude/GPT', 43)
        assert fixture.inputs(f'apply Claude settings on {surface}')[0]['model'] == 'claude-synthetic'
        page.screenshot(path=str(screenshots/f'agy-applied-{surface}-390-dark.png'))
        page.wait_for_function('!NativeSdkView.running')
        select_sdk_model(page, 'gemini-synthetic')
        expect_pool('Gemini', 72)
        print(f'PASS Agy quota model on {surface}: immediate selection, settings failure, session isolation and native apply', flush=True)
    finally:
        context.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=BINARY)
    parser.add_argument('--frontend', type=Path)
    parser.add_argument('--screenshots', type=Path, default=Path('/tmp/sessiondock-agy-usage-after'))
    args = parser.parse_args()
    os.environ.setdefault('PLAYWRIGHT_BROWSERS_PATH', str(Path.home()/'.cache/ms-playwright'))
    if args.frontend:
        os.environ['SESSIONDOCK_TEST_WEB_DIR'] = str(args.frontend.resolve())
    args.screenshots.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='sd-agy-usage-') as tmp, ExitStack() as cleanup:
        root = Path(tmp)
        cleanup.callback(stop_private_sdkhosts, root)
        port = free_port()
        fixture = AgyFixture(root, (REPO/'target/debug/ptyhost').resolve())
        (fixture.root/'native-echo-store').touch()
        (fixture.root/'foreground-status').write_text('IDLE')
        (fixture.root/'init-model').write_text('gemini-synthetic')
        (fixture.root/'models.tsv').write_text('gemini-synthetic\tGemini Synthetic\nclaude-synthetic\tClaude Synthetic\nunknown-synthetic\tUnknown Synthetic')
        with patch.dict(os.environ, fixture.env):
            initialize('--initialize-lifecycle', root/'ledger', args.binary.resolve())
            with isolated_server(Corpus(root), args.binary, host_dir=root/'host', lifecycle_dir=root/'ledger',
                    state_dir=root/'state', launcher_config=fixture.launcher, extra_env={**fixture.extra_env, **node_env(root,port,'127.0.0.0/8')}) as (base, _), sync_playwright() as pw:
                browser = pw.chromium.launch(headless=True)
                try:
                    exercise(browser, base, fixture, args.screenshots)
                    hub_root=root/'hub';hub_root.mkdir()
                    hub=Hub(args.binary.resolve().with_name('sessiondock-hub'),hub_root,[SimpleNamespace(name='AgyContextNode',token=TOKEN,port=port)])
                    hub.start();cleanup.callback(hub.stop)
                    page=browser.new_page(viewport={'width':1280,'height':900})
                    (fixture.root/'quota-groups.json').write_text(json.dumps([
                        {'name':'Gemini Models','buckets':[{'id':'gemini','window':'5h','remaining_fraction':.72}]},
                        {'name':'Claude and GPT models','buckets':[{'id':'third-party','window':'5h','remaining_fraction':.43}]}]))
                    hub_base=f'http://127.0.0.1:{hub.port}'
                    page.goto(hub_base,wait_until='domcontentloaded')
                    page.wait_for_function('T.listLoaded')
                    select_sdk(page,connected=False)
                    page.wait_for_function('NativeSdkView.pane && !NativeSdkView.historyReady')
                    if page.evaluate('NativeSdkView.readOnly'):
                        page.locator('#sdk-composer .composer-run-action').click()
                    page.wait_for_function('NativeSdkView.connected')
                    assert '~' in page.evaluate('S.sel')
                    footer=page.locator('.native-sdk-pane .sdk-gauges')
                    expect(footer).to_have_attribute('title',re.compile('已用 25.0%'),timeout=15000)
                    before=len(fixture.inputs())
                    refresh_usage(page)
                    expect(footer.locator('.sdk-quota-name')).to_have_text(['Gemini'])
                    page.wait_for_function('!NativeSdkView.loadingUsage')
                    page.locator('#sdk-input').fill('/context');page.locator('#sdk-send').click()
                    page.wait_for_function('!NativeSdkView.loadingUsage')
                    assert len(fixture.inputs())==before
                    (fixture.root/'foreground-status').write_text('RUNNING')
                    send(page,'hold:context')
                    page.wait_for_function('NativeSdkView.running')
                    (fixture.root/'context-usage.json').write_text(json.dumps({'estimatedTokensUsed':128000,'maxContextTokens':256000}))
                    expect(footer).to_have_attribute('title',re.compile('已用 50.0%'),timeout=15000)
                    for width,theme in ((1280,'light'),(390,'dark')):
                        page.set_viewport_size({'width':width,'height':900});page.emulate_media(color_scheme=theme)
                        if not page.locator('#sdk-input').is_visible():
                            page.locator('#side .item[data-uid="'+page.evaluate('S.sel')+'"]').click()
                        expect(footer.locator('.sdk-quota-name')).to_have_text(['Gemini'])
                        page.locator('#sdk-more').click()
                        expect(page.locator('#sdk-more-menu .sdk-quota-name')).to_have_text(['Claude/GPT'])
                        page.screenshot(path=str(args.screenshots/f'agy-context-hub-{width}-{theme}.png'),full_page=True)
                        page.keyboard.press('Escape')
                    page.locator('#sdk-stop').click()
                    page.wait_for_function('!NativeSdkView.running')
                    (fixture.root/'foreground-status').write_text('IDLE')
                    page.reload(wait_until='domcontentloaded')
                    expect(page.locator('.native-sdk-pane .sdk-gauges')).to_have_attribute('title',re.compile('已用 50.0%'),timeout=15000)
                    with page.expect_response('**/api/native-sdk/compact') as compacted:
                        compact_button(page).click()
                    assert compacted.value.ok,compacted.value.text()
                    expect(page.locator('.native-sdk-pane .sdk-gauges')).to_have_attribute('title',re.compile('已用 12.5%'))
                    expect(page.locator('.sdk-operation-log')).to_contain_text('压缩完成')
                    expect(page.locator('.native-sdk-pane .sdk-status')).to_have_text('就绪')
                    page.screenshot(path=str(args.screenshots/'agy-compacted-hub-390-dark.png'),full_page=True)
                    page.close()
                    print('PASS Agy context through Hub: busy refresh, slash, cancellation and reload',flush=True)
                    sibling_sid = 'a7600000-0000-4000-8000-000000000002'
                    fixture.seed(sibling_sid)
                    for surface, url in (('node',base),('hub',hub_base)):
                        exercise_pending_model(browser, url, fixture, sibling_sid, args.screenshots, surface)
                finally:
                    browser.close()


if __name__ == '__main__':
    main()
