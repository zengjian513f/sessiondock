#!/usr/bin/env python3
"""Cross-node manual nesting through Chromium, a real hub and two real isolated nodes."""

import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import tempfile
from types import SimpleNamespace

from playwright.sync_api import expect, sync_playwright
from history_fixtures import BINARY, Corpus, codex_row, encoded, isolated_server
from hub_fixtures import Hub, free_port, scoped
from nest_tree_browser import open_item_menu
from node_auth_fixtures import node_env, TOKEN


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=BINARY)
    parser.add_argument('--screenshots', type=Path)
    args = parser.parse_args()
    if args.screenshots:
        args.screenshots.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='sessiondock-hub-nest-') as temporary, sync_playwright() as pw:
        root = Path(temporary)
        child_sid = 'c1000000-0000-4000-8000-000000000002'
        corpora, nodes = [], []
        for name in ('a', 'b'):
            corpus = Corpus(root / name)
            for sid in ('same', 'child'):
                native_sid = child_sid if name == 'b' and sid == 'child' else sid
                corpus.put(sid, 'codex', [
                    dict(codex_row('session_meta', {'id': native_sid, 'cwd': '/synthetic/nest',
                                                   'timestamp': '2026-09-11T10:00:00Z'}), ordinal=0),
                    codex_row('response_item', {'type': 'message', 'role': 'user', 'content': f'{name} {sid}'})], [])
                if native_sid == child_sid:
                    path = corpus.paths[sid]
                    corpus.paths[sid] = path.rename(path.with_name(f'rollout-2026-09-11T10-00-00-{child_sid}.jsonl'))
            (corpus.root / 'state').mkdir()
            if name == 'b':
                (corpus.root / 'state/session-metadata.json').write_text(json.dumps({
                    'schema_version': 1, 'revision': 1, 'sessions': {
                        corpus.uid('child'): {'spawned_by': {'source': 'codex', 'sid': 'same'}}}}))
            corpora.append(corpus)
            nodes.append(SimpleNamespace(name=name, nid=name * 32, port=free_port(), token=TOKEN))
            ids = corpus.root / 'ids'
            ids.mkdir()
            (ids / 'node-id').write_text(name * 32 + '\n')
        hub = None
        launch = {'headless': True}
        if os.environ.get('PLAYWRIGHT_CHROMIUM_EXECUTABLE'):
            launch['executable_path'] = os.environ['PLAYWRIGHT_CHROMIUM_EXECUTABLE']
        browser = pw.chromium.launch(**launch)
        try:
            parent = scoped(nodes[0].nid, corpora[0].uid('same'))
            child = scoped(nodes[1].nid, corpora[1].uid('child'))
            twin = scoped(nodes[1].nid, corpora[1].uid('same'))
            expected = {'source': 'codex', 'sid': 'same', 'node_id': nodes[0].nid,
                        'binding': {'kind': 'hub', 'through': 4}}
            for restart in (False, True):
                with ExitStack() as stack:
                    locals_ = []
                    for corpus, node in zip(corpora, nodes):
                        locals_.append(stack.enter_context(isolated_server(corpus, args.binary, state_dir=corpus.root / 'state',
                            extra_env=node_env(corpus.root, node.port, '127.0.0.0/8'))))
                    if hub is None:
                        hubroot = root / 'hub'
                        hubroot.mkdir()
                        hub = Hub(args.binary.resolve().with_name('sessiondock-hub'), hubroot, nodes)
                        # The old A instance was moved to B. A now has its own
                        # session with the same SID and a distinct transcript.
                        transfers = hubroot/'transfers'
                        transfers.mkdir(mode=0o700)
                        for operation, target, sequence in (('a0'*16, nodes[1].nid, None),
                                                              ('c0'*16, 'c'*32, 4)):
                            path = transfers/f'{operation}.json'
                            receipt = {
                                'created_ms': 5, 'phase': 'complete',
                                'request': {'uid': scoped(nodes[0].nid, f'codex:old-{operation}'),
                                            'target_node': target, 'operation_id': operation},
                                'result': {'mode': 'move', 'link_map': {'codex:same': 'codex:same'}},
                            }
                            if sequence is not None:
                                receipt['move_seq'] = sequence
                            path.write_text(json.dumps(receipt))
                            path.chmod(0o600)
                    hub.start()
                    stack.callback(hub.stop)
                    context = browser.new_context(service_workers='block', viewport={'width': 1280, 'height': 900})
                    stack.callback(context.close)
                    page = context.new_page()
                    page.goto(f'http://127.0.0.1:{hub.port}', wait_until='networkidle')
                    if not page.evaluate('S.nest'):
                        page.locator("#nest-toggle").click()
                    page.wait_for_function('S.sessions.length === 4')
                    def depth(uid, value):
                        page.wait_for_function('([uid, depth]) => document.querySelector(`#side .item[data-uid="${uid}"]`)?.dataset.depth === String(depth)', arg=[uid, value])
                    def action(uid, act):
                        open_item_menu(page, uid)
                        page.locator(f'#item-menu [data-act="{act}"]').click()
                    if not restart:
                        action(child, 'attach')
                        page.locator(f'#side .item[data-uid="{parent}"]').click()
                    depth(child, 1)
                    depth(twin, 0)
                    page.wait_for_function('([uid, node]) => S.sessions.find(s => s.uid === uid).nest_parent?.node_id === node', arg=[child, nodes[0].nid])
                    assert page.evaluate('uid => S.sessions.find(s => s.uid === uid).nest_parent', child) == expected
                    saved = json.loads((corpora[1].root / 'state/session-metadata.json').read_text())
                    assert saved['sessions'][corpora[1].uid('child')]['nest_parent'] == expected
                    field = page.locator('#q')
                    field.fill('child')
                    field.press('Enter')
                    expect(page.locator('#stat')).to_contain_text('全文命中')
                    assert page.evaluate('uid => S.results.find(r => r.uid === uid).nest_parent', child) == expected
                    ordinary = page.request.get(f'http://127.0.0.1:{hub.port}/api/search?q=child').json()
                    assert next(row for row in ordinary['results'] if row['uid'] == child)['nest_parent'] == expected
                    field.fill('')
                    page.locator('#side .item[data-uid="'+parent+'"]').wait_for()
                    # The remote parent and a local row share a SID. Open the
                    # parent on the recorded node from both header widths.
                    if restart:
                        page.set_viewport_size({'width': 390, 'height': 760})
                        page.emulate_media(color_scheme='dark')
                    page.locator(f'#side .item[data-uid="{child}"] .t').click()
                    page.wait_for_function('uid => S.sel === uid', arg=child)
                    page.locator('#a-more').click()
                    parent_action = page.locator('#a-nest-parent')
                    expect(parent_action).to_have_text('上级会话 · a same')
                    if args.screenshots:
                        page.screenshot(path=str(args.screenshots/f'parent-menu-{restart}.png'))
                    parent_action.click()
                    page.wait_for_function('uid => S.sel === uid', arg=parent)
                    page.wait_for_function('node => new URL(location.href).searchParams.get("node") === node', arg=nodes[0].nid)
                    if restart:
                        page.set_viewport_size({'width': 1280, 'height': 900})
                    if args.screenshots:
                        page.screenshot(path=str(args.screenshots/f'explicit-after-legacy-{restart}.png'))
                    status, _, raw = hub.request('POST', '/api/session/nest', {'uid': parent, 'parent_uid': child})
                    assert status == 400 and '子会话' in json.loads(raw)['error'], (status, raw)
                    # Unauthenticated local callers cannot forge a resolved remote parent.
                    response = context.request.post(locals_[1][0] + '/api/session/nest', data={'uid': corpora[1].uid('child'), 'remote_parent': expected})
                    assert response.status == 403, response.text()
                    if restart:
                        action(child, 'detach')
                        depth(child, 0)
                        action(child, 'attach')
                        page.locator(f'#side .item[data-uid="{parent}"]').click()
                        page.wait_for_function('uid => !!S.sessions.find(s => s.uid === uid).nest_parent', arg=child)
                        depth(child, 1)
                        action(child, 'attach')
                        page.locator(f'#side .item[data-uid="{twin}"]').click()
                        depth(child, 1)
                        page.wait_for_function('uid => S.sessions.find(s => s.uid === uid).nest_parent?.sid === "same" && !S.sessions.find(s => s.uid === uid).nest_parent?.node_id', arg=child)
                        assert 'node_id' not in page.evaluate('uid => S.sessions.find(s => s.uid === uid).nest_parent', child)
                    # The hub forwards the compact mode to real nodes; cross-node children vanish too.
                    with page.expect_response(lambda response: '/api/sessions?children=hidden' in response.url) as compact:
                        page.locator('#nest-hidden').click()
                    assert compact.value.ok
                    page.wait_for_function('S.sessions.length === 3')
                    status, _, raw = hub.request('GET', '/api/sessions?children=hidden')
                    assert status == 200, (status, raw)
                    compact_rows = json.loads(raw)['sessions']
                    assert len(compact_rows) == 3 and all(row['uid'] != child for row in compact_rows)
                    assert page.locator(f'#side .item[data-uid="{child}"]').count() == 0
                    # Remote child counts preserve its parent's arrow; expansion only opens that branch.
                    compact_parent = next(row for row in compact_rows if row['uid'] == (twin if restart else parent))
                    assert compact_parent['child_count'] == 1
                    page.locator(f'#side .item[data-uid="{compact_parent["uid"]}"] .nest-caret').click()
                    page.wait_for_function('S.sessions.length === 4')
                    depth(child, 1)
                    other = twin if not restart else parent
                    depth(other, 0)
                    page.locator('#nest-toggle').click()
                    page.wait_for_function('S.sessions.length === 4')
                    depth(child, 1)
                    print('PASS cross-node nest: ' + ('node/hub restart, detach, restore, local reattach' if restart else 'click attach, same-SID isolation, cycle, trusted descriptor'), flush=True)
                    if restart:
                        action(child, 'attach')
                        page.locator(f'#side .item[data-uid="{parent}"]').click()
                        page.wait_for_function('([uid, node]) => S.sessions.find(s => s.uid === uid).nest_parent?.node_id === node',
                                               arg=[child, nodes[0].nid])
                        data = corpora[1]
                        path = data.paths['child'].with_name(
                            f'rollout-2026-09-11T11-00-00-{child_sid}_c2000000-0000-4000-8000-000000000002.jsonl')
                        path.write_bytes(encoded(dict(codex_row('session_meta', {'id': child_sid,
                            'cwd': '/synthetic/nest', 'timestamp': '2026-09-11T11:00:00Z'}), ordinal=0)))
                        data.paths['rotated'] = path
                        rotated = scoped(nodes[1].nid, data.uid('rotated'))
                        page.reload(wait_until='networkidle')
                        depth(rotated, 1)
                        expect(page.locator(f'#side .item[data-uid="{child}"]')).to_have_count(0)
                        if args.screenshots:
                            page.screenshot(path=str(args.screenshots / 'rotated-cross-node.png'))
                        status, _, raw = hub.request('GET', '/api/sessions?children=hidden')
                        assert status == 200, (status, raw)
                        rows = {row['uid']: row for row in json.loads(raw)['sessions']}
                        assert rows[parent]['child_count'] == 1 and rotated not in rows, rows
                        status, _, raw = hub.request('POST', '/api/session/nest', {'uid': rotated, 'parent_uid': child})
                        assert status == 400 and '子会话' in json.loads(raw)['error'], (status, raw)
                        status, _, raw = hub.request('POST', '/api/session/nest', {'uid': child})
                        assert status == 200, (status, raw)
                        page.reload(wait_until='networkidle')
                        depth(rotated, 0)
                        print('PASS cross-node nest: rotated child, compact count, cycle and detach through old UID', flush=True)
        finally:
            browser.close()
            if hub:
                hub.stop()


if __name__ == '__main__':
    main()
