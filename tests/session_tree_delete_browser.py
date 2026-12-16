#!/usr/bin/env python3
"""Whole-tree deletion through Chromium and Hub, with private native fixtures."""
import argparse
from contextlib import ExitStack
from functools import partial
import json
from pathlib import Path
import tempfile
import shutil
import time
from types import SimpleNamespace
from playwright.sync_api import expect, sync_playwright
from droid_sdk_fixtures import native_records, native_uid as droid_native_uid, project_key as droid_project_key
from history_fixtures import BINARY, isolated_server
from session_clone_browser import prepare
from session_cli_browser import cli
from transfer_ui import seed_names
from session_transfer_browser import ident
from hub_fixtures import Hub, free_port, scoped
from node_auth_fixtures import node_env, TOKEN
from popups import on_popup
from spawned_by_fixtures import proc_pid
from session_files_browser import fixture, uid as file_uid


def check_cli_tree_delete(page, cmd, uid, web_plan, corpus):
    args = ["delete", uid, "--tree"]
    plan = cmd(*args)
    expected = {row["uid"] for row in web_plan["sessions"]}
    assert plan["preview"] and plan["confirm_required"], plan
    assert len(plan["members"]) == len(expected) and set(plan["members"]) == expected, plan
    assert plan["session_count"] == web_plan["session_count"], plan
    assert not cmd("trash")["items"]
    request = ["--request-id", plan["request_id"]]
    cmd(*args, *request, "--confirm", succeeds=False)
    assert all(path.exists() for path in corpus.paths.values())
    assert not cmd("trash")["items"]

    confirmed = [*args, *request, "--confirm", "--members", ",".join(plan["members"])]
    started = cmd(*confirmed)
    assert started["request_id"] == plan["request_id"], started
    deadline = time.monotonic() + 20
    while True:
        state = cmd(*args, *request, "--status")
        if state["phase"] == "complete":
            break
        assert state["phase"] == "checking" and time.monotonic() < deadline, state
        time.sleep(.1)
    assert {row["uid"] for row in state["deleted"]} == expected, state
    entries = cmd("trash")["items"]
    assert len(entries) == 1 and {row["uid"] for row in entries[0]["sessions"]} == expected, entries
    assert corpus.paths["unrelated"].exists()

    page.locator("#trash-reload").click()
    entry = page.locator(".trash-item")
    expect(entry).to_have_count(1)
    expect(entry).to_contain_text(f"会话树 · {web_plan['session_count']} 个会话")
    entry.get_by_role("button", name="恢复整棵树", exact=True).click()
    expect(entry).to_have_count(0, timeout=20000)
    assert cmd(*confirmed)["phase"] == "complete"
    assert not cmd("trash")["items"] and all(path.exists() for path in corpus.paths.values())
    print("PASS CLI tree preview, explicit members, completion, browser trash restore and idempotent replay", flush=True)


def main():
    parser=argparse.ArgumentParser();parser.add_argument('--binary',type=Path,default=BINARY);args=parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='sessiondock-tree-browser-') as tmp, tempfile.TemporaryDirectory(prefix='sessiondock-tree-trash-',dir='/dev/shm') as recycle, sync_playwright() as pw:
        root=Path(tmp);corpus=prepare(root/'node');trash=Path(recycle)
        roots,claude,_,_=fixture(root/'files')
        droid_root=root/'files/droid/sessions'
        droid_cwd=root/'droid-work'; droid_cwd.mkdir(parents=True,exist_ok=True)
        droid_sid='20000000-0000-4000-8000-000000000001'
        droid_path=droid_root/droid_project_key(droid_cwd)/(droid_sid+'.jsonl')
        droid_path.parent.mkdir(parents=True,exist_ok=True)
        droid_rows=native_records(droid_sid,droid_cwd,[('Droid tree delete fixture','Droid tree answer')])
        droid_rows[0]['title']='Droid tree delete fixture'
        droid_bytes=b''.join((json.dumps(r,ensure_ascii=False)+'\n').encode() for r in droid_rows)
        droid_settings=droid_path.with_suffix('.settings.json')
        droid_settings_bytes=json.dumps({'modelId':'fake-droid'}).encode()
        droid_path.write_bytes(droid_bytes); droid_settings.write_bytes(droid_settings_bytes)
        droid_local_uid=droid_native_uid(droid_path)
        roots['droid']=str(droid_root)
        metadata=corpus.root/'state/session-metadata.json'
        document=json.loads(metadata.read_text())
        document['sessions'][file_uid('claude',claude[2])]={'nest_parent':{'source':'codex','sid':ident(2)},'starred':True}
        document['sessions'][file_uid('grok',root/'files/grok/project'/ident(10))]={'nest_parent':{'source':'claude','sid':ident(2)},'starred':True}
        metadata.write_text(json.dumps(document))
        extra_before={str(p):p.read_bytes() for name in ('claude','grok') for p in (root/'files'/name).rglob('*') if p.is_file()}
        title,_,_=seed_names(corpus.root/'codex',ident(2))
        before={str(p):p.read_bytes() for p in corpus.paths.values()}
        names=(corpus.root/'codex/session_index.jsonl').read_bytes()
        meta=(corpus.root/'state/session-metadata.json').read_bytes()
        node=SimpleNamespace(name='test',nid='a'*32,port=free_port(),token=TOKEN)
        (corpus.root/'ids').mkdir();(corpus.root/'ids/node-id').write_text(node.nid+'\n')
        (root/'hub').mkdir()
        browser=pw.chromium.launch(headless=True,args=['--no-sandbox'])
        receipts=[];hub=None
        try:
            for restart in (False,True):
                with ExitStack() as stack:
                    env=node_env(corpus.root,node.port,'127.0.0.0/8')
                    env.update({f'SESSIONDOCK_{k.upper()}_ROOT':v for k,v in roots.items()})
                    env['SESSIONDOCK_TRASH_DIR']=str(trash)
                    env['SESSIONDOCK_PROC_ROOT']=str(corpus.root/'proc')
                    env['SESSIONDOCK_CODEX_INDEX']=str(corpus.root/'codex/session_index.jsonl')
                    local, _ = stack.enter_context(isolated_server(corpus,args.binary,state_dir=corpus.root/'state',extra_env=env))
                    if hub is None:hub=Hub(args.binary.resolve().with_name('sessiondock-hub'),root/'hub',[node])
                    hub.start();stack.callback(hub.stop)
                    context=browser.new_context(service_workers='block',viewport={'width':390 if restart else 1280,'height':900},has_touch=True);stack.callback(context.close)
                    page=context.new_page();page.goto(f'http://127.0.0.1:{hub.port}',wait_until='networkidle')
                    on_popup(page,lambda d:d.accept())
                    uid=scoped(node.nid,corpus.uid('a'))
                    if not restart:
                        hub_sources = page.evaluate('SessionDockCapabilities.config.session_delete_tree_sources')
                        assert isinstance(hub_sources, list) and all(s in hub_sources for s in ('claude', 'codex', 'grok', 'droid', 'codebuddy', 'omp')), hub_sources
                        droid_uid = scoped(node.nid, droid_local_uid)
                        droid_item = page.locator(f'#side .item[data-uid="{droid_uid}"]')
                        expect(droid_item).to_be_visible()
                        droid_item.click()
                        expect(page.locator('#a-delete-tree')).not_to_have_attribute('aria-disabled', 'true')
                        expect(page.locator('#a-delete-tree')).to_have_attribute('title', '删除会话树')
                        droid_item.click(button='right')
                        expect(page.locator('#item-menu [data-act="delete-tree"]')).not_to_have_attribute('aria-disabled', 'true')
                        page.locator('#item-menu [data-act="delete-tree"]').click()
                        droid_dialog = page.locator('#delete-tree-dialog')
                        expect(droid_dialog.locator('.tree-confirm')).to_be_enabled(timeout=20000)
                        expect(droid_dialog.locator('.clone-status')).to_contain_text('1 个会话')
                        droid_dialog.locator('.tree-confirm').click()
                        expect(droid_dialog.locator('.transfer-progress-label')).to_have_text('整棵会话树已移入回收站', timeout=20000)
                        assert not droid_path.exists() and not droid_settings.exists()
                        droid_dialog.locator('.tree-close').click()
                        page.locator('#trash').click()
                        droid_trash = page.locator('.trash-item')
                        expect(droid_trash).to_have_count(1)
                        droid_trash.locator('[data-act="restore"]').click()
                        expect(droid_trash).to_have_count(0, timeout=20000)
                        page.locator('#trash-done').click()
                        assert droid_path.read_bytes() == droid_bytes and droid_settings.read_bytes() == droid_settings_bytes
                        local_page = context.new_page()
                        try:
                            local_page.goto(local, wait_until='networkidle')
                            node_sources = local_page.evaluate('SessionDockCapabilities.config.session_delete_tree_sources')
                            assert isinstance(node_sources, list) and 'droid' in node_sources, node_sources
                            assert local_page.evaluate("uid => treeDeleteUnavailable({uid, source: 'droid'})", droid_local_uid) == ''
                            assert local_page.evaluate("() => treeDeleteUnavailable({uid: 'opencode:ses_x', source: 'opencode'})") != ''
                        finally:
                            local_page.close()
                        print('PASS Droid & capabilities.session_delete_tree_sources unlock tree delete and restore cleanly', flush=True)
                        leaf_uid=scoped(node.nid,corpus.uid('unrelated'))
                        page.locator(f'#side .item[data-uid="{leaf_uid}"]').click()
                        expect(page.locator('#a-session-action')).to_have_attribute('aria-label','删除当前会话')
                        # BUG-20261006-044032: deletion scopes remain labelled in the
                        # menu even when a wide header could fit two bare icons.
                        for width in (2400, 1280, 424, 390):
                            page.set_viewport_size({'width':width,'height':900})
                            if not page.locator('#a-more').is_visible():
                                page.locator(f'#side .item[data-uid="{leaf_uid}"]').click()
                            expect(page.locator('#session-actions-menu')).to_be_hidden()
                            page.locator('#a-more').click()
                            menu_actions=page.locator('#session-actions-menu')
                            for selector,label,icon in (
                                ('#a-delete-tree','删除会话树','#i-tree'),
                                ('#a-session-action','删除当前会话','#i-trash'),
                            ):
                                entry=menu_actions.locator(selector)
                                expect(entry.locator('span')).to_be_visible()
                                expect(entry).to_have_text(label)
                                expect(entry.locator('use')).to_have_attribute('href',icon)
                            expect(menu_actions.locator('use[href="#i-trash"]')).to_have_count(1)
                            page.keyboard.press('Escape')
                            expect(page.locator('#a-more')).to_be_focused()
                        page.set_viewport_size({'width':1280,'height':900})
                    page.locator(f'#side .item[data-uid="{uid}"]').click()
                    expect(page.locator('#a-session-action')).to_have_attribute('aria-label','删除当前会话')
                    page.set_viewport_size({'width':390 if restart else 1280,'height':900})
                    print('PASS deletion scopes labelled with distinct icons at desktop and mobile widths',flush=True)
                    # Real process observations disable both entry points, including
                    # a menu already open when a native session starts or stops.
                    attempts=[]
                    page.on('request',lambda r: attempts.append(r.url) if '/api/session/tree/' in r.url else None)
                    action=page.locator('#a-delete-tree')
                    expect(action).not_to_have_attribute('aria-disabled','true')
                    proc=corpus.root/'proc';(proc/'stat').write_text('btime 1700000000\n')
                    proc_pid(proc,100,'codex',['codex'],1,fds={3:str(corpus.paths['a'])})
                    page.evaluate('async () => await pollLive(true)')
                    expect(action).to_have_attribute('aria-disabled','true')
                    expect(action).to_have_attribute('title','会话正在运行，请先停止后再删除会话树。')
                    if not action.is_visible():page.locator('#a-more').click()
                    assert float(action.evaluate('b => getComputedStyle(b).opacity'))==.55
                    action.click(force=True);action.tap(force=True);action.focus();page.keyboard.press('Enter')
                    expect(page.locator('#delete-tree-dialog')).to_have_count(0)
                    page.keyboard.press('Escape')
                    if restart:page.locator('.mobile-back').first.click()
                    sidebar=page.locator(f'#side .item[data-uid="{uid}"]')
                    sidebar.click(button='right')
                    menu=page.locator('#item-menu [data-act="delete-tree"]')
                    expect(menu).to_have_attribute('aria-disabled','true')
                    menu.click(force=True);menu.tap(force=True);menu.focus();page.keyboard.press('Enter')
                    expect(page.locator('#delete-tree-dialog')).to_have_count(0)
                    assert not attempts,attempts
                    shutil.rmtree(proc/'100');page.evaluate('async () => await pollLive(true)')
                    expect(menu).not_to_have_attribute('aria-disabled','true')
                    expect(action).not_to_have_attribute('aria-disabled','true')
                    expect(action).to_have_attribute('title','删除会话树')
                    proc_pid(proc,100,'codex',['codex'],1,fds={3:str(corpus.paths['a'])})
                    page.evaluate('async () => await pollLive(true)')
                    expect(menu).to_have_attribute('aria-disabled','true')
                    expect(action).to_have_attribute('aria-disabled','true')
                    shutil.rmtree(proc/'100');page.evaluate('async () => await pollLive(true)')
                    expect(menu).not_to_have_attribute('aria-disabled','true')
                    page.keyboard.press('Escape');sidebar.click()
                    print('PASS active tree-delete entry disabled in detail/sidebar; mouse, touch and keyboard blocked; live stop/start refreshes both controls',flush=True)
                    def open_tree(context_menu=False):
                        if context_menu:
                            page.locator(f'#side .item[data-uid="{uid}"]').click(button="right")
                            actions=page.locator('#item-menu button[data-act]').evaluate_all('(buttons) => buttons.map(b => b.dataset.act)')
                            assert all(action in actions for action in ('start-sdk','start-cli','clone','delete-tree')),actions
                            expect(page.locator('#item-menu [data-act="clone"]')).to_have_text('迁移会话树…')
                            page.locator('#item-menu [data-act="delete-tree"]').click()
                        button=page.locator('#a-delete-tree')
                        if not context_menu:
                            if not button.is_visible():page.locator('#a-more').click()
                            button.click()
                        dialog=page.locator('#delete-tree-dialog')
                        expect(dialog.locator('.tree-confirm')).to_be_enabled(timeout=20000)
                        expect(dialog.locator('.clone-status')).to_contain_text('14 个会话')
                        expect(dialog.locator('tbody')).to_contain_text(title)
                        shots=Path('target/tree-delete-review');shots.mkdir(parents=True,exist_ok=True)
                        page.screenshot(path=str(shots/('mobile.png' if restart else 'desktop.png')),full_page=True)
                        return dialog
                    if restart:
                        # A completed ID remains complete after restart and restoration.
                        old=receipts[-1]
                        result=page.request.post(f'http://127.0.0.1:{hub.port}/api/session/tree/delete',data=old)
                        assert result.ok,result.text()
                        assert result.json()['phase']=='complete',result.text()
                        assert all(Path(p).read_bytes()==b for p,b in before.items())
                        print('PASS durable retry after restore/restart never deletes restored files',flush=True)
                    dialog=open_tree(context_menu=not restart)
                    dialog.locator('.tree-close').click()
                    assert all(Path(p).read_bytes()==b for p,b in before.items())
                    print('PASS preview/cancel leaves all histories and custom titles unchanged',flush=True)
                    if not restart:
                        # Compare the copy inventory without staging native files.
                        if not page.locator('#a-clone-group').is_visible():page.locator('#a-more').click()
                        with page.expect_response('**/api/session/transfer/tree') as response:page.locator('#a-clone-group').click()
                        copied=response.value.json()
                        page.locator('#clone-group-dialog .clone-cancel').click()
                        expect(page.locator('#clone-group-dialog')).to_have_count(0)
                        with page.expect_response('**/api/session/tree/plan') as response:dialog=open_tree()
                        preview=response.value.json()
                        assert {m['uid'] for m in preview['sessions']}=={m['uid'] for m in copied['sessions']}
                        # Add a related physical candidate after preview: no partial deletion.
                        added=corpus.paths['a'].with_name('rollout-new-related.jsonl')
                        added.write_bytes(corpus.paths['a'].read_bytes().replace(ident(2).encode(),ident(90).encode()).replace(ident(3).encode(),ident(91).encode()))
                        dialog.locator('.tree-confirm').click()
                        expect(dialog.locator('.transfer-error')).to_contain_text('成员已变化',timeout=20000)
                        assert all(Path(p).read_bytes()==b for p,b in before.items())
                        dialog.locator('.tree-close').click();added.unlink()
                        print('PASS migration discovery parity and changed-membership refusal before any deletion',flush=True)
                    dialog=open_tree()
                    if not restart:
                        proc=corpus.root/'proc';(proc/'stat').write_text('btime 1700000000\n')
                        proc_pid(proc,100,'codex',['codex'],1,fds={3:str(corpus.paths['a-agent'])})
                        dialog.locator('.tree-confirm').click()
                        expect(dialog.locator('.transfer-error')).to_contain_text('仍在运行',timeout=20000)
                        assert all(Path(p).read_bytes()==b for p,b in before.items())
                        assert all(Path(p).read_bytes()==b for p,b in extra_before.items())
                        shutil.rmtree(proc/'100');dialog.locator('.tree-close').click()
                        print('PASS running hidden agent refuses the entire mixed-provider tree',flush=True)
                        dialog=open_tree()
                    meta=metadata.read_bytes()
                    values=[]
                    page.expose_function('treeProgress',lambda value:values.append(value))
                    page.evaluate('''() => {const bar=document.querySelector('#delete-tree-dialog [role=progressbar]'); new MutationObserver(()=>window.treeProgress(Number(bar.getAttribute('aria-valuenow')))).observe(bar,{attributes:true,attributeFilter:['aria-valuenow']});}''')
                    if restart:
                        def lose_reply(route):
                            response = route.fetch()
                            print(f'INFO simulated lost delete response: HTTP {response.status}', flush=True)
                            route.abort('failed')
                        page.route('**/api/session/tree/delete',lose_reply,times=1)
                    started=time.monotonic()
                    with page.expect_request('**/api/session/tree/delete') as outgoing:dialog.locator('.tree-confirm').click()
                    receipts.append(outgoing.value.post_data_json)
                    try:
                        expect(dialog.locator('.transfer-progress-label')).to_have_text('整棵会话树已移入回收站',timeout=20000)
                    except AssertionError:
                        print('DELETE diagnostic: ' + dialog.inner_text(), flush=True)
                        print('DELETE requests: ' + json.dumps(attempts), flush=True)
                        raise
                    elapsed=time.monotonic()-started
                    print(f'INFO confirmed tree delete to completed UI: {elapsed:.3f}s',flush=True)
                    assert values and values==sorted(values) and values[-1]==100,values
                    for key,p in corpus.paths.items():
                        assert p.exists()==(key=='unrelated'),(key,p)
                    assert all(not Path(p).exists() for p in extra_before),[p for p in extra_before if Path(p).exists()]
                    assert (corpus.root/'codex/session_index.jsonl').read_bytes()==names
                    assert (corpus.root/'state/session-metadata.json').read_bytes()==meta
                    entries=[p for p in trash.iterdir() if p.is_dir()]
                    assert len(entries)==1,entries
                    manifest=json.loads((entries[0]/'manifest.json').read_text())
                    assert len(manifest['sessions'])==15,manifest
                    repeat=page.request.post(f'http://127.0.0.1:{hub.port}/api/session/tree/delete',data=receipts[-1]);assert repeat.ok,repeat.text()
                    assert repeat.json()['phase']=='complete'
                    dialog.locator('.tree-close').click()
                    # Open trash after list/heading layout settles; otherwise a
                    # ResizeObserver callback can close the mobile overflow menu.
                    page.evaluate('new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))')
                    if restart:page.locator('#header-more-btn').click()
                    page.locator('#trash').click()
                    item=page.locator('.trash-item');expect(item).to_have_count(1)
                    expect(item).to_contain_text('会话树 · 14 个会话')
                    item.get_by_role('button',name='恢复整棵树',exact=True).click()
                    expect(item).to_have_count(0,timeout=20000)
                    assert all(Path(p).read_bytes()==b for p,b in before.items())
                    assert (corpus.root/'codex/session_index.jsonl').read_bytes()==names
                    assert (corpus.root/'state/session-metadata.json').read_bytes()==meta
                    assert all(Path(p).read_bytes()==b for p,b in extra_before.items())
                    print(f'PASS {"mobile" if restart else "desktop"} tree delete: hidden ancestor, sibling, physical generations, agents, unrelated retained, monotonic progress, cross-device byte-exact restore, lost response recovery',flush=True)
                    if not restart:
                        cmd = partial(cli, args.binary.resolve(), f"http://127.0.0.1:{hub.port}", root, local)
                        check_cli_tree_delete(page, cmd, uid, preview, corpus)
        finally:browser.close()
    return 0

if __name__=='__main__':raise SystemExit(main())
