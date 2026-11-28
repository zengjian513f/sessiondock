#!/usr/bin/env python3
# run_validation: skip
# Requires an explicit private SSH peer.
"""Two private nodes: existing complex history prefixes, merge and recovery."""
# run_validation: skip
# Explicit SSH peer required; invoked directly as documented.
import argparse
import base64
from transfer_ui import select_target, submit_transfer, wait_transfer
from contextlib import ExitStack
import json
import os
from pathlib import Path
import sqlite3
import tempfile
from types import SimpleNamespace
from playwright.sync_api import sync_playwright, expect
from history_fixtures import BINARY, Corpus, isolated_server
from session_clone_browser import prepare
from session_files_browser import fixture, uid
from session_transfer_browser import ident
from session_bundle_browser import Peer, node_call, open_move_dialog
from hub_fixtures import Hub, free_port, scoped
from node_auth_fixtures import node_env, TOKEN


def seed(peer, source):
    entries=[]
    for kind in ('claude','codex','grok'):
        for p in (source.root/kind).rglob('*'):
            row={'relative':str(p.relative_to(source.root)), 'mode':p.stat().st_mode & 0o777}
            if p.is_symlink():row.update(kind='symlink',target=os.readlink(p))
            elif p.is_dir():row.update(kind='directory')
            else:row.update(kind='file',bytes=base64.b64encode(p.read_bytes()).decode())
            entries.append(row)
    peer.call('seed_cwd',path=str(source.root),entries=entries)


def transfer(page, hub, selected, target, count, error=None, stage_receiver=None):
    base=f'http://127.0.0.1:{hub.port}'
    refreshed=page.request.get(base+'/api/sessions?force=1')
    assert refreshed.ok,refreshed.text()
    page.goto(base,wait_until='networkidle')
    expect(page.locator(f'#node-chips [data-node="{target}"]')).not_to_have_attribute('aria-disabled','true',timeout=30000)
    dialog=open_move_dialog(page,selected)
    expect(dialog.locator('.clone-members tbody tr')).to_have_count(count)
    with page.expect_response('**/api/session/clone/plan') as planned:
        select_target(dialog,target)
    assert planned.value.ok,planned.value.text()
    plan=planned.value.json()
    assert plan['new_ids'] is False and plan['mode']=='move'
    if stage_receiver:
        source,destination,uid=stage_receiver
        operation={'operation_id':plan['operation_id']}
        status,archive=node_call(source,'/api/session/transfer/export',operation)
        assert status==200,archive[:200]
        status,raw=node_call(destination,'/api/session/transfer/receive',raw=archive)
        assert status==200,raw
        status,raw=node_call(destination,'/api/session/clone',{**operation,'uid':uid})
        assert status==200 and json.loads(raw)['phase']=='ready',raw
        return operation
    job=submit_transfer(page,dialog,base)
    if error:
        if job['phase']!='aborted':
            job=wait_transfer(page,base,job['request'],phases=('aborted',))
        assert job['code']==error,job
        return job
    assert job['phase']=='complete',job
    return job['result']


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--peer',required=True)
    parser.add_argument('--binary',type=Path,default=BINARY)
    parser.add_argument('--restart-binary',type=Path,help='Read the ready journal and recover using an older binary on the peer')
    args=parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='sessiondock-prefix-browser-') as tmp, sync_playwright() as pw:
        browser=pw.chromium.launch(headless=True)
        try:
            for provider in ('codex','claude','grok'):
                root=Path(tmp)/provider;root.mkdir()
                if provider=='codex':
                    source=prepare(root/'source');selected=source.uid('a');count=6
                    primary=source.paths['a'];extra={'type':'event_msg','payload':{'type':'user_message','message':'PREFIX_EXTENDED'}}
                    roots={k:str(source.root/k) for k in ('claude','codex','grok')}
                else:
                    roots,main,side,agent=fixture(root/'source');source=Corpus(root/'source')
                    (source.root/'state').mkdir();(source.root/'proc').mkdir()
                    roots['codex']=str(source.root/'codex')
                    primary=main[2] if provider=='claude' else source.root/'grok/project'/ident(10)/'chat_history.jsonl'
                    selected=uid(provider,primary if provider=='claude' else primary.parent);count=4
                    extra=({'type':'user','sessionId':ident(2),'uuid':ident(888),'parentUuid':ident(154),
                            'cwd':str(source.root/'cwd'),'message':{'role':'user','content':'PREFIX_EXTENDED'}}
                           if provider=='claude' else {'type':'user','content':'PREFIX_EXTENDED'})
                for name in ('ids','trash'):(source.root/name).mkdir()
                a=SimpleNamespace(name='source',nid='a'*32,port=free_port(),token=TOKEN)
                b=SimpleNamespace(name='destination',nid='b'*32,port=free_port(),token=TOKEN)
                (source.root/'ids/node-id').write_text(a.nid+'\n')
                peer=Peer(args.peer,root,source,roots,b,args.binary)
                with ExitStack() as stack:
                    stack.callback(peer.close)
                    seed(peer,source)
                    source_metadata=source.root/'state/session-metadata.json'
                    source_doc=json.loads(source_metadata.read_text()) if source_metadata.exists() else {'schema_version':1,'revision':1,'sessions':{}}
                    source_doc['sessions'][selected]={'group':'source-group','fork_parent_visible':True}
                    source_metadata.write_text(json.dumps(source_doc))
                    target_metadata=root/'destination/state/session-metadata.json'
                    target_before={'starred':True,'starred_at':123,'group':'target-group','timeline_revision':7}
                    unrelated='claude:ffffffffffffffff'
                    peer.write(target_metadata,json.dumps({'schema_version':1,'revision':1,'sessions':{
                        selected:target_before,unrelated:{'starred':True}}}).encode())
                    before=primary.read_bytes();primary.write_bytes(before+json.dumps(extra).encode()+b'\n')
                    after=primary.read_bytes()
                    old_files={str(primary):before}
                    old_rollout=None
                    if provider=='codex':
                        old_rollout=source.paths['a-old']
                        old_files[str(old_rollout)]=old_rollout.read_bytes()
                        old_rollout.write_bytes(old_files[str(old_rollout)]+json.dumps(extra).encode()+b'\n')
                        old_rollout_after=old_rollout.read_bytes()
                    summary=None
                    if provider=='grok':
                        summary=primary.parent/'summary.json';old_summary=summary.read_bytes()
                        doc=json.loads(old_summary);doc['generated_title']='Prefix extended';summary.write_text(json.dumps(doc));new_summary=summary.read_bytes();old_files[str(summary)]=old_summary
                    if provider=='codex':
                        database=source.root/'codex/state_5.sqlite'
                        with sqlite3.connect(database) as db:db.execute('UPDATE threads SET name=? WHERE id=?',('Native extended',ident(2)))
                    env=node_env(source.root,a.port,'127.0.0.0/8')
                    env.update({f'SESSIONDOCK_{k.upper()}_ROOT':v for k,v in roots.items()})
                    env['SESSIONDOCK_PROC_ROOT']=str(source.root/'proc')
                    stack.enter_context(isolated_server(source,args.binary,state_dir=source.root/'state',trash_dir=source.root/'trash',extra_env=env))
                    peer.call('start')
                    hubroot=root/'hub';hubroot.mkdir()
                    hub=Hub(args.binary.resolve().with_name('sessiondock-hub'),hubroot,[a,b]);hub.start();stack.callback(hub.stop)
                    context=browser.new_context(service_workers='block');stack.callback(context.close)
                    page=context.new_page()
                    # Equal history has no evidence to choose one divergent preference set.
                    primary.write_bytes(before)
                    transfer(page,hub,scoped(a.nid,selected),b.nid,count,error='move_conflict')
                    assert json.loads(peer.read(target_metadata))['sessions'][selected]==target_before
                    primary.write_bytes(after)
                    # A target with independent continuation is never replaced.
                    divergent=before+json.dumps({'type':'user','content':'TARGET_ONLY'}).encode()+b'\n'
                    peer.write(primary,divergent)
                    transfer(page,hub,scoped(a.nid,selected),b.nid,count,error='move_conflict')
                    assert peer.read(primary)==divergent and primary.read_bytes()==after
                    peer.write(primary,before)
                    print('PASS '+provider+' divergent target rejected through Chromium without overwriting either side',flush=True)
                    # Extending native history does not authorize erasing an
                    # existing target parent, including a remote same-SID link.
                    target_doc=json.loads(peer.read(target_metadata))
                    attached={**target_before,'nest_parent':{'source':provider,'sid':ident(2),'node_id':'d'*32},'nest_initialized':True}
                    target_doc['revision']+=1;target_doc['sessions'][selected]=attached
                    peer.write(target_metadata,json.dumps(target_doc).encode())
                    transfer(page,hub,scoped(a.nid,selected),b.nid,count,error='move_conflict')
                    assert peer.read(primary)==before and primary.read_bytes()==after
                    assert json.loads(peer.read(target_metadata))['sessions'][selected]==attached
                    target_doc['revision']+=1;target_doc['sessions'][selected]=target_before
                    peer.write(target_metadata,json.dumps(target_doc).encode())
                    print('PASS '+provider+' Chromium prefix import retains conflicting target attachment',flush=True)
                    if provider=='codex':
                        peer.call('stop')
                        changed=peer.call('thread_path',path=str(database),sid=ident(2),rollout=str(source.paths['parent']))
                        peer.call('start')
                        transfer(page,hub,scoped(a.nid,selected),b.nid,count,error='move_conflict')
                        assert peer.read(primary)==before
                        peer.call('stop')
                        peer.call('thread_path',path=str(database),sid=ident(2),rollout=changed['previous'])
                        peer.call('start')
                        print('PASS Codex same thread with different current rollout rejects prefix replacement',flush=True)
                    for move in (False,True):
                        result=transfer(page,hub,scoped(a.nid,selected),b.nid,count,
                            stage_receiver=None if move else (a,b,selected))
                        assert peer.read(primary)==after
                        if old_rollout:assert peer.read(old_rollout)==old_rollout_after
                        if summary:assert peer.read(summary)==new_summary
                        journal=root/'destination/state/transfers'/result['operation_id']/'operation.json'
                        operation=json.loads(peer.read(journal))
                        if not move:
                            assert operation['replaced_files'],operation
                            assert operation['phase']=='ready'
                            assert operation['metadata_replaced'][selected]==target_before
                        else:
                            assert operation['phase']=='complete'
                        published_metadata=json.loads(peer.read(target_metadata))['sessions'][selected]
                        assert published_metadata=={**source_doc['sessions'][selected],
                            'timeline_revision':7,'clone_operation':result['operation_id']},published_metadata
                        if not move and provider=='codex':
                            peer.call('receipt_fixture_sql',path=str(database),legacy=result['operation_id'])
                            receipt=peer.call('receipt',path=str(database),operation_id=result['operation_id'])['receipt']
                            old_rows=[r for t in receipt['replaced']['tables'] if t['name']=='threads' for r in t['rows']]
                            assert any(r['id']==ident(2) and r['name']=='Native a' for r in old_rows),receipt
                        if move:
                            assert not primary.exists()
                            print('PASS '+provider+' Chromium whole-group move extends target prefixes and retires source',flush=True)
                            continue
                        old_binary = ({'binary': str(args.restart_binary.resolve(strict=True))}
                                      if args.restart_binary else {})
                        if old_binary:
                            peer.call('stop')
                            peer.call('start', **old_binary)
                            status, raw = node_call(b, '/api/session/transfer/status', result)
                            assert status == 200 and json.loads(raw)['phase'] == 'ready', raw
                            print('PASS '+provider+' older binary reads the untouched ready journal',flush=True)
                        # Recreate a receiver crash after verification but before durable
                        # completion. Startup must compensate file and native-row changes.
                        peer.call('stop')
                        for target in operation['replaced_files']:
                            target=Path(target)
                            marker=target.with_name('.sessiondock-'+result['operation_id']+'-'+target.name+'.pending')
                            assert peer.read(marker)==peer.read(target)
                            # Interrupt between hard-link creation and atomic rename.
                            peer.call('link',path=str(marker.with_suffix('.publish')),source=str(target))
                        operation['phase']='verifying'
                        operation.pop('selection',None)
                        operation['moving']=False
                        peer.write(journal,json.dumps(operation).encode())
                        # A target writer after publication must prevent compensation.
                        changed=after+json.dumps({'type':'user','content':'TARGET_LATER'}).encode()+b'\n'
                        peer.write(primary,changed);peer.call('start', **old_binary)
                        held=json.loads(peer.read(journal))
                        assert held['phase']=='rollback_required' and peer.read(primary)==changed,held
                        peer.call('stop');peer.write(primary,after)
                        # Now resolve the file mismatch but introduce a target preference change.
                        # It must be preserved, and block file/native compensation too.
                        changed_doc=json.loads(peer.read(target_metadata))
                        changed_doc['sessions'][selected]={**published_metadata,'starred':True,'starred_at':987}
                        changed_doc['sessions'][unrelated]={'starred':True,'group':'concurrent-unrelated'}
                        peer.write(target_metadata,json.dumps(changed_doc).encode());peer.call('start', **old_binary)
                        held=json.loads(peer.read(journal))
                        assert held['phase']=='rollback_required' and peer.read(primary)==after,held
                        assert json.loads(peer.read(target_metadata))['sessions']==changed_doc['sessions']
                        peer.call('stop')
                        changed_doc=json.loads(peer.read(target_metadata));changed_doc['sessions'][selected]=published_metadata
                        peer.write(target_metadata,json.dumps(changed_doc).encode());peer.call('start', **old_binary)
                        assert peer.read(primary)==before
                        restored=json.loads(peer.read(target_metadata))['sessions']
                        assert restored[selected]==target_before
                        assert restored[unrelated]=={'starred':True,'group':'concurrent-unrelated'}
                        if summary:assert peer.read(summary)==old_summary
                        recovered=json.loads(peer.read(journal));assert recovered['phase']=='failed',recovered
                        if old_binary:
                            peer.call('stop')
                            peer.call('start')
                        for target in operation['replaced_files']:
                            # Recovery retains the exact original for later inspection.
                            assert peer.read(operation['replaced_files'][target]['backup'])==old_files[target]
                            assert peer.read(target)==old_files[target]
                        if provider=='codex':
                            with tempfile.NamedTemporaryFile(suffix='.sqlite') as local:
                                Path(local.name).write_bytes(peer.read(database))
                                with sqlite3.connect(local.name) as db:
                                    assert db.execute('SELECT name FROM threads WHERE id=?',(ident(2),)).fetchone()[0]=='Native a'
                        assert primary.read_bytes()==after
                        status,raw=node_call(a,'/api/session/transfer/release',{'operation_id':result['operation_id'],'completed':False})
                        assert status==200,raw
                        page.locator('#clone-group-dialog .clone-cancel').click()
                        print('PASS '+provider+' Chromium prefix receiver and restart restore original bytes and native rows',flush=True)
        finally:browser.close()


if __name__ == "__main__":
    main()
