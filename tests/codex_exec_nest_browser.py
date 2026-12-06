#!/usr/bin/env python3
"""Detached Codex exec fan-out initializes nest_parent; user choices survive scans/restart."""

import argparse
from datetime import datetime, timezone
import http.client
import json
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
from urllib.parse import urlsplit

from playwright.sync_api import sync_playwright, expect
from history_fixtures import Corpus, claude_row, codex_row, get_json
import spawned_by_fixtures as fixture
from spawned_by_fixtures import BINARY, BTIME, proc_pid, server_with_env


def stamp(seconds):
    return datetime.fromtimestamp(BTIME + seconds, timezone.utc).isoformat()


def open_history(page, item, text):
    item.click()
    page.get_by_role('button', name='对话', exact=True).click()
    expect(page.locator('#msgs')).to_contain_text(text)


def first_publication(browser, root, binary):
    """New exec files must carry their parent in the first list and DOM render."""
    corpus = Corpus(root)
    def put(sid, created):
        corpus.put(sid, 'codex', [
            codex_row('session_meta', {'id': sid, 'session_id': sid,
                'cwd': '/synthetic/work', 'timestamp': stamp(created),
                'source': 'exec', 'thread_source': 'user'}),
            codex_row('response_item', {'type': 'message', 'role': 'user',
                'content': 'Inspect ' + sid})], [])
    put('parent', 101)
    proc = root / 'proc'
    proc.mkdir()
    (proc / 'stat').write_text(f'btime {BTIME}\n')
    proc_pid(proc, 100, 'codex', ['codex'], 1, fds={3: corpus.paths['parent']})
    proc_pid(proc, 200, 'python', ['python', 'dispatch.py'], 1,
             env=[('CODEX_THREAD_ID', 'parent'), ('CODEX_SESSION_ID', 'parent')])
    state = root / 'state'
    state.mkdir(mode=0o700)
    with server_with_env(corpus, {'SESSIONDOCK_PROC_ROOT': proc,
            'SESSIONDOCK_STATE_DIR': state, 'SESSIONDOCK_GROK_ACTIVE': root / 'absent'},
            binary) as (base, opener):
        context = browser.new_context(viewport={'width': 1280, 'height': 900})
        page = context.new_page()
        page.goto(base)
        page.wait_for_function('S.sessions.length === 1')
        if not page.evaluate('S.nest'):
            page.locator('#nest-toggle').click()
        # Prime the shared process cache before the new CLI exists.
        get_json(opener, base, '/api/live?force=1')
        put('fresh-worker', 401)
        fixture.START[990] = 40_000
        proc_pid(proc, 990, 'codex', ['codex', 'exec'], 200,
                 env=[('CODEX_THREAD_ID', 'parent'), ('CODEX_SESSION_ID', 'parent')],
                 fds={3: corpus.paths['fresh-worker']})
        uid = corpus.uid('fresh-worker')
        page.evaluate('''uid => {
            window.workerDepths = [];
            const sample = () => {
                const item = document.querySelector('#side .item[data-uid="' + uid + '"]');
                if (item) window.workerDepths.push(item.dataset.depth);
            };
            window.workerObserver = new MutationObserver(sample);
            window.workerObserver.observe(document.querySelector('#side'),
                {childList: true, subtree: true, attributes: true, attributeFilter: ['data-depth']});
        }''', uid)
        # User refresh forces inventory discovery inside the scanner's TTL.
        with page.expect_response(lambda response: '/api/sessions?force=1' in response.url) as response:
            page.evaluate('loadSessions(true)')
        rows = {r['sid']: r for r in response.value.json()['sessions']}
        assert rows['fresh-worker'].get('nest_parent') == {'source': 'codex', 'sid': 'parent'}, \
            'first list published a new exec worker without its parent'
        item = page.locator(f'#side .item[data-uid="{uid}"]')
        expect(item).to_have_attribute('data-depth', '1')
        open_history(page, item, 'Inspect fresh-worker')
        assert page.evaluate('window.workerDepths') and set(page.evaluate('window.workerDepths')) == {'1'}, \
            'exec worker briefly rendered as a root'
        page.evaluate('window.workerObserver.disconnect()')
        # Automatic signature polling must also publish the parent immediately.
        get_json(opener, base, '/api/live?force=1')
        put('polled-worker', 401)
        fixture.START[991] = 40_000
        proc_pid(proc, 991, 'codex', ['codex', 'exec'], 200,
                 env=[('CODEX_THREAD_ID', 'parent')], fds={3: corpus.paths['polled-worker']})
        page.wait_for_timeout(550)  # Expire the 500ms inventory cache, not the 3s process cache.
        with page.expect_response(lambda response: urlsplit(response.url).path == '/api/sessions') as response:
            page.evaluate('pollSessions()')
        wire = response.value.json()
        published = wire.get('sessions', [item['row'] for item in
            wire.get('list_delta', {}).get('collections', {}).get('sessions', {}).get('upsert', [])
            if 'row' in item])
        rows = {r['sid']: r for r in published}
        assert rows['polled-worker'].get('nest_parent') == {'source': 'codex', 'sid': 'parent'}, \
            'first automatic list poll published an exec worker without its parent'
        item = page.locator(f'#side .item[data-uid="{corpus.uid("polled-worker")}"]')
        expect(item).to_have_attribute('data-depth', '1')
        open_history(page, item, 'Inspect polled-worker')
        context.close()
    print('PASS first list publication and every Chromium render nest a newly discovered exec worker', flush=True)


def inactive_children(browser, root, binary):
    """The active filter explains omitted exec children without making them selectable."""
    corpus = Corpus(root)
    children = ['nodes', 'groups', 'audit']
    for sid in ['parent', 'unrelated', *children]:
        corpus.put(sid, 'codex', [
            codex_row('session_meta', {'id': sid, 'cwd': '/synthetic/work',
                'timestamp': stamp(101 if sid == 'parent' else 401), 'source': 'exec',
                'thread_source': 'user'}),
            codex_row('response_item', {'type': 'message', 'role': 'user',
                'content': 'Inspect ' + sid})], [])
    corpus.put('other-source', 'claude', [claude_row('other-source', 'user', 'u0', None,
        'Inspect other-source', cwd='/synthetic/work', timestamp=stamp(401))], [])
    state = root / 'state'
    state.mkdir(mode=0o700)
    (state / 'session-metadata.json').write_text(json.dumps({'schema_version': 1,
        'revision': 1, 'sessions': {corpus.uid(sid): {
            'nest_parent': {'source': 'codex', 'sid': 'parent'}, 'nest_initialized': True}
            for sid in [*children, 'other-source']}}))
    proc = root / 'proc'
    proc.mkdir()
    (proc / 'stat').write_text(f'btime {BTIME}\n')
    proc_pid(proc, 100, 'codex', ['codex'], 1, fds={3: corpus.paths['parent']})
    proc_pid(proc, 400, 'codex', ['codex', 'exec'], 100, fds={3: corpus.paths['audit']})
    with server_with_env(corpus, {'SESSIONDOCK_PROC_ROOT': proc,
            'SESSIONDOCK_STATE_DIR': state, 'SESSIONDOCK_GROK_ACTIVE': root / 'absent'},
            binary) as (base, opener):
        for width in [1280, 390]:
            context = browser.new_context(viewport={'width': width, 'height': 900})
            page = context.new_page()
            page.goto(base)
            page.wait_for_function('T.listLoaded')
            if not page.evaluate('S.nest'):
                page.locator('#nest-toggle').click()
            expect(page.locator('#session-total')).to_have_text('6')
            expect(page.locator('#session-active')).to_have_text('2')
            def item(sid):
                return page.locator(f'#side .item[data-uid="{corpus.uid(sid)}"]')
            parent = item('parent')
            hint = parent.locator('.nest-inactive')
            expect(hint).to_be_hidden()
            page.locator('#livecount').click()
            expect(hint).to_have_text('有 3 个不活跃会话（已被筛选隐藏）')
            expect(hint).to_be_visible()
            for sid in ['nodes', 'groups', 'unrelated', 'other-source']:
                expect(item(sid)).to_have_count(0)
            expect(page.locator('#side .gcount')).to_have_text('2')
            parent.locator('.nest-caret').click()
            expect(hint).to_be_hidden()
            expect(parent.locator('.nest-caret')).to_have_attribute('title', '展开 1 项，另有 3 个不活跃会话')
            parent.locator('.nest-caret').press('Enter')
            expect(hint).to_be_visible()
            # Source exclusions remain exclusions, not inactive children.
            page.locator('#allcount').click()
            page.locator('#chips button[data-source="claude"]').click()
            page.locator('#livecount').click()
            expect(hint).to_have_text('有 2 个不活跃会话（已被筛选隐藏）')
            page.locator('#nest-flat').click()
            expect(hint).to_be_hidden()
            page.locator('#nest-toggle').click()
            expect(hint).to_be_visible()
            page.locator('#q').fill('Inspect parent')
            expect(hint).to_be_hidden()
            page.locator('#q').fill('')
            expect(hint).to_have_text('有 2 个不活跃会话（已被筛选隐藏）')
            # Finish the remaining worker; background live polling updates both
            # list membership and the hint, including an inactive-only branch.
            shutil.rmtree(proc / '400')
            expect(page.locator('#session-active')).to_have_text('1', timeout=15000)
            expect(hint).to_have_text('有 3 个不活跃会话（已被筛选隐藏）')
            expect(parent.locator('.nest-caret')).to_be_visible()
            parent.locator('.nest-caret').click()
            expect(hint).to_be_hidden()
            expect(parent.locator('.nest-caret')).to_have_attribute('title', '展开 3 个不活跃会话')
            parent.locator('.nest-caret').click()
            expect(hint).to_be_visible()
            page.locator('#allcount').click()
            expect(hint).to_be_hidden()
            for sid in children:
                expect(item(sid)).to_have_attribute('data-depth', '1')
                open_history(page, item(sid), 'Inspect ' + sid)
                if page.evaluate('document.body.classList.contains("mobile-detail")'):
                    page.locator('.dhead .mobile-back').first.click()
            context.close()
            proc_pid(proc, 400, 'codex', ['codex', 'exec'], 100,
                     fds={3: corpus.paths['audit']})
            get_json(opener, base, '/api/live?force=1')
    print('PASS inactive child hint, fold/keyboard, source/search/flat filters, live exit, all histories, desktop/mobile', flush=True)


def completing_birth(browser, root, binary):
    """A partial first native record must not consume completed birth preparation."""
    corpus = Corpus(root)
    corpus.put('parent', 'codex', [codex_row('session_meta', {
        'id': 'parent', 'cwd': '/synthetic/research', 'timestamp': stamp(101)})], [])
    corpus.put('birth-worker', 'codex', [], [])
    child = corpus.paths['birth-worker']
    # The path/SID already exist, but the CLI has not completed its first line.
    child.write_bytes(b'{"type":"session_meta","payload":')
    proc = root / 'proc'
    proc.mkdir()
    (proc / 'stat').write_text(f'btime {BTIME}\n')
    proc_pid(proc, 100, 'codex', ['codex'], 1, fds={3: corpus.paths['parent']})
    state = root / 'state'
    state.mkdir(mode=0o700)
    with server_with_env(corpus, {'SESSIONDOCK_PROC_ROOT': proc,
            'SESSIONDOCK_STATE_DIR': state, 'SESSIONDOCK_GROK_ACTIVE': root / 'absent'},
            binary) as (base, opener):
        context = browser.new_context(viewport={'width': 608, 'height': 900})
        page = context.new_page()
        page.goto(base)
        page.wait_for_function('S.sessions.length === 2')
        if not page.evaluate('S.nest'):
            page.locator('#nest-toggle').click()
        initial = page.evaluate('uid => S.sessions.find(s => s.uid === uid)', corpus.uid('birth-worker'))
        get_json(opener, base, '/api/live?force=1')
        fixture.START[992] = 40_000
        proc_pid(proc, 992, 'codex', ['codex', 'exec'], 1,
                 env=[('CODEX_THREAD_ID', 'parent')], fds={3: child})
        corpus.put('birth-worker', 'codex', [
            codex_row('session_meta', {'id': initial['sid'], 'session_id': initial['sid'],
                'cwd': '/synthetic/research/jobs/one', 'timestamp': stamp(401),
                'source': 'exec', 'thread_source': 'user'}),
            codex_row('response_item', {'type': 'message', 'role': 'user',
                'content': 'Inspect completed birth'})], [])
        with page.expect_response(lambda r: '/api/sessions?force=1' in r.url) as response:
            page.evaluate('loadSessions(true)')
        row = next(r for r in response.value.json()['sessions'] if r['uid'] == corpus.uid('birth-worker'))
        assert row.get('nest_parent') == {'source': 'codex', 'sid': 'parent'}, \
            'partial native row consumed the first completed birth preparation'
        item = page.locator(f'#side .item[data-uid="{corpus.uid("birth-worker")}"]')
        expect(item).to_have_attribute('data-depth', '1')
        open_history(page, item, 'Inspect completed birth')
        context.close()
    print('PASS partial native identity completes under its launch parent on first publication', flush=True)


def external_launch_receipts(browser, root, binary, screenshots):
    """The dispatcher still has the start events after its exec workers are gone."""
    corpus = Corpus(root)

    def put(sid, created, *, failed=False):
        meta = codex_row('session_meta', {
            'id': sid, 'session_id': sid, 'cwd': '/synthetic/batch',
            'timestamp': stamp(created), 'source': 'exec', 'originator': 'codex_sdk_ts',
            'thread_source': 'user',
        })
        entry = (codex_row('event_msg', {'type': 'task_started'}) if failed else
                 codex_row('response_item', {'type': 'message', 'role': 'user', 'content': f'Inspect {sid}'}))
        corpus.put(sid, 'codex', [meta, entry], [])

    put('report-parent', 101)
    put('failed-worker', 401, failed=True)
    put('same-directory', 401)
    put('older-session', 100)
    proc = root / 'proc'
    (proc / 'net').mkdir(parents=True)
    (proc / 'stat').write_text(f'btime {BTIME}\n')
    proc_pid(proc, 200, 'node', ['node', 'dispatch.mjs'], 1,
             env=[('CODEX_THREAD_ID', 'report-parent')], fds={4: 'socket:[900]'})
    state = root / 'state'
    state.mkdir(mode=0o700)
    env = {'SESSIONDOCK_PROC_ROOT': proc, 'SESSIONDOCK_STATE_DIR': state,
           'SESSIONDOCK_GROK_ACTIVE': root / 'absent'}
    with server_with_env(corpus, env, binary) as (base, _):
        def report(*ids, identified=True, inode=900):
            port = urlsplit(base).port
            conn = http.client.HTTPConnection('127.0.0.1', port, timeout=20)
            try:
                conn.connect()
                local = conn.sock.getsockname()[1]
                socket_row = f' 0: 0100007F:{local:04X} 0100007F:{port:04X} 01 0 0 0 0 0 {inode}\n'
                (proc / 'net/tcp').write_text('header\n' + (socket_row if identified else ''))
                conn.request('POST', '/api/codex-sdk/record-launches',
                             json.dumps({'thread_ids': ids}), {'Content-Type': 'application/json'})
                response = conn.getresponse()
                return response.status, json.loads(response.read())
            finally:
                conn.close()

        page = browser.new_page(viewport={'width': 1280, 'height': 900})
        page.goto(base)
        page.wait_for_function('T.listLoaded')
        if not page.evaluate('S.nest'):
            page.locator('#nest-toggle').click()

        def item(sid):
            return page.locator(f'#side .item[data-uid="{corpus.uid(sid)}"]')

        expect(item('failed-worker')).to_have_attribute('data-depth', '0')
        status, refusal = report('failed-worker', identified=False)
        assert status == 409 and refusal['code'] == 'sdk_launch_parent_unknown', refusal
        assert report('failed-worker', 'late-worker', 'post-restart', 'older-session', 'report-parent') == (200, {
            'recorded': ['failed-worker'], 'pending': ['late-worker', 'post-restart'],
            'skipped': ['older-session', 'report-parent'],
        })
        proc_pid(proc, 300, 'node', ['node', 'second.mjs'], 1,
                 env=[('CODEX_THREAD_ID', 'same-directory')], fds={4:'socket:[901]'})
        assert report('conflicting')[1]['pending'] == ['conflicting']
        assert report('conflicting', inode=901)[1]['pending'] == ['conflicting']
        put('conflicting', 403)
        assert report('conflicting')[1]['skipped'] == ['conflicting']
        assert report('conflicting', inode=901)[1]['skipped'] == ['conflicting']
        shutil.rmtree(proc / '300')
        put('late-worker', 402)
        page.reload()
        expect(item('failed-worker')).to_have_attribute('data-depth', '1')
        expect(item('late-worker')).to_have_attribute('data-depth', '1')
        expect(item('same-directory')).to_have_attribute('data-depth', '0')
        expect(item('conflicting')).to_have_attribute('data-depth', '0')
        open_history(page, item('late-worker'), 'Inspect late-worker')
        if screenshots:
            screenshots.mkdir(parents=True, exist_ok=True)
            page.screenshot(path=screenshots / 'external-launch-wide.png', full_page=True)
        item('failed-worker').click(button='right')
        page.locator('#item-menu [data-act="detach"]').click()
        expect(item('failed-worker')).to_have_attribute('data-depth', '0')
        assert report('failed-worker', 'late-worker') == (200, {
            'recorded': ['late-worker'], 'pending': [], 'skipped': ['failed-worker'],
        })
        page.close()

    shutil.rmtree(proc / '200')
    put('post-restart', 403)
    with server_with_env(corpus, env, binary) as (base, _):
        page = browser.new_page(viewport={'width': 390, 'height': 844}, color_scheme='dark')
        page.goto(base)
        page.wait_for_function('T.listLoaded')
        if not page.evaluate('S.nest'):
            page.locator('#nest-toggle').click()
        expect(item('failed-worker')).to_have_attribute('data-depth', '0')
        expect(item('late-worker')).to_have_attribute('data-depth', '1')
        expect(item('post-restart')).to_have_attribute('data-depth', '1')
        if screenshots:
            page.screenshot(path=screenshots / 'external-launch-narrow.png', full_page=True)
        open_history(page, item('late-worker'), 'Inspect late-worker')
        page.close()
    print('PASS exited SDK workers, pending identities, caller evidence, detach/retry and restart', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=BINARY)
    parser.add_argument('--screenshots', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='codex-exec-nest-') as tmp, sync_playwright() as pw:
        root = Path(tmp)
        browser = pw.chromium.launch(headless=True)
        external_launch_receipts(browser, root / 'external-launches', args.binary, args.screenshots)
        first_publication(browser, root / 'first-publication', args.binary)
        completing_birth(browser, root / 'completing-birth', args.binary)
        inactive_children(browser, root / 'inactive-children', args.binary)
        corpus = Corpus(root)
        children = [f'exec-worker-{i}' for i in range(6)]
        sdk_exec = {*children, 'standalone'}
        for sid in ['parent', 'other', 'resumed', 'standalone', 'cycle-parent', 'cycle-child', 'imported-detached', 'imported-attached', *children]:
            created = 101 if sid in ('parent', 'cycle-parent') else 150 if sid in ('other', 'resumed') else 401
            corpus.put(sid, 'codex', [
                codex_row('session_meta', {'id': sid, 'session_id': sid, 'cwd': '/synthetic/work',
                    'timestamp': stamp(created),
                    'source': 'exec' if sid in sdk_exec else 'cli',
                    'originator': 'codex_sdk_ts' if sid in sdk_exec else 'codex',
                    'thread_source': 'user'}),
                codex_row('response_item', {'type': 'message', 'role': 'user',
                    'content': 'Inspect ' + sid})], [])
        proc = root / 'proc'
        proc.mkdir()
        (proc / 'stat').write_text(f'btime {BTIME}\n')
        proc_pid(proc, 100, 'codex', ['codex'], 1, fds={3: corpus.paths['parent']})
        inherited = [('CODEX_THREAD_ID', 'parent'), ('CODEX_SESSION_ID', 'parent')]
        # Reparented nohup dispatcher: no live CLI ancestor remains.
        proc_pid(proc, 200, 'python', ['python', 'dispatch.py'], 1, env=inherited)
        # Transient systemd services share a manager, but only the identified
        # dispatcher received CODEX_THREAD_ID. Its SDK subprocesses can omit it.
        fixture.START.update({201: 19_000, 202: 20_000, 203: 20_000})
        proc_pid(proc, 201, 'systemd', ['systemd', '--user'], 1)
        proc_pid(proc, 202, 'node', ['node', 'sdk-dispatch.mjs'], 201,
                 env=[('CODEX_THREAD_ID', 'parent')])
        proc_pid(proc, 203, 'node', ['node', 'sdk-dispatch.mjs'], 201)
        for i, sid in enumerate(children):
            pid = 900 + i
            fixture.START[pid] = 40_000
            proc_pid(proc, pid, 'codex', ['codex', 'exec', '--json'],
                     202 if i >= 2 else 200, env=() if i >= 2 else inherited,
                     fds={3: corpus.paths[sid]})
        for pid, sid in [(950, 'imported-detached'), (951, 'imported-attached')]:
            fixture.START[pid] = 40_000
            proc_pid(proc, pid, 'codex', ['codex', 'exec'], 200,
                     env=inherited, fds={3: corpus.paths[sid]})
        proc_pid(proc, 400, 'codex', ['codex', 'exec', 'resume', 'resumed'], 200,
                 env=inherited, fds={3: corpus.paths['resumed']})
        fixture.START[500] = 40_000
        proc_pid(proc, 500, 'codex', ['codex', 'exec', '--json'], 203,
                 fds={3: corpus.paths['standalone']})
        fixture.START.update({600: 10_000, 601: 40_000})
        proc_pid(proc, 600, 'codex', ['codex'], 1, fds={3: corpus.paths['cycle-parent']})
        proc_pid(proc, 601, 'codex', ['codex', 'exec'], 600,
                 env=[('CODEX_THREAD_ID', 'cycle-parent')], fds={3: corpus.paths['cycle-child']})
        state = root / 'state' 
        state.mkdir(mode=0o700)
        legacy = root / 'legacy/session-meta.json'
        legacy.parent.mkdir()
        legacy.write_text(json.dumps({'version': 1, 'sessions': {
            corpus.uid('cycle-parent'): {'nest_parent': {'source': 'codex', 'sid': 'cycle-child'}},
            corpus.uid('imported-detached'): {'spawned_by': {'source': 'codex', 'sid': 'parent'}, 'nest_independent': True},
            corpus.uid('imported-attached'): {'spawned_by': {'source': 'codex', 'sid': 'parent'}, 'nest_parent': {'source': 'codex', 'sid': 'other'}},
        }}))
        subprocess.run(['python3', str(Path(__file__).with_name('meta_import.py')),
                        '--python-meta', str(legacy), '--out-dir', str(state)],
                       check=True, capture_output=True, timeout=20)
        env = {'SESSIONDOCK_PROC_ROOT': proc, 'SESSIONDOCK_STATE_DIR': state,
               'SESSIONDOCK_GROK_ACTIVE': root / 'absent'}
        for restarted in (False, True):
            with server_with_env(corpus, env, args.binary) as (base, opener):
                # Background discovery must work without opening /api/live.
                deadline = time.monotonic() + 18
                while True:
                    rows = {r['sid']: r for r in get_json(opener, base, '/api/sessions?force=1')['sessions']}
                    if all(rows[s].get('nest_parent') for s in children[2:]):
                        break
                    assert time.monotonic() < deadline, 'exec children never acquired their parent'
                    time.sleep(.1)
                assert all(rows[s]['nest_parent'] == {'source': 'codex', 'sid': 'parent'} for s in children[2:])
                assert 'nest_parent' not in rows['resumed'], 'resuming an existing session is not birth'
                assert 'nest_parent' not in rows['cycle-child'], 'automatic attachment created a manual-parent cycle'
                assert 'nest_parent' not in rows['standalone'], 'same cwd is not launch evidence'
                assert 'nest_parent' not in rows['imported-detached'], 'import lost the detach decision'
                assert rows['imported-attached']['nest_parent']['sid'] == 'other', 'import lost the explicit parent'
                assert all('spawned_by' not in r and 'nest_initialized' not in r for r in rows.values())
                context = browser.new_context(viewport={'width': 1280, 'height': 900})
                page = context.new_page()
                page.goto(base)
                page.wait_for_function('T.listLoaded')
                if not page.evaluate('S.nest'):
                    page.locator('#nest-toggle').click()
                page.wait_for_function('S.sessions.length >= 10')
                def item(sid):
                    return page.locator(f'#side .item[data-uid="{corpus.uid(sid)}"]')

                def choose_action(sid, action):
                    row = item(sid)
                    row.scroll_into_view_if_needed()
                    # Sidebar scroll dismisses open menus. Let that event run
                    # before opening the menu for a previously offscreen row.
                    page.evaluate('() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))')
                    row.click(button='right')
                    page.locator(f'#item-menu [data-act="{action}"]').click()

                expect(item('imported-detached')).to_have_attribute('data-depth', '0')
                expect(item('imported-attached')).to_have_attribute('data-depth', '1')
                open_history(page, item('imported-detached'), 'Inspect imported-detached')
                for sid in children[2:]:
                    expect(item(sid)).to_have_attribute('data-depth', '1')
                open_history(page, item(children[2]), 'Inspect ' + children[2])
                expect(item('standalone')).to_have_attribute('data-depth', '0')
                open_history(page, item('standalone'), 'Inspect standalone')
                if not restarted:
                    choose_action(children[0], 'detach')
                    expect(item(children[0])).to_have_attribute('data-depth', '0')
                    choose_action(children[1], 'attach')
                    item('other').click()
                    page.wait_for_function('uid => S.sessions.find(s => s.uid === uid).nest_parent?.sid === "other"', arg=corpus.uid(children[1]))
                else:
                    choose_action('standalone', 'attach')
                    item('parent').click()
                    expect(item('standalone')).to_have_attribute('data-depth', '1')
                get_json(opener, base, '/api/live?force=1')
                page.evaluate('pollSessions()')
                expect(item(children[0])).to_have_attribute('data-depth', '0')
                rows = {r['sid']: r for r in get_json(opener, base, '/api/sessions?force=1')['sessions']}
                assert 'nest_parent' not in rows[children[0]]
                assert rows[children[1]]['nest_parent']['sid'] == 'other'
                context.close()
        # Completed workers keep their recorded attachment through another restart.
        for entry in proc.iterdir():
            if entry.is_dir():
                shutil.rmtree(entry)
        with server_with_env(corpus, env, args.binary) as (base, opener):
            assert not get_json(opener, base, '/api/live?force=1')['uids']
            rows = {r['sid']: r for r in get_json(opener, base, '/api/sessions?force=1')['sessions']}
            assert rows[children[2]]['nest_parent']['sid'] == 'parent'
            assert rows['standalone']['nest_parent']['sid'] == 'parent'
            assert 'nest_parent' not in rows[children[0]]
        browser.close()
    print('PASS Codex SDK exec via detached dispatchers, explicit recovery, Chromium open/detach/attach, resume isolation, restart and exit persistence')


if __name__ == '__main__':
    main()
