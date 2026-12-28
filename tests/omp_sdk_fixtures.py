"""Synthetic Oh My Pi (omp v19.4.11) RPC + CLI peer; no provider calls or real CLI homes."""
# run_validation: skip
from contextlib import contextmanager
import json
import os
from pathlib import Path
import sys
import time
import uuid

from codebuddy_sdk_fixtures import CodebuddyFixture, native_uid as buddy_uid


def project_key(cwd):
    return '-' + str(cwd).strip('/').replace('/', '-')


def native_uid(path):
    return buddy_uid(path).replace('codebuddy:', 'omp:', 1)


def seed_records(sid, cwd):
    return [
        {
            'type': 'title',
            'v': 1,
            'title': 'OMP isolated browser session',
            'source': 'auto',
            'updatedAt': '2026-12-10T08:00:00.000Z',
            'pad': '    ',
        },
        {
            'type': 'session',
            'version': 3,
            'id': sid,
            'timestamp': '2026-12-10T08:00:00.000Z',
            'cwd': str(cwd),
        },
        {
            'type': 'model_change',
            'id': 'mc1',
            'parentId': None,
            'timestamp': '2026-12-10T08:00:00.100Z',
            'model': 'google-ai-ultra/gemini-4-neon',
        },
        {
            'type': 'thinking_level_change',
            'id': 'tl1',
            'parentId': 'mc1',
            'timestamp': '2026-12-10T08:00:00.150Z',
            'thinkingLevel': 'high',
        },
        {
            'type': 'custom',
            'customType': 'session_activation',
            'id': 'act1',
            'parentId': 'tl1',
            'timestamp': '2026-12-10T08:00:00.200Z',
        },
        {
            'type': 'message',
            'id': 'u1',
            'parentId': 'act1',
            'timestamp': '2026-12-10T08:01:00.000Z',
            'message': {
                'role': 'user',
                'content': [{'type': 'text', 'text': 'earlier OMP prompt'}],
                'attribution': 'user',
                'timestamp': 1796889660000,
            },
        },
        {
            'type': 'message',
            'id': 'a1',
            'parentId': 'u1',
            'timestamp': '2026-12-10T08:01:02.000Z',
            'message': {
                'role': 'assistant',
                'provider': 'google-ai-ultra',
                'model': 'gemini-4-neon',
                'stopReason': 'toolUse',
                'content': [
                    {'type': 'thinking', 'thinking': 'Seeded OMP reasoning step.'},
                    {'type': 'toolCall', 'id': 'seed_tc_1', 'name': 'read', 'arguments': {'path': 'README.md'}},
                ],
                'timestamp': 1796889662000,
            },
        },
        {
            'type': 'message',
            'id': 'tr1',
            'parentId': 'a1',
            'timestamp': '2026-12-10T08:01:03.000Z',
            'message': {
                'role': 'toolResult',
                'toolCallId': 'seed_tc_1',
                'toolName': 'read',
                'content': [{'type': 'text', 'text': 'README content'}],
                'isError': False,
                'timestamp': 1796889663000,
            },
        },
        {
            'type': 'message',
            'id': 'a2',
            'parentId': 'tr1',
            'timestamp': '2026-12-10T08:01:05.000Z',
            'message': {
                'role': 'assistant',
                'provider': 'google-ai-ultra',
                'model': 'gemini-4-neon',
                'stopReason': 'stop',
                'content': [{'type': 'text', 'text': 'earlier OMP answer'}],
                'timestamp': 1796889665000,
            },
        },
        {
            'type': 'custom_message',
            'customType': 'eval-runtime-state',
            'id': 'cm1',
            'parentId': 'a2',
            'timestamp': '2026-12-10T08:01:06.000Z',
            'content': '<system-reminder>\nEval runtime state is host-retained, not reconstructed from transcript text.\nNo retained eval runtime is registered in this process.\n</system-reminder>',
        },
        {
            'type': 'custom_message',
            'customType': 'async-result',
            'id': 'cm2',
            'parentId': 'cm1',
            'timestamp': '2026-12-10T08:01:07.000Z',
            'content': '<system-notice>\nBackground job MapSessionDockProviders has completed.\nResume your work using the result below.\n</system-notice>',
        },
    ]


def seed_subagent_records(sub_sid, parent_path, cwd):
    return [
        {'type': 'title', 'v': 1, 'title': 'ScoutWorker', 'updatedAt': '2026-12-10T08:01:01.000Z'},
        {
            'type': 'session',
            'version': 3,
            'id': sub_sid,
            'timestamp': '2026-12-10T08:01:01.000Z',
            'cwd': str(cwd),
            'parentSession': str(parent_path),
            'forkTrigger': 'subagent',
        },
        {
            'type': 'session_init',
            'id': 'si1',
            'parentId': None,
            'timestamp': '2026-12-10T08:01:01.100Z',
            'agent': 'scout',
            'task': 'Inspect OMP subagent history',
            'resolvedModel': 'google-ai-ultra/gemini-4-neon',
        },
        {
            'type': 'message',
            'id': 'su1',
            'parentId': 'si1',
            'timestamp': '2026-12-10T08:01:01.200Z',
            'message': {
                'role': 'user',
                'content': [{'type': 'text', 'text': 'Inspect OMP subagent history'}],
                'attribution': 'user',
            },
        },
        {
            'type': 'message',
            'id': 'sa1',
            'parentId': 'su1',
            'timestamp': '2026-12-10T08:01:02.000Z',
            'message': {
                'role': 'assistant',
                'provider': 'google-ai-ultra',
                'model': 'gemini-4-neon',
                'stopReason': 'stop',
                'content': [{'type': 'text', 'text': 'Subagent scout findings complete.'}],
            },
        },
    ]


class OmpFixture(CodebuddyFixture):
    def __init__(self, root, *, redirect_create_cwd=False):
        super().__init__(root)
        self.agent_dir = self.home / '.omp' / 'agent'
        self.model_catalog = self.agent_dir / 'fixture-models.json'
        self.sessions = self.agent_dir / 'sessions'
        self.agent_dir.mkdir(parents=True, exist_ok=True)
        (self.agent_dir / 'config.yml').write_text(
            'setupVersion: 3\nmodelRoles:\n  default: google-ai-ultra/gemini-4-neon\n'
        )
        stem = f'2026-12-10T08-00-00-000Z_{self.sid}'
        self.path = self.sessions / project_key(self.cwd) / f'{stem}.jsonl'
        self.path.parent.mkdir(parents=True, exist_ok=True)
        self.path.write_text(''.join(json.dumps(r) + '\n' for r in seed_records(self.sid, self.cwd)))
        # Seed a native OMP subagent under <project>/<stem>/<AgentName>.jsonl
        sub_dir = self.path.parent / stem
        sub_dir.mkdir(parents=True, exist_ok=True)
        self.subagent_path = sub_dir / 'ScoutWorker.jsonl'
        self.subagent_path.write_text(
            ''.join(json.dumps(r) + '\n' for r in seed_subagent_records(str(uuid.uuid4()), self.path, self.cwd))
        )
        self.uid = native_uid(self.path)
        self.received = self.root / 'omp-received.jsonl'
        from history_fixtures import BINARY
        launcher = json.loads(self.launcher.read_text())
        ptyhost = Path(BINARY).parent / 'ptyhost'
        if ptyhost.is_file():
            launcher['host_binary'] = str(ptyhost)
        profile = launcher['profiles'][0]
        profile.update(
            id='omp-fixture',
            source='omp',
            args=[str(Path(__file__).resolve()), '--fake-cli'],
            env={
                'HOME': str(self.home),
                'PI_CODING_AGENT_DIR': str(self.agent_dir),
                'SESSIONDOCK_FAKE_OMP_LOG': str(self.received),
            },
        )
        if redirect_create_cwd:
            profile['env']['SESSIONDOCK_FAKE_OMP_CREATE_CWD'] = str(self.tmp)
        self.launcher.write_text(json.dumps(launcher))

    @contextmanager
    def server(self, binary, extra_env=None, **kwargs):
        env = {
            'SESSIONDOCK_CODEBUDDY_ROOT': '',
            'SESSIONDOCK_DROID_ROOT': '',
            'SESSIONDOCK_OMP_ROOT': str(self.sessions),
            **(extra_env or {}),
        }
        with super().server(binary, env, **kwargs) as base:
            yield base


GATEWAY_MODELS = [
    {
        'kind': 'chat',
        'provider': 'vercel-ai-gateway',
        'id': f'alibaba/qwen3-{slug}',
        'selector': f'vercel-ai-gateway/alibaba/qwen3-{slug}',
        'name': f'Qwen {name}',
        'thinking': ['low', 'medium', 'high'],
    }
    for slug, name in [
        ('14b', '3 14B'),
        ('235b-a22b-instruct-preview', '3 235B A22B Instruct Preview'),
        ('30b-a3b', '3 30B A3B'),
        ('32b', '3 32B'),
        ('6-max-preview', '3.6 Max Preview'),
        ('vl-235b-a22b', '3 VL 235B A22B'),
        ('coder-480b-a35b-instruct', '3 Coder 480B A35B Instruct'),
        ('coder-30b-a3b', '3 Coder 30B A3B'),
        ('coder-plus', '3 Coder Plus'),
        ('next-80b-a3b-thinking', '3 Next 80B A3B Thinking'),
        ('instruct-8b', '3 Instruct 8B'),
        ('omni-30b-a3b-thinking', '3 Omni 30B A3B Thinking'),
    ]
]


MODELS = [
    {
        'provider': 'google-ai-ultra',
        'kind': 'chat',
        'id': 'gemini-4-neon',
        'selector': 'google-ai-ultra/gemini-4-neon',
        'name': 'Gemini 4 Neon',
        'reasoning': True,
        'thinking': ['low', 'medium', 'high', 'xhigh'],
        'contextWindow': 1048576,
        'maxTokens': 65536,
    },
    {
        'provider': 'openai',
        'kind': 'chat',
        'id': 'gpt-6-luna',
        'selector': 'openai/gpt-6-luna',
        'name': 'GPT-6 Luna',
        'reasoning': True,
        'thinking': ['low', 'medium', 'high'],
        'contextWindow': 200000,
        'maxTokens': 32768,
    },
    *GATEWAY_MODELS,
]


def parse_flag(args, name):
    for i, a in enumerate(args):
        if a == name and i + 1 < len(args):
            return args[i + 1]
        if a.startswith(name + '='):
            return a.split('=', 1)[1]
    return None


def fake_cli():
    args = sys.argv[2:]
    if '--version' in args:
        print('omp/19.4.11')
        return
    if len(args) >= 2 and args[0] == 'update' and '--check' in args:
        print('Current version: omp/19.4.11 (up to date)')
        return
    if len(args) >= 1 and args[0] == 'models':
        agent_dir = Path(os.environ['PI_CODING_AGENT_DIR'])
        model_catalog = agent_dir / 'fixture-models.json'
        print(model_catalog.read_text() if model_catalog.exists() else json.dumps({'models': MODELS}))
        return

    log = Path(os.environ['SESSIONDOCK_FAKE_OMP_LOG'])
    agent_dir = Path(os.environ.get('PI_CODING_AGENT_DIR') or (Path(os.environ['HOME']) / '.omp' / 'agent'))
    sessions_root = agent_dir / 'sessions'

    def record(v):
        with log.open('a') as f:
            f.write(json.dumps(v) + '\n')

    mode = parse_flag(args, '--mode')
    if mode != 'rpc':
        # Interactive CLI / PTY mode simulation (omp v19.4.11 composer layout)
        record({'type': 'cli_start', 'args': args, 'cwd': str(Path.cwd())})
        sid = parse_flag(args, '--session-id') or parse_flag(args, '--resume') or str(uuid.uuid4())
        proj = sessions_root / project_key(Path.cwd())
        proj.mkdir(parents=True, exist_ok=True)
        existing = list(proj.glob(f'*_{sid}.jsonl')) + list(proj.glob(f'{sid}.jsonl'))
        path = existing[0] if existing else (proj / f'2026-12-10T09-00-00-000Z_{sid}.jsonl')
        if not path.exists():
            path.write_text(
                json.dumps({'type': 'session', 'version': 3, 'id': sid, 'timestamp': '2026-12-10T09:00:00.000Z', 'cwd': str(Path.cwd())}) + '\n'
            )

        def paint_prompt():
            sys.stdout.write('\x1b[2J\x1b[H')
            sys.stdout.write('  π > ◒ Gemini 4 Neon > ──────────────────────── 1M ─\r\n')
            sys.stdout.write('╰─ ')
            sys.stdout.flush()

        paint_prompt()
        for raw_line in sys.stdin:
            text = raw_line.strip()
            if not text:
                continue
            record({'type': 'cli_input', 'text': text, 'sid': sid})
            with path.open('a') as f:
                f.write(json.dumps({
                    'type': 'message', 'id': f'cli-u-{int(time.time()*1000)}',
                    'timestamp': '2026-12-10T09:01:00.000Z',
                    'message': {'role': 'user', 'content': [{'type': 'text', 'text': text}], 'attribution': 'user'},
                }) + '\n')
                f.write(json.dumps({
                    'type': 'message', 'id': f'cli-a-{int(time.time()*1000)}',
                    'timestamp': '2026-12-10T09:01:01.000Z',
                    'message': {'role': 'assistant', 'provider': 'google-ai-ultra', 'model': 'gemini-4-neon', 'stopReason': 'stop', 'content': [{'type': 'text', 'text': f'CLI echoed: {text}'}]},
                }) + '\n')
            paint_prompt()
        return

    # RPC mode (`omp --mode rpc`)
    resume_arg = parse_flag(args, '--resume')
    sid_arg = parse_flag(args, '--session-id')
    model_arg = parse_flag(args, '--model') or 'google-ai-ultra/gemini-4-neon'
    thinking_arg = parse_flag(args, '--thinking') or 'high'
    if not resume_arg and (create_cwd := os.environ.get('SESSIONDOCK_FAKE_OMP_CREATE_CWD')):
        os.chdir(create_cwd)
    record({'type': 'spawn', 'args': args, 'pid': os.getpid(), 'cwd': str(Path.cwd())})

    if resume_arg and Path(resume_arg).is_file():
        session_path = Path(resume_arg)
        sid = session_path.stem.rsplit('_', 1)[-1]
    else:
        sid = sid_arg or str(uuid.uuid4())
        proj = sessions_root / project_key(Path.cwd())
        proj.mkdir(parents=True, exist_ok=True)
        session_path = proj / f'2026-12-10T08-30-00-000Z_{sid}.jsonl'

    provider, model_id = model_arg.split('/', 1) if '/' in model_arg else ('google-ai-ultra', model_arg)
    thinking_level = thinking_arg
    fast_mode = False
    is_streaming = False
    pending_approval = None
    held_text = None
    msg_seq = 0
    total_in = 1200
    total_out = 80

    def emit(obj):
        print(json.dumps(obj), flush=True)

    def ensure_file():
        if not session_path.exists():
            session_path.parent.mkdir(parents=True, exist_ok=True)
            session_path.write_text(
                json.dumps({'type': 'session', 'version': 3, 'id': sid, 'timestamp': '2026-12-10T08:30:00.000Z', 'cwd': str(Path.cwd())}) + '\n'
            )

    def append_jsonl(obj):
        ensure_file()
        with session_path.open('a') as f:
            f.write(json.dumps(obj) + '\n')

    def finish_turn(text, prefix='OMP final '):
        nonlocal is_streaming, msg_seq, total_in, total_out
        msg_seq += 1
        mid = f'msg-{msg_seq}'
        reply = f'{prefix}{text}'
        emit({'type': 'message_start', 'messageId': mid, 'message': {'role': 'assistant', 'provider': provider, 'model': model_id, 'content': []}})
        emit({'type': 'message_update', 'assistantMessageEvent': {'type': 'thinking_delta', 'contentIndex': 0, 'delta': 'OMP live thinking.'}})
        emit({'type': 'message_update', 'assistantMessageEvent': {'type': 'thinking_end', 'contentIndex': 0, 'content': 'OMP live thinking.'}})
        emit({'type': 'message_update', 'assistantMessageEvent': {'type': 'text_delta', 'contentIndex': 1, 'delta': reply}})
        emit({'type': 'message_update', 'assistantMessageEvent': {'type': 'text_end', 'contentIndex': 1, 'content': reply}})
        usage = {'input': 100, 'output': 20, 'cacheRead': 50, 'cacheWrite': 0, 'totalTokens': 170, 'cost': {'total': 0.002}}
        total_in += 100
        total_out += 20
        assistant_msg = {
            'role': 'assistant',
            'provider': provider,
            'model': model_id,
            'content': [{'type': 'thinking', 'thinking': 'OMP live thinking.'}, {'type': 'text', 'text': reply}],
            'usage': usage,
            'stopReason': 'stop',
            'timestamp': 1796890000000,
        }
        append_jsonl({'type': 'message', 'id': mid, 'timestamp': '2026-12-10T08:31:00.000Z', 'message': assistant_msg})
        emit({'type': 'message_end', 'messageId': mid, 'message': assistant_msg})
        emit({'type': 'turn_end', 'message': assistant_msg})
        emit({'type': 'agent_end', 'messages': []})
        is_streaming = False

    # Startup ready + non-interactive setWidget notification (must be ignored by adapter)
    emit({'type': 'ready', 'protocolVersion': 1, 'supportedProtocolVersions': [1, 2]})
    emit({'type': 'extension_ui_request', 'id': 'non-interactive-widget', 'method': 'setWidget', 'widgetKey': 'autoresearch'})

    for raw in sys.stdin:
        line = raw.strip()
        if not line:
            continue
        v = json.loads(line)
        record(v)
        cmd = v.get('type')
        cid = v.get('id')

        if cmd == 'get_state':
            emit({
                'id': cid, 'type': 'response', 'command': 'get_state', 'success': True,
                'data': {
                    'model': {'provider': provider, 'id': model_id, 'name': model_id},
                    'thinkingLevel': thinking_level,
                    'configuredThinkingLevel': thinking_level,
                    'thinkingLevels': ['off', 'auto', 'low', 'medium', 'high', 'xhigh'],
                    'isStreaming': is_streaming,
                    'isCompacting': False,
                    'sessionFile': str(session_path),
                    'sessionId': sid,
                    'fastModeEnabled': fast_mode,
                    'contextUsage': {'tokens': total_in + total_out, 'contextWindow': 1048576, 'percent': 0.12},
                },
            })
        elif cmd == 'get_session_stats':
            emit({
                'id': cid, 'type': 'response', 'command': 'get_session_stats', 'success': True,
                'data': {
                    'sessionId': sid,
                    'sessionFile': str(session_path),
                    'tokens': {'input': total_in, 'output': total_out, 'reasoning': 20, 'cacheRead': 50, 'cacheWrite': 0, 'total': total_in + total_out},
                    'cost': 0.012,
                    'contextUsage': {'tokens': total_in + total_out, 'contextWindow': 1048576, 'percent': 0.12},
                },
            })
        elif cmd == 'set_model':
            provider = v['provider']
            model_id = v['modelId']
            emit({'type': 'model_changed', 'model': {'provider': provider, 'id': model_id}})
            emit({'id': cid, 'type': 'response', 'command': 'set_model', 'success': True, 'data': {'provider': provider, 'id': model_id}})
        elif cmd == 'set_thinking_level':
            thinking_level = v['level']
            emit({'type': 'thinking_level_changed', 'thinkingLevel': thinking_level})
            emit({'id': cid, 'type': 'response', 'command': 'set_thinking_level', 'success': True})
        elif cmd == 'set_fast_mode':
            fast_mode = bool(v.get('enabled'))
            emit({'id': cid, 'type': 'response', 'command': 'set_fast_mode', 'success': True, 'data': {'enabled': fast_mode, 'active': fast_mode}})
        elif cmd == 'set_session_name':
            append_jsonl({'type': 'title_change', 'id': f'tc-{cid}', 'timestamp': '2026-12-10T08:32:00.000Z', 'title': v['name'], 'source': 'user'})
            emit({'id': cid, 'type': 'response', 'command': 'set_session_name', 'success': True})
        elif cmd == 'compact':
            emit({'type': 'manual_compaction_start'})
            append_jsonl({'type': 'compaction', 'id': f'cmp-{cid}', 'timestamp': '2026-12-10T08:33:00.000Z', 'summary': 'Compacted OMP context.'})
            emit({'type': 'manual_compaction_end', 'aborted': False, 'skipped': False})
            emit({'id': cid, 'type': 'response', 'command': 'compact', 'success': True, 'data': {'summary': 'Compacted OMP context.'}})
        elif cmd == 'bash':
            emit({'id': cid, 'type': 'response', 'command': 'bash', 'success': True, 'data': {'output': 'omp-shell-ok\n', 'cancelled': False}})
        elif cmd == 'abort':
            emit({'id': cid, 'type': 'response', 'command': 'abort', 'success': True})
            if is_streaming:
                emit({'type': 'turn_end', 'message': {'role': 'assistant', 'stopReason': 'aborted', 'content': []}})
                emit({'type': 'agent_end', 'messages': []})
                is_streaming = False
                held_text = None
                pending_approval = None
        elif cmd == 'steer':
            emit({'id': cid, 'type': 'response', 'command': 'steer', 'success': True})
            if is_streaming:
                stext = v['message']
                msg_seq += 1
                emit({'type': 'message_start', 'messageId': f'steer-{msg_seq}', 'message': {'role': 'user', 'steering': True, 'content': [{'type': 'text', 'text': stext}]}})
                emit({'type': 'message_end', 'messageId': f'steer-{msg_seq}', 'message': {'role': 'user', 'steering': True, 'content': [{'type': 'text', 'text': stext}]}})
                finish_turn(stext, prefix='OMP steered ')
                held_text = None
        elif cmd == 'extension_ui_response':
            if pending_approval and v.get('id') == pending_approval['ui_id']:
                val = v.get('value', 'Deny')
                tc_id = pending_approval['tc_id']
                pending_approval = None
                is_err = (val == 'Deny')
                out_text = 'denied by user' if is_err else 'approved_output_ok'
                emit({'type': 'tool_execution_end', 'toolCallId': tc_id, 'toolName': 'bash', 'isError': is_err, 'result': {'content': [{'type': 'text', 'text': out_text}]}})
                finish_turn(f'approval:{val}')
        elif cmd == 'prompt':
            text = v['message']
            emit({'id': cid, 'type': 'response', 'command': 'prompt', 'success': True})
            is_streaming = True
            emit({'type': 'agent_start'})
            emit({'type': 'turn_start'})
            msg_seq += 1
            umid = f'msg-{msg_seq}'
            entry_id = f'entry-{msg_seq:08x}'
            user_msg = {'role': 'user', 'content': [{'type': 'text', 'text': text}], 'attribution': 'user', 'timestamp': 1796890000000 + msg_seq * 1000}
            append_jsonl({'type': 'message', 'id': entry_id, 'timestamp': '2026-12-10T08:30:59.000Z', 'message': user_msg})
            emit({'type': 'message_start', 'messageId': umid, 'message': user_msg})
            emit({'type': 'message_end', 'messageId': umid, 'message': user_msg})
            if text == 'approval':
                tc_id = f'tc-approve-{msg_seq}'
                ui_id = f'ui-approve-{msg_seq}'
                emit({'type': 'tool_execution_start', 'toolCallId': tc_id, 'toolName': 'bash', 'args': {'command': 'echo ok'}})
                emit({
                    'type': 'extension_ui_request',
                    'id': ui_id,
                    'method': 'select',
                    'title': 'Allow tool: bash\nCommand: echo ok',
                    'options': ['Approve', 'Approve bash for this session', 'Deny'],
                })
                pending_approval = {'ui_id': ui_id, 'tc_id': tc_id}
            elif text == 'tool':
                tc_id = f'tc-run-{msg_seq}'
                emit({'type': 'tool_execution_start', 'toolCallId': tc_id, 'toolName': 'bash', 'args': {'command': 'echo hi'}})
                emit({'type': 'tool_execution_update', 'toolCallId': tc_id, 'toolName': 'bash', 'partialResult': {'content': [{'type': 'text', 'text': 'hi\n'}]}})
                emit({'type': 'tool_execution_end', 'toolCallId': tc_id, 'toolName': 'bash', 'isError': False, 'result': {'content': [{'type': 'text', 'text': 'hi\n'}]}})
                finish_turn('tool')
            elif text == 'hold':
                held_text = text
            elif text == 'error':
                err_msg = {'role': 'assistant', 'provider': provider, 'model': model_id, 'content': [], 'stopReason': 'error', 'errorMessage': 'Synthetic OMP failure'}
                emit({'type': 'message_end', 'messageId': f'err-{msg_seq}', 'message': err_msg})
                emit({'type': 'turn_end', 'message': err_msg})
                emit({'type': 'agent_end', 'messages': []})
                is_streaming = False
            else:
                finish_turn(text)
        else:
            emit({'id': cid, 'type': 'response', 'command': cmd, 'success': False, 'error': f'Unknown command: {cmd}'})


if __name__ == '__main__':
    if '--fake-cli' in sys.argv:
        fake_cli()
