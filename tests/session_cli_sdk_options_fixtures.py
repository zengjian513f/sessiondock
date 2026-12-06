"""SDK option permutations exercised by the CLI/Chromium suite on each private node."""
# run_validation: skip
import json
import time


DIRECT_STEER = {'codex', 'grok', 'agy', 'kiro', 'droid'}
BRIDGE_STEER = {'agy', 'kiro', 'droid'}


def until(read, accept, label, timeout=18):
    end = time.monotonic() + timeout
    while True:
        value = read()
        if accept(value):
            return value
        if time.monotonic() >= end:
            raise AssertionError((label, str(value)[-1000:]))
        time.sleep(.15)


def prompt_args(root, form, text):
    if form == 'inline':
        return ['--prompt', text], {}
    if form == 'stdin':
        return ['--prompt-file', '-'], {'stdin': text}
    path = root / 'sdk-options-prompt.txt'
    path.write_text(text, encoding='utf-8')
    return ['--prompt-file', path], {}


def check_receipt(receipt, request):
    assert receipt['request_id'] == request and receipt['completion']['request_id'] == request, receipt
    assert receipt['completion']['state'] in ('completed', 'sent'), receipt


def check_pages(cmd, uid, marker):
    # Keep all page indices tied to the original view. Generations can continue
    # appending after the first page without extending this frozen range.
    first = cmd('history', uid, '--limit', '1')
    assert first['page']['start'] == 0 and first['page']['end'] == 1, first
    assert len(first['messages']) == 1 and first['page']['stop'] >= 2, first
    appended = 'matrix appended after the frozen first page'
    check_receipt(cmd('send', uid, '-p', appended, '--mode', 'sdk', '--request-id', 'options-paged-append',
                      '--wait', '--timeout', '15'), 'options-paged-append')
    until(lambda: cmd('history', uid)['messages'], lambda rows: appended in json.dumps(rows),
          'live history includes appended event')
    seen = first['messages'].copy()
    page = first['page']
    while page['next']:
        value = cmd('history', uid, '--cursor', page['next'], '--limit', '2')
        next_page = value['page']
        assert next_page['cursor'] == page['next'] and next_page['start'] == page['end'], value
        assert next_page['stop'] == first['page']['stop'] and 0 < len(value['messages']) <= 2, value
        assert next_page['end'] - next_page['start'] == len(value['messages']), value
        seen.extend(value['messages'])
        page = next_page
    assert len(seen) == first['page']['stop'] and page['remaining'] == 0 and marker in json.dumps(seen), seen
    assert appended not in json.dumps(seen), 'live append entered an earlier page grant'
    assert '--start' in cmd('history', uid, '--start', '0', '--limit', '1', succeeds=False)
    assert '游标' in cmd('history', uid, '--cursor', 'invalid-cursor', '--limit', '2', succeeds=False)


def creation(cmd, parent_uid, source, root, peer, model):
    last_uid = None
    for command in ('create', 'continue'):
        for form in ('inline', 'file', 'stdin'):
            label = f'options-{command}-{form}'
            cwd = root / label
            assert not cwd.exists()
            text = 'matrix ' + label
            prompt, kw = prompt_args(root, form, text)
            target = [parent_uid] if command == 'continue' else []
            settings = ['--model', model, '--effort', 'low'] if command == 'continue' and form == 'inline' else []
            receipt = cmd(command, *target, '--mode', 'sdk', '--agent', source, '--cwd', cwd,
                          '--create-cwd', '--parent', parent_uid, '--request-id', label,
                          '--wait', '--timeout', '15', *settings, *prompt, **kw)
            uid = receipt['uid']
            assert uid != parent_uid and uid.startswith(source + ':') and cwd.is_dir(), receipt
            check_receipt(receipt['submission'], label)
            relation = cmd('parent', uid)['nest_parent']
            assert relation.get('sid') and relation['source'] == source, (uid, relation)
            if command == 'continue':
                assert any(p['session_uid'] == parent_uid for p in receipt['session']['predecessors']), receipt['session']
            if settings:
                if source == 'codex':
                    params = peer.methods('thread/start')[-1]['params']
                    assert params['model'] == model and params['config']['model_reasoning_effort'] == 'low', params
                else:
                    raw = cmd('watch', uid, '--mode', 'sdk', '--once', '--timeout', '8')['raw']
                    assert model.rsplit('/', 1)[-1] in json.dumps(raw['model']), (source, model, raw['model'])
                    assert raw['effort'] == 'low', (source, raw['effort'])
            if last_uid and last_uid != uid:
                cmd('stop', last_uid, '--mode', 'sdk', '--confirm')
            last_uid = uid
    return last_uid


def check_options(cmd, uid, source, peer, root, model):
    from session_cli_sdk_matrix_fixtures import HOLD
    # cmd belongs to the outer live Chromium fixture and records each successful
    # or expected-rejection invocation with record_case in its real provider row.
    work = creation(cmd, uid, source, root, peer, model)
    marker = 'matrix options send completion'
    for command in ('send', 'resume'):
        for form in ('file', 'stdin'):
            key = f'options-{command}-{form}'
            text = f'{marker} {command} {form}'
            prompt, kw = prompt_args(root, form, text)
            value = cmd(command, work, '--mode', 'sdk', *prompt, '--wait', '--timeout', '15', '--request-id', key, **kw)
            check_receipt(value['submission'] if command == 'resume' else value, key)
            until(lambda: cmd('history', work), lambda r: text in json.dumps(r['messages']), 'persisted ' + key)
    check_pages(cmd, work, marker)
    for option in ('--model', '--effort'):
        if source in ('droid', 'kiro'):
            error = cmd('send', work, '--mode', 'sdk', '-p', 'unsubmitted model choice', option, 'low', succeeds=False)
            assert source in error and option in error, error

    def snapshot():
        return cmd('watch', work, '--mode', 'sdk', '--once', '--timeout', '6')['raw']

    until(snapshot, lambda r: not r.get('running') and not r.get('turn'), 'idle before hold')
    value = cmd('send', work, '--mode', 'sdk', '-p', HOLD[source], '--request-id', 'options-hold')
    assert value['request_id'] == 'options-hold', value
    running = until(snapshot, lambda r: r.get('running') or (r.get('turn') or {}).get('id'), 'held provider turn')
    key = 'options-queue'
    queued = cmd('send', work, '--mode', 'sdk', '-p', 'matrix options queued', '--request-id', key)
    assert queued['request_id'] == key
    def queue_item():
        queue = cmd('queue', work)
        rows = (queue.get('queue') or []) if source == 'opencode' else (queue.get('input_queue') or queue.get('queue') or [])
        return next((r for r in rows if r.get('request_id') == key or r.get('id') == key or r.get('text') == 'matrix options queued'), None)
    row = until(queue_item, bool, 'real queued input')
    item = row['id']
    if source not in ('codex', 'opencode'):
        assert item.startswith('bridge:'), item
        result = cmd('queue', work, 'retry', item, '--confirm', '--request-id', 'options-retry')
        assert result.get('ok') is True, result
        repeated = cmd('queue', work, 'retry', item, '--confirm', '--request-id', 'options-retry')
        assert repeated.get('duplicate') is True, repeated
        cmd('queue', work, 'cancel', item, '--confirm', '--request-id', 'options-cancel')
    else:
        if source == 'codex':
            cmd('queue', work, 'retry', item)
        else:
            assert 'OpenCode 原生 inbox' in cmd('queue', work, 'retry', item, succeeds=False)
        for opt in (['--request-id', 'options-retry'], ['--confirm']):
            err = cmd('queue', work, 'cancel', item, *opt, succeeds=False)
            assert opt[0] in err, err
        cmd('queue', work, 'cancel', item)
    until(queue_item, lambda r: r is None, 'cancelled input removed')
    key = 'options-queue-steer'
    cmd('send', work, '-p', 'matrix queued for guidance', '--request-id', key)
    if source == 'opencode':
        item = until(lambda: cmd('queue', work)['queue'],
                     lambda rows: any(r.get('text') == 'matrix queued for guidance' for r in rows),
                     'native guidance inbox')
        item = next(r['id'] for r in item if r.get('text') == 'matrix queued for guidance')
    else:
        item = until(queue_item, bool, 'queued guidance')['id']
    for invalid in (['--confirm'], ['--request-id', 'ignored-on-steer']):
        assert invalid[0] in cmd('queue', work, 'steer', item, *invalid, succeeds=False)
    if source in BRIDGE_STEER | {'opencode', 'codex'}:
        cmd('queue', work, 'steer', item)
        if source == 'opencode':
            cmd('queue', work, 'cancel', item)
    else:
        assert '引导' in cmd('queue', work, 'steer', item, succeeds=False)
        cmd('queue', work, 'cancel', item)
    prompt, _ = prompt_args(root, 'file', 'matrix options steering')
    steer = ['steer', work, '--mode', 'sdk', '--request-id', 'options-steer', *prompt]
    if source != 'codex':
        turn_id = (running.get('turn') or {}).get('id') or 'current-provider-turn'
        error = cmd(*steer, '--turn-id', turn_id, succeeds=False)
        assert '--turn-id' in error and 'Codex' in error, error
        error = cmd('wait', work, '--mode', 'sdk', '--turn-id', turn_id, '--timeout', '2', succeeds=False)
        assert 'Codex' in error and '--request-id' in error, error
    if source not in DIRECT_STEER:
        assert 'steer' in cmd(*steer, '--wait', '--timeout', '3', succeeds=False)
    elif source == 'codex':
        live_turn = running['turn']['id']
        receipt = cmd(*steer, '--turn-id', live_turn)
        assert receipt['request_id'] == 'options-steer', receipt
        native = peer.methods('turn/steer')[-1]['params']
        assert native['expectedTurnId'] == live_turn and native['input'][0]['text'] == 'matrix options steering', native
        err = cmd(*steer, '--wait', '--timeout', '1', '--turn-id', live_turn, succeeds=False)
        assert '超时' in err and 'options-steer' in err, err
    else:
        check_receipt(cmd(*steer, '--wait', '--timeout', '12'), 'options-steer')
    cmd('interrupt', work)
    until(snapshot, lambda r: not r.get('running') and not r.get('turn'), 'interrupted hold')
    if source in ('claude', 'codebuddy', 'kiro', 'agy'):
        check_readonly_children(cmd, source, peer, work)
    else:
        check_children(cmd, source, peer)
    print(f'PASS {source} SDK options for creation, continuation, prompt inputs, native receipts and history pages', flush=True)


def check_children(cmd, source, peer):
    if source not in ('grok', 'opencode', 'droid'):
        return  # Codex and native history-only child cases live in the parent suite.
    marker = 'SDK options unique child history'
    if source == 'opencode':
        from opencode_sdk_fixtures import SID
        parent, child = SID, 'ses_options_child'
        peer.create(child, str(peer.cwd), parent=parent)
        peer.append(child, {'id': 'msg_options_child', 'type': 'user', 'text': marker, 'time': {'created': 1}})
    elif source == 'grok':
        parent, child = peer.sid, '019a0000-0000-7000-8000-000000000071'
        child_path = peer.path.parent / child
        child_path.mkdir()
        peer.write_summary(child_path, child, str(peer.work), 'Options live Grok child')
        (child_path / 'chat_history.jsonl').write_text(json.dumps({'type': 'assistant', 'content': marker}) + '\n')
        meta = peer.path / 'subagents' / child / 'meta.json'
        meta.parent.mkdir(parents=True)
        meta.write_text(json.dumps({'parent_session_id': parent, 'child_session_id': child, 'subagent_id': child}))
    else:
        from droid_sdk_fixtures import native_records
        parent, child = peer.sid, '60000000-0000-4000-8000-000000000071'
        rows = native_records(child, peer.cwd, [('Options native child', marker)])
        rows[0].update(callingSessionId=parent, callingToolUseId='options-task')
        peer.path.with_name(child + '.jsonl').write_text(''.join(json.dumps(row) + '\n' for row in rows))

    def inventory():
        return {r['sid']: r for r in cmd('list', '--source', source, '--force')['sessions'] if r.get('sid')}
    catalog = until(inventory, lambda rows: parent in rows and (
        any(a['id'] == child for a in rows[parent].get('agent_items', [])) if source == 'droid' else child in rows), 'native child inventory')
    owner = catalog[parent]['uid']
    if source == 'droid':
        target, selected = owner, ['--agent', child]
    else:
        target, selected = catalog[child]['uid'], []
        for action, flags in [('history', []), ('send', ['-p', 'wrong owner']), ('steer', ['-p', 'wrong owner']),
                ('watch', ['--mode', 'sdk', '--once']), ('status', ['--request-id', 'options-child']),
                ('wait', ['--request-id', 'options-child', '--timeout', '3'])]:
            error = cmd(action, owner, '--agent', child, *flags, succeeds=False)
            assert '--agent' in error and 'UID' in error, (action, error)
    assert marker in json.dumps(cmd('history', target, *selected)['messages'])
    submitted = cmd('send', target, *selected, '-p', 'matrix options real child send', '--mode', 'sdk', '--request-id', 'options-child',
                    '--wait', '--timeout', '15')
    check_receipt(submitted, 'options-child')
    status = cmd('status', target, *selected, '--request-id', 'options-child', '--mode', 'sdk')
    waited = cmd('wait', target, *selected, '--request-id', 'options-child', '--mode', 'sdk', '--timeout', '10')
    assert status['request_id'] == waited['request_id'] == 'options-child'
    watched = cmd('watch', target, *selected, '--mode', 'sdk', '--once', '--timeout', '8')
    assert watched['raw']['session_id'] == child, (source, watched['raw'].get('session_id'))
    assert 'matrix options real child send' not in json.dumps(cmd('history', owner)['messages'])
    if source == 'droid':
        cmd('send', owner, *selected, '-p', 'hold', '--request-id', 'options-child-hold')
        until(lambda: cmd('watch', owner, *selected, '--mode', 'sdk', '--once', '--timeout', '5')['raw'], lambda r: r.get('running'), 'child active')
        accepted = cmd('steer', owner, *selected, '-p', 'steer child', '--request-id', 'options-child-steer', '--wait', '--timeout', '12')
        check_receipt(accepted, 'options-child-steer')


def check_readonly_children(cmd, source, peer, work):
    if source == 'claude':
        from history_fixtures import claude_row
        owner, child, marker = peer.uid, 'opts-claude-child', 'Native Claude child only'
        child_path = peer.path.with_suffix('') / 'subagents' / ('agent-' + child + '.jsonl')
        child_path.parent.mkdir(parents=True, exist_ok=True)
        message = claude_row(peer.sid, 'assistant', 'opts-child-answer', None, marker, isSidechain=True, agentId=child)
        child_path.write_text(json.dumps(message) + '\n')
    elif source == 'codebuddy':
        owner, child, marker = work, None, 'Synthetic experiment'
        cmd('send', owner, '--mode', 'sdk', '-p', 'run subagents', '--wait', '--timeout', '15')
    elif source == 'kiro':
        owner, child, marker = work, 'delta-child-options', '子任务正文 options'
        for filename, data in [('delta-output.txt', 'One synthetic line'), ('delta-text-seed.txt', 'Ready'), ('delta-release', '28')]:
            (peer.sessions / filename).write_text(data)
        cmd('send', owner, '--mode', 'sdk', '-p', 'delta-bandwidth options', '--wait', '--timeout', '15')
    else:
        import sqlite3
        from agy_sdk_fixtures import SID
        child, marker = 'a6000000-0000-4000-8000-000000000019', 'Native Agy child only'
        peer.seed(child)
        transcript = peer.native / 'brain' / child / '.system_generated/logs/transcript_full.jsonl'
        transcript.write_text(transcript.read_text().replace('earlier Agy answer', marker))
        with sqlite3.connect(peer.native / 'conversation_summaries.db') as db:
            db.execute('UPDATE conversation_summaries SET parent_conversation_id=? WHERE conversation_id=?', (SID, child))
        owner = until(lambda: cmd('list', '--source', source, '--force')['sessions'],
                      lambda rows: any(row['sid'] == SID for row in rows), 'seeded Agy parent')
        owner = next(row['uid'] for row in owner if row['sid'] == SID)
    def agents():
        return next((row.get('agent_items', []) for row in cmd('list', '--source', source, '--force')['sessions'] if row['uid'] == owner), [])
    items = until(agents, lambda rows: bool(rows) if child is None else any(r['id'] == child for r in rows), 'indexed native child')
    child = child or items[0]['id']
    selected = ['--agent', child]
    history = cmd('history', owner, *selected)
    assert marker in json.dumps(history['messages'], ensure_ascii=False), (source, history)
    for mode in ([], ['--mode', 'cli']):
        observed = cmd('watch', owner, *selected, *mode, '--once', '--timeout', '6')
        assert marker in json.dumps(observed, ensure_ascii=False), (source, observed)
    for action, args in [('send', ['-p', 'wrong child input']), ('steer', ['-p', 'wrong steer']),
                         ('status', ['--request-id', 'options-send']), ('wait', ['--request-id', 'options-send', '--timeout', '4']),
                         ('watch', ['--once', '--timeout', '4'])]:
        error = cmd(action, owner, '--mode', 'sdk', *selected, *args, succeeds=False)
        assert '--agent' in error and '历史' in error, (source, action, error)
