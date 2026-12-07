#!/usr/bin/env python3
"""Real Chromium node/Hub deletion with private synthetic Agy picker and native files."""
import argparse
import json
import os
from pathlib import Path
import sqlite3
import shutil
import sys
import tempfile
from types import SimpleNamespace
from playwright.sync_api import expect, sync_playwright
from agy_delete_fixtures import FAKE, IDS, EMPTY_IDS, seed, seed_empty, retain_native_steps
from history_fixtures import BINARY, REPO, Corpus, isolated_server
from hub_fixtures import Hub, free_port
from send_browser import initialize
from agy_browser import process_alive


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary', type=Path, default=BINARY)
    parser.add_argument('--hub-binary', type=Path)
    args=parser.parse_args()
    sibling_hub=args.binary.with_name('sessiondock-hub')
    hub_binary=args.hub_binary or (sibling_hub if sibling_hub.is_file() else REPO/'target/debug/sessiondock-hub')
    root=Path(tempfile.mkdtemp(prefix='sessiondock-agy-delete-'))
    print('ROOT',root,flush=True)
    for n in ('home','host','ledger','state','work','bin','claude','codex','grok','opencode','mirror','proc','hub'):
        (root/n).mkdir(mode=0o700)
    native=root/'home/.gemini/antigravity-cli'
    native.parent.mkdir()
    seed(native,root/'work');seed_empty(native,root/'work')
    with sqlite3.connect(native/'conversation_summaries.db') as c:
        deleted_row=c.execute('SELECT * FROM conversation_summaries WHERE conversation_id=?',(IDS[0],)).fetchone()
    fake=root/'bin/agy';fake.write_text('#!'+str(Path(sys.executable).resolve())+'\n'+FAKE);fake.chmod(0o700)
    env={'HOME':str(root/'home'),'TERM':'xterm-256color','PATH':'/usr/bin:/bin','LANG':'C.UTF-8',
         'DELETE_NATIVE':str(native),'DELETE_LOG':str(root/'calls.jsonl')}
    config=root/'launcher.json';config.touch(mode=0o600)
    config.write_text(json.dumps({'schema':2,'host_binary':str(REPO/'target/debug/ptyhost'),'host_dir':str(root/'host'),
        'profiles':[{'id':'agy-cli-v1','source':'agy','executable':str(fake),'args':[],'env':env}]}))
    initialize('--initialize-lifecycle',root/'ledger',args.binary.resolve())
    token_file=root/'node.token';token_file.touch(mode=0o600);token_file.write_text('t'*40+'\n');port=free_port()
    extra={'SESSIONDOCK_AGY_HOME':str(native),'SESSIONDOCK_AGY_ROOT':str(root/'mirror'),
        'SESSIONDOCK_PROC_ROOT':str(root/'proc'),'SESSIONDOCK_NODE_BIND':f'127.0.0.1:{port}',
        'SESSIONDOCK_NODE_TOKEN_FILE':str(token_file),'SESSIONDOCK_NODE_ID_FILE':str(root/'node.id'),
        'SESSIONDOCK_NODE_PEERS':'127.0.0.0/8'}
    def exists(sid):
        with sqlite3.connect(f'file:{native}/conversation_summaries.db?mode=ro',uri=True) as c:
            return bool(c.execute('SELECT 1 FROM conversation_summaries WHERE conversation_id=?',(sid,)).fetchone())
    with isolated_server(Corpus(root),args.binary,host_dir=root/'host',lifecycle_dir=root/'ledger',
            launcher_config=config,state_dir=root/'state',trash_dir=root/'trash',extra_env=extra) as (base,_), sync_playwright() as pw:
        options={'headless':True}
        if os.environ.get('PLAYWRIGHT_CHROMIUM_EXECUTABLE'):options['executable_path']=os.environ['PLAYWRIGHT_CHROMIUM_EXECUTABLE']
        browser=pw.chromium.launch(**options)
        hub=Hub(hub_binary,root/'hub',[SimpleNamespace(port=port,token='t'*40,name='Fixture')]);hub.start()
        try:
            page=browser.new_page(viewport={'width':1280,'height':900});page.set_default_timeout(35000)
            def open_sid(url,sid):
                page.goto(url);page.wait_for_function('sid => S.sessions.some(r=>r.sid===sid)',arg=sid)
                uid=page.evaluate('sid => S.sessions.find(r=>r.sid===sid).uid',sid)
                item=page.locator(f'#side .item[data-uid="{uid}"]')
                if not item.is_visible() and page.locator('#detail .mobile-back:visible').count():
                    page.locator('#detail .mobile-back:visible').click()
                item.click()
                if sid in EMPTY_IDS:
                    expect(page.locator('#detail')).to_contain_text('0 条消息')
                    expect(page.locator('#detail')).not_to_contain_text('仅找到 Agy 的会话索引')
                else:
                    expect(page.locator('#msgs')).to_contain_text('fixture '+sid)
                return uid
            def menu():
                if not page.locator('#a-session-action').is_visible():page.locator('#a-more').click()
                page.locator('#a-session-action').click()
                popup=page.locator('dialog.app-popup[open]');expect(popup).to_contain_text('Agy 会话会永久删除');return popup
            for url,sid in zip((base,f'http://127.0.0.1:{hub.port}'),EMPTY_IDS):
                uid=open_sid(url,sid)
                for width,theme in ((1280,'light'),(390,'light'),(1280,'dark'),(390,'dark')):
                    page.set_viewport_size({'width':width,'height':900})
                    open_sid(url,sid)
                    page.evaluate('theme => document.documentElement.dataset.theme=theme',theme)
                    popup=menu()
                    page.screenshot(path=str(root/f'empty-{sid[-2:]}-{width}-{theme}.png'),full_page=True)
                    popup.locator('[data-popup-action="cancel"]').click()
                assert (native/'conversations'/(sid+'.db')).exists()
                page.set_viewport_size({'width':1280,'height':900})
                open_sid(url,sid)
                popup=menu()
                with page.expect_response(lambda r:r.request.method=='DELETE') as response:
                    popup.locator('[data-popup-action="ok"]').click()
                assert response.value.status==200,response.value.text()
                expect(page.locator('#detail')).to_contain_text('会话已从 Agy 删除')
                page.screenshot(path=str(root/f'empty-deleted-{sid[-2:]}.png'),full_page=True)
                assert exists(sid), 'empty cleanup must not rewrite the shared native index'
                assert not (native/'conversations'/(sid+'.db')).exists()
                assert not (native/'brain'/sid).exists()
                assert (root/'mirror/deleted'/sid).is_file()
                assert not (root/'calls.jsonl').exists(), 'empty deletion must not start/resume a CLI'
                page.reload();page.wait_for_function('T.listLoaded')
                assert not page.evaluate('sid => S.sessions.some(r=>r.sid===sid)',sid)
            print('PASS zero-step native carriers: node/Hub confirm, cancel, delete, refresh; no CLI launch',flush=True)
            uid=open_sid(base,IDS[0])
            for width in (1280,390):
                page.set_viewport_size({'width':width,'height':900})
                for theme in ('light','dark'):
                    page.emulate_media(color_scheme=theme)
                    open_sid(base,IDS[0]);popup=menu()
                    page.screenshot(path=str(root/f'confirm-{width}-{theme}.png'))
                    popup.locator('[data-popup-action="cancel"]').click()
            page.set_viewport_size({'width':1280,'height':900})
            open_sid(base,IDS[0])
            assert exists(IDS[0]) and not (root/'calls.jsonl').exists()
            (native/'mode').write_text('clean')
            brain = native/'brain'/IDS[0]
            (brain/'plan.md').write_text('Keep this artifact')
            (brain/'.system_generated/logs/transcript.jsonl').write_text('Older native transcript')
            popup=menu()
            with page.expect_response(lambda r:r.request.method=='DELETE') as response:popup.locator('[data-popup-action="ok"]').click()
            assert response.value.status==200,response.value.text()
            assert not exists(IDS[0]) and exists(IDS[1])
            calls=[json.loads(line) for line in (root/'calls.jsonl').read_text().splitlines()]
            assert calls==[{'clean':flag,'sid':IDS[0],'cwd':str(native)} for flag in ('--dry-run','--yes')],calls
            assert not (brain/'.system_generated/logs/transcript_full.jsonl').exists()
            assert not (brain/'.system_generated/logs/transcript.jsonl').exists()
            assert (brain/'plan.md').read_text()=='Keep this artifact'
            repeat=page.request.delete(base+'/api/session/'+uid)
            assert repeat.status==404,repeat.text()
            print('PASS cancel, native clean by exact same-title SID, transcripts removed, artifact retained',flush=True)
            # Replay the first inconsistent production event: a stale catalog row
            # reappears after confirmed deletion, without either native payload.
            with sqlite3.connect(native/'conversation_summaries.db') as c:
                c.execute('INSERT INTO conversation_summaries VALUES (?,?,?,?,?,?,?,?)',deleted_row)
            page.wait_for_timeout(1600)
            page.reload();page.wait_for_function('T.listLoaded')
            assert not page.evaluate('sid => S.sessions.some(r=>r.sid===sid)',IDS[0])
            for sid in EMPTY_IDS[:2]:
                assert not page.evaluate('sid => S.sessions.some(r=>r.sid===sid)',sid)
            assert not (root/'mirror/cli'/IDS[0]).exists()
            assert exists(IDS[0]), 'the mirror must not rewrite native catalog data'
            print('PASS stale native index does not resurrect a confirmed deletion',flush=True)
            for mode in ('clean-wrong','clean-cascade','clean-skipped'):
                sid=IDS[1]
                (native/'mode').write_text(mode)
                calls_before=len((root/'calls.jsonl').read_text().splitlines())
                open_sid(base,sid);popup=menu()
                with page.expect_response(lambda r:r.request.method=='DELETE') as response:
                    popup.locator('[data-popup-action="ok"]').click()
                assert response.value.status==500 and response.value.json()['code']=='agy_remove_failed',response.value.text()
                error=page.locator('dialog.app-popup[open]')
                expect(error).to_contain_text('删除未完成' if mode=='clean-skipped' else '删除未执行')
                error.locator('[data-popup-action="ok"]').click()
                calls=[json.loads(l) for l in (root/'calls.jsonl').read_text().splitlines()[calls_before:]]
                expected=['--dry-run','--yes'] if mode=='clean-skipped' else ['--dry-run']
                assert [(c.get('clean'),c.get('sid')) for c in calls]==[(flag,sid) for flag in expected],calls
                assert exists(sid) and exists(IDS[5])
            print('PASS clean refuses wrong SID and cascade; zero exit without deletion reports failure',flush=True)
            open_sid(base,IDS[1])  # Cache history before its native transcript disappears.
            retain_native_steps(native,IDS[1])
            for mode,sid in [('trust',IDS[1]),('wrong',IDS[1]),('mismatch',IDS[1]),('refuse',IDS[2])]:
                if mode=='wrong':
                    # Inherited native history is not an empty conversation either.
                    with sqlite3.connect(native/'conversations'/(sid+'.db')) as c:
                        c.execute('DELETE FROM steps')
                        c.execute("INSERT INTO parent_references VALUES (0, X'0102')")
                calls_before = len((root/'calls.jsonl').read_text().splitlines())
                (native/'mode').write_text(mode);open_sid(base,sid);popup=menu()
                with page.expect_response(lambda r:r.request.method=='DELETE',timeout=10000 if mode=='trust' else 40000) as response:popup.locator('[data-popup-action="ok"]').click()
                assert response.value.status==500 and response.value.json()['code']=='agy_remove_failed',response.value.text()
                expect(page.locator('dialog.app-popup[open]')).to_contain_text('删除失败')
                if mode in ('wrong','mismatch','refuse'):
                    phase='按完整会话 ID 核对选中行' if mode!='refuse' else '核对原生删除结果'
                    expect(page.locator('dialog.app-popup[open]')).to_contain_text(phase)
                    if mode in ('wrong','mismatch'):
                        expect(page.locator('dialog.app-popup[open]')).to_contain_text('未对应唯一选中的当前会话')
                    for width,theme in ((1280,'light'),(390,'dark')):
                        page.set_viewport_size({'width':width,'height':900})
                        page.evaluate('theme => document.documentElement.dataset.theme=theme',theme)
                        page.screenshot(path=str(root/f'{mode}-phase-{width}-{theme}.png'),full_page=True)
                    page.set_viewport_size({'width':1280,'height':900})
                if mode=='trust':
                    expect(page.locator('dialog.app-popup[open]')).to_contain_text('工作目录信任确认')
                    for width,theme in [(1280,'light'),(390,'light'),(1280,'dark'),(390,'dark')]:
                        page.set_viewport_size({'width':width,'height':900})
                        page.evaluate('theme => document.documentElement.dataset.theme=theme',theme)
                        page.screenshot(path=str(root/f'trust-{width}-{theme}.png'),full_page=True)
                    page.set_viewport_size({'width':1280,'height':900})
                page.locator('dialog.app-popup[open] [data-popup-action="ok"]').click()
                assert exists(sid) and (native/'conversations'/(sid+'.db')).exists()
                if sid==IDS[1]:
                    with sqlite3.connect(native/'conversations'/(sid+'.db')) as c:
                        table='steps' if mode=='trust' else 'parent_references'
                        assert c.execute('SELECT COUNT(*) FROM '+table).fetchone()[0]==1
                calls=[json.loads(l) for l in (root/'calls.jsonl').read_text().splitlines()]
                attempt = calls[calls_before:]
                assert sum(c.get('start') == sid for c in attempt) == (2 if mode in ('wrong','mismatch') else 1), attempt
                if mode == 'refuse':
                    assert [c.get('input') for c in attempt].count('y') == 1, attempt
                if mode in ('trust','wrong','mismatch'):assert not any(c.get('sid')==sid and c.get('input') in ('\x1bOS','y') for c in calls)
                if mode=='trust':assert not any(c.get('sid')==sid and 'input' in c for c in calls)
                assert not list((root/'host').glob('.agy-delete-*'))
                print('PASS',mode,'preserves native session (including missing transcript with real steps) and cleans worker',flush=True)
            (native/'mode').unlink()
            hub_url=f'http://127.0.0.1:{hub.port}'
            (native/'conversations'/(IDS[3]+'.db')).unlink()
            shutil.rmtree(native/'brain'/IDS[3])
            uid=open_sid(hub_url,IDS[3]);popup=menu()
            with page.expect_response(lambda r:r.request.method=='DELETE',timeout=40000) as response:popup.locator('[data-popup-action="ok"]').click()
            assert response.value.status==200,response.value.text()
            assert exists(IDS[3]) and exists(IDS[4])
            assert (root/'mirror/deleted'/IDS[3]).is_file()
            assert not (native/'conversations'/(IDS[3]+'.db')).exists()
            (native/'mode').write_text('clean')
            before=len((root/'calls.jsonl').read_text().splitlines())
            open_sid(hub_url,IDS[6]);popup=menu()
            with page.expect_response(lambda r:r.request.method=='DELETE') as response:
                popup.locator('[data-popup-action="ok"]').click()
            assert response.value.status==200,response.value.text()
            assert not exists(IDS[6]) and exists(IDS[4])
            calls=[json.loads(l) for l in (root/'calls.jsonl').read_text().splitlines()[before:]]
            assert [(c.get('clean'),c.get('sid')) for c in calls]==[(flag,IDS[6]) for flag in ('--dry-run','--yes')],calls
            print('PASS actual Hub forwards index-only deletion and native clean to owning node',flush=True)
            # Native catalog refresh can close the picker or clear its search.
            (native/'mode').write_text('reload')
            open_sid(hub_url,IDS[4])
            page.locator(f'#side .item[data-uid="{page.evaluate("S.sel")}"]').click(button='right')
            page.locator('#item-menu [data-act="pick"]').click()
            uid2=page.evaluate('sid => S.sessions.find(r=>r.sid===sid).uid',IDS[5])
            page.locator(f'#side .item[data-uid="{uid2}"] .t').click()
            empty_uid=page.evaluate('sid => S.sessions.find(r=>r.sid===sid).uid',EMPTY_IDS[2])
            page.locator(f'#side .item[data-uid="{empty_uid}"] .t').click()
            page.locator(f'#side .item[data-uid="{uid2}"]').click(button='right')
            page.locator('#side-pick-delete').click();popup=page.locator('dialog.app-popup[open]')
            expect(popup).to_contain_text('Agy 会话会永久删除')
            with page.expect_response(lambda r:'/api/sessions/delete' in r.url,timeout=40000) as response:popup.locator('[data-popup-action="ok"]').click()
            assert response.value.status==200,response.value.text()
            expect(page.locator('#detail')).to_contain_text('会话已从 Agy 删除')
            expect(page.locator('#detail-open-trash')).to_have_count(0)
            page.screenshot(path=str(root/'batch-reloaded.png'),full_page=True)
            assert not exists(IDS[4]) and not exists(IDS[5])
            assert exists(EMPTY_IDS[2]) and (root/'mirror/deleted'/EMPTY_IDS[2]).is_file()
            assert not (native/'conversations'/(EMPTY_IDS[2]+'.db')).exists()
            assert not (native/'brain'/EMPTY_IDS[2]).exists()
            assert exists(IDS[1]) and exists(IDS[2])
            page.reload();page.wait_for_function('T.listLoaded')
            assert not list((root/'host').glob('.agy-delete-*'))
            calls=[json.loads(l) for l in (root/'calls.jsonl').read_text().splitlines()]
            for sid,starts,resumes,filters in ((IDS[4],1,4,5),(IDS[5],2,3,3)):
                assert sum(c.get('start') == sid for c in calls) == starts,calls
                inputs=[c['input'] for c in calls if c.get('sid')==sid and 'input' in c]
                assert inputs.count('/resume\r')==resumes,inputs
                assert sum(sid in text for text in inputs)==filters,inputs
                assert inputs.count('\x1bOS')==inputs.count('y')==1,inputs
                assert inputs[-2:]==['\x1bOS','y'],inputs
                if sid == IDS[4]:
                    assert ('\x7f' * len(sid)) in inputs,inputs
                assert inputs.count('\x1b')==2,inputs
            assert all(not process_alive(c['pid']) for c in calls if 'start' in c)
            assert not any(c.get('start') in EMPTY_IDS for c in calls)
            print('PASS Hub batch recovers reset pickers before confirming once, deletes the selected SIDs and cleans workers',flush=True)
        finally:
            browser.close();hub.stop()
    with isolated_server(Corpus(root),args.binary,host_dir=root/'host',lifecycle_dir=root/'ledger',
            launcher_config=config,state_dir=root/'state',trash_dir=root/'trash',extra_env=extra) as (base,_), sync_playwright() as pw:
        browser=pw.chromium.launch(**options)
        try:
            page=browser.new_page();page.goto(base);page.wait_for_function('T.listLoaded')
            assert not page.evaluate('sid => S.sessions.some(r=>r.sid===sid)',IDS[0])
            for sid in EMPTY_IDS:
                assert not page.evaluate('sid => S.sessions.some(r=>r.sid===sid)',sid)
            # A real native payload appearing again overrides the old receipt.
            (native/'conversations'/(IDS[0]+'.db')).write_bytes(b'restored native fixture')
            page.wait_for_function('sid => S.sessions.some(r=>r.sid===sid)',arg=IDS[0],timeout=20000)
            uid=page.evaluate('sid => S.sessions.find(r=>r.sid===sid).uid',IDS[0])
            page.locator(f'#side .item[data-uid="{uid}"]').click()
            expect(page.locator('#detail')).to_contain_text('仅找到 Agy 的会话索引')
            assert not (root/'mirror/deleted'/IDS[0]).exists()
            print('PASS deletion survives service restart; genuine native restoration becomes visible',flush=True)
        finally:
            browser.close()


if __name__=='__main__':main()
