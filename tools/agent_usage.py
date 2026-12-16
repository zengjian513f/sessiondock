#!/usr/bin/env python3
"""Read-only native usage collectors. Python 3.9+, no third-party dependencies.

Each run reads changed native files into a private SQLite ledger, then publishes
cycle summaries. Run --help for the standalone interface. No agent is launched.
"""
import argparse
from bisect import bisect_right
from contextlib import contextmanager
from datetime import datetime, timezone
from functools import lru_cache
import json
import math
import os
import re
from pathlib import Path
import sqlite3
import stat as stat_mod
import sys
import tempfile
import time
import traceback
from agent_usage_prices import synced_prices
from agent_usage_kiro import CACHE_FACTOR, metered_turns

SOURCES = ('codex', 'claude', 'grok', 'agy', 'kiro', 'droid', 'opencode', 'codebuddy', 'omp')
UTC = timezone.utc
TOKEN_KEYS = ('input', 'output', 'cache_read', 'cache_write', 'cache_write_long')
CODEX_COUNTER_KEYS = ('input_tokens', 'cached_input_tokens', 'cache_write_input_tokens', 'output_tokens')
CODEX_ULTRAFAST_QUOTA_MULTIPLIERS = {'gpt-6.2-astra': 6, 'gpt-6.2-sol': 6}
_AGY_MODEL_NOTICE_RE = re.compile(
    r'The user changed setting `Model Selection` from .*? to (.*?)\. No need to comment on this change.*',
    re.S,
)
_AGY_BILLING_MODEL_RE = re.compile(
    r'Gemini (\d+) (Carbon|Argon|Hydrogen|Neon)(?: \((Low|Medium|High|XHigh|Extra)\))?'
)
_DROID_INFO_BRACKET = b'] INFO: ['
_DROID_STREAMING_MARKER = b'] INFO: [Agent] Streaming result | Context: '
_DROID_ROUTER_MARKER = b'] INFO: [Model-Router] Model transition | Context: '
_JSONL_TS_RE = re.compile(rb'"timestamp"\s*:\s*("([^"\\]+)"|(\d+(?:\.\d+)?))')
_CODEX_JSONL_MARKERS = (
    b'token_usage_record',
    b'token_count',
    b'turn_context',
    b'session_meta',
    b'compacted',
    b'thread_settings_applied',
)
_OMP_JSONL_MARKERS = (b'"assistant"', b'"model_usage"', b'"session"')
_UNSET = object()


def _jsonl_might_match(source, raw):
    if source == 'claude':
        return b'"assistant"' in raw
    if source == 'codex':
        return any(marker in raw for marker in _CODEX_JSONL_MARKERS)
    if source == 'agy':
        return b'PLANNER_RESPONSE' in raw or b'USER_SETTINGS_CHANGE' in raw
    if source == 'codebuddy':
        return b'rawUsage' in raw
    if source == 'omp':
        return any(marker in raw for marker in _OMP_JSONL_MARKERS)
    return True


def _extract_raw_timestamp(raw):
    if raw is None or b'"timestamp"' not in raw:
        return None
    match = _JSONL_TS_RE.search(raw)
    if match:
        if match.group(2) is not None:
            candidate = match.group(2).decode('utf-8', 'ignore')
            return candidate if stamp(candidate) is not None else None
        if match.group(3) is not None:
            text = match.group(3).decode('ascii', 'ignore')
            val = float(text) if '.' in text else int(text)
            return val if stamp(val) is not None else None
    try:
        row = json.loads(raw)
    except (ValueError, TypeError):
        return None
    if isinstance(row, dict):
        ts = row.get('timestamp')
        if ts is not None and stamp(ts) is not None:
            return ts
    return None


def stamp(value):
    if value is None:
        return None
    try:
        if isinstance(value, (int, float)):
            return float(value) / (1000 if value > 1e11 else 1)
        text = value if isinstance(value, str) else str(value)
        parsed = datetime.fromisoformat(text.replace('Z', '+00:00'))
        return parsed.timestamp() if parsed.tzinfo else None
    except (ValueError, TypeError, OverflowError):
        return None


def iso(value):
    return datetime.fromtimestamp(value, UTC).isoformat()


def number(value):
    return isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(value) and value >= 0


def read_json(path, default=None):
    try:
        return json.loads(Path(path).read_text(encoding='utf-8'))
    except FileNotFoundError:
        return default


def save_json(path, value):
    path = Path(path)
    path.parent.mkdir(parents=True, exist_ok=True, mode=0o700)
    fd, temporary = tempfile.mkstemp(dir=path.parent, prefix='.usage-')
    try:
        with os.fdopen(fd, 'w', encoding='utf-8') as stream:
            json.dump(value, stream, ensure_ascii=False, allow_nan=False, separators=(',', ':'))
        os.replace(temporary, path)
    finally:
        if os.path.exists(temporary):
            os.unlink(temporary)


@contextmanager
def lock(path):
    with open(path, 'a+b') as stream:
        if os.name == 'nt':
            import msvcrt
            stream.seek(0); stream.write(b'0'); stream.flush(); stream.seek(0)
            msvcrt.locking(stream.fileno(), msvcrt.LK_NBLCK, 1)
        else:
            import fcntl
            fcntl.flock(stream, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield


def event(identity, when, model, usage, *, included=False, native_cost=None, partial=False):
    values = {key: usage.get(key, 0) for key in TOKEN_KEYS}
    valid = all(number(v) for v in values.values())
    if included and valid:
        values['input'] -= values['cache_read'] + values['cache_write'] + values['cache_write_long']
        valid = values['input'] >= 0
    return {'id': str(identity), 'at': stamp(when), 'model': model or '', 'tokens': values,
            'partial': partial or not valid, 'native_cost': native_cost if number(native_cost) else None}


def incomplete(state, when=None):
    state.pop('counter_baseline', None)
    state['partial'] = True
    at = stamp(when)
    if at is None:
        state['partial_unknown'] = True
    else:
        state['partial_at'] = max(state.get('partial_at', at), at)


def codex_counter(value):
    if not isinstance(value, dict) or 'input_tokens' not in value or 'output_tokens' not in value:
        return None
    counts = [value.get(key, 0) for key in CODEX_COUNTER_KEYS]
    return counts if all(number(count) for count in counts) else None


def counter_key(counts):
    # Store exact numbers without imposing SQLite's signed 64-bit integer limit.
    return [str(int(count)) if count == int(count) else str(count) for count in counts]


def agy_model_notice(text):
    if not isinstance(text,str) or not text.startswith('<USER_REQUEST>\n') or '\n</USER_REQUEST>' not in text:
        return None
    tail = text.rsplit('\n</USER_REQUEST>',1)[1]
    found = None
    while tail.strip():
        tail = tail.lstrip()
        tag = next((t for t in ('ADDITIONAL_METADATA','USER_SETTINGS_CHANGE') if tail.startswith('<'+t+'>')), None)
        if not tag or '</'+tag+'>' not in tail:
            return None
        body, tail = tail[len(tag)+2:].split('</'+tag+'>',1)
        if tag == 'USER_SETTINGS_CHANGE':
            match = _AGY_MODEL_NOTICE_RE.fullmatch(body.strip())
            if match and match[1] != 'None':
                found = match[1]
    return found


def agy_billing_model(model):
    # Older ledgers may contain the display name from a native settings notice.
    gemini = _AGY_BILLING_MODEL_RE.fullmatch(model)
    if gemini:
        return 'gemini-' + '-'.join(x.lower() for x in gemini.groups() if x)
    return model


def droid_record(raw):
    when, _, entry = raw.partition('] INFO: ')
    kind, _, body = entry.partition(' | Context: ')
    if not when.startswith('[') or kind not in ('[Agent] Streaming result', '[Model-Router] Model transition'):
        return []
    when = when[1:]
    # Only retain the scalar fields needed for metering and pool attribution.
    row = json.loads(body); tags = row.get('tags') or {}
    sid, model = tags.get('sessionId'), tags.get('modelId')
    process = row.get('factory.process.instance_id')
    if kind == '[Model-Router] Model transition':
        sid = row.get('sessionId') or sid
        at = stamp(when)
        if row.get('slot') != 'main' or not sid or not process or at is None:
            return []
        # Factory offers Kimi K3 in Droid Core. A normal model selection does
        # not establish the billing pool; the 402 recovery switch does.
        core_model = None
        if (row.get('source') == 'detector_recovery' and row.get('reason') == 'overage_reactive_402'
                and row.get('modelId') == 'kimi-k3'):
            core_model = row['modelId']
        return [{'kind':'droid_route', 'process':process, 'sid':sid, 'at':at, 'core_model':core_model}]
    identity = row.get('upstreamResponseId') or row.get('upstreamRequestId') or f"{sid}:{row.get('factory.process.instance_id')}:{when}"
    written = row.get('cachedTokensWritten',0)
    ttl = row.get('cacheWriteTtl')
    item = event(identity,when,model,{'input':row.get('inputTokens'), 'output':row.get('outputTokens'),
        'cache_read':row.get('cacheReadInputTokens',0), 'cache_write':written if ttl != '1h' else 0,
        'cache_write_long':written if ttl == '1h' else 0})
    item.update(sid=sid, process=process, byok=tags.get('isByok') in (True,'true'), cache_ttl_unknown=bool(written and ttl not in ('5m','1h')),
                pool=row.get('usagePool'))
    return [item]


def codex_tier(value):
    if value in (None, '', 'default', 'standard'):
        return 'standard'
    if value in ('priority', 'fast'):
        return 'fast'
    return 'ultrafast' if value == 'ultrafast' else 'unknown'


def parse_usage_record(source, row, state, path, offset):
    """Return only scalar metering fields; never store conversation text."""
    if not isinstance(row, dict):
        return []
    kind = row.get('type')
    if source == 'codex':
        p = row.get('payload') or {}
        if kind == 'compacted' and p.get('compaction_response_id'):
            return [{'kind':'excluded', 'id':p['compaction_response_id'], 'at':stamp(row.get('timestamp'))}]
        if kind == 'session_meta':
            state['sid'] = p.get('id', path.stem)
            state['fork'] = bool(p.get('forked_from_id'))
        if kind == 'event_msg' and p.get('type') == 'thread_settings_applied':
            settings = p.get('thread_settings') or {}
            if 'service_tier' in settings:
                state['settings_tier'] = codex_tier(settings['service_tier'])
        if kind == 'turn_context':
            state['model'] = p.get('model') or ''
            # A change to thread settings during this turn applies to the next
            # turn's snapshot. A response's own tier can override this estimate.
            state['turn_tier'] = codex_tier(p.get('service_tier', state.get('settings_tier')))
        if kind == 'token_usage_record':
            state['per_request'] = True
            u = p.get('usage') or {}
            ident = p.get('response_id')
            if not ident:
                return []
        elif kind == 'event_msg' and p.get('type') == 'token_count' and not state.get('per_request'):
            info = p.get('info') or {}
            total = info.get('total_token_usage')
            if not isinstance(total, dict):
                return []
            previous = state.get('total')
            state['total'] = total
            # Legacy counters lack a request identity. Baseline conservatively;
            # never assign an inherited or pre-period total to the current cycle.
            if not previous:
                last = info.get('last_token_usage') or {}
                if all(total.get(k, 0) == last.get(k, 0) for k in ('input_tokens','cached_input_tokens','output_tokens')):
                    previous = {}
                else:
                    already_partial = state.get('partial')
                    incomplete(state, row.get('timestamp'))
                    if not already_partial and codex_counter(total) is not None:
                        state['counter_baseline'] = codex_counter(total)
                    return []
            if any(total.get(k, 0) < v for k, v in previous.items() if number(v)):
                incomplete(state, row.get('timestamp'))
                return []
            u = {k: v - previous.get(k, 0) for k, v in total.items() if number(v)}
            if not any(u.values()):
                return []
            ident = f"{state.get('sid',path.stem)}:{row.get('timestamp')}:{total.get('total_tokens')}"
        else:
            return []
        recorded_tier = p.get('service_tier')
        tier = codex_tier(recorded_tier if recorded_tier is not None else state.get('turn_tier'))
        return [{**event(ident, row.get('timestamp'), state.get('model'),
                      {'input': u.get('input_tokens'), 'output': u.get('output_tokens'),
                       'cache_read': u.get('cached_input_tokens', 0),
                       'cache_write': u.get('cache_write_input_tokens', 0)}, included=True,
                      partial=bool(u.get('cache_write_input_tokens'))),
                 'sid': p.get('thread_id') or state.get('sid', path.stem),
                 'tier':tier, 'tier_inferred':recorded_tier is None and tier != 'standard'}]
    if source == 'claude' and kind == 'assistant':
        msg = row.get('message') or {}; u = msg.get('usage') or {}
        if not u or not msg.get('id'):
            return []
        cache = u.get('cache_creation') or {}
        short = cache.get('ephemeral_5m_input_tokens', u.get('cache_creation_input_tokens', 0))
        long = cache.get('ephemeral_1h_input_tokens', 0)
        return [event(msg['id'], row.get('timestamp'), msg.get('model'),
                      {'input': u.get('input_tokens'), 'output': u.get('output_tokens'),
                       'cache_read': u.get('cache_read_input_tokens', 0),
                       'cache_write': short, 'cache_write_long': long})]
    if source == 'codebuddy':
        p = row.get('providerData') or {}; u = p.get('rawUsage') or {}
        ident = p.get('messageId')
        if not ident or not u:
            return []
        ident = f"{ident}:{p.get('stepSeq', '')}"
        return [event(ident, row.get('timestamp'), p.get('model'),
                      {'input': u.get('prompt_tokens'), 'output': u.get('completion_tokens'),
                       'cache_read': (u.get('prompt_tokens_details') or {}).get('cached_tokens', u.get('cached_tokens', 0)),
                       'cache_write': u.get('prompt_cache_write_tokens', 0)}, included=True,
                      partial=bool(u.get('prompt_cache_write_tokens')))]
    if source == 'agy' and kind == 'USER_INPUT' and row.get('status') == 'DONE':
        model = agy_model_notice(row.get('content'))
        if model:
            state['model'] = model
    if source == 'agy' and kind == 'PLANNER_RESPONSE':
        if row.get('status') != 'DONE' or 'input_tokens' not in row:
            return []
        sid = path.parents[2].name
        return [{**event(f"{sid}:{row.get('step_index',offset)}", row.get('created_at'), row.get('model') or state.get('model'),
                      {'input': row.get('input_tokens'), 'output': row.get('output_tokens'),
                       'cache_read': row.get('cache_read_tokens', 0)}), 'sid':sid}]
    if source == 'omp':
        if kind == 'session':
            if row.get('id'):
                state['sid'] = row['id']
            return []
        if kind == 'message':
            msg = row.get('message') or {}
            if msg.get('role') != 'assistant':
                return []
            u = msg.get('usage') or {}
            when = row.get('timestamp') or msg.get('timestamp')
            model = msg.get('model') or ''
            provider = msg.get('provider') or ''
        elif kind == 'model_usage':
            u = row.get('usage') or {}
            when = row.get('timestamp')
            model = row.get('model') or ''
            provider = row.get('provider') or ''
        else:
            return []
        if not isinstance(u, dict) or not any(number(u.get(k)) and u.get(k) > 0 for k in ('input', 'output', 'cacheRead', 'cacheWrite')):
            return []
        if provider and model and not model.startswith(provider + '/'):
            model = f"{provider}/{model}"
        # Forked OMP sessions verbatim-copy parent entries with identical id + timestamp.
        entry_id = row.get('id')
        ident = f"{kind}:{entry_id}:{when or ''}" if entry_id else f"{kind}:{state.get('sid', path.stem)}:{when or ''}:{offset}"
        cost_obj = u.get('cost')
        native_cost = cost_obj.get('total') if isinstance(cost_obj, dict) else None
        return [event(ident, when, model,
                      {'input': u.get('input', 0), 'output': u.get('output', 0),
                       'cache_read': u.get('cacheRead', 0), 'cache_write': u.get('cacheWrite', 0)},
                      native_cost=native_cost)]
    return []


def parse_record(source, row, state, path, offset):
    items = parse_usage_record(source, row, state, path, offset)
    if not isinstance(row, dict):
        return items
    if source == 'codex' and row.get('type') == 'token_usage_record' and items:
        items[0]['meter'] = 'request'
        state['pending_request'] = items[0]
    if source == 'codex' and row.get('type') == 'event_msg':
        payload = row.get('payload') or {}
        limits = payload.get('rate_limits') or {}
        if payload.get('type') == 'token_count':
            # The quota and cumulative-counter report can arrive after the
            # response. Use its observation time for a matched request so a
            # first-percentage checkpoint has exactly the same numerator.
            pending = state.get('pending_request')
            info = payload.get('info') or {}
            last = info.get('last_token_usage') or {}
            total = codex_counter(info.get('total_token_usage'))
            at = stamp(row.get('timestamp'))
            if total is not None and at is not None:
                items.append({'kind':'counter_checkpoint', 'sid':state.get('sid',path.stem),
                              'at':at, 'counts':total})
            if last or info.get('total_token_usage'):
                items.append({'kind':'counter_mode', 'id':state.get('sid',path.stem)})
            if pending:
                t = pending['tokens']
                if (last.get('input_tokens'),last.get('cached_input_tokens',0),last.get('output_tokens')) == (t['input']+t['cache_read'],t['cache_read'],t['output']):
                    pending = state.pop('pending_request')
                    items.append({**pending, 'price_at':pending['at'], 'at':stamp(row.get('timestamp')), 'reported':True})
            for name in ('primary', 'secondary'):
                bucket = limits.get(name) or {}
                if not number(bucket.get('used_percent')):
                    continue
                sid = state.get('sid', path.stem)
                items.append({'kind':'quota', 'id':f"{sid}:{row.get('timestamp')}:{limits.get('limit_id','codex')}:{name}",
                    'sid':sid, 'at':stamp(row.get('timestamp')), 'group':limits.get('limit_id') or 'codex',
                    'window':bucket.get('window_minutes'), 'end':stamp(bucket.get('resets_at')),
                    'used':bucket['used_percent'], 'plan':limits.get('plan_type')})
    for item in items:
        item.setdefault('sid', row.get('sessionId') or state.get('sid') or path.stem)
    return items


class Ownership:
    """Local move journals define execution intervals; file location does not."""
    def __init__(self, config):
        self.moves, self.files, self.gaps, self.identities = {}, {}, [], {}
        directory = config.get('transfer_dir')
        trash = config.get('trash_dir')
        if not directory:
            return
        try:
            with os.scandir(directory) as entries:
                op_paths = [
                    os.path.join(entry.path, 'operation.json')
                    for entry in entries
                    if entry.is_dir()
                ]
        except OSError:
            op_paths = []
        for path in op_paths:
            try:
                raw_op = Path(path).read_bytes()
            except OSError:
                continue
            if b'"moving"' not in raw_op or b'true' not in raw_op:
                continue
            op = json.loads(raw_op) or {}
            if not op.get('moving') or op.get('phase') not in ('complete','moved','retiring','retired'):
                continue
            at = stamp(op.get('created_ms'))
            if at is None:
                continue
            outgoing = op.get('phase') in ('moved','retiring','retired') and not op.get('incoming_digest')
            members = (op.get('plan') or {}).get('group', {}).get('members', [])
            for member in members:
                key = (member.get('source'), member.get('sid'))
                if all(key):
                    self.moves.setdefault(key, []).append((at, not outgoing))
            if not outgoing:
                continue
            for source in {m.get('source') for m in members} & {'codex','claude','grok','codebuddy','omp'}:
                manifest = Path(trash) / f"move-{op['id']}-{source}" / 'manifest.json' if trash else None
                saved = read_json(manifest, {}) if manifest else {}
                records = saved.get('files', [])
                if not records:
                    self.gaps.append((source, at))
                for record in records:
                    origin = Path(record.get('origin', ''))
                    if not (origin.suffix == '.jsonl' or source == 'grok' and origin.name == 'usage.json'):
                        continue
                    held = manifest.parent / 'files' / record['name']
                    file = held if record.get('in_trash') and held.exists() else origin
                    if file.is_file():
                        self.files.setdefault(source, []).append(file)
                        self.identities[(source,str(file))] = origin.stem
                    else:
                        self.gaps.append((source, at))
        for moves in self.moves.values():
            moves.sort()

    def contains(self, source, item):
        moves = self.moves.get((source, item.get('sid')), [])
        local = not moves or not moves[0][1]
        if item.get('at') is None:
            return local
        for at, incoming in moves:
            if at > item['at']:
                break
            local = incoming
        return local

    def incomplete_since(self, source, start):
        return any(s == source and (start is None or at >= start) for s, at in self.gaps)


class Ledger:
    def __init__(self, directory):
        # Preserve the old index, whose rows lack machine attribution and quotas.
        self.db = sqlite3.connect(directory / 'ledger-v2.sqlite')
        self.db.execute('pragma busy_timeout=5000')
        self.db.execute('pragma journal_mode=WAL')
        self.db.execute('pragma synchronous=NORMAL')
        self.db.execute('pragma temp_store=MEMORY')
        self.db.execute('pragma journal_size_limit=16777216')
        self.db.executescript('''
            create table if not exists events(source text, id text, at real, data text,
              primary key(source,id));
            create index if not exists events_time on events(source,at);
            create table if not exists files(source text,path text,device int,inode int,size int,
              mtime int,offset int,state text,primary key(source,path));
            create table if not exists quota_events(source text,id text,at real,data text,
              primary key(source,id));
            create index if not exists quota_time on quota_events(source,at);
            create table if not exists excluded_events(source text,id text,primary key(source,id));
            create table if not exists counter_sessions(source text,id text,primary key(source,id));
            create table if not exists counter_checkpoints(source text,sid text,at real,
              input text,cache_read text,cache_write text,output text,
              primary key(source,sid,input,cache_read,cache_write,output,at));
            create table if not exists parser_versions(source text primary key,version int);
            create table if not exists droid_routes(process text,sid text,at real,core_model text,
              primary key(process,sid,at));
            create table if not exists opencode_seen(path text,id text,time_updated int,data_len int,
              primary key(path,id));
        ''')
        self.bytes = 0
        self.changed = 0

    def put(self, source, item):
        if item.get('kind') == 'counter_checkpoint':
            self.db.execute('insert or ignore into counter_checkpoints values (?,?,?,?,?,?,?)',
                            (source,item['sid'],item['at'],*counter_key(item['counts'])))
            return
        if item.get('kind') == 'droid_route':
            self.db.execute('insert or replace into droid_routes values (?,?,?,?)',
                            (item['process'], item['sid'], item['at'], item['core_model']))
            return
        if item.get('kind') in ('excluded','counter_mode'):
            table = 'excluded_events' if item['kind'] == 'excluded' else 'counter_sessions'
            self.db.execute(f'insert or ignore into {table} values (?,?)', (source,item['id']))
            return
        table = 'quota_events' if item.get('kind') == 'quota' else 'events'
        self.db.execute(f'insert or replace into {table} values (?,?,?,?)',
                        (source, item['id'], item['at'], json.dumps(item, separators=(',', ':'))))

    def droid_routes_map(self):
        routes = {}
        for process, sid, at, core_model in self.db.execute(
                'select process,sid,at,core_model from droid_routes where at is not null order by process,sid,at'):
            entry = routes.get((process, sid))
            if entry is None:
                routes[(process, sid)] = ([at], [core_model])
            else:
                entry[0].append(at)
                entry[1].append(core_model)
        return routes

    def droid_pool(self, item, routes=None):
        pool = item.get('pool')
        if pool or item['model'] != 'kimi-k3' or not item.get('process') or not item.get('sid'):
            return pool
        if routes is not None:
            at = item.get('at')
            if at is None:
                return None
            entry = routes.get((item['process'], item['sid']))
            if not entry:
                return None
            times, models = entry
            idx = bisect_right(times, at) - 1
            return 'core' if idx >= 0 and models[idx] == item['model'] else None
        # Requests and routing transitions can straddle a log rotation.
        route = self.db.execute(
            'select core_model from droid_routes where process=? and sid=? and at<=? order by at desc limit 1',
            (item['process'], item['sid'], item['at'])).fetchone()
        return 'core' if route and route[0] == item['model'] else None

    def known_codex_baseline(self, state):
        counts = state.get('counter_baseline')
        if counts is None or state.get('partial_unknown') or state.get('partial_at') is None:
            return False
        # A resumed/rewound file may repeat a checkpoint already present in a
        # retained file. The same SID and all billing counters must match an
        # earlier observation; the new file's own first sample is not proof.
        return self.db.execute('''select 1 from counter_checkpoints where source='codex'
            and sid=? and input=? and cache_read=? and cache_write=? and output=? and at<? limit 1''',
            (state.get('sid'),*counter_key(counts),state['partial_at'])).fetchone() is not None

    def file(self, source, path, kind='jsonl', rebuild=False, sid=None, stat=None, previous=_UNSET):
        path_key = os.fspath(path)
        if stat is None:
            stat = os.stat(path_key)
        if previous is _UNSET:
            previous = self.db.execute('select device,inode,size,mtime,offset,state from files where source=? and path=?',
                                       (source, path_key)).fetchone()
        if (not rebuild and previous and previous[0] == stat.st_dev and previous[1] == stat.st_ino
                and previous[2] == stat.st_size and previous[3] == stat.st_mtime_ns):
            return None
        meta = (stat.st_dev, stat.st_ino, stat.st_size, stat.st_mtime_ns)
        path_obj = path if isinstance(path, Path) else Path(path_key)
        state, offset = ({'sid':sid} if sid else {}), 0
        if kind in ('jsonl','droid_log') and not rebuild and previous and previous[0] == meta[0] and previous[1] == meta[1] and stat.st_size > previous[2]:
            offset, state = previous[4], json.loads(previous[5])
        self.changed += 1
        if kind == 'droid_log':
            first_at = state.get('first_at')
            first_prefix = (datetime.fromtimestamp(first_at, UTC).strftime('%Y-%m-%dT%H:%M:%S').encode('ascii')
                            if first_at is not None else None)
            first_exact_sec = first_at is not None and first_at == int(first_at)
            last_raw = None
            prev_raw = None

            def flush_last_at():
                nonlocal last_raw, prev_raw
                for candidate in (last_raw, prev_raw):
                    if candidate is None:
                        continue
                    end = candidate.find(b']', 1, 45)
                    if end <= 1:
                        continue
                    try:
                        resolved = stamp(candidate[1:end].decode('utf-8'))
                    except UnicodeDecodeError:
                        resolved = None
                    if resolved is not None:
                        state['last_at'] = iso(resolved)
                        break
                last_raw = None
                prev_raw = None

            bytes_read = 0
            info_bracket = _DROID_INFO_BRACKET
            streaming_marker = _DROID_STREAMING_MARKER
            router_marker = _DROID_ROUTER_MARKER
            with open(path_key, 'rb') as stream:
                if offset:
                    stream.seek(offset)
                for raw in stream:
                    raw_len = len(raw)
                    bytes_read += raw_len
                    if not raw.endswith(b'\n'):
                        break
                    if raw[0] == 91:  # '['
                        end = raw.find(b']', 20, 45)
                        if (end != -1 and raw[5] == 45 and raw[8] == 45
                                and raw[11] in (84, 32) and raw[14] == 58 and raw[17] == 58):
                            prev_raw = last_raw
                            last_raw = raw
                            if first_at is None:
                                try:
                                    logged_at = stamp(raw[1:end].decode('utf-8'))
                                except UnicodeDecodeError:
                                    logged_at = None
                                if logged_at is not None:
                                    first_at = logged_at
                                    state['first_at'] = first_at
                                    first_prefix = datetime.fromtimestamp(first_at, UTC).strftime('%Y-%m-%dT%H:%M:%S').encode('ascii')
                                    first_exact_sec = first_at == int(first_at)
                            elif not (raw[11] == 84 and (raw[end - 1] == 90 or raw[end - 6:end] == b'+00:00')
                                      and (raw[1:20] >= first_prefix if first_exact_sec else raw[1:20] > first_prefix)):
                                try:
                                    logged_at = stamp(raw[1:end].decode('utf-8'))
                                except UnicodeDecodeError:
                                    logged_at = None
                                if logged_at is not None and logged_at < first_at:
                                    first_at = logged_at
                                    state['first_at'] = first_at
                                    first_prefix = datetime.fromtimestamp(first_at, UTC).strftime('%Y-%m-%dT%H:%M:%S').encode('ascii')
                                    first_exact_sec = first_at == int(first_at)
                        else:
                            end = raw.find(b']', 1, 45)
                            if end > 1:
                                try:
                                    logged_at = stamp(raw[1:end].decode('utf-8'))
                                except UnicodeDecodeError:
                                    logged_at = None
                                if logged_at is not None:
                                    prev_raw = last_raw
                                    last_raw = raw
                                    if first_at is None or logged_at < first_at:
                                        first_at = logged_at
                                        state['first_at'] = first_at
                                        first_prefix = datetime.fromtimestamp(first_at, UTC).strftime('%Y-%m-%dT%H:%M:%S').encode('ascii')
                                        first_exact_sec = first_at == int(first_at)
                    if info_bracket in raw and (streaming_marker in raw or router_marker in raw):
                        try:
                            for item in droid_record(raw.decode('utf-8')):
                                self.put(source, item)
                        except (ValueError, TypeError, AttributeError):
                            flush_last_at()
                            incomplete(state, state.get('last_at'))
                    offset += raw_len
            self.bytes += bytes_read
            flush_last_at()
        elif kind == 'jsonl':
            bytes_read = 0
            last_skipped_raw = None

            def flush_skipped_ts():
                nonlocal last_skipped_raw
                if last_skipped_raw is not None:
                    ts_val = _extract_raw_timestamp(last_skipped_raw)
                    if ts_val is not None:
                        state['last_at'] = ts_val
                    last_skipped_raw = None

            with open(path_key, 'rb') as stream:
                if offset:
                    stream.seek(offset)
                for raw in stream:
                    raw_len = len(raw)
                    bytes_read += raw_len
                    if not raw.endswith(b'\n'):
                        break
                    if (raw.startswith(b'{') and (raw.endswith(b'}\n') or raw.endswith(b'}\r\n'))
                            and not _jsonl_might_match(source, raw)):
                        if b'"timestamp"' in raw:
                            last_skipped_raw = raw
                        offset += raw_len
                        continue
                    try:
                        row = json.loads(raw)
                        if isinstance(row, dict):
                            ts = row.get('timestamp')
                            if ts is not None and stamp(ts) is not None:
                                state['last_at'] = ts
                                last_skipped_raw = None
                        for item in parse_record(source, row, state, path_obj, offset):
                            self.put(source, item)
                    except (ValueError, TypeError, AttributeError):
                        flush_skipped_ts()
                        incomplete(state, state.get('last_at'))
                    offset += raw_len
            flush_skipped_ts()
            self.bytes += bytes_read
        elif source == 'grok':
            value = read_json(path_obj); self.bytes += stat.st_size
            for turn in value.get('turns', []):
                for model, u in (turn.get('modelUsage') or {}).items():
                    ident = f"{value.get('sessionId',path_obj.parent.name)}:{turn.get('turnNumber')}:{model}"
                    self.put(source, {**event(ident, turn.get('endedAt'), model,
                        {'input': u.get('inputTokens'), 'output': u.get('outputTokens'),
                         'cache_read': u.get('cachedReadTokens', 0), 'cache_write': u.get('cacheCreationTokens', 0)},
                        included=True, native_cost=u['costUsdTicks'] / 1e10 if number(u.get('costUsdTicks')) else None,
                        partial=bool(turn.get('usageIsIncomplete') or turn.get('costIsPartial'))),
                        'sid':value.get('sessionId',path_obj.parent.name)})
        state_json = json.dumps(state, separators=(',', ':'))
        self.db.execute('insert or replace into files values(?,?,?,?,?,?,?,?)',
                        (source, path_key, *meta, offset, state_json))
        return (*meta, offset, state_json)

    def opencode(self, path, rebuild=False):
        def metadata(p):
            try:
                s=p.stat(); return [s.st_dev, s.st_ino, s.st_size, s.st_mtime_ns]
            except FileNotFoundError:
                return None
        path_key = str(path)
        signature = [metadata(path), metadata(Path(path_key + '-wal'))]
        previous = self.db.execute('select state from files where source=? and path=?', ('opencode', path_key)).fetchone()
        if not rebuild and previous and json.loads(previous[0]).get('database') == signature:
            return
        con = sqlite3.connect(path.resolve().as_uri() + '?mode=ro', uri=True)
        try:
            seen = {} if rebuild else {
                ident: (updated, dlen)
                for ident, updated, dlen in self.db.execute(
                    'select id,time_updated,data_len from opencode_seen where path=?', (path_key,))
            }
            if rebuild:
                self.db.execute('delete from opencode_seen where path=?', (path_key,))

            def ingest(ident, when, raw):
                row = json.loads(raw); u = row.get('tokens') or {}
                if not u or not (row.get('time') or {}).get('completed'):
                    return
                model = row.get('model') or {}
                self.put('opencode', event(ident, when, model.get('id'),
                    {'input': u.get('input'), 'output': u.get('output'),
                     'cache_read': (u.get('cache') or {}).get('read', 0),
                     'cache_write': (u.get('cache') or {}).get('write', 0)},
                    native_cost=row.get('cost'), partial=bool((u.get('cache') or {}).get('write'))))
                self.bytes += len(raw)

            seen_updates = []
            if not seen:
                # Initial load or rebuild: read all assistant messages in one pass.
                for ident, sid, when, updated, raw in con.execute(
                        "select id,session_id,time_created,time_updated,data from session_message where type='assistant'"):
                    ingest(ident, when, raw)
                    seen_updates.append((path_key, ident, updated, len(raw) if raw is not None else -1))
            else:
                # time_updated is indexed by the native database only in some releases.
                # Reading scalar metadata (id, time_updated, length(data)) skips transferring
                # and parsing unchanged JSON blobs while still detecting revisions.
                changed_ids = []
                total_rows = 0
                for ident, updated, dlen in con.execute(
                        "select id,time_updated,coalesce(length(data),-1) from session_message where type='assistant'"):
                    total_rows += 1
                    if seen.get(ident) != (updated, dlen):
                        changed_ids.append(ident)
                if changed_ids:
                    if len(changed_ids) * 2 >= total_rows and total_rows > 500:
                        changed_set = set(changed_ids)
                        for ident, sid, when, updated, raw in con.execute(
                                "select id,session_id,time_created,time_updated,data from session_message where type='assistant'"):
                            if ident in changed_set:
                                ingest(ident, when, raw)
                                seen_updates.append((path_key, ident, updated, len(raw) if raw is not None else -1))
                    else:
                        for i in range(0, len(changed_ids), 500):
                            batch = changed_ids[i:i + 500]
                            placeholders = ','.join('?' * len(batch))
                            for ident, sid, when, updated, raw in con.execute(
                                    f"select id,session_id,time_created,time_updated,data from session_message where type='assistant' and id in ({placeholders})",
                                    batch):
                                ingest(ident, when, raw)
                                seen_updates.append((path_key, ident, updated, len(raw) if raw is not None else -1))
            if seen_updates:
                self.db.executemany('insert or replace into opencode_seen values(?,?,?,?)', seen_updates)
            self.db.execute('insert or replace into files values(?,?,?,?,?,?,?,?)',
                            ('opencode', path_key, 0, 0, 0, 0, 0, json.dumps({'database': signature}, separators=(',', ':'))))
        finally:
            con.close()

    def kiro(self, metadata_path, rebuild=False, metadata_stat=None, previous=_UNSET):
        root = metadata_path.parent
        main = root/'messages.jsonl'
        try:
            main_stat = os.stat(main)
        except OSError:
            return
        if not stat_mod.S_ISREG(main_stat.st_mode):
            return
        if metadata_stat is None:
            metadata_stat = metadata_path.stat()
        child_entries = []
        sub_dir = root / 'sub-executions'
        try:
            with os.scandir(sub_dir) as entries:
                for entry in entries:
                    if entry.name.endswith('.jsonl'):
                        try:
                            if entry.is_file():
                                child_entries.append((entry.path, Path(entry.path), entry.stat()))
                        except OSError:
                            continue
        except OSError:
            pass
        child_entries.sort(key=lambda item: item[0])
        children = {p.stem: p for _, p, _ in child_entries}
        signature = [
            ['session.json', metadata_stat.st_dev, metadata_stat.st_ino, metadata_stat.st_size, metadata_stat.st_mtime_ns],
            ['messages.jsonl', main_stat.st_dev, main_stat.st_ino, main_stat.st_size, main_stat.st_mtime_ns],
        ]
        for _, child_path, st in child_entries:
            signature.append([f'sub-executions/{child_path.name}', st.st_dev, st.st_ino, st.st_size, st.st_mtime_ns])
        main_key = str(main)
        if previous is _UNSET:
            row = self.db.execute("select state from files where source='kiro' and path=?", (main_key,)).fetchone()
            previous = row[0] if row else None
        if not rebuild and previous and json.loads(previous).get('files') == signature:
            return
        raw = metadata_path.read_bytes()
        self.bytes += len(raw)
        metadata = json.loads(raw)
        if metadata.get('dataModelVersion') != 1 or metadata.get('id') != root.name:
            return

        def read_rows(path):
            if path is None:
                return
            with path.open('rb') as stream:
                for raw in stream:
                    self.bytes += len(raw)
                    if not raw.endswith(b'\n'):
                        break
                    row = json.loads(raw)
                    if isinstance(row, dict):
                        yield row

        for item in metered_turns(metadata, read_rows(main), lambda child: read_rows(children.get(child)), stamp, number):
            self.put('kiro', item)
        self.changed += 1
        state_json = json.dumps({'files': signature}, separators=(',', ':'))
        self.db.execute('insert or replace into files values(?,?,?,?,?,?,?,?)',
                        ('kiro', main_key, 0, 0, 0, 0, 0, state_json))
        return state_json


def _scan_jsonl_recursive(root, exclude_omp=False):
    stack = [os.fspath(root)]
    while stack:
        current = stack.pop()
        try:
            with os.scandir(current) as entries:
                for entry in entries:
                    try:
                        if entry.is_dir(follow_symlinks=False):
                            stack.append(entry.path)
                        elif entry.name.endswith('.jsonl'):
                            if exclude_omp and (entry.name.startswith('.') or entry.name == 'changes.jsonl'):
                                continue
                            if entry.is_file():
                                yield entry.path, entry.stat()
                    except OSError:
                        continue
        except OSError:
            continue


def _scan_droid_logs(root):
    logs_dir = Path(root).parent / 'logs'
    try:
        with os.scandir(logs_dir) as entries:
            for entry in entries:
                if entry.name.startswith('droid-log-single.log'):
                    try:
                        if entry.is_file():
                            yield entry.path, entry.stat()
                    except OSError:
                        continue
    except OSError:
        return


def _scan_agy(root):
    brain_dir = Path(root) / 'brain'
    try:
        with os.scandir(brain_dir) as entries:
            for entry in entries:
                try:
                    if not entry.is_dir():
                        continue
                    target = os.path.join(entry.path, '.system_generated', 'logs', 'transcript_full.jsonl')
                    st = os.stat(target)
                    if stat_mod.S_ISREG(st.st_mode):
                        yield target, st
                except OSError:
                    continue
    except OSError:
        return


def _scan_two_level_file(root, filename):
    try:
        with os.scandir(root) as l1:
            for d1 in l1:
                try:
                    if not d1.is_dir():
                        continue
                    with os.scandir(d1.path) as l2:
                        for d2 in l2:
                            try:
                                if not d2.is_dir():
                                    continue
                                target = os.path.join(d2.path, filename)
                                st = os.stat(target)
                                if stat_mod.S_ISREG(st.st_mode):
                                    yield target, st
                            except OSError:
                                continue
                except OSError:
                    continue
    except OSError:
        return


def _discover_with_stat(root, source):
    if source == 'droid':
        return _scan_droid_logs(root)
    if source == 'omp':
        return _scan_jsonl_recursive(root, exclude_omp=True)
    if source == 'agy':
        return _scan_agy(root)
    if source == 'grok':
        return _scan_two_level_file(root, 'usage.json')
    return _scan_jsonl_recursive(root, exclude_omp=False)


def discover(root, source):
    return (Path(path) for path, _ in _discover_with_stat(root, source))


def collect(ledger, config, agent='all', rebuild=False, ownership=None, verbose=False):
    result = {}
    for source, root in config.get('roots', {}).items():
        if source not in SOURCES or not root or agent not in ('all', source):
            continue
        try:
            version = {'codex': 3, 'agy': 2, 'droid': 3}.get(source, 1)
            stored = ledger.db.execute('select version from parser_versions where source=?',(source,)).fetchone()
            stored_version = stored[0] if stored else None
            refresh_parser = rebuild or (stored_version if stored_version is not None else 1) != version
            if source == 'droid' and refresh_parser:
                ledger.db.execute("delete from files where source='droid' and path like '%.settings.json'")
            path = Path(root)
            if not path.exists():
                raise FileNotFoundError()
            if source == 'kiro':
                cached_kiro = dict(ledger.db.execute("select path,state from files where source='kiro'"))
                for meta_str, meta_stat in sorted(_scan_two_level_file(path, 'session.json'), key=lambda pair: pair[0]):
                    metadata = Path(meta_str)
                    main_key = str(metadata.parent / 'messages.jsonl')
                    updated = ledger.kiro(metadata, refresh_parser, metadata_stat=meta_stat, previous=cached_kiro.get(main_key))
                    if updated is not None:
                        cached_kiro[main_key] = updated
            elif source == 'opencode':
                ledger.opencode(path, rebuild)
            else:
                cached_files = {
                    row[0]: row[1:]
                    for row in ledger.db.execute(
                        'select path,device,inode,size,mtime,offset,state from files where source=?', (source,))
                }
                file_kind = 'droid_log' if source == 'droid' else 'json' if source == 'grok' else 'jsonl'
                for item_key, st in _discover_with_stat(path, source):
                    updated = ledger.file(source, item_key, file_kind, refresh_parser, stat=st, previous=cached_files.get(item_key))
                    if updated is not None:
                        cached_files[item_key] = updated
                if source == 'codex' and config.get('codex_archive'):
                    for item_key, st in _scan_jsonl_recursive(config['codex_archive']):
                        updated = ledger.file(source, item_key, rebuild=refresh_parser, stat=st, previous=cached_files.get(item_key))
                        if updated is not None:
                            cached_files[item_key] = updated
                for item in (ownership.files.get(source, []) if ownership else []):
                    key = str(item)
                    updated = ledger.file(source, item, 'json' if source == 'grok' else 'jsonl', refresh_parser,
                                          sid=ownership.identities.get((source, key)), previous=cached_files.get(key))
                    if updated is not None:
                        cached_files[key] = updated
            if stored_version != version:
                ledger.db.execute('insert or replace into parser_versions values (?,?)', (source, version))
            if ledger.db.in_transaction:
                ledger.db.commit()
            result[source] = {'captured_at': iso(time.time())}
        except (OSError, ValueError, sqlite3.Error, TypeError, AttributeError):
            ledger.db.rollback()
            if verbose:
                traceback.print_exc(file=sys.stderr)
            result[source] = {'error': '采集失败，保留上次结果'}
    return result


@lru_cache(maxsize=256)
def _price_bound_stamp(value):
    return stamp(value)


def _compile_rates(rates):
    if not rates:
        return None
    return {key: val for key, val in rates.items() if number(val)}


def _compile_entries(entries):
    if isinstance(entries, dict):
        entries = [entries]
    compiled = []
    for price in reversed(entries):
        until_raw = price.get('until')
        from_raw = price.get('from')
        threshold = price.get('threshold')
        compiled.append((
            _price_bound_stamp(until_raw) if until_raw else None,
            _price_bound_stamp(from_raw) if from_raw else None,
            threshold,
            _compile_rates(price),
            _compile_rates(price.get('long')) if threshold is not None else None,
        ))
    return tuple(compiled)


class _PreparedPrices:
    __slots__ = ('aliases', 'models', 'tiers')

    def __init__(self, prices):
        self.aliases = prices.get('aliases') or {}
        self.models = {name: _compile_entries(entries) for name, entries in (prices.get('models') or {}).items()}
        self.tiers = {
            tier: {name: _compile_entries(entries) for name, entries in (tier_models or {}).items()}
            for tier, tier_models in (prices.get('tiers') or {}).items()
        }


def prepare_prices(prices):
    return prices if isinstance(prices, _PreparedPrices) else _PreparedPrices(prices)


def _eval_compiled_rates(rates, tokens):
    if rates is None:
        return None
    total = 0.0
    for key, value in tokens.items():
        if value:
            rate = rates.get(key)
            if rate is None:
                return None
            total += value * rate
    return total / 1e6


def _price_pair_prepared(prepared, model, tokens, now, aggregate=False, tier='standard'):
    canonical = prepared.aliases.get(model, model)
    models = prepared.models if tier == 'standard' else prepared.tiers.get(tier)
    if not models:
        return None, None
    entries = models.get(canonical)
    if not entries:
        return None, None
    for until_ts, from_ts, threshold, base_rates, long_rates in entries:
        if until_ts is not None and now >= until_ts:
            continue
        if from_ts is not None and now < from_ts:
            continue
        if threshold is not None:
            context = (tokens.get('input', 0) + tokens.get('cache_read', 0)
                       + tokens.get('cache_write', 0) + tokens.get('cache_write_long', 0))
            if context > threshold:
                if aggregate:
                    return None, None
                cost = _eval_compiled_rates(long_rates, tokens)
                if cost is None:
                    return None, None
                return cost, _eval_compiled_rates(base_rates, tokens)
        cost = _eval_compiled_rates(base_rates, tokens)
        return cost, cost
    return None, None


def model_price(model, tokens, prices, now, aggregate=False, long_context=True, tier='standard'):
    if isinstance(prices, _PreparedPrices):
        canonical = prices.aliases.get(model, model)
        models = prices.models if tier == 'standard' else prices.tiers.get(tier)
        if not models:
            return None
        entries = models.get(canonical)
        if not entries:
            return None
        for until_ts, from_ts, threshold, base_rates, long_rates in entries:
            if until_ts is not None and now >= until_ts:
                continue
            if from_ts is not None and now < from_ts:
                continue
            if threshold is not None:
                context = (tokens.get('input', 0) + tokens.get('cache_read', 0)
                           + tokens.get('cache_write', 0) + tokens.get('cache_write_long', 0))
                if context > threshold:
                    if aggregate:
                        return None
                    rates = long_rates if long_context else base_rates
                else:
                    rates = base_rates
            else:
                rates = base_rates
            return _eval_compiled_rates(rates, tokens)
        return None
    canonical = prices.get('aliases', {}).get(model, model)
    models = prices.get('models', {}) if tier == 'standard' else prices.get('tiers', {}).get(tier, {})
    entries = models.get(canonical, [])
    if isinstance(entries, dict):
        entries = [entries]
    for price in reversed(entries):
        until_raw = price.get('until')
        if until_raw and now >= _price_bound_stamp(until_raw):
            continue
        from_raw = price.get('from')
        if from_raw and now < _price_bound_stamp(from_raw):
            continue
        threshold = price.get('threshold')
        if threshold is not None:
            context = (tokens.get('input', 0) + tokens.get('cache_read', 0)
                       + tokens.get('cache_write', 0) + tokens.get('cache_write_long', 0))
            # A turn may contain several short requests. Its sum cannot establish
            # that any individual request crossed the long-context price threshold.
            if aggregate and context > threshold:
                return None
            rates = price.get('long') if long_context and context > threshold else price
        else:
            rates = price
        if not rates:
            return None
        total = 0.0
        for key, value in tokens.items():
            if value:
                rate = rates.get(key)
                rt = type(rate)
                if not ((rt is int or (rt is float and math.isfinite(rate))) and rate >= 0):
                    return None
                total += value * rate
        return total / 1e6
    return None


def group_matches(source, bucket, model, item=None):
    if not model:
        return None
    group = str(bucket.get('group', '')).lower()
    if source == 'agy':
        if group in ('gemini models', 'gemini'):
            return model.startswith('gemini-')
        if group in ('claude and gpt models', 'claude/gpt'):
            return model.startswith(('claude-', 'gpt-'))
        return None
    if source == 'codex':
        if group == 'codex' or str(bucket.get('id', '')).startswith('codex:'):
            return True
        return None
    if source == 'droid':
        pool = str((item or {}).get('pool') or '').lower()
        if pool in ('standard','core','extra'):
            return pool == group
        # Closed models cannot overflow into the open-weight Core pool.
        if model.startswith(('claude-','gpt-','gemini-')):
            return group == 'standard'
        return None
    return True


def bounds(bucket, captured, overrides):
    end = stamp(bucket.get('resets_at'))
    override = overrides.get(str(bucket.get('id')), {})
    start = stamp(override.get('start')) if stamp(override.get('reset')) == end else None
    window = bucket.get('window')
    minutes = {'five_hour': 300, '5h': 300, 'weekly': 10080, 'seven_day': 10080, '7d': 10080}.get(window, window)
    if start is None and end and number(minutes):
        start = end - minutes * 60
    if start is None and window == 'monthly':
        # A reset date alone does not establish the provider's billing-cycle start.
        start = stamp(bucket.get('starts_at'))
    return start, end


def codex_sampling(ledger, ownership, bucket, start, end, until, used):
    points = []
    if start is not None and end is not None:
        for raw, in ledger.db.execute('select data from quota_events where source=? and at>=? and at<=? order by at', ('codex',start,until)):
            q = json.loads(raw)
            if q.get('end') is None or abs(q['end']-end)>20 or q.get('window') != bucket.get('window'):
                continue
            if q.get('group') != (bucket.get('group') or 'codex') or not ownership.contains('codex',q):
                continue
            points.append(q)
    # Never let a delayed lower percentage re-open a consumed quota window.
    full = next((q for q in points if q['used'] >= 100), None)
    cutoff = full['at'] if full else until
    if full:
        point = full
    elif points:
        peak = max(q['used'] for q in points)
        point = next(q for q in points if q['used'] == peak)
    else:
        point = None
    if point and point['used'] > 0:
        observed = min(100,point['used'])
        if used is not None and used < observed:
            return cutoff, None, '当前账号读数低于历史采样，需确认重置后的周期起点'
        rounded = 0 < observed < 100 and float(observed).is_integer()
        if rounded and not any(q['at'] < point['at'] and q['used'] < observed for q in points):
            return cutoff, None, '缺少同周期额度跳档记录，暂不估算'
        return cutoff, {'at':iso(point['at']), 'observed_percent':observed,
                        'percent':observed-.5 if rounded else observed, 'rounded':rounded}, None
    # Fractional official readings can be matched directly to their capture time.
    if used and not float(used).is_integer():
        return cutoff, {'at':iso(until),'observed_percent':used,'percent':used,'rounded':False}, None
    return cutoff, None, '已用 0%，暂不估算' if used == 0 else '缺少同周期额度跳档记录，暂不估算'


def load_prices(config, refresh=False):
    custom = (read_json(config['prices'], {}) if config.get('prices') else {}) or {}
    default = read_json(config['default_prices'], {}) if config.get('default_prices') else {}
    if not default:
        return custom
    if isinstance(config.get('price_sync'), dict):
        return synced_prices(config, default, custom, save_json, refresh)
    result = {**default, **custom}
    result['models'] = dict(default.get('models', {}))
    for model, rates in custom.get('models', {}).items():
        base = result['models'].get(model, {})
        result['models'][model] = {**base, **rates} if isinstance(base,dict) and isinstance(rates,dict) else rates
    result['aliases'] = {**default.get('aliases',{}), **custom.get('aliases',{})}
    result['tiers'] = {**default.get('tiers',{}), **custom.get('tiers',{})}
    if custom.get('version') and custom.get('version') != default.get('version'):
        result['version'] = f"{default.get('version')} / 配置 {custom.get('version')}"
    return result


def kiro_summary(ledger, bucket, quota, windows, prices, status, now, single_bucket):
    prepared = prepare_prices(prices)
    captured = stamp(quota.get('captured_at'))
    start, end = bounds(bucket, captured, windows)
    if start is None and end is not None and bucket.get('window') == 'monthly':
        reset = datetime.fromtimestamp(end, UTC)
        # These subscription cycles reset at the first day of the month UTC.
        # An irregular reset requires an explicit start or a native start field.
        if reset == reset.replace(day=1,hour=0,minute=0,second=0,microsecond=0):
            start = datetime.fromtimestamp(end - 1, UTC).replace(day=1,hour=0,minute=0,second=0).timestamp()
    until = min(now, captured) if captured else now
    sample_credits, unknown = 0, 0
    by_model = {}
    if single_bucket and start is not None and end is not None and start <= until:
        items = ledger.db.execute("select data from events where source='kiro' and at>=? and at<? and at<=?",
                                  (start, end, until))
        for raw, in items:
            item = json.loads(raw)
            components = [model_price(p['model'], p['tokens'], prepared, now, aggregate=True)
                          if p is not None else None for p in item['parts']]
            if any(cost is None for cost in components):
                unknown += 1
                continue
            sample_credits += item['credits']
            for part, cost in zip(item['parts'], components):
                model = part['model']
                total = by_model.setdefault(model, {'model':model, 'api_usd':0})
                total['api_usd'] += cost * CACHE_FACTOR
    amount = sum(p['api_usd'] for p in by_model.values()) if sample_credits else None
    used, limit = bucket.get('used'), bucket.get('limit')
    used_percent = 100 * used / limit if number(used) and number(limit) and 0 < limit and used <= limit else None
    notes = [f'Kiro 原生会话样本。输入按上下文占用或子任务可见记录估算，输出按生成内容估算。'
             f'API 标价总额乘 {CACHE_FACTOR:g}，参考 Claude Code 的 Opus 5.5 缓存计费。']
    if amount is not None:
        notes.append(f'已计价样本扣点 {sample_credits:,.2f} Credits'
                     + (f'，账号已用 {used:,.2f} Credits' if number(used) else ''))
    if unknown:
        notes.append(f'{unknown} 个回合缺少模型、价目或计量，未纳入样本金额和扣点。')
    reason = status.get('error')
    if not reason and not single_bucket:
        reason = '无法确认会话样本所属额度组'
    if not reason and (start is None or end is None):
        reason = '缺少周期边界，请设置本周期起点'
    if not reason and (quota.get('error') or not captured or now - captured > 900):
        reason = '官方额度已过期或查询失败'
    if not reason and (end <= now or start > until):
        reason = '缺少本期有效额度快照'
    if not reason and amount is None:
        reason = '本周期没有可配对扣点的 Kiro 计价样本'
    if not reason and (not number(used) or not number(limit) or not limit or bucket.get('unit') != 'Credits'):
        reason = '缺少账号已用 Credits 或套餐上限'
    if not reason and (sample_credits > used + .01 or sample_credits > limit + .01):
        reason = '样本扣点与本期账号额度不匹配，暂不外推'
    estimate = amount / sample_credits * limit if not reason else None
    return {'source':'kiro', 'id':bucket.get('id'), 'group':bucket.get('group'),
            'window':bucket.get('window'), 'start':iso(start) if start is not None else None,
            'end':iso(end) if end is not None else None, 'quota_at':quota.get('captured_at'),
            'cost_until':iso(until), 'api_usd':amount, 'equivalent_usd':estimate,
            'used_percent':used_percent,
            'sample_credits':sample_credits, 'credit_limit':limit, 'approximate':True,
            'notes':notes, 'models':list(by_model.values()), 'unpriced':unknown,
            'reason':reason, 'local_sample':True}


def summarize(ledger, config, settings, prices, statuses, now, ownership=None):
    ownership = ownership or Ownership(config)
    prepared = prepare_prices(prices)
    aliases = prepared.aliases
    rows = []
    counter_sessions = {sid for sid, in ledger.db.execute('select id from counter_sessions where source=?', ('codex',))}
    for source in config.get('roots', {}):
        if source not in SOURCES:
            continue
        quota = read_json(Path(config['quota_dir']) / f'{source}.json', {}) or {}
        captured = stamp(quota.get('captured_at'))
        buckets = [b for b in quota.get('buckets', []) if b.get('window') is not None]
        fallback = not buckets
        if fallback:
            buckets = [{'id': 'calendar', 'group': '', 'window': 'calendar',
                        'starts_at': datetime.fromtimestamp(now, UTC).replace(day=1,hour=0,minute=0,second=0,microsecond=0).isoformat()}]
        source_settings = settings.get('sources', {}).get(source, {})
        state = statuses.get(source, {})
        if source == 'kiro':
            rows.extend(kiro_summary(ledger, bucket, quota, source_settings.get('windows', {}),
                                     prepared, state, now, len(buckets) == 1) for bucket in buckets)
            continue
        file_states = [json.loads(x[0]) for x in ledger.db.execute(
            'select state from files where source=?', (source,))]
        partial_states = [
            s for s in file_states
            if s.get('partial')
            and not (source == 'codex' and ledger.known_codex_baseline(s))
            and ownership.contains(source, {'sid': s.get('sid'), 'at': s.get('partial_at')})
        ]
        log_start = min((s['first_at'] for s in file_states if s.get('first_at') is not None), default=None)
        droid_routes = ledger.droid_routes_map() if source == 'droid' and not fallback else None
        multiple = source == 'codex' and len({b.get('group') for b in buckets}) > 1
        windows_overrides = source_settings.get('windows', {})
        specs = []
        valid_specs = []
        for bucket in buckets:
            start, end = bounds(bucket, captured, windows_overrides)
            if fallback:
                start, end = stamp(bucket['starts_at']), now
            until = min(now, captured) if captured and not fallback else now
            used = 100 - bucket['remaining_percent'] if number(bucket.get('remaining_percent')) else None
            if used is not None and not 0 <= used <= 100:
                used = None
            point, sampling_reason, exhausted_at = None, None, None
            if source == 'codex' and not fallback:
                cutoff, point, sampling_reason = codex_sampling(ledger, ownership, bucket, start, end, until, used)
                if cutoff < until:
                    exhausted_at = iso(cutoff)
                until = cutoff
            partial_files = any(
                s.get('partial_unknown') or s.get('partial_at') is None or start is None or start <= s['partial_at'] <= until
                for s in partial_states
            )
            upper_bound = min(until + .000001, end) if start is not None and end is not None else None
            spec = {
                'bucket': bucket, 'start': start, 'end': end, 'until': until, 'upper_bound': upper_bound,
                'used': used, 'point': point, 'sampling_reason': sampling_reason, 'exhausted_at': exhausted_at,
                'partial_files': partial_files, 'estimate_until': stamp(point['at']) if point else until,
                'estimate_amount': 0, 'base_amount': 0, 'range_extra': 0, 'estimate_extra': 0,
                'normalized_ultrafast': False, 'missing_estimate_price': False,
                'by_model': {}, 'unknown': 0, 'inferred_tiers': 0, 'ambiguous': multiple,
            }
            specs.append(spec)
            if upper_bound is not None:
                valid_specs.append(spec)

        if valid_specs:
            min_start = min(spec['start'] for spec in valid_specs)
            max_upper = max(spec['upper_bound'] for spec in valid_specs)
            if source == 'codex':
                items = ledger.db.execute(
                    'select data from events e where source=? and at is null '
                    'and not exists (select 1 from excluded_events x where x.source=e.source and x.id=e.id) '
                    'union all '
                    'select data from events e where source=? and at>=? and at<? '
                    'and not exists (select 1 from excluded_events x where x.source=e.source and x.id=e.id)',
                    (source, source, min_start, max_upper),
                )
            else:
                items = ledger.db.execute(
                    'select data from events where source=? and at is null '
                    'union all '
                    'select data from events where source=? and at>=? and at<?',
                    (source, source, min_start, max_upper),
                )
            single_valid = len(valid_specs) == 1
            is_grok = source == 'grok'
            for raw, in items:
                item = json.loads(raw)
                model = agy_billing_model(item['model']) if source == 'agy' else item['model']
                if source == 'codex' and item.get('meter') == 'request' and not item.get('reported') and item.get('sid') in counter_sessions:
                    continue
                if not ownership.contains(source, item):
                    continue
                if source == 'droid' and item.get('byok'):
                    continue
                if droid_routes is not None:
                    item['pool'] = ledger.droid_pool(item, droid_routes)
                item_at = item['at']
                if single_valid:
                    spec = valid_specs[0]
                    match = None if multiple else True if fallback else group_matches(source, spec['bucket'], model, item)
                    if match is False:
                        continue
                    if match is None:
                        spec['ambiguous'] = True
                        continue
                    matched = valid_specs
                else:
                    matched = []
                    for spec in valid_specs:
                        if item_at is not None and not (spec['start'] <= item_at < spec['upper_bound']):
                            continue
                        match = None if multiple else True if fallback else group_matches(source, spec['bucket'], model, item)
                        if match is False:
                            continue
                        if match is None:
                            spec['ambiguous'] = True
                            continue
                        matched.append(spec)
                    if not matched:
                        continue

                tier = item.get('tier', 'standard')
                tier_inferred = bool(item.get('tier_inferred'))
                price_at = now if tier == 'standard' else item.get('price_at', item_at)
                tokens = item['tokens']
                if item['partial'] or price_at is None or item_at is None:
                    cost = None
                    base = None
                else:
                    cost, base = _price_pair_prepared(prepared, model, tokens, price_at, aggregate=is_grok, tier=tier)
                    if cost is None and source == 'omp':
                        if '/' in model:
                            cost, base = _price_pair_prepared(prepared, model.rsplit('/', 1)[-1], tokens, price_at, tier=tier)
                        if cost is None and number(item.get('native_cost')):
                            cost = item['native_cost']
                            base = cost
                upper = cost
                if cost is not None and item.get('cache_ttl_unknown'):
                    long_tokens = dict(tokens)
                    long_tokens['cache_write_long'] += long_tokens['cache_write']
                    long_tokens['cache_write'] = 0
                    upper = model_price(model, long_tokens, prepared, now)
                    if upper is None:
                        cost = None
                if cost is not None:
                    if base is None and source == 'omp':
                        if '/' in model:
                            base = model_price(model.rsplit('/', 1)[-1], tokens, prepared, price_at, long_context=False, tier=tier)
                        if base is None:
                            base = cost
                    base_val = base or 0
                    extra_val = upper - cost
                else:
                    base_val = 0
                    extra_val = 0

                ultrafast_computed = False
                ultrafast_norm = False
                estimate_cost = cost
                model_key = (model, tier)
                for spec in matched:
                    if tier_inferred:
                        spec['inferred_tiers'] += 1
                    part = spec['by_model'].get(model_key)
                    if part is None:
                        part = {'model': model, 'tier': tier, 'requests': 0, 'unpriced': 0, 'api_usd': 0, 'api_usd_max': 0,
                                'tokens': dict.fromkeys(TOKEN_KEYS, 0)}
                        spec['by_model'][model_key] = part
                    part['requests'] += 1
                    if cost is None:
                        spec['unknown'] += 1
                        part['unpriced'] += 1
                    else:
                        part['api_usd'] += cost
                        part['api_usd_max'] += upper
                        spec['range_extra'] += extra_val
                        spec['base_amount'] += base_val
                        if item_at <= spec['estimate_until']:
                            if not ultrafast_computed:
                                ultrafast_computed = True
                                if source == 'codex' and tier == 'ultrafast':
                                    canonical = aliases.get(model, model)
                                    multiplier = CODEX_ULTRAFAST_QUOTA_MULTIPLIERS.get(canonical)
                                    if multiplier is not None:
                                        ultrafast_norm = True
                                        standard_cost = model_price(model, tokens, prepared, now)
                                        estimate_cost = standard_cost * multiplier if standard_cost is not None else None
                            if ultrafast_norm:
                                spec['normalized_ultrafast'] = True
                            if estimate_cost is None:
                                spec['missing_estimate_price'] = True
                            else:
                                spec['estimate_amount'] += estimate_cost
                            spec['estimate_extra'] += extra_val
                    part_tokens = part['tokens']
                    for key, value in tokens.items():
                        if value:
                            vt = type(value)
                            if (vt is int and value >= 0) or (vt is float and math.isfinite(value) and value >= 0):
                                part_tokens[key] += value

        for spec in specs:
            bucket = spec['bucket']
            start, end, until = spec['start'], spec['end'], spec['until']
            used, point = spec['used'], spec['point']
            sampling_reason, exhausted_at = spec['sampling_reason'], spec['exhausted_at']
            partial_files = spec['partial_files']
            estimate_amount = spec['estimate_amount']
            base_amount = spec['base_amount']
            range_extra = spec['range_extra']
            estimate_extra = spec['estimate_extra']
            normalized_ultrafast = spec['normalized_ultrafast']
            missing_estimate_price = spec['missing_estimate_price']
            unknown = spec['unknown']
            inferred_tiers = spec['inferred_tiers']
            ambiguous = spec['ambiguous']
            parts = list(spec['by_model'].values())
            count = sum(p['requests'] for p in parts)
            priced = count - unknown
            amount = sum(p['api_usd'] for p in parts) if priced else None
            reason = state.get('error') or state.get('note')
            if not reason and (start is None or end is None): reason = '缺少周期边界，请设置本周期起点'
            missing_history = ownership.incomplete_since(source, start)
            missing_logs = source == 'droid' and start is not None and log_start is not None and start < log_start
            if not reason and missing_history: reason = '迁出历史缺失，不能完整核算本机期间用量'
            if not reason and missing_logs: reason = '日志未覆盖周期起点，仅统计保留的请求记录'
            if not reason and ambiguous: reason = '无法确认请求所属额度组'
            if not reason and unknown: reason = f'{unknown} 条用量缺少型号、价格或完整计量'
            if not reason and partial_files: reason = '历史记录不完整或累计计数缺少基线'
            if not reason and not priced: reason = '本周期没有可定价的用量记录'
            if not reason and (fallback or used is None): reason = '尚无官方已用百分比'
            if not reason and (quota.get('error') or not captured or now - captured > 900): reason = '官方额度已过期或查询失败'
            if not reason and end <= now: reason = '额度周期已结束，等待官方重置快照'
            if not reason and start > until: reason = '周期起点晚于采集时间'
            if not reason and used == 0: reason = '已用 0%，暂不估算'
            if not reason and sampling_reason: reason = sampling_reason
            if not reason and missing_estimate_price: reason = '缺少整轮估算所需的普通档单价'
            denominator = point['percent'] if point else used
            estimate = estimate_amount * 100 / denominator if not reason and amount is not None else None
            if point:
                point['api_usd'] = estimate_amount
            notes = []
            if range_extra:
                notes.append('缓存写入未记录有效期，金额范围按 5 分钟至 1 小时单价计算')
            if inferred_tiers:
                notes.append(f'{inferred_tiers} 次调用未记录实际档位，按该轮开始时的设置估算')
            if normalized_ultrafast and estimate is not None:
                notes.append('整轮估值按 GPT‑6.2 Ultrafast 的套餐倍率，以普通档 API 单价的 6 倍折算')
            rows.append({'source': source, 'id': bucket.get('id'), 'group': bucket.get('group'),
                         'window': bucket.get('window'), 'start': iso(start) if start is not None else None,
                         'end': iso(end) if end is not None else None, 'used_percent': used,
                         'api_usd': amount, 'equivalent_usd': estimate, 'reason': reason,
                         'api_usd_max':amount + range_extra if amount is not None and range_extra else None,
                         'equivalent_usd_max':estimate + estimate_extra * 100 / denominator if estimate is not None and estimate_extra else None,
                         'notes':notes,
                         'base_api_usd':base_amount if priced else None, 'estimate_point':point,
                         'exhausted_at':exhausted_at, 'cost_until':iso(until),
                         'partial': bool(unknown or ambiguous or partial_files or missing_history or missing_logs or state.get('note') or state.get('error')),
                         'requests': count, 'unpriced': unknown, 'models': parts,
                         'quota_at': quota.get('captured_at'), 'captured_at': state.get('captured_at'),
                         'scope': '按迁移账本归属本机期间，包含迁出保留历史' + ('；Codex 按额度计量口径排除自动压缩和首次额度用完后的消费' if source == 'codex' else ''),
                         'local_sample': not source_settings.get('account_complete', False)})
    return {'version': 1, 'captured_at': iso(now), 'rows': rows,
            'price_version': prices.get('version'), 'price_sources': prices.get('sources', []),
            'price_sync': prices.get('sync'),
            'basis': '按 API Token 单价和可用档位信息估算，不含工具、图片等额外费用',
            'metrics': {'bytes_read': ledger.bytes, 'changed_files': ledger.changed}}


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument('command', choices=('collect', 'report', 'reprice', 'rebuild'))
    ap.add_argument('--config', required=True, type=Path)
    ap.add_argument('--agent', choices=('all', *SOURCES), default='all')
    ap.add_argument('--format', choices=('json', 'table'), default='json')
    ap.add_argument('-v', '--verbose', action='store_true', help='print exception details to stderr on error')
    args = ap.parse_args()
    config = read_json(args.config)
    directory = Path(config['directory']); directory.mkdir(parents=True, exist_ok=True, mode=0o700)
    os.umask(0o077)
    with lock(directory / 'collector.lock'):
        ledger = Ledger(directory)
        try:
            settings = read_json(directory / 'settings.json', {}) or {}
            prices = load_prices(config, refresh=args.command in ('collect', 'rebuild', 'reprice'))
            ownership = Ownership(config)
            statuses = read_json(directory / 'status.json', {}) or {}
            if args.command in ('collect', 'rebuild'):
                for source, status in collect(ledger, config, args.agent, args.command == 'rebuild', ownership, verbose=args.verbose).items():
                    if status.get('error'):
                        statuses[source] = {**statuses.get(source, {}), **status}
                    else:
                        statuses[source] = status
                save_json(directory / 'status.json', statuses)
            report = summarize(ledger, config, settings, prices, statuses, time.time(), ownership)
            save_json(directory / 'snapshot.json', report)
            if args.format == 'table':
                for row in report['rows']:
                    print(row['source'], row['group'], row['window'], row['api_usd'], row['used_percent'], row['equivalent_usd'], row['reason'] or '')
            else:
                print(json.dumps(report, ensure_ascii=False, allow_nan=False))
        finally:
            ledger.db.close()


if __name__ == '__main__':
    try:
        main()
    except (OSError, ValueError, sqlite3.Error, KeyError, TypeError):
        if '-v' in sys.argv[1:] or '--verbose' in sys.argv[1:]:
            traceback.print_exc(file=sys.stderr)
        print('用量采集未完成；请检查配置、原生目录和 Python 环境。', file=sys.stderr)
        sys.exit(1)
