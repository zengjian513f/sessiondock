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
        account_usage = root / 'kiro-account-usage.json'
        account_sources = {
            'bonusCredits': [
                {'name': 'Kiro re:Invent bonus credits', 'used': 0, 'total': 10000, 'daysUntilExpiry': 60},
                {'name': 'Trial credits', 'used': 0, 'total': 500, 'daysUntilExpiry': 362},
                {'name': 'Last-day campaign', 'used': 99, 'total': 100, 'daysUntilExpiry': 0}],
            'addOnCredits': [
                {'used': 25.5, 'total': 125, 'expiresAt': 'Jan 31, 2099', 'isActive': True},
                {'used': 0, 'total': 500, 'expiresAt': 'Feb 28, 2099', 'isActive': False},
                {'used': 0, 'total': 1000, 'expiresAt': 'Jan 01, 2020', 'isActive': False}]}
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
                account_usage.write_text(json.dumps(account_sources))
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
                coin = page.locator('.sdk-pane .sdk-status-row > .sdk-credits')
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
                expect(coin).to_have_text('🪙 21,101')
                expect(coin).to_have_attribute('title', re.compile(r'金币余额：21,100\.5 Credits'))
                table_coin = table.locator('.quota-credit-sources .sdk-credits')
                table_coin.hover()
                expect(table_coin).to_have_attribute('title', re.compile('Kiro re:Invent bonus credits'))
                expect(table_coin).to_have_attribute('title', re.compile('Trial credits'))
                expect(table_coin).to_have_attribute('title', re.compile('已到期，不计入余额'))
                snapshot = json.loads((root / 'state/quotas/kiro.json').read_text())
                balance = next(row for row in snapshot['buckets'] if row['id'] == 'kiro:credits')
                assert balance['remaining_text'] == 21100.5, balance
                assert len(balance['credit_sources']) == 7, balance
                page.screenshot(path=str(args.screenshots / f'{mode}-before.png'))
                used.write_text('3080.25')
                page.locator('#quota-refresh').click()
                expect(table.locator('.quota-remaining b')).to_have_text('30.8%', timeout=30000)
                expect(table.locator('.quota-amount')).to_have_text('3,080.25 / 10,000 Credits')
                expect(gauge).to_have_text('30.8%')
                expect(coin).to_have_text('🪙 18,020')
                for width in (1280, 390, 320):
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
                expect(coin).to_have_text('🪙 17,911')
                expect(tab.locator('#quota-panel-kiro .sdk-credits')).to_have_attribute('title', re.compile(r'金币余额：17,910\.5 Credits'))
                for width in (1280, 390, 320):
                    tab.set_viewport_size({'width': width, 'height': 900})
                    for theme in ('light', 'dark'):
                        tab.emulate_media(color_scheme=theme)
                        tab.reload()
                        expect(tab.locator('#quota-panel-kiro .quota-amount')).to_have_text('3,190 / 10,000 Credits')
                        tab.locator('#quota-panel-kiro .quota-credit-sources').scroll_into_view_if_needed()
                        tab.screenshot(path=str(args.screenshots / f'{mode}-{width}-{theme}-page.png'))
                # Late stale responses cannot roll either surface back.
                stale = {'agents': [{'source': 'kiro', 'captured_at': '2020-01-01T00:00:00Z',
                                    'buckets': [{'window': 'monthly', 'remaining_percent': 99}]}]}
                tab.route('**/api/quotas/refresh', lambda r: r.fulfill(json=stale))
                tab.locator('#quota-refresh').click()
                expect(tab.locator('#quota-refresh')).to_be_enabled()
                expect(tab.locator('[data-source="kiro"] .quota-remaining b')).to_have_text('31.9%')
                expect(gauge).to_have_text('31.9%')
                expect(coin).to_have_text('🪙 17,911')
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
                chat_coin = page.locator('#conversation-status > .sdk-credits')
                expect(chat_coin).to_have_text('🪙 17,911')
                chat_coin.hover()
                expect(chat_coin).to_have_attribute('title', re.compile('Kiro re:Invent bonus credits'))
                page.emulate_media(color_scheme='light')
                page.screenshot(path=str(args.screenshots / f'{mode}-1280-light-chat.png'))
                for width, theme in [(1280, 'dark'), (390, 'light'), (390, 'dark'), (320, 'light'), (320, 'dark')]:
                    page.set_viewport_size({'width': width, 'height': 900})
                    page.emulate_media(color_scheme=theme)
                    if not chat_coin.is_visible():
                        page.locator(f'#side .item[data-uid="{uid}"]').click()
                        page.locator('#a-chat').click()
                    expect(chat_coin).to_be_in_viewport()
                    page.screenshot(path=str(args.screenshots / f'{mode}-{width}-{theme}-chat.png'))
                page.set_viewport_size({'width': 1280, 'height': 900})
                page.locator('#a-sdk').click()
                start_sdk(page)
                used.write_text('3300')
                refresh_usage(page)
                expect(gauge).to_have_text('33%', timeout=30000)
                expect(tab.locator('[data-source="kiro"] .quota-remaining b')).to_have_text('33%')
                for width, theme in [(1280, 'light'), (1280, 'dark'), (390, 'light'), (390, 'dark'), (320, 'light'), (320, 'dark')]:
                    page.set_viewport_size({'width': width, 'height': 900})
                    page.emulate_media(color_scheme=theme)
                    expect(gauge).to_be_visible()
                    expect(gauge).to_have_text('33%')
                    expect(coin).to_have_text('🪙 17,801')
                    expect(coin).to_be_in_viewport()
                    expect(coin).to_have_attribute('title', re.compile(r'加购：剩余 500 / 500 Credits'))
                    page.screenshot(path=str(args.screenshots / f'{mode}-{width}-{theme}-sdk.png'))
                # Native account sources can be consumed independently. An exhausted
                # plan never subtracts its overage from bonus or queued add-on packs.
                account_usage.write_text(json.dumps({
                    'usageBreakdowns': [{'resourceType': 'CREDIT', 'displayName': 'Credits',
                        'used': 10020, 'limit': 10000, 'hasLimit': True, 'currentOverages': 20,
                        'overageRate': 0.04, 'overageCharges': 0.8, 'currency': 'USD'}],
                    'bonusCredits': [{'name': 'Trial credits', 'used': 500, 'total': 500, 'daysUntilExpiry': 0}],
                    'addOnCredits': [], 'overagesEnabled': True}))
                refresh_usage(page)
                expect(coin).to_have_text('🪙 0')
                expect(coin).to_have_attribute('title', re.compile(r'超额已用 20 Credits；费用 0\.8 USD'))
                page.screenshot(path=str(args.screenshots / f'{mode}-credits-zero.png'))
                account_usage.write_text(json.dumps({
                    'usageBreakdowns': [{'resourceType': 'CREDIT', 'displayName': 'Credits',
                        'used': 9.02, 'limit': 0, 'hasLimit': False}],
                    'bonusCredits': [], 'addOnCredits': []}))
                refresh_usage(page)
                expect(coin).to_have_text('🪙 无限')
                page.screenshot(path=str(args.screenshots / f'{mode}-credits-unlimited.png'))
                # Missing counters are unknown, not an invented zero balance.
                account_usage.write_text(json.dumps({'usageBreakdowns': [], 'bonusCredits': [], 'addOnCredits': []}))
                refresh_usage(page)
                expect(coin).to_have_count(0)
                page.screenshot(path=str(args.screenshots / f'{mode}-credits-missing.png'))
                account_usage.unlink()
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
