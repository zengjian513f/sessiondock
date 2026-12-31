"""CLI-to-provider SDK checks. Each provider runs in a private home with its native-protocol fixture."""
# run_validation: skip
from contextlib import ExitStack
import json
import time
from unittest.mock import patch

from playwright.sync_api import expect

from sdk_start_stop_fixtures import StartDaemon, provider
from session_cli_browser import cli
from session_cli_options_fixtures import record_case
from session_cli_sdk_options_fixtures import check_options

SOURCES = ('codex', 'claude', 'grok', 'agy', 'opencode', 'kiro', 'codebuddy', 'droid')
APPROVAL = {
    'codex': ('approve matrix action', {'decision': 'decline'}),
    'claude': ('approval', {'behavior': 'deny'}),
    'codebuddy': ('approval', {'behavior': 'deny'}),
    'grok': ('approval', 'reject'),
    'kiro': ('permission-test', 'reject_once'),
    'opencode': ('approval', 'reject'),
    'droid': ('approval', 'cancel'),
}
HOLD = {'codex': 'hold matrix', 'claude': 'hold', 'codebuddy': 'hold',
        'droid': 'hold', 'agy': 'hold:foreground', 'grok': 'steer-active',
        'kiro': 'steer-hold', 'opencode': 'slow matrix'}
REPLY = {'codex': 'Codex matrix reply', 'claude': 'Claude synthetic final',
         'codebuddy': 'CodeBuddy synthetic final', 'droid': 'Droid final',
         'agy': 'Synthetic Agy reply:', 'kiro': 'Kiro ACP V3 final answer for:',
         'opencode': 'native reply completed:', 'grok': 'Grok final answer'}


class MatrixDaemon(StartDaemon):
    """Give the general-purpose fake a completed turn with native history on a newly created thread."""
    async def _script(self, turn_id, text, content=None):
        if not text.startswith('matrix '):
            return await super()._script(turn_id, text, content)
        await super()._script(turn_id, text, content)
        answer = 'Codex matrix reply ' + text
        await self._agent(turn_id, turn_id+'-reply', answer, 'final_answer')
        self._persist(text, answer)
        self.turn = None
        await self.notify('thread/status/changed', {'status': {'type': 'idle'}})
        await self.notify('turn/completed', {'turn': {'id': turn_id, 'status': 'completed', 'items': []}})


def until(read, predicate, label, timeout=15):
    end = time.monotonic() + timeout
    while True:
        result = read()
        if predicate(result):
            return result
        if time.monotonic() >= end:
            raise AssertionError((label, str(result)[-1700:]))
        time.sleep(.1)


def matrix_client(source, binary, base, root):
    """Invoke the real CLI against the private node, recording cases after their exit is checked."""
    def cmd(*args, **kwargs):
        result = cli(binary, base, root, base, *args, **kwargs)
        record_case(source, args, rejected=not kwargs.get('succeeds', True))
        return result
    return cmd


def check_source(browser, binary, root, source):
    root.mkdir()
    if source == 'agy':
        (root/'models.tsv').write_text('synthetic-agy-low\tSynthetic Agy (Low)\nsynthetic-agy-high\tSynthetic Agy (High)\n')
    with ExitStack() as stack:
        if source == 'codex':
            stack.enter_context(patch('sdk_start_stop_fixtures.StartDaemon', MatrixDaemon))
        base, peer, _ = stack.enter_context(provider(source, root, binary,
                                                    extra_env={'SESSIONDOCK_USAGE_PRICE_SYNC': 'off'}))
        page = browser.new_page(service_workers='block')
        stack.callback(page.close)
        page.route('**/*', lambda route: route.continue_() if route.request.url.startswith(base+'/') else route.abort())
        page.goto(base, wait_until='domcontentloaded')
        cmd = matrix_client(source, binary, base, root)
        cwd = getattr(peer, 'work', None) or getattr(peer, 'cwd', None) or root
        model = {'codex':'fake-sol', 'claude':'fake-claude', 'grok':'fake-grok', 'agy':'synthetic-agy-low',
                 'opencode':'synthetic/fake-opencode', 'kiro':'claude-haiku-5.5',
                 'codebuddy':'fake-buddy', 'droid':'fake-droid'}[source]
        create = ['create', 'sdk', '--source', source, '--cwd', cwd, '--no-parent', '--request-id', 'matrix-create',
                  '--model', model, '--effort', 'low']
        receipt = cmd(*create)
        uid = receipt['uid']
        assert uid.startswith(source+':') and cmd(*create)['uid'] == uid
        def snapshot():
            return cmd('watch', uid, '--mode', 'sdk', '--once', '--timeout', '6')['raw']
        text = 'matrix first message'
        resumed = cmd('resume', uid, '--mode', 'sdk', '--request-id', 'matrix-resume', '-p', text)
        assert resumed['uid'] == uid and resumed['submission']['request_id'] == 'matrix-resume', resumed
        if source == 'codex':
            until(lambda: peer.rollout.read_text() if peer.rollout.exists() else '', lambda r: REPLY[source] in r, 'native persisted Codex reply')
        else:
            until(snapshot, lambda r: any(REPLY[source] in str(item.get('content') or item.get('text'))
                                          for item in r.get('items', [])), 'provider assistant reply')
        page.reload(wait_until='domcontentloaded')
        card = page.locator(f'#side .item[data-uid="{uid}"]')
        card.click()
        expect(page.locator('#right')).to_contain_text(REPLY[source], timeout=20000)
        assert cmd('status', uid)['sdk'] is True
        delivery = cmd('status', uid, '--mode', 'sdk', '--request-id', 'matrix-resume')
        assert delivery.get('request_id') == 'matrix-resume', delivery
        waited = cmd('wait', uid, '--mode', 'sdk', '--request-id', 'matrix-resume', '--timeout', '8')
        assert waited.get('request_id') == 'matrix-resume', waited
        history = cmd('history', uid, '--start', '0')
        assert text in json.dumps(history, ensure_ascii=False), source
        if source == 'codex':
            cmd('rename', uid, 'Matrix Codex history')
            assert peer.methods('thread/name/set')[-1]['params']['name'] == 'Matrix Codex history'
            assert peer.methods('thread/start')[-1]['params']['config']['model_reasoning_effort'] == 'low'
        else:
            setting = snapshot()
            assert model.rsplit('/', 1)[-1] in json.dumps(setting.get('model')), (source, setting.get('model'))
        print(f'PASS {source} create (idempotent), resume with prompt, native SDK reply, Chromium history', flush=True)

        def busy(raw):
            if source == 'codex':
                return bool(raw.get('turn') and raw['turn'].get('id'))
            return raw.get('running') is True
        turn_model = {'agy':'synthetic-agy-high', 'grok':'fake-other', 'codebuddy':'fake-buddy-2'}.get(source, model)
        overrides = [] if source in ('droid', 'kiro') else ['--model', turn_model, '--effort', 'high']
        held = cmd('send', uid, '--mode', 'sdk', '-p', HOLD[source], '--request-id', 'held', *overrides)
        assert held['request_id'] == 'held'
        raw = until(snapshot, busy, 'running turn')
        if source == 'codex':
            native_turn = peer.methods('turn/start')[-1]['params']
            assert (native_turn['model'], native_turn['effort']) == (turn_model, 'high')
        elif source in ('claude', 'codebuddy'):
            control = 'apply_flag_settings' if source == 'claude' else 'set_config'
            requests = until(lambda: [r['request'] for r in peer.frames('control_request')
                                      if r['request'].get('subtype') == control],
                             lambda rows: any('high' in row.get('settings', row.get('config', {})).values()
                                              for row in rows), 'native effort control')
            assert requests
        elif source == 'agy':
            until(peer.inputs, lambda rows: any(r['text'] == HOLD[source] and r['model'] == turn_model for r in rows),
                  'Agy model/effort-specific native process')
        elif source == 'grok':
            until(lambda: [r['params'] for r in peer.received('session/set_config_option')],
                  lambda rows: (turn_model in [r['value'] for r in rows if r['configId'] == 'model'] and
                                'high' in [r['value'] for r in rows if r['configId'] == 'reasoning_effort']),
                  'ACP model and effort')
        elif source == 'opencode':
            until(lambda: list(peer.received),
                  lambda rows: any(method == 'POST' and path.endswith('/model') and
                                   payload.get('model', {}).get('variant') == 'high' for method,path,payload in rows),
                  'OpenCode native model variant')
        cmd('send', uid, 'matrix queued item', '--mode', 'sdk', '--request-id', 'matrix-queue')
        def queue_rows():
            queue = cmd('queue', uid)
            return (queue.get('queue') or []) if source == 'opencode' else (queue.get('input_queue') or queue.get('queue') or [])
        queued = until(queue_rows, lambda rows: any(r.get('request_id') == 'matrix-queue'
                                                      or (r.get('id') == 'matrix-queue' or r.get('text') == 'matrix queued item') for r in rows), 'queue row')
        item = next(r for r in queued if r.get('request_id') == 'matrix-queue' or (r.get('id') == 'matrix-queue' or r.get('text') == 'matrix queued item'))
        if source == 'opencode':
            cmd('queue', uid, 'steer', item['id'])
            until(queue_rows, lambda rows: any(r.get('id') == item['id'] and r.get('delivery') == 'steer'
                                               for r in rows), 'native inbox steered')
        cmd('queue', uid, 'cancel', item['id'])
        until(queue_rows, lambda rows: not any(r.get('id') == item['id'] for r in rows), 'queue cancellation')

        steering = ['--turn-id', raw['turn']['id']] if source == 'codex' else []
        result = cmd('steer', uid, '-p', 'matrix live steer', '--request-id', 'matrix-steer', *steering)
        assert result.get('ok') is not False and result.get('accepted') is not False, result
        if source == 'opencode':
            until(queue_rows, lambda rows: any(r['id'] == result['message_id'] and r['delivery'] == 'steer'
                                               for r in rows), 'direct native steer')
            cmd('queue', uid, 'cancel', result['message_id'])
        cmd('interrupt', uid)
        until(snapshot, lambda raw: not busy(raw), 'native interrupt')
        print(f'PASS {source} active send, queue, cancel, steer and interrupt', flush=True)

        if source in APPROVAL:
            prompt, decision = APPROVAL[source]
            cmd('send', uid, prompt, '--request-id', 'matrix-approval')
            requests = until(lambda: cmd('requests', uid)['requests'], bool, 'native approval card')
            key = str(requests[0].get('key', requests[0].get('id')))
            cmd('respond', uid, key, '--result', json.dumps(decision))
            until(lambda: cmd('requests', uid)['requests'], lambda rows: not rows, 'resolved approval')
            until(snapshot, lambda raw: not busy(raw), 'approval completed')
        else:
            assert not cmd('requests', uid)['requests']
            cmd('respond', uid, 'absent', '--result', '{}', succeeds=False)
        print(f'PASS {source} requests/respond', flush=True)
        if source in ('claude', 'agy', 'kiro', 'codebuddy'):
            error = cmd('send', uid, '--mode', 'sdk', '--agent', 'unwritable-child', '-p', 'matrix readonly child', succeeds=False)
            assert '仅支持读取' in error, error
        check_options(cmd, uid, source, peer, root, model)
        next_session = cmd('continue', uid, '--source', source, '--cwd', cwd, '--no-parent', '--request-id', 'matrix-next')
        assert next_session['uid'] != uid
        assert cmd('continue', uid, '--source', source, '--cwd', cwd, '--no-parent',
                   '--request-id', 'matrix-next')['uid'] == next_session['uid']
        print(f'PASS {source} continuation and replay', flush=True)
        if source != 'codex':
            check_history(cmd, page, source, peer, root, cwd)
    if source == 'codex':
        codex_history(browser, binary, root/'actions')
        codex_child(browser, binary, root/'child')


def check_history(cmd, page, source, peer, root, cwd):
    """A detached history target lets destructive checks leave the conversation controls independent."""
    if source == 'agy':
        (root/'native-echo-store').touch()
        (root/'foreground-status').write_text('IDLE')
    uid = cmd('create', '--agent', source, '--cwd', cwd, '--no-parent', '--request-id', 'matrix-history')['uid']
    marker = 'matrix committed boundary'
    path = root/'message.txt'
    path.write_text('matrix retained conversation')
    cmd('resume', uid, '--mode', 'sdk', '--prompt-file', path, '--request-id', 'matrix-history-first')

    def snapshot():
        return cmd('watch', uid, '--mode', 'sdk', '--once', '--timeout', '8')['raw']

    def completed(raw):
        return not raw.get('running') and any(REPLY[source] in str(i.get('content') or i.get('text'))
                                              for i in raw.get('items', []))

    until(snapshot, completed, 'history prefix')
    cmd('send', uid, '--mode', 'sdk', '--prompt-file', '-', '--request-id', 'matrix-history-boundary', stdin=marker)
    raw = until(snapshot, lambda r: completed(r) and any(marker == (i.get('text') or i.get('content'))
                                                         for i in r['items']), 'history boundary')
    user = next(i for i in raw['items'] if i['role'] == 'user' and marker == (i.get('text') or i.get('content')))
    sid = raw['session_id']
    if source == 'kiro':
        rows = (peer.sessions/'bucket_v3'/sid/'messages.jsonl').read_text().splitlines()
        boundary = next(row['id'] for row in map(json.loads, rows) if row['payload']['type'] == 'user'
                        and 'matrix retained conversation' in row['payload']['content'])
    elif source == 'agy':
        boundary = f"step:{user['native']['step_index']}"
    elif source == 'grok':
        # The native fixture exposes prompt 0 as its first rewind point.
        boundary = '0'
    else:
        boundary = user['native_id']

    for action in ('rename', 'usage', 'compact'):
        args = [uid, 'Matrix history title'] if action == 'rename' else [uid]
        if source == 'codebuddy':
            flags = [] if action == 'usage' else ['--request-id', 'unsupported-'+action]
            msg = cmd(action, *args, *flags, succeeds=False)
            assert 'CodeBuddy' in msg or 'unsupported' in msg, msg
            continue
        if action == 'rename' or (action == 'compact' and source != 'kiro'):
            args.extend(['--request-id', 'history-'+action])
        elif action == 'compact':
            cmd(action, *args, '--request-id', 'unsupported-'+action, succeeds=False)
        value = cmd(action, *args)
        if action == 'usage':
            assert value.get('usage') or value.get('billing') or (value.get('raw') or {}).get('usage'), value
        if action == 'rename':
            if value.get('title'):
                assert value['title'] == 'Matrix history title'
        if action == 'compact':
            assert value.get('ok') is not False, value
    def contents(uid, native_sid):
        if source == 'agy':
            return (peer.native/'brain'/native_sid/'.system_generated/logs/transcript_full.jsonl').read_text()
        if source == 'kiro':
            directory = peer.sessions/'bucket_v3'/native_sid
            assert (directory/'session.json').is_file()
            messages = directory/'messages.jsonl'
            return messages.read_text() if messages.is_file() else ''
        return json.dumps(cmd('history', uid))

    fork_boundary = 'prompt:'+boundary if source == 'grok' else boundary
    for args in ([], ['--before', fork_boundary]):
        result = cmd('fork', uid, *args, '--request-id', 'whole-fork' if not args else 'point-fork')
        child = result['uid']
        assert child != uid and child.startswith(source+':'), result
        # Claude first materializes a fork when the first native turn writes its transcript.
        if source == 'claude':
            cmd('send', child, '--mode', 'sdk', '-p', 'matrix branch message', '--request-id', 'first-branch-turn')
            until(lambda: cmd('history', child), lambda r: 'matrix branch message' in json.dumps(r), 'fork materialization')
        assert (marker in contents(child, result['session_id'])) == (not args), (source, args, child)
        assert marker in contents(uid, sid), 'fork changed the source'
    options = ['--before', boundary]
    if source == 'claude':
        path = next(peer.projects.glob('*/'+sid+'.jsonl'))
        rows = [json.loads(line) for line in path.read_text().splitlines()]
        options.extend(['--last-seen', next(row['uuid'] for row in reversed(rows) if row['type'] == 'user')])
    else:
        error = cmd('rewind', uid, *options, '--last-seen', 'not-a-claude-boundary', succeeds=False)
        assert 'Claude' in error, error
    if source != 'opencode':
        options.extend(['--request-id', 'history-rewind'])
    else:
        cmd('rewind', uid, *options, '--confirm', '--request-id', 'unsupported-rewind', succeeds=False)
    preview = cmd('rewind', uid, *options)
    assert preview.get('confirm_required') and preview.get('before') == boundary, preview
    result = cmd('rewind', uid, *options, '--confirm')
    if source in ('kiro', 'droid'):
        assert result.get('uid') and result['uid'] != uid, result
        if source == 'kiro':
            assert 'matrix retained conversation' not in contents(result['uid'], result['session_id'])
    else:
        assert result.get('ok') or result.get('reverted'), result
    page.reload(wait_until='domcontentloaded')
    page.locator(f'#side .item[data-uid="{child}"]').click()
    expect(page.locator('#side .item.sel')).to_have_attribute('data-uid', child)
    print(f'PASS {source} usage, rename, compact, full/point forks, preview/confirm rewind and Chromium fork', flush=True)


def codex_history(browser, binary, root):
    from codex_sdk_actions_browser import ActionsServer, build, environment, server, THREAD, TURN2
    from private_hosts import private_hosts
    import uuid

    class HistoryPeer(ActionsServer):
        async def _handle(self, writer, message):
            method, params = message.get('method'), message.get('params') or {}
            if method == 'thread/fork':
                assert params['threadId'] == THREAD and params['excludeTurns'] is True, params
                child = str(uuid.uuid4())
                target = self.source_path.parent/f'rollout-2026-10-17T12-00-00-{child}.jsonl'
                rows = [json.loads(line) for line in self.source_path.read_text().splitlines()]
                rows[0]['payload'].update(id=child, forked_from_id=THREAD)
                target.write_text(''.join(json.dumps(row)+'\n' for row in rows))
                self.paths[child] = target
                await self.send(writer, {'id': message['id'], 'result': {'thread': {
                    'id': child, 'path': str(target), 'cwd': rows[0]['payload']['cwd'],
                    'createdAt': 1792238400, 'turns': [], 'status': {'type':'idle'}},
                    'model':'fake-sol', 'reasoningEffort':'low'}})
                return
            if method == 'thread/revert' and params['threadId'] != THREAD:
                assert params['beforeTurnId'] == TURN2, params
                branch = self.paths[params['threadId']]
                lines = branch.read_text().splitlines(keepends=True)
                start = next(i for i, line in enumerate(lines) if json.loads(line).get('type') == 'turn_context'
                             and json.loads(line)['payload'].get('turn_id') == TURN2)
                branch.write_text(''.join(lines[:start]))
                await self.send(writer, {'id': message['id'], 'result': {'thread': {
                    'id': params['threadId'], 'path':str(branch), 'turns': [], 'status': {'type':'idle'}}}})
                return
            await super()._handle(writer, message)

    root.mkdir()
    corpus, retained = build(root)
    uid = corpus.uid('sdk')
    with private_hosts(root, ('host',)), HistoryPeer(root/'app.sock', corpus.paths['sdk'], retained) as native:
        with server(corpus, binary, root/'app.sock', dict(environment(root, binary), SESSIONDOCK_USAGE_PRICE_SYNC='off')) as base:
            cmd = matrix_client('codex', binary, base, root)
            page = browser.new_page(service_workers='block')
            try:
                page.route('**/*', lambda route: route.continue_() if route.request.url.startswith(base+'/') else route.abort())
                page.goto(base, wait_until='domcontentloaded')
                page.locator(f'#side .item[data-uid="{uid}"]').click()
                expect(page.locator('#right')).to_contain_text('remove this answer')
                cmd('resume', uid, '--mode', 'sdk')
                for action, args in [('rename', ['Matrix ignored']), ('compact', []), ('fork', ['--before', TURN2]),
                                     ('rewind', ['--before', TURN2, '--confirm'])]:
                    cmd(action, uid, *args, '--request-id', 'unsupported-'+action, succeeds=False)
                cmd('rewind', uid, '--before', TURN2, '--last-seen', TURN2, succeeds=False)
                cmd('usage', uid)
                assert cmd('wait', uid, '--mode', 'sdk', '--turn-id', TURN2, '--timeout', '5')['status'] == 'completed'
                for options in ([], ['--before', TURN2]):
                    result = cmd('fork', uid, *options)
                    assert result.get('uid') != uid and native.methods('thread/fork'), result
                    target = native.paths[result['thread_id']]
                    assert ('remove this answer' in target.read_text()) == (not options)
                    assert 'remove this answer' in corpus.paths['sdk'].read_text()
                    cmd('resume', uid, '--mode', 'sdk')
                assert cmd('rewind', uid, '--before', TURN2)['preview']
                cmd('rewind', uid, '--before', TURN2, '--confirm')
                history = corpus.paths['sdk'].read_text()
                assert native.methods('thread/revert') and 'retained answer' in history and 'remove this answer' not in history
                cmd('compact', uid)
                assert native.methods('thread/compact/start')
                print('PASS codex native full/point forks, preview/confirm rewind, compact, rename and usage', flush=True)
            finally:
                page.close()


def codex_child(browser, binary, root):
    from urllib.parse import urlencode
    from codex_sdk_browser import build, server
    from codex_sdk_subagent_browser import add_children, SubagentServer, THREAD, CHILD, start_sdk

    class ChildPeer(SubagentServer):
        async def begin(self, thread, text):
            turn = await super().begin(thread, text)
            self.turns[thread] = {'id': turn, 'status': 'inProgress', 'items': []}
            return turn

        async def finish(self, thread, text, status='completed'):
            self.turns[thread]['status'] = status
            await super().finish(thread, text, status)

        async def _handle(self, writer, message):
            if message.get('method') == 'thread/turns/list':
                thread = message['params']['threadId']
                assert thread in self.paths
                rows = [self.turns[thread]] if thread in self.turns else []
                await self.send(writer, {'id':message['id'], 'result':{'data':rows, 'nextCursor':None}})
                return
            await super()._handle(writer, message)

    root.mkdir()
    corpus = build(root)
    add_children(corpus)
    uid = corpus.uid('sdk')
    with ChildPeer(root/'app.sock', corpus) as native:
        native.turns = {}
        with server(corpus, binary, root/'app.sock', {'SESSIONDOCK_USAGE_PRICE_SYNC':'off'}) as base:
            cmd = matrix_client('codex', binary, base, root)
            page = browser.new_page(service_workers='block')
            try:
                page.route('**/*', lambda route: route.continue_() if route.request.url.startswith(base+'/') else route.abort())
                page.goto(base+'/?'+urlencode({'sid':'codex:'+THREAD+'/agent:'+CHILD}), wait_until='domcontentloaded')
                expect(page.locator('.sdk-history')).to_contain_text('Child history sentinel '+CHILD)
                start_sdk(page)
                usage = cmd('usage', uid)['usage']
                assert usage['last']['totalTokens'] == 800 and usage['total']['totalTokens'] == 90000, usage
                child = ['--agent', CHILD]
                history = cmd('history', uid, *child)
                assert 'Child history sentinel '+CHILD in json.dumps(history)
                cmd('send', uid, '--mode', 'sdk', *child, '-p', 'matrix selected child', '--request-id', 'child-send')
                expect(page.locator('.sdk-live')).to_contain_text('Child live stream '+CHILD)
                turn = native.active[CHILD]
                assert cmd('status', uid, '--mode', 'sdk', *child, '--request-id', 'child-send')['turn_id'] == turn
                cmd('watch', uid, '--mode', 'sdk', *child, '--once', '--timeout', '6')
                cmd('steer', uid, *child, '-p', 'matrix guide this child', '--turn-id', turn, '--request-id', 'child-guide')
                expect(page.locator('.sdk-live')).to_contain_text('matrix guide this child')
                cmd('wait', uid, *child, '--mode', 'sdk', '--turn-id', turn, '--timeout', '1', succeeds=False)
                page.locator('.sdk-pane #sdk-stop').click()
                output = cmd('wait', uid, *child, '--mode', 'sdk', '--turn-id', turn, '--timeout', '7', succeeds=False)
                receipt = json.loads(output.splitlines()[-1])
                assert receipt['status'] == 'interrupted' and receipt['id'] == turn, receipt
                for method in ('turn/start', 'turn/steer', 'turn/interrupt'):
                    assert native.methods(method)[-1]['params']['threadId'] == CHILD
                assert 'matrix selected child' not in native.paths[THREAD].read_text()
                print('PASS codex subagent-scoped history/send/status/watch/steer and wait by native turn', flush=True)
            finally:
                page.close()
