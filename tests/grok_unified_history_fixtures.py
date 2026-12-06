"""Private Grok Unified SQLite fixtures used by the metadata browser suite."""
import json
import os
import sqlite3
import time
from contextlib import closing
from pathlib import Path

from playwright.sync_api import expect, sync_playwright

from history_fixtures import Corpus, cursor_query, get_json, isolated_server
from http_fixtures import api


def varint(number):
    data = bytearray()
    while number >= 128:
        data.append((number & 127) | 128)
        number >>= 7
    data.append(number)
    return bytes(data)


def field(number, value):
    if isinstance(value, str):
        value = value.encode()
    return varint(number << 3 | 2) + varint(len(value)) + value


class Store:
    def __init__(self, db, sid):
        self.db = db
        self.sid = sid
        self.sequence = 0
        self.put_json('agentHost:listingProjection', {'title': 'SQLite conversation'})
        self.put_json('agentHost:turnModel', {'modelId': 'fixture-model'})

    def put_json(self, key, value):
        self.db.execute('INSERT OR REPLACE INTO ItemTable VALUES (?,?)', (key, json.dumps(value)))

    def blob(self, data):
        self.sequence += 1
        # Native references are opaque 32-byte IDs to this reader.
        key = self.sequence.to_bytes(32, 'big')
        self.db.execute('INSERT INTO cursorDiskKV VALUES (?,?)', ('agentKv:blob:' + key.hex(), data))
        return key

    def turn(self, question, answer):
        user = self.blob(field(1, question))
        reply = self.blob(field(1, field(1, answer)))
        return self.blob(field(1, field(1, user) + field(2, reply)))

    def tool_turn(self, question):
        user = self.blob(field(1, question))
        step = self.blob(field(2, field(57, 'call-1')))
        reply = self.blob(field(1, field(1, 'the tool has finished')))
        return self.blob(field(1, field(1, user) + field(2, step) + field(2, reply)))

    def select(self, turns, linear=False, model_messages=()):
        manifest = {'manifestVersion': 1, 'sessionId': self.sid, 'createdAtMs': 1700000000000}
        if linear:
            head = len(turns) - 1
            header = json.dumps({'version': 1, 'turns': [0, head], 'lastTurn': turns[-1].hex(),
                                 'promptPrefix': [], 'summarySlot': [], 'body': [0, 0],
                                 'archives': [0, 0]}).encode()
            self.db.executemany('INSERT INTO cursorDiskKV VALUES (?,?)', [
                (f'agentHost:turns:{index:012d}', turn) for index, turn in enumerate(turns[:-1])])
            root = len(header).to_bytes(4, 'little') + header
            manifest.update(manifestVersion=2, listHeads={'turns': head, 'prompt': 0, 'archives': 0})
        else:
            root = b''.join(field(1, mid) for mid in model_messages) + b''.join(field(8, turn) for turn in turns)
        manifest['latestRootBlobIdHex'] = self.blob(root).hex()
        self.put_json('agentHost:sessionManifest', manifest)
        self.db.commit()


def exercise_history(root: Path, binary):
    home = root / 'private-home'
    sid = '64742a2d-e930-45d0-aab1-93c1424c2831'
    native = home / 'agent-host/sessions' / sid
    native.mkdir(parents=True)
    db_path = native / 'session.sqlite'
    (native / 'meta.json').write_text(json.dumps({'sessionId': sid, 'workspacePaths': [str(root)]}))
    state = root / 'state'
    state.mkdir()
    with closing(sqlite3.connect(db_path)) as db:
        db.execute('PRAGMA journal_mode=WAL')
        for table, value in [('ItemTable', 'TEXT'), ('cursorDiskKV', 'BLOB')]:
            db.execute(f'CREATE TABLE {table} (key TEXT PRIMARY KEY, value {value})')
        store = Store(db, sid)
        second = store.turn('second question', 'second answer')
        store.turn('unreferenced question', 'unreferenced answer')
        first = store.turn('first question', 'first answer')
        store.select([first])
        with isolated_server(Corpus(root), binary, state_dir=state, extra_env={
            'SESSIONDOCK_GROK_ROOT': str(home / 'sessions'),
        }) as (base, opener), sync_playwright() as pw:
            browser = pw.chromium.launch(headless=True, executable_path=os.environ.get('PLAYWRIGHT_CHROMIUM_EXECUTABLE'))
            try:
                page = browser.new_page(service_workers='block')
                page.route('**/*', lambda r: r.continue_() if r.request.url.startswith(base + '/') else r.abort())

                def listed():
                    return [r for r in get_json(opener, base, '/api/sessions?force=1')['sessions'] if r.get('sid') == sid]

                deadline = time.monotonic() + 15
                while not (rows := listed()) and time.monotonic() < deadline:
                    time.sleep(.1)
                assert len(rows) == 1 and rows[0]['grok_unified']
                uid = rows[0]['uid']
                page.goto(base, wait_until='networkidle')
                page.locator(f'#side .item[data-uid="{uid}"]').click()
                expect(page.locator('#msgs')).to_contain_text('first answer')
                before = api(opener, base, uid)
                assert [m['text'] for m in before['messages']] == ['first question', 'first answer']
                assert before['meta']['cwd'] == str(root) and before['meta']['model'] == 'fixture-model'
                store.select([first, second], linear=True)
                expect(page.locator('#msgs')).to_contain_text('second answer', timeout=15000)
                appended = api(opener, base, uid, cursor_query(before, append=1))
                assert not appended['reset'] and [m['text'] for m in appended['messages']] == ['second question', 'second answer']
                store.select([second])
                expect(page.locator('#msgs')).not_to_contain_text('first answer', timeout=15000)
                assert [m['text'] for m in api(opener, base, uid)['messages']] == ['second question', 'second answer']
                literal = 'The user interrupted the previous turn:\n<user_query>\npreserve this wrapper\n</user_query>'
                tool_turn = store.tool_turn(literal)
                context = [
                    {'role': 'user', 'content': 'internal workspace context'},
                    {'role': 'assistant', 'content': [{'type': 'tool-call', 'toolCallId': 'call-1',
                      'toolName': 'read_file', 'input': {'path': 'fixture.txt'}}]},
                    {'role': 'tool', 'content': [{'type': 'tool-result', 'toolCallId': 'call-1',
                      'toolName': 'read_file', 'output': {'type': 'text', 'value': 'observed file output'}}]},
                ]
                store.select([tool_turn], model_messages=[store.blob(json.dumps(m).encode()) for m in context])
                expect(page.locator('#msgs')).to_contain_text('the tool has finished', timeout=15000)
                messages = api(opener, base, uid)['messages']
                assert messages[0]['text'] == literal
                assert {m['role'] for m in messages} >= {'user', 'tool', 'tool_result', 'assistant'}, messages
                assert 'internal workspace context' not in json.dumps(messages)
                assert 'observed file output' in json.dumps(messages) and 'read_file' in json.dumps(messages)
                assert not (home / 'sessions').exists()
            finally:
                browser.close()
    # The closed provider no longer needs WAL/SHM. Reads of its immutable DB
    # after restart must not recreate them. Removing just the DB retires its UID.
    with isolated_server(Corpus(root), binary, state_dir=state, extra_env={'SESSIONDOCK_GROK_ROOT': str(home/'sessions')}) as (base, opener):
        assert 'the tool has finished' in str(api(opener, base, uid)['messages'])
        assert not Path(str(db_path)+'-wal').exists() and not Path(str(db_path)+'-shm').exists()
        db_path.unlink()
        deadline = time.monotonic() + 15
        while listed() and time.monotonic() < deadline:
            time.sleep(.15)
        assert not listed()
