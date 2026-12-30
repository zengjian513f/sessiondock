"""Explicit footer takeover: real private external processes, CLI host and fake SDK."""
import argparse
import html
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile
from types import SimpleNamespace
from urllib.parse import parse_qs, urlencode, urlsplit
import uuid

from playwright.sync_api import sync_playwright, expect
from codex_sdk_browser import build, server, THREAD
from codex_sdk_actions_browser import environment
from sdk_start_stop_fixtures import StartDaemon
from history_fixtures import BINARY, REPO, codex_message, codex_row, encoded
from hub_fixtures import Hub, free_port
from node_auth_fixtures import TOKEN, node_env
from private_hosts import private_hosts
from session_start_fixtures import choose_mode
from terminal_browser import SHELL_SCRIPT


def external_process(sid, cwd):
    # The private Python sleeper has Codex's argv identity but runs no real CLI.
    return subprocess.Popen(['codex', '-c', 'import time; time.sleep(180)', '--session-id', sid],
                            executable=sys.executable, cwd=cwd,
                            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def external_scan_capability(page, base, label, *, partial):
    # Only change the capability advertised to Chromium. All opens, resumes,
    # managed terminal observations and stops still use the private services.
    flags = {'live': partial, 'live_partial': partial}

    def node_caps(route):
        response = route.fetch()
        body = response.text()
        encoded = re.search(r'<meta name="sessiondock-capabilities" content="([^"]+)"', body)[1]
        caps = json.loads(html.unescape(encoded))
        caps.update(flags)
        route.fulfill(response=response, body=body.replace(encoded, html.escape(json.dumps(caps)), 1))

    def hub_caps(route):
        response = route.fetch()
        body = response.json()
        for cap in body['capabilities'].values():
            cap.update(flags)
        route.fulfill(response=response, json=body)

    if label == 'node':
        page.route(base+'/', node_caps)
    else:
        page.route('**/api/term/list*', hub_caps)


def exercise(browser, base, mode, label, root, sid, daemon, shots, *, unknown=False):
    for width, theme, partial in [(1280, 'light', False), (390, 'dark', True)]:
        case = f'{label}-{mode}-{width}' + ('-unknown' if unknown else '')
        print('takeover', case, flush=True)
        child = None if unknown else external_process(sid, root/'work')
        unrelated = external_process(str(uuid.uuid4()), root/'work')
        context = browser.new_context(viewport={'width':width, 'height':900}, color_scheme=theme,
                                      service_workers='block', has_touch=width < 720)
        page = context.new_page(); page.set_default_timeout(20000)
        mutations, errors = [], []
        page.on('pageerror', lambda error: errors.append(str(error)))
        page.on('request', lambda request: mutations.append((request.url.rsplit('/',1)[-1], request.post_data_json))
                if request.method == 'POST' and any(request.url.endswith('/'+path) for path in
                    ('stop','takeover','open','turn')) else None)
        try:
            # Partial observation can still positively identify an owner. An
            # empty observation in this mode cannot prove that a session is idle.
            if unknown or partial:
                external_scan_capability(page, base, label, partial=partial)
            page.goto(base, wait_until='networkidle')
            page.wait_for_function('T.listLoaded')
            choose_mode(page, 'codex', 'cli' if mode == 'sdk' else 'sdk')
            page.locator('#settings-dialog .modal-close').click()
            card = page.locator('#side .item[data-uid^="codex:"]').first
            uid = card.get_attribute('data-uid')
            page.evaluate('refreshLive(true)')
            card.click()
            page.locator('#a-sdk' if mode == 'sdk' else '#a-chat').click()
            footer = page.locator('#sdk-composer' if mode == 'sdk' else '#conversation-status')
            editor = page.locator('#sdk-input' if mode == 'sdk' else '#cinput')
            status = footer.locator('.sdk-status')
            expected = '未检测到外部 CLI' if partial else '外部状态未知'
            expect(status).to_have_text(expected if unknown else '正在外部CLI运行')
            action = footer.locator('.composer-run-action')
            expect(action).to_have_text('启动' if unknown else '接管')
            expect(action).to_be_enabled()
            if unknown:
                if not page.locator('#a-session-action').is_visible():
                    page.locator('#a-more').click()
                page.locator('#a-session-action').click()
                warning = page.locator('dialog.app-popup[open]')
                expect(warning).to_contain_text('请先确认对应的外部 CLI 已退出')
                page.screenshot(path=str(shots/f'{case}-delete.png'))
                warning.locator('[data-popup-action="cancel"]').click()
                expect(action).to_be_enabled()
            draft = f'保留当前草稿，接管后不自动发送 {mode} {label} {width}'
            editor.click(); editor.fill(draft); editor.click()
            expect(editor).to_have_value(draft)
            assert not mutations, mutations
            page.screenshot(path=str(shots/f'{case}-external.png'))
            action.click()
            dialog = page.locator('dialog.app-popup[open]')
            if unknown:
                expect(dialog).to_contain_text('可能仍在外部 CLI')
                expect(dialog).to_contain_text(f'启动 {mode.upper()} 模式')
            else:
                expect(dialog).to_contain_text(f'以 {mode.upper()} 模式重新启动')
            expect(action).to_be_disabled()
            assert not mutations and (child is None or child.poll() is None) and unrelated.poll() is None
            page.screenshot(path=str(shots/f'{case}-confirm.png'))
            dialog.locator('[data-popup-action="cancel"]').click()
            expect(action).to_be_enabled()
            assert not mutations and (child is None or child.poll() is None)
            expect(editor).to_have_value(draft)
            if not unknown and mode == 'sdk' and label == 'node' and width == 1280:
                for response in ({'error':'Synthetic stop failure'}, {'ok':True,'stopped':False,'stage':'uncertain'}, {'ok':True,'stopped':False}):
                    page.route('**/api/session/stop', lambda route, *, response=response:
                               route.fulfill(status=503 if 'error' in response else 200,json=response),times=1)
                    action.click(); dialog.locator('[data-popup-action="ok"]').click()
                    expect(dialog).to_contain_text('接管失败')
                    assert child.poll() is None
                    assert not any(path == 'open' for path, _ in mutations), mutations
                    expect(editor).to_have_value(draft)
                    dialog.locator('[data-popup-action="ok"]').click()
                    expect(action).to_be_enabled()
                mutations.clear()
            resumes = len(daemon.methods('thread/resume'))
            action.click(); dialog.locator('[data-popup-action="ok"]').click()
            page.wait_for_function('!ConsoleUI.busy.has(S.sel)')
            if mode == 'sdk':
                page.wait_for_function('SdkView.connected && !SdkView.readOnly')
                expect(page.locator('#a-sdk')).to_have_attribute('aria-pressed','true')
                assert [path for path, _ in mutations] == (['open'] if unknown else ['stop','open']), mutations
                assert len(daemon.methods('thread/resume')) == resumes+1
            else:
                page.wait_for_function('!!takenOver(S.sel)')
                expect(page.locator('#a-chat')).to_have_attribute('aria-pressed','true')
                assert [path for path, _ in mutations] == ['takeover'], mutations
                assert mutations[0][1].get('force', False) is (not unknown)
                assert len(daemon.methods('thread/resume')) == resumes
            if child is not None:
                child.wait(timeout=8)
            assert unrelated.poll() is None, 'takeover must not stop an unrelated native SID'
            assert all(body['uid'] == uid for _, body in mutations)
            expect(editor).to_have_value(draft)
            expect(editor).to_be_focused()
            expect(action).to_be_hidden()
            expect(status).not_to_have_text('外部状态未知')
            page.screenshot(path=str(shots/f'{case}-managed.png'))
            assert not errors, errors
            # Explicitly stop only this private fixture before the next case.
            endpoint = '/api/codex-sdk/stop' if mode == 'sdk' else '/api/session/stop'
            result = page.request.post(base+endpoint,data={'uid':uid})
            assert result.ok, result.text()
        finally:
            page.unroute_all(behavior='wait')
            context.close()
            for process in (child, unrelated):
                if process is None: continue
                if process.poll() is None: process.terminate()
                process.wait(timeout=8)



def preview_desktop(browser, base, label, shots, native):
    """Use the real preview on a large synthetic file. Only the Windows
    observation is simulated on Linux, including a failed scan and recovery."""
    original_size = native.stat().st_size
    for width, theme in ((1280, 'light'), (390, 'dark'), (1280, 'dark'), (390, 'light')):
        case = f'{label}-{width}-{theme}'
        print('desktop', case, flush=True)
        context = browser.new_context(viewport={'width':width, 'height':900},
                                      color_scheme=theme, service_workers='block')
        page = context.new_page()
        page.set_default_timeout(10000)
        errors, reads, writes = [], [], []
        page.on('pageerror', lambda exc: errors.append(str(exc)))
        external_scan_capability(page, base, label, partial=True)
        external = 'desktop'
        uid = None

        def observed(route):
            response = route.fetch()
            body = response.json()
            if uid and external == 'desktop':
                body.update(uids=[uid], external_sdk_uids=[uid], sdk_uids=[], tmux_uids=[])
            elif external == 'failed':
                body.update(scan={'enabled':True,'status':'failed'}, observed_nodes=[])
            route.fulfill(response=response, json=body)

        def record(request):
            if '/api/messages/' in request.url or '/api/watch?' in request.url:
                reads.append(request.url)
            if request.method == 'POST' and request.url.endswith(('/open','/stop','/takeover','/turn')):
                writes.append(request.url)

        page.route('**/api/live*', observed)
        page.on('request', record)
        try:
            if label == 'hub' and width == 1280 and theme == 'dark':
                rows = page.request.get(base+'/api/sessions').json()['sessions']
                row = next(r for r in rows if r['source']=='codex' and r['size']>=256*1024*1024)
                uid = row['uid']
                spec = urlencode({'node':row['node_id'], 'sid':'codex:'+row['sid'], 'record':row['path']})
                # A fast catalog can resolve a shared link before term.js loads.
                pending = []
                page.route('**/term.js*', lambda route: pending.append(route))
                page.goto(base+'/?'+spec, wait_until='commit')
                page.wait_for_function('u=>typeof S!=="undefined" && S.sel===u', arg=uid)
                pending.pop().continue_()
                page.wait_for_load_state('domcontentloaded')
                page.evaluate('refreshLive(true)')
            else:
                page.goto(base, wait_until='domcontentloaded')
                page.wait_for_function('T.listLoaded && S.sessions.some(s => s.size >= 256*1024*1024)')
                card = page.locator('#side .item[data-uid^="codex:"]').first
                uid = card.get_attribute('data-uid')
                page.evaluate('refreshLive(true)')
                card.click()
            if label == 'hub':
                context.route('**/file-manager/?*', lambda r:
                              r.fulfill(content_type='text/html', body='<h1>FileDock destination</h1>'))
            for mode, selector, box, bar in [('cli','#a-chat','#msgs','#conversation-status'),
                                              ('sdk','#a-sdk','.sdk-history','#sdk-composer')]:
                page.locator(selector).click()
                messages = page.locator(box)
                footer = page.locator(bar)
                expect(messages).to_contain_text('Latest preview answer')
                expect(messages).to_contain_text('Recent question')
                expect(messages.locator('.msg')).to_have_count(200, timeout=30000)
                expect(messages.locator('.msg').first).to_contain_text('Progress 223')
                expect(messages.locator('.turn-process.folded')).to_have_count(0)
                expect(messages).not_to_contain_text('Earlier preview answer')
                expect(messages).not_to_contain_text('unfinished tail')
                # A catalog refresh must not splice yesterday's rename into a text range.
                assert page.evaluate('loadSessions(true)')
                assert page.evaluate('cache.get(viewKey(S.sel, null)).meta.renamed_to') == 'Older title'
                roles = page.evaluate('cache.get(viewKey(S.sel, null)).msgs.map(m => m.role)')
                assert roles == ['assistant']*198 + ['user', 'assistant'], roles
                expect(messages).not_to_contain_text('/rename Older title')
                expect(footer.locator('.sdk-status')).to_have_text('ChatGPT Desktop 已打开')
                expect(footer.locator('.composer-run-action')).to_be_hidden()
                if mode == 'sdk':
                    expect(page.locator('#sdk-input')).to_be_disabled()
                if (width, theme) in ((1280, 'light'), (390, 'dark')):
                    link = messages.get_by_role('link', name='Album', exact=True)
                    params = parse_qs(urlsplit(link.get_attribute('href')).query)
                    assert int(params['preview_end'][0]) > 256*1024*1024
                    with context.expect_page() as opened:
                        link.click()
                    target = opened.value
                    if label == 'hub':
                        expect(target.locator('h1')).to_have_text('FileDock destination')
                        url = urlsplit(target.url)
                        assert url.fragment == 'section/twin'
                        args = parse_qs(url.query)
                        assert set(args) == {'node','path'} and args['path'][0].endswith('/work/album.html')
                        # An existing tab may still have the older reference-only link.
                        legacy = urlencode({'uid':uid, 'ref':params['ref'][0], 'open':1})
                        target.goto(base+'/file.html?'+legacy)
                        expect(target.locator('h1')).to_have_text('FileDock destination')
                        assert urlsplit(target.url).fragment == 'section/twin'
                    else:
                        expect(target.locator('#file-title')).to_have_text('album.html')
                    target.close()
                    link.click(button='right')
                    expect(page.locator('#file-menu-target')).to_have_text(re.compile(r'/work/album\.html$'))
                    page.screenshot(path=str(shots/f'{case}-{mode}-files.png'))
                    with page.expect_download() as saved:
                        page.locator('#file-menu [data-action="download"]').click()
                    assert Path(saved.value.path()).read_text() == '<h1>Preview album</h1>'
                    # A byte offset cannot authorize another file in the same directory.
                    denied = page.request.get(base+'/api/session/file', params={
                        'uid': uid, 'ref':'./other.html', 'preview_end':params['preview_end'][0]})
                    assert denied.status == 404, denied.status
                page.screenshot(path=str(shots/f'{case}-{mode}-desktop.png'))
                external = 'failed'
                page.evaluate('refreshLive(true)')
                expect(footer.locator('.sdk-status')).to_have_text('外部状态未知')
                external = 'scanned'
                page.evaluate('refreshLive(true)')
                expect(footer.locator('.sdk-status')).to_have_text('未检测到外部 CLI')
                expect(footer.locator('.composer-run-action')).to_have_text('启动')
                page.screenshot(path=str(shots/f'{case}-{mode}-idle.png'))
                external = 'desktop'
                page.evaluate('refreshLive(true)')
                expect(footer.locator('.sdk-status')).to_have_text('ChatGPT Desktop 已打开')
            earlier = messages.get_by_role('button', name='↑ 预览更早的对话')
            earlier.scroll_into_view_if_needed()
            page.screenshot(path=str(shots/f'{case}-gap.png'))
            earlier.click()
            expect(messages.locator('.msg')).to_have_count(400, timeout=30000)
            expect(messages.locator('.msg').first).to_contain_text('Progress 023')
            expect(messages).not_to_contain_text('Earlier preview answer')
            expect(messages).to_contain_text('Latest preview answer')
            expect(messages).not_to_contain_text('Second previous page')
            page.screenshot(path=str(shots/f'{case}-batch.png'))
            earlier.click()
            expect(messages).to_contain_text('Second previous page', timeout=30000)
            expect(messages).to_contain_text('Earlier preview answer')
            expect(messages).to_contain_text('earlier synthetic question')
            assert messages.locator('.msg').evaluate_all(
                "nodes => nodes.map(n => n.textContent.match(/Progress ([0-9]+)/)?.[1]).filter(Boolean).map(Number)"
            ) == list(range(1,421))
            expect(messages).not_to_contain_text('/rename Older title')
            expect(earlier).to_have_count(0)
            expect(messages).to_contain_text('Latest preview answer')
            assert reads and all('window=preview' in r for r in reads), reads
            page.screenshot(path=str(shots/f'{case}-earlier.png'))
            # The list learns about a completed turn while the reader is
            # looking at older text. Returning to the tail must fetch it.
            if label == 'node':
                page.locator('#a-chat').click()
                messages = page.locator('#msgs')
            scroll = page.locator('#msgs' if label == 'node' else '.sdk-msgs')
            scroll.evaluate('box => box.scrollTop = 0')
            with native.open('ab') as stream:
                stream.write(b'\n')
                stream.write(encoded(codex_message('user', 'Follow-up question')))
                stream.write(encoded(codex_message('assistant', 'New final reply')))
            assert page.evaluate('loadSessions(true)')
            assert page.evaluate('indexedSessions().byUid.get(S.sel).size') == native.stat().st_size
            expect(messages).not_to_contain_text('New final reply')
            scroll.hover()
            page.mouse.wheel(0, 10000000)
            expect(messages.get_by_text("Latest preview answer", exact=False).last).to_be_in_viewport()
            page.evaluate("syncSession(S.sel)")
            expect(messages).to_contain_text('New final reply', timeout=30000)
            expect(messages).to_contain_text('Follow-up question')
            expect(messages.locator('.msg')).to_have_count(200)
            page.screenshot(path=str(shots/f'{case}-updated.png'))
            if label == 'hub' and width == 390 and theme == 'light':
                page.route('**/api/messages/*from_preview=1*', lambda route:
                           route.fulfill(status=503, json={'error':'unavailable'}), times=1)
                messages.get_by_role('button', name='读取完整历史').click()
                expect(messages).to_contain_text('Latest preview answer')
                retry = messages.get_by_role('button', name='完整历史读取失败，点击重试')
                expect(retry).to_be_visible()
                page.screenshot(path=str(shots/f'{case}-retry.png'))
                retry.click()
                expect(messages).not_to_contain_text('对话文字预览', timeout=45000)
                expect(messages).to_contain_text('earlier synthetic question')
                expect(messages).to_contain_text('Latest preview answer')
                expect(messages.get_by_text('/rename Older title', exact=True)).to_have_count(1)
                page.screenshot(path=str(shots/f'{case}-complete.png'))
            assert not writes and not errors, (writes, errors)
        finally:
            page.unroute_all(behavior='wait')
            context.close()
            with native.open("r+b") as stream:
                stream.truncate(original_size)


def grow_preview(native):
    # A bounded projection should never decode the padding as a full history.
    padding = encoded(codex_row('turn_context', {'model':'synthetic', 'padding':'x'*65536}))
    with native.open('ab') as stream:
        for _ in range((256*1024*1024)//len(padding)+1):
            stream.write(padding)
        stream.write(encoded(codex_message('assistant','Second previous page')))
        for _ in range((9*1024*1024)//len(padding)):
            stream.write(padding)
        stream.write(encoded(codex_message('assistant','Earlier preview answer')))
        for _ in range((18*1024*1024)//len(padding)):
            stream.write(padding)
        for i in range(1,421):
            row = codex_message('assistant',f'Progress {i:03}')
            row['payload']['phase'] = 'commentary'
            stream.write(encoded(row))
        for _ in range((40*1024*1024)//len(padding)):
            stream.write(padding)
        stream.write(encoded(codex_message('user','Recent question')))
        # Tool-heavy tails can have an answer, empty ranges, then its prompt.
        for _ in range((18*1024*1024)//len(padding)):
            stream.write(padding)
        stream.write(encoded(codex_message('assistant','Latest preview answer [Album](./album.html#section/twin)')))
        stream.write(encoded(codex_row('event_msg',{'type':'task_complete','turn_id':'t'})))
        stream.write(encoded(codex_message('assistant','unfinished tail'))[:-3])

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary',type=Path,default=BINARY)
    parser.add_argument('--screenshots',type=Path,default=Path(tempfile.gettempdir())/'sessiondock-composer-takeover')
    args=parser.parse_args(); args.screenshots.mkdir(parents=True,exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='sd-footer-takeover-') as tmp, sync_playwright() as pw:
        root=Path(tmp); (root/'work').mkdir()
        (root/'work/album.html').write_text('<h1>Preview album</h1>')
        (root/'work/other.html').write_text('<h1>Unreferenced</h1>')
        corpus=build(root); sid=str(uuid.uuid4())
        native=corpus.paths['sdk']
        native.write_text(native.read_text().replace(THREAD,sid).replace('/synthetic/sdk',str(root/'work')))
        extra=environment(root,args.binary)
        config=root/'launcher.json'
        profile=json.loads(config.read_text())
        profile['profiles']=[{'id':'footer-cli','source':'codex','executable':'/bin/sh','args':['-c',SHELL_SCRIPT]}]
        config.write_text(json.dumps(profile))
        extra.update(node_env(root,free_port(),'127.0.0.0/8'))
        extra['SESSIONDOCK_PROC_ROOT']='/proc'
        with private_hosts(root), StartDaemon(root/'app.sock',native,sid) as daemon:
            with server(corpus,args.binary,root/'app.sock',extra) as base:
                hub_root=root/'hub';hub_root.mkdir()
                hub=Hub(args.binary.resolve().with_name('sessiondock-hub'),hub_root,
                    [SimpleNamespace(name='FooterNode',token=TOKEN,port=int(extra['SESSIONDOCK_NODE_BIND'].rsplit(':',1)[1]))])
                hub.env['SESSIONDOCK_FILEDOCK_URL']='/file-manager/'
                hub.start();browser=pw.chromium.launch(headless=True)
                try:
                    for unknown in (True, False):
                        for label,url in [('node',base),('hub',f'http://127.0.0.1:{hub.port}')]:
                            for mode in ('sdk','cli'):
                                exercise(browser,url,mode,label,root,sid,daemon,args.screenshots,unknown=unknown)
                    (root/'session_index.jsonl').write_bytes(encoded({
                        'id':sid, 'thread_name':'Older title', 'updated_at':'2026-09-10T10:00:00Z'}))
                    grow_preview(native)
                    for label,url in [('node',base),('hub',f'http://127.0.0.1:{hub.port}')]:
                        preview_desktop(browser, url, label, args.screenshots, native)
                finally: browser.close();hub.stop()
    print('PASS footer takeover: node/Hub, CLI/SDK, unknown external status, cancel, stop failure/uncertainty, exact process stop and preserved draft')

if __name__=='__main__':main()
