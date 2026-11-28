#!/usr/bin/env python3
"""Migration controls and recovery of already-published synthetic legacy receipts."""

import argparse
from transfer_ui import select_target, seed_names
from contextlib import ExitStack
import hashlib
import json
import os
import re
import uuid
from pathlib import Path
import sqlite3
import tempfile
from types import SimpleNamespace

from playwright.sync_api import expect, sync_playwright
from history_fixtures import BINARY, batch35_meta, codex_message, isolated_server
from session_transfer_browser import fixture, ident
from hub_fixtures import Hub, free_port, scoped
from node_auth_fixtures import node_env, TOKEN


def prepare_confirmed(page, node, operation):
    """Explicit execution preparation for publication fault injection only."""
    from node_auth_fixtures import GOOD
    reply = page.request.post(f'http://127.0.0.1:{node.port}/api/session/transfer/manifest',
                              headers=GOOD, data={'operation_id': operation})
    assert reply.ok, reply.text()


def prepare(root):
    cwd = root / 'workspace'
    cwd.mkdir(parents=True)
    corpus = fixture(root, cwd=cwd)
    home = root / 'codex'
    with sqlite3.connect(home / 'state_5.sqlite') as db:
        db.executescript('''
        CREATE TABLE threads(id TEXT PRIMARY KEY, rollout_path TEXT NOT NULL, name TEXT,
          is_pinned INTEGER, project_id TEXT REFERENCES projects(id), archived INTEGER, source TEXT,
          thread_section_id TEXT REFERENCES thread_sections(id));
        CREATE TABLE thread_spawn_edges(parent_thread_id TEXT, child_thread_id TEXT PRIMARY KEY, status TEXT);
        CREATE TABLE thread_dynamic_tools(thread_id TEXT, position INTEGER, name TEXT,
          description TEXT, input_schema TEXT, PRIMARY KEY(thread_id, position));
        CREATE TABLE projects(id TEXT PRIMARY KEY, name TEXT);
        CREATE TABLE project_roots(project_id TEXT REFERENCES projects(id), position INTEGER, path TEXT,
          PRIMARY KEY(project_id,position));
        CREATE TABLE thread_sections(id TEXT PRIMARY KEY, name TEXT);
        ''')
        db.execute('INSERT INTO projects VALUES (?,?)', ('external-project', 'Keep this project'))
        db.execute('INSERT INTO projects VALUES (?,?)', ('unrelated-project', 'Do not transfer'))
        db.execute('INSERT INTO project_roots VALUES (?,?,?)', ('external-project', 0, str(cwd)))
        db.execute('INSERT INTO thread_sections VALUES (?,?)', ('pinned-section', 'Pinned'))
        for key in ('parent', 'a', 'b', 'grandchild', 'parent-agent', 'a-agent', 'unrelated'):
            p = corpus.paths[key]
            meta = json.loads(p.read_text().splitlines()[0])['payload']
            db.execute('INSERT INTO threads VALUES (?,?,?,?,?,?,?,?)', (meta['id'], str(p),
                'Native ' + key, key == 'a', 'external-project', key == 'b', json.dumps(meta.get('source', 'cli')), 'pinned-section'))
        for parent, child in ((1,6),(2,7)):
            db.execute('INSERT INTO thread_spawn_edges VALUES (?,?,?)', (ident(parent), ident(child), 'completed'))
    with sqlite3.connect(home / 'state_5.sqlite') as db:
        for table,category in (('thread_attachments','attachment_type'),('thread_artifacts','artifact_type')):
            db.execute(f'CREATE TABLE {table}(id TEXT PRIMARY KEY,thread_id TEXT NOT NULL REFERENCES threads(id) ON DELETE CASCADE,'
                       f'{category} TEXT NOT NULL,identity_key TEXT NOT NULL,payload TEXT NOT NULL,created_at INTEGER NOT NULL,'
                       f'UNIQUE(thread_id,{category},identity_key))')
            for number in (2,8):
                # Same client identity is legal on different threads. Its payload is opaque.
                db.execute(f'INSERT INTO {table} VALUES (?,?,?,?,?,?)',
                           (f'{table}-{number}',ident(number),'test.note','shared-external-key',
                            json.dumps({'id':ident(number),'thread_id':ident(number),'text':'Literal '+ident(number)},indent=2),1234))
    with sqlite3.connect(home / 'thread_history_1.sqlite') as db:
        db.executescript('''
        CREATE TABLE thread_turns(thread_id TEXT, turn_id TEXT, rollout_ordinal INTEGER,
          rollout_byte_offset INTEGER, rollout_end_ordinal INTEGER, rollout_end_byte_offset INTEGER,
          first_user_item_id TEXT, final_agent_item_id TEXT, PRIMARY KEY(thread_id,turn_id));
        CREATE TABLE thread_items(thread_id TEXT,turn_id TEXT,item_id TEXT,item_json TEXT,
          PRIMARY KEY(thread_id,turn_id,item_id));
        CREATE TABLE thread_history_projection_state(thread_id TEXT PRIMARY KEY,
          next_rollout_byte_offset INTEGER,next_rollout_ordinal INTEGER);
        ''')
        db.execute('INSERT INTO thread_items VALUES (?,?,?,?)', (ident(7),ident(20),'exec-projection-only',json.dumps({
            'type':'collabAgentToolCall','id':'exec-projection-only','senderThreadId':ident(7),
            'receiverThreadIds':[ident(6)],'agentsStates':{ident(6):{'status':'completed','message':ident(6)}}})))
    # Realtime history has its own projection and identities, including references
    # to ordinary agent turns/items. Speech text is data, never an ID reference.
    realtime = [
        {'id':'voice-start','realtime_session_id':'voice-session','type':'realtime_session_started'},
        {'id':'voice-text','realtime_session_id':'voice-session','type':'transcript_segment',
         'role':'assistant','text':'Literal voice-session '+ident(2)},
        {'id':'voice-promoted','realtime_session_id':'voice-session','type':'bem_item_promoted',
         'turn_id':ident(20),'item_id':'exec-projection-only','presentation':{'type':'inline_markdown'}},
        {'id':'voice-end','realtime_session_id':'voice-session','type':'realtime_session_closed','outcome':'ended'},
    ]
    with sqlite3.connect(home / 'thread_history_1.sqlite') as db, corpus.paths['a'].open('a') as stream:
        db.execute('CREATE TABLE thread_realtime_items(thread_id TEXT NOT NULL,item_id TEXT NOT NULL, '
                   'rollout_ordinal INTEGER NOT NULL,created_at_ms INTEGER NOT NULL,item_type TEXT NOT NULL, '
                   'item_json TEXT NOT NULL,PRIMARY KEY(thread_id,item_id),UNIQUE(thread_id,rollout_ordinal))')
        for ordinal,item in enumerate(realtime,100):
            stream.write(json.dumps({'type':'realtime_item','payload':item})+'\n')
            db.execute('INSERT INTO thread_realtime_items VALUES (?,?,?,?,?,?)',
                       (ident(2),item['id'],ordinal,1234,item['type'],json.dumps(item)))
        # A projection-only record must also get a stable identity mapping.
        item={'id':'voice-only','realtime_session_id':'voice-only-session','type':'realtime_session_closed','outcome':'failed'}
        db.execute('INSERT INTO thread_realtime_items VALUES (?,?,?,?,?,?)',
                   (ident(2),item['id'],104,1235,item['type'],json.dumps(item)))
    with sqlite3.connect(home / 'goals_1.sqlite') as db:
        db.executescript("""
        CREATE TABLE thread_goals (
          thread_id TEXT PRIMARY KEY NOT NULL, goal_id TEXT NOT NULL, objective TEXT NOT NULL,
          status TEXT NOT NULL CHECK(status IN ('active','paused','blocked','usage_limited','budget_limited','complete')),
          token_budget INTEGER, tokens_used INTEGER NOT NULL DEFAULT 0, time_used_seconds INTEGER NOT NULL DEFAULT 0,
          created_at_ms INTEGER NOT NULL, updated_at_ms INTEGER NOT NULL);
        CREATE TABLE thread_goal_continuation_deferrals (
          thread_id TEXT PRIMARY KEY NOT NULL REFERENCES thread_goals(thread_id) ON DELETE CASCADE);
        """)
        for key,status,budget in (('parent','paused',10000),('a','blocked',None),('unrelated','complete',5000)):
            sid=json.loads(corpus.paths[key].read_text().splitlines()[0])['payload']['id']
            db.execute('INSERT INTO thread_goals VALUES (?,?,?,?,?,?,?,?,?)',
                (sid,ident(850 if key!='unrelated' else 851),'Goal literal '+sid,status,budget,123,45,1000,2000))
        db.execute('INSERT INTO thread_goal_continuation_deferrals VALUES (?)',(ident(2),))
    with corpus.paths['a'].open('a') as stream:
        stream.write(json.dumps({'type':'event_msg','payload':{'type':'thread_goal_updated','threadId':ident(2),
            'goal':{'threadId':ident(2),'objective':'Goal literal '+ident(2),'status':'blocked','tokenBudget':None,
                    'tokensUsed':123,'timeUsedSeconds':45,'createdAt':1000,'updatedAt':2000}}})+'\n')
    # Current Codex serializes native function outputs as content arrays too.
    # Preserve each item's envelope, ordinary text and non-text content.
    agent = corpus.paths['a-agent']
    rows = [json.loads(line) for line in agent.read_text().splitlines()]
    for row in rows:
        p = row['payload']
        if p.get('type') == 'function_call_output':
            p['output'] = [{'type':'input_text','text':p['output']},
                           {'type':'input_text','text':'Tool completed successfully'},
                           {'type':'input_image','image_url':'data:image/png;base64,c3ludGhldGlj','detail':'low'}]
    agent.write_text(''.join(json.dumps(row)+'\n' for row in rows))
    # A code-mode call with literal targets and native JSON result. Text content
    # in the result deliberately contains a UUID and must remain untouched.
    with corpus.paths['a-agent'].open('a') as stream:
        for ordinal, payload in enumerate((
            {'type':'custom_tool_call','id':'ctc-probe','call_id':'call-code','name':'exec',
             'input':'// Historical command mentions '+ident(6)+'\n'
                     'await tools.exec_command({cmd: "echo '+ident(6)+'"}); '
                     'const r = await tools.wait_agent({targets: ["'+ident(6)+'"]}); text(r);'},
            {'type':'custom_tool_call_output','call_id':'call-code','output':[{'type':'input_text',
             'text':json.dumps({'status':{ident(6):{'completed':ident(6)}},'timed_out':False})}]}), 11):
            stream.write(json.dumps({'type':'response_item','ordinal':ordinal,'payload':payload})+'\n')
    # External tool identities are not native thread relationships.
    with corpus.paths['a-agent'].open('a') as stream:
        for payload in (
            {'type':'custom_tool_call','call_id':'external-agent','name':'external_service','input':'lookup'},
            {'type':'custom_tool_call_output','call_id':'external-agent',
             'output':json.dumps({'agent_id':ident(999),'text':'Historical UUID '+ident(6)})}):
            stream.write(json.dumps({'type':'response_item','payload':payload})+'\n')
    state = root / 'state'
    state.mkdir()
    (state / 'session-metadata.json').write_text(json.dumps({'schema_version':1,'revision':1,'sessions':{
        corpus.uid('a'):{'starred':True,'starred_at':1000,'fork_parent_visible':True,'group':'待办'},
        corpus.uid('grandchild'):{'nest_parent':{'source':'codex','sid':ident(1)}}}}))
    proc = root / 'proc'
    proc.mkdir()
    return corpus


def native_rows(home):
    result = {}
    for name in ('state_5.sqlite','thread_history_1.sqlite','goals_1.sqlite'):
        with sqlite3.connect(home / name) as db:
            for table, in db.execute("SELECT name FROM sqlite_master WHERE type='table'").fetchall():
                result[name,table] = db.execute('SELECT * FROM '+table).fetchall()
    return result


def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary',type=Path,default=BINARY)
    args=parser.parse_args()
    with tempfile.TemporaryDirectory(prefix='sessiondock-clone-browser-') as tmp, sync_playwright() as pw:
        root=Path(tmp)
        corpus=prepare(root/'node')
        custom_title, _, _=seed_names(corpus.root/'codex',ident(2))
        before={str(p):p.read_bytes() for p in corpus.paths.values()}
        db_before=native_rows(corpus.root/'codex')
        node=SimpleNamespace(name='test',nid='a'*32,port=free_port(),token=TOKEN)
        (corpus.root/'ids').mkdir();(corpus.root/'ids/node-id').write_text(node.nid+'\n')
        destination=prepare(root/'destination')
        destination_node=SimpleNamespace(name='destination',nid='b'*32,port=free_port(),token=TOKEN)
        (destination.root/'ids').mkdir();(destination.root/'ids/node-id').write_text(destination_node.nid+'\n')
        destination_before={str(p):p.read_bytes() for p in destination.paths.values()}
        destination_db_before=native_rows(destination.root/'codex')
        hubroot=root/'hub';hubroot.mkdir()
        launch={'headless':True}
        if os.environ.get('PLAYWRIGHT_CHROMIUM_EXECUTABLE'):launch['executable_path']=os.environ['PLAYWRIGHT_CHROMIUM_EXECUTABLE']
        browser=pw.chromium.launch(**launch)
        with ExitStack() as stack:
            stack.callback(browser.close)
            env=node_env(corpus.root,node.port,'127.0.0.0/8')
            env['SESSIONDOCK_PROC_ROOT']=str(corpus.root/'proc')
            env['SESSIONDOCK_CODEX_INDEX']=str(corpus.root/'codex/session_index.jsonl')
            stack.enter_context(isolated_server(corpus,args.binary,state_dir=corpus.root/'state',extra_env=env))
            target_env=node_env(destination.root,destination_node.port,'127.0.0.0/8')
            target_env['SESSIONDOCK_PROC_ROOT']=str(destination.root/'proc')
            stack.enter_context(isolated_server(destination,args.binary,state_dir=destination.root/'state',extra_env=target_env))
            hub=Hub(args.binary.resolve().with_name('sessiondock-hub'),hubroot,[node,destination_node])
            hub.start();stack.callback(hub.stop)
            context=browser.new_context(service_workers='block',has_touch=True,viewport={'width':1280,'height':900});stack.callback(context.close)
            page=context.new_page();page.goto(f'http://127.0.0.1:{hub.port}',wait_until='networkidle')
            selected=scoped(node.nid,corpus.uid('a'))
            page.locator(f'#side .item[data-uid="{selected}"]').click()
            expect(page.locator('#a-clone-group svg use')).to_have_attribute('href','#i-transfer')
            expect(page.locator('#a-clone-group')).to_have_attribute('aria-label','迁移会话树')
            # Opening the candidate tree remains available while a session is live.
            plans=[]
            page.on('request',lambda r:plans.append(r.url) if r.url.endswith('/api/session/clone/plan') else None)
            running={'value':True, 'managed':False}
            def live_reply(route):
                response=route.fetch()
                data=response.json();data['uids']=[selected] if running['value'] else []
                data['tmux_uids']=[selected] if running['value'] and running['managed'] else []
                route.fulfill(response=response,json=data)
            page.route('**/api/live*',live_reply)
            action=page.locator('#a-clone-group')
            menu_action=page.locator('#item-menu [data-act="clone"]')
            tip=page.locator('#control-unavailable-tooltip')
            shots=Path('target/green-transfer-review');shots.mkdir(parents=True,exist_ok=True)
            for width in (1280,390):
                page.set_viewport_size({'width':width,'height':900})
                if width==390:page.evaluate('showMobileDetail()')
                for theme in ('light','dark'):
                    page.emulate_media(color_scheme=theme)
                    expect(page.locator('html')).to_have_attribute('data-theme',theme)
                    page.evaluate('async () => await pollLive(true)')
                    expect(page.locator('#dlive')).to_have_class(re.compile(r'\bvisible\b'))
                    expect(action).not_to_have_attribute('hidden','')
                    page.locator('#a-more').click()
                    expect(action).to_be_visible()
                    page.screenshot(path=str(shots/f'running-header-{width}-{theme}.png'))
                    page.keyboard.press('Escape')
                    if width==390:page.locator('.mobile-back').click()
                    row=page.locator(f'#side .item[data-uid="{selected}"]')
                    if width==390:
                        touch=context.new_cdp_session(page)
                        touch.send('Input.dispatchTouchEvent',{'type':'touchStart','touchPoints':[{'x':100,'y':row.bounding_box()['y']+20}]})
                        expect(page.locator('#item-menu')).to_be_visible()
                        touch.send('Input.dispatchTouchEvent',{'type':'touchEnd','touchPoints':[]})
                        touch.detach()
                    else:row.click(button='right')
                    expect(menu_action).to_be_visible()
                    page.screenshot(path=str(shots/f'running-sidebar-{width}-{theme}.png'))
                    page.keyboard.press('Escape')
                    if width==390:
                        row.tap()
                        if not page.locator('body').evaluate("body => body.classList.contains('mobile-detail')"):
                            row.tap()
                        expect(page.locator('#a-more')).to_be_visible()
            running['managed']=True
            page.evaluate('async () => await pollLive(true)')
            expect(action).not_to_have_attribute('hidden','')
            assert not plans,'running session must not open a migration plan'
            running['value']=False
            page.evaluate('async () => await pollLive(true)')
            expect(action).not_to_have_attribute('hidden','')
            expect(action).not_to_have_attribute('aria-disabled','true')
            expect(action).to_have_attribute('title','迁移会话树')
            page.set_viewport_size({'width':1280,'height':900})
            page.emulate_media(color_scheme='light')
            page.locator(f'#side .item[data-uid="{selected}"]').click(button='right')
            expect(menu_action).to_be_visible()
            expect(menu_action).not_to_have_attribute('aria-disabled','true')
            page.keyboard.press('Escape')
            # Offline machines and empty agent-type filters use the
            # same native hint; no toggle/solo action or alert is sent.
            page.evaluate("id => {Nodes.list.find(n=>n.id===id).online=false; renderNodes();}",destination_node.nid)
            machine=page.locator(f'#node-chips button[data-node="{destination_node.nid}"]')
            expect(machine).to_have_attribute('aria-disabled','true')
            off=page.evaluate('[...Nodes.off]')
            machine.hover();assert '离线' in machine.get_attribute('title')
            machine.tap(force=True);expect(tip).to_have_count(0)
            machine.click(button='right',force=True)
            assert page.evaluate('[...Nodes.off]')==off
            agent=page.locator('#chips button[data-source="claude"]')
            expect(agent).to_have_attribute('aria-disabled','true')
            sources=page.evaluate('[...S.off]')
            agent.hover();assert '没有会话' in agent.get_attribute('title')
            agent.tap(force=True);expect(tip).to_have_count(0)
            agent.focus();page.keyboard.press('Enter')
            assert page.evaluate('[...S.off]')==sources
            expect(page.locator('dialog[open]')).to_have_count(0)
            page.keyboard.press('Escape');expect(tip).to_have_count(0)
            page.evaluate("id => {Nodes.list.find(n=>n.id===id).online=true; renderNodes();}",destination_node.nid)
            expect(machine).not_to_have_attribute('aria-disabled','true')
            print('PASS running green/blue sessions retain header and sidebar tree access; desktop/mobile light/dark, long press, stopped recovery, offline/empty native hints',flush=True)

            # Both a flat toolbar and its overflow menu use the same
            # icon + managed label, never a naked wrapping text node.
            for width in (1280,440,390,320):
                page.set_viewport_size({'width':width,'height':900})
                page.evaluate(('() => { ' + 'showMobileDetail(); layoutSessionHead()' + ' }'))
                button=page.locator('#a-clone-group')
                assert button.evaluate("b => [...b.childNodes].filter(n => n.nodeType===Node.TEXT_NODE).every(n => !n.textContent.trim())")
                if button.is_visible():
                    bounds=button.bounding_box()
                    assert bounds['height']<=36 and bounds['width']<=36,bounds
                else:
                    page.locator('#a-more').click()
                    expect(button).to_be_visible()
                    expect(button.locator('span')).to_have_text('迁移会话树')
                    page.locator('#a-more').click()
            page.set_viewport_size({'width':440,'height':900})
            page.evaluate(('() => { ' + 'showMobileDetail(); layoutSessionHead()' + ' }'))
            # Let the viewport resize and its header observer finish before opening the menu.
            page.evaluate('() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))')
            page.screenshot(path='target/transfer-toolbar-mobile.png')
            button=page.locator('#a-clone-group')
            if not button.is_visible():page.locator('#a-more').click()
            button.click()
            expect(page.locator('#clone-group-dialog')).to_be_visible()
            page.locator('#clone-group-dialog .clone-cancel').click()
            page.set_viewport_size({'width':1280,'height':900})
            page.evaluate("Nodes.machines.push({id:'offline-picker-fixture',name:'Offline fixture',online:false})")
            page.locator(f'#side .item[data-uid="{selected}"]').click(button='right')
            page.locator('#item-menu [data-act="clone"]').click()
            dialog=page.locator('#clone-group-dialog')
            expect(dialog.locator('#transfer-title')).to_have_text('迁移会话树')
            expect(dialog.locator('.clone-confirm')).to_be_disabled()
            expect(dialog.locator('#transfer-source')).to_be_disabled()
            expect(dialog.locator('#transfer-source')).to_have_value(node.name)
            expect(dialog.locator('#transfer-source')).to_have_attribute('type','text')
            assert float(dialog.locator('#transfer-source').evaluate('e => getComputedStyle(e).opacity')) < 1
            expect(dialog.locator('.clone-status')).to_contain_text('已选 6 / 6 个会话')
            expect(dialog.locator('tr').filter(has=page.get_by_role('checkbox',name=re.compile('00000002$'))).locator('.transfer-session-name')).to_have_text(custom_title)
            expect(dialog.locator('.clone-members tbody tr')).to_have_count(6)
            expect(dialog.locator('.clone-members thead')).to_contain_text('状态')
            expect(dialog.locator('.transfer-tree input[data-uid]:checked')).to_have_count(6)
            expect(dialog.locator('.transfer-segments, #transfer-new-ids, [name=transfer-mode], .transfer-identity')).to_have_count(0)
            expect(dialog.locator('#transfer-target')).to_have_js_property('value', node.nid)
            target_picker=dialog.locator('#transfer-target')
            target_options=dialog.locator('#transfer-target-options')
            target_picker.click()
            expect(target_options).to_be_visible()
            expect(target_picker).to_have_attribute('aria-expanded','true')
            expect(dialog.locator('select')).to_have_count(0)
            expect(target_options.locator('[data-value="offline-picker-fixture"]')).to_be_disabled()
            expect(target_options.locator('[aria-selected="true"]')).to_have_attribute('data-value',node.nid)
            # All machines are ordinary rows, including the first;
            # there is no title, divider or Android native select.
            assert target_options.locator('[role="option"]').evaluate_all("rows => rows.every(row => {const s=getComputedStyle(row); return s.borderTopWidth==='0px' && s.borderBottomWidth==='0px';})")
            page.keyboard.press('End')
            expect(target_options.locator(f'[data-value="{destination_node.nid}"]')).to_be_focused()
            page.keyboard.press('ArrowDown')
            expect(target_options.locator(f'[data-value="{node.nid}"]')).to_be_focused()
            page.keyboard.press('Escape')
            expect(target_options).to_be_hidden()
            expect(dialog).to_be_visible()
            expect(target_picker).to_be_focused()
            target_picker.press('ArrowDown')
            page.keyboard.press('End');page.keyboard.press('Enter')
            expect(target_picker).to_have_js_property('value',destination_node.nid)
            expect(target_options).to_be_hidden()
            select_target(dialog,node.nid)
            target_picker.click()
            dialog.locator('#transfer-title').click()
            expect(target_options).to_be_hidden()
            expect(target_picker).to_have_attribute('aria-expanded','false')
            target_picker.click();target_picker.click()
            expect(target_options).to_be_hidden()
            requests=[]
            page.on('request',lambda r:requests.append(r.url) if r.url.endswith(('/api/session/clone', '/api/session/transfer/start')) else None)
            expect(dialog.locator('.clone-confirm')).to_be_disabled()
            expect(dialog.locator('.transfer-notice')).to_contain_text('需要选择另一台机器')
            select_target(dialog, destination_node.nid)
            expect(dialog.locator('.transfer-error')).to_contain_text('未配置回收站')
            expect(dialog.locator('.transfer-error')).to_be_visible()
            expect(dialog.locator('#transfer-source')).to_be_disabled()
            expect(dialog.locator('#transfer-source')).to_have_value(node.name)
            expect(dialog.locator('#transfer-source')).to_have_attribute('type','text')
            assert float(dialog.locator('#transfer-source').evaluate('e => getComputedStyle(e).opacity')) < 1
            assert not requests,'unsupported selections must never execute a local clone'
            page.evaluate("document.documentElement.dataset.theme='dark'")
            Path('target').mkdir(exist_ok=True)
            dialog.screenshot(path='target/transfer-panel-desktop.png')
            page.set_viewport_size({'width':390,'height':844})
            for width in (1280,390,320):
                page.set_viewport_size({'width':width,'height':844})
                source_box=dialog.locator('#transfer-source').bounding_box()
                target_box=dialog.locator('#transfer-target').bounding_box()
                assert abs(source_box['y']-target_box['y']) < 1,(source_box,target_box)
                assert abs(source_box['width']-target_box['width']) < 1,(source_box,target_box)
                assert source_box['x']+source_box['width'] <= target_box['x']
                expect(dialog.locator('.transfer-identity-help, .transfer-scope-note, .transfer-footer-note, .transfer-origin')).to_have_count(0)
            page.set_viewport_size({'width':390,'height':844})
            box=dialog.bounding_box()
            assert box['x']>=0 and box['x']+box['width']<=391,box
            assert box['y']>=0 and box['y']+box['height']<=845,box
            expect(dialog.locator('.clone-cancel')).to_be_visible()
            dialog.screenshot(path='target/transfer-panel-mobile.png')
            for scale in ('1','1.4'):
                page.evaluate("scale => document.documentElement.style.setProperty('--interface-scale',scale)",scale)
                target_picker.tap()
                expect(target_options).to_be_visible()
                menu_box=dialog.locator('.transfer-target-menu').bounding_box()
                assert menu_box['x']>=0 and menu_box['x']+menu_box['width']<=391,menu_box
                assert menu_box['y']>=0 and menu_box['y']+menu_box['height']<=845,menu_box
                page.screenshot(path=f'target/transfer-target-mobile-{scale}.png')
                target_options.locator(f'[data-value="{node.nid}"]').tap()
                expect(target_picker).to_have_js_property('value',node.nid)
                expect(target_options).to_be_hidden()
            page.evaluate("document.documentElement.style.removeProperty('--interface-scale')")
            select_target(dialog, node.nid)
            expect(dialog.locator('.transfer-segments, #transfer-new-ids, [name=transfer-mode], .transfer-identity')).to_have_count(0)
            expect(dialog.locator('.clone-confirm')).to_be_disabled()
            page.set_viewport_size({'width':1280,'height':900})
            assert native_rows(destination.root/'codex')==destination_db_before
            assert all(Path(p).read_bytes()==content for p,content in destination_before.items())

            for text in (custom_title,'Common ancestor','Parent agent','A agent'):
                expect(dialog).to_contain_text(text)
            assert native_rows(corpus.root/'codex')==db_before
            assert all(Path(p).read_bytes()==raw for p,raw in before.items())
            dialog.locator('.clone-cancel').click()
            print('PASS transfer tree, machine picker, trash preflight and preserved native files',flush=True)
            legacy_recovery(page,root,args.binary)


def legacy_recovery(page, root, binary):
    """Restart with an interrupted old local publication and its SQLite receipt."""
    import copy
    from session_files_browser import uid
    corpus=prepare(root/'legacy')
    home=corpus.root/'codex'
    sid,new_sid=ident(901),ident(902)
    source=home/'sessions'/f'rollout-2026-09-11T08-00-00-{sid}.jsonl'
    target=source.with_name(source.name.replace(sid,new_sid))
    source_uid,target_uid=uid('codex',source),uid('codex',target)
    messages=[batch35_meta(sid,'2026-09-11T08:00:00Z',cwd=str(corpus.root/'workspace')),
              codex_message('user','Legacy receipt history',1)]
    original=''.join(json.dumps(row)+'\n' for row in messages).encode()
    source.write_bytes(original)
    with sqlite3.connect(home/'state_5.sqlite') as db:
        db.execute('INSERT INTO threads(id,rollout_path,name) VALUES (?,?,?)',(sid,str(source),'Legacy thread'))
    with sqlite3.connect(home/'thread_history_1.sqlite') as db:
        db.execute('INSERT INTO thread_items VALUES (?,?,?,?)',(sid,'old-turn','old-item','{}'))
    originals=native_rows(home)
    node=SimpleNamespace(name='legacy',nid='c'*32,port=free_port(),token=TOKEN)
    (corpus.root/'ids').mkdir();(corpus.root/'ids/node-id').write_text(node.nid)
    (corpus.root/'trash').mkdir()
    env={**node_env(corpus.root,node.port,'127.0.0.0/8'),'SESSIONDOCK_PROC_ROOT':str(corpus.root/'proc')}
    def server():
        return isolated_server(corpus,binary,state_dir=corpus.root/'state',trash_dir=corpus.root/'trash',extra_env=env)
    with server() as (base,_):
        # Reuse the current inventory's file/row descriptions in the old receipt.
        # Only a disposable, unexecuted fixed-ID preview is requested here.
        planned=page.request.post(base+'/api/session/clone/plan',data={'uid':source_uid,'target_node':'d'*32})
        assert planned.ok,planned.text()
        preview=planned.json()['operation_id']
        folder=corpus.root/'state/transfers'
        record=json.loads((folder/preview/'operation.json').read_text())
        cancelled=page.request.post(base+'/api/session/clone/cancel',data={'uid':source_uid,'operation_id':preview})
        assert cancelled.ok,cancelled.text()
    operation=str(uuid.uuid4())
    transfers=folder/operation
    relative=target.relative_to(home)
    staged=transfers/'staging'/relative;staged.parent.mkdir(parents=True)
    messages[0]['payload'].update(id=new_sid,session_id=new_sid)
    raw=''.join(json.dumps(row)+'\n' for row in messages).encode()
    staged.write_bytes(raw)
    marker=target.with_name('.sessiondock-'+operation+'-'+target.name+'.pending')
    marker.write_bytes(raw);os.link(marker,target)
    plan=record['plan'];plan['mode']='clone'
    ids={'threads':{sid:new_sid},'rollouts':{sid:new_sid},'turns':{'old-turn':'saved-turn'},
         'records':{'old-item':'saved-item'},'tool_calls':{}}
    plan['identities']=ids
    published={'source':str(source),'relative':str(relative),'bytes':len(raw),
               'source_sha256':plan['files'][0]['sha256'],'sha256':hashlib.sha256(raw).hexdigest(),'boundaries':{}}
    rewritten=copy.deepcopy(record['native'])
    values={sid:new_sid,str(source):str(target),'old-turn':'saved-turn','old-item':'saved-item'}
    for database in rewritten['databases']:
        database['tables']=[t for t in database['tables'] if t['name'] not in {'projects','project_roots','thread_sections'}]
        for table in database['tables']:
            for row in table['rows']:
                for key in ('id','thread_id','rollout_path','turn_id','item_id'):
                    if key in row:row[key]=values.get(row[key],row[key])
    record.pop('selection')
    record.update(id=operation,phase='publishing',created_ms=0,moving=False,target_uid=target_uid,rewritten=rewritten,
                  staged={'version':1,'mode':'clone','publishable':False,'required_checks':[],'identities':ids,
                          'reference_issues':[],'files':[published]},metadata_after={})
    journal=transfers/'operation.json';journal.write_text(json.dumps(record))
    database=next(d for d in rewritten['databases'] if d['path'].endswith('/state_5.sqlite'))
    with sqlite3.connect(database['path']) as db:
        db.execute('CREATE TABLE _sessiondock_clone_journal(operation_id TEXT PRIMARY KEY,receipt TEXT NOT NULL)')
        for table in database['tables']:
            for row in table['rows']:
                columns=table['columns']
                db.execute('INSERT INTO '+table['name']+' ('+','.join(columns)+') VALUES ('+','.join('?' for _ in columns)+')',[row[k] for k in columns])
        db.execute('INSERT INTO _sessiondock_clone_journal VALUES (?,?)',(operation,json.dumps(database)))
    with server() as (base,_):
        recovered=json.loads(journal.read_text())
        assert recovered['phase']=='failed' and recovered['created_ms']>0,recovered.get('error')
        assert not target.exists() and not marker.exists()
        current=native_rows(home)
        assert all(current[table]==rows for table,rows in originals.items())
        with sqlite3.connect(home/'thread_history_1.sqlite') as db:
            db.execute("CREATE TRIGGER clone_failure BEFORE INSERT ON thread_items BEGIN SELECT RAISE(ABORT,'synthetic clone failure'); END")
        data={'uid':source_uid,'operation_id':operation}
        failed=page.request.post(base+'/api/session/clone',data=data)
        assert not failed.ok and 'synthetic clone failure' in failed.text(),failed.text()
        assert not target.exists() and source.read_bytes()==original
        current=native_rows(home)
        assert all(current[table]==rows for table,rows in originals.items())
        with sqlite3.connect(home/'thread_history_1.sqlite') as db:db.execute('DROP TRIGGER clone_failure')
    with server() as (base,_):
        restored=page.request.post(base+'/api/session/clone',data=data)
        assert restored.ok and restored.json()['target_uid']==target_uid,restored.text()
        with target.open('ab') as stream:stream.write(b'{"type":"unknown","payload":{"text":"continued"}}\n')
        continued=target.read_bytes()
    with server() as (base,_):
        repeated=page.request.post(base+'/api/session/clone',data=data)
        assert repeated.ok and repeated.json()['target_uid']==target_uid,repeated.text()
        assert target.read_bytes()==continued and source.read_bytes()==original
    print('PASS legacy SQLite and file compensation, second-database failure and idempotent restart retry',flush=True)


if __name__ == "__main__":
    main()
