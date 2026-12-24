"""Select native units in Chromium, move across private hosts, retain nesting."""
# run_validation: skip
import argparse
from contextlib import ExitStack
import json
from pathlib import Path
import sqlite3
import tempfile
import time
from types import SimpleNamespace

from playwright.sync_api import expect, sync_playwright
from history_fixtures import BINARY, Corpus, codex_row, codex_message, encoded, isolated_server
from hub_fixtures import Hub, free_port, scoped
from node_auth_fixtures import node_env, TOKEN
from opencode_sdk_fixtures import FakeOpenCode, SID
from session_background_fixtures import BlockedNode, directory_check_env
from session_bundle_browser import Peer
from session_cli_browser import cli
from session_transfer_browser import ident
from transfer_ui import select_target, submit_transfer, wait_transfer


def corpus_at(root, count=5, extra=()):
    corpus = Corpus(root)
    for name in ('claude', 'codex', 'grok', 'workspace', 'state', 'proc', 'ids', 'trash'):
        (root/name).mkdir(parents=True, exist_ok=True)
    for number in (*range(1, count + 1), *extra):
        meta = {'id': ident(number), 'cwd': str(root/'workspace'), 'timestamp': '2026-11-01T00:00:00Z'}
        if count > 5 and number in (4, 9):
            parent = ident(2 if number == 4 else 8)
            meta['parent_thread_id'] = parent
            meta['source'] = {'subagent': {'thread_spawn': {'parent_thread_id': parent}}}
        if count > 5 and number == 5:
            meta['forked_from_id'] = ident(1)
        corpus.put(str(number), 'codex', [codex_row('session_meta', meta),
            codex_message('user', f'研究会话 {number}：保留父子归属与跨机器历史'),
            codex_message('assistant', f'会话 {number} 的独立历史', 2)], [])
        path = corpus.paths[str(number)]
        native_path = root/'codex/sessions'/f'rollout-2026-11-01T00-00-00-{ident(number)}.jsonl'
        native_path.parent.mkdir(exist_ok=True)
        path.rename(native_path)
        corpus.paths[str(number)] = native_path
    return corpus


def cli_move(page, binary, hub_url, local_url, source, source_node, target_node):
    old_uid = scoped(source_node.nid, source.uid('90'))
    history = '会话 90 的独立历史'
    page.goto(hub_url, wait_until='domcontentloaded')
    page.locator(f'#side .item[data-uid="{old_uid}"]').click()
    expect(page.get_by_text(history, exact=True)).to_be_visible()

    def move(*args):
        return cli(binary, hub_url, source.root, local_url, 'move', old_uid, '--to', target_node.name, *args)

    plan = move('--plan', '--members', old_uid)
    operation = plan['operation_id']
    assert plan['target_node'] == target_node.nid and plan['new_ids'] is False, plan
    assert [row['uid'] for row in plan['sessions']] == [old_uid] and source.paths['90'].is_file(), plan
    submitted = move('--apply', '--operation-id', operation)
    assert submitted['request']['operation_id'] == operation, submitted
    deadline = time.monotonic() + 45
    while True:
        progress = move('--status', '--operation-id', operation)
        if progress['phase'] == 'complete':
            break
        assert progress['phase'] not in ('aborted', 'cleanup_pending') and time.monotonic() < deadline, progress
        time.sleep(.15)

    result = progress['result']
    new_uid = result['target_uid']
    assert new_uid.startswith('codex:' + target_node.nid + '~') and not source.paths['90'].exists(), result
    assert set(result['link_map'].values()) == {'codex:' + ident(90)}, result
    page.reload(wait_until='domcontentloaded')
    page.locator(f'#side .item[data-uid="{new_uid}"]').click()
    expect(page.get_by_text(history, exact=True)).to_be_visible()
    expect(page.locator(f'#side .item[data-uid="{old_uid}"]')).to_have_count(0)
    print('PASS CLI move --plan, --apply, --status across private hosts; same session history on destination', flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=BINARY)
    parser.add_argument('--peer', default='lyra', help='Private SSH peer with the shared checkout')
    parser.add_argument('--screenshots', type=Path, default=Path('target/selected-move-review'))
    parser.add_argument('--agy-only', action='store_true', help='Move Agy and its native agents between private nodes')
    parser.add_argument('--cli-catalog-matrix', action='store_true',
                        help='Run the private cross-machine CLI move matrix for all four file-based sources')
    args = parser.parse_args()
    if args.agy_only:
        from agy_move_fixtures import exercise_move
        exercise_move(args.binary, args.peer, args.screenshots)
        return
    if args.cli_catalog_matrix:
        from session_cli_move_matrix_fixtures import check_move_matrix
        with sync_playwright() as pw:
            browser = pw.chromium.launch(headless=True)
            try:
                check_move_matrix(browser, args.binary, args.peer)
            finally:
                browser.close()
        return
    args.screenshots.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='sessiondock-selected-move-') as temporary, sync_playwright() as pw, ExitStack() as stack:
        root = Path(temporary)
        source = corpus_at(root/'source', 12, extra=(90,))
        third = corpus_at(root/'third', 5)
        original = source.paths['12']
        recovery = source.root/'codex/tmp/enospc-recovery.fixture'/original.name
        recovery.parent.mkdir(parents=True)
        with original.open('rb') as stream:
            recovery.write_bytes(stream.readline())
        continuation = original.with_stem(f'rollout-2026-11-01T01-00-00-{ident(12)}_{ident(13)}')
        continuation.write_bytes(encoded(codex_row('session_meta', {
            'id': ident(12), 'cwd': str(source.root/'workspace'), 'timestamp': '2026-11-01T01:00:00Z',
            'history_base': {'thread_id': ident(12), 'end_byte_offset': original.stat().st_size,
                             'end_ordinal_exclusive': 3},
        }, 3)) + encoded(codex_message('user', '续接后的独立提问', 4)))
        source.paths['12-continuation'] = continuation
        with sqlite3.connect(source.root/'codex/state_5.sqlite') as db:
            db.execute('CREATE TABLE threads(id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL)')
            db.execute('INSERT INTO threads VALUES (?, ?)', (ident(12), str(continuation)))
        with sqlite3.connect(source.root/'codex/thread_history_1.sqlite') as db:
            db.execute('CREATE TABLE thread_history_projection_state(thread_id TEXT PRIMARY KEY, '
                       'next_rollout_byte_offset INTEGER, next_rollout_ordinal INTEGER)')
            db.execute('INSERT INTO thread_history_projection_state VALUES (?, ?, ?)',
                       (ident(12), continuation.stat().st_size, 5))
        source_only_cwd = source.root/'private review workspace '
        source_only_cwd.mkdir()
        records = source.paths['9'].read_text().splitlines(keepends=True)
        agent = json.loads(records[0])
        agent['payload']['cwd'] = str(source_only_cwd)
        source.paths['9'].write_text(json.dumps(agent) + '\n' + ''.join(records[1:]))
        nodes = [SimpleNamespace(name=name, nid=letter*32, port=free_port(), token=TOKEN)
                 for name, letter in (('源机器', 'a'), ('目标机器', 'b'), ('第三节点', 'c'))]
        for corpus, node in ((source, nodes[0]), (third, nodes[2])):
            (corpus.root/'ids/node-id').write_text(node.nid+'\n')
        source_proxy = BlockedNode(nodes[0].port)
        source_proxy.blocked = False
        stack.callback(source_proxy.close)
        hub_source = SimpleNamespace(**{**vars(nodes[0]), 'port': source_proxy.port})
        metadata = source.root/'state/session-metadata.json'
        metadata.write_text(json.dumps({'schema_version': 1, 'revision': 1, 'sessions': {
            source.uid('1'): {'fork_parent_visible': True},
            source.uid('2'): {'nest_parent': {'source': 'codex', 'sid': ident(1)}, 'nest_initialized': True},
            source.uid('3'): {'nest_parent': {'source': 'codex', 'sid': ident(2)}, 'nest_initialized': True},
            source.uid('7'): {'nest_parent': {'source': 'codex', 'sid': ident(4), 'node_id': nodes[2].nid},
                              'nest_initialized': True},
            source.uid('8'): {'nest_parent': {'source': 'codex', 'sid': ident(5), 'node_id': nodes[2].nid},
                              'nest_initialized': True},
            source.uid('11'): {'nest_parent': {'source': 'codex', 'sid': ident(10)}, 'nest_initialized': True},
        }}))
        (third.root/'state/session-metadata.json').write_text(json.dumps({'schema_version': 1, 'revision': 1,
            'sessions': {
                third.uid('1'): {'nest_parent': {'source': 'codex', 'sid': ident(1), 'node_id': nodes[0].nid},
                                 'nest_initialized': True},
                third.uid('2'): {'nest_parent': {'source': 'codex', 'sid': ident(1)}, 'nest_initialized': True},
                third.uid('3'): {'nest_parent': {'source': 'codex', 'sid': ident(2), 'node_id': nodes[1].nid},
                                 'nest_initialized': True},
                third.uid('4'): {'nest_parent': {'source': 'codex', 'sid': ident(6), 'node_id': nodes[0].nid},
                                 'nest_initialized': True},
                third.uid('5'): {'nest_parent': {'source': 'codex', 'sid': ident(7), 'node_id': nodes[0].nid},
                                 'nest_initialized': True},
            }}))
        remote = Peer(args.peer, root, source,
                      {kind: str(source.root/kind) for kind in ('claude', 'codex', 'grok')}, nodes[1], args.binary,
                      directory_checks=True)
        stack.callback(remote.close)
        remote.call('start')
        fixture_root = source.root/'opencode-fixture'
        fixture_root.mkdir()
        fake = stack.enter_context(FakeOpenCode(fixture_root))
        env = node_env(source.root, nodes[0].port, '127.0.0.0/8')
        env.update(SESSIONDOCK_PROC_ROOT=str(source.root/'proc'), SESSIONDOCK_OPENCODE_DB=str(fake.db),
                   SESSIONDOCK_OPENCODE_ROOT=str(source.root/'opencode-mirror'))
        base, _ = stack.enter_context(isolated_server(source, args.binary, state_dir=source.root/'state',
            trash_dir=source.root/'trash', extra_env=env))
        stack.enter_context(isolated_server(third, args.binary, state_dir=third.root/'state',
            trash_dir=third.root/'trash', extra_env={**node_env(third.root, nodes[2].port, '127.0.0.0/8'),
                **directory_check_env(third.root, args.binary)}))
        hubroot = root/'hub'
        hubroot.mkdir()
        hub = Hub(args.binary.resolve().with_name('sessiondock-hub'), hubroot, [hub_source, *nodes[1:]])
        hub.start()
        stack.callback(hub.stop)
        browser = pw.chromium.launch(headless=True)
        stack.callback(browser.close)
        context = browser.new_context(viewport={'width': 1280, 'height': 900}, service_workers='block')
        stack.callback(context.close)
        page = context.new_page()
        errors = []
        page.on('pageerror', lambda error: errors.append(str(error)))
        page.set_default_timeout(20000)
        page.goto(f'http://127.0.0.1:{hub.port}', wait_until='networkidle')
        catalog = page.request.get(base+'/api/sessions?force=1').json()['sessions']
        unsupported = next(row['uid'] for row in catalog if row['source'] == 'opencode')
        response = page.request.post(base+'/api/session/nest', data={'uid': unsupported, 'parent_uid': source.uid('1')})
        assert response.ok, response.text()
        page.reload(wait_until='networkidle')
        selected = scoped(nodes[0].nid, source.uid('1'))

        def choose(uid, *, wait_for_tree=True):
            if page.locator('#detail .mobile-back').is_visible():
                page.locator('#detail .mobile-back').click()
            row = page.locator(f'#side .item[data-uid="{uid}"]')
            if not row.is_visible():
                page.locator('#nest-flat').click()
            # The sidebar closes its context menu when a pending scroll fires.
            row.scroll_into_view_if_needed()
            page.evaluate('() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))')
            row.click(button='right')
            page.locator('#item-menu [data-act="clone"]').click()
            dialog = page.locator('#clone-group-dialog')
            if wait_for_tree:
                expect(dialog.locator('.transfer-tree input[data-uid]').first).to_be_attached()
            return dialog

        def checkbox(dialog, uid):
            return dialog.locator(f'.transfer-tree input[data-uid="{uid}"]')

        def read_tree(uid):
            with page.expect_response(lambda r: r.url.endswith('/api/session/transfer/tree')) as response:
                dialog = choose(uid, wait_for_tree=False)
            assert response.value.ok, response.value.text()
            expect(dialog.locator('.transfer-tree input[data-uid]').first).to_be_attached()
            return dialog, response.value.json()['sessions']

        third_child = scoped(nodes[2].nid, third.uid('1'))
        third_grandchild = scoped(nodes[2].nid, third.uid('2'))
        orphan = scoped(nodes[2].nid, third.uid('3'))
        inventory = page.request.get(f'http://127.0.0.1:{hub.port}/api/sessions?force=1').json()['sessions']
        remote_order = [row['uid'] for row in inventory if row['uid'] in (third_child, third_grandchild)]

        # Inspect the full tree in both responsive layouts, with default selections,
        # disabled unsupported/other-node members and linked native dependencies.
        # A cold source relationship scan can leave the response idle beyond
        # the Hub's regular ten-second proxy deadline.
        source_proxy.tree_delay = 12
        for width, theme in ((1280, 'light'), (390, 'dark')):
            page.set_viewport_size({'width': width, 'height': 900})
            page.emulate_media(color_scheme=theme)
            dialog, tree = read_tree(selected)
            source_proxy.tree_delay = 0
            assert len(remote_order) == 2 and [row['uid'] for row in tree[-2:]] == remote_order, tree
            parents = {row['uid']: row.get('parent_uid') for row in tree}
            assert parents[third_child] == selected and parents[third_grandchild] == third_child, parents
            assert orphan not in parents, parents
            for number in ('1', '2', '3', '4', '5'):
                expect(checkbox(dialog, scoped(nodes[0].nid, source.uid(number)))).to_be_checked()
            expect(checkbox(dialog, scoped(nodes[0].nid, unsupported))).to_be_disabled()
            expect(checkbox(dialog, third_child)).to_be_disabled()
            expect(checkbox(dialog, third_grandchild)).to_be_disabled()
            checkbox(dialog, scoped(nodes[0].nid, source.uid('2'))).uncheck()
            expect(checkbox(dialog, scoped(nodes[0].nid, source.uid('4')))).not_to_be_checked()
            expect(checkbox(dialog, scoped(nodes[0].nid, source.uid('3')))).to_be_checked()
            expect(dialog.locator('#transfer-select-all')).to_have_js_property('indeterminate', True)
            expect(dialog.locator('[name="transfer-mode"], #transfer-new-ids')).to_have_count(0)
            page.screenshot(path=str(args.screenshots/f'tree-{width}-{theme}.png'), full_page=True)
            dialog.locator('.transfer-table-scroll').hover()
            page.mouse.wheel(0, 600)
            page.wait_for_function("document.querySelector('#clone-group-dialog .transfer-table-scroll').scrollTop > 0")
            page.screenshot(path=str(args.screenshots/f'tree-bottom-{width}-{theme}.png'), full_page=True)
            dialog.locator('.clone-cancel').click()
        print('PASS tree defaults, unsupported/remote gray, native dependency linking, responsive layout', flush=True)

        page.set_viewport_size({'width': 1280, 'height': 900})
        page.emulate_media(color_scheme='light')

        # Open from the remote leaf to verify the same display edges work in
        # the other direction, even with matching SIDs on different nodes.
        dialog, tree = read_tree(third_grandchild)
        parents = {row['uid']: row.get('parent_uid') for row in tree}
        assert parents[third_grandchild] == third_child and parents[third_child] == selected, parents
        assert parents[scoped(nodes[0].nid, source.uid('2'))] == selected and orphan not in parents, parents
        expect(checkbox(dialog, selected)).to_be_disabled()
        dialog.locator('.clone-cancel').click()

        # An alternating display chain reaches two disconnected native roots
        # on the source. The second root also owns a hidden native agent.
        chain = {number: scoped(nodes[0].nid, source.uid(number)) for number in ('6', '7', '8', '9')}
        chain.update({f'c{number}': scoped(nodes[2].nid, third.uid(number)) for number in ('4', '5')})
        for legacy in (False, True):
            source_proxy.legacy_tree = legacy
            start = len(source_proxy.tree_requests)
            dialog, tree = read_tree(chain['6'])
            requests = source_proxy.tree_requests[start:]
            assert len(requests) == (4 if legacy else 2), (requests, tree)
            assert requests[0]['uid'] == source.uid('6'), requests
            assert set(requests[1]['related_uids']) == {source.uid('7'), source.uid('8')}, requests
            members = {row['uid']: row for row in tree}
            assert set(members) == set(chain.values()), tree
            for child, parent in (('c4', '6'), ('7', 'c4'), ('c5', '7'), ('8', 'c5'), ('9', '8')):
                assert members[chain[child]]['parent_uid'] == chain[parent], tree
            assert set(members[chain['8']]['required_uids']) == {chain['8'], chain['9']}
            expect(checkbox(dialog, chain['c4'])).to_be_disabled()
            checkbox(dialog, chain['8']).uncheck()
            expect(checkbox(dialog, chain['9'])).not_to_be_checked()
            expect(checkbox(dialog, chain['7'])).to_be_checked()
            if not legacy:
                checkbox(dialog, chain['8']).scroll_into_view_if_needed()
                page.screenshot(path=str(args.screenshots/'tree-batched.png'), full_page=True)
            dialog.locator('.clone-cancel').click()
        source_proxy.legacy_tree = False
        print('PASS alternating display chain uses one native batch and legacy fallback preserves selection', flush=True)

        def attach_before_frozen(dialog):
            source_proxy.freeze_release.clear()
            try:
                with page.expect_response('**/api/session/transfer/start') as accepted:
                    dialog.locator('.clone-confirm').click()
                    assert source_proxy.freeze_requested.wait(12)
                    operation = source_proxy.freeze_operation
                    journal = hubroot/'transfers'/f'{operation}.json'
                    pending = json.loads(journal.read_text())
                    assert pending['execution_requested'] and pending['phase'] == 'planned'
                    assert 'move_seq' not in pending
                    other = context.new_page()
                    try:
                        other.goto(f'http://127.0.0.1:{hub.port}', wait_until='networkidle')
                        child = other.locator(f'#side .item[data-uid="{third_child}"]')
                        if not child.is_visible():
                            other.locator('#nest-flat').click()
                        child.scroll_into_view_if_needed()
                        child.click(button='right')
                        other.locator('#item-menu [data-act="attach"]').click()
                        with other.expect_response('**/api/session/nest') as attached:
                            other.locator(f'#side .item[data-uid="{selected}"]').click()
                        assert attached.value.ok, attached.value.text()
                        binding = attached.value.json()['nest_parent']['binding']
                        assert binding == {'kind': 'hub', 'through': 0}, binding
                    finally:
                        other.close()
                    source_proxy.freeze_release.set()
            finally:
                source_proxy.freeze_release.set()
            assert accepted.value.status == 202, accepted.value.text()
            completed = wait_transfer(page, f'http://127.0.0.1:{hub.port}', accepted.value.json()['request'])
            assert json.loads(journal.read_text())['move_seq'] == 1
            return completed

        def move(anchor, owner, selected_uid, destination, *, stale=False, lose_reply=False):
            dialog = choose(anchor)
            dialog.locator('#transfer-select-all').uncheck()
            expect(dialog.locator('.clone-confirm')).to_be_disabled()
            checkbox(dialog, selected_uid).check()
            if stale:
                held = []
                def delay_plan(route):
                    response = route.fetch()
                    held.append((route, response))
                page.route('**/api/session/clone/plan', delay_plan, times=1)
                select_target(dialog, destination.nid)
                for _ in range(200):
                    if held: break
                    page.wait_for_timeout(25)
                assert held, 'plan response was not captured'
                held_route, held_response = held[0]
                assert held_route.request.post_data_json['target_node'] == destination.nid
                assert held_response.ok, held_response.text()
                with page.expect_response(lambda response: response.url.endswith('/api/session/clone/plan')
                        and response.request.post_data_json['target_node'] == nodes[2].nid) as replanned:
                    select_target(dialog, nodes[2].nid)
                    held_route.fulfill(response=held_response)
                assert replanned.value.ok, replanned.value.text()
                expect(dialog.locator('.clone-confirm')).to_be_enabled()
                print('PASS late preview cannot replace a newer destination; current target is replanned', flush=True)
            select_target(dialog, destination.nid)
            try:
                expect(dialog.locator('.clone-confirm')).to_be_enabled(timeout=30000)
            except Exception:
                print('PLAN FAILURE', dialog.inner_text(), errors, flush=True)
                page.screenshot(path=str(args.screenshots/'plan-failure.png'), full_page=True)
                raise
            if stale:
                with source.paths['1'].open('ab') as stream:
                    stream.write((json.dumps(codex_message('assistant', '预览之后追加的原生历史'))+'\n').encode())
                with page.expect_response('**/api/session/transfer/start') as accepted:
                    dialog.locator('.clone-confirm').click()
                assert accepted.value.status == 202, accepted.value.text()
                refused = wait_transfer(page, f'http://127.0.0.1:{hub.port}', accepted.value.json()['request'],
                                        phases=('aborted',))
                assert refused['phase'] == 'aborted', refused
                assert source.paths['1'].exists()
                saved = json.loads(metadata.read_text())['sessions']
                assert 'node_id' not in saved[source.uid('2')]['nest_parent']
                expect(dialog.locator('.clone-confirm')).to_be_enabled(timeout=30000)
                expect(dialog.locator('.clone-confirm')).to_have_text('迁移所选会话',timeout=30000)
                print('PASS stale selected plan aborts before source cleanup and replans without changing nesting', flush=True)
            if lose_reply:
                results = []
                def lost(route):
                    response = route.fetch(timeout=60000)
                    assert response.ok, response.text()
                    results.append(response.json())
                    route.abort('failed')
                page.route('**/api/session/transfer/start', lost, times=1)
                dialog.locator('.clone-confirm').click()
                expect(dialog).not_to_be_visible(timeout=60000)
                assert len(results) == 1
                result = wait_transfer(page, f'http://127.0.0.1:{hub.port}', results[0]['request'])['result']
                print('PASS lost completion reply resolves through the same durable operation without another move', flush=True)
            else:
                completed = (attach_before_frozen(dialog) if stale else
                             submit_transfer(page, dialog, f'http://127.0.0.1:{hub.port}'))
                assert completed['phase'] == 'complete', completed
                result = completed['result']
            assert result['mode'] == 'move' and result['new_ids'] is False, result
            pending = page.evaluate("""async () => {
                const response = await fetch('/api/session/transfers');
                return {status: response.status, body: await response.json()};
            }""")
            assert pending['status'] == 200, pending
            assert isinstance(pending['body']['operations'], list), pending
            expect(dialog).not_to_be_visible(timeout=30000)
            return result

        result = move(scoped(nodes[0].nid, unsupported), nodes[0], selected, nodes[1], stale=True)
        assert set(result['link_map'].values()) == {'codex:'+ident(1)}
        assert not source.paths['1'].exists() and source.paths['2'].exists() and source.paths['5'].exists()
        saved = json.loads(metadata.read_text())['sessions']
        assert saved[source.uid('2')]['nest_parent']['node_id'] == nodes[1].nid
        assert saved[unsupported]['nest_parent']['node_id'] == nodes[1].nid
        assert json.loads(remote.read(source.paths['1']).splitlines()[0])['payload']['id'] == ident(1)
        print('PASS selected parent moves with fixed native ID; excluded native/unsupported children remain with remote parent', flush=True)

        def verify_third():
            response = page.request.get(f'http://127.0.0.1:{hub.port}/api/sessions?force=1')
            rows = response.json()['sessions']
            row = next(row for row in rows if row['uid'] == scoped(nodes[2].nid, third.uid('1')))
            assert row['nest_parent']['node_id'] == nodes[1].nid, row
            detail = page.request.get(f'http://127.0.0.1:{hub.port}/api/messages/'+row['uid']).json()
            assert detail['meta']['nest_parent']['node_id'] == nodes[1].nid, detail
        verify_third()
        print('PASS attach after the Hub saves a move but before freeze follows that move on completion', flush=True)
        hub.stop(); hub.start()
        remote.call('stop'); remote.call('start')
        page.goto(f'http://127.0.0.1:{hub.port}', wait_until='networkidle')
        verify_third()
        child = scoped(nodes[0].nid, source.uid('2'))
        result = move(child, nodes[0], child, nodes[1], lose_reply=True)
        assert set(result['link_map'].values()) == {'codex:'+ident(2), 'codex:'+ident(4)}
        assert source.paths['3'].exists() and not source.paths['2'].exists() and not source.paths['4'].exists()
        saved = json.loads(metadata.read_text())['sessions']
        assert saved[source.uid('3')]['nest_parent']['node_id'] == nodes[1].nid
        incoming = json.loads(remote.read(root/'destination/state/session-metadata.json'))['sessions']
        assert 'node_id' not in incoming[source.uid('2')]['nest_parent']
        print('PASS child/native dependency unit moves independently, reconnects to target parent; grandchild remains cross-node', flush=True)
        fork = scoped(nodes[0].nid, source.uid('5'))
        result = move(fork, nodes[0], fork, nodes[1])
        assert set(result['link_map'].values()) == {'codex:'+ident(5)} and not source.paths['5'].exists()
        print('PASS a self-contained native fork moves alone without dragging its parent or siblings', flush=True)
        # Native IDs stay stable when the parent returns, while its children stay
        # on the target; local and third-node references follow the same lineage.
        result = move(scoped(nodes[1].nid, source.uid('1')), nodes[1], scoped(nodes[1].nid, source.uid('1')), nodes[0])
        assert source.paths['1'].exists() and set(result['link_map'].values()) == {'codex:'+ident(1)}
        page.reload(wait_until='networkidle')
        rows = page.request.get(f'http://127.0.0.1:{hub.port}/api/sessions?force=1').json()['sessions']
        external = next(row for row in rows if row['uid'] == scoped(nodes[2].nid, third.uid('1')))
        assert external['nest_parent']['node_id'] == nodes[0].nid, external
        assert 'node_id' not in json.loads(metadata.read_text())['sessions'][unsupported]['nest_parent']
        print('PASS return move preserves cross-node tree and local parent restoration; Hub/node restart retains ownership', flush=True)
        for options in ({'mode': 'clone'}, {'mode': 'move', 'new_ids': True}):
            rejected = page.request.post(base+'/api/session/clone/plan', data={
                'uid': source.uid('1'), 'target_node': nodes[1].nid, **options})
            assert rejected.status == 409 and rejected.json()['code'] == 'move_format', rejected.text()
        # Existing identical target history may be reused. Its independently
        # chosen parent has the same address but a different binding marker.
        for number in ('10', '11'):
            remote.write(source.paths[number], source.paths[number].read_bytes())
        target_metadata = root/'destination/state/session-metadata.json'
        existing = json.loads(remote.read(target_metadata))
        parent = {'source': 'codex', 'sid': ident(10), 'binding': {'kind': 'local'}}
        existing['sessions'][source.uid('11')] = {'nest_parent': parent, 'nest_initialized': True}
        remote.write(target_metadata, json.dumps(existing).encode())
        dialog = choose(scoped(nodes[0].nid, source.uid('10')))
        for number in ('10', '11'):
            expect(checkbox(dialog, scoped(nodes[0].nid, source.uid(number)))).to_be_checked()
        select_target(dialog, nodes[1].nid)
        expect(dialog.locator('.clone-confirm')).to_be_enabled(timeout=30000)
        reused = submit_transfer(page, dialog, f'http://127.0.0.1:{hub.port}')
        assert reused['phase'] == 'complete', reused
        assert not any(source.paths[number].exists() for number in ('10', '11'))
        saved = json.loads(remote.read(target_metadata))['sessions']
        assert saved[source.uid('11')]['nest_parent'] == parent, saved
        print('PASS fixed-ID history reuse preserves the destination parent binding', flush=True)

        # A real exact-directory reply from the SSH peer must gray out the
        # missing native agent and its owning unit, leaving independent rows.
        for width, theme in ((1280, 'light'), (390, 'dark')):
            page.set_viewport_size({'width': width, 'height': 900})
            page.emulate_media(color_scheme=theme)
            dialog = choose(chain['6'])
            checked = lambda number: checkbox(dialog, chain[number])
            probe = '**/api/term/check-dirs'
            held = []
            def delay_directory_probe(route):
                held.append((route, route.fetch()))
            page.route(probe, delay_directory_probe, times=1)
            select_target(dialog, nodes[1].nid)
            expect(dialog.locator('.transfer-notice')).to_contain_text('正在核验目标工作目录')
            expect(dialog.locator('.clone-confirm')).to_be_disabled()
            page.screenshot(path=str(args.screenshots/f'tree-dirs-loading-{width}-{theme}.png'), full_page=True)
            assert held and held[0][1].ok
            assert set(held[0][0].request.post_data_json['paths']) == {
                str(source.root/'workspace')+'/', str(source_only_cwd)+'/'}
            assert held[0][1].json()['directories'] == [str(source.root/'workspace')+'/']
            select_target(dialog, nodes[2].nid)
            expect(dialog.locator('.clone-confirm')).to_be_enabled()
            expect(checked('9')).to_be_enabled()
            held[0][0].fulfill(response=held[0][1])
            # The first destination replies late; the second keeps its selection.
            expect(checked('8')).to_be_checked()
            checked('7').uncheck()
            select_target(dialog, nodes[1].nid)
            # The finished plan redraws the directory result rows.
            expect(dialog.locator('.clone-confirm')).to_be_enabled()
            expect(checked('9')).to_be_disabled()
            expect(checked('9')).not_to_be_checked()
            expect(checked('9').locator('xpath=ancestor::tr')).to_contain_text('目标机器缺少工作目录')
            expect(checked('8')).to_be_disabled()
            expect(checked('8')).not_to_be_checked()
            expect(checked('8').locator('xpath=ancestor::tr')).to_contain_text('原生依赖缺少目标工作目录')
            expect(checked('7')).to_be_enabled()
            expect(checked('7')).not_to_be_checked()
            expect(checked('6')).to_be_checked()
            expect(dialog.locator('.transfer-notice')).to_contain_text('源机器有 2 个会话暂不可迁移（2 个目标缺少工作目录），本次不会迁移。')
            expect(dialog.locator('#transfer-select-all')).to_have_js_property('indeterminate', True)
            checked('9').scroll_into_view_if_needed()
            page.screenshot(path=str(args.screenshots/f'tree-dirs-missing-{width}-{theme}.png'), full_page=True)
            select_target(dialog, nodes[2].nid)
            expect(checked('9')).to_be_enabled()
            expect(checked('9')).to_be_checked()
            expect(checked('7')).not_to_be_checked()
            select_target(dialog, nodes[1].nid)
            expect(checked('9')).to_be_disabled()
            expect(dialog.locator('.clone-confirm')).to_be_enabled()
            with page.expect_response(lambda response: response.url.endswith('/api/session/clone/plan')
                    and response.request.post_data_json['target_node'] == nodes[1].nid
                    and set(response.request.post_data_json['selected_uids']) == {chain['6'], chain['7']}) as planned:
                dialog.locator('#transfer-select-all').check()
            assert planned.value.ok, planned.value.text()
            assert {row['uid'] for row in planned.value.json()['sessions']} == {chain['6'], chain['7']}
            expect(checked('9')).not_to_be_checked()
            if width == 390:
                moved = submit_transfer(page, dialog, f'http://127.0.0.1:{hub.port}')
                assert moved['phase'] == 'complete', moved
                assert set(moved['result']['link_map'].values()) == {'codex:'+ident(6), 'codex:'+ident(7)}
                assert source.paths['8'].exists() and source.paths['9'].exists()
            else:
                dialog.locator('.clone-cancel').click()
        print('PASS target directories gray out only missing rows and linked units, stale probes are ignored, eligible selection moves', flush=True)

        expect(dialog).not_to_be_visible(timeout=30000)
        page.set_viewport_size({'width': 1280, 'height': 900})
        page.emulate_media(color_scheme='light')
        rotated_uid = scoped(nodes[0].nid, source.uid('12-continuation'))
        dialog, tree = read_tree(rotated_uid)
        assert {row['uid'] for row in tree} == {rotated_uid, scoped(nodes[0].nid, source.uid('12'))}, tree
        expect(checkbox(dialog, rotated_uid)).to_be_checked()
        with page.expect_response('**/api/session/clone/plan') as planned:
            select_target(dialog, nodes[1].nid)
        assert planned.value.ok, planned.value.text()
        assert planned.value.json()['file_count'] == 2, planned.value.text()
        expect(dialog.locator('.clone-confirm')).to_be_enabled(timeout=30000)
        for width, theme in ((1280, 'light'), (390, 'dark')):
            page.set_viewport_size({'width': width, 'height': 900})
            page.emulate_media(color_scheme=theme)
            page.screenshot(path=str(args.screenshots/f'tree-codex-recovery-{width}-{theme}.png'), full_page=True)
        moved = submit_transfer(page, dialog, f'http://127.0.0.1:{hub.port}')
        assert moved['phase'] == 'complete', moved
        assert not original.exists() and not continuation.exists() and recovery.is_file()
        expect(dialog).not_to_be_visible(timeout=30000)
        page.get_by_role('button', name='对话', exact=True).click()
        for text in ('会话 12 的独立历史', '续接后的独立提问'):
            expect(page.locator('#msgs')).to_contain_text(text)
        print('PASS Codex rotated history migrates without indexing or moving its scratch recovery copy', flush=True)
        cli_page = context.new_page()
        try:
            cli_move(cli_page, args.binary.resolve(), f'http://127.0.0.1:{hub.port}', base, source, nodes[0], nodes[1])
        finally:
            cli_page.close()
        assert not errors, errors
    print('PASS selected cross-host migration with fixed identities and durable cross-node nesting')


if __name__ == '__main__':
    main()
