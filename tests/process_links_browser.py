#!/usr/bin/env python3
"""Shared SSH attribution: isolated node pair/Hub, process consumers and Chromium."""

import argparse
import sqlite3
from contextlib import ExitStack, contextmanager
import json
from threading import Event, Thread
from pathlib import Path
import shutil
import socket
import subprocess
import os
import re
import tempfile
import time
from types import SimpleNamespace
from urllib.parse import urlencode

from playwright.sync_api import expect, sync_playwright
from history_fixtures import BINARY, Corpus, codex_row, isolated_server, get_json
from hub_fixtures import Hub, scoped
from node_auth_fixtures import node_env, TOKEN, free_port
from spawned_by_fixtures import START, proc_pid
from process_links_fixtures import counted_node, private_task_writer

WORKING = re.compile(r'\bturn-working\b')
START.update({900: 90_000, 910: 91_000, 920: 92_000, 930: 93_000, 940: 94_000})


def wait_for(function, timeout=20):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        value = function()
        if value:
            return value
        time.sleep(.15)
    raise AssertionError('SSH attribution timed out')


@contextmanager
def gpu_collector(root, receives_links=False):
    """Keep real collector attribution/lifetimes; inject only GPU measurements.

    The production collector intentionally disables NVIDIA reads for synthetic
    proc roots. This private socket models its separately refreshed GPU cache.
    """
    listener = socket.socket(socket.AF_UNIX)
    projections = []
    projection_errors = []
    listener.bind(str(root / 'gpu.sock'))
    listener.listen()

    def serve():
        while True:
            try:
                conn, _ = listener.accept()
            except OSError:
                return
            with conn:
                try:
                    request = conn.makefile('rb').readline()
                    with socket.socket(socket.AF_UNIX) as upstream:
                        upstream.settimeout(5)
                        upstream.connect(str(root / 'agent.sock'))
                        upstream.sendall(request)
                        response = json.loads(upstream.makefile('rb').readline())
                    decoded = json.loads(request)
                    if decoded.get('bindings_only') and response['ok']:
                        projections.append(decoded['op'])
                        if set(response['result']) != {'version', 'node_id', 'boot_id',
                                'supported', 'sampled_at', 'bindings'}:
                            projection_errors.append(decoded['op'])
                    if decoded['op'] == 'session_resources' and response['ok']:
                        # This wrapper injects per-process GPU samples into the full
                        # legacy response. The real compact projection is checked below.
                        assert 'metrics' in response['result'] and 'samples' not in response['result']
                        response = {'ok':False,'error':'invalid request'}
                    if decoded['op'] == 'resources' and response['ok']:
                        rows = [line.split(', ') for line in (root / 'gpu.csv').read_text().splitlines()]
                        data = response['result']
                        for sample in data['samples']:
                            devices = [row for row in rows if int(row[0]) == sample['process']['pid']]
                            sample['metrics']['gpu_devices'] = {'value':[r[1] for r in devices], 'status':'partial'}
                            sample['metrics']['gpu_memory_bytes'] = {'value':sum(int(r[2]) for r in devices)*1024**2, 'status':'partial'}
                        for key in ('gpu_devices', 'gpu_memory_bytes'):
                            data['metric_availability'][key] = {'value':None, 'status':'partial'}
                    conn.sendall(json.dumps(response).encode() + b'\n')
                except (OSError, ValueError):
                    pass

    worker = Thread(target=serve, daemon=True)
    worker.start()
    try:
        yield
        expected = {'report', 'catalog', 'publish'} if receives_links else {'report', 'catalog'}
        assert expected <= set(projections), projections
        assert not projection_errors, projection_errors
    finally:
        listener.close()


def collector_request(corpus, op, **fields):
    with socket.socket(socket.AF_UNIX) as sock:
        sock.settimeout(5)
        sock.connect(str(corpus.root / 'agent.sock'))
        sock.sendall(json.dumps({'op': op, **fields}).encode() + b'\n')
        with sock.makefile('rb') as response:
            line = response.readline()
            return json.loads(line), len(line)


def collector_result(corpus, op):
    return collector_request(corpus, op)[0]['result']


def check_retained_wire(corpus, node):
    full, full_bytes = collector_request(corpus, 'report', connection_cursor='')
    records = full['result']['connections']
    assert len(records) >= 1000
    delta, delta_bytes = collector_request(corpus, 'report', connection_cursor=full['connection_revision'])
    assert delta['connection_revision'] == full['connection_revision']
    assert not delta['result'].get('connections') and delta_bytes < full_bytes // 10
    plain = collector_result(corpus, 'report')
    assert plain['connections'] == records
    compact, compact_bytes = collector_request(corpus, 'session_resources',
        data={'session':{'node_id':node, 'source':'codex','sid':'parent'}, 'inclusive':True})
    assert compact['ok'] and 'samples' not in compact['result'] and 'process_count' in compact['result']['metrics']
    print(f'PASS real collector retained rows {len(records)}, first {full_bytes} B, same cursor {delta_bytes} B; session projection {compact_bytes} B', flush=True)


def thread_write_counter_browser(page, corpus, proc):
    """Real collector and resource refreshes; synthetic task counters are the oracle."""
    task = proc / '100/task'
    def read():
        result = collector_result(corpus, 'resources')
        return result['sampled_at'], next(x for x in result['samples'] if x['process']['pid']==100)['write_bytes']
    at, total=read(); assert total==0, (at,total)
    def observed(expected):
        nonlocal at
        page.get_by_role('button',name='刷新资源').click()
        value=wait_for(lambda: (lambda pair:pair if pair[0]>at and pair[1]==expected else None)(read()))
        at=value[0]
    def io(tid, amount): (task/str(tid)/'io').write_text(f'write_bytes: {amount}\n')
    mib=1024**2
    io(100,9*mib); io(101,10*mib)
    (proc/'100/io').write_text(f'write_bytes: {42*1024**4}\n')
    observed(2*mib)  # Parent's reaped-child total must be ignored.
    shutil.rmtree(task/'101'); observed(2*mib)
    io(100,10*mib); observed(3*mib)  # Thread exit must never reset process total.
    (task/'101').mkdir(); (task/'101/stat').write_text((task/'100/stat').read_text().replace(' 10000',' 20000'))
    io(101,1024*mib); observed(3*mib)  # Reused TID starts a new baseline.
    io(101,1025*mib); observed(4*mib)
    (task/'101/io').unlink();io(100,11*mib);observed(5*mib)
    io(101,2048*mib);io(100,12*mib);observed(6*mib)  # Recovery adds no unseen gap.
    (task/'100/io').unlink();(task/'101/io').unlink();observed(None)
    io(100,100*mib);io(101,3000*mib);observed(6*mib)
    io(100,101*mib);observed(7*mib)
    with private_task_writer(corpus.root) as child:
        real_task = task / str(child.pid)
        real_task.symlink_to(f'/proc/{child.pid}/task/{child.pid}')
        observed(7*mib)
        child.stdin.write('write\n'); child.stdin.flush()
        assert child.stdout.readline().strip() == 'written'
        observed(8*mib)
        child.stdin.write('write\n'); child.stdin.flush()
        assert child.stdout.readline().strip() == 'written'
        observed(9*mib)
        child.terminate(); child.wait(timeout=5)
        real_task.unlink()
        observed(9*mib)
    print('PASS browser task writes: child reaping, exited/reused threads, partial/unreadable counters and baselines',flush=True)


def usage_snapshots_browser(page, corpus, proc):
    """Refresh resources through Chromium while usage saves fail and recover."""
    database = corpus.root / 'agent-state.usage.sqlite3'
    sampled = []
    stop_reader = Event()

    def read_samples():
        while not stop_reader.is_set():
            sampled.append(collector_result(corpus, 'health')['sampled_at'])
            stop_reader.wait(.15)

    with sqlite3.connect(database) as db:
        db.execute('BEGIN IMMEDIATE')
        durable_at = json.loads(db.execute('SELECT data FROM usage_meta').fetchone()[0])['updated_at']
        reader = Thread(target=read_samples)
        reader.start()
        try:
            thread_write_counter_browser(page, corpus, proc)

            def failed_snapshot():
                page.get_by_role('button', name='刷新资源').click()
                view = collector_result(corpus, 'usage')
                return view if 'persistence_error' in view else None

            failed = wait_for(failed_snapshot, timeout=43)
            assert 'database is locked' in failed['persistence_error'], failed
            assert failed['updated_at'] > durable_at, failed
            assert any(row['storage_write_v2_bytes'] > 0 for row in failed['rows']), failed
            wait_for(lambda: collector_result(corpus, 'health')['sampled_at'] > failed['updated_at'] + 8)
            assert collector_result(corpus, 'usage') == failed
            assert json.loads(db.execute('SELECT data FROM usage_meta').fetchone()[0])['updated_at'] == durable_at
        finally:
            stop_reader.set()
            reader.join(timeout=6)
            db.rollback()
    assert not reader.is_alive()
    sample_times = sorted(set(sampled))
    assert sample_times[-1] > failed['updated_at'] + 6, sample_times
    intervals = [b - a for a, b in zip(sample_times, sample_times[1:])]
    assert len(intervals) >= 5 and max(intervals) < 6, intervals

    def recovered_snapshot():
        view = collector_result(corpus, 'usage')
        return view if 'persistence_error' not in view and view['updated_at'] > failed['updated_at'] else None

    recovered = wait_for(recovered_snapshot, timeout=40)
    with sqlite3.connect(database) as db:
        assert json.loads(db.execute('SELECT data FROM usage_meta').fetchone()[0])['updated_at'] == recovered['updated_at']
        assert [json.loads(row[0]) for row in db.execute('SELECT data FROM usage_rows ORDER BY key')] == recovered['rows']
        assert db.execute('SELECT max(end-start) FROM usage_gaps').fetchone()[0] < 10
    print(f'PASS SQLite writer contention, failed/recovered usage snapshots, max sample interval {max(intervals):.3f}s', flush=True)


def standalone_resources(browser, binary, corpus, proc, with_agent, screenshots=None):
    """Local identity and resources do not require a Hub authentication listener."""
    forbidden = socket.socket(socket.AF_UNIX)
    forbidden.bind(str(corpus.root / 'disabled.sock'))
    forbidden.listen()
    forbidden.setblocking(False)
    cases = [('auto', corpus.root / 'absent.sock', False),
             ('off', corpus.root / 'disabled.sock', False)]
    if with_agent:
        cases.append(('auto', corpus.root / 'gpu.sock', True))
    try:
        for mode, path, observed in cases:
            environment = {'SESSIONDOCK_NODE_ID_FILE': str(corpus.root / 'ids/node-id'),
                           'SESSIONDOCK_PROC_ROOT': str(proc),
                           'SESSIONDOCK_RESOURCE_AGENT_MODE': mode,
                           'SESSIONDOCK_RESOURCE_AGENT_SOCKET': str(path)}
            with isolated_server(corpus, binary, state_dir=corpus.root / 'state',
                                 extra_env=environment) as (base, opener):
                context = browser.new_context(service_workers='block')
                try:
                    page = context.new_page()
                    page.goto(base, wait_until='networkidle')
                    uid = corpus.uid('parent')
                    page.locator(f'#side .item[data-uid="{uid}"]').click()
                    expect(page.locator('#msgs')).to_contain_text('a parent')
                    meta = get_json(opener, base, '/api/meta')
                    assert meta['node_id'] == 'a' * 32 and meta['protocol'] == 0, meta
                    report = get_json(opener, base, '/api/process-links')
                    assert report['node_id'] == 'a' * 32
                    assert any(b['process']['pid'] == 100 and b['session']['sid'] == 'parent'
                               for b in report['bindings']), report
                    page.locator('#a-resources').click()
                    page.locator('.session-resources .sr-node').first.wait_for()
                    page.get_by_role('button', name='仅当前会话', exact=True).click()
                    page.get_by_role('button', name='刷新资源').click()
                    resources = get_json(opener, base, '/api/resources')
                    if observed:
                        assert resources['availability'] == 'observed', resources
                        expect(page.locator('.sr-node .sr-status')).to_have_text('在线')
                        usage_snapshots_browser(page, corpus, proc)
                    else:
                        assert resources['availability'] == 'unavailable' and resources['samples'] is None
                        expect(page.locator('.sr-node .sr-status')).to_have_text('采集端不支持')
                        for value in page.locator('.sr-totals dd').all():
                            expect(value).to_have_text('—')
                    assert context.request.post(base + '/api/process-links',
                        data={'boot_id': 'forged', 'links': []}).status == 403
                    assert context.request.post(base + '/api/resources/probe',
                        data={'enabled': True}).status == 403
                    if screenshots:
                        screenshots.mkdir(parents=True, exist_ok=True)
                        page.screenshot(path=str(screenshots / f'collector-{mode}-{observed}.png'), full_page=True)
                    page.locator('#a-chat').click()
                finally:
                    context.close()
            print(f'PASS standalone identity; collector {mode}, observed={observed}; browser resources and auth gates', flush=True)
        try:
            connection, _ = forbidden.accept()
        except BlockingIOError:
            pass
        else:
            connection.close()
            raise AssertionError('collector off must make no socket requests')
    finally:
        forbidden.close()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=BINARY)
    parser.add_argument("--with-agent", action="store_true")
    parser.add_argument('--screenshots', type=Path)
    args = parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='process-links-') as temporary, sync_playwright() as pw, ExitStack() as agents:
        root = Path(temporary)
        corpora, nodes, procs = [], [], []
        for index, name in enumerate(('a', 'b')):
            corpus = Corpus(root / name)
            born = {'older': '09:00', 'parent': '10:00', 'stale': '10:30', 'child': '11:00', 'grand': '12:00'}
            for sid, hour in born.items():
                corpus.put(sid, 'codex', [
                    codex_row('session_meta', {'id': sid, 'cwd': '/synthetic/ssh',
                        'timestamp': '2026-09-11T' + hour + ':00Z'}),
                    codex_row('response_item', {'type': 'message', 'role': 'user', 'content': name + ' ' + sid})], [])
            (corpus.root / 'ids').mkdir()
            (corpus.root / 'ids/node-id').write_text(name * 32)
            (corpus.root / 'state').mkdir(mode=0o700)
            proc = corpus.root / 'proc'
            (proc / 'sys/kernel/random').mkdir(parents=True)
            (proc / 'sys/kernel/random/boot_id').write_text('test-boot-' + name)
            (proc / 'net').mkdir()
            (proc / 'stat').write_text('btime 1700000000\n')
            if index == 0:
                proc_pid(proc, 100, 'codex', ['codex'], 1, fds={3: str(corpus.paths['parent'])})
                proc_pid(proc, 200, 'ssh', ['ssh', 'remote', 'python'], 100, fds={4: 'socket:[900]'})
                proc_pid(proc, 500, 'ssh', ['ssh', '-M', 'remote'], 100, fds={4: 'socket:[901]'})
                (proc / 'net/tcp').write_text('header\n 0: 0100000A:C350 0200000A:C366 01 0 0 0 0 0 900\n 1: 0100000A:C351 0200000A:C366 01 0 0 0 0 0 901\n 2: 0100000A:C352 0200000A:C366 01 0 0 0 0 0 902\n')
                # 'older' starts a detached remote job; its SSH client exits later.
                proc_pid(proc, 900, 'codex', ['codex'], 1, fds={3: str(corpus.paths['older'])})
                proc_pid(proc, 910, 'ssh', ['ssh', 'remote', 'nohup', 'python', 'job.py'], 900, fds={4: 'socket:[902]'})
                # A local `codex exec` and its helper inherit the launcher's
                # thread ID; the nearer child CLI still owns the helper.
                proc_pid(proc, 800, 'codex', ['codex', 'exec'], 100,
                         env=[('CODEX_THREAD_ID', 'parent')], fds={3: str(corpus.paths['child'])})
                proc_pid(proc, 601, 'codex-code-mode-host', ['codex-code-mode-host'], 800,
                         env=[('CODEX_THREAD_ID', 'parent')])
                proc_pid(proc, 940, 'codex', ['codex', 'exec'], 800,
                         fds={3: str(corpus.paths['grand'])})
                proc_pid(proc, 930, 'python', ['python', 'preprocess.py'], 940)
                # The same child session independently resumed elsewhere must
                # not lend its workers to the parent's inclusive accounting.
                proc_pid(proc, 700, 'codex', ['codex', 'resume'], 1,
                         fds={3: str(corpus.paths['child'])})
                proc_pid(proc, 300, 'python', ['python', 'generate.py'], 700)
            else:
                proc_pid(proc, 100, 'sh', ['sh'], 1, env=[('SSH_CONNECTION', '10.0.0.1 50000 10.0.0.2 50022')])
                stat = proc / '100/stat'
                stat.write_text(stat.read_text().replace('10000', '21000'))
                proc_pid(proc, 200, 'codex', ['codex'], 100, fds={3: str(corpus.paths['child'])})
                proc_pid(proc, 300, 'python', ['python', 'train.py'], 100)
                proc_pid(proc, 400, 'codex', ['codex', 'resume'], 100, fds={3: str(corpus.paths['older'])})
                proc_pid(proc, 600, 'python', ['python', 'ambiguous.py'], 1, env=[('SSH_CONNECTION', '10.0.0.1 50001 10.0.0.2 50022')])
                # Created after the initiator, but its CLI started much later:
                # an SSH resume of an existing session, not a launch that created it.
                proc_pid(proc, 701, 'codex', ['codex', 'resume'], 100, fds={3: str(corpus.paths['stale'])})
                # A session the SSH-launched child CLI starts locally nests under it.
                proc_pid(proc, 800, 'codex', ['codex', 'exec'], 200, fds={3: str(corpus.paths['grand'])})
                proc_pid(proc, 920, 'python', ['python', 'job.py'], 1, env=[('SSH_CONNECTION', '10.0.0.1 50002 10.0.0.2 50022')])
                stat = proc / '701/stat'
                stat.write_text(stat.read_text().replace(' 70100', ' 9000000000'))
            for entry in proc.iterdir():
                if entry.name.isdigit():
                    stat = entry / 'stat'
                    stat.write_text(stat.read_text().rstrip() + ' 0 0\n')
                    (entry / 'smaps_rollup').write_text(f'Pss: {entry.name} kB\n')
                    task=entry/'task'/entry.name;task.mkdir(parents=True)
                    (task/'stat').write_text(stat.read_text());(task/'io').write_text('write_bytes: 0\n')
            if index == 0:
                task=proc/'100/task/101';task.mkdir()
                (task/'stat').write_text((proc/'100/stat').read_text())
                (task/'io').write_text(f'write_bytes: {9*1024**2}\n')
                (proc/'100/task/100/io').write_text(f'write_bytes: {8*1024**2}\n')
            corpora.append(corpus)
            procs.append(proc)
            nodes.append(SimpleNamespace(name=name, nid=name * 32, port=free_port(), token=TOKEN))
        agent_processes=[]
        if args.with_agent:
            for index, (corpus, proc) in enumerate(zip(corpora, procs)):
                ledger = corpus.root / 'agent-state.usage.json'
                if index == 1:
                    # Upgrade an older ledger and reuse a permissive leftover temp file.
                    ledger.write_text(json.dumps({'version': 1, 'node_id': nodes[index].nid,
                        'started_at': 123., 'updated_at': time.time(), 'gap_seconds': 0.,
                        'gaps': [[100.,101.]], 'device_models': {'GPU-old': 'Synthetic retained model'},
                        'rows': {'historical':{'session':{'node_id':nodes[index].nid,'source':'codex','sid':'historic-usage'},'scope':'direct','day':1,'cpu_seconds':12.,'storage_write_bytes':42*1024**4,'storage_write_observed_seconds':100.,'gpu_seconds':{},'compute_seconds':{},'compute_observed_seconds':0.,'gpu_observed_seconds':0.,'observed_seconds':1.,'first_at':100.,'last_at':101.}}}))
                    ledger.chmod(0o644)
                    ledger.with_suffix('.tmp').touch(mode=0o644)
                    ledger.with_suffix('.tmp').chmod(0o644)
                legacy={'node_id':nodes[index].nid,'boot_id':'test-boot-'+('a' if index==0 else 'b'),'catalog':{'node_id':nodes[index].nid,'boot_id':'test-boot-'+('a' if index==0 else 'b'),'owners':[],'sessions':[]},'links':[],'bindings':[],'forked_from':[],
                    'connections':{'records':[], 'parents':[[{'pid':800000+i,'start':i},{'pid':799999,'start':1}] for i in range(2000)],'origins':[],'shared':[]}}
                if index == 0:
                    now = time.time()
                    legacy['connections']['records'] = [
                        {'process':{'pid':900000+i,'start':i+1},
                         'connection':{'client_ip':'10.0.0.3','client_port':30000+i,'server_ip':'10.0.0.4','server_port':22},
                         'opened_at':now-10,'closed_at':now-5,'ssh':True,'shared':False,
                         'session':None,'launch_chain':[]} for i in range(1000)]
                old_state=corpus.root/'agent-state.json'
                old_state.write_text(json.dumps(legacy))
                old_mtime=old_state.stat().st_mtime_ns
                (corpus.root / 'gpu.csv').write_text('601, GPU-local, 32\n930, GPU-local, 64\n300, GPU-independent, 16\n'
                                                   if index == 0 else '800, GPU-remote, 32\n')
                pss_socket = corpus.root / 'pss.sock'
                pss = subprocess.Popen([str(args.binary.resolve().with_name('resource-agent')),
                    '--pss-worker', '--uid', str(os.getuid()), '--socket', str(pss_socket),
                    '--proc-root', str(proc)])
                agents.callback(lambda p=pss: (p.terminate(), p.wait(timeout=10)))
                wait_for(pss_socket.exists)
                agent = subprocess.Popen([str(args.binary.resolve().with_name('resource-agent')),
                    '--uid', str(os.getuid()), '--node-id-file', str(corpus.root / 'ids/node-id'),
                    '--socket', str(corpus.root / 'agent.sock'), '--state', str(corpus.root / 'agent-state.json'),
                    '--proc-root', str(proc), '--events', 'off'], umask=0o022,
                    env={**os.environ,'RESOURCE_AGENT_PSS_SOCKET':str(pss_socket)})
                agent_processes.append((agent,agent.args,old_mtime))
                agents.callback(lambda p=agent: (p.terminate(), p.wait(timeout=10)))
                wait_for(lambda: (corpus.root / 'agent.sock').exists())
                database=corpus.root/'agent-state.sqlite3'
                def migrated():
                    if not database.exists():return False
                    with sqlite3.connect(database) as db:
                        return db.execute("SELECT count(*) FROM snapshots").fetchone()[0] == 1 and db.execute("SELECT count(*) FROM evidence WHERE section='parents' AND json_extract(key,'$.pid')>=800000").fetchone()[0] == 0
                wait_for(migrated)
                if index == 0: check_retained_wire(corpus, nodes[index].nid)
                if index == 1:
                    wait_for(lambda: ledger.stat().st_mode & 0o777 == 0o600)
                    usage_db=ledger.with_suffix('.sqlite3')
                    with sqlite3.connect(usage_db) as db:
                        assert db.execute("SELECT count(*) FROM usage_rows WHERE key='historical'").fetchone()[0]==1
                        db.executescript("CREATE TABLE fixture_usage_updates(n INTEGER); CREATE TRIGGER historical_usage_update AFTER UPDATE ON usage_rows WHEN new.key='historical' BEGIN INSERT INTO fixture_usage_updates VALUES(1); END;")
                agents.enter_context(gpu_collector(corpus.root, receives_links=index == 1))
        hubroot = root / 'hub'
        hubroot.mkdir()
        hub = None
        browser = pw.chromium.launch(headless=True)
        try:
            standalone_resources(browser, args.binary, corpora[0], procs[0], args.with_agent, args.screenshots)
            for restarted in (False, True):
                if restarted and args.with_agent:
                    for index,(agent,command,mtime) in enumerate(agent_processes):
                        if index == 0:
                            corpus = corpora[index]
                            before_stop = collector_result(corpus, 'health')['sampled_at']
                            usage_db = corpus.root / 'agent-state.usage.sqlite3'
                            with sqlite3.connect(usage_db) as writer:
                                writer.execute('BEGIN IMMEDIATE')
                                agent.terminate()
                                # Release during the final write's lock-wait window.
                                time.sleep(.4)
                                writer.rollback()
                            assert agent.wait(timeout=10) == 0
                            with sqlite3.connect(usage_db) as db:
                                stopped_at = json.loads(db.execute('SELECT data FROM usage_meta').fetchone()[0])['updated_at']
                                assert stopped_at >= before_stop, (stopped_at, before_stop)
                        else:
                            agent.terminate();agent.wait(timeout=20)
                        dbpath=corpora[index].root/'agent-state.sqlite3'
                        with sqlite3.connect(dbpath) as db:
                            assert db.execute("SELECT count(*) FROM evidence WHERE section='parents' AND json_extract(key,'$.pid')>=800000").fetchone()[0]==0
                        assert dbpath.stat().st_mode & 0o777 == 0o600
                        assert (corpora[index].root/'agent-state.json').stat().st_mtime_ns==mtime
                        replacement=subprocess.Popen(command,umask=0o022,
                            env={**os.environ,"RESOURCE_AGENT_PSS_SOCKET":str(corpora[index].root/"pss.sock")})
                        agents.callback(lambda p=replacement:(p.terminate(),p.wait(timeout=20)))
                        wait_for(lambda:(corpora[index].root/'agent.sock').exists())
                    print('PASS legacy JSON migration, private SQLite, dead ancestry cleanup and collector restart',flush=True)
                with ExitStack() as stack:
                    local = []
                    for corpus, node, proc in zip(corpora, nodes, procs):
                        environment = node_env(corpus.root, node.port, '127.0.0.0/8')
                        environment['SESSIONDOCK_PROC_ROOT'] = str(proc)
                        if args.with_agent:
                            environment['SESSIONDOCK_RESOURCE_AGENT_SOCKET'] = str(corpus.root / 'gpu.sock')
                        local.append(stack.enter_context(isolated_server(corpus, args.binary,
                            state_dir=corpus.root / 'state', extra_env=environment)))
                    if not restarted:
                        ghost = SimpleNamespace(name="unrelated-offline", nid="c" * 32, port=free_port(), token=TOKEN)
                        ghost_corpus = Corpus(root / 'unrelated-offline')
                        (ghost_corpus.root / 'ids').mkdir(parents=True)
                        (ghost_corpus.root / 'ids/node-id').write_text(ghost.nid)
                        ghost_env = node_env(ghost_corpus.root, ghost.port, '127.0.0.0/8')
                        ghost_env['SESSIONDOCK_PROC_ROOT'] = str(procs[0])
                        # Register a real private node, then take only that fixture offline.
                        forwarded = [stack.enter_context(counted_node(node)) for node in nodes]
                        hub_nodes = [node for node, _ in forwarded]
                        counts = forwarded[1][1]
                        with isolated_server(ghost_corpus, args.binary, extra_env=ghost_env):
                            hub = Hub(args.binary.resolve().with_name('sessiondock-hub'), hubroot, [*hub_nodes, ghost])
                        hub.start()
                        stack.callback(hub.stop)
                    base, opener = local[1]
                    report = wait_for(lambda: next((b for b in get_json(opener, base, '/api/process-links')['bindings']
                        if b['process']['pid'] == 300 and b['session']['node_id'] == nodes[0].nid), None))
                    if args.with_agent:
                        assert get_json(opener, base, '/api/process-links')['collector']['service'] == 'resource-agent'
                        assert get_json(opener, base, '/api/resources')['availability'] == 'observed'
                    assert report['session']['sid'] == 'parent'
                    assert report['launch_chain'][0]['process']['node_id'] == nodes[0].nid
                    assert report['launch_chain'][0]['process']['process']['pid'] == 200
                    bindings = get_json(opener, base, '/api/process-links')['bindings']
                    assert not any(b['process']['pid'] == 600 for b in bindings), 'SSH master must remain unassigned'
                    resumed = next(b for b in bindings if b['process']['pid'] == 400)
                    assert resumed['session']['sid'] == 'older'
                    assert resumed['session']['node_id'] == nodes[1].nid
                    assert resumed['initiator']['sid'] == 'parent'
                    assert resumed['initiator']['node_id'] == nodes[0].nid
                    rows = get_json(opener, base, '/api/sessions?force=1')['sessions']
                    child = next(r for r in rows if r['sid'] == 'child')
                    expected = {'source': 'codex', 'sid': 'parent', 'node_id': nodes[0].nid}
                    if restarted:
                        # The first pass explicitly reattaches this child through the Hub.
                        expected['binding'] = {'kind': 'hub', 'through': 0}
                    assert 'spawned_by' not in child and child.get('nest_parent') == expected, child
                    assert 'nest_parent' not in next(r for r in rows if r['sid'] == 'older')
                    stale = next(b for b in bindings if b['process']['pid'] == 701)
                    assert stale['session']['sid'] == 'stale' and stale['initiator']['sid'] == 'parent', stale
                    get_json(opener, base, '/api/process-links')
                    rows = get_json(opener, base, '/api/sessions?force=1')['sessions']
                    assert 'nest_parent' not in next(r for r in rows if r['sid'] == 'stale'), 'SSH resume must not nest'
                    local_base, local_opener = local[0]
                    if not restarted:
                        helper = wait_for(lambda: next((b for b in get_json(local_opener, local_base, '/api/process-links')['bindings']
                            if b['process']['pid'] == 601), None))
                        assert helper['session']['sid'] == 'child', helper
                        local_links = get_json(local_opener, local_base, '/api/process-links')['bindings']
                        launched_work = next(b for b in local_links if b['process']['pid'] == 930)
                        assert {l['session']['sid'] for l in launched_work['launch_chain']} >= {'parent', 'child'}, launched_work
                        independent = next(b for b in local_links if b['process']['pid'] == 300)
                        assert independent['session']['sid'] == 'child' and not independent['launch_chain'], independent
                    print('PASS inherited launcher identity yields to nearer child CLI; SSH resume not nested', flush=True)
                    if not restarted:
                        # The owning CLI names its nearest launching session: an SSH
                        # initiator only when no local session process explains it.
                        links = lambda o, b: get_json(o, b, '/api/process-links')['bindings']
                        grand = wait_for(lambda: next((b for b in links(opener, base)
                            if b['process']['pid'] == 800 and b.get('spawner')), None))
                        assert (grand['session']['sid'], grand['spawner']['sid'], grand['spawner']['node_id']) == ('grand', 'child', nodes[1].nid), grand
                        launched = next(b for b in links(opener, base) if b['process']['pid'] == 200)
                        assert (launched['spawner']['sid'], launched['spawner']['node_id']) == ('parent', nodes[0].nid), launched
                        wait_for(lambda: next(r for r in get_json(opener, base, '/api/sessions?force=1')['sessions']
                            if r['sid'] == 'grand').get('nest_parent') == {'source': 'codex', 'sid': 'child'})
                        # Kept for the incarnation after its launcher exits (reparented).
                        nested = wait_for(lambda: next((b for b in links(local_opener, local_base)
                            if b['process']['pid'] == 800 and b.get('spawner')), None))
                        assert nested['spawner']['sid'] == 'parent', nested
                        stat = procs[0] / '800/stat'
                        stat.write_text(stat.read_text().replace(' S 100 ', ' S 1 '))
                        moved = time.time()
                        wait_for(lambda: get_json(local_opener, local_base, '/api/process-links')['sampled_at'] > moved + 2.5)
                        nested = next(b for b in links(local_opener, local_base) if b['process']['pid'] == 800)
                        assert nested.get('spawner', {}).get('sid') == 'parent', nested
                        # A detached remote job keeps its owner working after the SSH client exits.
                        owner = {'node_id': nodes[0].nid, 'source': 'codex', 'sid': 'older'}
                        wait_for(lambda: owner in get_json(opener, base, '/api/live?force=1').get('remote_working', []))
                        print('PASS nearest local/SSH spawner nests, kept after reparent; remote job reported', flush=True)
                    context = browser.new_context(service_workers='block')
                    stack.callback(context.close)
                    if not restarted:
                        page = context.new_page()
                        page.goto(f'http://127.0.0.1:{hub.port}', wait_until='networkidle')
                        page.locator('#nest-flat').click()
                        uid = scoped(nodes[1].nid, corpora[1].uid('child'))
                        parent = scoped(nodes[0].nid, corpora[0].uid('parent'))
                        page.wait_for_function('uid => S.sessions.some(s => s.uid === uid)', arg=uid)
                        assert page.evaluate('([uid,parent]) => nestParentOf(S.sessions.find(s => s.uid === uid), new Map(S.sessions.map(s => [spawnKey(s.node_id,s.source,s.sid),s])))?.uid === parent', [uid, parent])
                        page.locator(f'[data-uid="{parent}"]').first.click()
                        page.locator(f'[data-uid="{uid}"]').first.click()
                        assert page.evaluate('S.sel') == uid
                        if not page.evaluate('S.nest'):
                            page.locator('#nest-toggle').click()
                        child_item = page.locator(f'#side .item[data-uid="{uid}"]')
                        child_item.click(button='right')
                        page.locator('#item-menu [data-act="detach"]').click()
                        get_json(opener, base, '/api/process-links')
                        page.evaluate('pollSessions()')
                        page.wait_for_function('uid => !S.sessions.find(s => s.uid === uid)?.nest_parent', arg=uid)
                        assert 'nest_parent' not in next(r for r in get_json(opener, base, '/api/sessions?force=1')['sessions'] if r['sid'] == 'child')
                        child_item.click(button='right')
                        page.locator('#item-menu [data-act="attach"]').click()
                        page.locator(f'#side .item[data-uid="{parent}"]').click()
                        page.wait_for_function('([uid,node]) => S.sessions.find(s => s.uid === uid)?.nest_parent?.node_id === node', arg=[uid,nodes[0].nid])
                        response = context.request.post(f'http://127.0.0.1:{hub.port}' + '/api/process-links?node=' + nodes[1].nid,
                            data={'boot_id':'forged','links':[]})
                        assert response.status == 403
                        response = context.request.post(base + '/api/process-links', data={'boot_id':'forged','links':[]})
                        assert response.status == 403
                        if args.with_agent:
                            resource_url = '/api/session/resources?' + urlencode({'uid': parent, 'scope': 'direct'})
                            inclusive_url = resource_url.replace('scope=direct', 'scope=inclusive')
                            hubbase = f'http://127.0.0.1:{hub.port}'
                            def remote_pss(url, kib):
                                data = get_json(opener, hubbase, url)
                                if any(row['node_id'] == nodes[1].nid and
                                       row['metrics'].get('memory_pss_bytes', {}).get('value') == kib * 1024
                                       for row in data['nodes']):
                                    return data

                            direct = wait_for(lambda: remote_pss(resource_url, 400))
                            inclusive = wait_for(lambda: remote_pss(inclusive_url, 2501))
                            remote = next(row for row in inclusive['nodes'] if row['node_id'] == nodes[1].nid)
                            wait_for(lambda: get_json(opener, hubbase, inclusive_url)
                                     ['totals']['metrics']['gpu_count']['value'] == 2)
                            assert all(row['status'] == 'ok' for row in direct['nodes']), direct
                            assert {row['node_id'] for row in direct['nodes']} == {node.nid for node in nodes}
                            assert direct['partial'] is False, 'unrelated offline node must not taint totals'
                            assert remote['metrics']['network_send_bytes_per_second']['value'] is None
                            assert context.request.get(hubbase + resource_url.replace('scope=direct', 'scope=invalid')).status == 400
                            local_resources = get_json(opener, base, '/api/session/resources?' + urlencode({'uid': corpora[1].uid('child')}))
                            assert len(local_resources['nodes']) == 1
                            assert local_resources['nodes'][0]['metrics']['memory_pss_bytes']['value'] == 200 * 1024
                            page.locator(f'[data-uid="{parent}"]').first.click()
                            page.locator('#a-resources').click()
                            page.locator('.session-resources .sr-node').first.wait_for()
                            gpu = page.locator('.sr-totals .sr-metric').nth(1).locator('dd')
                            expect(gpu).to_have_text('2 张')
                            page.get_by_role('button', name='仅当前会话', exact=True).click()
                            expect(gpu).to_have_text('0 张')
                            page.get_by_role('button', name='包含子会话', exact=True).click()
                            expect(gpu).to_have_text('2 张')
                            # Exited preprocessing workers disappear even while
                            # the slower NVIDIA query still returns their PIDs.
                            shutil.rmtree(procs[0] / '601')
                            shutil.rmtree(procs[0] / '930')
                            page.get_by_role('button', name='刷新资源').click()
                            wait_for(lambda: get_json(opener, hubbase, inclusive_url)
                                     ['totals']['metrics']['gpu_count']['value'] == 1)
                            page.get_by_role('button', name='刷新资源').click()
                            expect(gpu).to_have_text('1 张')
                            # Reused PID without the original parent or identity
                            # must not revive the exited worker's launch chain.
                            proc_pid(procs[0], 930, 'python', ['python', 'unrelated.py'], 1)
                            stat = procs[0] / '930/stat'
                            stat.write_text(stat.read_text().replace('93000', '93001'))
                            wait_for(lambda: not any(b['process']['pid'] == 930 for b in
                                     get_json(local_opener, local_base, '/api/process-links')['bindings']))
                            # CUDA context release without process exit follows
                            # the independent GPU observation, not CLI liveness.
                            (corpora[0].root / 'gpu.csv').write_text('300, GPU-independent, 16\n')
                            (corpora[1].root / 'gpu.csv').write_text('')
                            wait_for(lambda: get_json(opener, hubbase, inclusive_url)
                                     ['totals']['metrics']['gpu_count']['value'] == 0, timeout=30)
                            page.get_by_role('button', name='刷新资源').click()
                            expect(gpu).to_have_text('0 张')
                            print('PASS local child/grandchild GPU union, independent resume exclusion, worker exit, PID reuse and live-process CUDA release', flush=True)
                            assert page.locator('.session-resources .sr-node').count() == 2
                            assert page.locator('.session-resources [data-scope]').count() == 2
                            page.locator('#a-chat').click()
                            page.locator(f'[data-uid="{uid}"]').first.click()
                            page.locator('#a-resources').click()
                            page.wait_for_function("document.querySelectorAll('.session-resources .sr-node').length === 1")
                            assert page.locator('.session-resources .sr-node h3').inner_text() == 'b'
                            page.locator('#a-chat').click()
                            print('PASS unrelated online/offline machines hidden, SSH target retained, totals filtered', flush=True)
                            print('PASS real session resources API, opaque UID resolution, remote direct/inclusive PSS, browser resource panel', flush=True)
                        # Once destination reports acknowledge the successful publication,
                        # unchanged Hub polls must not cause another POST (including empty ones).
                        start_gets = counts.gets
                        wait_for(lambda: counts.gets >= start_gets + 3)
                        stable_posts = [counter.posts for _, counter in forwarded]
                        start_gets = counts.gets
                        wait_for(lambda: counts.gets >= start_gets + 3)
                        assert [counter.posts for _, counter in forwarded] == stable_posts
                        # A failed read must discard the successful-send cache, then
                        # republish on recovery even though process identities are unchanged.
                        delivered = counts.delivered
                        counts.fail_gets = 1
                        wait_for(lambda: counts.delivered > delivered)
                        delivered = counts.delivered
                        # A new descendant may inherit its parent's binding immediately;
                        # it still needs its own durable link, and a failed POST must retry.
                        counts.fail_posts = 1
                        proc_pid(procs[1], 700, 'python', ['python', 'late.py'], 100)
                        wait_for(lambda: counts.delivered > delivered and counts.fail_posts == 0)
                        wait_for(lambda: any(b['process']['pid'] == 700 for b in
                            get_json(opener, base, '/api/process-links')['bindings']))
                        page.locator(f'[data-uid="{uid}"]').first.click()
                        page.evaluate('pollSessions()')
                        page.wait_for_function('([uid,node]) => S.sessions.find(s => s.uid === uid)?.nest_parent?.node_id === node',
                            arg=[uid, nodes[0].nid])
                        print('PASS stable polls skip publish, read recovery republishes and new descendant retries failed publication', flush=True)
                        older = scoped(nodes[0].nid, corpora[0].uid('older'))
                        older_badge = page.locator(f'#side .item[data-uid="{older}"] > .ico > .item-status')
                        # BUG-20261006-231836-0d5270: an SSH test run left
                        # a detached ptyhost and an idle fake CLI. Attribution
                        # remains valid, but neither is remote command work.
                        proc_pid(procs[1], 930, 'ptyhost',
                            ['/synthetic/ptyhost', '--dir', '/synthetic/hosts', 'run'], 1,
                            env=[('SSH_CONNECTION', '10.0.0.1 50002 10.0.0.2 50022')])
                        proc_pid(procs[1], 940, 'python', ['python', 'fake_claude_cli.py'], 930)
                        wait_for(lambda: all(any(b['process']['pid'] == pid
                            and all(b['session'].get(k) == v for k, v in owner.items())
                            for b in get_json(opener, base, '/api/process-links')['bindings'])
                            for pid in (930, 940)))
                        shutil.rmtree(procs[0] / '910')
                        hub_live = lambda: get_json(opener, f'http://127.0.0.1:{hub.port}', '/api/live?force=1')
                        wait_for(lambda: older not in hub_live()['working_uids'] and owner in hub_live()['remote_working'])
                        page.evaluate('refreshLive(true)')
                        expect(older_badge).to_have_class(WORKING)
                        shutil.rmtree(procs[1] / '920')
                        wait_for(lambda: owner not in hub_live()['remote_working'])
                        page.evaluate('refreshLive(true)')
                        expect(older_badge).not_to_have_class(WORKING)
                        page.locator(f'#side .item[data-uid="{older}"]').click()
                        expect(page.locator('#msgs')).to_contain_text('a older')
                        expect(page.locator('#dlive')).not_to_have_class(WORKING)
                        page.reload(wait_until='networkidle')
                        page.wait_for_function('uid => S.sel === uid && S.live.has(uid)', arg=older)
                        expect(page.locator('#dlive')).not_to_have_class(WORKING)
                        expect(older_badge).not_to_have_class(WORKING)
                        print('PASS remote job clears on exit despite a retained terminal host and idle CLI, including reload', flush=True)
                        # Persisted per-process identity survives no live SSH evidence.
                        late_stat = procs[1] / '700/stat'
                        late_stat.write_text(late_stat.read_text().replace('S 100 ', 'S 1 '))
                        shutil.rmtree(procs[0] / '200')
                        (procs[1] / '100/environ').write_bytes(b'')
                        print('PASS remote CLI attribution and automatic nesting, chronology and browser gates', flush=True)
                    else:
                        owner = {'node_id': nodes[0].nid, 'source': 'codex', 'sid': 'older'}
                        assert owner not in get_json(opener, base, '/api/live?force=1')['remote_working']
                        assert any(b['process']['pid'] == 700 and b['session']['sid'] == 'parent'
                            for b in bindings), 'late descendant must retain its own persisted link'
                        # Reusing PID 300 must not inherit its predecessor's saved link.
                        stat = procs[1] / '300/stat'
                        stat.write_text(stat.read_text().replace('30000', '30001').replace('S 100 ', 'S 1 '))
                        wait_for(lambda: not any(b['process']['pid'] == 300 for b in get_json(opener, base, '/api/process-links')['bindings']))
                        print('PASS restart without SSH evidence and PID reuse rejection', flush=True)
            if args.with_agent:
                for index, corpus in enumerate(corpora):
                    ledger = corpus.root / 'agent-state.usage.json'
                    database=ledger.with_suffix('.sqlite3')
                    def usage_saved():
                        with sqlite3.connect(database) as db:
                            meta=db.execute('SELECT data FROM usage_meta WHERE id=1').fetchone()
                            count=db.execute('SELECT count(*) FROM usage_rows').fetchone()[0]
                            return json.loads(meta[0]) if meta and count else None
                    saved=wait_for(usage_saved,timeout=40)
                    assert database.stat().st_mode & 0o777 == 0o600
                    assert saved['node_id'] == nodes[index].nid
                    if index == 1:
                        assert saved['started_at'] == 123.
                        assert saved['device_models']['GPU-old'] == 'Synthetic retained model'
                        view = collector_result(corpus, 'usage')
                        assert view['version'] == 1 and view['storage_write_version'] == 2
                        assert view['started_at'] == 123. and view['gaps'][0] == [100., 101.]
                        assert view['device_models']['GPU-old'] == 'Synthetic retained model'
                        with sqlite3.connect(database) as db:
                            historic=json.loads(db.execute("SELECT data FROM usage_rows WHERE key='historical'").fetchone()[0])
                            assert historic['cpu_seconds']==12. and historic['storage_write_bytes']==42*1024**4 and historic['storage_write_v2_bytes']==0.
                            assert historic in view['rows']
                            assert db.execute('SELECT count(*) FROM fixture_usage_updates').fetchone()[0]==0
                            assert db.execute('SELECT start,end FROM usage_gaps WHERE id=0').fetchone()==(100.,101.)
                        assert list(json.loads(ledger.read_text())['rows'])==['historical'], 'legacy backup must not be rewritten'
                print('PASS incremental private usage SQLite migration, historical rows untouched, gap history and restart', flush=True)
                # New boot: the retained pre-migration JSON must never be reimported
                # over SQLite history. Use a separate proc root and socket so the
                # current fixture collectors remain unaffected.
                nextproc=root/'next-boot-proc';shutil.copytree(procs[0],nextproc,symlinks=True)
                (nextproc/'sys/kernel/random/boot_id').write_text('next-boot')
                nextstate=root/'next-state.json';nextdb=nextstate.with_suffix('.sqlite3')
                with sqlite3.connect(corpora[0].root/'agent-state.sqlite3') as source, sqlite3.connect(nextdb) as dest:
                    source.backup(dest)
                nextstate.write_text('not a current state: migration backup must be ignored')
                command=list(agent_processes[0][1]);command[command.index('--state')+1]=str(nextstate)
                command[command.index('--socket')+1]=str(root/'next-agent.sock');command[command.index('--proc-root')+1]=str(nextproc)
                nextagent=subprocess.Popen(command)
                try:
                    def healthy():
                        try:
                            with socket.socket(socket.AF_UNIX) as sock:
                                sock.settimeout(2);sock.connect(str(root/'next-agent.sock'));sock.sendall(b'{"op":"report"}\n')
                                return json.loads(sock.makefile('rb').readline())['result']['boot_id']=='next-boot'
                        except (OSError,ValueError,KeyError):return False
                    wait_for(healthy)
                finally:
                    nextagent.terminate();nextagent.wait(timeout=20)
                with sqlite3.connect(nextdb) as db:
                    assert db.execute('select count(*) from snapshots').fetchone()[0]==1
                    assert db.execute("SELECT count(*) FROM evidence WHERE json_extract(scope,'$[1]')<>'next-boot'").fetchone()[0]==0
                print('PASS new boot deletes obsolete attribution scope without reimporting JSON backup',flush=True)

        finally:
            browser.close()
            if hub:
                hub.stop()


if __name__ == '__main__':
    main()
