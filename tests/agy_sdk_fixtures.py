"""Credential-free Agy 1.4.2 NDJSON fixture for native SDK browser tests.

Only the fake CLI writes its synthetic native store. The bridge must never
write that store or create its own mirror. No real CLI/account/model is used.
"""
# run_validation: skip
from __future__ import annotations

import json
import os
from pathlib import Path
import sqlite3
import sys

SID = 'a7600000-0000-4000-8000-000000000001'
MODEL = 'synthetic-agy-low'
TITLE = 'Agy SDK synthetic history'
SCHEMA = '''CREATE TABLE IF NOT EXISTS conversation_summaries (
    conversation_id TEXT PRIMARY KEY, title TEXT, last_modified_time TEXT,
    workspace_uris TEXT, parent_conversation_id TEXT, status TEXT,
    step_count INTEGER, agent_name TEXT)'''

FAKE = r"""
import json, os, queue, signal, sqlite3, subprocess, sys, threading, time, uuid
from pathlib import Path
args=sys.argv[1:]
root=Path(os.environ['AGY_SDK_FIXTURE'])
native=Path(os.environ['HOME'])/'.gemini/antigravity-cli'
log=root/'native-events.jsonl'
def record(value):
    with log.open('a') as output:output.write(json.dumps(value,ensure_ascii=False)+'\n')
def emit(value):
    print(json.dumps(value,ensure_ascii=False),flush=True)
def option(name):
    return args[args.index(name)+1] if name in args else None
def model_catalog():
    path=root/'models.tsv'
    if path.exists():
        return path.read_text()
    return 'synthetic-agy-low\tSynthetic Agy (Low)\nsynthetic-agy-high\tSynthetic Agy (High)'
record({'kind':'launch','argv':args,'cwd':os.getcwd(),'pid':os.getpid()})
if '--version' in args:print('1.4.2');sys.exit(0)
if option('-p')=='/usage':
    deadline=time.monotonic()+20
    while (root/'quota-hold').exists():
        if time.monotonic()>deadline:sys.exit(1)
        threading.Event().wait(0.02)
    if (root/'quota-fail').exists():sys.exit(1)
    remaining=float((root/'quota-remaining').read_text()) if (root/'quota-remaining').exists() else 0.72
    groups=json.loads((root/'quota-groups.json').read_text()) if (root/'quota-groups.json').exists() else [{'name':'Agy Standard','buckets':[{'id':'standard','window':'5h','remaining_fraction':remaining,'reset_time':'2026-10-20T00:00:00Z'}]}]
    emit({'status':'SUCCESS','num_turns':0,'command':{'name':'usage','data':{'groups':groups}}});sys.exit(0)
if 'models' in args:
    print(model_catalog());sys.exit(0)
assert not sys.stdin.isatty(), 'SDK must not use a PTY'
assert '--dangerously-skip-permissions' not in args, 'bridge must not auto-approve'
assert option('--input-format')=='stream-json' and option('--output-format')=='stream-json', args
sid=option('--conversation') or str(uuid.uuid4())
path=native/'conversations'/f'{sid}.db'
assert '--conversation' not in args or path.exists(), 'resume must not fabricate missing native store'
(native/'conversations').mkdir(parents=True,exist_ok=True)
connection=sqlite3.connect(path,check_same_thread=False)
connection.execute('CREATE TABLE IF NOT EXISTS fixture_steps (next_index INTEGER)')
if not connection.execute('SELECT count(*) FROM fixture_steps').fetchone()[0]:
    connection.execute('INSERT INTO fixture_steps VALUES (0)')
connection.commit()
index=connection.execute('SELECT next_index FROM fixture_steps').fetchone()[0]
with sqlite3.connect(native/'conversation_summaries.db') as catalog:
    catalog.execute('''CREATE TABLE IF NOT EXISTS conversation_summaries (
      conversation_id TEXT PRIMARY KEY,title TEXT,last_modified_time TEXT,workspace_uris TEXT,
      parent_conversation_id TEXT,status TEXT,step_count INTEGER,agent_name TEXT)''')
    catalog.execute('INSERT OR IGNORE INTO conversation_summaries VALUES (?,?,?,?,?,?,?,?)',
       (sid,'Agy SDK synthetic history',
        '0001-01-01 00:00:00+00:00' if (root/'empty-time').exists() else '2026-10-18T00:00:00Z',
        json.dumps([Path.cwd().as_uri()]),'','IDLE',index,''))
logs=native/'brain'/sid/'.system_generated/logs';logs.mkdir(parents=True,exist_ok=True)
transcript=logs/'transcript_full.jsonl'
def varint(value):
    out=bytearray()
    while value>127:out.append((value&127)|128);value>>=7
    out.append(value);return bytes(out)
def proto_field(number,value):
    return varint(number*8+2)+varint(len(value))+value
def record_tool_batch(label, question_result=None):
    def gate(stage):
        deadline=time.monotonic()+40
        while not (root/'release'/f'tool-batch-{label}-{stage}').exists():
            if time.monotonic()>deadline:raise RuntimeError('tool batch gate: '+stage)
            threading.Event().wait(0.02)
    def metadata(second,call=None):
        value=proto_field(1,b'\x08'+varint(1792281600+second))
        return value+proto_field(4,call) if call else value
    def put(kind,status,stamp,payload=None):
        connection.execute('INSERT INTO steps (idx,step_type,status,step_format,step_payload,metadata) VALUES (?,?,?,0,?,?)',
            (index,kind,status,payload,stamp))
        connection.commit()
    def transcript_row(kind,second,content='',**fields):
        with transcript.open('a') as output:
            output.write(json.dumps(dict(type=kind, step_index=index, content=content, status='DONE',
                created_at=f'2026-10-18T00:00:{second:02d}Z', **fields))+'\n')
    if 'metadata' not in {row[1] for row in connection.execute('PRAGMA table_info(steps)')}:
        connection.execute('ALTER TABLE steps ADD COLUMN metadata BLOB')
    if question_result is not None:
        args={'questions':[
            {'question':'第一轮验证中每分钟使用多少个采样点，以及如何安排采样？','options':[
                '共享随机抽取两个采样点（推荐）：每分钟跨样本使用同一组采样位置，并保留完整分钟数据作为对照，先用低成本配置验证结果的稳定性。',
                '共享随机抽取四个采样点：增加每分钟覆盖范围，保留完整分钟对照，并按相同的统计口径比较不同采样密度的表现。',
                '使用固定间隔采样：对不同日期采用一致的位置，保留完整分钟作为参照，方便对比重复运行结果。']},
            {'question':'记录哪些诊断指标，方便核对第一轮验证与基准运行之间的差异？','options':[
                '样本覆盖率：按日期汇总有效样本和缺失样本比例，再分别检查完整分钟与部分分钟的可用记录数。',
                '截面误差：同时报告按分钟和按日期聚合的数值，保留原始误差信息以便后续独立核对结果。',
                '运行耗时：记录准备、计算和导出三个阶段的用时，再汇总整轮耗时，方便比较不同配置。'],'is_multi_select':True},
            {'question':'本次运行的结果导出后还要保留哪一项用于复查的附加信息？','options':[
                '使用默认设置：保存本轮摘要、每组输入的采样范围和产物路径，记录生成时间，方便另一次浏览能定位到同一轮结果。',
                '沿用上次的设置：保留运行摘要以及对应的配置版本，供后续核对。']},
        ]}
        call=proto_field(1,f'question-{label}-{index}'.encode())+proto_field(2,b'ask_question')+proto_field(3,json.dumps(args).encode())
        put(15,3,metadata(3),proto_field(20,proto_field(7,call)))
        transcript_row('PLANNER_RESPONSE',3,tool_calls=[dict(name='ask_question',args=args)])
        step('agent_response',state='DONE');advance()
        put(132,3,metadata(4,call))
        header='Created At: 2026-10-18T00:00:04Z\nCompleted At: 2026-10-18T00:00:04Z\n'
        transcript_row('GENERIC',4,header+question_result)
        step('unknown',state='DONE');advance()
        answer='请确认采样点、诊断指标和需要保留的信息。'
        put(15,3,metadata(5))
        transcript_row('PLANNER_RESPONSE',5,answer)
        step('agent_response',state='DONE',text_delta=answer);advance()
        result('SUCCESS',answer)
        return
    args={'AbsolutePath':'/synthetic/verify.txt'}
    calls=[proto_field(1,f'fixture-{label}-{i}'.encode())+proto_field(2,b'view_file')
           +proto_field(3,json.dumps(args).encode()) for i in (1,2)]
    planner=proto_field(20,b''.join(proto_field(7,call) for call in calls))
    put(15,3,metadata(3),planner)
    transcript_row('PLANNER_RESPONSE',3,thinking='核对两次相同的工具参数。',
                   tool_calls=[dict(name='view_file',args=args) for call in calls])
    step('agent_response',state='DONE');advance()
    for i,call in enumerate(calls,1):
        gate(f'active-{i}')
        second=4+i
        put(132,2,metadata(second,call))
        step('tool',state='ACTIVE',tool_name='view_file',tool_info={'parameters':{'Path':'/synthetic/verify.txt'}})
        gate(f'done-{i}')
        connection.execute('UPDATE steps SET status=3 WHERE idx=?',(index,));connection.commit()
        step('tool',state='DONE',tool_name='view_file',tool_info={'output':f'暂存结果 {i}'})
        gate(f'persist-{i}')
        transcript_row('GENERIC',second,f'完整原生结果 {i}')
        advance()
    result('SUCCESS')
def native_record(kind,content,*,defer_transcript=False,**fields):
    input_text=fields.pop('input_text',content)
    if (root/'native-echo-store').exists():
        connection.execute('CREATE TABLE IF NOT EXISTS steps (idx INTEGER PRIMARY KEY,step_type INTEGER,status INTEGER,step_format INTEGER,step_payload BLOB)')
        payload=proto_field(19,proto_field(2,input_text.encode())+proto_field(19,fields.pop('client_message_id','').encode()))
        step_index=fields.get('step_index',index)
        step_type=14 if kind=='USER_INPUT' else 15
        if 'created_at' in fields:
            from datetime import datetime
            seconds=int(datetime.fromisoformat(fields['created_at']).timestamp())
            metadata=proto_field(1,b'\x08'+varint(seconds))
            connection.execute('INSERT OR REPLACE INTO steps (idx,step_type,status,step_format,step_payload,metadata) VALUES (?,?,3,0,?,?)',
                (step_index,step_type,payload,metadata))
        else:
            connection.execute('INSERT OR REPLACE INTO steps (idx,step_type,status,step_format,step_payload) VALUES (?,?,3,0,?)',
                (step_index,14 if kind=='USER_INPUT' else 1,payload))
        connection.commit()
    if defer_transcript:
        return
    with transcript.open('a') as output:
        output.write(json.dumps({'type':kind,'content':content,'step_index':index,
          'created_at':'2026-10-18T00:00:00Z','status':'DONE','source':'MODEL',**fields},ensure_ascii=False)+'\n')
delayed_steps=[]
def step(kind,**fields):
    event={'event':'step_update','step_update':dict(conversation_id=sid,step_index=index,step_type=kind,**fields)}
    if (root/'steer-echo-delay').exists():delayed_steps.append(event)
    else:emit(event)
def advance():
    global index
    index+=1
    connection.execute('UPDATE fixture_steps SET next_index=?',(index,));connection.commit()
def result(status,response='',error=None):
    payload=dict(conversation_id=sid,status=status,response=response,num_turns=index,
                 duration_seconds=0.01,usage=dict(input_tokens=12000,output_tokens=800,thinking_tokens=300,cache_read_tokens=9000,total_tokens=12800))
    if error:payload['error']=error
    emit({'event':'result','result':payload})
def interrupted(*_):
    record({'kind':'signal','sid':sid,'signal':'SIGINT','pid':os.getpid()})
    sys.exit(1)
signal.signal(signal.SIGINT,interrupted)
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
cancelled=threading.Event()
cancelled_with_result_pending=threading.Event()
steered_queue=queue.Queue()
rewound_index=None
class ControlHandler(BaseHTTPRequestHandler):
    def log_message(self,*_): pass
    def do_POST(self):
        global index,rewound_index
        body=self.rfile.read(int(self.headers['Content-Length']))
        if self.path.endswith('/StreamAgentStateUpdates'):
            assert self.headers.get('x-codeium-csrf-token')==option('--csrf_token')
            assert self.headers.get('Content-Type')=='application/connect+json'
            assert body[0]==0 and int.from_bytes(body[1:5],'big')==len(body)-5
            payload=json.loads(body[5:])
            assert payload['conversationId']==sid
            assert payload['disableRehydration'] is (payload['subscriberId']!='sessiondock-history')
            for key in ('initialStepsPageBounds','initialGeneratorMetadatasPageBounds','initialExecutorMetadatasPageBounds'):
                assert payload[key]=={'startIndex':1,'endIndexExclusive':1}
            mode=(root/'context-mode').read_text().strip() if (root/'context-mode').exists() else ''
            if mode=='reject':
                self.send_response(503);self.end_headers();return
            usage=json.loads((root/'context-usage.json').read_text()) if (root/'context-usage.json').exists() else None
            update={'conversationId':sid if mode!='wrong-sid' else 'unrelated','contextWindowUsage':usage}
            foreground=root/'foreground-status'
            if foreground.exists():
                states=foreground.read_text().strip().split(',')
                if len(states)==1: states*=3
                update.update(zip(('status','executableStatus','executorLoopStatus'),
                                  ('CASCADE_RUN_STATUS_'+state for state in states)))
            data=json.dumps({'update':update}).encode()
            framed=bytes([2 if mode=='end' else 0])+len(data).to_bytes(4,'big')+data
            self.send_response(200);self.send_header('Content-Type','application/connect+json');self.end_headers()
            # Split the envelope header and leave the stream open: readers must
            # finish after one complete state frame, not wait for HTTP EOF.
            self.wfile.write(framed[:3]);self.wfile.flush()
            threading.Event().wait(.01)
            self.wfile.write(framed[3:]);self.wfile.flush()
            threading.Event().wait(6)
            return
        payload=json.loads(body)
        if self.path.endswith('/GetCascadeModelConfigData'):
            assert self.headers.get('x-codeium-csrf-token')==option('--csrf_token')
            if (root/'model-catalog-truncated').exists():
                self.send_response(200);self.end_headers();self.wfile.write(b'{truncated');return
            models=[row.split('\t') for row in model_catalog().splitlines()]
            rows=[{'modelId':row[0],'label':row[1],'modelOrAlias':{'model':'MODEL_TEST_'+str(i)}} for i,row in enumerate(models)]
            self.send_response(200);self.end_headers();self.wfile.write(json.dumps({'clientModelConfigs':rows}).encode());return
        if self.path.endswith('/ForkConversation'):
            assert self.headers.get('x-codeium-csrf-token')==option('--csrf_token')
            assert payload['sourceCascadeId']==sid and payload['targetForkWorkspace']=='FORK_TARGET_CURRENT_WORKSPACE'
            boundary=payload['forkAtStepIndex']
            child=str(uuid.uuid4())
            with sqlite3.connect(native/'conversations'/f'{child}.db') as fork:
                connection.backup(fork)
                if boundary>=0:
                    fork.execute('DELETE FROM steps WHERE idx>?',(boundary,))
                    fork.execute('UPDATE fixture_steps SET next_index=?',(boundary+1,))
            child_logs=native/'brain'/child/'.system_generated/logs'
            child_logs.mkdir(parents=True)
            lines=transcript.read_text().splitlines(keepends=True) if transcript.exists() else []
            child_logs.joinpath('transcript_full.jsonl').write_text(''.join(
                line for line in lines if boundary<0 or json.loads(line)['step_index']<=boundary))
            with sqlite3.connect(native/'conversation_summaries.db') as catalog:
                catalog.execute('INSERT INTO conversation_summaries SELECT ?,title,last_modified_time,workspace_uris,?,status,?,agent_name FROM conversation_summaries WHERE conversation_id=?',
                                (child,sid,boundary+1 if boundary>=0 else index,sid))
            record({'kind':'fork','sid':sid,'new_sid':child,'fork_at':boundary})
            self.send_response(200);self.end_headers();self.wfile.write(json.dumps({'newCascadeId':child}).encode());return
        if self.path.endswith('/RevertToCascadeStep'):
            assert self.headers.get('x-codeium-csrf-token')==option('--csrf_token')
            assert payload['cascadeId']==sid and payload['conversationOnly'] is True
            if (root/'reject-rewind').exists():
                self.send_response(409);self.end_headers()
                self.wfile.write(json.dumps({'message':'原生拒绝回退测试'}).encode());return
            index=rewound_index=payload['stepIndex']+1
            connection.execute('DELETE FROM steps WHERE idx>=?',(index,))
            connection.execute('UPDATE fixture_steps SET next_index=?',(index,));connection.commit()
            record({'kind':'revert','sid':sid,'pid':os.getpid(),'first_removed':index})
            self.send_response(200);self.end_headers();self.wfile.write(b'{}');return
        if self.path.endswith('/UpdateConversationAnnotations'):
            assert self.headers.get('x-codeium-csrf-token')==option('--csrf_token')
            assert payload['cascadeId']==sid and payload['mergeAnnotations'] is True
            title=payload['annotations']['title']
            record({'kind':'rename','sid':sid,'pid':os.getpid(),'title':title})
            if title=='reject rename':
                self.send_response(400);self.end_headers();self.wfile.write(b'{}');return
            while (root/'rename-hold').exists():threading.Event().wait(0.02)
            with sqlite3.connect(native/'conversation_summaries.db') as catalog:
                catalog.execute('UPDATE conversation_summaries SET title=? WHERE conversation_id=?',(title,sid))
            self.send_response(200);self.end_headers();self.wfile.write(b'{}');return
        if self.path=='/exa.language_server_pb.LanguageServerService/SendUserCascadeMessage':
            assert self.headers.get('x-codeium-csrf-token')==option('--csrf_token')
            assert payload['cascadeId']==sid
            assert payload.get('deliveryStrategy')=='MESSAGE_DELIVERY_STRATEGY_NEXT_INVOCATION',payload
            assert isinstance(payload.get('clientMessageId'),str) and payload['clientMessageId'],payload
            assert isinstance(payload.get('items'),list) and len(payload['items'])==1,payload
            planner=payload.get('cascadeConfig',{}).get('plannerConfig',{})
            enum=planner.get('planModel')
            if (root/'executor-needs-model').exists() and not enum:
                # Agy acknowledges asynchronous input before constructing its executor.
                record({'kind':'executor-error','request_id':payload['clientMessageId'],
                        'error':'failed to construct executor: plan model not specified'})
                self.send_response(400 if payload.get('blocking') else 200)
                self.end_headers();self.wfile.write(b'{}');return
            global control_model
            if enum:
                assert planner['requestedModel']=={'model':enum},planner
                model_index=int(enum.removeprefix('MODEL_TEST_'))
                control_model=model_catalog().splitlines()[model_index].split('\t')[0]
            if 'item' in payload['items'][0]:
                command={'item':{'slashCommand':{'info':{'name':'compact','type':'SLASH_COMMAND_TYPE_SYSTEM'}}}}
                assert payload['items']==[command] and payload['blocking'] and payload['propagateError'],payload
                record({'kind':'compact','sid':sid,'pid':os.getpid(),'request_id':payload['clientMessageId'],
                        'plan_model':enum,'model':control_model})
                until=time.monotonic()+20
                while (root/'compact-hold').exists() and time.monotonic()<until:
                    threading.Event().wait(0.02)
                if not (root/'compact-no-checkpoint').exists():
                    connection.execute('INSERT INTO steps (idx,step_type,status,step_format) VALUES (?,23,3,0)',(index,))
                    advance()
                    (root/'context-usage.json').write_text(json.dumps({
                        'estimatedTokensUsed':32000,'maxContextTokens':256000,'estimatedAfterCompaction':True}))
                self.send_response(200);self.end_headers();self.wfile.write(b'{}');return
            steer_text=payload['items'][0]['text']
            mode=(root/'steer-mode').read_text().strip() if (root/'steer-mode').exists() else ''
            record({'kind':'steer','sid':sid,'pid':os.getpid(),'text':steer_text,
                    'request_id':payload['clientMessageId'],'delivery_strategy':payload['deliveryStrategy'],
                    'mode':mode,'model':control_model,'plan_model':enum})
            while (root/'steer-delay').exists():threading.Event().wait(0.02)
            if steer_text=='reject steer' or mode=='reject':
                self.send_response(503);self.end_headers();self.wfile.write(b'{}');return
            if steer_text=='unknown steer' or mode=='drop':
                self.send_response(200);self.end_headers();self.wfile.write(b'{truncated');return
            steered_queue.put((payload['clientMessageId'],steer_text))
            self.send_response(200);self.end_headers();self.wfile.write(b'{}');return
        assert self.path=='/exa.language_server_pb.LanguageServerService/CancelCascadeInvocation'
        assert self.headers.get('x-codeium-csrf-token')==option('--csrf_token')
        assert payload=={'cascadeId':sid,'killBackgroundTasks':False,'notifyParent':False}
        mode=(root/'interrupt-mode').read_text() if (root/'interrupt-mode').exists() else ''
        record({'kind':'cancel','sid':sid,'pid':os.getpid(),'mode':mode})
        if mode == 'reject':
            self.send_response(503);self.end_headers();self.wfile.write(b'{}');return
        if mode == 'hold-result': cancelled_with_result_pending.set()
        elif mode != 'pending': cancelled.set()
        self.send_response(200);self.end_headers();self.wfile.write(b'{}')
control_model=option('--model')
control=ThreadingHTTPServer(('127.0.0.1',0),ControlHandler)
threading.Thread(target=control.serve_forever,daemon=True).start()
if option('--log-file'):
    Path(option('--log-file')).write_text(f'Starting language server process with pid {os.getpid()}\nLanguage server listening on random port at {control.server_port} for HTTP\n')
delay_file=root/'init-delay'
if delay_file.exists() and not option('--conversation'):
    delay=float(delay_file.read_text())
    delay_file.unlink()
    threading.Event().wait(delay)
init_sid='a7600000-0000-4000-8000-999999999999' if (root/'wrong-sid').exists() else sid
init=dict(cwd=os.getcwd(),permission_mode='request-review',tools=['view_file','run_command'])
if (root/'alternate-init-cwd').exists():
    init['cwd'] += os.sep + '.'
model=option('--model') or ((root/'init-model').read_text() if (root/'init-model').exists() else None)
if model:init['model']=model
emit({'event':'init','conversation_id':init_sid,'init':init})
malformed_error='Your previous response contained an improperly formatted function call: Malformed function call: Failed to parse function call: Function call is empty - no input to parse.\nPlease retry with a properly formatted function call\nRetries remaining: 3'
stream_error='The stream was interrupted. Please continue the task you were working on.'
first_input=True
for line in sys.stdin:
    message=json.loads(line)
    assert message['event']=='user',message
    text=message['message']['content']
    record({'kind':'input','sid':sid,'text':text,'model':option('--model'),'settings':option('--settings'),'effort':option('--effort'),'mode':option('--mode'),'pid':os.getpid()})
    if text=='hold:interrupt-before-input':
        # The pipe has accepted the message, but Agy has not forwarded it
        # to the conversation. An early cancel returns 200 without stopping it.
        deadline=time.monotonic()+20
        while not (root/'release'/'interrupt-input-ready').exists():
            if time.monotonic()>deadline:sys.exit('fixture input hold timeout')
            threading.Event().wait(0.02)
    cancelled.clear()
    resumed=index>0
    while not steered_queue.empty():
        _,carry_text=steered_queue.get_nowait()
        native_record('USER_INPUT','<USER_REQUEST>\n'+carry_text+'\n</USER_REQUEST>')
        step('user_input',state='DONE');advance()
    content='<USER_REQUEST>\n'+text+'\n</USER_REQUEST>'
    if (root/'model-notice').exists():
        content+='\n<USER_SETTINGS_CHANGE>\n'+(root/'model-notice').read_text()+'\n</USER_SETTINGS_CHANGE>'
    rewind_prompt=text=='/swarm hold:rewind-echo'
    rewind_reply=rewind_prompt and (root/'rewind-reply-delay').exists()
    rewind_created='2026-10-18T00:01:00Z'
    after_rewind_clock = {'created_at':'2026-10-18T00:02:00Z'} if text in (
        'hold:rewind-foreground','继续使用同一个 Agy 实例') else {}
    native_record('USER_INPUT',content,input_text=text,
                  **({'created_at':rewind_created, 'client_message_id':str(uuid.uuid4())}
                     if rewind_reply else after_rewind_clock))
    # A reused index can be persisted without another headless notification.
    if index!=rewound_index and not (text=='hold:foreground' and (root/'omit-foreground-echo').exists()):
        step('user_input',state='DONE')
    rewound_index=None
    advance()
    if first_input and resumed:
        native_record('SYSTEM_MESSAGE','<SYSTEM_MESSAGE>\n[Message] timestamp=2026-10-20T06:32:23Z sender=system priority=MESSAGE_PRIORITY_LOW content=[Notice] Native runtime restarted; background tasks have stopped.\n</SYSTEM_MESSAGE>')
        step('system_message',state='DONE');advance()
    first_input=False
    if text=='Dispatch through SessionDock CLI':
        dispatch=json.loads((root/'operator-dispatch.json').read_text())
        receipt=subprocess.run(dispatch['argv'],env=dispatch['env'],capture_output=True,text=True,timeout=30)
        record(dict(kind='operator-dispatch',code=receipt.returncode,stdout=receipt.stdout,stderr=receipt.stderr))
    if text=='hold:swarm-model':
        intro='The following is a <SYSTEM_MESSAGE> not actually sent by the user. It is provided by the system as important information to pay attention to.\n\n'
        def switch_notice(model):
            return intro+'<SYSTEM_MESSAGE>\nYou switched to the model '+model+'. Continue coordinating the swarm from where you left off.\n</SYSTEM_MESSAGE>'
        def gate(token):
            deadline=time.monotonic()+60
            while not (root/'release'/token).exists():
                if time.monotonic()>deadline:raise RuntimeError('fixture swarm gate: '+token)
                threading.Event().wait(0.02)
        # Tool output can quote the exact notice. A coordinator can also
        # switch a different member without changing its own model.
        native_record('GENERIC',switch_notice('synthetic-relay-high'))
        step('tool',state='DONE',tool_name='swarm');advance()
        native_record('SYSTEM_MESSAGE',intro+'<SYSTEM_MESSAGE>\nSwarm member worker switched to the model synthetic-relay-high.\n</SYSTEM_MESSAGE>',source='SYSTEM')
        step('system_message',state='DONE');advance()
        gate('swarm-first-switch')
        native_record('SYSTEM_MESSAGE',switch_notice('synthetic-agy-high'),source='SYSTEM')
        step('system_message',state='DONE');advance()
        gate('swarm-second-switch')
        # The replacement executor writes transcript output. The original
        # hosted headless stream never receives this step.
        native_record('SYSTEM_MESSAGE',switch_notice('synthetic-relay-high'),source='SYSTEM')
        advance()
        gate('swarm-finish')
        while not steered_queue.empty():
            steer_id,steer_text=steered_queue.get_nowait()
            native_record('USER_INPUT','<USER_REQUEST>\n'+steer_text+'\n</USER_REQUEST>',client_message_id=steer_id)
            step('user_input',state='DONE');advance()
        native_record('PLANNER_RESPONSE','Swarm continued on the new model.')
        step('agent_response',state='DONE');advance()
        with sqlite3.connect(native/'conversation_summaries.db') as catalog:
            catalog.execute('UPDATE conversation_summaries SET step_count=? WHERE conversation_id=?',(index,sid))
        result('SUCCESS','Swarm continued on the new model.')
        continue
    if text.startswith('__TOOL_BATCH__ '):
        record_tool_batch(text.split()[-1])
        continue
    if text.startswith('__QUESTIONS__ '):
        result_lines={'blank':'A1: \nA2: \nA3: ', 'skipped':'A1: User Skipped\nA2: User Skipped\nA3: User Skipped',
                      'answered':'A1: 已确认\nA2: User Skipped\nA3: User Skipped'}
        variant=text.split()[-1]
        record_tool_batch(variant,result_lines[variant])
        continue
    if text=='__TASK_NOTICES__':
        for task,code in [('task-196',0),('task-197',2)]:
            sender=sid+'/'+task
            output='\n'.join('synthetic task output '+str(i) for i in range(40))
            notice='Task id "'+sender+'" finished with result:\nCommand exited with code '+str(code)+'.\n\nCommand output:\n'+output
            native_record('SYSTEM_MESSAGE','<SYSTEM_MESSAGE>\n[Message] timestamp=2026-10-20T06:32:23Z sender='+sender+' priority=MESSAGE_PRIORITY_HIGH content='+notice+'\n</SYSTEM_MESSAGE>')
            step('system_message',state='DONE');advance()
        answer='后台命令通知已记录；会话仍可继续发送。'
        native_record('PLANNER_RESPONSE',answer)
        step('agent_response',state='DONE');advance()
        result('SUCCESS',answer)
        continue
    if text in('__DESCENDANT_PIPE__','__DESCENDANT_GROUP_PIPE__'):
        # The group variant leaves the native process group, as Kiro's worker does.
        descendant=subprocess.Popen([sys.executable,'-c','import time; time.sleep(120)'],
            process_group=0 if text=='__DESCENDANT_GROUP_PIPE__' else None)
        record({'kind':'descendant','sid':sid,'pid':descendant.pid,'parent_pid':os.getpid()})
        os._exit(0)
    if text=='__CRASH__':os._exit(7)
    if text=='__ERROR__':
        print('synthetic transport diagnostic api_key='+os.environ['AGY_SDK_FAKE_KEY'],file=sys.stderr,flush=True)
        result('ERROR',error='synthetic native error');continue
    if text.startswith('__MALFORMED_'):
        if text=='__MALFORMED_SEED__':
            native_record('ERROR_MESSAGE','Error: '+malformed_error,error=malformed_error)
            step('error_message',state='DONE');advance()
            result('ERROR',error=malformed_error);continue
        if text in ('__MALFORMED_CURRENT__','__MALFORMED_DIFFERENT__'):
            current_error=malformed_error if text=='__MALFORMED_CURRENT__' else 'different current failure'
            native_record('ERROR_MESSAGE','Error: '+current_error,error=current_error)
            step('error_message',state='DONE');advance()
        answer='本轮完整回复：历史函数调用错误未污染本轮。'
        native_record('PLANNER_RESPONSE',answer)
        step('agent_response',state='DONE');advance()
        result('ERROR', 'mismatched response' if text=='__MALFORMED_MISMATCH__' else answer, malformed_error)
        continue
    if text in ('__HISTORICAL_ERROR__', '__HISTORICAL_WITH_CURRENT_ERROR__'):
        if text=='__HISTORICAL_WITH_CURRENT_ERROR__':
            native_record('ERROR_MESSAGE','Current turn failed',error='synthetic current turn failure')
            step('error_message',state='DONE');advance()
        answer='本轮完整回复：历史错误未污染本轮。'
        native_record('PLANNER_RESPONSE',answer)
        step('agent_response',state='DONE');advance()
        result('ERROR',answer+'\n',stream_error)
        continue
    if text in ('__RECOVERED_API_RETRY__', '__RECOVERED_API_MULTI_RETRY__',
                '__HISTORICAL_AFTER_MULTI_RETRY__', '__UNRECOVERED_API_RETRY__',
                '__API_RETRY_WITH_OTHER_ERROR__'):
        retry_err1='API error (attempt 1): request failed: Post "https://daily-cloudcode-pa.googleapis.com/v1internal:streamGenerateContent?alt=sse": unexpected EOF'
        retry_err2='API error (attempt 2): request failed: Post "https://daily-cloudcode-pa.googleapis.com/v1internal:streamGenerateContent?alt=sse": unexpected EOF'
        if text!='__HISTORICAL_AFTER_MULTI_RETRY__':
            native_record('ERROR_MESSAGE','',error=retry_err1)
            step('error_message',state='DONE',duration_seconds=0);advance()
        if text in ('__RECOVERED_API_MULTI_RETRY__','__UNRECOVERED_API_RETRY__'):
            native_record('ERROR_MESSAGE','',error=retry_err2)
            step('error_message',state='DONE',duration_seconds=0);advance()
        if text=='__API_RETRY_WITH_OTHER_ERROR__':
            other_err='model output error: model output must contain either output text or tool calls'
            native_record('ERROR_MESSAGE','',error=other_err)
            step('error_message',state='DONE',duration_seconds=0);advance()
        if text=='__UNRECOVERED_API_RETRY__':
            result('ERROR','',retry_err2)
            continue
        answer='本轮完整回复：原生瞬时 API 重试已恢复完成。'
        native_record('PLANNER_RESPONSE',answer)
        step('agent_response',state='DONE');advance()
        result('ERROR','先前工具步骤\n'+answer+'\n',retry_err1)
        continue
    if text in ('__RECOVERED_STREAM__', '__UNRECOVERED_STREAM__') or text.startswith('好，请在独立工作区'):
        error=stream_error
        native_record('PLANNER_RESPONSE','正在核对审计结果。')
        step('agent_response',state='DONE');advance()
        native_record('ERROR_MESSAGE','Error: '+error,error=error)
        step('error_message',state='DONE');advance()
        answer='正在核对审计结果。'
        if text!='__UNRECOVERED_STREAM__':
            answer='已完成审计与修改，并完成验证。\n\n最终结果：所有指定检查通过，原生运行时继续保留。'
            native_record('PLANNER_RESPONSE',answer)
            step('agent_response',state='DONE');advance()
        result('ERROR','先前流式片段\n'+answer+'\n',error)
        continue
    if text=='__ARTIFACT__':
        artifact=native/'brain'/sid/'codebase_audit_report.md'
        artifact.write_text('# SessionDock 全量代码审计报告\n\n## 审计结论\n\n完整报告正文：保留运行中的子代理，修复文档链接。\n')
        answer='完整报告：**[SessionDock 全量代码审计报告 (codebase_audit_report.md)]('+artifact.as_uri()+')**'
        native_record('PLANNER_RESPONSE',answer)
        step('agent_response',state='DONE');advance()
        result('SUCCESS',answer)
        continue
    if text=='__BACKGROUND__':
        native_record('PLANNER_RESPONSE','后台任务已启动。')
        step('agent_response',state='DONE');advance()
        delayed_index=index
        step('system_message',state='DONE');advance()
        result('SUCCESS','后台任务已启动。')
        def background():
            deadline=time.monotonic()+25
            while not (root/'release/background').exists():
                if time.monotonic()>deadline:return
                threading.Event().wait(0.02)
            native_record('SYSTEM_MESSAGE','<SYSTEM_MESSAGE>\n[Message] timestamp=2026-10-20T06:32:23Z sender=fixture-subagent priority=MESSAGE_PRIORITY_LOW content=回合结束后补齐的原生系统正文。\n</SYSTEM_MESSAGE>',step_index=delayed_index)
            native_record('SYSTEM_MESSAGE','<SYSTEM_MESSAGE>\n[Message] timestamp=2026-10-20T06:32:23Z sender=fixture-subagent priority=MESSAGE_PRIORITY_HIGH content=后台子代理已完成审计，运行时未重启。\n</SYSTEM_MESSAGE>')
            step('system_message',state='DONE');advance()
        threading.Thread(target=background,daemon=True).start()
        continue
    if text=='__METADATA_ONLY__':
        # Real Agy can emit only a step identity/status, with all body text in
        # the native transcript. Persist one body after its notification too.
        step('system_message',state='DONE',duration_seconds=0.000375701)
        threading.Event().wait(0.5)
        native_record('SYSTEM_MESSAGE','<SYSTEM_MESSAGE>\n[Message] timestamp=2026-10-20T05:50:41Z sender=system priority=MESSAGE_PRIORITY_LOW content=服务重启后，请核对子代理状态再继续审计。\n</SYSTEM_MESSAGE>')
        advance()
        native_record('PLANNER_RESPONSE','',thinking='核对已有子代理的状态与历史记录。')
        step('agent_response',state='DONE');advance()
        # An empty planner record still has no visible assistant bubble.
        native_record('PLANNER_RESPONSE','')
        step('agent_response',state='DONE');advance()
        answer='已接续原会话，正在核对各项审计结果。'
        native_record('PLANNER_RESPONSE',answer)
        step('agent_response',state='DONE');advance()
        step('tool',state='ACTIVE',tool_name='manage_subagents',tool_info={'name':'manage_subagents','parameters':{'Action':'list'}})
        step('tool',state='DONE',tool_name='manage_subagents',tool_info={'output':'全部子代理状态已核对。'});advance()
        deadline=time.monotonic()+25
        while not (root/'release/metadata-only').exists():
            if time.monotonic()>deadline:result('ERROR',error='fixture metadata hold timeout');sys.exit(1)
            threading.Event().wait(0.02)
        result('SUCCESS',answer)
        continue
    if text=='__LONG_APPEND__':
        body='Agy e\u0301🙂 长正文 ' * 9000 + '长正文起点'
        step('agent_response',state='ACTIVE',text_delta=body)
        gate=root/'release/agy-append'
        for part in range(5):
            deadline=time.monotonic()+30
            while time.monotonic()<deadline:
                if gate.exists() and int(gate.read_text() or '-1') >= part:
                    break
                time.sleep(.02)
            else:
                result('ERROR',error='fixture append timeout');break
            if part==2:
                body=body.replace('🙂','🙃',1)
                step('agent_response',state='ACTIVE',text=body,usage={'output_tokens':part})
            elif part<4:
                chunk=f' 增量{part:02d}界🙂'
                body+=chunk
                step('agent_response',state='ACTIVE',text_delta=chunk,usage={'output_tokens':part})
            else:
                native_record('PLANNER_RESPONSE',body)
                step('agent_response',state='DONE');advance()
                result('SUCCESS',body)
        continue
    if text=='__WHITESPACE_REPLY__':
        streamed='分块回复保留 Markdown 缩进'
        native_record('PLANNER_RESPONSE','\n\n    '+streamed)
        step('agent_response',state='ACTIVE',text_delta='\n\n    ')
        step('agent_response',state='DONE',text_delta=streamed);advance()
        answer='从原生记录补齐正文。'
        native_record('PLANNER_RESPONSE',answer)
        step('agent_response',state='DONE',text_delta='\n');advance()
        result('SUCCESS',answer)
        continue
    if text=='__WHITESPACE_RESULT__':
        native_record('PLANNER_RESPONSE','\n')
        step('agent_response',state='ACTIVE',text_delta='\n')
        step('agent_response',state='DONE',text_delta='\n');advance()
        native_record('PLANNER_RESPONSE',' \t')
        step('agent_response',state='DONE');advance()
        result('SUCCESS','最终回执中的回复补齐正文。')
        continue
    if rewind_reply:
        # The old SQLite row can still be visible when the new user step
        # appears. The replacement reply then reaches SQLite before JSONL.
        advance()
        answer='回退后的新回复。'
        native_record('PLANNER_RESPONSE','',created_at='2026-10-18T00:00:00Z',defer_transcript=True)
        step('agent_response',state='DONE')
        record({'kind':'rewind-reply-pending','sid':sid,'step_index':index})
        deadline=time.monotonic()+25
        while not (root/'release/rewind-reply-db').exists():
            if time.monotonic()>deadline:sys.exit('fixture rewind DB hold timeout')
            threading.Event().wait(0.02)
        native_record('PLANNER_RESPONSE',answer,created_at=rewind_created,defer_transcript=True)
        record({'kind':'rewind-reply-in-db','sid':sid})
        while not (root/'release/rewind-reply').exists():
            if time.monotonic()>deadline:sys.exit('fixture rewind reply hold timeout')
            threading.Event().wait(0.02)
        native_record('PLANNER_RESPONSE',answer,created_at=rewind_created)
        advance()
        result('SUCCESS',answer)
        continue
    if rewind_prompt:
        text='hold:rewind-echo'
        from datetime import datetime, timezone
        stamp=datetime.now(timezone.utc).isoformat()
        for prompt in ('核对报告','检查任务进度'):
            task=f'Created At: {stamp}\nTool is running as a background task with task id: {sid}/task-{index}\nTask Description: Timer: 1h, Prompt: {prompt}'
            native_record('GENERIC',task,created_at=stamp,status='RUNNING')
            advance()
    if text.startswith('hold:'):
        token=text.split(':',1)[1]
        assert Path(token).name==token
        progress='Agy running '+token+' '
        held_step=index
        step('agent_response',state='ACTIVE',text_delta=progress)
        if token=='foreground':
            native_record('PLANNER_RESPONSE',progress)
            step('agent_response',state='DONE');advance()
            native_record('PLANNER_RESPONSE','\n')
            step('agent_response',state='ACTIVE',text_delta='\n')
            step('agent_response',state='DONE',text_delta='\n');advance()
        steered_seen=False
        deadline=time.monotonic()+(55 if token in ('foreground','cancel-fifo','rewind-foreground') else 25)
        while not (root/'release'/token).exists() and not cancelled.is_set():
            if cancelled_with_result_pending.is_set():
                cancelled_with_result_pending.clear()
                native_record('ERROR_MESSAGE',stream_error,error=stream_error,**after_rewind_clock)
                step('error_message',state='DONE');advance()
            if not (root/'steer-echo-delay').exists() and delayed_steps:
                for event in delayed_steps:emit(event)
                delayed_steps.clear()
            if not (root/'steer-consume-delay').exists() and not steered_queue.empty():
                if not steered_seen and token!='foreground':
                    native_record('PLANNER_RESPONSE',progress)
                    step('agent_response',state='DONE',text_delta='');advance()
                steered_seen=True
                while not steered_queue.empty() and not (root/'steer-consume-delay').exists():
                    steer_id,steer_text=steered_queue.get_nowait()
                    native_record('USER_INPUT','<USER_REQUEST>\n'+steer_text+'\n</USER_REQUEST>',client_message_id=steer_id)
                    step('user_input',state='DONE');advance()
                    steer_reply='Agy steered: '+steer_text
                    native_record('PLANNER_RESPONSE',steer_reply)
                    step('agent_response',state='DONE',text_delta=steer_reply);advance()
                    deadline=time.monotonic()+45
            if time.monotonic()>deadline:result('ERROR',error='fixture hold timeout');sys.exit(1)
            threading.Event().wait(0.02)
        if cancelled.is_set():
            record({'kind':'turn_cancelled','sid':sid,'pid':os.getpid()})
            native_record('PLANNER_RESPONSE','Agy running '+token+' ',status='ERROR')
            step('agent_response',state='ERROR');advance()
            result('CANCELED',error='synthetic native cancellation')
            continue
        if token=='neon-capacity':
            error='HTTP 503: No capacity available for model '+option('--model')
            native_record('ERROR_MESSAGE',error,error=error)
            step('error_message',state='DONE');advance()
            result('ERROR',error=error)
            continue
        if token=='rewind-foreground':
            emit({'event':'step_update','step_update':dict(conversation_id=sid,step_index=held_step,
                step_type='agent_response',state='DONE',text='已回退的迟到正文')})
            result('ERROR','已回退的迟到正文','synthetic native cancellation')
            continue
        if steered_seen:
            if token=='foreground':
                answer=steer_reply
            else:
                answer='finished '+token
                native_record('PLANNER_RESPONSE',answer)
                step('agent_response',state='DONE',text_delta=answer);advance()
            with sqlite3.connect(native/'conversation_summaries.db') as catalog:
                catalog.execute('UPDATE conversation_summaries SET step_count=?,last_modified_time=? WHERE conversation_id=?',(index,'2026-10-18T00:00:01Z',sid))
            if token=='foreground':
                for event in delayed_steps:emit(event)
                delayed_steps.clear()
                result('ERROR',answer,stream_error)
                (root/'foreground-result-written').touch()
            elif token=='cancel-fifo':
                result('ERROR',answer,stream_error)
            else:
                result('SUCCESS',answer)
            continue
        step('agent_response',state='DONE',text_delta='finished '+token);advance()
        if token=='offline-times':
            step('agent_response',state='DONE',text_delta='New message produced while node is offline');advance()
        answer='Agy running '+token+' finished '+token
    else:
        step('tool',state='ACTIVE',tool_name='view_file',tool_info={'name':'view_file','parameters':{'AbsolutePath':str(Path.cwd()/'synthetic.txt')}})
        step('tool',state='DONE',tool_name='view_file',tool_info={'output':'synthetic tool output'})
        advance()
        step('agent_response',state='ACTIVE',text_delta='Synthetic Agy reply: ')
        step('agent_response',state='DONE',text_delta=text);advance()
        answer='Synthetic Agy reply: '+text
    native_record('PLANNER_RESPONSE',answer,step_index=index-1,**after_rewind_clock)
    with sqlite3.connect(native/'conversation_summaries.db') as catalog:
        catalog.execute('UPDATE conversation_summaries SET step_count=?,last_modified_time=? WHERE conversation_id=?',(index,'2026-10-18T00:00:01Z',sid))
    result('SUCCESS',answer)
connection.close()
if not option('--conversation') and (root/'linger-after-create').exists():
    record({'kind':'create-eof','sid':sid,'pid':os.getpid()})
    threading.Event().wait(60)
"""


class AgyFixture:
    def __init__(self, root: Path, host_binary: Path):
        from sdkhost_fixtures import register_private_sdkhosts
        self.root = root.resolve()
        register_private_sdkhosts(self.root)
        for name in ('home', 'work', 'host', 'ledger', 'state', 'mirror', 'proc',
                     'release', 'claude', 'codex', 'grok', 'opencode', 'bin'):
            (root / name).mkdir(mode=0o700, exist_ok=True)
        self.work = root / 'work'
        self.native = root / 'home/.gemini/antigravity-cli'
        self.native.mkdir(parents=True, mode=0o700)
        self.mirror = root / 'mirror'
        self.proc = root / 'proc'
        (self.proc / 'stat').write_text('btime 1700000000\n')
        self.executable = root / 'bin/agy'
        self.executable.write_text('#!' + str(Path(sys.executable).resolve()) + '\n' + FAKE)
        self.executable.chmod(0o700)
        self.env = {'HOME': str(root / 'home'), 'PATH': '/usr/bin:/bin',
                    'LANG': 'C.UTF-8', 'AGY_SDK_FIXTURE': str(root),
                    'AGY_SDK_FAKE_KEY': 'synthetic-key-must-be-redacted',
                    'XDG_CONFIG_HOME': str(root / 'home/config'),
                    'XDG_CACHE_HOME': str(root / 'home/cache'),
                    'XDG_DATA_HOME': str(root / 'home/data')}
        self.launcher = root / 'launcher.json'
        self.launcher.write_text(json.dumps({'schema': 2, 'host_binary': str(host_binary),
            'host_dir': str(root / 'host'), 'adapters': [], 'profiles': [
                {'id': 'agy-sdk-fixture', 'source': 'agy', 'executable': str(self.executable),
                 'args': [], 'env': self.env}]}))
        self.launcher.chmod(0o600)
        self.extra_env = {'SESSIONDOCK_NATIVE_SDKS': 'auto', 'SESSIONDOCK_AGY_HOME': str(self.native),
                          'SESSIONDOCK_AGY_ROOT': str(self.mirror),
                          'SESSIONDOCK_OPENCODE_ROOT': str(root / 'opencode'),
                          'SESSIONDOCK_OPENCODE_DB': str(root / 'opencode/empty.db'),
                          'SESSIONDOCK_PROC_ROOT': str(self.proc)}
        self.seed(SID)

    def seed(self, sid):
        (self.native / 'conversations').mkdir(exist_ok=True)
        with sqlite3.connect(self.native / 'conversations' / (sid + '.db')) as connection:
            connection.execute('CREATE TABLE fixture_steps (next_index INTEGER)')
            connection.execute('INSERT INTO fixture_steps VALUES (2)')
        connection.close()
        with sqlite3.connect(self.native / 'conversation_summaries.db') as connection:
            connection.execute(SCHEMA)
            connection.execute('INSERT INTO conversation_summaries VALUES (?,?,?,?,?,?,?,?)',
                (sid, TITLE, '2026-10-18T00:00:00Z', json.dumps([self.work.as_uri()]), '', 'IDLE', 2, ''))
        connection.close()
        logs = self.native / 'brain' / sid / '.system_generated/logs'
        logs.mkdir(parents=True)
        logs.joinpath('transcript_full.jsonl').write_text('\n'.join(json.dumps(row) for row in [
            {'type': 'USER_INPUT', 'step_index': 0, 'status': 'DONE', 'content': '<USER_REQUEST>earlier user</USER_REQUEST>'},
            {'type': 'PLANNER_RESPONSE', 'step_index': 1, 'status': 'DONE', 'content': 'earlier Agy answer'}]) + '\n')

    def events(self):
        path = self.root / 'native-events.jsonl'
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def inputs(self, text=None):
        return [event for event in self.events() if event['kind'] == 'input'
                and (text is None or event['text'] == text)]

    def steers(self, text=None):
        return [event for event in self.events() if event['kind'] == 'steer'
                and (text is None or event['text'] == text)]

    def release(self, token):
        (self.root / 'release' / token).touch()

    def occupy(self, sid=SID):
        """Synthetic fd evidence; no real unrelated process is started or signaled."""
        fd = self.proc / '424242/fd'
        fd.mkdir(parents=True, exist_ok=True)
        (fd / '3').symlink_to(self.native / 'conversations' / (sid + '.db'))

    def unoccupy(self):
        (self.proc / '424242/fd/3').unlink(missing_ok=True)
