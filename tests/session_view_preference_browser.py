"""Read-only mode selection and explicit CLI sends through a private native-shaped PTY."""
import argparse
from pathlib import Path
import tempfile
import sys
import time
from types import SimpleNamespace

from playwright.sync_api import expect, sync_playwright
from browser_runtime import wait_for_async
from cli_chat_fixtures import screen
from history_fixtures import BINARY, REPO
from hub_fixtures import Hub
from node_auth_fixtures import TOKEN
from sdk_start_stop_fixtures import provider
from session_start_fixtures import choose_mode


def source_row(page, source):
    wait_for_async(page, """async source => {
        await loadSessions(true);
        return S.sessions.some(row => row.source === source);
    }""", arg=source, polling=300)
    row = page.locator(f'#side .item[data-uid^="{source}:"]').first
    if not row.is_visible():
        page.locator(f'#chips button[data-source="{source}"]').click()
    return row


def exercise(browser, base, source, shots, label):
    for width, theme in ((1280, 'light'), (390, 'dark')):
        context = browser.new_context(viewport={'width': width, 'height': 900},
                                      color_scheme=theme, service_workers='block')
        page = context.new_page()
        page.set_default_timeout(15000)
        errors, writes = [], []
        state = {'external': False}
        page.on('pageerror', lambda error: errors.append(str(error)))
        page.on('request', lambda request: writes.append(request.url)
                if request.method == 'POST' and request.url.split('?')[0].endswith(
                    ('/open', '/takeover', '/stop', '/turn', '/create')) else None)

        def runtime(route):
            response = route.fetch()
            data = response.json()
            data.update(known=True, sdk=False, tmux=False,
                        external=state['external'], running=state['external'])
            route.fulfill(response=response, json=data)

        def live(route):
            route.fulfill(json={'known': True, 'uids': [state['uid']] if state.get('uid') and state['external'] else [],
                                'sdk_uids': [], 'tmux_uids': [], 'working_uids': []})

        page.route('**/api/session/runtime*', runtime)
        page.route('**/api/live*', live)
        try:
            page.goto(base, wait_until='networkidle')
            page.wait_for_function('T.listLoaded')
            row = source_row(page, source)
            state['uid'] = row.get_attribute('data-uid')
            row = page.locator(f'#side .item[data-uid="{state["uid"]}"]')
            assert ('~' in state['uid']) == (label == 'hub')

            def back():
                if page.locator('#detail .mobile-back').is_visible():
                    page.locator('#detail .mobile-back').click()

            for external in (False, True):
                state['external'] = external
                for mode in ('cli', 'sdk', 'cli'):
                    print(label, source, width, 'external' if external else 'offline', mode, flush=True)
                    back()
                    choose_mode(page, source, mode)
                    page.locator('#settings-dialog .modal-close').click()
                    row.click()
                    page.wait_for_function("SdkView.selection?.mode !== 'loading' && !SdkView.discovering")
                    name = f'{label}-{source}-{width}-{"external" if external else "offline"}-{mode}'
                    page.screenshot(path=str(shots/f'{name}.png'), full_page=True)
                    expected = 'sdk' if mode == 'sdk' else 'chat'
                    assert page.evaluate('SdkView.selection.mode') == expected
                    if mode == 'sdk':
                        expect(page.locator('#sdk-input')).to_be_visible()
                        expect(page.locator('#sdk-send')).to_be_disabled()
                    else:
                        expect(page.locator('#a-chat')).to_have_attribute('aria-pressed', 'true')
                    back()
                    row.click()  # Warm selection and persisted preference after reload.
                    page.reload(wait_until='networkidle')
                    page.wait_for_function("SdkView.selection?.mode !== 'loading' && !SdkView.discovering")
                    assert page.evaluate('SdkView.selection.mode') == expected
                    assert not writes, writes
                    # Leave an explicit opposite view behind before the next
                    # click, so the persisted choice competes with settings.
                    page.locator('#a-chat' if mode == 'sdk' else '#a-sdk').click()
                    back()
                    row.click()
                    page.wait_for_function("SdkView.selection?.mode !== 'loading' && !SdkView.discovering")
                    assert page.evaluate('SdkView.selection.mode') == expected
                    assert not writes, writes
            if label == 'hub' and source in ('kiro', 'codebuddy', 'droid'):
                # A Hub can serve an older node before its next deployment.
                def old_node(route):
                    response = route.fetch()
                    data = response.json()
                    for capabilities in data.get('capabilities', {}).values():
                        capabilities.pop('cli_chat_sources', None)
                    route.fulfill(response=response, json=data)
                page.route('**/api/term/list*', old_node)
                page.reload(wait_until='networkidle')
                page.wait_for_function("T.listLoaded && SdkView.selection?.mode === 'terminal'")
                expect(page.locator('#a-chat')).to_be_hidden()
                assert not writes, writes
            assert not errors, errors
        finally:
            context.close()


def exercise_chat(browser, base, source, shots, label, frame):
    width, theme = (1280, 'light') if label == 'node' else (390, 'dark')
    ctx = browser.new_context(viewport={'width':width, 'height':900}, color_scheme=theme)
    try:
        page = ctx.new_page()
        page.set_default_timeout(20000)
        page.goto(base, wait_until='networkidle')
        source_row(page, source).click()
        page.locator('#a-chat').click()
        uid = page.evaluate('S.sel')
        frame.write_text(screen(source, 'ready'))
        with page.expect_response(lambda r: r.url.endswith('/api/term/takeover')) as startup:
            page.locator('#conversation-status .composer-run-action').click()
        assert startup.value.ok, startup.value.text()
        expect(page.locator('#a-chat')).to_have_attribute('aria-pressed', 'true')
        page.reload(wait_until='networkidle')
        expect(page.locator('#a-chat')).to_have_attribute('aria-pressed', 'true')
        editor, send = page.locator('#cinput'), page.locator('#csend')
        prompt = f'{source} {label}\nsecond line'
        editor.fill(prompt)

        def check(state, code):
            frame.write_text(screen(source, state, 'local draft\nsecond row' if state == 'draft' else ''))
            def sample():
                return page.evaluate("uid => probeComposerInput(uid)", uid)
            result = sample()
            deadline = time.monotonic() + 10
            while (result.get('input') or {}).get('code') != code and time.monotonic() < deadline:
                page.wait_for_timeout(120)
                result = sample()
            assert (result.get('input') or {}).get('code') == code, (source, label, state, result)
            if state == 'draft':
                assert result['cli']['editor']['text'] == 'local draft\nsecond row', result

        trace = frame.with_suffix('.trace')
        before = trace.stat().st_size if trace.exists() else 0
        for state in ('login', 'menu', 'draft'):
            check(state, 'cli_input_pending' if state == 'draft' else 'cli_not_ready')
            expect(send).to_be_disabled()
            expect(editor).to_have_value(prompt)
            if state == 'draft':
                page.screenshot(path=str(shots/f'{source}-{label}-draft.png'))
        if source == 'kiro':
            check('lookalike', 'cli_input_pending')
            for state in ('lite','narrow','busy'):
                check(state, '')
        if source == 'droid':
            check('unfocused', 'cli_not_ready')
            check('wsl', '')
            check('busy', '')
        assert (trace.stat().st_size if trace.exists() else 0) == before
        check('ready', '')
        frame.with_suffix('.pasted').write_text(screen(source, 'pasted', prompt))
        with page.expect_response(lambda r: r.url.endswith('/api/session/conversation/send')) as sent:
            send.click()
        assert sent.value.ok and sent.value.json()['state'] == 'sent', sent.value.text()
        expect(editor).to_have_value('')
        assert trace.read_bytes()[before:] == b'\x1b[200~' + prompt.encode() + b'\x1b[201~\r', trace.read_bytes()[before:]
        page.screenshot(path=str(shots/f'{source}-{label}-sent.png'))
        # A native popup can take focus between paste and Enter.
        check('ready', '')
        editor.fill('menu after paste')
        frame.with_suffix('.pasted').write_text(screen(source, 'menu'))
        before = trace.stat().st_size
        with page.expect_response(lambda r: r.url.endswith('/api/session/conversation/send')) as refused:
            send.click()
        assert refused.value.status == 409, refused.value.text()
        assert trace.read_bytes()[before:] == b'\x1b[200~menu after paste\x1b[201~'
        expect(editor).to_have_value('menu after paste')
        stop = page.request.post(base+'/api/session/stop', data={'uid':uid})
        assert stop.ok, stop.text()
    finally:
        ctx.close()
    print('PASS CLI chat', source, label, flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=BINARY)
    parser.add_argument('--cli-chat-only', action='store_true', help='Only exercise the new PTY chat editors')
    parser.add_argument('--sources', default='codex,claude,grok,agy,opencode,kiro,codebuddy,droid')
    parser.add_argument('--screenshots', type=Path, default=Path('target/session-view-preference'))
    args = parser.parse_args()
    args.screenshots.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='sd-view-preference-') as temporary, sync_playwright() as pw:
        browser = pw.chromium.launch(headless=True)
        try:
            for source in args.sources.split(','):
                root = Path(temporary)/source
                root.mkdir()
                recognition = source in ('kiro', 'codebuddy', 'droid')
                if args.cli_chat_only and not recognition:
                    continue
                frame = root/'active.screen'
                options = {}
                if source == 'kiro' and not args.binary.resolve().with_name('sdkhost').is_file():
                    # A node-only release stage omits the unchanged ACP catalog host.
                    options['extra_env'] = {'SESSIONDOCK_SDKHOST_BIN': str(REPO/'target/debug/sdkhost')}
                if recognition:
                    frame.write_text(screen(source, 'ready'))
                    options.update(cli='shared', pty_argv=[sys.executable,
                                   str(REPO/'tests/fake_grok_composer.py'), '--screen-path', str(frame)])
                with provider(source, root, args.binary, **options) as (base, peer, extra):
                    if not args.cli_chat_only:
                        exercise(browser, base, source, args.screenshots, 'node')
                    if recognition:
                        exercise_chat(browser, base, source, args.screenshots, 'node', frame)
                    hubroot = root/'hub'
                    hubroot.mkdir()
                    hub = Hub(args.binary.resolve().with_name('sessiondock-hub'), hubroot,
                              [SimpleNamespace(name='Preferences', token=TOKEN,
                                  port=int(extra['SESSIONDOCK_NODE_BIND'].rsplit(':', 1)[1]))])
                    hub.start()
                    try:
                        hub_base = f'http://127.0.0.1:{hub.port}'
                        if not args.cli_chat_only:
                            exercise(browser, hub_base, source, args.screenshots, 'hub')
                        if recognition:
                            exercise_chat(browser, hub_base, source, args.screenshots, 'hub', frame)
                    finally:
                        hub.stop()
        finally:
            browser.close()
    print('PASS session view preference and CLI chat')


if __name__ == '__main__':
    main()
