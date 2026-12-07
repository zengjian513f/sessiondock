#!/usr/bin/env python3
"""Real Grok Unified SDK: subscription-only CLI send/resume and Chromium conversation history.

Run directly or through run_validation --include-real on a host with Grok Unified,
Chromium and an existing Grok OIDC login. The two short prompts use grok-4.7 low.
"""
import argparse
from contextlib import closing
import json
import os
from pathlib import Path
import shutil
import sqlite3
import subprocess
import tempfile
import time
from unittest.mock import patch
import uuid

from playwright.sync_api import expect, sync_playwright

from history_fixtures import BINARY, Corpus, isolated_server
from private_hosts import private_hosts
from sdkhost_fixtures import stop_private_sdkhosts
from send_browser import initialize
from session_cli_browser import cli

MODEL = 'grok-4.7'
EFFORT = 'low'


def private_environment(root, grok_home):
    for name in ('home', 'work', 'state', 'ledger', 'host', 'claude', 'codex', 'grok', 'tmp', 'runtime'):
        (root/name).mkdir(mode=0o700)
    home = root/'home'
    native = home/'.grok'
    native.mkdir(mode=0o700)
    # Grok stores API-key and OIDC accounts in the same file. Copy only existing OIDC entries.
    accounts = json.loads((grok_home/'auth.json').read_text())
    accounts = {k: v for k, v in accounts.items() if isinstance(v, dict) and
                v.get('auth_mode') == 'oidc' and v.get('refresh_token')}
    assert accounts, 'An existing Grok OIDC login is required'
    auth = native/'auth.json'
    auth.touch(mode=0o600)
    auth.write_text(json.dumps(accounts))
    cache = grok_home/'models_cache.json'
    if cache.is_file():
        shutil.copyfile(cache, native/cache.name)
    (native/'trusted_folders.toml').write_text(
        f'[folders.{json.dumps(str(root/"work"))}]\ntrusted = true\ndecided_at = {int(time.time())}\n')
    env = {k: v for k, v in os.environ.items() if k.upper() in (
        'PATH', 'LANG', 'HTTP_PROXY', 'HTTPS_PROXY', 'ALL_PROXY', 'SSL_CERT_FILE', 'SSL_CERT_DIR')}
    env.update(HOME=str(home), GROK_HOME=str(native), TMPDIR=str(root/'tmp'), TERM='xterm-256color',
               XDG_RUNTIME_DIR=str(root/'runtime'), NO_PROXY='127.0.0.1,localhost', no_proxy='127.0.0.1,localhost')
    for key, path in [('XDG_CONFIG_HOME', home/'.config'), ('XDG_CACHE_HOME', home/'.cache'),
                      ('XDG_DATA_HOME', home/'.local/share'), ('XDG_STATE_HOME', home/'.local/state')]:
        path.mkdir(mode=0o700, parents=True)
        env[key] = str(path)
    return native, env


def message_text(row):
    content = row.get('content') or row.get('text') or ''
    if isinstance(content, str):
        return content
    if not isinstance(content, list):
        return ''
    return ''.join(p.get('text', '') for p in content if isinstance(p, dict) and p.get('type') == 'text')


def has_turn(rows, prompt, reply):
    return (any(r.get('role') == 'user' and prompt in message_text(r) for r in rows) and
            any(r.get('role') == 'assistant' and reply in message_text(r) for r in rows))


def native_turn(path, marker):
    if not path.is_file():
        return None
    with closing(sqlite3.connect(path.as_uri()+'?mode=ro', uri=True)) as db:
        model = db.execute("SELECT value FROM ItemTable WHERE key='agentHost:turnModel'").fetchone()
        if not model:
            return None
        details = json.loads(model[0])
        effort = next((p.get('value') for p in details.get('parameters', []) if p.get('id') == 'reasoning_effort'), None)
        # The native store contains message blobs, manifests and other records.
        # Only assistant text counts as a provider reply.
        for value, in db.execute('SELECT value FROM cursorDiskKV'):
            if not isinstance(value, bytes) or not value.startswith(b'{'):
                continue
            try:
                row = json.loads(value)
            except (UnicodeDecodeError, ValueError):
                continue
            if row.get('role') == 'assistant' and marker in message_text(row):
                return details.get('modelId'), effort
    return None


def wait_for(read, label, seconds=120):
    start = time.monotonic()
    while True:
        result = read()
        if result:
            return result
        if time.monotonic() - start >= seconds:
            raise AssertionError('Timed out waiting for '+label)
        time.sleep(.5)


def exercise(page, binary, root, base, native, evidence):
    def cmd(*args):
        return cli(binary, base, root/'home', base, *args)

    creation_id = str(uuid.uuid4())
    created = cmd('create', 'sdk', '--source', 'grok', '--model', MODEL, '--effort', EFFORT,
                  '--cwd', root/'work', '--no-parent', '--request-id', creation_id)
    uid = created['uid']
    sid = created.get('session_id') or created['session']['sid']
    assert uid.startswith('grok:') and str(uuid.UUID(sid)) == sid
    evidence.update(uid=uid, native_sid=sid)
    print('Created a new private Grok session', flush=True)
    page.route('**/*', lambda r: r.continue_() if r.request.url.startswith(base+'/') else r.abort())
    page.goto(base, wait_until='domcontentloaded')
    turns = []
    try:
        questions = [('What is 28 plus 19?', '47'), ('What is 17 times 4?', '68')]
        for index, (question, marker) in enumerate(questions, start=1):
            if index == 2:
                cmd('stop', uid, '--mode', 'sdk', '--confirm')
                assert cmd('status', uid)['sdk'] is False
                resumed = cmd('resume', uid, '--mode', 'sdk')
                assert resumed['uid'] == uid and cmd('status', uid)['sdk'] is True
                evidence['resumed_same_uid'] = True
            prompt = question+' Reply with only the number. Do not use tools.'
            rid = 'grok-turn-'+str(index)
            current = {'index': index, 'request_id': rid}
            evidence['turns'].append(current)
            sent = cmd('send', uid, '--mode', 'sdk', '-p', prompt, '--request-id', rid)
            assert sent['request_id'] == rid

            def finished():
                raw = cmd('watch', uid, '--mode', 'sdk', '--once', '--timeout', '12')['raw']
                assert raw['session_id'] == sid, 'The SDK selected another native session'
                turn = raw.get('last_turn') or {}
                assert not raw.get('error') and turn.get('status') != 'failed', (raw.get('error_kind'), turn.get('status'))
                if turn.get('status') == 'completed' and has_turn(raw.get('items', []), prompt, marker):
                    return turn
                return None
            last = wait_for(finished, 'the Grok ACP reply')
            assert last['stop_reason'] == 'end_turn'
            current.update(sdk_reply=True, stop_reason=last['stop_reason'])
            receipt = cmd('status', uid, '--mode', 'sdk', '--request-id', rid)
            assert receipt['request_id'] == rid and receipt['state'] in ('sent', 'completed'), receipt.get('state')
            current['delivery'] = receipt['state']
            turns.append((prompt, marker))
            db = native/'agent-host/sessions'/sid/'session.sqlite'
            actual = wait_for(lambda: native_turn(db, marker), 'persisted Grok assistant and turn settings')
            assert actual == (MODEL, EFFORT), actual
            current.update(model=actual[0], effort=actual[1], native_reply=True)

            def history_contains_turns():
                messages = cmd('history', uid)['messages']
                return all(has_turn(messages, p, m) for p, m in turns)
            wait_for(history_contains_turns, 'ordinary conversation history')
            current['history'] = True
            page.reload(wait_until='domcontentloaded')
            page.locator(f'#side .item[data-uid="{uid}"]').click()
            page.locator('#a-chat').click()
            for _, text in turns:
                expect(page.locator('#msgs .msg[data-role="assistant"]').filter(has_text=text)).to_be_visible(timeout=30000)
            current['chromium'] = True
            print(f'PASS turn {index}, {MODEL} {EFFORT}, SDK receipt, native SQLite and Chromium history', flush=True)
        for point in (1, 0):
            result = cmd('rewind', uid, '--before', point, '--confirm', '--request-id', f'grok-rewind-{point}')
            assert result['native']['success'] and result['native']['target_prompt_index'] == point
            messages = cmd('history', uid)['messages']
            users = [message_text(m) for m in messages if m.get('role') == 'user']
            assert users == [p for p, _ in turns[:point]], (point, users)
            for prompt, answer in turns[:point]:
                assert has_turn(messages, prompt, answer)
            for prompt, answer in turns[point:]:
                assert all(message_text(m).strip() != answer for m in messages if m.get('role') == 'assistant')
                expect(page.locator('#msgs .msg[data-role="user"]').filter(has_text=prompt)).to_have_count(0)
        evidence['rewind_history_immediate'] = True
    finally:
        cmd('stop', uid, '--mode', 'sdk', '--confirm')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=BINARY)
    parser.add_argument('--grok', type=Path, default=shutil.which('grok'))
    parser.add_argument('--evidence', type=Path, help='Optional JSON result, containing session IDs and checks only')
    args = parser.parse_args()
    binary = args.binary.resolve(strict=True)
    if not args.grok:
        parser.error('Grok Unified is required')
    grok = Path(args.grok).resolve(strict=True)
    login_home = Path(os.environ.get('GROK_HOME') or Path.home()/'.grok')
    evidence = {'transport':'subscription OIDC', 'turns':[]}
    try:
        with tempfile.TemporaryDirectory(prefix='sd-unified-grok-') as tmp, private_hosts(Path(tmp)), sync_playwright() as pw:
            root = Path(tmp)
            native, env = private_environment(root, login_home)
            version = subprocess.run([str(grok), '--version'], cwd=root/'work', env=env, check=True,
                                     capture_output=True, text=True, timeout=15).stdout.strip()
            assert '[unified]' in version, version
            who = subprocess.run([str(grok), 'whoami', '--format', 'json'], cwd=root/'work', env=env,
                                 capture_output=True, text=True, timeout=30, check=True)
            identity = json.loads(who.stdout)
            assert all(identity.get(k) is True for k in ('isAuthenticated', 'hasAccessToken', 'hasRefreshToken')), 'Isolated OIDC login is unavailable'
            evidence['version'] = version
            config = root/'launcher.json'
            config.write_text(json.dumps({'schema':2, 'host_binary':str(binary.with_name('ptyhost')),
                'host_dir':str(root/'host'), 'profiles':[{'id':'grok-subscription','source':'grok',
                'executable':str(grok), 'args':[], 'env':env}]}))
            config.chmod(0o600)
            browser = pw.chromium.launch(headless=True)
            try:
                page = browser.new_page(service_workers='block')
                with patch.dict(os.environ, env, clear=True):
                    initialize('--initialize-lifecycle', root/'ledger', binary)
                    with isolated_server(Corpus(root), binary, state_dir=root/'state', host_dir=root/'host',
                            lifecycle_dir=root/'ledger', launcher_config=config,
                            extra_env={'SESSIONDOCK_NATIVE_SDKS':'auto', 'SESSIONDOCK_GROK_ROOT':str(native/'sessions'),
                                       'SESSIONDOCK_GROK_ACTIVE':str(native/'active_sessions.json')}) as (base, _):
                        exercise(page, binary, root, base, native, evidence)
            finally:
                browser.close()
                stop_private_sdkhosts(root)
        evidence['passed'] = True
    finally:
        if args.evidence:
            args.evidence.parent.mkdir(parents=True, exist_ok=True)
            args.evidence.write_text(json.dumps(evidence, ensure_ascii=False, indent=2)+'\n')


if __name__ == '__main__':
    main()
