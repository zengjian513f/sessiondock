"""Quota collection publishes to already-open SDK views, dialogs and tabs."""
import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import re
import tempfile
from types import SimpleNamespace

from playwright.sync_api import sync_playwright, expect
from codex_sdk_browser import server
from history_fixtures import BINARY
from hub_fixtures import Hub, free_port
from kiro_sdk_fixtures import KiroFixture
from node_auth_fixtures import TOKEN, node_env
from send_browser import initialize
from sdkhost_fixtures import stop_private_sdkhosts
from sdk_ui_fixtures import start_sdk
from sdk_usage_fixtures import refresh_usage


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--screenshots', '--output', type=Path, default=Path(tempfile.gettempdir()) / 'sessiondock-quota-sync')
    args = parser.parse_args()
    args.screenshots.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='sd-quota-sync-') as temp, ExitStack() as stack:
        root = Path(temp)
        for name in ('claude', 'codex', 'grok', 'state', 'trash'):
            (root / name).mkdir()
        fixture = KiroFixture(root, host_binary=BINARY.with_name('ptyhost'))
        initialize('--initialize-lifecycle', root / 'ledger', BINARY)
        stack.callback(stop_private_sdkhosts, root)
        port = free_port()
        env = {**fixture.env, **node_env(root, port, '127.0.0.0/8'),
               'SESSIONDOCK_NATIVE_SDKS': 'auto', 'SESSIONDOCK_STATE_DIR': str(root / 'state'),
               'SESSIONDOCK_LIFECYCLE_DIR': str(root / 'ledger'),
               'SESSIONDOCK_PTYHOST_DIR': str(fixture.host_dir),
               'SESSIONDOCK_TRASH_DIR': str(root / 'trash')}
        base = stack.enter_context(server(SimpleNamespace(root=root), BINARY, 'off', env))
        hubroot = root / 'hub'; hubroot.mkdir()
        hub = Hub(BINARY.with_name('sessiondock-hub'), hubroot,
                  [SimpleNamespace(name='Quota node', token=TOKEN, port=port)])
        hub.start(); stack.callback(hub.stop)
        with sync_playwright() as pw:
            browser = pw.chromium.launch()
            for mode, url in [('node', base), ('hub', f'http://127.0.0.1:{hub.port}')]:
                used = root / 'kiro-credits-used'
                used.write_text('0')
                # Seed only synthetic account state, never production sessions.
                (root / 'state/quotas').mkdir(exist_ok=True)
                (root / 'state/quotas/kiro.json').write_text(json.dumps({
                    'source': 'kiro', 'captured_at': '2020-01-01T00:00:00Z', 'buckets': []}))
                context = browser.new_context(viewport={'width': 1280, 'height': 900})
                page = context.new_page(); errors = []
                page.on('pageerror', lambda e: errors.append(str(e)))
                page.goto(url)
                page.wait_for_function('async sid => { await loadSessions(true); return S.sessions.some(r=>r.sid===sid); }', arg=fixture.sid)
                uid = page.evaluate('sid=>S.sessions.find(r=>r.sid===sid).uid', fixture.sid)
                page.locator(f'#side .item[data-uid="{uid}"]').click()
                gauge = page.locator('.sdk-pane .sdk-gauges .sdk-gauge').filter(has_text='1m').locator('b')
                # Explicit quota page refresh also supports a stopped SDK.
                page.locator('#sdk-input').fill('draft survives quota refresh')
                page.locator('#settings').click()
                page.get_by_role('tab', name='机器', exact=True).click()
                page.locator('#quota-open').click()
                table = page.locator('#quota-dialog [data-source="kiro"]')
                page.locator('#quota-refresh').click()
                expect(table.locator('.quota-remaining b')).to_have_text('0%', timeout=30000)
                expect(table.locator('.quota-amount')).to_have_text('0 / 10,000 Credits')
                expect(gauge).to_have_text('0%')
                page.screenshot(path=str(args.screenshots / f'{mode}-before.png'))
                used.write_text('3080.25')
                page.locator('#quota-refresh').click()
                expect(table.locator('.quota-remaining b')).to_have_text('30.8%', timeout=30000)
                expect(table.locator('.quota-amount')).to_have_text('3,080.25 / 10,000 Credits')
                expect(gauge).to_have_text('30.8%')
                for width in (1280, 390):
                    page.set_viewport_size({'width': width, 'height': 900})
                    for theme in ('light', 'dark'):
                        page.emulate_media(color_scheme=theme)
                        page.screenshot(path=str(args.screenshots / f'{mode}-{width}-{theme}-dialog.png'))
                page.keyboard.press('Escape'); page.keyboard.press('Escape')
                expect(page.locator('#sdk-input')).to_have_value('draft survives quota refresh')
                tab = context.new_page(); tab.on('pageerror', lambda e: errors.append(str(e)))
                tab.goto(url + '/quotas.html')
                expect(tab.locator('#quota-refresh')).to_be_enabled()
                used.write_text('3190')
                tab.locator('#quota-refresh').click()
                expect(tab.locator('[data-source="kiro"] .quota-remaining b')).to_have_text('31.9%', timeout=30000)
                expect(tab.locator('#quota-panel-kiro .quota-amount')).to_have_text('3,190 / 10,000 Credits')
                expect(gauge).to_have_text('31.9%')
                for width in (1280, 390):
                    tab.set_viewport_size({'width': width, 'height': 900})
                    for theme in ('light', 'dark'):
                        tab.emulate_media(color_scheme=theme)
                        tab.reload()
                        expect(tab.locator('#quota-panel-kiro .quota-amount')).to_have_text('3,190 / 10,000 Credits')
                        tab.screenshot(path=str(args.screenshots / f'{mode}-{width}-{theme}-page.png'))
                # Late stale responses cannot roll either surface back.
                stale = {'agents': [{'source': 'kiro', 'captured_at': '2020-01-01T00:00:00Z',
                                    'buckets': [{'window': 'monthly', 'remaining_percent': 99}]}]}
                tab.route('**/api/quotas/refresh', lambda r: r.fulfill(json=stale))
                tab.locator('#quota-refresh').click()
                expect(tab.locator('#quota-refresh')).to_be_enabled()
                expect(tab.locator('[data-source="kiro"] .quota-remaining b')).to_have_text('31.9%')
                expect(gauge).to_have_text('31.9%')
                tab.unroute('**/api/quotas/refresh')
                tab.route('**/api/quotas/refresh', lambda r: r.fulfill(status=503, json={'error': 'offline'}))
                tab.locator('#quota-refresh').click()
                expect(tab.locator('#quota-status')).to_contain_text('节点暂不可达')
                expect(gauge).to_have_text('31.9%')
                tab.unroute('**/api/quotas/refresh')
                page.set_viewport_size({'width': 1280, 'height': 900})
                page.locator('#a-chat').click()
                chat_gauge = page.locator('#conversation-status .sdk-gauge').filter(has_text='1m')
                chat_gauge.hover()
                expect(chat_gauge).to_have_attribute('title', re.compile(r'已用 31\.9%（3,190 / 10,000 Credits），剩余 68\.1%'))
                page.screenshot(path=str(args.screenshots / f'{mode}-chat.png'))
                page.set_viewport_size({'width': 390, 'height': 900})
                if not chat_gauge.is_visible():
                    page.locator(f'#side .item[data-uid="{uid}"]').click()
                    page.locator('#a-chat').click()
                chat_gauge.hover()
                page.screenshot(path=str(args.screenshots / f'{mode}-390-chat.png'))
                page.set_viewport_size({'width': 1280, 'height': 900})
                page.locator('#a-sdk').click()
                start_sdk(page)
                used.write_text('3300')
                refresh_usage(page)
                expect(gauge).to_have_text('33%', timeout=30000)
                expect(tab.locator('[data-source="kiro"] .quota-remaining b')).to_have_text('33%')
                for width, theme in [(1280, 'light'), (390, 'dark')]:
                    page.set_viewport_size({'width': width, 'height': 900})
                    page.emulate_media(color_scheme=theme)
                    if width < 720 and not page.locator('#sdk-input').is_visible():
                        page.locator(f'#side .item[data-uid="{uid}"]').click()
                    expect(gauge).to_have_text('33%')
                    page.screenshot(path=str(args.screenshots / f'{mode}-{width}-sdk.png'))
                # An unlimited native bucket can carry a numeric placeholder for its limit.
                unlimited = {'source': 'kiro', 'captured_at': '2099-01-01T00:00:00Z', 'buckets': [
                    {'id': 'kiro:credit', 'group': 'Kiro', 'window': 'monthly', 'used': 9.02,
                     'limit': 0, 'remaining_text': '不限量', 'remaining_percent': None}]}
                tab.route('**/api/quotas/refresh', lambda r: r.fulfill(json={'agents': [unlimited]}))
                tab.locator('#quota-refresh').click()
                cell = tab.locator('#quota-panel-kiro .quota-remaining')
                expect(cell.locator('b')).to_have_text('不限量')
                expect(cell.locator('.quota-amount')).to_have_text('9.02 Credits')
                unlimited_gauge = page.locator('.sdk-pane .sdk-gauge').filter(has_text='不限量')
                unlimited_gauge.hover()
                expect(unlimited_gauge).to_have_attribute('title', re.compile(r'不限量（已用 9\.02 Credits）'))
                assert not fixture.received('session/prompt'), 'Quota synchronization started inference'
                assert not errors, errors
                context.close()
                print('PASS quota synchronization', mode, flush=True)
            browser.close()


if __name__ == '__main__':
    main()
