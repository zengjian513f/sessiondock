#!/usr/bin/env python3
"""Native model evidence survives SDK opening without changing CLI defaults."""
import argparse
import json
import os
from pathlib import Path
from urllib.parse import parse_qs, urlsplit
import tempfile
from types import SimpleNamespace

from playwright.sync_api import expect, sync_playwright
from agy_model_browser import pictures, selected
from history_fixtures import BINARY, REPO
from hub_fixtures import Hub, free_port
from native_sdk_queue_browser import open_page, send
from native_sdk_queue_fixtures import NativeQueueFixture
from node_auth_fixtures import TOKEN, node_env
from project_view_browser import open_project_frame
from sdk_ui_fixtures import start_sdk
from sdk_usage_fixtures import select_sdk_model, reveal


def open_other(browser, base, sid, theme='light'):
    context = browser.new_context(viewport={'width': 1912, 'height': 900}, color_scheme=theme,
                                  service_workers='block')
    context.route('**/*', lambda route: route.continue_()
                  if route.request.url.startswith(base + '/') else route.abort())
    page = context.new_page()
    page.goto(base, wait_until='domcontentloaded')
    page.wait_for_function('sid => S.sessions.some(row => row.sid === sid)', arg=sid)
    uid = page.evaluate('sid => S.sessions.find(row => row.sid === sid).uid', sid)
    page.locator(f'#side .item[data-uid="{uid}"]').click()
    page.locator('#a-sdk').click()
    # An idle SDK view is read-only with a click-to-start input; start it
    # explicitly like the other SDK suites.
    start_sdk(page)
    expect(page.locator('#sdk-input')).to_be_enabled()
    return context, page, uid


def codex(browser, root, binary, screenshots):
    from codex_sdk_browser import build, server, THREAD
    from codex_sdk_fixtures import FakeAppServer
    root.mkdir()
    corpus = build(root)
    with corpus.paths['sdk'].open('a') as transcript:
        transcript.write(json.dumps({'type': 'turn_context', 'payload': {'model': 'fake-sol'}}) + '\n')
    socket = root / 'app-server.sock'
    with FakeAppServer(socket, corpus.paths['sdk'], THREAD) as native, server(corpus, binary, socket) as base:
        context, page, _ = open_other(browser, base, THREAD)
        try:
            expect(page.locator('#sdk-model')).to_have_value('fake-sol')
            expect(page.locator('.dhead')).to_contain_text('fake-sol')
            native.set_settings('fake-private-model', 'xhigh')
            expect(page.locator('#sdk-model')).to_have_value('fake-private-model')
            select_sdk_model(page, 'fake-luna')
            page.wait_for_function('CodexSdkView.summary?.settings?.model === "fake-luna"')
            assert any(row['params'].get('model') == 'fake-luna'
                       for row in native.methods('thread/settings/update'))
            page.reload(wait_until='domcontentloaded')
            expect(page.locator('#sdk-model')).to_have_value('fake-luna')
            assert not native.methods('turn/start')
            if screenshots:
                screenshots.mkdir(parents=True, exist_ok=True)
                page.screenshot(path=str(screenshots / 'codex-confirmed.png'), full_page=True)
        finally:
            context.close()
        for width in (1912, 390):
            for theme in ('light', 'dark'):
                native.set_settings('fake-sol', 'high')
                exercise_model_search(browser, base, corpus, native, theme, width, screenshots,
                                      embedded=theme == 'dark')


def exercise_model_search(browser, base, corpus, fake, theme, width, screenshots, *, embedded=False):
    context = browser.new_context(viewport={'width': width, 'height': 844},
                                  color_scheme=theme, service_workers='block')
    context.route('**/*', lambda route: route.continue_()
                  if route.request.url.startswith(base + '/') else route.abort())
    page = context.new_page()
    current = fake.settings['model']
    catalog = [current, 'fake-luna', *[f'gpt-6-preview-{i}' for i in range(8)]]
    chosen = 'gpt-6-preview-sol'
    page.route('**/api/codex-sdk/models?*', lambda route: route.fulfill(json={'ok': True, 'raw': {'data': [
        {'model': model, 'supportedReasoningEfforts': [{'reasoningEffort': 'high'}]} for model in catalog
    ]}}))
    errors = []
    page.on('pageerror', lambda error: errors.append(str(error)))
    try:
        if embedded:
            target = open_project_frame(page, base, base + '/?embedded_project=/synthetic/sdk&sid=' + corpus.uid('sdk'))
        else:
            target = page
            page.goto(base, wait_until='domcontentloaded')
            target.locator(f'#side .item[data-uid="{corpus.uid("sdk")}"]').click()
            start_sdk(page)
        expect(target.locator('#sdk-input')).to_be_enabled()
        select, trigger = target.locator('#sdk-model'), target.locator('#sdk-model-pick')
        more, overflow = target.locator('#sdk-more'), target.locator('#sdk-more-menu')
        menu, search = target.locator('#sdk-model-menu'), target.locator('#sdk-model-search')
        expect(select.locator('option')).to_have_count(10)
        command = target.locator('#sdk-input')
        command.fill('/model')
        target.locator('#sdk-send').click()
        expect(trigger).to_be_focused()
        if not trigger.is_visible():
            more.click()
        trigger.click()
        expect(search).to_be_hidden()
        refresh = menu.get_by_role('button', name='刷新模型列表')
        expect(refresh).to_be_visible()
        if screenshots:
            menu.screenshot(path=screenshots / f'{width}-{theme}-short-model-refresh.png')
        catalog.append(chosen)
        with page.expect_request('**/api/codex-sdk/models?*') as request:
            refresh.click()
        assert parse_qs(urlsplit(request.value.url).query)['refresh'] == ['1']
        expect(menu.get_by_role('status')).to_have_text('已刷新')
        expect(select.locator('option')).to_have_count(11)
        expect(search).to_be_visible()
        expect(menu.get_by_role('option')).to_have_count(11)
        refresh.press('Escape')
        expect(trigger).to_be_enabled()
        draft = target.locator('#sdk-input')
        draft.fill('Keep this draft while looking for a model')
        if not trigger.is_visible():
            more.click()
            expect(overflow.locator('#sdk-model-pick')).to_be_visible()
        trigger.press('ArrowUp')
        expect(search).to_be_focused()
        expect(menu.get_by_role('option')).to_have_count(11)
        # Favorites float to the top under a 收藏 group; the star is a preference,
        # not a model choice, and unfavoriting restores the catalog order.
        first_row = menu.locator('.new-model-row').first.locator('.new-model-option')
        expect(first_row).to_have_attribute('title', catalog[0])
        star = menu.locator(f'.new-model-row:has(> .new-model-option[title="fake-luna"]) > .new-model-favorite')
        expect(star).to_have_attribute('aria-pressed', 'false')
        expect(menu.locator('.new-model-group')).to_have_count(0)
        star.click()
        expect(first_row).to_have_attribute('title', 'fake-luna')
        expect(menu.locator('.new-model-group').first).to_have_text('收藏')
        expect(menu.locator('.new-model-group').nth(1)).to_have_text('全部模型')
        expect(star).to_have_attribute('aria-pressed', 'true')
        expect(select).to_have_value(catalog[0])
        expect(menu).to_be_visible()
        if screenshots:
            page.screenshot(path=str(screenshots / f'{width}-{theme}-model-favorite.png'))
        search.press('Escape')
        trigger.click()
        expect(first_row).to_have_attribute('title', 'fake-luna')
        star.click()
        expect(first_row).to_have_attribute('title', catalog[0])
        expect(menu.locator('.new-model-group')).to_have_count(0)
        search.focus()
        if screenshots:
            page.screenshot(path=str(screenshots / f'{width}-{theme}-model-list.png'))
        assert menu.bounding_box()['y'] + menu.bounding_box()['height'] <= trigger.bounding_box()['y']
        page.keyboard.type(' SOL  gPt-6 ')
        expect(menu.get_by_role('option')).to_have_text([chosen])
        # A native update must preserve the open picker and typed query.
        fake.set_settings('fake-luna', 'high')
        expect(trigger).to_contain_text('fake-luna')
        expect(search).to_be_focused()
        expect(search).to_have_value(' SOL  gPt-6 ')
        assert menu.bounding_box()['y'] + menu.bounding_box()['height'] <= trigger.bounding_box()['y']
        if screenshots:
            page.screenshot(path=str(screenshots / f'{width}-{theme}-model-filtered.png'))
        page.keyboard.type('unknown')
        expect(menu).to_contain_text('没有匹配的模型')
        search.press('Enter')
        expect(menu).to_be_visible()
        expect(select).to_have_value('fake-luna')
        if screenshots:
            page.screenshot(path=str(screenshots / f'{width}-{theme}-model-empty.png'))
        parent_was_open = overflow.is_visible()
        search.press('Escape')
        expect(menu).to_be_hidden()
        expect(trigger).to_be_focused()
        if parent_was_open:
            expect(overflow).to_be_visible()
        trigger.click()
        expect(search).to_have_value('')
        search.fill('sol preview')
        with page.expect_response('**/api/codex-sdk/controls/settings') as saved:
            search.press('Enter')
        assert saved.value.ok, saved.value.text()
        assert saved.value.request.post_data_json['model'] == chosen
        expect(menu).to_be_hidden()
        expect(draft).to_have_value('Keep this draft while looking for a model')
        expect(trigger).to_contain_text(chosen)
        page.reload(wait_until='domcontentloaded')
        expect(select).to_have_value(chosen)
        assert fake.settings['model'] == chosen
        # The star is a page preference: it survives a reload and stays first.
        expect(select.locator('option')).to_have_count(11)
        if not trigger.is_visible():
            more.click()
            expect(overflow.locator('#sdk-model-pick')).to_be_visible()
        trigger.click()
        menu.locator(f'.new-model-row:has(> .new-model-option[title="{chosen}"]) > .new-model-favorite').click()
        search.press('Escape')
        page.reload(wait_until='domcontentloaded')
        expect(select.locator('option')).to_have_count(11)
        if not trigger.is_visible():
            more.click()
            expect(overflow.locator('#sdk-model-pick')).to_be_visible()
        trigger.click()
        expect(menu.locator('.new-model-row').first.locator('.new-model-option')).to_have_attribute('title', chosen)
        expect(menu.locator('.new-model-favorite.on')).to_have_count(1)
        search.press('Escape')
        assert not errors, errors
    finally:
        context.close()
    print(f'PASS SDK model search: {width}px {theme}, 10/11 choices, favorites, live refresh, Escape, native settings and reload', flush=True)


def pick_opencode_model(page, query, model, screenshots=None):
    select = page.locator('#sdk-model')
    expect(select.locator('option')).to_have_count(12)
    reveal(page, '#sdk-model-pick').click()
    search = page.locator('#sdk-model-search')
    expect(search).to_be_focused()
    search.press_sequentially(query)
    option = page.locator('#sdk-model-options').get_by_role('option')
    expect(option).to_have_count(1)
    expect(option).to_have_attribute('title', model)
    if screenshots:
        page.screenshot(path=str(screenshots))
    with page.expect_response('**/api/native-sdk/settings') as response:
        option.click()
    assert response.value.ok, response.value.text()
    assert response.value.request.post_data_json['model'] == model
    expect(select).to_have_value(model)
    expect(page.locator('#sdk-model-pick')).to_be_enabled()


def opencode(browser, root, binary, host_binary, screenshots, hub_binary):
    from opencode_sdk_fixtures import FakeOpenCode, SID
    from history_fixtures import Corpus, isolated_server
    from send_browser import initialize
    for name in ('claude', 'codex', 'grok', 'host', 'state', 'proc'):
        (root / name).mkdir(parents=True)
    (root / 'proc/stat').write_text('btime 1700000000\n')
    with FakeOpenCode(root, preview_models=10) as native:
        launcher = root / 'launcher.json'
        launcher.write_text(json.dumps({'schema': 2, 'host_binary': str(host_binary.resolve(strict=True)),
            'host_dir': str(root / 'host'), 'profiles': [native.profile()]}))
        initialize('--initialize-lifecycle', root / 'ledger', binary)
        env = {'SESSIONDOCK_NATIVE_SDKS': 'auto', 'SESSIONDOCK_OPENCODE_DB': str(native.db),
               'SESSIONDOCK_OPENCODE_ROOT': str(root / 'mirror'), 'SESSIONDOCK_PROC_ROOT': str(root / 'proc')}
        port = free_port() if hub_binary else None
        if port:
            env.update(node_env(root, port, '127.0.0.0/8'))
        with isolated_server(Corpus(root), binary, host_dir=root / 'host', state_dir=root / 'state',
                             lifecycle_dir=root / 'ledger', launcher_config=launcher, extra_env=env) as (base, _):
            context, page, uid = open_other(browser, base, SID)
            try:
                expect(page.locator('#sdk-model')).to_have_value('synthetic/fake-opencode')
                expect(page.locator('.dhead')).to_contain_text('fake-opencode')
                pick_opencode_model(page, 'TAIL LARGE', 'synthetic/catalog-tail',
                                    screenshots / 'opencode-model-search.png' if screenshots else None)
                pick_opencode_model(page, 'opencode SYNTHETIC', 'synthetic/fake-opencode')
                with page.expect_response(lambda response: response.url.endswith('/api/native-sdk/settings')) as response:
                    page.locator('#sdk-effort').select_option('high')
                assert response.value.ok, response.value.text()
                expect(page.locator('#sdk-effort')).to_be_enabled()
                expect(page.locator('#sdk-effort')).to_have_value('high')
                page.reload(wait_until='domcontentloaded')
                expect(page.locator('#sdk-model')).to_have_value('synthetic/fake-opencode')
                expect(page.locator('#sdk-effort')).to_have_value('high')
                assert not any(path.endswith('/prompt') for _, path, _ in native.received)
                pictures(page, uid, screenshots, 'opencode-confirmed')
            finally:
                context.close()
            if hub_binary:
                hub_root = root / 'hub'
                hub_root.mkdir()
                hub = Hub(hub_binary, hub_root, [SimpleNamespace(name='OpenCode', token=TOKEN, port=port)])
                try:
                    hub.start()
                    context, page, _ = open_other(browser, f'http://127.0.0.1:{hub.port}', SID, 'dark')
                    try:
                        pick_opencode_model(page, 'LARGE synthetic tail', 'synthetic/catalog-tail',
                                            screenshots / 'opencode-hub-model-search.png' if screenshots else None)
                        assert native.sessions[SID]['model']['id'] == 'catalog-tail'
                    finally:
                        context.close()
                finally:
                    hub.stop()


def exercise(browser, fixture, screenshots, *, same_model=False):
    source = fixture.source
    if source == 'claude':
        rows = [json.loads(line) for line in fixture.peer.path.read_text().splitlines()]
        rows[-1]['message']['model'] = 'fake-claude' if same_model else 'previous-claude'
        # API errors and sidechains are not evidence of the main session model.
        error = {**rows[-1], 'uuid': 'synthetic-error', 'message': {**rows[-1]['message'], 'model': '<synthetic>'}}
        sidechain = {**rows[-1], 'uuid': 'sidechain', 'isSidechain': True, 'message': {**rows[-1]['message'], 'model': 'other-agent'}}
        fixture.peer.path.write_text(''.join(json.dumps(row) + '\n' for row in [*rows, error, sidechain]))
        initial = rows[-1]['message']['model']
        label, current = ('Synthetic Claude' if same_model else initial) + '（上次使用）', 'fake-claude'
    else:
        fixture.peer.capability_marker.write_text(json.dumps({'image': True, 'omit_model_option': True}))
        initial, label, current = 'fake-grok', 'Fake Grok', 'fake-grok'
    with fixture.server() as base:
        context, page, uid = open_page(browser, base, fixture)
        try:
            selected(page, label, initial)
            expect(page.locator('.dhead')).to_contain_text(initial)
            expect(page.locator(f'#side .item[data-uid="{uid}"]')).to_contain_text(initial)
            assert not fixture.inputs(), 'opening the picker must not send a prompt'
            if source == 'claude':
                argv = fixture.peer.frames('spawn')[-1]['args']
                assert not any(arg.startswith('--model') for arg in argv), argv
            pictures(page, uid, screenshots, source + '-restored')
            # A missing catalog must retain the independently observed model.
            page.route('**/api/native-sdk/models', lambda route: route.fulfill(status=503, json={'error': 'fixture catalog unavailable'}))
            page.reload(wait_until='domcontentloaded')
            expect(page.locator('#sdk-input')).to_be_enabled()
            selected(page, initial + ('（上次使用）' if source == 'claude' else ''), initial)
            page.unroute('**/api/native-sdk/models')
            page.reload(wait_until='domcontentloaded')
            expect(page.locator('#sdk-input')).to_be_enabled()
            send(page, 'model evidence probe')
            page.wait_for_function('NativeSdkView.raw && !NativeSdkView.raw.running')
            expect(page.locator('#sdk-model')).to_have_value(current)
            if source == 'grok':
                select_sdk_model(page, 'fake-other')
                selected(page, 'Fake Other', 'fake-other')
                current = 'fake-other'
            else:
                selected(page, 'Synthetic Claude', current)
            pictures(page, uid, screenshots, source + '-confirmed')
            pid = fixture.native_pid()
        finally:
            context.close()
    assert fixture.alive(pid)
    with fixture.server() as base:
        context, page, _ = open_page(browser, base, fixture)
        try:
            expect(page.locator('#sdk-model')).to_have_value(current)
            assert fixture.native_pid() == pid
            assert len(fixture.inputs()) == 1, 'reconnecting must not replay a prompt'
        finally:
            context.close()


def unknown_claude(browser, fixture):
    rows = [json.loads(line) for line in fixture.peer.path.read_text().splitlines()]
    rows[-1]['message']['model'] = '<synthetic>'
    fixture.peer.path.write_text(''.join(json.dumps(row) + '\n' for row in rows))
    with fixture.server() as base:
        context, page, _ = open_page(browser, base, fixture)
        try:
            selected(page, '选择模型')
            assert not fixture.inputs()
            send(page, 'resolve previously unknown model')
            selected(page, 'Synthetic Claude', 'fake-claude')
        finally:
            context.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=BINARY)
    parser.add_argument('--host-binary', type=Path, default=REPO / 'target/debug/ptyhost')
    parser.add_argument('--hub-binary', type=Path)
    parser.add_argument('--screenshots', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='sessiondock-native-model-') as temp, sync_playwright() as pw:
        options = {'headless': True}
        if os.environ.get('PLAYWRIGHT_CHROMIUM_EXECUTABLE'):
            options['executable_path'] = os.environ['PLAYWRIGHT_CHROMIUM_EXECUTABLE']
        browser = pw.chromium.launch(**options)
        for name, source in [('claude', 'claude'), ('grok', 'grok'), ('same', 'claude'), ('unknown', 'claude')]:
            fixture = NativeQueueFixture(Path(temp) / name, source, args.binary.resolve(strict=True), args.host_binary)
            try:
                if name == 'unknown':
                    unknown_claude(browser, fixture)
                else:
                    exercise(browser, fixture, args.screenshots if name != 'same' else None, same_model=name == 'same')
            finally:
                fixture.close()
        codex(browser, Path(temp) / 'codex', args.binary.resolve(strict=True), args.screenshots)
        opencode(browser, Path(temp) / 'opencode', args.binary.resolve(strict=True), args.host_binary,
                 args.screenshots, args.hub_binary)
        browser.close()
    print('PASS models: Claude history/runtime/unknown, Grok model state/config, Codex native settings, OpenCode provider/model; catalog failure, reconnect, no override or replay')


if __name__ == '__main__':
    main()
