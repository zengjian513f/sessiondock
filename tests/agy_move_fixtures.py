"""Isolated Agy native carriers for the selected-move and real CLI Chromium suites."""
from contextlib import ExitStack, closing, redirect_stdout
import base64
import json
from pathlib import Path
import shutil
import sqlite3
import subprocess
import sys
import tempfile
from types import SimpleNamespace

from agy_test_gateway import MODELS, gateway

SCHEMA = """CREATE TABLE conversation_summaries (
    conversation_id TEXT PRIMARY KEY, title TEXT, last_modified_time TEXT,
    workspace_uris TEXT, parent_conversation_id TEXT, status TEXT,
    step_count INTEGER, agent_name TEXT, raw_summary BLOB, project_id TEXT, last_access REAL)"""
# A timestamp that changes by one ULP with a lossy JSON parse of the journal.
LAST_ACCESS = 1797511234.0000021


def native_env(home, url):
    env = {'HOME': str(home), 'PATH': '/usr/bin:/bin', 'LANG': 'C.UTF-8', 'TERM': 'dumb',
           'AGY_CLI_DISABLE_AUTO_UPDATE': '1', 'AGY_LLM_GATEWAY_URL': url + '/v1',
           'AGY_LLM_GATEWAY_MODELS': ','.join(MODELS), 'AGY_LLM_GATEWAY_WIRE_PROTOCOL': 'openai',
           'HTTP_PROXY': url, 'HTTPS_PROXY': url, 'ALL_PROXY': url, 'NO_PROXY': 'localhost,127.0.0.1,::1'}
    for key in ('XDG_CONFIG_HOME', 'XDG_DATA_HOME', 'XDG_CACHE_HOME', 'XDG_STATE_HOME', 'TMPDIR'):
        (home / key).mkdir(exist_ok=True)
        env[key] = str(home / key)
    return env


def check_context(records, errors, previous):
    request = next(r['request'] for r in records if r['kind'] == 'main')
    assert not errors and request['model'] == MODELS[0], errors
    for message in previous:
        assert any(m['role'] == 'user' and message in str(m['content']) for m in request['messages']), message
        assert any(m['role'] == 'assistant' and 'echo: ' + message in str(m['content'])
                   for m in request['messages']), message


def native_turn(agy, native, cwd, text, sid=None, previous=()):
    """Real CLI, no account, no key. Check that the next wire request actually
    contains the previous user and assistant messages after crossing machines."""
    home = native.parent.parent
    assert native == home / '.gemini/antigravity-cli' and home != Path.home()
    cache = native / 'cache'
    cache.mkdir(exist_ok=True, parents=True)
    (cache / 'onboarding.json').write_text(json.dumps(dict(
        consumerOnboardingComplete=True, enterpriseOnboardingComplete=True, onboardingComplete=True)))
    with redirect_stdout(sys.stderr), gateway(home) as (url, records, errors):
        env = native_env(home, url)
        args = [str(agy), '--model', MODELS[0], '--input-format', 'stream-json', '--output-format', 'stream-json']
        if sid:
            args += ['--conversation', sid]
        run = subprocess.run(args, cwd=cwd, env=env, input=json.dumps({'event': 'user', 'message': {'content': text}}) + '\n',
                             timeout=35, capture_output=True, text=True)
        assert run.returncode == 0, (run.stdout[-500:], run.stderr[-500:])
        result = json.loads(run.stdout.splitlines()[-1])['result']
        assert result['status'] == 'SUCCESS' and result['response'].strip() == 'echo: ' + text, result
        assert not sid or result['conversation_id'] == sid, result
        check_context(records, errors, previous)
        return {'sid': result['conversation_id']}


def seed(native, cwd, sid, title, parent='', *, wal=False, fallback=None):
    from agy_history_browser import record, write_transcript
    db = native / 'conversations' / (sid + '.db')
    db.parent.mkdir(exist_ok=True, parents=True)
    with closing(sqlite3.connect(native / 'conversation_summaries.db')) as catalog, catalog:
        catalog.execute(SCHEMA.replace('CREATE TABLE', 'CREATE TABLE IF NOT EXISTS'))
        catalog.execute("INSERT INTO conversation_summaries VALUES (?,?,?,?,?,'IDLE',2,?,?,?,?)",
                        (sid, title, '2026-12-10T10:01:00Z', json.dumps([cwd.as_uri()]), parent,
                         'self' if parent else '', b'\x00\xfe' + sid.encode(), 'project-' + sid, LAST_ACCESS))
    with closing(sqlite3.connect(db.with_suffix('.seed') if wal else db)) as c:
        if wal:
            c.execute('PRAGMA journal_mode=WAL')
        c.executescript('CREATE TABLE steps(idx INTEGER PRIMARY KEY, step_payload BLOB);'
                        'CREATE TABLE trajectory_meta(cascade_id TEXT);')
        c.execute('INSERT INTO trajectory_meta VALUES (?)', (sid,))
        c.executemany("INSERT INTO steps VALUES (?,?)", [(0, b'turn'), (1, b'\x00\xffresponse')])
        c.commit()
        if wal:
            # Simulate a stopped writer whose committed steps are still in the WAL.
            shutil.copyfile(db.with_suffix('.seed'), db)
            shutil.copyfile(db.with_suffix('.seed-wal'), db.with_suffix('.db-wal'))
    artifact = native / 'brain' / sid / 'artifacts/summary.json'
    artifact.parent.mkdir(exist_ok=True, parents=True)
    artifact.write_text('用户产物 / ' + title)
    user = record(0, 'USER_INPUT', '提问 ' + title)
    user['media'] = [{'uri': artifact.as_uri(), 'mime_type': 'application/json'}]
    write_transcript(fallback or native, sid, [user, record(1, 'PLANNER_RESPONSE', '回答 ' + title)])
    return db


def exercise_move(binary, host, screenshots, agy=None):
    from playwright.sync_api import expect, sync_playwright
    from history_fixtures import Corpus, isolated_server
    from hub_fixtures import Hub, free_port
    from node_auth_fixtures import GOOD, TOKEN, node_env
    from session_background_fixtures import BlockedNode, directory_check_env
    from session_bundle_browser import Peer, open_move_dialog
    from session_cli_catalog_matrix_fixtures import _cmd, _until
    from session_transfer_browser import ident
    from spawned_by_fixtures import proc_pid
    from transfer_ui import select_target, submit_transfer, wait_transfer

    screenshots.mkdir(exist_ok=True, parents=True)
    binary = binary.resolve()
    with tempfile.TemporaryDirectory(prefix='sd-agy-cross-host-') as tmp, sync_playwright() as pw, ExitStack() as stack:
        root = Path(tmp)
        source = Corpus(root / 'source')
        for name in ('claude', 'codex', 'grok', 'workspace', 'state', 'proc', 'ids', 'trash', 'mirror', 'alternate'):
            (source.root / name).mkdir(parents=True, exist_ok=True)
        native = source.root / 'home/.gemini/antigravity-cli'
        catalog = native / 'conversation_summaries.db'
        cwd = source.root / 'workspace'
        alternate = source.root / 'alternate'
        title = 'AGY_FROM_SOURCE' if agy else '迁移测试 · 主会话'
        source_keep, target_keep = 'AGY_KEEP_SOURCE', 'AGY_KEEP_TARGET'
        if agy:
            sid = native_turn(agy, native, cwd, title)['sid']
            survivor = native_turn(agy, native, cwd, source_keep)['sid']
            ids = [sid]
        else:
            ids = [ident(i) for i in (41, 42, 43)]
            sid, survivor = ids[0], ident(44)
            seed(native, cwd, sid, title, wal=True)
            seed(native, cwd, ids[1], '子代理', sid)
            seed(native, cwd, ids[2], '嵌套子代理', ids[1], fallback=alternate)
            seed(native, cwd, survivor, source_keep)
            # A user rename lives only in Agy's per-conversation annotation;
            # the CLI rebuilds the catalog title from it on the next open.
            for i, name in ((sid, '用户改名 · 主会话'), (survivor, '用户改名 · 留在源端')):
                note = native / 'annotations' / (i + '.pbtxt')
                note.parent.mkdir(exist_ok=True)
                note.write_bytes(f'title:"{name}"'.encode())
            # Seed host-local sidecars & presence locks that Agy leaves behind:
            # retirement must clean them for moved sessions and leave survivors alone.
            (native / 'presence').mkdir(exist_ok=True)
            for i in (sid, ids[1], survivor):
                (native / 'conversations' / (i + '.db-shm')).write_bytes(b'shm-' + i.encode())
                (native / 'presence' / (i + '.lock')).write_text(f'pid=1\n')
            (native / 'conversations' / (ids[1] + '.db-wal')).write_bytes(b'')
        database = native / 'conversations' / (sid + '.db')
        source.paths['agy'] = database
        nodes = [SimpleNamespace(name=name, nid=key * 32, port=free_port(), token=TOKEN)
                 for name, key in [('Source', 'a'), ('Target', 'b')]]
        origin, dest = nodes
        (source.root / 'ids/node-id').write_text(origin.nid + '\n')
        roots = {kind: str(source.root / kind) for kind in ('claude', 'codex', 'grok')}
        roots['agy'] = str(root / 'destination/mirror')
        peer = Peer(host, root, source, roots, dest, binary, agy_home=native, real_agy=bool(agy), directory_checks=True)
        stack.callback(peer.close)

        def sql(query='', params=(), script='', path=catalog):
            return peer.call('receipt_fixture_sql', path=str(path), script=script, query=query, params=params).get('rows')

        if agy:
            existing = peer.call('agy_turn', text=target_keep)['sid']
        else:
            existing = ident(45)
            sql(script=SCHEMA + f"""; INSERT INTO conversation_summaries VALUES
                ('{existing}','{target_keep}','2026-11-15T11:22:00Z','[]','','IDLE',0,'',X'00FF','local',NULL);""")
        peer.call('start')
        env = node_env(source.root, origin.port, '127.0.0.0/8')
        if agy:
            from sdkhost_fixtures import stop_private_sdkhosts
            server, records, errors = stack.enter_context(gateway(source.root))
            stack.callback(stop_private_sdkhosts, source.root)
            env.update(directory_check_env(source.root, binary), SESSIONDOCK_NATIVE_SDKS='auto')
            launcher = Path(env['SESSIONDOCK_LAUNCHER_CONFIG'])
            config = json.loads(launcher.read_text())
            config.update(schema=2, adapters=[], profiles=[dict(id='agy-move-real', source='agy',
                          executable=str(agy.resolve(strict=True)), args=['--model', MODELS[0]],
                          env=native_env(source.root / 'home', server))])
            launcher.write_text(json.dumps(config))
        else:
            proxy = BlockedNode(origin.port)
            stack.callback(proxy.close)
            proxy.blocked = False
            origin.port = proxy.port
        env.update(SESSIONDOCK_AGY_HOME=str(native), SESSIONDOCK_AGY_ROOT=str(source.root / 'mirror'),
                   SESSIONDOCK_AGY_TRANSCRIPT_HOME=str(alternate), SESSIONDOCK_PROC_ROOT=str(source.root / 'proc'))
        base, _ = stack.enter_context(isolated_server(source, binary, state_dir=source.root / 'state',
                                                      trash_dir=source.root / 'trash', extra_env=env))
        hubroot = root / 'hub'
        hubroot.mkdir()
        hub = Hub(binary.with_name('sessiondock-hub'), hubroot, nodes)
        hub.start()
        stack.callback(hub.stop)
        url = f'http://127.0.0.1:{hub.port}'
        browser = pw.chromium.launch(headless=True)
        stack.callback(browser.close)
        page = browser.new_page(viewport={'width': 1280, 'height': 900}, service_workers='block')
        page.set_default_timeout(20000)
        page_errors = []
        page.on('pageerror', lambda e: page_errors.append(str(e)))
        page.goto(url, wait_until='domcontentloaded')
        page.wait_for_function('T.listLoaded')

        def cmd(*args, **kwargs):
            return _cmd(binary, url, base, root, *args, **kwargs)

        def resolve(node, identity):
            return cmd('resolve', '--node', node.nid, '--source', 'agy', '--sid', identity)['session']['uid']

        original = resolve(origin, sid)
        assert cmd('star', original)['starred']
        assert cmd('group', original, 'Agy migration')['group'] == 'Agy migration'
        answer = ('echo: ' if agy else '回答 ') + title
        page.locator(f'#side .item[data-uid="{original}"]').click()
        messages = page.locator('#msgs:visible, .sdk-msgs:visible').first
        expect(messages).to_contain_text(answer)
        print('PASS private source history in Hub', flush=True)

        def tree(blocked=None):
            if page.locator('#detail .mobile-back').is_visible():
                page.locator('#detail .mobile-back').click()
            with page.expect_response('**/api/session/transfer/tree') as response:
                dialog = open_move_dialog(page, original)
            assert response.value.ok, response.value.text()
            members = {r['sid']: r for r in response.value.json()['sessions']}
            assert set(members) == set(ids), members
            boxes = [dialog.locator(f'.transfer-tree input[data-uid="{members[i]["uid"]}"]') for i in ids]
            if blocked:
                for box in boxes:
                    expect(box).to_be_disabled()
                    expect(box).not_to_be_checked()
                expect(dialog.locator('.transfer-tree')).to_contain_text(blocked)
                expect(dialog.locator('.clone-confirm')).to_be_disabled()
                return dialog
            for box in boxes:
                expect(box).to_be_checked()
            if not agy:
                assert members[ids[-1]]['parent_uid'] == members[ids[1]]['uid'], members
                boxes[-1].uncheck()
                for box in boxes:
                    expect(box).not_to_be_checked()
                boxes[0].check()
                for box in boxes:
                    expect(box).to_be_checked()
            select_target(dialog, dest.nid)
            try:
                expect(dialog.locator('.clone-confirm')).to_be_enabled(timeout=30000)
            except Exception:
                print(dialog.inner_text(), flush=True)
                raise
            return dialog

        def local_rows():
            with closing(sqlite3.connect(catalog)) as c:
                return dict(c.execute('SELECT conversation_id, parent_conversation_id FROM conversation_summaries'))

        def remote_rows():
            return dict(sql('SELECT conversation_id,parent_conversation_id FROM conversation_summaries'))

        def start(dialog):
            with page.expect_response('**/api/session/transfer/start') as accepted:
                dialog.locator('.clone-confirm').click()
            assert accepted.value.status == 202, accepted.value.text()
            return accepted.value.json()['request']

        if not agy:
            def unavailable(name, reason, notice_parts=()):
                dialog = tree(reason)
                for part in notice_parts:
                    expect(dialog.locator('.transfer-notice')).to_contain_text(part)
                page.screenshot(path=str(screenshots / f'agy-{name}.png'), full_page=True)
                dialog.locator('.clone-cancel').click()
                expect(dialog).not_to_be_visible()

            # Catalog + cached projection alone must not enable a partial move.
            full = alternate / 'brain' / ids[-1] / '.system_generated/logs/transcript_full.jsonl'
            backup = full.rename(root / 'hidden-full.jsonl')
            unavailable('missing', '缺少 Agy 完整原生正文',
                        ('源机器有 3 个会话暂不可迁移', '2 个受原生依赖影响', '1 个其他原因'))
            backup.rename(full)
            agent_db = database.with_name(ids[1] + '.db')
            proc_pid(source.root / 'proc', 100, 'agy', ['agy', '--conversation', ids[1]], 1,
                     cwd=str(cwd), fds={3: agent_db})
            unavailable('running', '会话正在运行',
                        ('源机器有 3 个会话暂不可迁移', '2 个正在运行', '1 个受原生依赖影响'))
            (source.root / 'proc/100').rename(root / 'stopped')
            print('PASS missing native transcript and active child disable the entire unit and show skipped notice', flush=True)

        for width, theme in ((390, 'dark'), (1280, 'light')):
            page.set_viewport_size({'width': width, 'height': 900})
            page.emulate_media(color_scheme=theme)
            dialog = tree()
            expect(dialog.locator('.transfer-notice')).to_be_hidden()
            page.screenshot(path=str(screenshots / f'agy-ready-{width}-{theme}.png'), full_page=True)
            if width == 390:
                dialog.locator('.clone-cancel').click()
                expect(dialog).not_to_be_visible()
        expected = local_rows()
        if not agy:
            sql(script=f"""INSERT INTO conversation_summaries VALUES
                ('{sid}','unrelated','2026-11-15T11:22:00Z','[]','','IDLE',0,'',X'00FF','local',NULL);""")
            rejected = wait_transfer(page, url, start(dialog), phases=('complete', 'aborted'))
            assert rejected['phase'] == 'aborted' and '目标已有' in rejected['error'], rejected
            assert sql('SELECT title FROM conversation_summaries WHERE conversation_id=?', [sid]) == [['unrelated']]
            assert database.is_file() and local_rows() == expected
            # Reuse an identical native row and artifact on the next attempt.
            # Neither may be removed if handoff subsequently fails.
            sql("""UPDATE conversation_summaries SET title=?, last_modified_time=?, workspace_uris=?,
                step_count=2, raw_summary=CAST(X'00FE' || conversation_id AS BLOB), project_id=?, last_access=?
                WHERE conversation_id=?""", [title, '2026-12-10T10:01:00Z', json.dumps([cwd.as_uri()]),
                                               'project-' + sid, LAST_ACCESS, sid])
            artifact = native / 'brain' / sid / 'artifacts/summary.json'
            peer.call('seed_cwd', path=str(native), entries=[{
                'kind': 'file', 'relative': str(artifact.relative_to(native)), 'mode': 0o600,
                'bytes': base64.b64encode(artifact.read_bytes()).decode()}])
            page.reload(wait_until='networkidle')
            print('PASS refuses a target conflict without overwriting that conversation', flush=True)

            # Force a relationship change after publication but before handoff.
            # The target must remove this operation's files and rows on rollback.
            dialog = tree()
            proxy.switch_release.clear()
            try:
                request = start(dialog)
                assert proxy.switch_requested.wait(20), request
                assert set(remote_rows()) == {existing, *ids}
                frozen = []
                for node in nodes:
                    node_url = f'http://127.0.0.1:{node.port}'
                    uids = page.request.get(node_url + '/api/session/frozen', headers=GOOD).json()['uids']
                    assert len(uids) == len(ids), uids
                    frozen.append(set(uids))
                    denied = page.request.post(node_url + '/api/session/star', headers=GOOD,
                                               data={'uid': uids[0], 'starred': False})
                    assert denied.status == 409 and denied.json()['code'] == 'move_session_locked', denied.text()
                assert frozen[0].isdisjoint(frozen[1])
                with closing(sqlite3.connect(catalog)) as c, c:
                    c.execute("UPDATE conversation_summaries SET parent_conversation_id=? WHERE conversation_id=?",
                              (sid, survivor))
            finally:
                proxy.switch_release.set()
            rejected = wait_transfer(page, url, request, phases=('complete', 'aborted'))
            assert rejected['phase'] == 'aborted' and rejected['error'], rejected
            assert database.is_file() and set(remote_rows()) == {existing, sid}
            assert peer.read(artifact) == artifact.read_bytes()
            with closing(sqlite3.connect(catalog)) as c, c:
                c.execute("UPDATE conversation_summaries SET parent_conversation_id='' WHERE conversation_id=?", (survivor,))
            page.wait_for_timeout(1300)
            page.reload(wait_until='networkidle')
            dialog = tree()
            print('PASS both nodes frozen, rollback after new child preserves the reused row and artifact', flush=True)

        if agy:
            moved = submit_transfer(page, dialog, url)
        else:
            # Fail after the native files have moved into the source trash.
            # Retry must read the Agy manifest and finish the very same job.
            with closing(sqlite3.connect(catalog)) as c, c:
                c.executescript("""CREATE TRIGGER busy BEFORE DELETE ON conversation_summaries
                    BEGIN SELECT RAISE(ABORT,'private test holds catalog'); END;""")
            request = start(dialog)
            pending = wait_transfer(page, url, request)
            assert pending['phase'] == 'cleanup_pending' and not database.exists(), pending
            assert local_rows() == expected and set(remote_rows()) == {existing, *ids}
            with closing(sqlite3.connect(catalog)) as c, c:
                c.execute('DROP TRIGGER busy')
            moved = wait_transfer(page, url, request, phases=('complete', 'aborted'))
            print('PASS cleanup retry resumes the original retirement after catalog failure', flush=True)
        assert moved['phase'] == 'complete', moved
        expect(dialog).not_to_be_visible(timeout=30000)
        result = moved['result']
        assert not result['new_ids'] and result['session_count'] == len(ids), result
        assert set(local_rows()) == {survivor} and not database.exists(), local_rows()
        assert remote_rows() == {existing: '', **{i: expected[i] for i in ids}}, remote_rows()
        target_uid = result['target_uid']
        assert target_uid == resolve(dest, sid)
        assert cmd('group', target_uid)['group'] == 'Agy migration'
        trash = cmd('trash', 'list', '--node', origin.nid)['items']
        assert len(trash) == 1 and trash[0]['id'].endswith('-agy'), trash
        assert trash[0]['recorded'] and not trash[0]['restorable'] and trash[0]['origin'].endswith('.db'), trash
        restore = cmd('trash', 'restore', trash[0]['id'], error=True)
        assert 'move_session_locked' in restore, restore
        assert target_uid.split('~')[1] != original.split('~')[1], 'different private mirror roots'
        assert answer in json.dumps(cmd('history', target_uid), ensure_ascii=False)
        old_uid = 'agy:' + original.split('~')[1]
        page.goto(f'{url}/?sid={old_uid}&node={origin.nid}', wait_until='domcontentloaded')
        page.wait_for_function('uid => S.sel === uid', arg=target_uid)
        expect(page.locator(f'#side .item[data-uid="{target_uid}"]')).to_be_visible()
        expect(messages).to_contain_text(answer)
        expect(page.locator('#a-star')).to_have_attribute('aria-pressed', 'true')
        page.screenshot(path=str(screenshots / 'agy-destination.png'), full_page=True)
        print('PASS handoff, old link, stable native IDs, target history and independent catalog rows', flush=True)
        next_turn = 'AGY_CONTINUE_ON_TARGET'
        if agy:
            peer.call('agy_turn', text=next_turn, sid=sid, previous=[title])
            peer.call('agy_turn', text='AGY_OTHER_STILL_HERE', sid=existing, previous=[target_keep])
        else:
            assert sql('SELECT idx FROM steps ORDER BY idx', path=database) == [[0], [1]]
            assert sql('SELECT project_id,hex(raw_summary),last_access FROM conversation_summaries WHERE conversation_id=?',
                       [sid]) == [['project-' + sid, '00FE' + sid.encode().hex().upper(), LAST_ACCESS]]
            assert peer.read(native / 'brain' / sid / 'artifacts/summary.json').decode() == '用户产物 / ' + title
            full = Path('brain', ids[-1], '.system_generated/logs/transcript_full.jsonl')
            assert '回答 嵌套子代理' in peer.read(native / full).decode()
            assert (alternate / full).is_file()
            assert not (native / 'brain' / sid / 'artifacts/summary.json').exists()
            assert not (native / 'brain' / sid).exists()
            assert not (native / 'brain' / ids[1]).exists()
            assert not (native / 'conversations' / (sid + '.db-shm')).exists()
            assert not (native / 'conversations' / (ids[1] + '.db-shm')).exists()
            assert not (native / 'conversations' / (ids[1] + '.db-wal')).exists()
            assert not (native / 'presence' / (sid + '.lock')).exists()
            assert not (native / 'presence' / (ids[1] + '.lock')).exists()
            assert (native / 'conversations' / (survivor + '.db-shm')).is_file()
            assert (native / 'presence' / (survivor + '.lock')).is_file()
            renamed = Path('annotations', sid + '.pbtxt')
            assert peer.read(native / renamed).decode() == 'title:"用户改名 · 主会话"'
            assert not (native / renamed).exists()
            assert (native / 'annotations' / (survivor + '.pbtxt')).is_file()
            print('PASS nested agents, fallback transcript, rename annotation, sidecar cleanup, arbitrary artifacts, binary fields and SQLite WAL', flush=True)
            # Simulate an older pre-fix leftover (0-byte .db-wal + stale .db-shm)
            # on the original node before returning a session that carries a non-empty WAL.
            (native / 'conversations' / (sid + '.db-wal')).write_bytes(b'')
            (native / 'conversations' / (sid + '.db-shm')).write_bytes(b'stale-shm')
        peer.call('stop')
        peer.call('start')
        hub.stop()
        hub.start()
        _until(lambda: cmd('list', '--node', dest.nid, '--source', 'agy', '--force')['sessions'],
               lambda rows: any(row['uid'] == target_uid for row in rows), 'destination after restart')
        plan = cmd('move', target_uid, '--to', origin.name, '--plan')
        assert {r['sid'] for r in plan['sessions']} == set(ids), plan
        operation = ['--to', origin.name, '--operation-id', plan['operation_id']]
        cmd('move', target_uid, '--apply', *operation)
        done = _until(lambda: cmd('move', target_uid, '--status', *operation),
                      lambda r: r['phase'] in ('complete', 'aborted', 'cleanup_pending'), 'return move', seconds=75)
        assert done['phase'] == 'complete' and done['result']['target_uid'] == original, done
        assert local_rows() == expected and set(remote_rows()) == {existing}
        assert cmd('group', original)['group'] == 'Agy migration'
        if not agy:
            assert (native / 'annotations' / (sid + '.pbtxt')).read_text() == 'title:"用户改名 · 主会话"'
            assert (native / 'conversations' / (sid + '.db-wal')).stat().st_size > 0
            shm = native / 'conversations' / (sid + '.db-shm')
            assert not shm.exists() or shm.read_bytes() != b'stale-shm'
            print('PASS user rename annotation and non-empty WAL return cleanly over orphaned sidecars', flush=True)
        if agy:
            native_turn(agy, native, cwd, 'AGY_CONTINUE_BACK', sid, [title, next_turn])
            native_turn(agy, native, cwd, 'AGY_SOURCE_UNRELATED', survivor, [source_keep])
        page.goto(url, wait_until='domcontentloaded')
        page.locator(f'#side .item[data-uid="{original}"]').click()
        expect(messages).to_contain_text(answer)
        if agy:
            expect(messages).to_contain_text('echo: ' + next_turn)
            expect(messages).to_contain_text('echo: AGY_CONTINUE_BACK')
        page.screenshot(path=str(screenshots / 'agy-return.png'), full_page=True)
        print('PASS destination and Hub restart, CLI return move and retained context', flush=True)
        if agy:
            from sdk_ui_fixtures import start_sdk
            if not page.locator('.sdk-pane').is_visible():
                page.locator('#a-sdk').click()
            start_sdk(page)
            page.wait_for_function('SdkView.connected && !SdkView.running')
            page.locator('#sdk-input').fill('AGY_FROM_HUB_AFTER_RETURN')
            page.locator('#sdk-send').click()
            expect(page.locator('.sdk-msgs')).to_contain_text('echo: AGY_FROM_HUB_AFTER_RETURN', timeout=30000)
            check_context(records, errors, [title, next_turn, 'AGY_CONTINUE_BACK'])
            assert resolve(origin, sid) == original
            page.screenshot(path=str(screenshots / 'agy-resumed-sdk.png'), full_page=True)
            print('PASS live Hub SDK turn after return retains the complete cross-machine conversation', flush=True)
        assert not page_errors, page_errors
