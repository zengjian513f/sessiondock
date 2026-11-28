#!/usr/bin/env python3
# run_validation: skip
# Requires a separate private filesystem for concurrent moves.
"""A stalled transfer must not serialize other groups or its own cancellation."""
import argparse
from transfer_ui import select_target, submit_transfer, wait_transfer
from contextlib import ExitStack
import http.client
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import io
import tarfile
import shlex
import subprocess
from pathlib import Path
import tempfile
import threading
import time
from types import SimpleNamespace
from playwright.sync_api import sync_playwright, expect
from history_fixtures import BINARY, Corpus, isolated_server
from session_files_browser import fixture, uid
from session_transfer_browser import ident
from hub_fixtures import Hub, free_port, scoped
from node_auth_fixtures import node_env, TOKEN
from session_bundle_browser import Peer, node_call, open_move_dialog
from session_prefix_browser import seed
from session_native_transfer import move_group
from session_transfer_cache_fixtures import Opens


def main():
    parser=argparse.ArgumentParser(description=__doc__);parser.add_argument('--binary',type=Path,default=BINARY)
    parser.add_argument('--screenshots',type=Path)
    parser.add_argument('--peer',required=True)
    args=parser.parse_args()
    if args.screenshots: args.screenshots.mkdir(parents=True,exist_ok=True)
    with tempfile.TemporaryDirectory(prefix='sessiondock-transfer-isolation-') as tmp, sync_playwright() as pw, ExitStack() as stack:
        root=Path(tmp);roots,claude,_,_=fixture(root/'source');source=Corpus(root/'source');destination=Corpus(root/'destination')
        for corpus in (source,destination):
            for name in ('state','proc','ids','trash'): (corpus.root/name).mkdir(parents=True)
        roots['codex']=str(source.root/'codex')
        unrelated=source.root/'grok/project'/ident(900)
        (unrelated/'compaction_checkpoints').mkdir(parents=True)
        (unrelated/'summary.json').write_text(json.dumps({'info':{'id':ident(900),'cwd':str(source.root/'cwd')},'generated_title':'Unrelated target history'}))
        (unrelated/'chat_history.jsonl').write_text('{"type":"user","content":"Unrelated"}\n')
        checkpoint=unrelated/'compaction_checkpoints/unrelated.json'
        checkpoint.write_text(json.dumps({'compacted_history':[{'type':'user','content':'unrelated '*10000}]}))
        other_grok=unrelated.parent/ident(901)
        other_grok.mkdir()
        (other_grok/'summary.json').write_text(json.dumps({'info':{'id':ident(901),'cwd':str(source.root/'cwd')},'generated_title':'Independent transfer'}))
        (other_grok/'chat_history.jsonl').write_text('{"type":"assistant","content":"Independent Grok answer"}\n')
        # Neither unreadable/dangling project content nor a huge sparse build
        # output is part of a session migration.
        cwd=source.root/'cwd';(cwd/'dangling-project').symlink_to(root/'missing')
        with (cwd/'build-output').open('wb') as out:out.truncate(8*1024**3)
        huge_atime=(cwd/'build-output').stat().st_atime_ns
        real_port=free_port();blocked=threading.Event();release=threading.Event();held={'id':None,'phase':'manifest'}
        wire={'framing':None,'relayed':0}
        class Proxy(BaseHTTPRequestHandler):
            def log_message(self,*args):pass
            def do_GET(self):self.forward()
            def do_POST(self):self.forward()
            def forward(self):
                body=self.rfile.read(int(self.headers.get('Content-Length','0')))
                operation=json.loads(body).get('operation_id') if body and self.headers.get('Content-Type','').startswith('application/json') else None
                pause = self.path.endswith('/transfer/manifest') if held['phase']=='manifest' else self.path.endswith('/transfer/reserve') and (destination.root/'state/transfers'/str(operation)/'operation.json').exists()
                if pause and (held['id'] is None or operation==held['id']):
                    blocked.set();release.wait(120)
                remote=http.client.HTTPConnection('127.0.0.1',real_port,timeout=35)
                try:
                    remote.request(self.command,self.path,body=body,headers={k:v for k,v in self.headers.items() if k.lower() not in ('host','connection')})
                    response=remote.getresponse();data=response.read();self.send_response(response.status)
                    for key,value in response.getheaders():
                        if key.lower() not in ('transfer-encoding','content-length','connection'):self.send_header(key,value)
                    framing=wire['framing'] if self.path.endswith('/transfer/manifest') and response.status==200 and operation!=held['id'] else None
                    if framing:
                        # A native projection's numeric byte arrays are cheap on
                        # the wire but expensive as serde_json::Value. Unknown
                        # fields also exercise forwarding without Hub rewriting.
                        prefix=data.rstrip()[:-1]+b',"wire_padding":['
                        block=b'0,'*32768;blocks=1152;suffix=b'0]}'
                        size=len(prefix)+len(block)*blocks+len(suffix)
                        self.send_header('Transfer-Encoding','chunked') if framing=='chunked' else self.send_header('Content-Length',str(size))
                        self.end_headers()
                        def send(part):
                            if framing=='chunked':self.wfile.write(('%x\r\n'%len(part)).encode())
                            self.wfile.write(part)
                            if framing=='chunked':self.wfile.write(b'\r\n')
                        send(prefix)
                        for _ in range(blocks):send(block)
                        send(suffix)
                        if framing=='chunked':self.wfile.write(b'0\r\n\r\n')
                        wire['relayed']+=1
                    else:
                        self.send_header('Content-Length',str(len(data)));self.end_headers();self.wfile.write(data)
                except (BrokenPipeError,ConnectionResetError,ConnectionRefusedError,http.client.RemoteDisconnected):pass
                finally:remote.close()
        proxy=ThreadingHTTPServer(('127.0.0.1',0),Proxy);proxy.daemon_threads=True
        threading.Thread(target=proxy.serve_forever,daemon=True).start()
        stack.callback(proxy.server_close);stack.callback(proxy.shutdown);stack.callback(release.set)
        a=SimpleNamespace(name='source',nid='a'*32,port=proxy.server_port,token=TOKEN)
        b=SimpleNamespace(name='target',nid='b'*32,port=free_port(),token=TOKEN)
        # The receiver runs locally so its file opens and staging can be observed.
        # Seed the SSH source with the synthetic provider roots, then leave only
        # the unrelated checkpoint on the receiver.
        upstream=SimpleNamespace(nid=a.nid,port=real_port)
        peer=Peer(args.peer,root,source,roots,upstream,args.binary)
        stack.callback(peer.close)
        seed(peer,source)
        seeded=root/'source-fixtures';seeded.mkdir()
        for kind in ('claude','grok'):
            native_root=Path(roots[kind])
            native_root.rename(seeded/kind)
            native_root.mkdir()
        unrelated.parent.mkdir(parents=True)
        (seeded/'grok'/unrelated.relative_to(roots['grok'])).rename(unrelated)
        peer.call('start')
        (destination.root/'ids/node-id').write_text(b.nid+'\n')
        env=node_env(destination.root,b.port,'127.0.0.0/8')
        env.update({f'SESSIONDOCK_{key.upper()}_ROOT':value for key,value in roots.items()})
        env['SESSIONDOCK_PROC_ROOT']=str(destination.root/'proc')
        stack.enter_context(isolated_server(destination,args.binary,state_dir=destination.root/'state',trash_dir=destination.root/'trash',extra_env=env))
        hubroot=root/'hub';hubroot.mkdir();hub=Hub(args.binary.resolve().with_name('sessiondock-hub'),hubroot,[a,b]);hub.start();stack.callback(hub.stop)
        browser=pw.chromium.launch(headless=True);stack.callback(browser.close)
        context=browser.new_context(service_workers='block');stack.callback(context.close)
        base=f'http://127.0.0.1:{hub.port}'
        def choose(page,selected,origin=a,target=b):
            page.goto(base,wait_until='networkidle')
            dlg=open_move_dialog(page,scoped(origin.nid,selected))
            select_target(dlg,target.nid)
            return dlg
        compatibility=context.new_page()
        def old_plan(route):
            response=route.fetch();data=response.json();data.pop('new_ids',None)
            route.fulfill(response=response,json=data)
        compatibility.route('**/api/session/clone/plan',old_plan,times=1)
        grok=uid('grok',source.root/'grok/project'/ident(10))
        check=choose(compatibility,grok)
        expect(check.locator('.transfer-error')).to_contain_text('源机器版本尚不支持保留 UID')
        expect(check.locator('.clone-confirm')).to_be_disabled()
        select_target(check,a.nid)
        select_target(check,b.nid)
        expect(check.locator('.clone-confirm')).to_be_enabled()
        check.locator('.clone-cancel').click()
        compatibility.close()
        print('PASS unsupported plan fails before execution; a supported preview permits retry',flush=True)
        first=context.new_page()
        dialog=choose(first,uid('claude',claude[2]))
        with first.expect_response('**/api/session/transfer/start') as accepted:
            dialog.locator('.clone-confirm').click()
        assert accepted.value.status==202,accepted.value.text()
        held['id']=accepted.value.json()['request']['operation_id']
        assert blocked.wait(5),'first transfer never reached preparation'
        expect(dialog.locator('.transfer-progress')).to_have_attribute('data-phase','preparing',timeout=10000)
        unrelated_watch=Opens([checkpoint]);stack.callback(unrelated_watch.close)
        for framing in ('length','chunked'):
            wire['framing']=framing
            second=context.new_page()
            group,answer=(grok,'Grok answer 10') if framing=='length' else (uid('grok',other_grok),'Independent Grok answer')
            other=choose(second,group)
            moved=submit_transfer(second,other,base)
            assert moved['phase']=='complete',moved
            assert not release.is_set()
            expect(second.get_by_text(answer,exact=True)).to_be_visible()
            memory=Path(f'/proc/{hub.process.pid}/status').read_text()
            high_kib=int(next(line.split()[1] for line in memory.splitlines() if line.startswith('VmHWM:')))
            assert high_kib<200*1024,(framing,high_kib)
            print(f'PASS Chromium move with 72 MiB numeric manifest, {framing} framing; Hub peak {high_kib} KiB',flush=True)
            second.close()
        assert wire['relayed']==2,wire
        wire['framing']=None
        assert not unrelated_watch.take(),'target publication scanned unrelated checkpoint history'
        target_cache=json.loads((destination.root/'state/transfers/relationships-v1.json').read_text())
        assert str(unrelated/'chat_history.jsonl') not in {row[0] for row in target_cache},'target rebuilt whole-store relationships'
        print('PASS cold target verifies only delivered histories without scanning unrelated checkpoints',flush=True)
        assert (cwd/'build-output').stat().st_atime_ns==huge_atime
        print('PASS independent group finishes while another transfer is stalled; huge/unrelated cwd content is never read',flush=True)
        started=time.monotonic()
        with first.expect_response(lambda r:r.url.endswith('/api/session/transfer/cancel'),timeout=10000) as cancelled:
            dialog.locator('.transfer-abort').click()
        assert cancelled.value.ok,cancelled.value.text()
        assert time.monotonic()-started<10
        operation=json.loads(peer.read(destination.root/'state/transfers'/held['id']/'operation.json'))
        assert operation['phase']=='aborted'
        assert all(peer.read(path) for path in claude.values())
        print('PASS in-flight Chromium cancellation bypasses execution lock and restores source before stalled request is released',flush=True)
        release.set()
        first.close()
        claude_uid=uid('claude',claude[2])
        for action in ('cancel','close','background','crash','restart-hub'):
            # Hold the source's final recheck after a complete bundle was received,
            # before publishing anything. Both nodes must reclaim their payloads.
            blocked.clear();release.clear();held.update(id=None,phase='received')
            page=context.new_page();dialog=choose(page,claude_uid)
            # The UI already owns its own preview; capture the request it submits.
            with page.expect_response('**/api/session/transfer/start') as accepted:
                dialog.locator('.clone-confirm').click()
            assert accepted.value.status==202,accepted.value.text()
            request=accepted.value.json()['request']
            operation=request['operation_id'];held['id']=operation
            assert blocked.wait(10),action
            target_dir=destination.root/'state/transfers'/operation
            assert (target_dir/'operation.json').exists()
            assert any(path.name!='operation.json' for path in target_dir.iterdir())
            started=time.monotonic()
            if action=='cancel':
                with page.expect_response('**/api/session/transfer/cancel',timeout=10000) as cancelled:
                    dialog.locator('.transfer-abort').click()
                assert cancelled.value.ok,cancelled.value.text()
                assert time.monotonic()-started<10
            else:
                if action=='close':
                    dialog.locator('.transfer-close').click()
                    expect(dialog).to_have_count(0)
                elif action=='crash':
                    page.close()
                elif action=='background':
                    page.route('**/api/session/transfer/progress',lambda route:route.abort())
                else:
                    hub.stop();hub.start()
                if action in ('background','crash'):
                    time.sleep(36)
                journal=hubroot/'transfers'/f'{operation}.json'
                assert json.loads(journal.read_text())['phase'] not in ('aborted','aborting'),action
                release.set()
                if action=='crash':page=context.new_page();page.goto(base)
                if action=='background':page.unroute('**/api/session/transfer/progress')
                result=wait_transfer(page,base,request,phases=('complete','aborted'))
                assert result['phase']=='complete',result
                if action=='restart-hub' and args.screenshots:
                    for width,theme in ((1440,'dark'),(390,'light')):
                        page.set_viewport_size({'width':width,'height':900})
                        page.emulate_media(color_scheme=theme)
                        page.screenshot(path=str(args.screenshots/f'completed-{width}-{theme}.png'),full_page=True)
                if action=='background':
                    expect(dialog).to_have_count(0,timeout=15000)
                    expect(page.locator('#side .item.sel')).to_have_attribute('data-uid',result['result']['target_uid'])
                for path in claude.values():assert path.is_file(),path
                page.goto(base,wait_until='networkidle')
                back=move_group(page,hub,scoped(b.nid,claude_uid),a,len(claude)+1)
                assert back['phase']=='complete',back
                assert all(peer.read(path) for path in claude.values())
                print('PASS '+action+' preserves the accepted move through completion',flush=True)
                page.close()
                continue
            source_journal=json.loads(peer.read(destination.root/'state/transfers'/operation/'operation.json'))
            assert source_journal['phase']=='aborted'
            assert json.loads((target_dir/'operation.json').read_text())['phase']=='aborted'
            entries=subprocess.check_output(['ssh','-o','BatchMode=yes',args.peer,
                'ls -1A -- '+shlex.quote(str(target_dir))],text=True).splitlines()
            assert set(entries)=={'operation.json','startup-index-v1.json'},entries
            assert {path.name for path in target_dir.iterdir()}=={'operation.json','startup-index-v1.json'}
            assert all(peer.read(path) for path in claude.values())
            assert not list((source.root/'claude').rglob('.sessiondock-*.pending'))
            print('PASS '+action+' reclaims both staged copies and preserves source; elapsed '+str(round(time.monotonic()-started,2))+'s',flush=True)
            release.set()
            if not page.is_closed():page.close()
        direct=SimpleNamespace(port=real_port)
        status,raw=node_call(direct,'/api/session/clone/plan',{'uid':claude_uid,'target_node':b.nid})
        assert status==200,raw
        operation=json.loads(raw)['operation_id']
        status,archive=node_call(direct,'/api/session/transfer/export',{'operation_id':operation})
        assert status==200,archive[:200]
        with tarfile.open(fileobj=io.BytesIO(archive)) as package:
            first=package.next()
            prefix=first.offset_data+((first.size+511)//512)*512
        receiving=http.client.HTTPConnection('127.0.0.1',b.port,timeout=5)
        try:
            receiving.putrequest('POST','/api/session/transfer/receive')
            receiving.putheader('Content-Length',str(len(archive)))
            receiving.putheader('X-SessionDock-Protocol','1')
            receiving.putheader('X-SessionDock-Node-Token',TOKEN)
            receiving.endheaders(archive[:prefix])
            deadline=time.monotonic()+5
            while not list((destination.root/'state/transfers').glob('incoming-*/receiving')):
                assert time.monotonic()<deadline,'receiver did not start reading file payloads'
                time.sleep(.02)
            status,raw=node_call(b,'/api/session/transfer/interrupt',{'operation_id':operation})
            assert status==200,raw
            response=receiving.getresponse()
            assert response.status>=400,response.read()
            response.read()
            assert not list((destination.root/'state/transfers').glob('incoming-*'))
            print('PASS node interrupt stops a real receive worker waiting for payload bytes and removes temporary data',flush=True)
        finally:receiving.close()


if __name__ == "__main__":
    main()
