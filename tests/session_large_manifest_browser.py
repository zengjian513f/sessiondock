#!/usr/bin/env python3
# run_validation: skip
# Requires an explicit SSH peer with a separate private filesystem.
"""Chromium transfers a group whose native database makes the manifest exceed 64 MiB."""
import argparse
from transfer_ui import select_target, seed_names, wait_transfer
from contextlib import ExitStack
import json
from pathlib import Path
import sqlite3
import tempfile
import time
from types import SimpleNamespace
from playwright.sync_api import sync_playwright, expect
from history_fixtures import BINARY, Corpus, isolated_server
from hub_fixtures import Hub, free_port, scoped
from node_auth_fixtures import node_env, TOKEN
from session_clone_browser import prepare
from session_transfer_browser import ident
from session_bundle_browser import open_move_dialog, Peer


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary',type=Path,default=BINARY)
    parser.add_argument('--progress',action='store_true',help='Add large related histories and verify live work counters in the dialog')
    parser.add_argument('--preserve',action='store_true',help='Compatibility flag; moves always preserve session identities')
    parser.add_argument('--peer',required=True,help='SSH peer with shared checkout; move between private local filesystems')
    args=parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='sessiondock-large-manifest-') as tmp, sync_playwright() as pw, ExitStack() as stack:
        root=Path(tmp);source=prepare(root/'source');destination=Corpus(root/'destination')
        custom_title,name_raw,names_before=seed_names(source.root/'codex',ident(2))
        if args.progress:
            row=json.dumps({'type':'event_msg','payload':{'type':'token_count','info':{'progress_fixture':'x'*16384}}})+'\n'
            for key in ('a','b','grandchild'):
                with source.paths[key].open('a') as stream:
                    for _ in range(2048):stream.write(row)
        roots={kind:str(source.root/kind) for kind in ('codex','claude','grok')}
        payload=json.dumps({'type':'message','content':'native projection payload '+('x'*(34*1024*1024))})
        database=source.root/'codex/thread_history_1.sqlite'
        with sqlite3.connect(database) as db:
            db.execute('INSERT INTO thread_items VALUES (?,?,?,?)',(ident(2),'large-turn','large-item',payload))
        a=SimpleNamespace(name='source',nid='a'*32,port=free_port(),token=TOKEN)
        b=SimpleNamespace(name='destination',nid='b'*32,port=free_port(),token=TOKEN)
        for node,corpus in ((a,source),(b,destination)):
            for name in ('state','proc','ids','trash'):(corpus.root/name).mkdir(parents=True,exist_ok=True)
            (corpus.root/'ids/node-id').write_text(node.nid+'\n')
        peer=Peer(args.peer,root,source,roots,b,args.binary)
        stack.callback(peer.close)
        for node,corpus in ((a,source),(b,destination)):
            if node is b:
                peer.call('start');continue
            env=node_env(corpus.root,node.port,'127.0.0.0/8')
            env.update({f'SESSIONDOCK_{k.upper()}_ROOT':v for k,v in roots.items()})
            env['SESSIONDOCK_PROC_ROOT']=str(corpus.root/'proc')
            env['SESSIONDOCK_CODEX_INDEX']=str(source.root/'codex/session_index.jsonl')
            stack.enter_context(isolated_server(corpus,args.binary,state_dir=corpus.root/'state',trash_dir=corpus.root/'trash',extra_env=env))
        hubroot=root/'hub';hubroot.mkdir();hub=Hub(args.binary.resolve().with_name('sessiondock-hub'),hubroot,[a,b]);hub.start();stack.callback(hub.stop)
        browser=pw.chromium.launch(headless=True);stack.callback(browser.close)
        page=browser.new_page();page.set_default_timeout(30000)
        telemetry=[]
        def observe(response):
            if response.url.endswith('/progress') and response.ok:
                data=response.json()
                if data.get('work'):telemetry.append((time.monotonic(),data))
        page.on('response',observe)
        page.add_init_script("""document.addEventListener('DOMContentLoaded',()=>{
          window.progressPaints=[];
          let previous='';
          new MutationObserver(records=>{
            const removed=records.flatMap(r=>[...r.removedNodes]).find(n=>n.id==='clone-group-dialog');
            const box=document.querySelector('.transfer-progress:not([hidden])') || removed?.querySelector('.transfer-progress:not([hidden])');
            if(!box)return;
            const bar=box.querySelector('[role=progressbar]');
            const detail=box.querySelector('.transfer-progress-detail')?.textContent;
            const key=box.dataset.phase+'|'+detail+'|'+bar.getAttribute('aria-valuenow');
            if(key===previous)return;previous=key;
            window.progressPaints.push({at:performance.now(),phase:box.dataset.phase,detail,
              percent:bar.getAttribute('aria-valuenow'),text:bar.getAttribute('aria-valuetext'),
              width:bar.querySelector('i').style.width});
          }).observe(document.body,{subtree:true,childList:true,attributes:true,characterData:true});
        });""")
        errors=[];page.on('pageerror',lambda e:errors.append(str(e)))
        page.goto(f'http://127.0.0.1:{hub.port}',wait_until='networkidle')
        selected=scoped(a.nid,source.uid('a'))
        dialog=open_move_dialog(page,selected)
        select_target(dialog, b.nid)
        expect(dialog.locator('.clone-confirm')).to_be_enabled(timeout=30000)
        started=time.monotonic()
        with page.expect_response('**/api/session/transfer/start') as accepted:
            dialog.locator('.clone-confirm').click()
        assert accepted.value.status==202,accepted.value.text()
        request=accepted.value.json()['request']
        operation_dir=source.root/'state/transfers'/request['operation_id']
        # Terminal compaction discards these images. Inspect the actual manifest
        # during transmission while it still owns both native snapshots.
        manifest=operation_dir/'export-manifest.json'
        while not manifest.is_file():
            assert time.monotonic()-started<120, 'export manifest was never published'
            page.wait_for_timeout(50)
        images=json.loads(manifest.read_bytes())['operation']
        native_bytes=sum(len(json.dumps(images[k],separators=(',',':'))) for k in ('native','rewritten'))
        assert native_bytes>64*1024*1024,native_bytes
        progress=wait_transfer(page,f'http://127.0.0.1:{hub.port}',request,timeout=180)
        assert progress['phase']=='complete',progress
        result=progress['result']
        page.wait_for_function('uid=>S.sel===uid',arg=result['target_uid'])
        expect(page.get_by_text('Branch A current',exact=True)).to_be_visible(timeout=30000)
        expect(page.locator('.dtitle h2')).to_contain_text(custom_title)
        operation=result['operation_id']
        receipt=json.loads((source.root/'state/transfers'/operation/'operation.json').read_text())
        native_id=result['link_map']['codex:'+ident(2)].split(':',1)[1]
        assert native_id==ident(2)
        target_names=peer.read(source.root/'codex/session_index.jsonl')
        assert name_raw in target_names,target_names
        source_names=(source.root/'codex/session_index.jsonl').read_bytes()
        assert source_names==names_before
        target_db=root/'target-history.sqlite';target_db.write_bytes(peer.read(database))
        assert receipt['phase']=='retired'
        assert not source.paths['a'].exists()
        assert any((source.root/'trash').glob('move-*/manifest.json'))
        with sqlite3.connect(target_db) as db:
            assert db.execute('SELECT count(*) FROM thread_items WHERE thread_id=? AND item_json=?',(native_id,payload)).fetchone()==(1,)
        assert not errors,errors
        if args.progress:
            paints=page.evaluate('window.progressPaints')
            report=Path('target/session-transfer-progress-report.json');report.parent.mkdir(exist_ok=True)
            report.write_text(json.dumps(paints,ensure_ascii=False,indent=2))
            quantified=[p for p in paints if p['detail'] and p['percent'] is not None]
            assert len(quantified)>5,paints
            for paint in quantified:
                assert 0<=float(paint['percent'])<=100,paint
                assert paint['width']==paint['percent']+'%',paint
                assert paint['detail'] in paint['text'] and '总进度' in paint['text'],paint
            assert any('复制相关历史' in p['detail'] for p in paints),paints
            assert any('→' in p['detail'] and p['percent'] is not None for p in paints),paints
            assert any('保存迁移记录' in p['detail'] for p in paints),paints
            assert any(p['phase']=='rechecking' and p['detail'] for p in paints),paints
            amounts=[float(p['percent']) for p in paints]
            assert amounts==sorted(amounts),('overall progress went backwards',paints)
            assert all(float(p['percent'])<100 for p in paints if p['phase']!='complete'),paints
            assert paints[-1]['phase']=='complete' and amounts[-1]==100,paints
            print('PASS continuous overall progress through files and phases; 100% only on completion',flush=True)
            # Actual bytes advance repeatedly inside one step, not just phase changes.
            counters={}
            for at,data in telemetry:
                for step in data['work']:
                    key=(data['phase'],step['label'])
                    counters.setdefault(key,set()).add(step['done'])
            changing={str(k):len(v) for k,v in counters.items() if len(v)>=2}
            assert changing,counters
            running=[p for p in paints if p['phase'] not in ('planning','planned','complete') and p['detail']]
            gaps=[b['at']-a['at'] for a,b in zip(running,running[1:])]
            gaps.sort()
            print('PROGRESS '+json.dumps({'paints':len(paints),'changing_steps':changing,
                'gap_p95_ms':round(gaps[int((len(gaps)-1)*.95)],1) if gaps else None,
                'gap_max_ms':round(max(gaps),1) if gaps else None},ensure_ascii=False),flush=True)
        print(f'PASS Chromium move: native before/after {native_bytes/1024/1024:.1f} MiB, target history and exact native payload intact, {time.monotonic()-started:.2f}s',flush=True)


if __name__ == "__main__":
    main()
