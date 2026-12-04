"""Explicit CLI menu start: all five sources through private real PTYs."""
import argparse
from pathlib import Path
import tempfile
from types import SimpleNamespace
from playwright.sync_api import sync_playwright, expect
from history_fixtures import BINARY
from sdk_start_stop_fixtures import provider
from hub_fixtures import Hub
from node_auth_fixtures import TOKEN
from private_hosts import private_hosts
from popups import on_popup


def cross_submenu(page, trigger, submenu, destination):
    trigger.hover()
    expect(submenu).to_be_visible()
    parent = page.locator('#item-menu').bounding_box()
    child = submenu.bounding_box()
    start = trigger.bounding_box()
    right = child['x'] >= start['x'] + start['width']
    left = child['x'] + child['width'] <= start['x']
    if right or left:
        # Traverse padding and the gap, not locator.click()'s direct jump.
        edge = parent['x'] + parent['width'] - 2 if right else parent['x'] + 2
        y = start['y'] + start['height']/2
        page.mouse.move(edge, y, steps=8)
        expect(submenu).to_be_visible()
        gap = (parent['x'] + parent['width'] + child['x'])/2 if right else (child['x'] + child['width'] + parent['x'])/2
        page.mouse.move(gap, y, steps=4)
    else:
        # At narrow widths the shared positioning helper places it below.
        gap = (start['y'] + start['height'] + child['y'])/2
        page.mouse.move(start['x'] + start['width']/2, gap, steps=8)
    expect(submenu).to_be_visible()
    destination.hover()
    expect(submenu).to_be_visible()
    # A diagonal path to a lower entry can briefly pass over a sibling row.
    trigger.hover()
    target = destination.bounding_box()
    page.mouse.move(target['x']+target['width']/2, target['y']+target['height']/2, steps=20)
    page.wait_for_timeout(350)  # Allow any scheduled hover-close to fire.
    expect(submenu).to_be_visible()


def exercise(browser, base, source, shots, label):
    for width, theme in ((1280, 'light'), (390, 'dark'), (320, 'dark')):
        print(label, source, width, flush=True)
        context = browser.new_context(viewport={'width':width, 'height':900}, color_scheme=theme,
                                      service_workers='block')
        page = context.new_page()
        page.set_default_timeout(15000)
        on_popup(page, lambda dialog: dialog.accept())
        errors, launches = [], []
        page.on('pageerror', lambda e: errors.append(str(e)))
        page.on('request', lambda r: launches.append(r.post_data_json)
                if r.method == 'POST' and '/api/term/takeover' in r.url else None)
        page.goto(base, wait_until='networkidle')
        page.wait_for_function('T.listLoaded')
        from session_start_fixtures import choose_mode
        choose_mode(page, source, 'cli')
        expect(page.locator('#agent-start-settings [data-agent-start-mode]')).to_have_count(8)
        assert page.locator('#agent-start-settings').evaluate("group => !!(document.querySelector('#setting-console-paste-files').compareDocumentPosition(group) & Node.DOCUMENT_POSITION_FOLLOWING)")
        choices = page.locator('#agent-start-settings .setting-row')
        boxes = [choices.nth(i).bounding_box() for i in range(5)]
        assert abs(boxes[0]['y'] - boxes[1]['y']) < 1, boxes
        assert boxes[1]['x'] > boxes[0]['x'], boxes
        assert boxes[2]['y'] > boxes[0]['y'], boxes
        selects = [choices.nth(i).locator('select').bounding_box() for i in range(5)]
        assert selects[0]['x'] == selects[2]['x'] == selects[4]['x'], selects
        assert selects[1]['x'] == selects[3]['x'], selects
        if width > 480:
            for i in range(5):
                label_box = choices.nth(i).locator('span').bounding_box()
                select = choices.nth(i).locator('select').bounding_box()
                assert 7 <= select['x'] - label_box['x'] - label_box['width'] <= 9, (label_box, select)

        page.locator('#agent-start-settings-title').scroll_into_view_if_needed()
        page.screenshot(path=str(shots/f'{label}-{source}-{width}-settings.png'))
        page.locator('#agent-start-settings [data-agent-start-mode]').last.scroll_into_view_if_needed()
        page.screenshot(path=str(shots/f'{label}-{source}-{width}-settings-bottom.png'))
        page.locator('#settings-dialog .modal-close').click()
        row = page.locator(f'#side .item[data-uid^="{source}:"]').first
        if not row.is_visible(): page.locator(f'#chips button[data-source="{source}"]').click()
        uid = row.get_attribute('data-uid')
        row.click(button='right')
        start = page.locator('#item-menu [data-act="start-cli"]')
        group = page.locator('#item-menu [data-act="group"]')
        cross_submenu(page, group, page.locator('#session-group-menu'), page.locator('#session-group-menu-add'))
        page.locator('#item-menu [data-act="copy-identity"]').hover()
        expect(page.locator('#session-group-menu')).to_be_hidden()
        page.screenshot(path=str(shots/f'{label}-{source}-{width}-cli-menu.png'))
        with page.expect_response(lambda r: '/api/term/takeover' in r.url) as response:
            start.click()
        assert response.value.ok, response.value.text()
        page.wait_for_function(r"""() => [...T.views.values()].some(view => {
          const b = view.term?.buffer?.active;
          return b && Array.from({length:b.length},(_,i)=>b.getLine(i)?.translateToString()).join('\n').includes('RS_SHELL_READY');
        })""")
        expect(page.locator('#termpane')).to_be_visible()
        expect(page.locator('#a-term')).to_have_attribute('aria-pressed', 'true')
        assert len(launches) == 1 and launches[0]['uid'] == uid, launches
        assert page.evaluate('SessionContentView.kind') != 'sdk'
        page.screenshot(path=str(shots/f'{label}-{source}-{width}-cli-running.png'))
        if page.locator('#detail .mobile-back').is_visible(): page.locator('#detail .mobile-back').click()
        row.click(button='right')
        stop = page.locator('#item-menu [data-act="stop-cli"]')
        expect(stop).to_have_text('停止CLI模式')
        stop.click()
        page.wait_for_function('uid => !S.liveTmux.has(uid)', arg=uid)
        assert not errors, errors
        context.close()


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=BINARY)
    parser.add_argument('--sources', default='codex,claude,grok,agy,opencode')
    parser.add_argument('--screenshots', type=Path, default=Path('/tmp/sessiondock-start-cli'))
    args=parser.parse_args(); args.screenshots.mkdir(parents=True,exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='sd-start-menu-') as temporary, sync_playwright() as pw:
        browser=pw.chromium.launch(headless=True)
        try:
            for source in args.sources.split(','):
                root=Path(temporary)/source; root.mkdir()
                with private_hosts(root, hosts=('menu-host',)), provider(source, root, args.binary, cli=True) as (base, peer, extra):
                    exercise(browser, base, source, args.screenshots, 'node')
                    hub_root=root/'hub'; hub_root.mkdir()
                    hub=Hub(args.binary.resolve().with_name('sessiondock-hub'),hub_root,
                        [SimpleNamespace(name='MenuNode', token=TOKEN,port=int(extra['SESSIONDOCK_NODE_BIND'].rsplit(':',1)[1]))])
                    hub.start()
                    try: exercise(browser,f'http://127.0.0.1:{hub.port}',source,args.screenshots,'hub')
                    finally: hub.stop()
        finally: browser.close()
    print(f'PASS explicit CLI menu for {args.sources}: node/Hub, wide/narrow, group submenu hover, launch, terminal and stop')

if __name__=='__main__': main()
