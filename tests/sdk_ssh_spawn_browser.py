#!/usr/bin/env python3
"""SSH SDK callers capture a remote parent before the dispatcher exits."""
import argparse
from contextlib import ExitStack
import http.client
import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time
from types import SimpleNamespace
from urllib.parse import urlsplit

from playwright.sync_api import expect, sync_playwright
from codex_sdk_browser import THREAD, server
from history_fixtures import BINARY, REPO, Corpus, codex_message, codex_row, isolated_server
from hub_fixtures import Hub, scoped
from new_session_model_browser import open_dialog
from node_auth_fixtures import TOKEN, free_port, node_env
from sdk_start_stop_fixtures import provider
from sdkhost_fixtures import stop_private_sdkhosts
from spawned_by_fixtures import proc_pid


def proc_root(root, name, boot_time):
    proc = root/'request-proc'
    (proc/'net').mkdir(parents=True)
    (proc/'sys/kernel/random').mkdir(parents=True)
    (proc/'sys/kernel/random/boot_id').write_text('sdk-ssh-'+name)
    (proc/'stat').write_text(f'btime {boot_time}\n')
    (proc/'net/tcp').write_text('header\n')
    (root/'ids').mkdir()
    (root/'ids/node-id').write_text(name*32)
    return proc


def exercise(browser, binary, hub_binary, root, source, with_agent, agent_binary, screenshots, delayed):
    a, b = root/'a', root/'b'
    a.mkdir(); b.mkdir()
    boot_time = int(time.time()) - 700
    pa, pb = proc_root(a, 'a', boot_time), proc_root(b, 'b', boot_time)
    (a/'state').mkdir(mode=0o700)
    for source_root in ('claude','codex','grok'):
        (a/source_root).mkdir()
    corpus = Corpus(a)
    corpus.put('parent', 'codex', [codex_row('session_meta', {
        'id': THREAD, 'cwd': str(a), 'timestamp': '2026-09-11T10:00:00Z'}),
        codex_message('user', 'Remote SDK dispatcher parent')], [])
    proc_pid(pa, 100, 'codex', ['codex'], 1, fds={3: str(corpus.paths['parent'])})
    nodes = [SimpleNamespace(name=name, nid=name*32, port=free_port(), token=TOKEN) for name in ('a','b')]
    extras = []
    with ExitStack() as stack:
        for home, proc, node in zip((a,b),(pa,pb),nodes):
            env = {**node_env(home,node.port,'127.0.0.0/8'), 'SESSIONDOCK_PROC_ROOT':str(proc)}
            if with_agent:
                if delayed and home == a:
                    # A closed, exclusive source connection retained by the collector.
                    # Its lifetime covers the destination caller's birth (btime + 300).
                    record = {'process': {'pid': 200, 'start': 20000},
                        'connection': {'client_ip':'10.0.0.1','client_port':50000,
                            'server_ip':'10.0.0.2','server_port':50022},
                        'opened_at':boot_time+299, 'closed_at':boot_time+302,
                        'ssh':True, 'shared':False, 'launch_chain':[],
                        'session':{'node_id':node.nid,'source':'codex','sid':THREAD}}
                    (home/'agent.json').write_text(json.dumps({'node_id':node.nid,
                        'boot_id':'sdk-ssh-a','links':[],'bindings':[], 'forked_from':[],
                        'catalog':{'node_id':node.nid,'boot_id':'sdk-ssh-a','owners':[],'sessions':[]},
                        'connections':{'records':[record],'parents':[],'origins':[],'shared':[]}}))
                process = subprocess.Popen([str(agent_binary), '--uid',str(os.getuid()),
                    '--node-id-file',str(home/'ids/node-id'), '--socket',str(home/'agent.sock'),
                    '--state',str(home/'agent.json'), '--proc-root',str(proc), '--events','off'],
                    stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
                def stop(process=process):
                    process.terminate(); process.wait(timeout=10)
                stack.callback(stop)
                env['SESSIONDOCK_RESOURCE_AGENT_SOCKET'] = str(home/'agent.sock')
            else:
                env['SESSIONDOCK_RESOURCE_AGENT_MODE'] = 'off'
            extras.append(env)
        source_base, _ = stack.enter_context(isolated_server(corpus,binary,state_dir=a/'state',extra_env=extras[0]))
        destination = stack.enter_context(ExitStack())
        base, peer, _ = destination.enter_context(provider(source,b,binary,extra_env=extras[1]))
        # Destination has the same native SID: node identity must disambiguate it.
        if source != 'codex':
            Corpus(b).put('local', 'codex', [codex_row('session_meta', {
                'id': THREAD, 'cwd': str(b), 'timestamp': '2026-09-11T10:00:00Z'}),
                codex_message('user','Unrelated destination session')], [])
        home = root/'hub'; home.mkdir()
        hub = Hub(hub_binary,home,nodes); stack.callback(hub.stop)
        if not delayed: hub.start()
        context = browser.new_context(viewport={'width':1280,'height':900})
        stack.callback(context.close)
        page = context.new_page(); page.set_default_timeout(20000)
        page.goto(base,wait_until='domcontentloaded'); page.wait_for_function('T.listLoaded')
        if not page.evaluate('S.nest'): page.locator('#nest-toggle').click()
        endpoint = 'codex-sdk' if source == 'codex' else 'native-sdk'
        port = urlsplit(base).port
        requests = []

        def forward(body):
            connection = http.client.HTTPConnection('127.0.0.1',port,timeout=30)
            connection.connect()
            local = connection.sock.getsockname()[1]
            (pb/'net/tcp').write_text(f'header\n 0: 0100007F:{local:04X} 0100007F:{port:04X} 01 0 0 0 0 0 901\n')
            connection.request('POST',f'/api/{endpoint}/create',json.dumps(body),{'Content-Type':'application/json'})
            response = connection.getresponse(); status, raw = response.status,response.read()
            connection.close()
            return status,raw

        def intercept(route):
            # Cold connection: no process-link report can know this caller yet.
            proc_pid(pa,200,'ssh',['ssh','remote','python'],100,fds={4:'socket:[900]'})
            (pa/'net/tcp').write_text('header\n 0: 0100000A:C350 0200000A:C366 01 0 0 0 0 0 900\n')
            # OpenSSH's user sshd has a privileged parent outside the UID
            # snapshot. The coordinator can still verify the observed caller.
            proc_pid(pb,400,'sshd',['sshd: user@notty'],500)
            proc_pid(pb,300,'curl',['curl',f'{base}/api/{endpoint}/create'],400,
                env=[('SSH_CONNECTION','10.0.0.1 50000 10.0.0.2 50022')],fds={4:'socket:[901]'})
            if requests:
                # Same PID, new incarnation; old verified links must not apply.
                # The new SSH client is multiplexed and has no unique origin.
                (pa/'200/cmdline').write_bytes(b'ssh\0-M\0remote\0')
                for proc, pid, old, new in ((pa,200,20000,40000),(pb,300,30000,60000)):
                    stat=proc/str(pid)/'stat'
                    stat.write_text(stat.read_text().replace(f' {old}',f' {new}'))
            requests.append(route.request.post_data_json)
            status, raw = forward(requests[-1])
            route.fulfill(status=status,content_type='application/json',body=raw)

        page.route(f'**/api/{endpoint}/create',intercept)
        open_dialog(page)
        page.locator(f'input[name=new-source][value={source}]').check()
        page.locator('#new-cwd').fill(str(getattr(peer,'work',b)))
        with page.expect_response(lambda r:r.url.endswith(f'/api/{endpoint}/create')) as created:
            page.locator('#new-session-go').click()
        assert created.value.ok,created.value.text()
        receipt = created.value.json(); uid = receipt['uid']
        parent = {'node_id':nodes[0].nid,'source':'codex','sid':THREAD}
        assert receipt['session'].get('nest_parent') == (None if delayed else parent),receipt
        expect(page.locator('#new-session-dialog')).to_be_hidden()
        expect(page.locator('#sdk-input')).to_be_visible()
        page.evaluate('loadSessions(true)')
        page.wait_for_function('uid=>sidebarSessions().some(r=>r.uid===uid)',arg=uid)
        assert page.evaluate('uid=>sidebarSessions().find(r=>r.uid===uid).nest_parent',uid)==(None if delayed else parent)
        if not delayed:
            # Use the same verified caller that attached the first child.
            status, raw = forward({**requests[-1], 'request_id':'explicit-no-parent', 'no_parent':True})
            assert status == 200, raw
            independent = json.loads(raw)
            assert independent['uid'] != uid and not independent['session'].get('nest_parent'), independent
            page.evaluate('loadSessions(true)')
            page.wait_for_function("uid => sidebarSessions().some(r => r.uid === uid && !r.nest_parent)",
                                   arg=independent['uid'])
        if delayed and source == 'kiro':
            # Explicitly releasing a pending child must cancel its original proof.
            status,raw = forward({**requests[-1], 'request_id':'released-before-evidence'})
            assert status == 200, raw
            released = json.loads(raw)['uid']
            assert released != uid
            reply = page.request.post(base+'/api/session/nest',data={'uid':released,'parent_uid':None})
            assert reply.ok,reply.text()
        # The dispatcher exits; attachment must survive both exit and retry.
        shutil.rmtree(pb/'300'); shutil.rmtree(pb/'400')
        if not delayed or with_agent:
            shutil.rmtree(pa/'200')
            (pa/'net/tcp').write_text('header\n')
        # An independent retry before the Hub starts cannot replace the original caller.
        assert forward(requests[-1])[0] == 200
        if delayed:
            if source == 'kiro':
                destination.close()
                stack.callback(stop_private_sdkhosts,b)
                base = stack.enter_context(server(SimpleNamespace(root=b), binary, 'off', {
                    **peer.env, 'SESSIONDOCK_NATIVE_SDKS':'auto',
                    'SESSIONDOCK_LIFECYCLE_DIR':str(b/'ledger'), 'SESSIONDOCK_PTYHOST_DIR':str(peer.host_dir),
                    'SESSIONDOCK_STATE_DIR':str(b/'state'), **extras[1]}))
                port = urlsplit(base).port
                page.goto(base,wait_until='domcontentloaded'); page.wait_for_function('T.listLoaded')
                # A new loopback origin starts in the collapsed-children view.
                if not page.evaluate('S.nest'): page.locator('#nest-toggle').click()
                status, raw = forward(requests[-1])
                assert status == 200 and json.loads(raw)['uid'] == uid, raw
            if with_agent:
                source_report = page.request.get(source_base+'/api/process-links').json()
                assert any(r.get('closed_at') and (r.get('session') or {}).get('sid')==THREAD
                    for r in source_report['connections']), 'expected retained source connection'
            hub.start()
            page.wait_for_function('''([uid,node,sid]) => {
                const parent = sidebarSessions().find(r=>r.uid===uid)?.nest_parent;
                return parent?.node_id === node && parent.sid === sid;
            }''',arg=[uid,nodes[0].nid,THREAD])
            if source == 'kiro':
                page.wait_for_function('uid=>sidebarSessions().some(r=>r.uid===uid && !r.nest_parent)',arg=released)
            if not with_agent:
                shutil.rmtree(pa/'200')
                (pa/'net/tcp').write_text('header\n')
        page.goto(f'http://127.0.0.1:{hub.port}',wait_until='domcontentloaded')
        child_uid, parent_uid = scoped(nodes[1].nid,uid),scoped(nodes[0].nid,corpus.uid('parent'))
        page.wait_for_function('T.listLoaded')
        if not page.evaluate('S.nest'): page.locator('#nest-toggle').click()
        page.wait_for_function('''([child,parent,node]) => {
            const rows = sidebarSessions();
            return rows.some(row=>row.uid===parent) && rows.some(row=>row.uid===child && row.nest_parent?.node_id===node);
        }''',arg=[child_uid,parent_uid,nodes[0].nid])
        parent_row=page.locator(f'#side .item[data-uid="{parent_uid}"]')
        child_row=page.locator(f'#side .item[data-uid="{child_uid}"]')
        if not child_row.is_visible(): parent_row.locator('.nest-caret').click()
        expect(child_row).to_be_visible(); expect(child_row).to_have_attribute('data-depth','1')
        child_row.click(); expect(page.locator('#sdk-input')).to_be_visible()
        if screenshots:
            screenshots.mkdir(parents=True,exist_ok=True)
            for width,theme in [(1280,'light'),(390,'dark')]:
                page.set_viewport_size({'width':width,'height':900}); page.emulate_media(color_scheme=theme)
                if width==390 and page.locator('#detail .mobile-back').is_visible():
                    page.locator('#detail .mobile-back').click()
                page.screenshot(path=str(screenshots/f'{source}-{with_agent}-{delayed}-{width}.png'),full_page=True)
            page.set_viewport_size({'width':1280,'height':900})
        child_row.click(button='right')
        with page.expect_response(lambda r:r.url.endswith('/api/session/nest')) as detached:
            page.locator('#item-menu [data-act="detach"]').click()
        assert detached.value.ok,detached.value.text()
        assert forward(requests[-1])[0]==200
        page.reload(wait_until='domcontentloaded')
        page.wait_for_function('uid=>sidebarSessions().some(r=>r.uid===uid)',arg=child_uid)
        assert not page.evaluate('uid=>sidebarSessions().find(r=>r.uid===uid).nest_parent',child_uid)
        hub.stop(); hub.start()
        page.reload(wait_until='domcontentloaded')
        page.wait_for_function('uid=>sidebarSessions().some(r=>r.uid===uid)',arg=child_uid)
        assert not page.evaluate('uid=>sidebarSessions().find(r=>r.uid===uid).nest_parent',child_uid)
        page.goto(base,wait_until='domcontentloaded'); page.wait_for_function('T.listLoaded')
        open_dialog(page)
        page.locator(f'input[name=new-source][value={source}]').check()
        page.locator('#new-cwd').fill(str(getattr(peer,'work',b)))
        with page.expect_response(lambda r:r.url.endswith(f'/api/{endpoint}/create')) as independent:
            page.locator('#new-session-go').click()
        assert independent.value.ok,independent.value.text()
        other=independent.value.json()
        assert other['uid']!=uid and not other['session'].get('nest_parent'),other
        expect(page.locator('#new-session-dialog')).to_be_hidden()
        expect(page.locator('#sdk-input')).to_be_visible()
    print(f'PASS {source}, collector={with_agent}, delayed={delayed}: cold SSH SDK create, scoped parent receipt/list/Hub, exit/retry, detach and ambiguous reused PID',flush=True)


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary',type=Path,default=BINARY)
    parser.add_argument('--hub-binary',type=Path)
    parser.add_argument('--with-agent',action='store_true')
    parser.add_argument('--agent-binary',type=Path,default=REPO/'target/release/resource-agent')
    parser.add_argument('--sources',default='codex,kiro')
    parser.add_argument('--screenshots',type=Path)
    args=parser.parse_args(); binary=args.binary.resolve()
    with tempfile.TemporaryDirectory(prefix='sd-sdk-ssh-') as tmp,sync_playwright() as pw:
        browser=pw.chromium.launch(headless=True)
        try:
            for source in args.sources.split(','):
                for delayed in (False, True):
                    root=Path(tmp)/f'{source}-{delayed}'; root.mkdir()
                    exercise(browser,binary,args.hub_binary or binary.with_name('sessiondock-hub'),root,source,args.with_agent,args.agent_binary.resolve(),args.screenshots,delayed)
        finally:browser.close()


if __name__=='__main__':main()
